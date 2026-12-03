//! The supervisor (principle B6, decisions D60, D64, D93): `nypi supervisor` is a small process
//! with no model and no session that keeps running whatever this machine is. Every round it
//! reads `instance.json`: on the hub it keeps the daemon (`nypi hub run`, which serves the board
//! in its own process, decision D127) there, starting one that is not running, killing and starting again one that hangs, and telling the
//! user when it had to (a service that keeps stopping is retried more slowly and reported as an
//! error); and it does the rounds that must not depend on the daemon being well (due schedules
//! and DMN passes, stalled and interrupted tasks, notices no channel has taken), sharing the
//! watchdog's and scheduler's locks with the daemon so nothing is reported twice. On a node it
//! keeps `nypi node run` there and does no rounds: they are the hub's. When the mode changes
//! between rounds, what the old mode ran is stopped before the new mode's services start.
//! `nypi hub up` and `nypi node up` install it as a service (a macOS LaunchAgent, or a systemd
//! user unit on Linux); the last `down` removes it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use chrono::{DateTime, Utc};
use nypi_core::config::{Paths, Settings};
use nypi_core::inspector::AlertLevel;
use nypi_core::ledger::{self, process_alive};
use nypi_core::outbox::Outbox;
use nypi_core::process_status::Process;
use serde::{Deserialize, Serialize};

use crate::notify::{self, Notice, Notifier};
use crate::{daemon, scheduler, watchdog};

pub const LABEL: &str = "dev.nypi.supervisor";
/// A supervisor whose last round is older than this is hung or gone.
const STALE_SECONDS: i64 = 180;
/// launchd starts services with a bare PATH; tools the agent runs need the usual places.
const DEFAULT_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

/// What the supervisor writes after every round, for `status` and for front ends that tell
/// the user when nothing is watching.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Heartbeat {
    pub pid: u32,
    pub started: String,
    pub last_round: String,
    pub rounds: u64,
    /// Notices raised since it started.
    pub reports: u64,
}

impl nypi_core::process_status::ProcessRecord for Heartbeat {
    fn pid(&self) -> u32 {
        self.pid
    }
}

fn heartbeat_path(paths: &Paths) -> PathBuf {
    paths.home.join("run").join("supervisor.json")
}

/// The supervisor's status file (`ProcessStatus`, decision D126). NyPi.app reads its
/// `lastRound`, as `alive` does.
fn status_file(paths: &Paths) -> nypi_core::process_status::ProcessStatus<Heartbeat> {
    nypi_core::process_status::ProcessStatus::at(heartbeat_path(paths))
}

pub fn heartbeat(paths: &Paths) -> Option<Heartbeat> {
    status_file(paths).read()
}

/// Whether a supervisor is doing its rounds right now.
pub fn alive(paths: &Paths, now: DateTime<Utc>) -> bool {
    status_file(paths).running().is_some_and(|beat| {
        let age = DateTime::parse_from_rfc3339(&beat.last_round)
            .map(|t| (now - t.with_timezone(&Utc)).num_seconds())
            .unwrap_or(i64::MAX);
        age < STALE_SECONDS
    })
}

/// A daemon that was started this long ago and has no heartbeat yet is still starting.
const STARTUP_GRACE: Duration = Duration::from_secs(60);
/// This many starts within `CRASH_WINDOW` is a daemon that keeps stopping.
const CRASH_STARTS: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(600);
/// How long to leave a daemon that keeps stopping before trying again.
const CRASH_PAUSE: Duration = Duration::from_secs(300);

/// What the supervisor sees of the daemon in one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    /// Beating.
    Alive,
    /// Its process is there but has not beaten for too long.
    Hung { pid: u32 },
    /// No process.
    Down,
}

/// What to do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// Start it (after killing `kill`, a hung one), and tell the user `say` when there is
    /// something to tell.
    Start {
        kill: Option<u32>,
        say: Option<(AlertLevel, String)>,
    },
}

/// A service the supervisor keeps running.
#[derive(Clone, Copy, Debug)]
pub struct Service {
    /// As the owner reads it at the start of a sentence.
    pub name: &'static str,
    /// What to add when telling the owner it was started again.
    pub after_restart: &'static str,
}

pub const DAEMON: Service = Service { name: "The hub", after_restart: " Any task it was on is resumed." };
/// A board in a process of its own (`nypi board`, or one an older version ran beside the hub):
/// stopped with the services, never kept (decision D127).
pub const BOARD: Service = Service { name: "The board", after_restart: "" };
pub const NODE: Service = Service { name: "This machine's node", after_restart: "" };
pub const RELAY: Service = Service { name: "The relay", after_restart: "" };

/// What the supervisor keeps running on this machine (decisions D93, D94).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Services {
    /// The daemon (which serves the board) and the hub's rounds.
    pub hub: bool,
    /// `nypi node run`.
    pub node: bool,
    /// `nypi relay run`, beside whichever of the two this machine is.
    pub relay: bool,
}

impl Services {
    pub fn any(self) -> bool {
        self.hub || self.node || self.relay
    }
}

/// What this machine runs, from its instance and `relay.enabled`: a hub runs the hub's services,
/// a node its node, and a stopped one (`down`) nothing; the relay runs beside either. A machine
/// that is neither runs the hub's, as every machine did before there were nodes, unless it runs
/// only a relay.
pub fn services(instance: Option<&nypi_mesh::instance::Instance>, relay: bool) -> Services {
    let mut services = match instance {
        None => Services { hub: !relay, ..Default::default() },
        Some(instance) if instance.down => Services::default(),
        Some(instance) if instance.is_hub() => Services { hub: true, ..Default::default() },
        Some(_) => Services { node: true, ..Default::default() },
    };
    services.relay = relay;
    services
}

/// What the supervisor remembers about keeping one service alive.
#[derive(Default)]
pub struct Kept {
    /// The process this supervisor started, kept so its exit is seen the moment it happens.
    child: Option<tokio::process::Child>,
    /// When it was started, most recent last.
    starts: Vec<Instant>,
    /// No start is tried before this.
    not_before: Option<Instant>,
    /// It was seen alive since the last start.
    seen_alive: bool,
}

impl Kept {
    /// Decide from one look at the service. The first start is not news; a start after it was
    /// seen running is; a service that keeps stopping is an error, and is then left alone for a
    /// while so a broken setup does not spin.
    pub fn decide(&mut self, service: Service, health: Health, now: Instant, log: &Path) -> Step {
        if health == Health::Alive {
            self.seen_alive = true;
            return Step::Nothing;
        }
        let starting = self.starts.last().is_some_and(|at| now.duration_since(*at) < STARTUP_GRACE);
        if (starting && !self.seen_alive) || self.not_before.is_some_and(|at| now < at) {
            return Step::Nothing;
        }
        self.starts.retain(|at| now.duration_since(*at) < CRASH_WINDOW);
        let kill = match health {
            Health::Hung { pid } => Some(pid),
            _ => None,
        };
        let what = if kill.is_some() { "stopped responding" } else { "stopped" };
        let name = service.name;
        let say = if self.starts.len() + 1 >= CRASH_STARTS {
            self.not_before = Some(now + CRASH_PAUSE);
            Some((
                AlertLevel::Error,
                format!(
                    "Failed: {name} {what} {} times in {} minutes. It was started once more; the next try is in {} \
                     minutes. Its log: {}",
                    self.starts.len(),
                    CRASH_WINDOW.as_secs() / 60,
                    CRASH_PAUSE.as_secs() / 60,
                    log.display()
                ),
            ))
        } else if self.seen_alive || kill.is_some() {
            Some((AlertLevel::Warning, format!("{name} had {what} and was started again.{}", service.after_restart)))
        } else {
            None
        };
        self.starts.push(now);
        self.seen_alive = false;
        Step::Start { kill, say }
    }

    /// A process this supervisor started is still within its startup grace: it has not been
    /// seen alive yet, but it runs and may yet be.
    fn starting(&self, now: Instant) -> bool {
        in_startup_grace(self.child.is_some(), self.starts.last().copied(), self.seen_alive, now)
    }
}

/// Whether a service started at `last_start`, still `running`, is within its startup grace.
fn in_startup_grace(running: bool, last_start: Option<Instant>, seen_alive: bool, now: Instant) -> bool {
    running && !seen_alive && last_start.is_some_and(|at| now.duration_since(at) < STARTUP_GRACE)
}

/// Whether the supervisor does the scheduler's and the watchdog's rounds itself: on the hub,
/// while no daemon is there to. A daemon it has just started is not beating yet but will do
/// them, and doing them here too would fire a schedule or raise a notice twice in its first
/// minute (round 1, above all).
fn fallback_rounds(hub: bool, daemon_alive: bool, daemon_starting: bool) -> bool {
    hub && !daemon_alive && !daemon_starting
}

/// What a background check of `update.mode` came to.
#[derive(Debug, Default)]
pub(crate) struct UpdateCheck {
    /// A new binary was put in place: this supervisor ends, to be started again on it.
    applied: bool,
    /// What to tell the user.
    told: Option<String>,
}

/// At most one piece of background work at a time, whose result a later round picks up: a
/// release server that is slow to answer must not hold up the rounds, the heartbeat, or a stop.
pub(crate) struct OneAtATime<T> {
    running: Option<tokio::task::JoinHandle<T>>,
}

impl<T> Default for OneAtATime<T> {
    fn default() -> Self {
        OneAtATime { running: None }
    }
}

impl<T: Send + 'static> OneAtATime<T> {
    fn busy(&self) -> bool {
        self.running.is_some()
    }

    /// Start `work`, unless the last one has not been picked up yet. True when it started.
    fn start(&mut self, work: impl std::future::Future<Output = T> + Send + 'static) -> bool {
        if self.busy() {
            return false;
        }
        self.running = Some(tokio::spawn(work));
        true
    }

    /// What the work came to, once it has ended; None while it runs, and when it panicked.
    async fn finished(&mut self) -> Option<T> {
        if !self.running.as_ref().is_some_and(|work| work.is_finished()) {
            return None;
        }
        self.running.take()?.await.ok()
    }

    fn abort(&mut self) {
        if let Some(work) = self.running.take() {
            work.abort();
        }
    }
}

/// What carries over between rounds.
#[derive(Default)]
pub struct State {
    /// When each condition trigger was last checked (the scheduler's own bookkeeping).
    checked: BTreeMap<String, DateTime<Utc>>,
    last_watchdog: Option<Instant>,
    daemon: Kept,
    node: Kept,
    relay: Kept,
    /// Since when every service of this machine has been up together, while an update is
    /// pending (decision D98).
    healthy_since: Option<Instant>,
    /// The supervisor ends after this round, so its service manager starts it again from the
    /// binary now installed (an update put in place, or rolled back).
    pub exit: bool,
    /// Carries out what the rounds find to do while no daemon is there to.
    jobs: Option<crate::jobs::Jobs>,
    /// The background check of `update.mode` under way, if one is (decision D98).
    update_check: OneAtATime<UpdateCheck>,
}

fn daemon_health(paths: &Paths, now: DateTime<Utc>) -> Health {
    if daemon::alive(paths, now) {
        return Health::Alive;
    }
    match daemon::running_heartbeat(paths) {
        Some(beat) => Health::Hung { pid: beat.pid },
        None => Health::Down,
    }
}

/// Start `nypi <arguments>` as a child that logs to `log_file`. It stays in this process's
/// group, so stopping the service stops it too.
fn start_service(arguments: &[String], cwd: &Path, log_file: &Path) -> anyhow::Result<tokio::process::Child> {
    if let Some(dir) = log_file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let out = std::fs::OpenOptions::new().create(true).append(true).open(log_file)?;
    tokio::process::Command::new(std::env::current_exe()?)
        .args(arguments)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .spawn()
        .with_context(|| format!("cannot start nypi {} in {}", arguments.join(" "), cwd.display()))
}

/// Resolves when a service this supervisor started exits; never when it started none.
async fn exit(kept: &mut Kept) {
    match &mut kept.child {
        Some(child) => {
            let _ = child.wait().await;
        }
        None => std::future::pending().await,
    }
}

/// Resolves when a service this supervisor started exits.
async fn any_exit(state: &mut State) {
    let State { daemon, node, relay, .. } = state;
    tokio::select! {
        _ = exit(daemon) => {}
        _ = exit(node) => {}
        _ = exit(relay) => {}
    }
}

/// How long a service has to end after SIGTERM before it is killed: one stuck (in a call, or
/// on a lock) must not keep the supervisor, an update, or a mode change waiting for good.
const STOP_PATIENCE: Duration = Duration::from_secs(10);

/// SIGTERM to a child this supervisor started, then SIGKILL when it has not ended within
/// `patience`. True when it had to be killed.
async fn stop_child(child: &mut tokio::process::Child, patience: Duration) -> bool {
    if let Some(process) = child.id().and_then(Process::of) {
        process.signal(libc::SIGTERM);
    }
    if tokio::time::timeout(patience, child.wait()).await.is_ok() {
        return false;
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
    true
}

/// Stop a service this mode no longer runs: the child this supervisor started, and one that
/// another process started (`recorded`), each signal sent only while it is still that process
/// (decision D133).
async fn stop(service: Service, kept: &mut Kept, recorded: Option<Process>, why: &str) {
    if let Some(mut child) = kept.child.take() {
        let killed = stop_child(&mut child, STOP_PATIENCE).await;
        let how = if killed { "killed, as it did not end when asked" } else { "stopped" };
        log(&format!("{} {how}: {why}", service.name));
    } else if let Some(process) = recorded.filter(|process| process.pid() != std::process::id())
        && process.signal(libc::SIGTERM)
    {
        // Gone before anything is started in its place: a new daemon must find its socket free.
        for _ in 0..100 {
            if !process.alive() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        process.signal(libc::SIGKILL);
        log(&format!("{} (pid {}) stopped: {why}", service.name, process.pid()));
    }
    *kept = Kept::default();
}

/// A board serving from a process of its own (`run/board.json` naming a process other than the
/// daemon's): one `nypi board` started, or one an older version kept beside the hub.
fn board_of_its_own(paths: &Paths) -> Option<u32> {
    let serving = nypi_board::running(paths)?;
    (Some(serving.pid) != daemon::running_pid(paths)).then_some(serving.pid)
}

/// The running processes of this machine's services as their own files record them: those this
/// supervisor started, and those an earlier one did. Each is that process from here on, whatever
/// gets its pid later.
fn recorded(paths: &Paths) -> [Option<Process>; 4] {
    [
        // A hub of before decision D100 recorded itself in `run/daemon.json`.
        daemon::running_pid(paths),
        board_of_its_own(paths),
        crate::node::running(paths).map(|status| status.pid),
        nypi_mesh::relay::running(paths),
    ]
    .map(|pid| pid.and_then(Process::of))
}

/// Stop every service of this machine (decision D99): the children this supervisor started, and
/// the processes an earlier supervisor left running, which its own children are not. An update
/// is not in place until nothing of the old binary runs.
async fn stop_everything(paths: &Paths, state: &mut State, why: &str) {
    let [daemon, board, node, relay] = recorded(paths);
    stop(DAEMON, &mut state.daemon, daemon, why).await;
    stop(BOARD, &mut Kept::default(), board, why).await;
    stop(NODE, &mut state.node, node, why).await;
    stop(RELAY, &mut state.relay, relay, why).await;
}

fn node_health(paths: &Paths) -> Health {
    match crate::node::running(paths) {
        Some(_) => Health::Alive,
        None => Health::Down,
    }
}

fn relay_health(paths: &Paths) -> Health {
    match nypi_mesh::relay::running(paths) {
        Some(_) => Health::Alive,
        None => Health::Down,
    }
}

/// How long a hung service killed with SIGKILL has to be gone before its replacement starts.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// SIGKILL a hung service and wait, up to `patience`, until it is gone: its socket and port
/// (`hub.sock`, the board's) must be free before its replacement binds them, and a child of this
/// supervisor must be reaped, since a zombie still counts as alive. True when it is gone.
async fn kill_and_wait(kept: &mut Kept, pid: u32, patience: Duration) -> bool {
    if let Some(child) = kept.child.as_mut().filter(|child| child.id() == Some(pid)) {
        let _ = child.start_kill();
        let reaped = tokio::time::timeout(patience, child.wait()).await.is_ok();
        if reaped {
            kept.child = None;
        }
        return reaped;
    }
    let Some(process) = Process::of(pid) else { return true };
    process.signal(libc::SIGKILL);
    let began = Instant::now();
    while process.alive() {
        if began.elapsed() >= patience {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    true
}

/// Keep one service there: look, decide, act. Returns what the user should hear.
async fn keep(
    service: Service,
    kept: &mut Kept,
    enabled: bool,
    health: impl FnOnce() -> Health,
    log_file: &Path,
    start: impl FnOnce() -> anyhow::Result<tokio::process::Child>,
) -> Option<(AlertLevel, String)> {
    let name = service.name;
    if let Some(child) = &mut kept.child
        && let Ok(Some(status)) = child.try_wait()
    {
        log(&format!("{name} exited ({status})"));
        kept.child = None;
    }
    if !enabled {
        return None;
    }
    let Step::Start { kill, say } = kept.decide(service, health(), Instant::now(), log_file) else { return None };
    if let Some(pid) = kill {
        log(&format!("{name} (pid {pid}) is not responding; killing it"));
        if !kill_and_wait(kept, pid, KILL_WAIT).await {
            log(&format!("{name} (pid {pid}) is still there after SIGKILL; starting anyway"));
        }
    }
    match start() {
        Ok(child) => {
            log(&format!("{name} started (pid {})", child.id().unwrap_or_default()));
            kept.child = Some(child);
            say
        }
        Err(error) => {
            log(&format!("{name} not started: {error:#}"));
            Some((AlertLevel::Error, format!("Failed: {name} could not be started: {error:#}")))
        }
    }
}

const MODE_CHANGED: &str = "this machine's mode changed";

/// Stop what this machine's mode no longer runs, before anything of the new mode starts.
async fn stop_others(paths: &Paths, wanted: Services, state: &mut State) {
    if !wanted.hub {
        let daemon = daemon::running_pid(paths).and_then(Process::of);
        if state.daemon.child.is_some() || daemon.is_some() {
            stop(DAEMON, &mut state.daemon, daemon, MODE_CHANGED).await;
        }
        if let Some(board) = board_of_its_own(paths).and_then(Process::of) {
            stop(BOARD, &mut Kept::default(), Some(board), MODE_CHANGED).await;
        }
    }
    if !wanted.node {
        let node = crate::node::running(paths).and_then(|status| Process::of(status.pid));
        if state.node.child.is_some() || node.is_some() {
            stop(NODE, &mut state.node, node, MODE_CHANGED).await;
        }
    }
    if !wanted.relay {
        let relay = nypi_mesh::relay::running(paths).and_then(Process::of);
        if state.relay.child.is_some() || relay.is_some() {
            stop(RELAY, &mut state.relay, relay, MODE_CHANGED).await;
        }
    }
}

/// Keep this mode's services there.
async fn keep_services(
    paths: &Paths,
    settings: &Settings,
    wanted: Services,
    state: &mut State,
) -> Vec<(AlertLevel, String)> {
    let home = dirs::home_dir().unwrap_or_else(|| paths.home.clone());
    let daemon_log = daemon::log_path(paths);
    let daemon = keep(
        DAEMON,
        &mut state.daemon,
        wanted.hub && settings.hub.enabled,
        || daemon_health(paths, Utc::now()),
        &daemon_log,
        || {
            // A dead daemon's heartbeat must not be read as the new one's.
            daemon::forget_heartbeat(paths);
            let run = ["hub".to_string(), "run".to_string()];
            start_service(&run, &daemon::working_dir(settings.hub.cwd.as_deref()), &daemon_log)
        },
    )
    .await;
    let node_log = paths.home.join("logs").join("node.log");
    let node = keep(
        NODE,
        &mut state.node,
        wanted.node,
        || node_health(paths),
        &node_log,
        || start_service(&["node".to_string(), "run".to_string()], &home, &node_log),
    )
    .await;
    let relay_log = paths.home.join("logs").join("relay.log");
    let relay = keep(
        RELAY,
        &mut state.relay,
        wanted.relay,
        || relay_health(paths),
        &relay_log,
        || start_service(&["relay".to_string(), "run".to_string()], &home, &relay_log),
    )
    .await;
    daemon.into_iter().chain(node).chain(relay).collect()
}

/// Whether every service this machine runs is up now.
fn all_alive(paths: &Paths, settings: &Settings, wanted: Services) -> bool {
    let daemon = !(wanted.hub && settings.hub.enabled) || daemon_health(paths, Utc::now()) == Health::Alive;
    let node = !wanted.node || node_health(paths) == Health::Alive;
    let relay = !wanted.relay || relay_health(paths) == Health::Alive;
    daemon && node && relay
}

/// A pending update this round: wait, confirm it, or roll it back and end the supervisor.
pub(crate) async fn watch_update(
    paths: &Paths,
    settings: &Settings,
    wanted: Services,
    state: &mut State,
    pending: &crate::update::Pending,
) -> Option<(&'static str, AlertLevel, String)> {
    let now = Instant::now();
    state.healthy_since = match all_alive(paths, settings, wanted) {
        true => Some(state.healthy_since.unwrap_or(now)),
        false => None,
    };
    let crashed = [&state.daemon, &state.node, &state.relay].iter().any(|kept| kept.starts.len() >= CRASH_STARTS);
    let up = state.healthy_since.map(|since| now.duration_since(since));
    let verdict = crate::update::verdict(pending, Utc::now(), up, crashed);
    if verdict == crate::update::Verdict::Wait {
        return None;
    }
    // Acted on alone, and only on the update that was judged: one put in place since by hand is
    // judged from its own start.
    let held = crate::update::changing(paths)?;
    if crate::update::pending(paths).as_ref() != Some(pending) {
        return None;
    }
    match verdict {
        crate::update::Verdict::Wait => None,
        crate::update::Verdict::Confirm => {
            crate::update::confirm(&held, paths);
            state.healthy_since = None;
            log(&format!("the update to {} stayed up; it is kept", pending.to_version));
            pending.automatic.then(|| {
                ("update", AlertLevel::Notice, format!("NyPi {} is in place and running.", pending.to_version))
            })
        }
        crate::update::Verdict::RollBack if crate::update::can_roll_back(paths) => {
            stop_everything(paths, state, "an update did not stay up").await;
            match crate::update::roll_back_failed(&held, paths).await {
                Ok(said) => {
                    log(&said);
                    state.exit = true;
                    Some(("update", AlertLevel::Error, said))
                }
                Err(error) => {
                    Some(("update", AlertLevel::Error, format!("Failed: the rollback did not work: {error:#}")))
                }
            }
        }
        crate::update::Verdict::RollBack => {
            crate::update::clear_pending(paths);
            Some((
                "update",
                AlertLevel::Error,
                format!(
                    "Failed: the update to {} did not stay healthy, and there is no previous binary to put back.",
                    pending.to_version
                ),
            ))
        }
    }
}

/// Whether the Principal, as its process (still alive) last wrote, has an activation running,
/// suspended, or waiting to run. `principal/status.json` holds the status inside its writer's
/// pid and time; a status whose writer is gone has nothing running.
fn principal_busy(saved: Option<&nypi_core::principal::SavedStatus>) -> bool {
    saved.is_some_and(|saved| {
        let status = &saved.status;
        status.active.is_some() || !status.suspended.is_empty() || !status.queued.is_empty()
    })
}

/// Whether this machine is idle enough to be updated unasked: no activation of the Principal,
/// no task running, no call or coding harness under way on its node.
fn idle(paths: &Paths) -> bool {
    let principal = principal_busy(nypi_core::principal::saved_status(paths).as_ref());
    let tasks_running = ledger::Ledger::new(paths.ledger())
        .load()
        .values()
        .any(|task| task.state == ledger::TaskState::Running && process_alive(task.pid));
    let calls = crate::node::running(paths).map_or(0, |status| status.running);
    !principal && !tasks_running && calls == 0
}

/// How long one background check may take, its download included, before it is given up.
const CHECK_LIMIT: Duration = Duration::from_secs(120);

/// Start the background check of `update.mode` (decision D98), unless one is under way. It runs
/// beside the rounds; a later round picks up what it came to (`take_update_check`).
fn start_update_check(paths: &Paths, settings: &Settings, state: &mut State) {
    let (paths, settings) = (paths.clone(), settings.clone());
    state.update_check.start(async move {
        let Ok(updater) = crate::update::Updater::new(&paths, &settings) else { return UpdateCheck::default() };
        let told = std::sync::Mutex::new(None);
        let checking = crate::update::background(
            &paths,
            &settings,
            &updater,
            || idle(&paths),
            async |text: String| {
                *told.lock().unwrap() = Some(text);
            },
        );
        let applied = tokio::time::timeout(CHECK_LIMIT, checking).await.unwrap_or(false);
        UpdateCheck { applied, told: told.into_inner().unwrap() }
    });
}

/// What a background check that has ended came to: a new binary put in place stops every
/// service and ends this supervisor, to be started again on it.
async fn take_update_check(paths: &Paths, state: &mut State) -> Option<(&'static str, AlertLevel, String)> {
    let checked = state.update_check.finished().await?;
    if checked.applied {
        log("an update was put in place; the supervisor starts again on it");
        stop_everything(paths, state, "an update was put in place").await;
        state.exit = true;
    }
    checked.told.map(|text| ("update", AlertLevel::Notice, text))
}

/// One round: fire what is due, check the ledger when its interval has passed, post what was
/// found, and send again what is still open. Returns what was raised, for the log.
pub async fn round(
    paths: &Paths,
    settings: &Settings,
    notifier: Option<&Notifier>,
    state: &mut State,
) -> Vec<(&'static str, AlertLevel, String)> {
    let mut raised = Vec::new();
    raised.extend(take_update_check(paths, state).await);
    if state.exit {
        // A new binary is in place and everything is stopped: nothing more is started or fired
        // by this supervisor; the next one, on the new binary, takes over.
        return post(paths, notifier, raised).await;
    }
    let wanted = services(nypi_mesh::instance::Instance::load(paths).as_ref(), settings.relay.enabled);
    stop_others(paths, wanted, state).await;
    // A check under way may have just put a binary in place: what comes next is for the round
    // that picks up its result, not for the pending note it left.
    let checking = state.update_check.busy();
    if !checking {
        restart_on_new_binary(paths, state).await;
    }
    for (level, message) in keep_services(paths, settings, wanted, state).await {
        raised.push(("supervisor", level, message));
    }
    // A new binary put in place (decision D98): confirmed once everything stays up, put back
    // when it does not.
    match crate::update::pending(paths) {
        _ if checking => {}
        Some(pending) => {
            if let Some(said) = watch_update(paths, settings, wanted, state, &pending).await {
                raised.push(said);
            }
        }
        None => {
            state.healthy_since = None;
            if wanted.any() {
                start_update_check(paths, settings, state);
            }
        }
    }
    // The scheduler and the watchdog are modules of the daemon. The supervisor does their rounds
    // only on the hub, while no daemon is there (it is off, down, or hung) and none it started is
    // still starting, and then carries out here what they find to do. A node does none: the
    // stores are the hub's.
    let daemon_alive = daemon::alive(paths, Utc::now());
    if fallback_rounds(wanted.hub, daemon_alive, state.daemon.starting(Instant::now())) {
        let jobs =
            state.jobs.get_or_insert_with(|| crate::jobs::Jobs::here(paths, nypi_core::pulse::PulseBus::new())).clone();
        let fired = scheduler::run_once(paths, &settings.dmn, &mut state.checked, None);
        let fired = tokio::time::timeout(watchdog::ROUND_LIMIT, fired).await.unwrap_or_default();
        raised.extend(fired.reports.into_iter().map(|(level, message)| ("scheduler", level, message)));
        fired.orders.into_iter().for_each(|order| jobs.take(order));
        let interval = Duration::from_secs(settings.watchdog.interval_seconds.max(5));
        if settings.watchdog.enabled && state.last_watchdog.is_none_or(|at| at.elapsed() >= interval) {
            state.last_watchdog = Some(Instant::now());
            let found = watchdog::run_once(paths, &settings.watchdog);
            let found = tokio::time::timeout(watchdog::ROUND_LIMIT, found).await.unwrap_or_default();
            raised.extend(found.reports.into_iter().map(|(level, message)| ("watchdog", level, message)));
            found.orders.into_iter().for_each(|order| jobs.take(order));
        }
    }
    post(paths, notifier, raised).await
}

/// Post what a round raised, send again what is still open, and hand it back for the log.
async fn post(
    paths: &Paths,
    notifier: Option<&Notifier>,
    raised: Vec<(&'static str, AlertLevel, String)>,
) -> Vec<(&'static str, AlertLevel, String)> {
    for (source, level, message) in &raised {
        let notice = Notice { source, level: *level, text: message, task: None, shown_in: None };
        notify::post(paths, notifier, notice).await;
    }
    notify::flush(paths, notifier).await;
    raised
}

/// Run until stopped. Settings are read again every round, so a channel added to
/// `settings.json` takes effect without a restart.
pub async fn run(paths: &Paths, cwd: &Path) -> anyhow::Result<i32> {
    // A new binary that keeps the supervisor itself from getting to its rounds (it fails or panics
    // before them) is put back here, before anything else it does (decision D99).
    if let Some(said) = guard_starts(paths).await {
        log(&said);
        // Here too, and not only by the note `must_restart` reads: the binary put back may be of
        // before there was one.
        stop_everything(paths, &mut State::default(), "an update was rolled back").await;
        let settings = Settings::load(paths, cwd).unwrap_or_default();
        let notifier = Notifier::from_settings(&settings, paths, cwd, true);
        let notice = Notice { source: "update", level: AlertLevel::Error, text: &said, task: None, shown_in: None };
        notify::post(paths, notifier.as_ref(), notice).await;
        notify::flush(paths, notifier.as_ref()).await;
        return Ok(75);
    }
    let started = nypi_core::process_status::now_stamp();
    let mut beat =
        Heartbeat { pid: std::process::id(), started: started.clone(), last_round: started, rounds: 0, reports: 0 };
    if alive(paths, Utc::now()) {
        let other = heartbeat(paths).map(|b| b.pid).unwrap_or_default();
        println!("A supervisor is already running (pid {other}); this one exits.");
        return Ok(0);
    }
    log(&format!("supervisor started (pid {}), home {}", beat.pid, paths.home.display()));
    let _ = write_heartbeat(paths, &beat);
    let mut state = State::default();
    let mut ticks = tokio::time::interval(scheduler::CHECK_EVERY);
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        tokio::select! {
            _ = ticks.tick() => {}
            // The daemon (and the board it serves) went away: do not wait for the next round to
            // bring it back.
            _ = any_exit(&mut state) => {}
            _ = terminate.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
        }
        // A settings file that does not parse must not stop the watching; say so and go on.
        let settings = crate::settings_with_keys(paths, cwd).unwrap_or_else(|error| {
            log(&format!("settings: {error:#}; using defaults this round"));
            let defaults = Settings::default();
            defaults.use_env_files(paths);
            defaults
        });
        let notifier = Notifier::from_settings(&settings, paths, cwd, true);
        for (source, level, message) in round(paths, &settings, notifier.as_ref(), &mut state).await {
            beat.reports += 1;
            log(&format!("{source} [{level:?}] {}", message.split_whitespace().collect::<Vec<_>>().join(" ")));
        }
        beat.rounds += 1;
        beat.last_round = nypi_core::process_status::now_stamp();
        if let Err(error) = write_heartbeat(paths, &beat) {
            log(&format!("heartbeat not written: {error}"));
        }
        // A new binary is in place, or the old one back: end, and be started again on it.
        if state.exit {
            log("supervisor stops, to be started again on the binary now installed");
            let _ = std::fs::remove_file(heartbeat_path(paths));
            return Ok(75);
        }
    }
    // A check under way is dropped, not waited for: it changes nothing until its swap, which is
    // renames done in one go between two of its waits.
    state.update_check.abort();
    // What the supervisor runs goes with it, an earlier supervisor's processes too: a stopped
    // service must not leave Lucia running with nothing to watch her. A task she was on is
    // resumed at the next start.
    stop_everything(paths, &mut state, "the supervisor stopped").await;
    log("supervisor stopped");
    let _ = std::fs::remove_file(heartbeat_path(paths));
    Ok(0)
}

/// A new binary in place (decision D99), or the old one back (decision D133): what still runs the
/// other, started by this supervisor or an earlier one (which `kickstart -k` kills without its
/// services), is stopped once, so what starts next, and what is judged healthy, is the binary
/// installed; an update's clock starts again from here. True when it stopped them.
pub(crate) async fn restart_on_new_binary(paths: &Paths, state: &mut State) -> bool {
    let unseen = || crate::update::pending(paths).filter(|pending| !pending.restarted);
    if unseen().is_none() && !crate::update::must_restart(paths) {
        return false;
    }
    let Some(_held) = crate::update::changing(paths) else { return false };
    let why = match crate::update::must_restart(paths) {
        true => "an update was rolled back; it starts again on the binary before it",
        false => "an update was put in place; it starts again on the new binary",
    };
    stop_everything(paths, state, why).await;
    crate::update::restarted(paths);
    if let Some(mut pending) = unseen() {
        pending.restarted = true;
        pending.started_at = Utc::now().to_rfc3339();
        crate::update::save_pending(paths, &pending);
    }
    state.healthy_since = None;
    true
}

/// How many starts of the supervisor a pending update gets before it is put back: the first
/// start on the new binary, and two more for a service manager's own retries.
pub const PENDING_STARTS: u32 = 3;

/// Count this start against a pending update; past `PENDING_STARTS` with a previous binary to
/// go back to, put it back. What to tell the user then.
pub async fn guard_starts(paths: &Paths) -> Option<String> {
    let held = crate::update::changing(paths)?;
    let mut pending = crate::update::pending(paths)?;
    pending.supervisor_starts += 1;
    crate::update::save_pending(paths, &pending);
    if pending.supervisor_starts <= PENDING_STARTS || !crate::update::can_roll_back(paths) {
        return None;
    }
    crate::update::roll_back_failed(&held, paths).await.ok()
}

/// Written whole through a draft of its own and renamed, so a reader never sees half of it.
fn write_heartbeat(paths: &Paths, beat: &Heartbeat) -> std::io::Result<()> {
    status_file(paths).write(beat)
}

/// One timestamped line on stdout, which launchd sends to `logs/supervisor.log`.
fn log(line: &str) {
    println!("{} {line}", Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
}

fn plist_path() -> anyhow::Result<PathBuf> {
    let home = dirs::home_dir().context("no home directory")?;
    Ok(home.join("Library").join("LaunchAgents").join(format!("{LABEL}.plist")))
}

/// The systemd user unit's file on Linux.
fn unit_path() -> anyhow::Result<PathBuf> {
    let home = dirs::home_dir().context("no home directory")?;
    Ok(home.join(".config").join("systemd").join("user").join("nypi-supervisor.service"))
}

/// Whether the supervisor's service is installed for this user.
pub fn installed() -> bool {
    let file = if cfg!(target_os = "macos") { plist_path() } else { unit_path() };
    file.is_ok_and(|path| path.exists())
}

/// The systemd user unit: started with the user's session, restarted whenever it exits. Only
/// `PATH` (and `NYPI_HOME` when it is not the default) go into its environment.
pub fn unit(binary: &Path, working_dir: &Path, path_env: &str, nypi_home: Option<&Path>) -> String {
    let nypi_home = nypi_home.map(|home| format!("Environment=NYPI_HOME={}\n", home.display())).unwrap_or_default();
    format!(
        "[Unit]\nDescription=NyPi supervisor: keeps this machine's hub or node running\nAfter=network-online.target\n\n\
         [Service]\nExecStart={binary} supervisor\nWorkingDirectory={working_dir}\nEnvironment=PATH={path_env}\n\
         {nypi_home}Restart=always\nRestartSec=10\n\n[Install]\nWantedBy=default.target\n",
        binary = binary.display(),
        working_dir = working_dir.display(),
    )
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The LaunchAgent: start at login, restart when it exits, log to one file. Only `PATH` (and
/// `NYPI_HOME` when it is not the default) go into its environment; keys come from the env
/// files, as for every NyPi process. With `bundle`, the binary is NyPi.app's (decision D103) and
/// the agent names the app, so macOS lists it under NyPi, with its icon, in Login Items.
pub fn plist(
    binary: &Path,
    working_dir: &Path,
    log: &Path,
    path_env: &str,
    nypi_home: Option<&Path>,
    bundle: bool,
) -> String {
    let nypi_home = nypi_home
        .map(|home| format!("<key>NYPI_HOME</key><string>{}</string>", xml(&home.display().to_string())))
        .unwrap_or_default();
    let associated = if bundle {
        format!(
            "\n  <key>AssociatedBundleIdentifiers</key><array><string>{}</string></array>",
            nypi_core::protected::APP_BUNDLE_ID
        )
    } else {
        String::new()
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{binary}</string><string>supervisor</string></array>
  <key>WorkingDirectory</key><string>{working_dir}</string>
  <key>EnvironmentVariables</key><dict><key>PATH</key><string>{path_env}</string>{nypi_home}</dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ThrottleInterval</key><integer>10</integer>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>{associated}
</dict>
</plist>
"#,
        binary = xml(&binary.display().to_string()),
        working_dir = xml(&working_dir.display().to_string()),
        path_env = xml(path_env),
        log = xml(&log.display().to_string()),
    )
}

fn launchctl(args: &[&str]) -> anyhow::Result<std::process::Output> {
    std::process::Command::new("launchctl").args(args).output().context("cannot run launchctl")
}

fn domain() -> String {
    // SAFETY: getuid has no preconditions and cannot fail.
    format!("gui/{}", unsafe { libc::getuid() })
}

/// Whether `up` may install a service: `NYPI_SERVICE=off` keeps it from doing so (tests, and
/// machines whose service manager runs `nypi supervisor` itself).
pub fn service_wanted() -> bool {
    std::env::var("NYPI_SERVICE").map(|value| value != "off").unwrap_or(true)
}

/// The NyPi.app bundle `current_exe` is the `nypi` of (decision D103): the supervisor then runs
/// that binary where it is. None for a binary outside a bundle (a `cargo build`), which is copied
/// to `~/.nypi/bin/nypi` as before even when an app is installed: running a rebuilt binary's `up`
/// is how a developer puts it in place.
pub fn macos_app_bundle(current_exe: &Path) -> Option<PathBuf> {
    nypi_core::protected::bundle_of(current_exe)
}

/// Point `link` at `program` as a symbolic link, in one rename: whoever runs `link` meanwhile
/// gets the old file or the new link, never neither.
pub fn link_to(program: &Path, link: &Path) -> std::io::Result<()> {
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let draft = link.with_extension("link");
    let _ = std::fs::remove_file(&draft);
    std::os::unix::fs::symlink(program, &draft)?;
    std::fs::rename(&draft, link)
}

/// The links an app bundle's `nypi` is run by (decision D103): `~/.nypi/bin/nypi`, and
/// `~/.local/bin/nypi` when that folder exists (the installer makes it).
pub fn link_binaries(paths: &Paths, program: &Path, user_bin: Option<&Path>) -> std::io::Result<()> {
    link_to(program, &crate::update::binary(paths))?;
    if let Some(dir) = user_bin.filter(|dir| dir.is_dir()) {
        link_to(program, &dir.join("nypi"))?;
    }
    Ok(())
}

/// `~/.local/bin`, where the installer links `nypi` from.
pub fn user_bin() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".local").join("bin"))
}

/// Write the LaunchAgent for `program` without loading it (decision D103): after an update put
/// NyPi.app in place, the next login loads it naming the app, while the agent loaded now goes
/// on through `~/.nypi/bin/nypi`, which links to the app. Nothing on Linux, in tests, or when no
/// agent is installed.
pub fn refresh_plist(paths: &Paths, program: &Path, bundle: bool) -> anyhow::Result<()> {
    if !cfg!(target_os = "macos") || cfg!(test) || !service_wanted() || !installed() {
        return Ok(());
    }
    write_plist(paths, program, bundle).map(|_| ())
}

fn write_plist(paths: &Paths, program: &Path, bundle: bool) -> anyhow::Result<PathBuf> {
    let log = paths.home.join("logs").join("supervisor.log");
    let working_dir = dirs::home_dir().context("no home directory")?;
    let path_env = std::env::var("PATH").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| DEFAULT_PATH.into());
    let nypi_home = std::env::var_os("NYPI_HOME").map(|_| paths.home.clone());
    let plist_file = plist_path()?;
    if let Some(dir) = plist_file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&plist_file, plist(program, &working_dir, &log, &path_env, nypi_home.as_deref(), bundle))?;
    Ok(plist_file)
}

/// Start NyPi.app in the menu bar (decision D103), when it does not run yet: `up` was typed in a
/// terminal of this login session, whose service domain the agent was just loaded into.
fn open_app_quietly(paths: &Paths, app: &Path) {
    if cfg!(test) || nypi_hub::notify::app_running(&paths.home) {
        return;
    }
    let _ = std::process::Command::new("open")
        .args(["-g", "-a"])
        .arg(app)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Copy this binary to `~/.nypi/bin/nypi` (a path that survives `cargo clean`) and install the
/// supervisor as this user's service: a LaunchAgent on macOS, a systemd user unit on Linux.
/// Installing again replaces it, which is how a rebuilt NyPi is put in place. A binary inside
/// NyPi.app is not copied (decision D103): the agent runs it in the bundle, and
/// `~/.nypi/bin/nypi` and `~/.local/bin/nypi` link to it.
pub fn install(paths: &Paths) -> anyhow::Result<()> {
    if !service_wanted() {
        return Ok(());
    }
    // Held while the binary and the service change, so no update is put in place half way.
    let _held = crate::update::changing_now(paths)?;
    let binary = paths.home.join("bin").join("nypi");
    let log = paths.home.join("logs").join("supervisor.log");
    let current = std::env::current_exe()?;
    for dir in [binary.parent(), log.parent()].into_iter().flatten() {
        std::fs::create_dir_all(dir)?;
    }
    let bundle = if cfg!(target_os = "macos") { macos_app_bundle(&current) } else { None };
    let program = match &bundle {
        Some(app) => {
            let program = app.join("Contents").join("MacOS").join("nypi");
            link_binaries(paths, &program, user_bin().as_deref())
                .with_context(|| format!("cannot link {} to {}", binary.display(), program.display()))?;
            program
        }
        None => {
            if current.canonicalize().ok() != binary.canonicalize().ok() {
                // Replace, never write into, a binary that may be running.
                let staged = binary.with_extension(format!("new-{}", uuid::Uuid::new_v4().simple()));
                let placed = std::fs::copy(&current, &staged)
                    .with_context(|| format!("cannot copy {}", current.display()))
                    .and_then(|_| Ok(std::fs::rename(&staged, &binary)?));
                if placed.is_err() {
                    let _ = std::fs::remove_file(&staged);
                }
                placed?;
            }
            binary.clone()
        }
    };
    let working_dir = dirs::home_dir().context("no home directory")?;
    let path_env = std::env::var("PATH").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| DEFAULT_PATH.into());
    let nypi_home = std::env::var_os("NYPI_HOME").map(|_| paths.home.clone());
    if cfg!(target_os = "macos") {
        let plist_file = write_plist(paths, &program, bundle.is_some())?;
        let domain = domain();
        let service = format!("{domain}/{LABEL}");
        if launchctl(&["bootout", &service]).is_ok_and(|out| out.status.success()) {
            // launchd tears the old supervisor down asynchronously while it stops its children;
            // bootstrapping before the label leaves the domain fails with EIO.
            for _ in 0..60 {
                if !launchctl(&["print", &service]).is_ok_and(|out| out.status.success()) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        let plist_arg = plist_file.display().to_string();
        let mut started = launchctl(&["bootstrap", &domain, &plist_arg])?;
        for _ in 0..6 {
            if started.status.success() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            started = launchctl(&["bootstrap", &domain, &plist_arg])?;
        }
        if !started.status.success() {
            anyhow::bail!("launchctl bootstrap failed: {}", String::from_utf8_lossy(&started.stderr).trim());
        }
        if let Some(app) = &bundle {
            open_app_quietly(paths, app);
        }
    } else {
        let unit_file = unit_path()?;
        if let Some(dir) = unit_file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&unit_file, unit(&binary, &working_dir, &path_env, nypi_home.as_deref()))?;
        start_unit(systemctl)?;
        let user = std::env::var("USER").unwrap_or_else(|_| "<user>".into());
        println!("To keep it running while you are logged out: loginctl enable-linger {user}");
    }
    Ok(())
}

/// Load the unit just written, enable it, and start it: `restart` starts one that is not running,
/// and an active one runs on the binary just put in place, which `enable --now` would leave on
/// the old one (decision D133). `systemctl` is handed in so tests run none.
fn start_unit(mut systemctl: impl FnMut(&[&str]) -> anyhow::Result<std::process::Output>) -> anyhow::Result<()> {
    systemctl(&["daemon-reload"])?;
    for action in ["enable", "restart"] {
        let done = systemctl(&[action, "nypi-supervisor.service"])?;
        if !done.status.success() {
            anyhow::bail!("systemctl --user {action} failed: {}", String::from_utf8_lossy(&done.stderr).trim());
        }
    }
    Ok(())
}

fn systemctl(args: &[&str]) -> anyhow::Result<std::process::Output> {
    std::process::Command::new("systemctl").arg("--user").args(args).output().context("cannot run systemctl --user")
}

/// Start the supervisor's service again (after `nypi update` put a new binary in place): it
/// stops what it ran, and starts it again from the binary now installed. Nothing when no service
/// is installed.
pub fn restart() -> anyhow::Result<()> {
    if !service_wanted() || !installed() {
        return Ok(());
    }
    let done = if cfg!(target_os = "macos") {
        launchctl(&["kickstart", "-k", &format!("{}/{LABEL}", domain())])?
    } else {
        systemctl(&["restart", "nypi-supervisor.service"])?
    };
    anyhow::ensure!(
        done.status.success(),
        "the supervisor was not restarted: {}",
        String::from_utf8_lossy(&done.stderr).trim()
    );
    Ok(())
}

/// `restart`, after `nypi update rollback` put the old binary back. The supervisor then started
/// stops what still runs the version that went (`restart_on_new_binary`), except when the binary
/// put back is of before decision D133: those that ran before the restart are told to end here
/// too, and it starts them again.
pub fn restart_rolled_back(paths: &Paths) -> anyhow::Result<()> {
    let before = recorded(paths);
    restart()?;
    if service_wanted() && installed() {
        term(before);
    }
    Ok(())
}

/// Stop the supervisor's service and remove it; what it ran stops with it.
pub fn uninstall(paths: &Paths) -> anyhow::Result<()> {
    if !service_wanted() {
        return Ok(());
    }
    if cfg!(target_os = "macos") {
        let _ = launchctl(&["bootout", &format!("{}/{LABEL}", domain())]);
        let _ = std::fs::remove_file(plist_path()?);
    } else {
        let _ = systemctl(&["disable", "--now", "nypi-supervisor.service"]);
        let _ = std::fs::remove_file(unit_path()?);
        let _ = systemctl(&["daemon-reload"]);
    }
    // A service that outlived its supervisor (it was killed, not stopped) goes too.
    term_recorded(paths);
    Ok(())
}

/// SIGTERM to every service of this machine its own file records as running: the daemon, a board
/// of its own process, the node, and the relay.
fn term_recorded(paths: &Paths) {
    term(recorded(paths));
}

fn term(processes: [Option<Process>; 4]) {
    for process in processes.into_iter().flatten().filter(|process| process.pid() != std::process::id()) {
        process.signal(libc::SIGTERM);
    }
}

/// What `nypi status` says of the supervisor and the services on this machine.
pub fn report(paths: &Paths) -> Vec<String> {
    let now = Utc::now();
    let mut lines = Vec::new();
    lines.push(match (heartbeat(paths), alive(paths, now)) {
        (Some(beat), true) => format!(
            "Supervisor: running (pid {}), {} round(s), last at {} UTC{}.",
            beat.pid,
            beat.rounds,
            beat.last_round.get(11..19).unwrap_or_default(),
            if installed() { ", installed as a service" } else { "" }
        ),
        (_, false) if installed() => "Supervisor: installed but NOT running.".into(),
        _ => "Supervisor: not running (nypi hub up or nypi node up starts it).".into(),
    });
    let open = Outbox::new(paths.outbox()).open().len();
    if open > 0 {
        lines.push(format!("{open} notice(s) have not reached you: nypi notices"));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_core::process_status::ProcessStatus;

    /// The Linux service (decision D93): a systemd user unit that runs the supervisor and is
    /// started again whenever it exits.
    #[test]
    fn the_linux_service_restarts_the_supervisor() {
        let unit = unit(Path::new("/home/u/.nypi/bin/nypi"), Path::new("/home/u"), "/usr/bin:/bin", None);
        assert!(unit.contains("ExecStart=/home/u/.nypi/bin/nypi supervisor"), "{unit}");
        assert!(unit.contains("Restart=always") && unit.contains("WantedBy=default.target"));
        assert!(!unit.contains("NYPI_HOME"));
        let other = unit_for_home();
        assert!(other.contains("Environment=NYPI_HOME=/srv/nypi"), "{other}");
    }

    /// Decision D103: with NyPi.app the LaunchAgent runs the bundle's `nypi` and names the app,
    /// so Login Items shows NyPi; a plain binary's agent names no app.
    #[test]
    fn the_launch_agent_of_an_app_names_the_app() {
        let program = Path::new("/Applications/NyPi.app/Contents/MacOS/nypi");
        let text =
            plist(program, Path::new("/Users/u"), Path::new("/Users/u/.nypi/logs/s.log"), "/usr/bin", None, true);
        assert!(
            text.contains(
                "<key>ProgramArguments</key><array><string>/Applications/NyPi.app/Contents/MacOS/nypi</string>\
                 <string>supervisor</string></array>"
            ),
            "{text}"
        );
        assert!(
            text.contains("<key>AssociatedBundleIdentifiers</key><array><string>dev.nypi.app</string></array>"),
            "{text}"
        );
        assert!(text.trim_end().ends_with("</dict>\n</plist>"), "{text}");
        let plain =
            plist(Path::new("/Users/u/.nypi/bin/nypi"), Path::new("/Users/u"), Path::new("/l"), "/bin", None, false);
        assert!(!plain.contains("AssociatedBundleIdentifiers") && plain.contains("/Users/u/.nypi/bin/nypi"), "{plain}");
    }

    /// The bundle is found from the binary inside it, through a link too; a binary outside one
    /// has none. The links to it are made in one rename each, over a file that was there.
    #[test]
    fn a_bundle_is_found_from_its_binary_and_linked_to() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let program = root.join("Applications/NyPi.app/Contents/MacOS/nypi");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();
        assert_eq!(macos_app_bundle(&program), Some(root.join("Applications/NyPi.app")));
        assert_eq!(macos_app_bundle(&root.join("Applications/NyPi.app/Contents/nypi")), None, "not in Contents/MacOS");
        let paths = Paths { home: root.join(".nypi") };
        std::fs::create_dir_all(paths.home.join("bin")).unwrap();
        std::fs::write(crate::update::binary(&paths), b"an old copy").unwrap();
        let user_bin = root.join(".local/bin");
        std::fs::create_dir_all(&user_bin).unwrap();
        link_binaries(&paths, &program, Some(&user_bin)).unwrap();
        for link in [crate::update::binary(&paths), user_bin.join("nypi")] {
            assert_eq!(std::fs::read_link(&link).unwrap(), program, "{}", link.display());
            assert_eq!(macos_app_bundle(&link), Some(root.join("Applications/NyPi.app")));
        }
        assert!(!root.join(".nypi/bin/nypi.link").exists(), "no draft is left");
        let missing = root.join("nowhere/bin");
        link_binaries(&paths, &program, Some(&missing)).unwrap();
        assert!(!missing.exists(), "a ~/.local/bin that is not there is not made");
    }

    /// `principal/status.json` holds the status inside its writer's pid and time: an activation
    /// of a Principal whose process is alive keeps the machine from being updated unasked; one
    /// whose writer is gone does not, and neither does an idle Principal.
    #[test]
    fn an_active_principal_keeps_the_machine_from_being_idle() {
        use nypi_core::principal::{ActivationView, PrincipalStatus, Priority, SavedStatus};
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let write = |pid: u32, status: PrincipalStatus| {
            let file = paths.principal_status();
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let saved = SavedStatus { pid, at: Utc::now().to_rfc3339(), status };
            std::fs::write(file, serde_json::to_string(&saved).unwrap()).unwrap();
        };
        let view = ActivationView {
            id: "a-1".into(),
            priority: Priority::P1,
            kind: "event".into(),
            topic: "a task settled".into(),
            steps: 2,
            created: Utc::now().to_rfc3339(),
        };
        assert!(idle(&paths), "nothing written");
        let me = std::process::id();
        write(me, PrincipalStatus::default());
        assert!(idle(&paths), "an idle Principal");
        write(me, PrincipalStatus { active: Some(view.clone()), ..Default::default() });
        assert!(!idle(&paths), "an activation running");
        write(me, PrincipalStatus { suspended: vec![view.clone()], ..Default::default() });
        assert!(!idle(&paths), "an activation suspended");
        write(me, PrincipalStatus { queued: vec![view.clone()], ..Default::default() });
        assert!(!idle(&paths), "an activation waiting");
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        let gone_pid = gone.id();
        gone.wait().unwrap();
        write(gone_pid, PrincipalStatus { active: Some(view), ..Default::default() });
        assert!(idle(&paths), "its writer is gone, and its activations with it");
    }

    /// The supervisor leaves the scheduler's and the watchdog's rounds to a daemon it has just
    /// started (round 1 above all), and does them while there is no daemon or one that failed.
    #[test]
    fn fallback_rounds_wait_for_a_daemon_that_is_starting() {
        let now = Instant::now();
        let just = now.checked_sub(Duration::from_secs(5)).unwrap_or(now);
        let long_ago = now.checked_sub(STARTUP_GRACE + Duration::from_secs(1)).unwrap();
        assert!(in_startup_grace(true, Some(just), false, now), "just started, still running");
        assert!(!in_startup_grace(false, Some(just), false, now), "it exited already");
        assert!(!in_startup_grace(true, Some(long_ago), false, now), "its grace is over");
        assert!(!in_startup_grace(true, Some(just), true, now), "it was seen alive");
        assert!(!in_startup_grace(true, None, false, now), "never started here");
        assert!(!Kept::default().starting(now));
        assert!(!fallback_rounds(true, false, true), "a daemon starting does its own rounds");
        assert!(fallback_rounds(true, false, false), "no daemon: the supervisor does them");
        assert!(!fallback_rounds(true, true, false), "a daemon beating does them");
        assert!(!fallback_rounds(false, false, false), "a node does none");
    }

    /// A hung child killed with SIGKILL is reaped before anything takes its place, so its socket
    /// and port are free and no zombie is left counting as alive (decision D132).
    #[tokio::test]
    async fn a_hung_child_is_reaped_before_it_is_replaced() {
        let child = tokio::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id().unwrap();
        let mut kept = Kept { child: Some(child), ..Kept::default() };
        assert!(kill_and_wait(&mut kept, pid, Duration::from_secs(5)).await, "gone in time");
        assert!(kept.child.is_none(), "reaped");
        assert!(Process::of(pid).is_none(), "no zombie left");

        // One this supervisor did not start (here: started and reaped elsewhere) is waited for
        // by its pid.
        let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = other.id();
        let reaper = std::thread::spawn(move || other.wait());
        assert!(kill_and_wait(&mut Kept::default(), pid, Duration::from_secs(5)).await);
        reaper.join().unwrap().unwrap();
    }

    /// A child that does not end on SIGTERM is killed once its time is up; one that does is not.
    #[tokio::test]
    async fn a_child_that_ignores_sigterm_is_killed() {
        let mut stubborn = tokio::process::Command::new("sh")
            .args(["-c", "trap '' TERM; echo ready; exec sleep 30"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // The trap must be set before the signal is sent.
        let mut ready = String::new();
        use tokio::io::AsyncBufReadExt as _;
        tokio::io::BufReader::new(stubborn.stdout.take().unwrap()).read_line(&mut ready).await.unwrap();
        let started = Instant::now();
        assert!(stop_child(&mut stubborn, Duration::from_millis(300)).await, "killed");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(stubborn.try_wait().unwrap().is_some(), "and gone");

        let mut willing = tokio::process::Command::new("sleep").arg("30").spawn().unwrap();
        assert!(!stop_child(&mut willing, Duration::from_secs(10)).await, "ended when asked");
    }

    /// `uninstall` stops every service its file records, the board and the relay too.
    #[tokio::test]
    async fn uninstall_stops_the_board_and_the_relay_left_running() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        std::fs::create_dir_all(paths.home.join("run")).unwrap();
        let mut board = tokio::process::Command::new("sleep").arg("30").spawn().unwrap();
        let mut relay = tokio::process::Command::new("sleep").arg("30").spawn().unwrap();
        let serving = serde_json::json!({ "pid": board.id().unwrap(), "port": 1, "local": true });
        ProcessStatus::<nypi_board::Serving>::at(paths.home.join("run").join("board.json"))
            .write(&serde_json::from_value(serving).unwrap())
            .unwrap();
        ProcessStatus::at(paths.home.join("run").join("relay.json"))
            .write(&nypi_mesh::relay::RelayStatus {
                pid: relay.id().unwrap(),
                started: String::new(),
                listen: String::new(),
            })
            .unwrap();
        let pids = recorded(&paths).map(|process| process.map(|process| process.pid()));
        assert_eq!((pids[1], pids[3]), (board.id(), relay.id()));
        term_recorded(&paths);
        for child in [&mut board, &mut relay] {
            let ended = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
            assert!(ended.is_ok_and(|status| !status.unwrap().success()), "stopped by its signal");
        }
    }

    /// Decision D133: files left by a crash whose pids unrelated programs have since (here, two
    /// `sleep`s that no record was written of) name no service: nothing is taken as running,
    /// nothing is hung, and nothing is signalled, not by an uninstall and not by a full stop.
    #[tokio::test]
    async fn a_reused_pid_is_never_taken_for_a_service_or_signalled() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let run = paths.home.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let mut other = tokio::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = other.id().unwrap();
        let old = "2026-01-01T00:00:00Z";
        // A pid alone, as an older NyPi wrote it, and one with another start.
        let beat = serde_json::json!({ "pid": pid, "started": old, "beat": old, "clients": 0, "busy": false, "cwd": "/",
            "processStart": "1.000000" });
        std::fs::write(paths.hub_status(), beat.to_string()).unwrap();
        let node = serde_json::json!({ "pid": pid, "connected": true, "address": "", "path": "", "since": "" });
        std::fs::write(paths.node_status(), node.to_string()).unwrap();
        std::fs::write(run.join("relay.pid"), pid.to_string()).unwrap();
        std::fs::write(run.join("board.json"), format!(r#"{{"pid":{pid},"port":1,"local":true}}"#)).unwrap();
        assert!(recorded(&paths).iter().all(Option::is_none));
        assert_eq!(daemon_health(&paths, Utc::now()), Health::Down, "not a hung hub to kill");
        assert_eq!((node_health(&paths), relay_health(&paths)), (Health::Down, Health::Down), "each is started again");
        term_recorded(&paths);
        stop_everything(&paths, &mut State::default(), "a test").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(other.try_wait().unwrap().is_none(), "the other program goes on");
        let _ = other.kill().await;

        // Another user's process (EPERM) is none of this machine's services either.
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            std::fs::write(paths.node_status(), node.to_string().replace(&pid.to_string(), "1")).unwrap();
            assert_eq!(node_health(&paths), Health::Down);
        }
    }

    /// Decision D133: installing again restarts a unit that is already active, so it runs the
    /// binary just put in place; a step that fails is said.
    #[test]
    fn installing_again_restarts_an_active_unit() {
        use std::os::unix::process::ExitStatusExt as _;
        let mut ran = Vec::new();
        let mut systemctl = |args: &[&str], code: i32| {
            ran.push(args.join(" "));
            let status = std::process::ExitStatus::from_raw(code << 8);
            Ok(std::process::Output { status, stdout: Vec::new(), stderr: b"no bus".to_vec() })
        };
        start_unit(|args| systemctl(args, 0)).unwrap();
        let failed = start_unit(|args| systemctl(args, (args[0] == "restart") as i32)).unwrap_err();
        assert!(failed.to_string().contains("restart failed: no bus"), "{failed}");
        assert_eq!(
            ran[..3],
            ["daemon-reload", "enable nypi-supervisor.service", "restart nypi-supervisor.service"].map(String::from)
        );
    }

    /// One background check at a time, and its result is picked up only once it has ended: a
    /// round never waits on it.
    #[tokio::test]
    async fn a_background_check_runs_alone_and_is_picked_up_when_done() {
        let mut work: OneAtATime<u32> = OneAtATime::default();
        let (done, answer) = tokio::sync::oneshot::channel::<u32>();
        assert!(work.start(async move { answer.await.unwrap_or(0) }));
        assert!(work.busy());
        assert!(!work.start(async { 2 }), "never a second one while the first runs");
        assert_eq!(work.finished().await, None, "still running: not waited for");
        done.send(7).unwrap();
        for _ in 0..100 {
            if let Some(answer) = work.finished().await {
                assert_eq!(answer, 7);
                assert!(!work.busy());
                assert!(work.start(async { 3 }), "a new one once it is picked up");
                work.abort();
                assert!(!work.busy());
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the check's result was never picked up");
    }

    fn unit_for_home() -> String {
        unit(Path::new("/x/nypi"), Path::new("/x"), "/bin", Some(Path::new("/srv/nypi")))
    }
}
