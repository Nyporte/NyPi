//! The supervisor (principle B6, decisions D60, D64, D93): `nypi supervisor` is a small process
//! with no model and no session that keeps running whatever this machine is. Every round it
//! reads `instance.json`: on the hub it keeps the daemon (`nypi hub run`, which serves the board
//! in its own process, decision D127) there, starting one that is not running, killing and starting again one that hangs, and telling the
//! user when it had to (a service that keeps stopping is retried more slowly and reported as an
//! error); and, while no hub answers, it keeps the user told: stalled tasks and notices no channel
//! has taken, sharing the watchdog's lock with a hub that may start at any moment so nothing is
//! reported twice. Rounds are the hub's alone (decision D153): it fires no schedule, takes up no
//! task, and starts no review. On a node it
//! keeps `nypi node run` there and does no rounds: they are the hub's. When the mode changes
//! between rounds, what the old mode ran is stopped before the new mode's services start.
//! `nypi hub up` and `nypi node up` install it as a service (a macOS LaunchAgent, or a systemd
//! user unit on Linux); the last `down` removes it. A laptop sleeps (decision D143): every round
//! looks at the wall clock and the monotonic one together (`nypi_core::awake`), a hub whose beat is
//! stale only because the machine slept is never killed, and a running one is killed only once it
//! has been silent for `HUNG_CONFIRM` of awake time on top of its stale beat.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use chrono::{DateTime, Utc};
use nypi_core::awake::AwakeClock;
use nypi_core::config::{KeptSettings, Paths, Settings};
use nypi_core::inspector::AlertLevel;
use nypi_core::ledger::{self, process_alive};
use nypi_core::outbox::Outbox;
use nypi_core::process_status::Process;
use serde::{Deserialize, Serialize};

use crate::notify::{self, Notice, Notifier};
use crate::{daemon, scheduler, watchdog};

mod service_manager;

pub use service_manager::{
    install, installed, link_binaries, link_to, refresh_plist, restart, restart_rolled_back, uninstall, user_bin,
};

/// A supervisor whose last round is older than this is hung or gone.
const STALE_SECONDS: i64 = 180;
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
/// How long a running service seen hung (its process there, its beat stale) must stay so, in
/// the machine's awake time and with no wake between, before it is killed (decision D143): four
/// of the hub's beats, three rounds' looks. Killing a live hub cuts off every task it runs, so a
/// look is confirmed before it is acted on; a process that is gone is started again at once.
const HUNG_CONFIRM: Duration = Duration::from_secs(60);

/// What the supervisor sees of the daemon in one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    /// Beating.
    Alive,
    /// Its process is there but has not beaten for too long; `beat` is its last, as it wrote it.
    Hung { pid: u32, beat: Option<DateTime<Utc>> },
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

/// The services the supervisor keeps, each in a process of its own: what is asked, kept, and
/// stopped is done for every one of them alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Managed {
    Hub,
    Node,
    Relay,
}

impl Managed {
    /// In the order `State::kept` holds them.
    const ALL: [Managed; 3] = [Managed::Hub, Managed::Node, Managed::Relay];

    fn service(self) -> Service {
        match self {
            Managed::Hub => DAEMON,
            Managed::Node => NODE,
            Managed::Relay => RELAY,
        }
    }

    /// Whether this machine's mode has it: what the mode has not is stopped.
    fn in_mode(self, wanted: Services) -> bool {
        match self {
            Managed::Hub => wanted.hub,
            Managed::Node => wanted.node,
            Managed::Relay => wanted.relay,
        }
    }

    /// Whether it is to be kept running. A hub turned off in the settings is neither kept nor
    /// stopped.
    fn enabled(self, wanted: Services, settings: &Settings) -> bool {
        self.in_mode(wanted) && (self != Managed::Hub || settings.hub.enabled)
    }

    fn health(self, paths: &Paths) -> Health {
        match self {
            Managed::Hub => daemon_health(paths, Utc::now()),
            Managed::Node => node_health(paths),
            Managed::Relay => relay_health(paths),
        }
    }

    /// Its running process as its own file records it, whoever started it.
    fn recorded(self, paths: &Paths) -> Option<Process> {
        let pid = match self {
            // A hub of before decision D100 recorded itself in `run/daemon.json`.
            Managed::Hub => daemon::running_pid(paths),
            Managed::Node => crate::node::running(paths).map(|status| status.pid),
            Managed::Relay => nypi_mesh::relay::running(paths),
        };
        pid.and_then(Process::of)
    }

    fn log_file(self, paths: &Paths) -> PathBuf {
        match self {
            Managed::Hub => daemon::log_path(paths),
            Managed::Node => paths.home.join("logs").join("node.log"),
            Managed::Relay => paths.home.join("logs").join("relay.log"),
        }
    }

    fn start(self, paths: &Paths, settings: &Settings) -> anyhow::Result<tokio::process::Child> {
        let home = || dirs::home_dir().unwrap_or_else(|| paths.home.clone());
        let (command, cwd) = match self {
            Managed::Hub => {
                // A dead daemon's heartbeat must not be read as the new one's.
                daemon::forget_heartbeat(paths);
                ("hub", daemon::working_dir(settings.hub.cwd.as_deref()))
            }
            Managed::Node => ("node", home()),
            Managed::Relay => ("relay", home()),
        };
        start_service(&[command, "run"], &cwd, &self.log_file(paths))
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
    /// Its running process seen hung, and since when in awake time (decision D143).
    silent: Option<Silent>,
}

/// A running process seen not beating: which, at which beat, and since when (`Instant`, which
/// stands still while the machine sleeps). A new pid, a beat that moved, or a wake starts it
/// again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Silent {
    pid: u32,
    beat: Option<DateTime<Utc>>,
    since: Instant,
}

impl Kept {
    /// Decide from one look at the service, `woke` when the clocks jumped since the last look (the
    /// machine slept, or its clock was set). The first start is not news; a start after it was
    /// seen running is; a service that keeps stopping is an error, and is then left alone for a
    /// while so a broken setup does not spin. A process that is gone is started again at once; one
    /// that runs and does not beat is killed only once that has lasted `HUNG_CONFIRM` awake, with
    /// no wake between (decision D143).
    pub fn decide(&mut self, service: Service, health: Health, woke: bool, now: Instant, log: &Path) -> Step {
        match health {
            Health::Alive => {
                self.seen_alive = true;
                self.silent = None;
                return Step::Nothing;
            }
            Health::Hung { pid, beat } => {
                let same = self.silent.is_some_and(|silent| silent.pid == pid && silent.beat == beat);
                if woke || !same {
                    self.silent = Some(Silent { pid, beat, since: now });
                }
                if !self.hang_confirmed(now) {
                    return Step::Nothing;
                }
            }
            Health::Down => self.silent = None,
        }
        let starting = self.starts.last().is_some_and(|at| now.duration_since(*at) < STARTUP_GRACE);
        if (starting && !self.seen_alive) || self.not_before.is_some_and(|at| now < at) {
            return Step::Nothing;
        }
        self.starts.retain(|at| now.duration_since(*at) < CRASH_WINDOW);
        let kill = match health {
            Health::Hung { pid, .. } => Some(pid),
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
        self.silent = None;
        Step::Start { kill, say }
    }

    /// Its process has been seen hung for `HUNG_CONFIRM` awake, with no wake between.
    fn hang_confirmed(&self, now: Instant) -> bool {
        self.silent.is_some_and(|silent| now.saturating_duration_since(silent.since) >= HUNG_CONFIRM)
    }

    /// Its process was seen hung, and that is not confirmed yet: it may only be catching up on a
    /// beat the machine's sleep made stale.
    fn hang_unconfirmed(&self, now: Instant) -> bool {
        self.silent.is_some() && !self.hang_confirmed(now)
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

/// Whether the supervisor does the watchdog's round itself: on the hub, while no hub is there to.
/// A daemon it has just started is not beating yet but will do it, and doing it here too would
/// raise a notice twice in its first minute (round 1, above all). `daemon_answering` is
/// `answering`'s.
fn fallback_rounds(hub: bool, daemon_answering: bool, daemon_starting: bool) -> bool {
    hub && !daemon_answering && !daemon_starting
}

/// Whether a hub is there to do its own rounds (decision D143): one beating, and one whose
/// process runs and whose stale beat may only be the machine's sleep: the round that sees the
/// wake, and until its hang is confirmed. A hub that is gone, or confirmed hung, is not.
fn answering(health: Health, kept: &Kept, woke: bool, now: Instant) -> bool {
    match health {
        Health::Alive => true,
        Health::Hung { .. } => woke || kept.hang_unconfirmed(now),
        Health::Down => false,
    }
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
    last_watchdog: Option<Instant>,
    /// One of each `Managed`, in the order of `Managed::ALL`.
    kept: [Kept; Managed::ALL.len()],
    /// Since when every service of this machine has been up together, while an update is
    /// pending (decision D98).
    healthy_since: Option<Instant>,
    /// The supervisor ends after this round, so its service manager starts it again from the
    /// binary now installed (an update put in place, or rolled back).
    pub exit: bool,
    /// The background check of `update.mode` under way, if one is (decision D98).
    update_check: OneAtATime<UpdateCheck>,
    /// The wall clock and the monotonic one as each round last looked at them (decision D143).
    clock: AwakeClock,
    /// The clocks jumped at this round's look: the machine has just woken (or its clock was set).
    pub(crate) woke: bool,
}

impl State {
    fn each(&mut self) -> impl Iterator<Item = (Managed, &mut Kept)> {
        Managed::ALL.into_iter().zip(&mut self.kept)
    }
}

fn daemon_health(paths: &Paths, now: DateTime<Utc>) -> Health {
    if daemon::alive(paths, now) {
        return Health::Alive;
    }
    match daemon::running_heartbeat(paths) {
        Some(beat) => Health::Hung {
            pid: beat.pid,
            beat: DateTime::parse_from_rfc3339(&beat.beat).ok().map(|at| at.with_timezone(&Utc)),
        },
        None => Health::Down,
    }
}

/// Start `nypi <arguments>` as a child that logs to `log_file`. It stays in this process's
/// group, so stopping the service stops it too.
fn start_service(arguments: &[&str], cwd: &Path, log_file: &Path) -> anyhow::Result<tokio::process::Child> {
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
    futures::future::select_all(state.kept.iter_mut().map(|kept| Box::pin(exit(kept)))).await;
}

/// How long a service has to end after SIGTERM before it is killed: one stuck (in a call, or
/// on a lock) must not keep the supervisor, an update, or a mode change waiting for good. The
/// services are stopped side by side, so this is what stopping all of them takes: launchd kills a
/// supervisor that has not ended 20 seconds after it was asked to (`ExitTimeOut`), and its
/// services would outlive it.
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
/// (decision D133). Either is killed when it has not ended within `patience`.
async fn stop(service: Service, kept: &mut Kept, recorded: Option<Process>, why: &str, patience: Duration) {
    if let Some(mut child) = kept.child.take() {
        let killed = stop_child(&mut child, patience).await;
        let how = if killed { "killed, as it did not end when asked" } else { "stopped" };
        log(&format!("{} {how}: {why}", service.name));
    } else if let Some(process) = recorded.filter(|process| process.pid() != std::process::id())
        && process.signal(libc::SIGTERM)
    {
        // Gone before anything is started in its place: a new daemon must find its socket free.
        let asked = Instant::now();
        while process.alive() && asked.elapsed() < patience {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        process.signal(libc::SIGKILL);
        log(&format!("{} (pid {}) stopped: {why}", service.name, process.pid()));
    }
    *kept = Kept::default();
}

/// A board serving from a process of its own (`run/board.json` naming a process other than the
/// daemon's): one `nypi board` started, or one an older version kept beside the hub.
fn board_of_its_own(paths: &Paths) -> Option<Process> {
    let serving = nypi_board::running(paths)?;
    (Some(serving.pid) != daemon::running_pid(paths)).then(|| Process::of(serving.pid)).flatten()
}

/// The running processes of this machine's services as their own files record them: those this
/// supervisor started, and those an earlier one did. Each is that process from here on, whatever
/// gets its pid later.
fn recorded(paths: &Paths) -> [Option<Process>; 4] {
    [
        Managed::Hub.recorded(paths),
        board_of_its_own(paths),
        Managed::Node.recorded(paths),
        Managed::Relay.recorded(paths),
    ]
}

/// Stop every service of this machine (decision D99): the children this supervisor started, and
/// the processes an earlier supervisor left running, which its own children are not. An update
/// is not in place until nothing of the old binary runs.
async fn stop_everything(paths: &Paths, state: &mut State, why: &str) {
    stop_all_within(paths, state, why, STOP_PATIENCE).await;
}

/// `stop_everything`, giving each service `patience` to end; all of them at once.
async fn stop_all_within(paths: &Paths, state: &mut State, why: &str, patience: Duration) {
    // Looked up before anything is stopped: whose board it is is told by the daemon's pid.
    let board = board_of_its_own(paths);
    let mut no_board = Kept::default();
    let services = state.each().map(|(one, kept)| stop(one.service(), kept, one.recorded(paths), why, patience));
    let services = futures::future::join_all(services);
    tokio::join!(services, stop(BOARD, &mut no_board, board, why, patience));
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
    one: Managed,
    kept: &mut Kept,
    paths: &Paths,
    settings: &Settings,
    wanted: Services,
    woke: bool,
) -> Option<(AlertLevel, String)> {
    let service = one.service();
    let name = service.name;
    if let Some(child) = &mut kept.child
        && let Ok(Some(status)) = child.try_wait()
    {
        log(&format!("{name} exited ({status})"));
        kept.child = None;
    }
    if !one.enabled(wanted, settings) {
        return None;
    }
    let step = kept.decide(service, one.health(paths), woke, Instant::now(), &one.log_file(paths));
    let Step::Start { kill, say } = step else { return None };
    if let Some(pid) = kill {
        let awake = HUNG_CONFIRM.as_secs();
        log(&format!(
            "{name} (pid {pid}) is not responding (its beat stale, and still after {awake} s awake); killing it"
        ));
        if !kill_and_wait(kept, pid, KILL_WAIT).await {
            log(&format!("{name} (pid {pid}) is still there after SIGKILL; starting anyway"));
        }
    }
    match one.start(paths, settings) {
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
    // Looked up before anything is stopped, as in `stop_all_within`.
    let board = if wanted.hub { None } else { board_of_its_own(paths) };
    let mut no_board = Kept::default();
    let services = state.each().filter(|(one, _)| !one.in_mode(wanted)).filter_map(|(one, kept)| {
        let recorded = one.recorded(paths);
        (kept.child.is_some() || recorded.is_some())
            .then(|| stop(one.service(), kept, recorded, MODE_CHANGED, STOP_PATIENCE))
    });
    let services = futures::future::join_all(services);
    tokio::join!(services, stop(BOARD, &mut no_board, board, MODE_CHANGED, STOP_PATIENCE));
}

/// Keep this mode's services there.
async fn keep_services(
    paths: &Paths,
    settings: &Settings,
    wanted: Services,
    state: &mut State,
) -> Vec<(AlertLevel, String)> {
    let mut said = Vec::new();
    let woke = state.woke;
    for (one, kept) in state.each() {
        said.extend(keep(one, kept, paths, settings, wanted, woke).await);
    }
    said
}

/// Whether every service this machine runs is up now.
fn all_alive(paths: &Paths, settings: &Settings, wanted: Services) -> bool {
    Managed::ALL.into_iter().all(|one| !one.enabled(wanted, settings) || one.health(paths) == Health::Alive)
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
    // The machine has just woken: the update's wall-clock time ran on while it slept, and a hub
    // still catching up on its beat is not one that failed to come up (decision D143).
    if state.woke {
        return None;
    }
    let crashed = state.kept.iter().any(|kept| kept.starts.len() >= CRASH_STARTS);
    let up = state.healthy_since.map(|since| now.duration_since(since));
    let wall = Utc::now();
    let slept = DateTime::parse_from_rfc3339(&pending.started_at)
        .map(|at| state.clock.slept_between(at.with_timezone(&Utc), wall))
        .unwrap_or_default();
    let verdict = crate::update::verdict(pending, wall - slept, up, crashed);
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
pub(super) fn idle(paths: &Paths) -> bool {
    // A failed read leaves work unaccounted for. Only three successful idle observations allow the swap.
    nypi_core::principal::try_saved_status(paths).is_ok_and(|saved| !principal_busy(saved.as_ref()))
        && ledger::Ledger::new(paths.ledger()).try_snapshot().is_ok_and(|tasks| {
            !tasks.values().any(|task| task.state == ledger::TaskState::Running && process_alive(task.pid))
        })
        && crate::node::try_running(paths).is_ok_and(|node| node.is_none_or(|status| status.running == 0))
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

/// One round: keep this machine's services, check the ledger when its interval has passed and no
/// hub is there to, post what was found, and send again what is still open. Returns what was raised, for the log.
pub async fn round(
    paths: &Paths,
    settings: &Settings,
    notifier: Option<&Notifier>,
    state: &mut State,
) -> Vec<(&'static str, AlertLevel, String)> {
    let mut raised = Vec::new();
    state.woke = state.clock.observe(Utc::now(), Instant::now()).is_some();
    if state.woke {
        log("the clocks jumped since the last round (the machine slept, or its clock was set)");
    }
    raised.extend(take_update_check(paths, state).await);
    if state.exit {
        // A new binary is in place and everything is stopped: nothing more is started or fired
        // by this supervisor; the next one, on the new binary, takes over.
        return post(paths, notifier, raised).await;
    }
    let instance = match nypi_mesh::instance::Instance::load_checked(paths) {
        Ok(instance) => instance,
        Err(error) => {
            raised.push(("supervisor", AlertLevel::Error, format!("cannot read the machine role: {error}")));
            return post(paths, notifier, raised).await;
        }
    };
    let wanted = services(instance.as_ref(), settings.relay.enabled);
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
    // The watchdog is a module of the hub. The supervisor looks over the ledger only on the hub,
    // while no hub is there (it is off, down, or confirmed hung) and none it started is still
    // starting, and only to tell the user: what is due fires, and what was interrupted is taken
    // up, when the hub runs again (decision D153). A node does none: the stores are the hub's.
    let now = Instant::now();
    let hub = &state.kept[Managed::Hub as usize];
    let daemon_answering = answering(daemon_health(paths, Utc::now()), hub, state.woke, now);
    let interval = Duration::from_secs(settings.watchdog.interval_seconds.max(5));
    if fallback_rounds(wanted.hub, daemon_answering, hub.starting(now))
        && settings.watchdog.enabled
        && state.last_watchdog.is_none_or(|at| at.elapsed() >= interval)
    {
        state.last_watchdog = Some(Instant::now());
        let found = watchdog::run_once(paths, &settings.watchdog, &state.clock, watchdog::Resumes::Hub);
        let found = tokio::time::timeout(watchdog::ROUND_LIMIT, found).await.unwrap_or_default();
        raised.extend(found.reports.into_iter().map(|(level, message)| ("watchdog", level, message)));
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
        // Settings that do not read never keep this from being told (decision D156).
        let settings = KeptSettings::new(paths, cwd).now(|why| log(&format!("settings: {why}")));
        settings.use_env_files(paths);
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
    // Read again every round; a file that stops reading keeps the last good read, so the user's
    // channels are still there to tell them (decision D156).
    let kept = KeptSettings::new(paths, cwd);
    let mut ticks = tokio::time::interval(scheduler::CHECK_EVERY);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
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
        // A settings file that does not read must not stop the watching: said once, in the log
        // and to the user, and the watching goes on.
        let mut broken = None;
        let settings = kept.now(|why| broken = Some(why.to_string()));
        settings.use_env_files(paths);
        let notifier = Notifier::from_settings(&settings, paths, cwd, true);
        if let Some(why) = broken {
            log(&format!("settings: {why}"));
            let text = format!("Your settings do not read: {why}.");
            let notice =
                Notice { source: "supervisor", level: AlertLevel::Warning, text: &text, task: None, shown_in: None };
            notify::post(paths, notifier.as_ref(), notice).await;
        }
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

    /// A hub's beat as `nypi hub run` writes it, for this very process, at the wall-clock `at`.
    fn beat_at(paths: &Paths, at: DateTime<Utc>) {
        std::fs::create_dir_all(paths.home.join("run")).unwrap();
        let beat = daemon::Heartbeat {
            instance_id: None,
            local: None,
            pid: std::process::id(),
            started: at.to_rfc3339(),
            beat: at.to_rfc3339(),
            clients: 0,
            busy: true,
            cwd: "/".into(),
            channels: Vec::new(),
            threads: 1,
        };
        ProcessStatus::at(paths.hub_status()).write(&beat).unwrap();
    }

    /// One of the supervisor's rounds for the hub, at made-up clocks: look at them, read the
    /// hub's beat, decide, and say whether the supervisor would do the hub's rounds itself.
    fn hub_round(
        paths: &Paths,
        clock: &mut AwakeClock,
        kept: &mut Kept,
        wall: DateTime<Utc>,
        mono: Instant,
    ) -> (Step, bool) {
        let woke = clock.observe(wall, mono).is_some();
        let health = daemon_health(paths, wall);
        let step = kept.decide(DAEMON, health, woke, mono, Path::new("hub.log"));
        let fallback = fallback_rounds(true, answering(health, kept, woke, mono), kept.starting(mono));
        (step, fallback)
    }

    /// Decision D143, what was seen in production: a laptop that sleeps longer than the hub's
    /// stale time, and wakes for moments through the night, with the supervisor's timer firing
    /// before the hub's next beat each time. The hub is never killed, and the supervisor never does
    /// its rounds beside it. The clocks are made up, so nothing here waits.
    #[test]
    fn a_wake_never_kills_a_live_hub_nor_doubles_its_rounds() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let (w0, m0) = (Utc::now() - chrono::Duration::days(1), Instant::now());
        let (mut clock, mut kept) = (AwakeClock::default(), Kept::default());
        beat_at(&paths, w0 - chrono::Duration::seconds(5));
        assert_eq!(hub_round(&paths, &mut clock, &mut kept, w0, m0), (Step::Nothing, false), "beating");
        // It beat once more, then the machine slept ten minutes; the supervisor's next round
        // comes 30 s of awake time after the last, before the hub's beat loop looks again.
        beat_at(&paths, w0 + chrono::Duration::seconds(10));
        let (mut wall, mut mono) = (w0 + chrono::Duration::seconds(630), m0 + Duration::from_secs(30));
        assert!(matches!(daemon_health(&paths, wall), Health::Hung { .. }), "its beat is ten minutes old");
        assert_eq!(hub_round(&paths, &mut clock, &mut kept, wall, mono), (Step::Nothing, false), "it just woke");
        // A night of Power Naps: fifteen minutes asleep, then a round on each wake, the hub's
        // beat never caught up in between (as bad as it can be).
        for nap in 0..40 {
            wall += chrono::Duration::seconds(900 + 30);
            mono += Duration::from_secs(30);
            assert_eq!(hub_round(&paths, &mut clock, &mut kept, wall, mono), (Step::Nothing, false), "nap {nap}");
        }
        // The first look after a wake: confirmation starts there, and the next round, still
        // within it, leaves the hub its rounds too.
        wall += chrono::Duration::seconds(30);
        mono += Duration::from_secs(30);
        assert_eq!(hub_round(&paths, &mut clock, &mut kept, wall, mono), (Step::Nothing, false), "still confirming");
        // It beats again: alive, and nothing of the hang is left.
        beat_at(&paths, wall + chrono::Duration::seconds(2));
        wall += chrono::Duration::seconds(30);
        mono += Duration::from_secs(30);
        assert_eq!(hub_round(&paths, &mut clock, &mut kept, wall, mono), (Step::Nothing, false));
        assert!(kept.silent.is_none() && kept.starts.is_empty(), "never started again");
    }

    /// Decision D143: a hub that runs and does not beat while the machine stays awake is killed and
    /// started again, once it has stayed so for `HUNG_CONFIRM`: not at the first look. A wake in
    /// between, or a beat that moves, starts the confirmation again.
    #[test]
    fn a_hub_hung_while_awake_is_killed_once_that_is_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let (w0, m0) = (Utc::now() - chrono::Duration::days(1), Instant::now());
        let (mut clock, mut kept) = (AwakeClock::default(), Kept::default());
        beat_at(&paths, w0 - chrono::Duration::seconds(5));
        hub_round(&paths, &mut clock, &mut kept, w0, m0);
        let at = |secs: u64| (w0 + chrono::Duration::seconds(secs as i64), m0 + Duration::from_secs(secs));
        let round = |clock: &mut AwakeClock, kept: &mut Kept, secs: u64| {
            let (wall, mono) = at(secs);
            hub_round(&paths, clock, kept, wall, mono)
        };
        // Its beat goes stale at 85 s; the rounds every 30 s awake.
        assert_eq!(round(&mut clock, &mut kept, 30), (Step::Nothing, false));
        assert_eq!(round(&mut clock, &mut kept, 60), (Step::Nothing, false));
        assert_eq!(round(&mut clock, &mut kept, 90), (Step::Nothing, false), "first seen hung: not confirmed");
        assert_eq!(round(&mut clock, &mut kept, 120), (Step::Nothing, false), "30 s of it");
        // The machine slept a minute between two rounds: the confirmation starts again.
        let (wall, mono) = at(150);
        let slept = wall + chrono::Duration::seconds(60);
        assert_eq!(hub_round(&paths, &mut clock, &mut kept, slept, mono), (Step::Nothing, false), "woke");
        let later = |secs: u64| (slept + chrono::Duration::seconds(secs as i64), mono + Duration::from_secs(secs));
        let (wall, mono2) = later(30);
        assert_eq!(hub_round(&paths, &mut clock, &mut kept, wall, mono2), (Step::Nothing, false));
        // Its beat moved and is still stale (as a clock set back would leave it): again from here.
        beat_at(&paths, slept - chrono::Duration::seconds(100));
        let (wall, mono3) = later(60);
        assert_eq!(hub_round(&paths, &mut clock, &mut kept, wall, mono3), (Step::Nothing, false), "a new beat");
        let (wall, mono4) = later(90);
        assert_eq!(hub_round(&paths, &mut clock, &mut kept, wall, mono4), (Step::Nothing, false));
        // A minute awake with no beat and no wake: killed, said, and its rounds are the
        // supervisor's until the new hub is up.
        let (wall, mono5) = later(120);
        let (step, _) = hub_round(&paths, &mut clock, &mut kept, wall, mono5);
        let me = std::process::id();
        assert_eq!(
            step,
            Step::Start {
                kill: Some(me),
                say: Some((
                    AlertLevel::Warning,
                    "The hub had stopped responding and was started again. Any task it was on is resumed.".into()
                )),
            }
        );
        assert!(kept.silent.is_none());
        assert!(!answering(daemon_health(&paths, wall), &kept, false, mono5), "a confirmed hang does no rounds");
    }

    /// A hub whose process is gone is started again at the first look, a wake or not, under the
    /// rules it always had: its startup grace, and a pause for one that keeps stopping.
    #[test]
    fn a_hub_that_is_gone_is_started_again_at_once() {
        let log = Path::new("hub.log");
        let m0 = Instant::now();
        let mut kept = Kept::default();
        assert_eq!(kept.decide(DAEMON, Health::Down, false, m0, log), Step::Start { kill: None, say: None }, "first");
        let at = |secs: u64| m0 + Duration::from_secs(secs);
        assert_eq!(kept.decide(DAEMON, Health::Down, false, at(30), log), Step::Nothing, "still starting");
        assert_eq!(kept.decide(DAEMON, Health::Alive, false, at(40), log), Step::Nothing);
        let restarted = Step::Start {
            kill: None,
            say: Some((
                AlertLevel::Warning,
                "The hub had stopped and was started again. Any task it was on is resumed.".into(),
            )),
        };
        assert_eq!(kept.decide(DAEMON, Health::Down, true, at(50), log), restarted, "gone, after a wake too");
        assert_eq!(kept.decide(DAEMON, Health::Alive, false, at(60), log), Step::Nothing);
        let Step::Start { say: Some((level, said)), .. } = kept.decide(DAEMON, Health::Down, false, at(70), log) else {
            panic!("started again")
        };
        assert_eq!(level, AlertLevel::Error, "three starts in ten minutes: {said}");
        assert_eq!(kept.decide(DAEMON, Health::Down, false, at(200), log), Step::Nothing, "left alone for a while");
        assert!(matches!(kept.decide(DAEMON, Health::Down, false, at(400), log), Step::Start { .. }));
        assert!(!answering(Health::Down, &kept, true, at(400)), "nobody to do the rounds");
        assert!(fallback_rounds(true, answering(Health::Down, &kept, true, at(400)), false));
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

    /// Stopping everything takes one service's patience, not one after another (decision D136):
    /// three children and a board of its own that all ignore SIGTERM are gone well before launchd
    /// would kill the supervisor and leave them behind.
    #[tokio::test]
    async fn slow_services_are_stopped_side_by_side() {
        use tokio::io::AsyncBufReadExt as _;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        std::fs::create_dir_all(paths.home.join("run")).unwrap();
        let mut stubborn = Vec::new();
        for _ in 0..4 {
            let mut child = tokio::process::Command::new("sh")
                .args(["-c", "trap '' TERM; echo ready; exec sleep 30"])
                .stdout(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            // The trap must be set before the signal is sent.
            let mut ready = String::new();
            tokio::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut ready).await.unwrap();
            stubborn.push(child);
        }
        let pids: Vec<u32> = stubborn.iter().map(|child| child.id().unwrap()).collect();
        let mut board = stubborn.pop().unwrap();
        let serving = serde_json::json!({ "pid": pids[3], "port": 1, "local": true });
        ProcessStatus::<nypi_board::Serving>::at(paths.home.join("run").join("board.json"))
            .write(&serde_json::from_value(serving).unwrap())
            .unwrap();
        let mut state = State::default();
        for (_, kept) in state.each() {
            kept.child = stubborn.pop();
        }
        let patience = Duration::from_millis(700);
        let began = Instant::now();
        stop_all_within(&paths, &mut state, "a test", patience).await;
        let took = began.elapsed();
        assert!(took >= patience, "each had its time to end: {took:?}");
        assert!(took < patience * 3, "one patience, not one for each: {took:?}");
        assert!(state.kept.iter().all(|kept| kept.child.is_none()));
        assert!(!tokio::time::timeout(Duration::from_secs(5), board.wait()).await.unwrap().unwrap().success());
        assert!(pids.iter().all(|pid| Process::of(*pid).is_none()), "nothing is left running");
        assert!(STOP_PATIENCE <= Duration::from_secs(10), "well under launchd's 20 seconds");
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
}
