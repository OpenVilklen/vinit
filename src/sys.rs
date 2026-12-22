//! All direct kernel interaction lives here.
use std::ffi::CString;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::Duration;

const SIGNALS: [i32; 3] = [libc::SIGCHLD, libc::SIGTERM, libc::SIGINT];

fn set() -> libc::sigset_t {
    unsafe {
        let mut s = std::mem::zeroed();
        libc::sigemptyset(&mut s);
        for sig in SIGNALS { libc::sigaddset(&mut s, sig); }
        s
    }
}

/// Turns signals into a file descriptor instead of using handlers.
pub fn setup_signals() -> i32 {
    unsafe {
        let s = set();
        libc::sigprocmask(libc::SIG_BLOCK, &s, std::ptr::null_mut());
        // Ctrl+Alt+Del sends us SIGINT instead of rebooting immediately
        libc::reboot(libc::LINUX_REBOOT_CMD_CAD_OFF);
        libc::signalfd(-1, &s, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC)
    }
}

/// Children must get normal signal handling back.
pub fn unblock_signals() {
    unsafe { libc::sigprocmask(libc::SIG_UNBLOCK, &set(), std::ptr::null_mut()); }
}

pub fn next_signal(fd: i32) -> Option<i32> {
    unsafe {
        let mut info: libc::signalfd_siginfo = std::mem::zeroed();
        let size = std::mem::size_of_val(&info);
        let n = libc::read(fd, &mut info as *mut _ as *mut libc::c_void, size);
        (n == size as isize).then_some(info.ssi_signo as i32)
    }
}

pub fn wait(signals: i32, listener: Option<&UnixListener>, ms: i32) {
    let mut fds = [
        libc::pollfd { fd: signals, events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: listener.map_or(-1, |l| l.as_raw_fd()), events: libc::POLLIN, revents: 0 },
    ];
    unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
}

/// Root-only socket.
pub fn bind_private(path: &Path) -> std::io::Result<UnixListener> {
    let old = unsafe { libc::umask(0o177) };
    let l = UnixListener::bind(path);
    unsafe { libc::umask(old) };
    let l = l?;
    l.set_nonblocking(true)?;
    Ok(l)
}

fn mount(src: &str, target: &str, fstype: &str) {
    let mounted = std::fs::read_to_string("/proc/mounts")
        .is_ok_and(|m| m.lines().any(|l| l.split(' ').nth(1) == Some(target)));
    if mounted { return; }
    let _ = std::fs::create_dir_all(target);
    let (s, t, f) = (CString::new(src).unwrap(), CString::new(target).unwrap(), CString::new(fstype).unwrap());
    let r = unsafe { libc::mount(s.as_ptr(), t.as_ptr(), f.as_ptr(), 0, std::ptr::null()) };
    if r != 0 { eprintln!("vinit: mount {target}: {}", std::io::Error::last_os_error()); }
}

pub fn mount_early() {
    mount("proc", "/proc", "proc");
    mount("sysfs", "/sys", "sysfs");
    mount("devtmpfs", "/dev", "devtmpfs");
    mount("tmpfs", "/run", "tmpfs");
}

pub fn finish(cmd: i32, test: bool) -> ! {
    eprintln!("vinit: killing remaining processes");
    unsafe {
        libc::kill(-1, libc::SIGTERM);
        std::thread::sleep(Duration::from_secs(1));
        libc::kill(-1, libc::SIGKILL);
        libc::sync();
        // in test mode, never touch the host filesystem
        if !test {
            libc::mount(std::ptr::null(), c"/".as_ptr(), std::ptr::null(),
                libc::MS_REMOUNT | libc::MS_RDONLY, std::ptr::null());
            libc::reboot(cmd);
        }
    }
    eprintln!("vinit: done (cmd={cmd:#x})");
    std::process::exit(0);
}
