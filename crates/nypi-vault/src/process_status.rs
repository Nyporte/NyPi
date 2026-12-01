//! What a long-lived process says of itself in `~/.nypi/run/` (decision D126): the hub
//! (`hub.json`), the supervisor (`supervisor.json`), the board (`board.json`), a node
//! (`node.json`), the relay (`relay.json`), and NyPi.app (`app.json`, written by the app). One
//! convention for all of them: a JSON record with the process's `pid` and when it `started`, and
//! fields of its own (a `beat` or `lastRound` for those that beat), written whole through a draft
//! of its own and renamed over the file, readable by the user alone, so a reader (the supervisor
//! deciding whether to start a node, NyPi.app) never sees half of one and takes a process for
//! gone. A process changes its own record in memory and writes it (`update`), never by reading
//! the file back, so two of its own writes cannot undo each other.

use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;
use serde::de::DeserializeOwned;

/// A record a process keeps in `run/`.
pub trait ProcessRecord: Serialize + DeserializeOwned + Clone {
    /// The process it is of.
    fn pid(&self) -> u32;
}

/// One process's status file.
pub struct ProcessStatus<T> {
    path: PathBuf,
    /// What this process last wrote, when it writes the file.
    own: Mutex<Option<T>>,
    _record: PhantomData<T>,
}

impl<T: ProcessRecord> ProcessStatus<T> {
    pub fn at(path: PathBuf) -> Self {
        ProcessStatus { path, own: Mutex::new(None), _record: PhantomData }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What the file says, whatever process wrote it; None when there is none or it does not read.
    pub fn read(&self) -> Option<T> {
        serde_json::from_slice(&std::fs::read(&self.path).ok()?).ok()
    }

    /// What the file says, when the process it names runs now.
    pub fn running(&self) -> Option<T> {
        self.read().filter(|record| process_alive(record.pid()))
    }

    /// Write `record` as this process's, whole.
    pub fn write(&self, record: &T) -> std::io::Result<()> {
        let mut own = self.own.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let bytes = serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?;
        crate::atomic::write_private(&self.path, &bytes)?;
        *own = Some(record.clone());
        Ok(())
    }

    /// This process's record as it last wrote it.
    pub fn own(&self) -> Option<T> {
        self.own.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// Change this process's record as last written, and write it; nothing when it wrote none.
    pub fn update(&self, change: impl FnOnce(&mut T)) -> std::io::Result<()> {
        let mut own = self.own.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(record) = own.as_mut() else { return Ok(()) };
        change(record);
        let bytes = serde_json::to_vec_pretty(&*record).map_err(std::io::Error::other)?;
        crate::atomic::write_private(&self.path, &bytes)
    }

    /// Take the file away, whoever wrote it.
    pub fn remove(&self) {
        let _ = std::fs::remove_file(&self.path);
    }

    /// Take the file away when it is this process's.
    pub fn remove_own(&self) {
        if self.read().is_some_and(|record| record.pid() == std::process::id()) {
            self.remove();
        }
    }
}

/// Whether a process with this pid exists now (and may be another user's).
pub fn process_alive(pid: u32) -> bool {
    // `kill(0, _)` names the caller's own process group and a pid past `pid_t`'s range wraps
    // negative (another group, or every process for -1): neither is one process, so neither is
    // alive as a record's pid.
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    if pid <= 0 {
        return false;
    }
    // Signal 0 checks existence without delivering anything. EPERM means it exists but is not ours.
    // SAFETY: kill with signal 0 sends nothing; it only asks whether the pid exists.
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// A time as the records write it: to the second, in UTC (`2026-12-01T09:30:00Z`), which every
/// reader parses, NyPi.app's `ISO8601DateFormatter` included.
pub fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// NyPi.app's record (`run/app.json`), which the app writes: what the hub and the updater read.
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppStatus {
    pub pid: u32,
    pub started: String,
    pub version: String,
}

impl ProcessRecord for AppStatus {
    fn pid(&self) -> u32 {
        self.pid
    }
}

impl crate::home::Paths {
    /// NyPi.app's status file.
    pub fn app_record(&self) -> ProcessStatus<AppStatus> {
        ProcessStatus::at(self.app_status())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
    struct Record {
        pid: u32,
        started: String,
        running: usize,
    }

    impl ProcessRecord for Record {
        fn pid(&self) -> u32 {
            self.pid
        }
    }

    /// Only a real, positive pid is a process: 0 (the caller's group) and a pid past `pid_t`
    /// (wrapping negative) never are, and a pid nothing runs under is not either.
    #[test]
    fn only_a_positive_running_pid_is_alive() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(0));
        assert!(!process_alive(u32::MAX));
        assert!(!process_alive(i32::MAX as u32 + 1));
        // A child that has exited and been reaped leaves its pid unused.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!process_alive(pid));
    }

    /// A record is written whole and private, changed from what this process wrote (not from the
    /// file), read as running only while its process is, and taken away only by its own.
    #[test]
    fn a_status_is_whole_its_own_and_tells_a_live_process() {
        let dir = tempfile::tempdir().unwrap();
        let status = ProcessStatus::<Record>::at(dir.path().join("run/node.json"));
        assert!(status.read().is_none());
        status.update(|record| record.running = 9).unwrap();
        assert!(status.read().is_none(), "nothing to change before a first write");
        let mine = Record { pid: std::process::id(), started: now_stamp(), running: 0 };
        status.write(&mine).unwrap();
        // Another writer's half-done file would not be read back into this process's record.
        std::fs::write(status.path(), b"{\"pid\":").unwrap();
        status.update(|record| record.running = 2).unwrap();
        assert_eq!(status.running().map(|record| record.running), Some(2));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(status.path()).unwrap().permissions().mode() & 0o777, 0o600);

        std::fs::write(status.path(), serde_json::to_vec(&Record { pid: u32::MAX - 1, ..mine.clone() }).unwrap())
            .unwrap();
        assert!(status.read().is_some() && status.running().is_none(), "a process that is gone");
        status.remove_own();
        assert!(status.read().is_some(), "not this process's to take away");
        status.write(&mine).unwrap();
        status.remove_own();
        assert!(status.read().is_none(), "its own is");
        assert!(chrono::DateTime::parse_from_rfc3339(&now_stamp()).is_ok());
    }
}
