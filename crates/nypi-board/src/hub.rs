//! The board's live picture (decisions D56, D127): a card for each runtime of the hub's process,
//! kept current from what it reports through the home's desk (`board_link::Report`), the flights
//! of chat, the Principal, and every task's run, each scrubbed as it streams, and the way back to
//! a runtime for the user's actions (`RunControl`). Only this module knows the reports; the rest
//! of the board sees `nypi_board_proto` types. It also counts the live streams open (`Viewer`)
//! and keeps the desk's flag of whether there is one, so the hub does not send a notice of what
//! the user is reading on the board (decision D104).
//!
//! What it says goes out on two channels. The control channel (`subscribe`) carries the few
//! changes the home screen, the trace feed, and the streams' reads wait on (`Change`); the flight
//! channel (`subscribe_flights`) carries what the flights write, a piece at a time, as frames the
//! streams share (`frame::Shared`), in the order they were written. A burst of pieces from many
//! runs at once fills only the flight channel: no reader of the control channel falls behind for
//! it, so none of them reads everything again (the traces' whole week, the conversation whole)
//! because a model wrote quickly.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use nypi_board_proto::{
    LiveEvent, OriginKind, Plane as WirePlane, PlaneLive, Process, Step, TaskRef, ToolLive, ToolStatus,
};
use nypi_core::board_link::{
    CommittedLog, Desk, FlightReport, LinkTask, Report, RunCard, RunControl, RunState, RunStep,
};
use nypi_core::flight::{
    Flight, FlightChange as Change_, FlightKey, FlightOrigin, FlightStep, FlightTool, Plane, ToolState,
};
use nypi_core::inspector::ApprovalEvent;
use nypi_vault::secrets::{LiveScrubber, SecretScrubber, StreamScrub};
use tokio::sync::broadcast;

use super::frame::Shared;

/// Changes the control channel holds before a reader that does not keep up falls behind. Few are
/// sent (a card, a record written, a step of chat's), so a reader behind by this many missed a
/// burst of real changes, not of words.
const CONTROL_KEPT: usize = 1024;
/// Pieces the flight channel holds for a stream that is slow to send them.
const FLIGHTS_KEPT: usize = 4096;

/// What changed, for the home screen, the trace feed, and the streams' reads (the control
/// channel). What the flights write is on the flight channel (`Hub::subscribe_flights`).
#[derive(Clone, Debug)]
pub enum Change {
    /// Cards, steps, or approvals changed.
    Now,
    /// Stored state may have changed (a run settled, an alert, a task began).
    Stored,
    /// Something happened in a run that its task's story shows.
    Story { process: String },
    /// A plane wrote a record to one of its logs (decision D122): the streams that show that log
    /// read it now.
    Committed { log: CommittedLog, ids: Vec<String> },
    /// Chat's flight began, changed its step, or ended: its turn for the user is a trace of its
    /// own while in flight (`traces::live_traces`), which the trace feed reads again. Said once
    /// for each such change, never for a piece of what it writes.
    ChatMoved,
}

/// The plane and the id (the activation, turn, or run) of a flight's event; None for an event
/// that is not a flight's.
pub fn flight_of(event: &LiveEvent) -> Option<(WirePlane, &str)> {
    match event {
        LiveEvent::Plane { live } => Some((live.plane, &live.id)),
        LiveEvent::PlaneDelta { plane, id, .. }
        | LiveEvent::PlaneTool { plane, id, .. }
        | LiveEvent::PlaneEnd { plane, id, .. } => Some((*plane, id)),
        _ => None,
    }
}

/// What one report changes: for the control channel, or for the flight channel.
enum Out {
    Control(Change),
    /// A flight's event; `streamed` when it is a piece scrubbed as it streamed (`Shared::scrubbed`).
    Flight {
        event: Box<LiveEvent>,
        streamed: bool,
    },
}

impl Out {
    fn flight(event: LiveEvent) -> Out {
        Out::Flight { event: Box::new(event), streamed: false }
    }

    fn plane(live: PlaneLive) -> Out {
        Out::flight(LiveEvent::Plane { live })
    }
}

/// A flight as viewers see it: everything it wrote, scrubbed as it streams, so a secret split
/// between two pieces is never shown in part (decision D101).
struct Flying {
    live: PlaneLive,
    thinking: StreamScrub,
    text: StreamScrub,
    /// Its number among Chat's turns for the user (`UserTurns::begun`), when it is one.
    user_turn: Option<u64>,
}

fn wire_plane(plane: Plane) -> WirePlane {
    match plane {
        Plane::Chat => WirePlane::Chat,
        Plane::Principal => WirePlane::Principal,
        Plane::Worker => WirePlane::Worker,
    }
}

fn origin_kind(origin: FlightOrigin) -> OriginKind {
    match origin {
        FlightOrigin::Other => OriginKind::Other,
        FlightOrigin::UserSay => OriginKind::UserSay,
        FlightOrigin::ChatLookup => OriginKind::ChatLookup,
        FlightOrigin::PrincipalStimulus => OriginKind::PrincipalStimulus,
        FlightOrigin::Activation => OriginKind::Activation,
        FlightOrigin::Task => OriginKind::Task,
    }
}

impl Flying {
    fn new(flight: &Flight, scrubber: &SecretScrubber) -> Flying {
        let meta = &flight.meta;
        let mut flying = Flying {
            live: PlaneLive {
                plane: wire_plane(meta.key.plane),
                id: meta.key.id.clone(),
                origin_kind: origin_kind(meta.origin_kind),
                model: meta.model.clone(),
                started_at: flight.started_at.clone(),
                step: Step::Thinking { since: now() },
                turn_id: meta.turn_id.clone(),
                task_id: meta.task_id.clone(),
                activation_id: meta.activation_id.clone(),
                trace_id: meta.trace_id.clone(),
                ..Default::default()
            },
            thinking: StreamScrub::default(),
            text: StreamScrub::default(),
            user_turn: None,
        };
        flying.live.thinking = flying.thinking.push(scrubber, &flight.thinking);
        flying.live.text = flying.text.push(scrubber, &flight.text);
        flying.live.tools = flight.tools.iter().map(|tool| tool_live(tool, scrubber)).collect();
        flying.live.tail = tail_of(&flying.live.text, nypi_board_proto::TAIL_CHARS);
        flying
    }

    /// A piece of reasoning or reply; returns its event for viewers, scrubbed across the pieces.
    fn delta(&mut self, scrubber: &SecretScrubber, thinking: bool, piece: &str) -> Out {
        let stream = if thinking { &mut self.thinking } else { &mut self.text };
        let text = stream.push(scrubber, piece);
        let seq = self.live.seq + 1;
        self.live.take_delta(seq, thinking, &text, &now());
        let event = LiveEvent::PlaneDelta { plane: self.live.plane, id: self.live.id.clone(), seq, thinking, text };
        Out::Flight { event: Box::new(event), streamed: true }
    }

    fn tool(&mut self, tool: ToolLive) -> Out {
        let seq = self.live.seq + 1;
        self.live.take_tool(seq, &tool);
        Out::flight(LiveEvent::PlaneTool { plane: self.live.plane, id: self.live.id.clone(), seq, tool })
    }

    /// A new reply that starts its text again: what the last one wrote is in the story now.
    fn clear(&mut self) {
        self.live.thinking.clear();
        self.live.text.clear();
        self.live.tail.clear();
        self.thinking = StreamScrub::default();
        self.text = StreamScrub::default();
    }

    /// Put the flight in the step its last change says, when that is not the step it shows
    /// already; returns whether it changed. A tool's step is told apart by its call, so one tool
    /// called twice in a row shows the second call's summary.
    fn step(&mut self, step: FlightStep, scrubber: &SecretScrubber) -> bool {
        let next = match (&self.live.step, step) {
            (Step::Thinking { .. }, FlightStep::Thinking) | (Step::Writing { .. }, FlightStep::Writing) => {
                return false;
            }
            (_, FlightStep::Thinking) => Step::Thinking { since: now() },
            (_, FlightStep::Writing) => Step::Writing { since: now() },
            (shown, FlightStep::Tool { name, summary }) => {
                let summary = scrubber.scrub(&summary);
                if matches!(shown, Step::Tool { name: n, summary: s, .. } if *n == name && *s == summary) {
                    return false;
                }
                Step::Tool { since: now(), name, summary }
            }
        };
        self.live.step = next;
        true
    }
}

fn tool_live(tool: &FlightTool, scrubber: &SecretScrubber) -> ToolLive {
    ToolLive {
        call_id: tool.call_id.clone(),
        name: tool.name.clone(),
        summary: scrubber.scrub(&tool.summary),
        status: match tool.state {
            ToolState::Running => ToolStatus::Running,
            ToolState::Ok => ToolStatus::Ok,
            ToolState::Failed => ToolStatus::Failed,
        },
        duration_ms: tool.duration_ms,
        output_tail: scrubber.scrub(&tool.output_tail),
    }
}

fn tail_of(text: &str, chars: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(chars)).collect()
}

/// A tool call waiting for the user, as its runtime reported it.
#[derive(Clone, Debug)]
pub struct Approval {
    pub id: String,
    pub process: String,
    pub agent: String,
    pub tool: String,
    pub summary: String,
    pub reason: String,
    pub task: Option<TaskRef>,
    pub since: String,
}

/// A reporting runtime, as its card shows it.
struct Card {
    process: Process,
    control: Weak<dyn RunControl>,
    run: RunState,
    approvals: BTreeMap<String, Approval>,
}

#[derive(Default)]
struct State {
    cards: BTreeMap<String, Card>,
    /// Chat's turn and the Principal's activation in flight, one each.
    planes: BTreeMap<Plane, Flying>,
    /// Every task's run in flight, by its card.
    workers: BTreeMap<String, Flying>,
    /// Live streams open that count as somebody reading.
    viewers: usize,
    /// Chat's turns for the user begun so far (`UserTurns`).
    user_turns_begun: u64,
    /// The last of them that ended, newest last, at most `USER_TURNS_KEPT`.
    user_turns_ended: VecDeque<UserTurnEnded>,
}

/// The ended turns for the user the hub keeps for the replies on their way to Chat
/// (`UserTurns::ended`): a reply that waits on more turns than these is let go by its age alone.
const USER_TURNS_KEPT: usize = 16;

/// Chat's turns for the user (flights of origin `UserSay`) as the board saw them: how many began,
/// the last of them that ended, and whether chat has a flight now. What a reply sent to Chat waits
/// on (`Board::reply_admitted`): a turn for the user that began after it was sent and ended with
/// no record of its own in `chat/turns.jsonl` was cut off, with the reply in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserTurns {
    pub begun: u64,
    pub ended: Vec<UserTurnEnded>,
    pub chat_flying: bool,
}

/// A turn for the user that ended: its number among those begun, the turn its record is kept
/// under (`TurnRecord::turn_id`), and when the board heard it end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserTurnEnded {
    pub seq: u64,
    pub turn_id: Option<String>,
    pub at: Instant,
}

pub struct Hub {
    state: Mutex<State>,
    /// The control channel (`Change`).
    changes: broadcast::Sender<Change>,
    /// The flight channel: every flight's events, in the order the reports came, so a piece's
    /// `seq` and a flight's beginning and end reach a stream in order.
    flights: broadcast::Sender<Arc<Shared>>,
    /// Changes the home screen shows said so far: one more as each is said (`now_changed`).
    now_dirty: AtomicU64,
    /// How many of `now_dirty` the home screen published last was read after: set only once a
    /// read is published (`super::refresh_now`), to what `now_dirty` was as the read began. A
    /// stream that opens while the two are equal is sent the home screen published already
    /// (`web::live`); one that opens while a read is under way, or after a change said during
    /// it, waits for a read of its own.
    now_published: AtomicU64,
    /// Pieces of flights handed on so far, for the tests that flood the flight channel.
    #[cfg(test)]
    pieces: AtomicU64,
    /// The secret store's, as it reads now: what streams in is scrubbed here, piece by piece.
    scrubber: Arc<LiveScrubber>,
    /// The desk the hub's runtimes report to, when the board runs inside the hub (decision D127).
    desk: Option<Arc<Desk>>,
    /// Whether someone has a live stream open: the desk's, which the hub reads, or the board's own.
    viewed: Arc<AtomicBool>,
}

/// How an action reached a run.
#[derive(Debug, PartialEq, Eq)]
pub enum Reach {
    Delivered,
    /// No runtime has it.
    Gone,
    /// The runtime is idle: there is no run to act on.
    Idle,
}

impl Default for Hub {
    fn default() -> Self {
        Hub::new(Arc::new(LiveScrubber::fixed(SecretScrubber::default())), None)
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn card_id(run: u64) -> String {
    format!("r{run}")
}

impl Hub {
    pub fn new(scrubber: Arc<LiveScrubber>, desk: Option<Arc<Desk>>) -> Hub {
        let viewed = desk.as_ref().map(|desk| desk.viewers()).unwrap_or_default();
        Hub {
            state: Mutex::default(),
            changes: broadcast::channel(CONTROL_KEPT).0,
            flights: broadcast::channel(FLIGHTS_KEPT).0,
            // Nothing published yet: the first reader reads it.
            now_dirty: AtomicU64::new(1),
            now_published: AtomicU64::new(0),
            #[cfg(test)]
            pieces: AtomicU64::new(0),
            scrubber,
            desk,
            viewed,
        }
    }

    /// The control channel: what the home screen, the trace feed, and the streams' reads wait on.
    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    /// The flight channel: every flight's events, in order, as frames the streams share.
    pub fn subscribe_flights(&self) -> broadcast::Receiver<Arc<Shared>> {
        self.flights.subscribe()
    }

    /// Stored state changed outside any runtime (the user acknowledged an item).
    pub fn nudge(&self) {
        self.changed(Change::Stored);
    }

    /// The home screen is to be read again: a change it shows was said, or something it shows
    /// changed without a word (`publish_now`'s signals and look).
    pub fn now_changed(&self) {
        self.now_dirty.fetch_add(1, Ordering::SeqCst);
    }

    /// The changes said as the home screen begins to be read again: what `now_published` is
    /// given once that read is published. A change said meanwhile is after it.
    pub fn now_reading(&self) -> u64 {
        self.now_dirty.load(Ordering::SeqCst)
    }

    /// The home screen read from `now_reading`'s `read` was published.
    pub fn now_published(&self, read: u64) {
        self.now_published.fetch_max(read, Ordering::SeqCst);
    }

    /// Whether the home screen published shows every change said: none was said since the read
    /// it was published from began, and no read is under way for one.
    pub fn now_is_current(&self) -> bool {
        self.now_published.load(Ordering::SeqCst) == self.now_dirty.load(Ordering::SeqCst)
    }

    fn changed(&self, change: Change) {
        // Marked before it is sent, so a stream opening while the home screen waits to be read
        // again never takes the one published as current.
        if matches!(change, Change::Now | Change::Stored | Change::Committed { .. }) {
            self.now_changed();
        }
        let _ = self.changes.send(change);
    }

    /// Pieces of flights handed on so far.
    #[cfg(test)]
    pub fn pieces(&self) -> u64 {
        self.pieces.load(Ordering::Relaxed)
    }

    /// Streams that follow the flight channel now.
    #[cfg(test)]
    pub fn flight_followers(&self) -> usize {
        self.flights.receiver_count()
    }

    /// Reports the board's queue dropped because it fell behind.
    pub fn dropped(&self) -> u64 {
        self.desk.as_ref().map_or(0, |desk| desk.dropped())
    }

    /// What chat or the Principal is doing now, with all it wrote, while it is in flight. A
    /// worker's flight is its run's (`flight`), and the harness has none.
    pub fn plane(&self, plane: WirePlane) -> Option<PlaneLive> {
        let plane = match plane {
            WirePlane::Chat => Plane::Chat,
            WirePlane::Principal => Plane::Principal,
            WirePlane::Worker | WirePlane::Harness => return None,
        };
        self.state.lock().unwrap().planes.get(&plane).map(|flying| flying.live.clone())
    }

    /// The run on card `process` as far as it was written (decision D101).
    pub fn flight(&self, process: &str) -> Option<PlaneLive> {
        self.state.lock().unwrap().workers.get(process).map(|flying| flying.live.clone())
    }

    /// Chat's turns for the user so far, the last that ended, and whether chat is in flight now.
    pub fn user_turns(&self) -> UserTurns {
        let state = self.state.lock().unwrap();
        UserTurns {
            begun: state.user_turns_begun,
            ended: state.user_turns_ended.iter().cloned().collect(),
            chat_flying: state.planes.contains_key(&Plane::Chat),
        }
    }

    /// Every task's run in flight (decision D107): what a stream that watches every run is told
    /// first.
    pub fn worker_flights(&self) -> Vec<PlaneLive> {
        self.state.lock().unwrap().workers.values().map(|flying| flying.live.clone()).collect()
    }

    pub fn processes(&self) -> Vec<Process> {
        let state = self.state.lock().unwrap();
        state.cards.values().map(shown).collect()
    }

    pub fn approvals(&self) -> Vec<Approval> {
        self.state.lock().unwrap().cards.values().flat_map(|card| card.approvals.values().cloned()).collect()
    }

    /// The card of the runtime working on this task.
    pub fn running(&self, task: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        state
            .cards
            .values()
            .find(|card| card.process.task.as_ref().is_some_and(|t| t.id == task))
            .map(|card| card.process.id.clone())
    }

    /// Take in one report of a runtime's. Its flight events are sent under the state's lock, so
    /// two reports taken in at once (the desk's and a test's) reach the flight channel in the
    /// order they changed the flights, and a piece never comes before its flight's beginning.
    pub fn apply(&self, report: Report) {
        let scrubber = self.scrubber.current();
        let mut controls = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            let mut chat_moved = false;
            for out in apply(&mut state, report, &scrubber) {
                match out {
                    Out::Control(change) => controls.push(change),
                    Out::Flight { event, streamed } => {
                        chat_moved |= matches!(&*event, LiveEvent::Plane { live } if live.plane == WirePlane::Chat)
                            || matches!(&*event, LiveEvent::PlaneEnd { plane: WirePlane::Chat, .. });
                        #[cfg(test)]
                        self.pieces.fetch_add(1, Ordering::Relaxed);
                        let shared =
                            if streamed { Shared::scrubbed(*event, scrubber.clone()) } else { Shared::new(*event) };
                        let _ = self.flights.send(shared);
                    }
                }
            }
            if chat_moved {
                controls.push(Change::ChatMoved);
            }
        }
        for change in controls {
            self.changed(change);
        }
    }

    /// One more live stream open, until the guard is dropped; it counts as somebody reading.
    pub fn viewer(&self) -> Viewer<'_> {
        self.view(true);
        Viewer { hub: self }
    }

    /// Live streams open that count as somebody reading.
    #[cfg(test)]
    pub fn viewers(&self) -> usize {
        self.state.lock().unwrap().viewers
    }

    fn view(&self, opened: bool) {
        let mut state = self.state.lock().unwrap();
        state.viewers = if opened { state.viewers + 1 } else { state.viewers.saturating_sub(1) };
        self.viewed.store(state.viewers > 0, Ordering::Relaxed);
    }

    /// Answer an approval wherever it waits.
    pub fn answer(&self, approval: &str, approved: bool, reason: Option<String>) -> Reach {
        let control = {
            let state = self.state.lock().unwrap();
            state.cards.values().find(|card| card.approvals.contains_key(approval)).map(|card| card.control.clone())
        };
        match control.and_then(|control| control.upgrade()) {
            Some(control) if control.answer(approval, approved, reason) => Reach::Delivered,
            _ => Reach::Gone,
        }
    }

    /// The control of the runtime on card `process` while it runs.
    fn running_control(&self, process: &str) -> Result<Arc<dyn RunControl>, Reach> {
        let state = self.state.lock().unwrap();
        let card = state.cards.get(process).ok_or(Reach::Gone)?;
        if card.run.run_started.is_none() {
            return Err(Reach::Idle);
        }
        card.control.upgrade().ok_or(Reach::Gone)
    }

    /// Cut short the tool call the run is carrying out now (decision D107).
    pub fn interrupt_tool(&self, process: &str) -> Reach {
        self.running_control(process).map_or_else(
            |reach| reach,
            |control| {
                control.interrupt_tool();
                Reach::Delivered
            },
        )
    }

    pub fn stop(&self, process: &str) -> Reach {
        self.running_control(process).map_or_else(
            |reach| reach,
            |control| {
                control.stop();
                Reach::Delivered
            },
        )
    }

    pub fn message(&self, process: &str, text: String) -> Reach {
        self.running_control(process).map_or_else(
            |reach| reach,
            |control| {
                control.steer(text);
                Reach::Delivered
            },
        )
    }
}

/// A live stream open on the board: counted while it lives.
pub struct Viewer<'a> {
    hub: &'a Hub,
}

impl Drop for Viewer<'_> {
    fn drop(&mut self) {
        self.hub.view(false);
    }
}

fn task_ref(task: &Option<LinkTask>) -> Option<TaskRef> {
    task.as_ref().map(|task| TaskRef { id: task.id.clone(), goal: task.title.clone() })
}

/// A card's process as the page shows it: its run's step, and an approval waiting in front of
/// it. What the run writes is its flight's.
fn shown(card: &Card) -> Process {
    let mut process = card.process.clone();
    let since = card.run.since.clone();
    process.step = match &card.run.step {
        RunStep::Idle => Step::Idle,
        RunStep::Waiting => Step::Waiting { since },
        RunStep::Thinking => Step::Thinking { since },
        RunStep::Writing => Step::Writing { since },
        RunStep::Tool { name, summary } => Step::Tool { since, name: name.clone(), summary: summary.clone() },
        RunStep::Retrying { attempt, max_attempts, delay_ms, error } => Step::Retrying {
            since,
            attempt: *attempt,
            max_attempts: *max_attempts,
            delay_ms: *delay_ms,
            error: error.clone(),
        },
        RunStep::Compacting { reason } => Step::Compacting { since, reason: reason.clone() },
    };
    if let Some(approval) = card.approvals.values().next() {
        process.step =
            Step::Approval { since: approval.since.clone(), id: approval.id.clone(), tool: approval.tool.clone() };
    }
    process.context_tokens = card.run.context_tokens;
    process.run_cost = card.run.run_cost;
    process.run_started = card.run.run_started.clone();
    process
}

fn set_card(process: &mut Process, card: RunCard) {
    process.front_end = card.front_end;
    process.agent = card.agent;
    process.model = card.model;
    process.context_window = card.context_window;
    process.cwd = card.cwd;
    process.task = task_ref(&card.task);
}

/// What one report changes in the picture.
fn apply(state: &mut State, report: Report, scrubber: &SecretScrubber) -> Vec<Out> {
    match report {
        Report::Joined { run, card, control } => {
            let id = card_id(run);
            let mut process = Process {
                id: id.clone(),
                pid: std::process::id(),
                front_end: String::new(),
                agent: String::new(),
                model: String::new(),
                cwd: String::new(),
                connected_at: now(),
                task: None,
                step: Step::Idle,
                context_tokens: 0,
                context_window: 0,
                run_cost: 0.0,
                run_started: None,
                dropped: 0,
            };
            set_card(&mut process, card);
            state.cards.insert(id, Card { process, control, run: RunState::default(), approvals: BTreeMap::new() });
            vec![Out::Control(Change::Now)]
        }
        Report::Card { run, card } => {
            let Some(known) = state.cards.get_mut(&card_id(run)) else { return Vec::new() };
            let task_changed = known.process.task.as_ref().map(|t| &t.id) != card.task.as_ref().map(|t| &t.id);
            set_card(&mut known.process, card);
            if task_changed {
                vec![Out::Control(Change::Now), Out::Control(Change::Stored)]
            } else {
                vec![Out::Control(Change::Now)]
            }
        }
        Report::Run { run, state: run_state } => {
            let Some(known) = state.cards.get_mut(&card_id(run)) else { return Vec::new() };
            known.run = run_state;
            vec![Out::Control(Change::Now)]
        }
        Report::Approval { run, event } => {
            let Some(known) = state.cards.get_mut(&card_id(run)) else { return Vec::new() };
            match event {
                ApprovalEvent::Waiting { id, tool, summary, reason } => {
                    let approval = Approval {
                        id: id.clone(),
                        process: known.process.id.clone(),
                        agent: known.process.agent.clone(),
                        tool,
                        summary,
                        reason,
                        task: known.process.task.clone(),
                        since: now(),
                    };
                    known.approvals.insert(id, approval);
                }
                ApprovalEvent::Closed { id } => {
                    known.approvals.remove(&id);
                }
            }
            vec![Out::Control(Change::Now)]
        }
        Report::Flight(flight) => apply_flight(state, flight, scrubber),
        Report::Story { run } => vec![Out::Control(Change::Story { process: card_id(run) })],
        Report::Stored => vec![Out::Control(Change::Stored)],
        Report::Committed { log, ids } => vec![Out::Control(Change::Committed { log, ids })],
        Report::Left { run } => {
            let id = card_id(run);
            state.cards.remove(&id);
            let mut changes = vec![Out::Control(Change::Now), Out::Control(Change::Stored)];
            if let Some(flying) = state.workers.remove(&id) {
                let (plane, id) = (flying.live.plane, flying.live.id);
                changes.push(Out::flight(LiveEvent::PlaneEnd { plane, id, cancelled: false }));
            }
            changes
        }
    }
}

/// The flight `key` names, if it is the one the picture holds.
fn flying<'a>(state: &'a mut State, key: &FlightKey) -> Option<&'a mut Flying> {
    let flying = match key.plane {
        Plane::Worker => state.workers.get_mut(&key.id),
        plane => state.planes.get_mut(&plane),
    };
    flying.filter(|flying| flying.live.id == key.id)
}

fn apply_flight(state: &mut State, report: FlightReport, scrubber: &SecretScrubber) -> Vec<Out> {
    match report {
        FlightReport::Began(flight) => {
            let key = &flight.meta.key;
            let mut flying = Flying::new(&flight, scrubber);
            if key.plane == Plane::Chat && flight.meta.origin_kind == FlightOrigin::UserSay {
                // A flight told whole again is the same turn, not one more.
                flying.user_turn = match state.planes.get(&Plane::Chat).filter(|known| known.live.id == key.id) {
                    Some(known) => known.user_turn,
                    None => {
                        state.user_turns_begun += 1;
                        Some(state.user_turns_begun)
                    }
                };
            }
            let live = flying.live.clone();
            match flight.meta.key.plane {
                Plane::Worker => state.workers.insert(flight.meta.key.id.clone(), flying),
                plane => state.planes.insert(plane, flying),
            };
            vec![Out::plane(live)]
        }
        FlightReport::Changed { key, change } => {
            let worker = key.plane == Plane::Worker;
            let Some(flying) = flying(state, &key) else { return Vec::new() };
            let step = nypi_core::flight::step_of(&change);
            let mut changes = Vec::new();
            match change {
                Change_::Reply { cleared, separator } => {
                    if cleared {
                        flying.clear();
                        changes.push(Out::plane(flying.live.clone()));
                    }
                    if let Some(separator) = separator {
                        changes.push(flying.delta(scrubber, false, &separator));
                    }
                }
                Change_::Delta { thinking, text } => changes.push(flying.delta(scrubber, thinking, &text)),
                Change_::Tool(tool) => changes.push(flying.tool(tool_live(&tool, scrubber))),
            }
            // Chat's and the Principal's cards show their step as it changes; a run's card has
            // its step from the run (`Report::Run`).
            if step.is_some_and(|step| flying.step(step, scrubber)) && !worker {
                changes.push(Out::plane(flying.live.clone()));
            }
            changes
        }
        FlightReport::Ended { key, cancelled } => {
            let plane = wire_plane(key.plane);
            let ended = match key.plane {
                Plane::Worker => state.workers.remove(&key.id),
                kind => match state.planes.get(&kind).is_some_and(|flying| flying.live.id == key.id) {
                    true => state.planes.remove(&kind),
                    false => None,
                },
            };
            if let Some(flying) = &ended
                && let Some(seq) = flying.user_turn
            {
                if state.user_turns_ended.len() == USER_TURNS_KEPT {
                    state.user_turns_ended.pop_front();
                }
                let turn_id = flying.live.turn_id.clone();
                state.user_turns_ended.push_back(UserTurnEnded { seq, turn_id, at: Instant::now() });
            }
            let mut changes = vec![Out::flight(LiveEvent::PlaneEnd { plane, id: key.id.clone(), cancelled })];
            // The cards of chat and the Principal go back to idle.
            if key.plane != Plane::Worker {
                let ended = ended.map(|flying| flying.live).unwrap_or_default();
                changes.push(Out::plane(PlaneLive { plane, id: key.id, step: Step::Idle, ..ended }));
            }
            changes
        }
    }
}

#[cfg(test)]
mod tests {
    use nypi_core::flight::{FlightMeta, FlightTracker, Keeping};

    use super::*;

    fn secret_hub() -> Hub {
        use nypi_vault::secrets::{Handle, Secret};
        let handle = Handle::parse("cred://api/main").unwrap();
        let scrubber = SecretScrubber::new([(handle, Secret::new("tok-4f9a-very-secret"))]);
        Hub::new(Arc::new(LiveScrubber::fixed(scrubber)), None)
    }

    /// The pieces and ends a flight stream was handed (its whole-flight events left out).
    fn written(flights: &mut broadcast::Receiver<Arc<Shared>>) -> Vec<LiveEvent> {
        std::iter::from_fn(|| flights.try_recv().ok())
            .map(|shared| shared.event().clone())
            .filter(|event| !matches!(event, LiveEvent::Plane { .. }))
            .collect()
    }

    fn began(plane: Plane, id: &str) -> Report {
        let mut meta = FlightMeta::new(plane, id);
        meta.origin_kind = FlightOrigin::UserSay;
        meta.model = "fast".into();
        meta.turn_id = Some("turn-1".into());
        Report::Flight(FlightReport::Began(Box::new(FlightTracker::new(meta, Keeping::Whole).flight().clone())))
    }

    fn changed(plane: Plane, id: &str, change: Change_) -> Report {
        Report::Flight(FlightReport::Changed { key: FlightKey { plane, id: id.into() }, change })
    }

    fn tool(state: ToolState, output: &str) -> FlightTool {
        FlightTool {
            call_id: "c1".into(),
            name: "vault_search".into(),
            summary: "keys".into(),
            state,
            started: std::time::Instant::now(),
            duration_ms: None,
            output_tail: output.into(),
        }
    }

    /// Everything a plane writes is kept while it is in flight, with what it is about, scrubbed as
    /// it streams, so a page that opens in the middle has it all and a split secret never shows.
    #[test]
    fn a_planes_flight_is_kept_whole_and_scrubbed_across_pieces() {
        let hub = secret_hub();
        let mut changes = hub.subscribe_flights();
        hub.apply(began(Plane::Chat, "pulse-1"));
        let delta = |thinking: bool, text: &str| {
            changed(Plane::Chat, "pulse-1", Change_::Delta { thinking, text: text.into() })
        };
        hub.apply(delta(true, "Look it up."));
        hub.apply(delta(false, "The key is tok-4f9a-ve"));
        hub.apply(delta(false, "ry-secret, rotate it."));
        hub.apply(changed(
            Plane::Chat,
            "pulse-1",
            Change_::Tool(tool(ToolState::Running, "found tok-4f9a-very-secret")),
        ));
        let live = hub.plane(WirePlane::Chat).unwrap();
        assert_eq!(
            (live.origin_kind, live.turn_id.as_deref(), live.brief),
            (OriginKind::UserSay, Some("turn-1"), false)
        );
        assert_eq!((live.model.as_str(), live.thinking.as_str()), ("fast", "Look it up."));
        assert_eq!(live.text, "The key is [REDACTED:cred://api/main], rotate it.");
        assert_eq!((live.seq, live.tools.len(), live.tools[0].status), (4, 1, ToolStatus::Running));
        assert_eq!(live.tools[0].output_tail, "found [REDACTED:cred://api/main]");
        let streamed = written(&mut changes);
        let text: String = streamed
            .iter()
            .filter_map(|piece| match piece {
                LiveEvent::PlaneDelta { thinking: false, text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert!(!text.contains("tok-4f9a"), "{text}");
        assert_eq!(text, live.text, "the pieces add up to the snapshot");

        // A flight told again whole replaces what was held; its end takes it away.
        hub.apply(began(Plane::Chat, "pulse-1"));
        assert_eq!(hub.plane(WirePlane::Chat).unwrap().seq, 0);
        let key = FlightKey { plane: Plane::Chat, id: "pulse-1".into() };
        hub.apply(Report::Flight(FlightReport::Ended { key, cancelled: true }));
        assert!(hub.plane(WirePlane::Chat).is_none());
        assert!(matches!(written(&mut changes).last(), Some(LiveEvent::PlaneEnd { cancelled: true, .. })));
    }

    /// Decision D148: a flight's step is what it does now, as a fact and never a sentence. It
    /// thinks from its start, writes with its first words, runs the tool it calls (the summary
    /// scrubbed), thinks again when the call is back, and is idle once it ended. A card is told
    /// whole again only where no piece says the same.
    #[test]
    fn a_flights_step_is_what_it_does_now() {
        let hub = secret_hub();
        let mut changes = hub.subscribe_flights();
        let step = |hub: &Hub| hub.plane(WirePlane::Principal).map(|live| live.step);
        let call = |state: ToolState, output: &str| {
            let call = FlightTool { summary: "tok-4f9a-very-secret in keys".into(), ..tool(state, output) };
            changed(Plane::Principal, "a-1", Change_::Tool(call))
        };
        hub.apply(began(Plane::Principal, "a-1"));
        assert!(matches!(step(&hub), Some(Step::Thinking { .. })));
        hub.apply(changed(Plane::Principal, "a-1", Change_::Delta { thinking: true, text: "Hm.".into() }));
        assert!(matches!(step(&hub), Some(Step::Thinking { .. })));
        hub.apply(changed(Plane::Principal, "a-1", Change_::Delta { thinking: false, text: "Looking.".into() }));
        assert!(matches!(step(&hub), Some(Step::Writing { .. })));
        hub.apply(call(ToolState::Running, ""));
        let running = step(&hub).unwrap();
        assert!(
            matches!(&running, Step::Tool { name, summary, .. }
                if name == "vault_search" && summary == "[REDACTED:cred://api/main] in keys"),
            "{running:?}"
        );
        // What the command prints is no new step: the step keeps when it began.
        hub.apply(call(ToolState::Running, "one note"));
        assert_eq!(step(&hub), Some(running));
        hub.apply(call(ToolState::Ok, "one note"));
        assert!(matches!(step(&hub), Some(Step::Thinking { .. })));
        let key = FlightKey { plane: Plane::Principal, id: "a-1".into() };
        hub.apply(Report::Flight(FlightReport::Ended { key, cancelled: false }));
        assert_eq!(step(&hub), None);

        // The cards told whole: the flight as it began, the tool's step, thinking after it, and
        // idle at its end. A piece of its thinking or its reply moves the step on its own.
        let told: Vec<Step> = std::iter::from_fn(|| changes.try_recv().ok())
            .filter_map(|shared| match shared.event() {
                LiveEvent::Plane { live } => Some(live.step.clone()),
                _ => None,
            })
            .collect();
        assert!(
            matches!(told.as_slice(), [Step::Thinking { .. }, Step::Tool { .. }, Step::Thinking { .. }, Step::Idle]),
            "{told:?}"
        );
    }

    /// A run reports like any runtime: its card shows its step, its flight the end of what it
    /// writes, an approval waits in front of the step, and the user's actions reach it through its
    /// control.
    struct Recorded(Mutex<Vec<String>>);

    impl RunControl for Recorded {
        fn answer(&self, id: &str, approved: bool, _: Option<String>) -> bool {
            self.0.lock().unwrap().push(format!("answer {id} {approved}"));
            true
        }
        fn stop(&self) {
            self.0.lock().unwrap().push("stop".into());
        }
        fn interrupt_tool(&self) {
            self.0.lock().unwrap().push("interrupt".into());
        }
        fn steer(&self, text: String) {
            self.0.lock().unwrap().push(format!("steer {text}"));
        }
    }

    #[test]
    fn a_runs_card_follows_its_reports_and_the_users_actions_reach_it() {
        let hub = secret_hub();
        let control = Arc::new(Recorded(Mutex::default()));
        let weak: Weak<dyn RunControl> = Arc::downgrade(&(control.clone() as Arc<dyn RunControl>));
        let card = RunCard { front_end: "task".into(), agent: "Lucia".into(), ..Default::default() };
        hub.apply(Report::Joined { run: 3, card, control: weak });
        assert_eq!(hub.stop("r3"), Reach::Idle, "no run, nothing to stop");
        assert_eq!(hub.stop("r9"), Reach::Gone);
        let running = RunState { step: RunStep::Writing, run_started: Some(now()), ..Default::default() };
        hub.apply(Report::Run { run: 3, state: running });
        let mut meta = FlightMeta::new(Plane::Worker, "r3");
        meta.task_id = Some("t-1".into());
        meta.origin_kind = FlightOrigin::Task;
        hub.apply(Report::Flight(FlightReport::Began(Box::new(
            FlightTracker::new(meta, Keeping::CurrentReply).flight().clone(),
        ))));
        hub.apply(changed(
            Plane::Worker,
            "r3",
            Change_::Delta { thinking: false, text: "Checking tok-4f9a-very-secret".into() },
        ));
        assert!(matches!(hub.processes()[0].step, Step::Writing { .. }));
        let flight = hub.flight("r3").unwrap();
        assert!(matches!(flight.step, Step::Writing { .. }), "{:?}", flight.step);
        assert_eq!(flight.tail, "Checking [REDACTED:cred://api/main]");
        assert_eq!((flight.task_id.as_deref(), flight.origin_kind), (Some("t-1"), OriginKind::Task));
        hub.apply(Report::Approval {
            run: 3,
            event: ApprovalEvent::Waiting {
                id: "a1".into(),
                tool: "bash".into(),
                summary: "rm".into(),
                reason: "deletes".into(),
            },
        });
        assert!(matches!(&hub.processes()[0].step, Step::Approval { id, .. } if id == "a1"));
        assert_eq!(hub.answer("a1", false, None), Reach::Delivered);
        hub.apply(Report::Approval { run: 3, event: ApprovalEvent::Closed { id: "a1".into() } });
        assert!(matches!(hub.processes()[0].step, Step::Writing { .. }), "the approval gives the step back");
        assert_eq!(hub.answer("a1", true, None), Reach::Gone);
        assert_eq!(hub.interrupt_tool("r3"), Reach::Delivered);
        assert_eq!(hub.message("r3", "faster".into()), Reach::Delivered);
        assert_eq!(*control.0.lock().unwrap(), ["answer a1 false", "interrupt", "steer faster"]);
        hub.apply(Report::Left { run: 3 });
        assert!(hub.processes().is_empty() && hub.worker_flights().is_empty());
    }

    /// Decision D104: open live streams are counted while they live, and the flag the hub reads
    /// says whether there is one.
    #[test]
    fn viewers_are_counted_and_the_hub_reads_whether_there_is_one() {
        let home = tempfile::tempdir().unwrap();
        let (desk, _reports) = Desk::open(home.path()).unwrap();
        let flag = desk.viewers();
        let hub = Hub::new(Arc::new(LiveScrubber::fixed(SecretScrubber::default())), Some(desk));
        let first = hub.viewer();
        let second = hub.viewer();
        assert_eq!(hub.viewers(), 2);
        assert!(flag.load(Ordering::Relaxed));
        drop(first);
        assert!(flag.load(Ordering::Relaxed), "one still watches");
        drop(second);
        assert!(!flag.load(Ordering::Relaxed));
    }
}
