//! What the runtimes of the hub's process report to the board it hosts (decisions D56, D127).
//! The board runs inside `nypi hub run`, on a runtime of its own, and opens the home's `Desk`;
//! every runtime of the process (the conversation, a task beside it, a job) then reports to it
//! through a `BoardLink`, and chat and the Principal through a `PlaneReporter`: typed reports
//! (`Report`), handed over in the process, with nothing serialized and no socket. Watching must
//! never slow a run: a report goes through a bounded queue and is dropped when the board falls
//! behind (counted, and a flight that lost a piece is told whole next); a report the board
//! cannot do without (a runtime joining or leaving, an approval, a flight's end) waits its turn
//! off the run's path instead. The user's actions come back as calls on the run (`RunControl`).
//! Without a board in the process, a runtime has no link and costs nothing. A plane that wrote a
//! record the board shows says so with `committed` (decision D122).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use nypi_agent::{AgentEvent, AgentHandle};
use nypi_ai::{Message, StreamEvent};
use tokio::sync::mpsc;

use crate::flight::{Flight, FlightChange, FlightKey, FlightMeta, FlightOrigin, FlightTracker, Keeping, Plane};
use crate::inspector::{ApprovalEvent, Inspector};
use crate::pulse::{Pulse, PulseKind, PulseTap};
use crate::retry::RetryNotice;
use crate::runtime::{InputHandle, RuntimeEvent};
use crate::shared::SharedByKey;

/// Reports the board's queue holds before it drops one.
const QUEUE: usize = 4096;

/// What a runtime of the process tells the board.
#[derive(Debug)]
pub enum Report {
    /// A runtime began to report, as `run`; the user's actions for it go through `control`.
    Joined { run: u64, card: RunCard, control: Weak<dyn RunControl> },
    /// Who it is changed: its model, session, front end, or task.
    Card { run: u64, card: RunCard },
    /// What its run is doing changed.
    Run { run: u64, state: RunState },
    /// A tool call of its waits for the user, or no longer does.
    Approval { run: u64, event: ApprovalEvent },
    /// What a flight (a turn, an activation, a task's run) wrote.
    Flight(FlightReport),
    /// Something its task's story shows happened.
    Story { run: u64 },
    /// Something the board reads from disk may have changed: a run settled, an alert, a trigger.
    Stored,
    /// A plane wrote a record to one of its logs (decision D122): the board reads it now. `ids`
    /// are what it is about (the turn, the activation, the tasks), empty for the log as a whole.
    Committed { log: CommittedLog, ids: Vec<String> },
    /// The runtime is gone.
    Left { run: u64 },
}

/// What a flight wrote, as the board takes it.
#[derive(Debug)]
pub enum FlightReport {
    /// It began, or is told whole after a piece of it was dropped.
    Began(Box<Flight>),
    Changed {
        key: FlightKey,
        change: FlightChange,
    },
    /// It ended; `cancelled` when it was stopped and what it wrote is not its reply.
    Ended {
        key: FlightKey,
        cancelled: bool,
    },
}

/// The logs a plane writes that the board shows (decision D122), and the stores the home screen
/// shows that NyPi writes in the process (decision D157).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommittedLog {
    /// `chat/turns.jsonl`: a turn of chat's ended.
    ChatTurn,
    /// `principal/activations/<id>.jsonl`: a step of an activation's story.
    Activation,
    /// `stores/activations.jsonl`: an activation began, waited, or finished.
    Activations,
    /// `principal/status.json`: what the Principal is doing.
    PrincipalStatus,
    /// `stores/decisions.jsonl`: something the Principal decided.
    Decision,
    /// `tasks/ledger.jsonl`: a task began or changed.
    Ledger,
    /// `audit/<day>.jsonl`: an alert was raised (decision D157), which the inbox shows.
    Alert,
    /// `goals.md`: a goal was added, changed, or closed (decision D157).
    Goals,
    /// A note of the vault was written or archived through its tools, a goal's `plan.md` among
    /// them (decision D157).
    VaultNote,
    /// `devices/devices.json`: the register of devices the hub heard from, a device on or off its
    /// link (decision D157).
    Devices,
}

/// Who a reporting runtime is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunCard {
    /// Where it runs: the hub's conversation, a task, a job.
    pub front_end: String,
    pub agent: String,
    pub model: String,
    pub context_window: u64,
    pub cwd: String,
    pub task: Option<LinkTask>,
}

/// The task a runtime works on.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkTask {
    pub id: String,
    pub title: String,
    /// The pulse that started it, which everything it causes names.
    pub pulse: Option<String>,
    /// The Principal's activation that started it, and the causal trace it is of (D85, D121).
    pub activation: Option<String>,
    pub trace_id: Option<String>,
}

/// What a runtime's run is doing at this moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RunStep {
    #[default]
    Idle,
    /// Waiting for the model's first words.
    Waiting,
    Thinking,
    /// Writing its reply; the words are its flight's.
    Writing,
    Tool {
        name: String,
        summary: String,
    },
    Retrying {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error: String,
    },
    Compacting {
        reason: String,
    },
}

/// A runtime's run as its card shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunState {
    pub step: RunStep,
    /// Since when it does that.
    pub since: String,
    /// Tokens the last request filled.
    pub context_tokens: u64,
    /// What the run spent so far.
    pub run_cost: f64,
    pub run_started: Option<String>,
}

/// What the user can do to a running runtime from the board.
pub trait RunControl: Send + Sync {
    /// Answer an approval of this runtime's; false when it no longer waits.
    fn answer(&self, id: &str, approved: bool, reason: Option<String>) -> bool;
    fn stop(&self);
    /// Cut short the tool call under way; the run goes on (decision D107).
    fn interrupt_tool(&self);
    /// Steer the run with the user's message.
    fn steer(&self, text: String);
}

/// The board of one NyPi home, in this process, while it is open.
pub struct Desk {
    reports: mpsc::Sender<Report>,
    /// Someone has the board's live stream open (decision D104): what the hub reads to know the
    /// user reads replies there.
    viewed: Arc<AtomicBool>,
    next: AtomicU64,
    dropped: AtomicU64,
}

/// The open desks, by NyPi home: one per home while its board holds it (decision D124).
static DESKS: SharedByKey<PathBuf, Desk> = SharedByKey::new();

impl Desk {
    /// Open `home`'s desk for a board in this process: what its runtimes report comes out of the
    /// receiver while the board holds the desk. None when another board of this process holds it.
    pub fn open(home: &Path) -> Option<(Arc<Desk>, mpsc::Receiver<Report>)> {
        let mut opened = None;
        let desk = DESKS.get_or_insert_with(nypi_vault::home::real_path(home), || {
            let (reports, receiver) = mpsc::channel(QUEUE);
            opened = Some(receiver);
            Desk { reports, viewed: Arc::default(), next: AtomicU64::new(0), dropped: AtomicU64::new(0) }
        });
        opened.map(|receiver| (desk, receiver))
    }

    /// The desk of `home`, when a board of this process holds it.
    pub fn of(home: &Path) -> Option<Arc<Desk>> {
        let home = nypi_vault::home::real_path(home);
        DESKS.find(|open| *open == home).filter(|desk| !desk.reports.is_closed())
    }

    /// The flag that says whether someone has the board's live stream open, shared.
    pub fn viewers(&self) -> Arc<AtomicBool> {
        self.viewed.clone()
    }

    /// Reports dropped so far because the board fell behind.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Hand over a report as a runtime would, for a part of the process that is none (a test that
    /// drives the board): now, or as soon as the board's queue has room.
    pub fn hand(&self, report: Report) {
        self.send_surely(report);
    }

    /// Hand over `report` if the board can take it now; false (and counted) when it cannot.
    fn send(&self, report: Report) -> bool {
        match self.reports.try_send(report) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// Hand over a report the board cannot do without: now, or, when its queue is full, as soon
    /// as there is room, off the caller's path.
    fn send_surely(&self, report: Report) {
        if let Err(mpsc::error::TrySendError::Full(report)) = self.reports.try_send(report) {
            let reports = self.reports.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let _ = reports.send(report).await;
                });
            }
        }
    }
}

/// Tell the board of the NyPi home `written` is in that a plane wrote a record there (decision
/// D122). Never waits: dropped when the board's queue is full (its next look finds the record).
/// Nothing when no board of this process holds that home.
pub fn committed(written: &Path, log: CommittedLog, ids: Vec<String>) {
    // Desks are keyed by the home's real path (`/private/var/…` on macOS for `/var/…`), so a path
    // that does not match as written is resolved the same way before it is given up on.
    let desk = DESKS.find(|home| written.starts_with(home)).or_else(|| {
        let written = nypi_vault::home::real_path(written);
        DESKS.find(|home| written.starts_with(home))
    });
    if let Some(desk) = desk {
        desk.send(Report::Committed { log, ids });
    }
}

/// What a link keeps of its run.
struct Following {
    state: RunState,
    /// The run's flight, between its start and its end.
    flight: Option<FlightTracker>,
    /// A piece of the flight was dropped: it is told whole with the next.
    stale: bool,
}

/// One runtime's report to its home's board.
pub struct BoardLink {
    desk: Arc<Desk>,
    run: u64,
    card: Mutex<RunCard>,
    following: Mutex<Following>,
    agent: AgentHandle,
    input: Mutex<InputHandle>,
    inspector: Arc<Inspector>,
}

/// The parts of a runtime a link reports and acts through.
pub struct LinkParts {
    pub home: PathBuf,
    pub card: RunCard,
    pub agent: AgentHandle,
    pub input: InputHandle,
    pub inspector: Arc<Inspector>,
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

impl BoardLink {
    /// Report to the board of `parts.home`, when one in this process holds it; None otherwise.
    pub fn start(parts: LinkParts) -> Option<Arc<BoardLink>> {
        let desk = Desk::of(&parts.home)?;
        let run = desk.next.fetch_add(1, Ordering::Relaxed) + 1;
        let link = Arc::new(BoardLink {
            desk,
            run,
            card: Mutex::new(parts.card),
            following: Mutex::new(Following { state: RunState::default(), flight: None, stale: false }),
            agent: parts.agent,
            input: Mutex::new(parts.input),
            inspector: parts.inspector,
        });
        let control: Weak<dyn RunControl> = Arc::downgrade(&(link.clone() as Arc<dyn RunControl>));
        let card = link.card.lock().unwrap().clone();
        link.desk.send_surely(Report::Joined { run, card, control });
        // Approvals reach the board in order with the rest, and every one of them: a run waits on
        // the answer.
        let (approvals, mut events) = mpsc::unbounded_channel();
        link.inspector.set_approval_listener(Some(approvals));
        for waiting in link.inspector.waiting_approvals() {
            link.desk.send_surely(Report::Approval { run, event: waiting });
        }
        let desk = Arc::downgrade(&link.desk);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                while let Some(event) = events.recv().await {
                    let Some(desk) = desk.upgrade() else { break };
                    if desk.reports.send(Report::Approval { run, event }).await.is_err() {
                        break;
                    }
                }
            });
        }
        Some(link)
    }

    /// The board's name for this runtime's card (`r<n>`), which its worker flight carries too.
    pub fn card_id(&self) -> String {
        format!("r{}", self.run)
    }

    /// The flag that says whether someone has the board's live stream open (decision D104).
    pub fn viewers(&self) -> Arc<AtomicBool> {
        self.desk.viewers()
    }

    fn tell_card(&self) {
        let card = self.card.lock().unwrap().clone();
        self.desk.send_surely(Report::Card { run: self.run, card });
    }

    pub fn task(&self, task: Option<LinkTask>) {
        self.card.lock().unwrap().task = task;
        self.tell_card();
    }

    pub fn model(&self, model: &str, context_window: u64) {
        {
            let mut card = self.card.lock().unwrap();
            card.model = model.to_string();
            card.context_window = context_window;
        }
        self.tell_card();
    }

    /// The front end changed its name (`Runtime::set_channel`); steering follows it.
    pub fn front_end(&self, input: InputHandle) {
        self.card.lock().unwrap().front_end = input.channel().to_string();
        *self.input.lock().unwrap() = input;
        self.tell_card();
    }

    /// A runtime event: the run's step on its card, and its flight (decision D127: the same
    /// structured flight as chat's and the Principal's, worked out by `FlightTracker`).
    pub fn event(&self, event: &RuntimeEvent) {
        let mut guard = self.following.lock().unwrap();
        let following = &mut *guard;
        let before = following.state.clone();
        let mut story = true;
        let mut stored = false;
        let mut ended = false;
        let state = &mut following.state;
        match event {
            RuntimeEvent::Agent { event } => match event {
                AgentEvent::AgentStart => {
                    *state = RunState {
                        step: RunStep::Waiting,
                        since: now(),
                        context_tokens: state.context_tokens,
                        run_cost: 0.0,
                        run_started: Some(now()),
                    };
                    let tracker = FlightTracker::new(self.flight_meta(), Keeping::CurrentReply);
                    following.stale =
                        !self.desk.send(Report::Flight(FlightReport::Began(Box::new(tracker.flight().clone()))));
                    following.flight = Some(tracker);
                    story = false;
                }
                AgentEvent::MessageStart { message } if message.role() == "assistant" => {
                    set_step(state, RunStep::Waiting);
                    story = false;
                }
                AgentEvent::MessageUpdate { event: delta } => {
                    match delta {
                        StreamEvent::ThinkingDelta { .. } => set_step(state, RunStep::Thinking),
                        StreamEvent::TextDelta { .. } => set_step(state, RunStep::Writing),
                        _ => {}
                    }
                    story = false;
                }
                AgentEvent::MessageEnd { message: Message::Assistant(reply) } => {
                    let usage = &reply.usage;
                    let parts = usage.input + usage.output + usage.cache_read + usage.cache_write;
                    let context = if usage.total_tokens > 0 { usage.total_tokens } else { parts };
                    if context > 0 {
                        state.context_tokens = context;
                    }
                    state.run_cost += usage.cost.total;
                }
                AgentEvent::ToolExecutionStart { tool_name, arguments, .. } => {
                    let summary = crate::flight::argument_summary(arguments);
                    *state = RunState {
                        step: RunStep::Tool { name: tool_name.clone(), summary },
                        since: now(),
                        ..state.clone()
                    };
                }
                AgentEvent::ToolExecutionEnd { .. } => set_step(state, RunStep::Waiting),
                AgentEvent::AgentEnd { .. } => {
                    *state = RunState { step: RunStep::Idle, since: now(), run_started: None, ..state.clone() };
                    stored = true;
                    ended = true;
                }
                _ => story = false,
            },
            RuntimeEvent::Retry { notice } => match notice {
                RetryNotice::AutoRetryStart { attempt, max_attempts, delay_ms, error_message }
                | RetryNotice::SummarizationRetryScheduled { attempt, max_attempts, delay_ms, error_message } => {
                    let step = RunStep::Retrying {
                        attempt: *attempt,
                        max_attempts: *max_attempts,
                        delay_ms: *delay_ms,
                        error: error_message.clone(),
                    };
                    *state = RunState { step, since: now(), ..state.clone() };
                }
                RetryNotice::AutoRetryEnd { .. } if matches!(state.step, RunStep::Retrying { .. }) => {
                    set_step(state, RunStep::Waiting)
                }
                _ => {}
            },
            RuntimeEvent::CompactionStart { reason } => {
                *state =
                    RunState { step: RunStep::Compacting { reason: reason.clone() }, since: now(), ..state.clone() };
            }
            RuntimeEvent::CompactionEnd { .. } => {
                let step = if state.run_started.is_some() { RunStep::Waiting } else { RunStep::Idle };
                set_step(state, step);
            }
            RuntimeEvent::Alert { .. } => {
                story = false;
                stored = true;
            }
        }
        if following.state != before {
            self.desk.send_surely(Report::Run { run: self.run, state: following.state.clone() });
        }
        if let RuntimeEvent::Agent { event } = event {
            self.follow_flight(following, event);
        }
        if ended && let Some(tracker) = following.flight.take() {
            let key = tracker.flight().meta.key.clone();
            self.desk.send_surely(Report::Flight(FlightReport::Ended { key, cancelled: false }));
        }
        drop(guard);
        if story && self.card.lock().unwrap().task.is_some() {
            self.desk.send(Report::Story { run: self.run });
        }
        if stored {
            self.desk.send(Report::Stored);
        }
    }

    /// Move the run's flight along, and tell the board what changed; after a dropped piece, the
    /// flight whole instead.
    fn follow_flight(&self, following: &mut Following, event: &AgentEvent) {
        let Some(tracker) = following.flight.as_mut() else { return };
        let Some(change) = tracker.observe(event) else { return };
        let report = match following.stale {
            true => FlightReport::Began(Box::new(tracker.flight().clone())),
            false => FlightReport::Changed { key: tracker.flight().meta.key.clone(), change },
        };
        following.stale = !self.desk.send(Report::Flight(report));
    }

    /// What this runtime's next flight is about: its card and its task.
    fn flight_meta(&self) -> FlightMeta {
        let card = self.card.lock().unwrap();
        let mut meta = FlightMeta::new(Plane::Worker, self.card_id());
        meta.model = card.model.clone();
        match &card.task {
            Some(task) => {
                meta.origin = task.title.clone();
                meta.origin_kind = FlightOrigin::Task;
                meta.task_id = Some(task.id.clone());
                meta.activation_id = task.activation.clone();
                meta.trace_id = task.trace_id.clone();
            }
            None => meta.origin = card.front_end.clone(),
        }
        meta
    }
}

fn set_step(state: &mut RunState, step: RunStep) {
    if state.step != step {
        state.step = step;
        state.since = now();
    }
}

impl RunControl for BoardLink {
    fn answer(&self, id: &str, approved: bool, reason: Option<String>) -> bool {
        self.inspector.record("board", serde_json::json!({ "approval": id, "approved": approved, "reason": &reason }));
        self.inspector.answer(id, approved, reason)
    }

    fn stop(&self) {
        self.inspector.record("board", serde_json::json!({ "stop": true }));
        self.agent.abort();
    }

    fn interrupt_tool(&self) {
        self.inspector.record("board", serde_json::json!({ "interruptTool": true }));
        self.agent.interrupt_tool();
    }

    fn steer(&self, text: String) {
        self.inspector.record("board", serde_json::json!({ "steer": &text }));
        self.input.lock().unwrap().steer(Message::user_text(text));
    }
}

impl Drop for BoardLink {
    fn drop(&mut self) {
        // The process goes on without this runtime: the board takes its card away.
        self.desk.send_surely(Report::Left { run: self.run });
    }
}

impl PulseTap for BoardLink {
    fn observe(&self, pulse: &Pulse) {
        match pulse.payload.kind() {
            PulseKind::RunSettled | PulseKind::Alert | PulseKind::Triggered => {
                self.desk.send(Report::Stored);
            }
            _ => {}
        }
        if self.card.lock().unwrap().task.is_some() {
            self.desk.send(Report::Story { run: self.run });
        }
    }
}

/// Follows a plane's agent events (chat's turn, the Principal's activation) and tells the board
/// everything it writes (decisions D88, D101, D127): its flight with what it is about, each piece
/// as it comes, and its end. Nothing until it writes its first piece, so a turn that never shows
/// (a stimulus chat skips) is never on the board; nothing at all without a board.
pub struct PlaneReporter {
    desk: Option<Arc<Desk>>,
    tracker: FlightTracker,
    begun: bool,
    /// A piece was dropped: the flight is told whole with the next.
    stale: bool,
}

impl PlaneReporter {
    pub fn new(link: Option<&BoardLink>, meta: FlightMeta) -> PlaneReporter {
        PlaneReporter {
            desk: link.map(|link| link.desk.clone()),
            tracker: FlightTracker::new(meta, Keeping::Whole),
            begun: false,
            stale: false,
        }
    }

    pub fn observe(&mut self, event: &AgentEvent) {
        let Some(change) = self.tracker.observe(event) else { return };
        let Some(desk) = &self.desk else { return };
        let report = match !self.begun || self.stale {
            true => FlightReport::Began(Box::new(self.tracker.flight().clone())),
            false => FlightReport::Changed { key: self.tracker.flight().meta.key.clone(), change },
        };
        self.begun = true;
        self.stale = !desk.send(Report::Flight(report));
    }

    /// The turn or activation ended.
    pub fn finish(&mut self) {
        self.end(false);
    }

    /// It was stopped, and what it wrote is not its reply (decision D101).
    pub fn cancel(&mut self) {
        self.end(true);
    }

    fn end(&mut self, cancelled: bool) {
        if let Some(desk) = &self.desk
            && std::mem::take(&mut self.begun)
        {
            let key = self.tracker.flight().meta.key.clone();
            desk.send_surely(Report::Flight(FlightReport::Ended { key, cancelled }));
        }
    }
}

impl Drop for PlaneReporter {
    /// A turn or activation dropped before it was finished (its task aborted, a panic) still
    /// ends on the board (decision D132), as cut off: what it wrote is not its reply, and no page
    /// is left showing it running.
    fn drop(&mut self) {
        self.end(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;
    use crate::runtime::{Runtime, RuntimeOptions, SessionMode};

    fn runtime(home: &Path) -> Runtime {
        Runtime::new(RuntimeOptions {
            cwd: home.to_path_buf(),
            paths: Some(Paths { home: home.to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(nypi_ai::providers::faux::faux_model()),
            session: SessionMode::Ephemeral,
            tools: Some(Vec::new()),
            ..Default::default()
        })
        .unwrap()
    }

    /// The next report, failing the test instead of hanging when none comes.
    async fn next(reports: &mut mpsc::Receiver<Report>) -> Option<Report> {
        tokio::time::timeout(std::time::Duration::from_secs(10), reports.recv()).await.expect("a report within 10 s")
    }

    /// Decision D132: a plane's flight dropped while it was showing ends on the board, as cut
    /// off; one finished first, or one that never showed, says nothing more.
    #[tokio::test]
    async fn a_plane_flight_dropped_unfinished_ends_on_the_board() {
        let home = tempfile::tempdir().unwrap();
        let (desk, mut reports) = Desk::open(home.path()).unwrap();
        let reporter = |begun| PlaneReporter {
            desk: Some(desk.clone()),
            tracker: FlightTracker::new(FlightMeta::new(Plane::Chat, "turn-1"), Keeping::Whole),
            begun,
            stale: false,
        };
        drop(reporter(true));
        match next(&mut reports).await {
            Some(Report::Flight(FlightReport::Ended { cancelled, .. })) => assert!(cancelled, "cut off, not a reply"),
            other => panic!("the flight's end, not {other:?}"),
        }
        let mut finished = reporter(true);
        finished.finish();
        assert!(matches!(next(&mut reports).await, Some(Report::Flight(FlightReport::Ended { cancelled: false, .. }))));
        drop(finished);
        drop(reporter(false));
        assert!(reports.try_recv().is_err(), "a flight ends once, and one never shown not at all");
    }

    /// A desk is the home's whatever way it is named: a record written under a link to the home
    /// (or under `/var` for `/private/var` on macOS) reaches the board that opened it by the other.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_record_written_under_another_spelling_of_the_home_reaches_its_board() {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let linked = base.path().join("linked");
        std::os::unix::fs::symlink(&home, &linked).unwrap();
        let (_desk, mut reports) = Desk::open(&linked).unwrap();
        assert!(Desk::of(&home).is_some(), "one desk for both spellings");
        committed(&home.join("stores/decisions.jsonl"), CommittedLog::Decision, Vec::new());
        assert!(matches!(next(&mut reports).await, Some(Report::Committed { log: CommittedLog::Decision, .. })));
    }

    /// Without a board in the process a runtime has no link; with one, it joins, reports, and
    /// leaves, and a hint of what a plane wrote reaches the board of that home only.
    #[tokio::test]
    async fn a_runtime_reports_to_its_homes_board_while_one_is_open() {
        let home = tempfile::tempdir().unwrap();
        assert!(runtime(home.path()).board_link().is_none(), "no board, no link");
        let (desk, mut reports) = Desk::open(home.path()).unwrap();
        assert!(Desk::open(home.path()).is_none(), "one board per home in a process");
        let only = runtime(home.path());
        let link = only.board_link().expect("a board holds the desk");
        let Some(Report::Joined { run, control, .. }) = next(&mut reports).await else { panic!("a join first") };
        assert_eq!(run, 1);
        assert!(control.upgrade().is_some());
        committed(&home.path().join("chat/turns.jsonl"), CommittedLog::ChatTurn, Vec::new());
        let elsewhere = tempfile::tempdir().unwrap();
        committed(&elsewhere.path().join("chat/turns.jsonl"), CommittedLog::ChatTurn, Vec::new());
        assert!(matches!(next(&mut reports).await, Some(Report::Committed { log: CommittedLog::ChatTurn, .. })));
        drop((link, only));
        loop {
            match next(&mut reports).await {
                Some(Report::Left { run: 1 }) => break,
                Some(_) => continue,
                None => panic!("the runtime's leaving is told"),
            }
        }
        assert!(control.upgrade().is_none(), "the board holds no runtime alive");
        drop(desk);
        drop(reports);
        assert!(Desk::of(home.path()).is_none());
    }

    /// The next hint of what was written, past the reports that are no hint.
    async fn next_hint(reports: &mut mpsc::Receiver<Report>) -> (CommittedLog, Vec<String>) {
        loop {
            match next(reports).await {
                Some(Report::Committed { log, ids }) => return (log, ids),
                Some(_) => continue,
                None => panic!("the desk closed before a hint"),
            }
        }
    }

    /// Decision D157: a goal added or changed, and a note written or archived through the vault's
    /// tools (a goal's `plan.md` among them), tell the board of their home, after the write.
    #[tokio::test]
    async fn goals_and_vault_notes_hint_the_board_of_their_home() {
        use nypi_agent::ToolContext;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let (_desk, mut reports) = Desk::open(home.path()).unwrap();

        let goals = crate::goals::GoalsFile::new(paths.goals());
        let change = crate::goals::Change { vault: Some("10-projects/garden".into()), ..Default::default() };
        let id = goals.add(crate::goals::Term::Short, "Plant the garden", &change, "test").unwrap();
        assert_eq!(next_hint(&mut reports).await, (CommittedLog::Goals, Vec::new()));
        let done = crate::goals::Change { done: Some(true), ..Default::default() };
        goals.update(&id, &done, "test").unwrap();
        assert_eq!(next_hint(&mut reports).await.0, CommittedLog::Goals);

        let store = nypi_vault::store::VaultStore::open(&paths.vault(), None).unwrap();
        let protected = Arc::new(crate::protected::Protected::new(&paths, &[]));
        let tools = crate::tools::vault::vault_tools(&store, &protected, home.path());
        let write = tools.iter().find(|tool| tool.definition().name == "vault_write").unwrap();
        let (sink, _events) = mpsc::unbounded_channel();
        let context = ToolContext::new("c1".into(), "vault_write".into(), Default::default(), sink);
        let plan = serde_json::json!({ "path": "10-projects/garden/plan.md", "content": "# Plan\n" });
        let output = write.execute(plan, context.clone()).await.unwrap();
        assert!(!output.is_error, "{output:?}");
        assert!(paths.vault().join("10-projects/garden/plan.md").is_file(), "written before the hint");
        assert_eq!(next_hint(&mut reports).await, (CommittedLog::VaultNote, Vec::new()));
        // A note refused is no change: nothing is said.
        let refused = serde_json::json!({ "path": "../outside.md", "content": "x" });
        assert!(write.execute(refused, context).await.unwrap().is_error);
        assert!(reports.try_recv().is_err(), "a refused write says nothing");
    }
}
