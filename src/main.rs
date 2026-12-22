//! vinit: a small PID 1. A single loop, no threads.
mod service;
mod sys;

use service::{load, Restart, Service, State};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESTARTS: usize = 5;
const WINDOW: Duration = Duration::from_secs(30);

fn env_or(key: &str, default: &str) -> PathBuf {
    std::env::var_os(key).map(PathBuf::from).unwrap_or_else(|| default.into())
}

struct Init {
    services: BTreeMap<String, Service>,
    logs: PathBuf,
    shutdown: Option<i32>, // requested reboot() command
}

impl Init {
    /// Some(true): ready, Some(false): wait, None: can never start.
    fn deps_ready(&self, name: &str) -> Option<bool> {
        let s = &self.services[name];
        let mut ready = true;
        for d in &s.requires {
            match self.services.get(d).map(|x| (x.state, x.oneshot)) {
                None | Some((State::Failed | State::Stopped, _)) => return None,
                Some((State::Done, _)) | Some((State::Running, false)) => {}
                _ => ready = false,
            }
        }
        for d in &s.after {
            if let Some(x) = self.services.get(d) {
                if x.state == State::Waiting || (x.oneshot && x.state == State::Running) {
                    ready = false;
                }
            }
        }
        Some(ready)
    }

    fn spawn(&mut self, name: &str) {
        let log = std::fs::OpenOptions::new()
            .create(true).append(true)
            .open(self.logs.join(format!("{name}.log")));
        let s = self.services.get_mut(name).unwrap();
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(format!("exec {}", s.exec)).stdin(Stdio::null());
        if let Ok(f) = log {
            if let Ok(f2) = f.try_clone() { cmd.stdout(f).stderr(f2); }
        }
        // own session per service, so we can kill it with its children
        unsafe {
            cmd.pre_exec(|| {
                sys::unblock_signals();
                libc::setsid();
                Ok(())
            });
        }
        match cmd.spawn() {
            Ok(c) => {
                s.pid = c.id() as i32;
                s.state = State::Running;
                eprintln!("vinit: started {name} (pid {})", s.pid);
            }
            Err(e) => {
                s.state = State::Failed;
                eprintln!("vinit: {name}: {e}");
            }
        }
    }

    /// Starts everything that is ready. If nothing can progress, there is a cycle.
    fn schedule(&mut self) {
        if self.shutdown.is_some() { return; }
        loop {
            let mut progressed = false;
            let waiting: Vec<String> = self.services.iter()
                .filter(|(_, s)| s.state == State::Waiting)
                .map(|(n, _)| n.clone()).collect();
            for name in &waiting {
                if self.services[name].not_before.is_some_and(|t| t > Instant::now()) { continue; }
                match self.deps_ready(name) {
                    Some(true) => { self.spawn(name); progressed = true; }
                    None => {
                        eprintln!("vinit: {name}: dependency unavailable");
                        self.services.get_mut(name).unwrap().state = State::Failed;
                        progressed = true;
                    }
                    Some(false) => {}
                }
            }
            if !progressed { break; }
        }
        let busy = self.services.values().any(|s| {
            (s.oneshot && s.state == State::Running) || s.state == State::Stopping
                || (s.state == State::Waiting && s.not_before.is_some_and(|t| t > Instant::now()))
        });
        if !busy {
            for (name, s) in self.services.iter_mut() {
                if s.state == State::Waiting {
                    eprintln!("vinit: {name}: dependency cycle");
                    s.state = State::Failed;
                }
            }
        }
    }

    /// Reaps all dead processes (zombies), including ones we did not spawn.
    fn reap(&mut self) {
        loop {
            let mut status = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
            if pid <= 0 { break; }
            let ok = libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0;
            let Some((name, s)) = self.services.iter_mut().find(|(_, s)| s.pid == pid) else { continue };
            // kill any children left in the same process group
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            s.pid = 0;
            s.kill_at = None;
            if s.state == State::Stopping {
                s.state = if s.start_again { State::Waiting } else { State::Stopped };
                s.start_again = false;
                eprintln!("vinit: stopped {name}");
                continue;
            }
            eprintln!("vinit: {name} exited (ok={ok})");
            let again = match s.restart {
                Restart::Always => true,
                Restart::OnFailure => !ok,
                Restart::Never => false,
            };
            if !again {
                s.state = match (ok, s.oneshot) {
                    (true, true) => State::Done,
                    (true, false) => State::Stopped,
                    _ => State::Failed,
                };
                continue;
            }
            let now = Instant::now();
            s.restarts.retain(|t| now - *t < WINDOW);
            if s.restarts.len() >= MAX_RESTARTS {
                eprintln!("vinit: {name}: restarting too fast, giving up");
                s.state = State::Failed;
            } else {
                s.restarts.push(now);
                s.not_before = Some(now + Duration::from_secs(1));
                s.state = State::Waiting;
            }
        }
    }

    fn stop(&mut self, name: &str) {
        let Some(s) = self.services.get_mut(name) else { return };
        s.start_again = false;
        match s.state {
            State::Running => {
                unsafe { libc::kill(-s.pid, libc::SIGTERM) };
                s.state = State::Stopping;
                s.kill_at = Some(Instant::now() + STOP_TIMEOUT);
            }
            State::Waiting | State::Done => s.state = State::Stopped,
            _ => {}
        }
    }

    /// Everything that requires this service, directly or indirectly.
    fn dependents(&self, name: &str) -> Vec<String> {
        let mut found = vec![name.to_string()];
        let mut i = 0;
        while i < found.len() {
            for (n, s) in &self.services {
                if s.requires.contains(&found[i]) && !found.contains(n) { found.push(n.clone()); }
            }
            i += 1;
        }
        found.split_off(1)
    }

    fn start(&mut self, name: &str) {
        let deps = self.services[name].requires.clone();
        let s = self.services.get_mut(name).unwrap();
        match s.state {
            State::Running | State::Waiting => return,
            State::Stopping => { s.start_again = true; return; }
            _ => { s.state = State::Waiting; s.restarts.clear(); s.not_before = None; }
        }
        for d in deps {
            if self.services.get(&d).is_some_and(|x| x.state != State::Done) { self.start(&d); }
        }
    }

    /// Shutdown: stop services nothing alive depends on (reverse order).
    fn shutdown_step(&mut self) {
        let alive = |s: &Service| matches!(s.state, State::Running | State::Stopping);
        let free: Vec<String> = self.services.iter()
            .filter(|(n, s)| s.state == State::Running && !self.services.values()
                .any(|o| alive(o) && (o.requires.contains(n) || o.after.contains(n))))
            .map(|(n, _)| n.clone()).collect();
        // if there is a cycle and nothing is free, stop everything
        if free.is_empty() && !self.services.values().any(|s| s.state == State::Stopping) {
            let all: Vec<String> = self.services.keys().cloned().collect();
            for n in all { self.stop(&n); }
        }
        for n in free { self.stop(&n); }
    }

    fn command(&mut self, line: &str) -> String {
        let mut it = line.split_whitespace();
        let (cmd, arg) = (it.next().unwrap_or(""), it.next());
        match (cmd, arg) {
            ("status", _) => self.services.iter()
                .map(|(n, s)| format!("{n:<16} {:<10} {}\n", format!("{:?}", s.state).to_lowercase(),
                    if s.pid > 0 { s.pid.to_string() } else { "-".into() }))
                .collect(),
            ("start" | "stop" | "restart", Some(n)) => {
                if !self.services.contains_key(n) { return format!("error: no service '{n}'\n"); }
                if self.shutdown.is_some() { return "error: shutting down\n".into(); }
                if cmd == "start" {
                    self.start(n);
                } else {
                    let was_running = self.services[n].state == State::Running;
                    for d in self.dependents(n) {
                        let was = self.services[&d].state == State::Running;
                        self.stop(&d);
                        // on restart, bring running dependents back up
                        if cmd == "restart" && was { self.services.get_mut(&d).unwrap().start_again = true; }
                    }
                    self.stop(n);
                    if cmd == "restart" {
                        if was_running { self.services.get_mut(n).unwrap().start_again = true; }
                        else { self.start(n); }
                    }
                }
                "ok\n".into()
            }
            ("poweroff", _) => { self.shutdown = Some(libc::LINUX_REBOOT_CMD_POWER_OFF); "ok\n".into() }
            ("reboot", _) => { self.shutdown = Some(libc::LINUX_REBOOT_CMD_RESTART); "ok\n".into() }
            _ => "error: unknown command\n".into(),
        }
    }

    fn client(&mut self, stream: UnixStream) {
        // timeout and size limit so a slow client cannot stall PID 1
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
        let mut line = String::new();
        if BufReader::new((&stream).take(256)).read_line(&mut line).is_ok() {
            let reply = self.command(&line);
            let _ = (&stream).write_all(reply.as_bytes());
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        for s in self.services.values() {
            if s.state == State::Stopping && s.kill_at.is_some_and(|t| now >= t) {
                unsafe { libc::kill(-s.pid, libc::SIGKILL) };
            }
        }
    }
}

fn main() {
    if std::process::id() != 1 {
        eprintln!("vinit: must run as PID 1 (use vctl to talk to it)");
        std::process::exit(1);
    }
    std::env::set_var("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin");
    let test = std::env::var_os("VINIT_TEST").is_some();
    let signals = sys::setup_signals();
    sys::mount_early();

    let logs = env_or("VINIT_LOG", "/var/log/vinit");
    let _ = std::fs::create_dir_all(&logs);
    let sock = env_or("VINIT_SOCK", "/run/vinit.sock");
    let _ = std::fs::remove_file(&sock);
    // no panics here: if PID 1 dies the kernel panics
    let listener = match sys::bind_private(&sock) {
        Ok(l) => Some(l),
        Err(e) => { eprintln!("vinit: control socket: {e}"); None }
    };

    let mut init = Init {
        services: load(&env_or("VINIT_CONF", "/etc/vinit/services")),
        logs,
        shutdown: None,
    };

    loop {
        init.schedule();
        sys::wait(signals, listener.as_ref(), 200);
        while let Some(sig) = sys::next_signal(signals) {
            match sig {
                libc::SIGTERM => init.shutdown = Some(libc::LINUX_REBOOT_CMD_POWER_OFF),
                libc::SIGINT => init.shutdown = Some(libc::LINUX_REBOOT_CMD_RESTART),
                _ => {}
            }
        }
        init.reap();
        if let Some(l) = &listener {
            while let Ok((c, _)) = UnixListener::accept(l) { init.client(c); }
        }
        init.tick();
        if let Some(cmd) = init.shutdown {
            init.shutdown_step();
            if !init.services.values().any(|s| matches!(s.state, State::Running | State::Stopping)) {
                sys::finish(cmd, test);
            }
        }
    }
}
