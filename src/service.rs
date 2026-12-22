//! Service definition and unit file parsing.
use std::{collections::BTreeMap, fs, path::Path, time::Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Restart { Never, OnFailure, Always }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Waiting,  // waiting for dependencies
    Running,  // process is running
    Done,     // oneshot finished successfully
    Stopping, // SIGTERM sent, waiting for exit
    Stopped,
    Failed,
}

pub struct Service {
    pub exec: String,
    pub oneshot: bool,
    pub restart: Restart,
    pub requires: Vec<String>, // must succeed
    pub after: Vec<String>,    // ordering only
    pub state: State,
    pub pid: i32,
    pub restarts: Vec<Instant>,
    pub not_before: Option<Instant>, // delay before restarting
    pub kill_at: Option<Instant>,    // when to send SIGKILL
    pub start_again: bool,           // used by the restart command
}

fn parse(text: &str) -> Result<Service, String> {
    let mut s = Service {
        exec: String::new(), oneshot: false, restart: Restart::Never,
        requires: vec![], after: vec![], state: State::Waiting, pid: 0,
        restarts: vec![], not_before: None, kill_at: None, start_again: false,
    };
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        let (k, v) = line.split_once('=').ok_or(format!("line {}: no '='", n + 1))?;
        let v = v.trim();
        let list = || v.split_whitespace().map(String::from).collect();
        match k.trim() {
            "exec" => s.exec = v.into(),
            "type" => s.oneshot = match v {
                "oneshot" => true, "simple" => false,
                _ => return Err(format!("bad type: {v}")),
            },
            "restart" => s.restart = match v {
                "never" => Restart::Never, "on-failure" => Restart::OnFailure,
                "always" => Restart::Always,
                _ => return Err(format!("bad restart: {v}")),
            },
            "requires" => s.requires = list(),
            "after" => s.after = list(),
            other => return Err(format!("unknown key: {other}")),
        }
    }
    if s.exec.is_empty() { return Err("missing exec".into()); }
    Ok(s)
}

/// Loads every *.service file in the directory. Broken files are logged and skipped.
pub fn load(dir: &Path) -> BTreeMap<String, Service> {
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        eprintln!("vinit: cannot read {}", dir.display());
        return map;
    };
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "service") { continue; }
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        match fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| parse(&t)) {
            Ok(s) => { map.insert(name, s); }
            Err(err) => eprintln!("vinit: {name}: {err}"),
        }
    }
    map
}
