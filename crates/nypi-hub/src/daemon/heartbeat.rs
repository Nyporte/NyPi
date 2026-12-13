//! The hub's heartbeat file (`run/hub.json`): written every few seconds, read by the supervisor and
//! `nypi status` to tell a hub that is there from one that is hung or gone. Its `beat` is wall-clock
//! time, which runs on while the machine sleeps: the hub beats again as soon as it sees the machine
//! woke, and the supervisor never takes a stale beat right after a wake for a hang (decision D143).

use super::*;

/// A hub whose last beat is older than this is hung or gone.
pub const STALE_SECONDS: i64 = 90;

pub(super) const BEAT_EVERY: Duration = Duration::from_secs(15);
/// How often the beat loop looks at the clocks: a wake is answered with a beat within this much
/// of the machine's awake time (decision D143).
pub(super) const BEAT_LOOK: Duration = Duration::from_secs(5);

/// Whether the hub beats at this look: the first, every `BEAT_EVERY` of awake time, and at once
/// when the clocks jumped (the machine woke, or its clock was set), so the `beat` the supervisor
/// reads is fresh again as soon as can be.
pub(super) fn beat_due(last: Option<Instant>, jumped: bool, now: Instant) -> bool {
    jumped || last.is_none_or(|at| now.saturating_duration_since(at) + BEAT_LOOK / 2 >= BEAT_EVERY)
}

/// What the hub writes every few seconds, for the supervisor and `nypi status`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Heartbeat {
    /// Matches the hub to its personal peer record after a move or a rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    /// The hub's own node, sampled with the heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<nypi_node::proto::Report>,
    pub pid: u32,
    pub started: String,
    pub beat: String,
    /// Clients attached right now.
    pub clients: usize,
    /// A run is under way.
    pub busy: bool,
    pub cwd: PathBuf,
    /// The message channels running inside the hub (decision D66), such as `telegram`.
    #[serde(default)]
    pub channels: Vec<String>,
    /// Open threads, the home thread included.
    #[serde(default)]
    pub threads: usize,
}

impl nypi_core::process_status::ProcessRecord for Heartbeat {
    fn pid(&self) -> u32 {
        self.pid
    }
}

pub(super) fn heartbeat_path(paths: &Paths) -> PathBuf {
    paths.hub_status()
}

/// The hub's status file (`ProcessStatus`, decision D126).
fn status_file(paths: &Paths) -> nypi_core::process_status::ProcessStatus<Heartbeat> {
    nypi_core::process_status::ProcessStatus::at(heartbeat_path(paths))
}

pub fn heartbeat(paths: &Paths) -> Option<Heartbeat> {
    status_file(paths).read()
}

/// The process a hub of before decision D100 recorded in `run/daemon.json`, when there is no
/// `run/hub.json`: what an upgraded supervisor still has to stop once.
pub fn legacy_pid(paths: &Paths) -> Option<u32> {
    if heartbeat_path(paths).exists() {
        return None;
    }
    let text = std::fs::read_to_string(paths.home.join("run").join("daemon.json")).ok()?;
    let beat: Heartbeat = serde_json::from_str(&text).ok()?;
    process_alive(beat.pid).then_some(beat.pid)
}

/// The hub's last heartbeat, when its very process still runs, beating or hung: never another
/// process that got its pid (decision D133).
pub fn running_heartbeat(paths: &Paths) -> Option<Heartbeat> {
    status_file(paths).running()
}

/// The hub's process now: its heartbeat's, or a pre-D100 hub's.
pub fn running_pid(paths: &Paths) -> Option<u32> {
    running_heartbeat(paths).map(|beat| beat.pid).or_else(|| legacy_pid(paths))
}

/// Whether the hub is there and beating.
pub fn alive(paths: &Paths, now: DateTime<Utc>) -> bool {
    running_heartbeat(paths).is_some_and(|beat| {
        let age = DateTime::parse_from_rfc3339(&beat.beat)
            .map(|t| (now - t.with_timezone(&Utc)).num_seconds())
            .unwrap_or(i64::MAX);
        age < STALE_SECONDS
    })
}

/// Written whole through a draft of its own and renamed, so a reader never sees half of it.
pub(super) fn write_heartbeat(paths: &Paths, beat: &Heartbeat) -> std::io::Result<()> {
    status_file(paths).write(beat)
}

/// Take away what says the hub is there, whoever put it there: for a hub known to be gone. A
/// hub taking away its own marks as it ends uses `OwnSocket` and `forget_own_heartbeat`, which
/// leave a successor's alone.
pub fn remove(paths: &Paths) {
    let _ = std::fs::remove_file(paths.hub_socket());
    let _ = std::fs::remove_file(paths.nodes_socket());
    forget_heartbeat(paths);
}

/// Drop a heartbeat whose hub is gone, so the next one is not mistaken for it. The socket
/// is left alone: binding replaces a dead one and refuses to take a live one.
pub fn forget_heartbeat(paths: &Paths) {
    let _ = std::fs::remove_file(heartbeat_path(paths));
}

/// Drop this process's heartbeat, and never a successor's: once this hub let its socket go,
/// another may already be beating in the same file.
pub(crate) fn forget_own_heartbeat(paths: &Paths) {
    status_file(paths).remove_own();
}

/// What tells one socket file from another put at the same path: its device, its inode, and
/// when its inode was made (an inode number can be given again once freed).
type FileId = (u64, u64, i64, i64);

fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).ok().map(|meta| (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()))
}

/// A socket file as this hub bound it, taken away only while it is still that very file. A hub
/// that has let its socket go may find a successor's at the same path (the successor's bind
/// replaces a dead socket file), and taking that away would leave two hubs, the successor
/// unreachable; one whose file is not this one's is left as it is.
#[derive(Clone, Debug)]
pub(crate) struct OwnSocket {
    path: PathBuf,
    id: Option<FileId>,
}

impl OwnSocket {
    /// The socket file at `path`, as it is now: read while this hub still listens on it, so it
    /// is this hub's.
    pub(crate) fn at(path: &Path) -> OwnSocket {
        OwnSocket { path: path.to_path_buf(), id: file_id(path) }
    }

    /// The socket file `listener` is bound to, as it is now.
    pub(crate) fn of(listener: &UnixListener) -> OwnSocket {
        let path = listener.local_addr().ok().and_then(|at| at.as_pathname().map(Path::to_path_buf));
        match path {
            Some(path) => OwnSocket::at(&path),
            None => OwnSocket { path: PathBuf::new(), id: None },
        }
    }

    /// Unlink the file while it is still this hub's. Done while the listener is still held, so no
    /// other hub can have bound the path meanwhile; true when it was taken away.
    pub(crate) fn remove(&self) -> bool {
        match self.id {
            Some(id) if file_id(&self.path) == Some(id) => std::fs::remove_file(&self.path).is_ok(),
            _ => false,
        }
    }
}
