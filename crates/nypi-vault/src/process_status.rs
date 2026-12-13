//! What a long-lived process says of itself in `~/.nypi/run/` (decision D126): the hub
//! (`hub.json`), the supervisor (`supervisor.json`), the board (`board.json`), a node
//! (`node.json`), the relay (`relay.json`), and NyPi.app (`app.json`, written by the app). One
//! convention for all of them: a JSON record with the process's `pid` and when it `started`, and
//! fields of its own (a `beat` or `lastRound` for those that beat), written whole through a draft
//! of its own and renamed over the file, readable by the user alone, so a reader (the supervisor
//! deciding whether to start a node, NyPi.app) never sees half of one and takes a process for
//! gone. A process changes its own record in memory and writes it (`update`), never by reading
//! the file back, so two of its own writes cannot undo each other.
//!
//! A pid alone does not name a process: after a crash or a reboot another program may have it.
//! Every record is written with when the system says its process began (`processStart`), and a
//! record is of a running process only while the process with its pid began then (decision D133,
//! `Process`). A record without it (written by an older NyPi or NyPi.app) names a running
//! process only while that pid is a NyPi program's. Nothing is signalled on a pid alone.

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

    /// What the file says, when the process that it names runs now, and is that process.
    pub fn running(&self) -> Option<T> {
        self.try_running().ok().flatten()
    }

    /// A decision about starting another process must distinguish no live writer from a status
    /// that could not be read. A missing record or the exit of its recorded process is known idle.
    pub fn try_running(&self) -> std::io::Result<Option<T>> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if crate::home::missing_entry(&self.path, &error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let record: T = serde_json::from_slice(&bytes)?;
        if plain_pid(record.pid()).is_none() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid process id in status"));
        }
        Ok(Process { pid: record.pid(), start: start_in(&bytes) }.alive().then_some(record))
    }

    /// Write `record` as this process's, whole.
    pub fn write(&self, record: &T) -> std::io::Result<()> {
        let mut own = self.own.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.put(record)?;
        *own = Some(record.clone());
        Ok(())
    }

    fn put(&self, record: &T) -> std::io::Result<()> {
        let value = serde_json::to_value(record).map_err(std::io::Error::other)?;
        write_process_record(&self.path, record.pid(), value)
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
        self.put(record)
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

/// Where a record keeps when its process began.
const START_FIELD: &str = "processStart";

/// Persist an already serialized process record with its OS start identity. Callers that scrub a
/// record before storing it can pass their scrubbed value through the same writer as run files.
pub fn write_process_record(path: &Path, pid: u32, mut value: serde_json::Value) -> std::io::Result<()> {
    if let (Some(fields), Seen::Process { start, .. }) = (value.as_object_mut(), look(pid)) {
        fields.insert(START_FIELD.into(), start.into());
    }
    let bytes = serde_json::to_vec_pretty(&value).map_err(std::io::Error::other)?;
    crate::atomic::write_private(path, &bytes)
}

fn start_in(record: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(record).ok()?;
    value[START_FIELD].as_str().map(str::to_string)
}

/// One process, told apart from a later one that got its pid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pid: u32,
    /// When it began, as the system says it; None when it was recorded by its pid alone.
    start: Option<String>,
}

impl Process {
    /// The process that has `pid` now, when it is this user's. Taken as soon as a record's pid
    /// is known to be running, it stays that process however long it is then waited for.
    pub fn of(pid: u32) -> Option<Process> {
        match look(pid) {
            Seen::Process { start, .. } if signals_reach(pid) => Some(Process { pid, start: Some(start) }),
            _ => None,
        }
    }

    /// The process a run file names, whether or not it still runs.
    pub fn recorded(file: &Path) -> Option<Process> {
        let bytes = std::fs::read(file).ok()?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let pid = u32::try_from(value["pid"].as_u64()?).ok()?;
        Some(Process { pid, start: start_in(&bytes) })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Whether this very process runs now. One that has ended and waits to be reaped does not.
    pub fn alive(&self) -> bool {
        signals_reach(self.pid)
            && match (look(self.pid), &self.start) {
                (Seen::Gone, _) => false,
                (Seen::Process { start, .. }, Some(recorded)) => start == *recorded,
                (Seen::Process { name, .. }, None) => self.pid == std::process::id() || of_nypi(&name),
                // Nothing to tell by, on a system that says nothing of its processes.
                (Seen::Unknown, _) => true,
            }
    }

    /// Send it `signal`, when it is known to be this very process right now. True when sent.
    pub fn signal(&self, signal: libc::c_int) -> bool {
        if matches!(look(self.pid), Seen::Unknown) || !self.alive() {
            return false;
        }
        let Some(pid) = plain_pid(self.pid) else { return false };
        // SAFETY: kill takes any pid and signal and reports failure through its return value.
        unsafe { libc::kill(pid, signal) == 0 }
    }
}

/// Whether the process a record names by its pid alone (a task in the ledger, the Principal's
/// status, a run file of an older NyPi) runs now: a NyPi program of this user's has that pid.
pub fn process_alive(pid: u32) -> bool {
    Process { pid, start: None }.alive()
}

/// The pid as the system takes it. `kill(0, _)` names the caller's own process group and a pid
/// past `pid_t`'s range wraps negative (another group, or every process for -1): neither is one
/// process.
fn plain_pid(pid: u32) -> Option<libc::pid_t> {
    libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0)
}

/// Whether a process with this pid exists that this user may signal. EPERM means it is another
/// user's: never one of NyPi's here.
fn signals_reach(pid: u32) -> bool {
    let Some(pid) = plain_pid(pid) else { return false };
    // SAFETY: kill with signal 0 sends nothing; it only asks whether the pid may be signalled.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Whether a program's name is one of NyPi's (`nypi`, `NyPiApp`), or this program's own.
fn of_nypi(name: &str) -> bool {
    let own = match look(std::process::id()) {
        Seen::Process { name, .. } => name,
        _ => String::new(),
    };
    name.to_ascii_lowercase().starts_with("nypi") || name == own
}

/// What the system says of a pid.
enum Seen {
    /// No process has it, or one that has ended does.
    Gone,
    /// When its process began (opaque, the same for as long as it runs), and its program's name
    /// (as it was started: the file itself may have been replaced since).
    Process { start: String, name: String },
    /// The system does not say.
    Unknown,
}

#[cfg(target_os = "macos")]
fn look(pid: u32) -> Seen {
    let Some(pid) = plain_pid(pid) else { return Seen::Gone };
    // SAFETY: an all-zero `proc_bsdinfo` is a valid value (integers and byte arrays).
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is `info`, of exactly the size given, and outlives the call.
    let read =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast::<libc::c_void>(), size) };
    if read != size {
        // With argument 0 an ended process that is not reaped yet is not found either.
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Seen::Gone,
            _ => Seen::Unknown,
        };
    }
    let name: Vec<u8> = info.pbi_comm.iter().map(|c| *c as u8).take_while(|byte| *byte != 0).collect();
    Seen::Process {
        start: format!("{}.{:06}", info.pbi_start_tvsec, info.pbi_start_tvusec),
        name: String::from_utf8_lossy(&name).into_owned(),
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn look(pid: u32) -> Seen {
    if plain_pid(pid).is_none() {
        return Seen::Gone;
    }
    let stat = match std::fs::read(format!("/proc/{pid}/stat")) {
        Ok(stat) => String::from_utf8_lossy(&stat).into_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Seen::Gone,
        // A process that ends between the open and the read.
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => return Seen::Gone,
        Err(_) => return Seen::Unknown,
    };
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    read_stat(&stat, boot.trim())
}

/// `/proc/<pid>/stat`: the name is in parentheses and may hold any character, so the fields after
/// it are counted from the last one: the state first, and the start (in ticks since the boot) the
/// twentieth.
#[cfg(any(target_os = "linux", target_os = "android", test))]
fn read_stat(stat: &str, boot: &str) -> Seen {
    let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else { return Seen::Unknown };
    let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    match (fields.first(), fields.get(19)) {
        (Some(&("Z" | "X" | "x")), _) => Seen::Gone,
        (Some(_), Some(ticks)) => {
            Seen::Process { start: format!("{boot}/{ticks}"), name: stat[open + 1..close].to_string() }
        }
        _ => Seen::Unknown,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
fn look(_pid: u32) -> Seen {
    Seen::Unknown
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

    /// A pid that another process has got since is not the recorded one: not running, and never
    /// signalled (decision D133). The same process is both.
    #[test]
    fn a_reused_pid_is_neither_running_nor_signalled() {
        let dir = tempfile::tempdir().unwrap();
        let status = ProcessStatus::<Record>::at(dir.path().join("run/node.json"));
        let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        status.write(&Record { pid: other.id(), started: now_stamp(), running: 0 }).unwrap();
        assert!(status.running().is_some(), "the process that was recorded");

        // The file as a process that had this pid before left it.
        let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(status.path()).unwrap()).unwrap();
        file[START_FIELD] = "1.000000".into();
        std::fs::write(status.path(), file.to_string()).unwrap();
        assert!(status.read().is_some() && status.running().is_none(), "its pid is another's now");
        let recorded = Process::recorded(status.path()).unwrap();
        assert!(!recorded.alive() && !recorded.signal(libc::SIGKILL));

        // A record with the pid alone: `sleep` is no program of NyPi's.
        file.as_object_mut().unwrap().remove(START_FIELD);
        std::fs::write(status.path(), file.to_string()).unwrap();
        assert!(status.running().is_none());
        assert!(!process_alive(other.id()));
        assert!(!Process::recorded(status.path()).unwrap().signal(libc::SIGKILL));
        assert!(other.try_wait().unwrap().is_none(), "nothing was sent to it");

        let process = Process::of(other.id()).unwrap();
        assert!(process.alive() && process.signal(libc::SIGKILL));
        // Ended, reaped or not, it is gone.
        let began = std::time::Instant::now();
        while process.alive() && began.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!process.alive(), "a process that ended and is not reaped does not run");
        other.wait().unwrap();
        assert!(!process.alive() && Process::of(other.id()).is_none());
    }

    /// EPERM means another user's process has the pid (pid 1 here): never one of NyPi's.
    #[test]
    fn another_users_process_is_never_ours() {
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        assert!(!process_alive(1));
        assert!(Process::of(1).is_none());
        let recorded = Process { pid: 1, start: None };
        assert!(!recorded.alive() && !recorded.signal(0));
        let dir = tempfile::tempdir().unwrap();
        let status = ProcessStatus::<Record>::at(dir.path().join("hub.json"));
        std::fs::write(status.path(), r#"{"pid":1,"started":"","running":0}"#).unwrap();
        assert!(status.read().is_some() && status.running().is_none());
    }

    /// Linux's `stat` line, with a name that holds spaces and parentheses, and an ended process.
    #[test]
    fn a_stat_line_is_read_from_its_last_parenthesis() {
        let line = |state: &str| format!("42 (a) b (c) {state} 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 777 20 21");
        match read_stat(&line("S"), "boot") {
            Seen::Process { start, name } => assert_eq!((start.as_str(), name.as_str()), ("boot/777", "a) b (c")),
            _ => panic!("a running process"),
        }
        assert!(matches!(read_stat(&line("Z"), "boot"), Seen::Gone));
        assert!(matches!(read_stat("nonsense", "boot"), Seen::Unknown));
    }
}
