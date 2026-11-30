//! The board's live picture (decision D56): one entry per connected process, kept current from
//! what its board link sends, and the way back to it for the owner's actions. Only this module
//! knows the link protocol; the rest of the board sees `nypi_board_proto` types. It also counts
//! the live streams open (`Viewer`), and tells every process whether there is one, so the hub
//! does not send a notice of what the user is reading on the board (decision D104).

use std::collections::BTreeMap;
use std::sync::Mutex;

use std::sync::Arc;

use nypi_board_proto::{PlaneLive, Process, Step, TaskRef, ToolLive};
use nypi_core::board_link::{CommittedLog, Flight, FlightTool, LinkDown, LinkTask, LinkUp};
use nypi_vault::secrets::{LiveScrubber, SecretScrubber, StreamScrub};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc};

pub use nypi_core::board_link::argument_summary;

/// How much of the reply being written a live card keeps.
const TAIL: usize = 1200;

/// What changed, for the live stream.
#[derive(Clone, Debug)]
pub enum Change {
    /// Processes, steps, or approvals changed.
    Now,
    /// Stored state may have changed (a run settled, an alert, a task began).
    Stored,
    /// Text the process just wrote.
    Delta { process: String, text: String },
    /// Something happened in the process's run that its task's story shows.
    Story { process: String },
    /// What chat, the Principal, or a task's run is doing this moment, with all it wrote
    /// (decisions D88 and D101). A task's (`worker`) is named by the process running it.
    Plane(PlaneLive),
    /// A piece of what one of them is writing, scrubbed (decision D101).
    Flight(FlightChange),
    /// A plane wrote a record to one of its logs, as its process said (decision D122): the
    /// streams that show that log read it now.
    Committed { log: CommittedLog, ids: Vec<String> },
}

/// What changed in a reply under way (decision D101).
#[derive(Clone, Debug)]
pub enum FlightChange {
    Delta { plane: String, id: String, seq: u64, thinking: bool, text: String },
    Tool { plane: String, id: String, seq: u64, tool: ToolLive },
    End { plane: String, id: String, cancelled: bool },
}

impl FlightChange {
    /// The plane, and the activation, turn, or process, it belongs to.
    pub fn of(&self) -> (&str, &str) {
        match self {
            FlightChange::Delta { plane, id, .. }
            | FlightChange::Tool { plane, id, .. }
            | FlightChange::End { plane, id, .. } => (plane, id),
        }
    }
}

/// A reply under way as viewers see it: everything it wrote, scrubbed as it streams, so a
/// secret split between two pieces is never shown in part (decision D101).
struct Flying {
    live: PlaneLive,
    thinking: StreamScrub,
    text: StreamScrub,
    /// When a running command's output was last shown (decision D107).
    tail_shown: Option<std::time::Instant>,
}

impl Flying {
    fn new(flight: &Flight, scrubber: &SecretScrubber) -> Flying {
        let mut flying = Flying {
            live: PlaneLive {
                plane: flight.plane.clone(),
                id: flight.id.clone(),
                origin: scrubber.scrub(&flight.origin),
                model: flight.model.clone(),
                started_at: flight.started_at.clone(),
                at: now(),
                step: "Thinking".into(),
                ..Default::default()
            },
            thinking: StreamScrub::default(),
            text: StreamScrub::default(),
            tail_shown: None,
        };
        flying.live.thinking = flying.thinking.push(scrubber, &flight.thinking);
        flying.live.text = flying.text.push(scrubber, &flight.text);
        flying.live.tools = flight.tools.iter().map(|tool| tool_live(tool, scrubber)).collect();
        flying.live.tail = tail_of(&flying.live.text);
        flying
    }

    /// A piece of reasoning or reply; returns its change for viewers.
    fn delta(&mut self, scrubber: &SecretScrubber, thinking: bool, piece: &str) -> FlightChange {
        let stream = if thinking { &mut self.thinking } else { &mut self.text };
        let text = stream.push(scrubber, piece);
        let seq = self.live.seq + 1;
        self.live.take_delta(seq, thinking, &text);
        self.live.at = now();
        FlightChange::Delta { plane: self.live.plane.clone(), id: self.live.id.clone(), seq, thinking, text }
    }

    fn tool(&mut self, tool: ToolLive) -> FlightChange {
        let seq = self.live.seq + 1;
        self.live.take_tool(seq, &tool);
        FlightChange::Tool { plane: self.live.plane.clone(), id: self.live.id.clone(), seq, tool }
    }

    fn end(&self, cancelled: bool) -> FlightChange {
        FlightChange::End { plane: self.live.plane.clone(), id: self.live.id.clone(), cancelled }
    }
}

fn tool_live(tool: &FlightTool, scrubber: &SecretScrubber) -> ToolLive {
    ToolLive {
        call_id: tool.call_id.clone(),
        name: tool.name.clone(),
        summary: scrubber.scrub(&tool.summary),
        status: tool.status.clone(),
        duration_ms: tool.duration_ms,
        output_tail: scrubber.scrub(&tool.output_tail),
    }
}

fn tail_of(text: &str) -> String {
    let chars = text.chars().count();
    text.chars().skip(chars.saturating_sub(nypi_board_proto::TAIL_CHARS)).collect()
}

/// A tool call waiting for the owner, as a link reported it.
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

struct Link {
    process: Process,
    down: mpsc::UnboundedSender<LinkDown>,
    approvals: BTreeMap<String, Approval>,
    /// The step an approval interrupted, restored when it closes.
    before_approval: Option<Step>,
    watchers: usize,
    /// The reply its run is writing, while someone watches (decision D101).
    flight: Option<Flying>,
}

#[derive(Default)]
struct State {
    next: u64,
    links: BTreeMap<String, Link>,
    /// Viewers watching every process (the home screen).
    everyone: usize,
    /// Live streams open, whatever they follow.
    viewers: usize,
    /// What each plane is doing, while a turn or activation is in flight, and from which link.
    planes: BTreeMap<String, (String, Flying)>,
}

impl State {
    fn watched(&self, link: &Link) -> bool {
        link.watchers > 0 || self.everyone > 0
    }
}

pub struct Hub {
    state: Mutex<State>,
    changes: broadcast::Sender<Change>,
    /// The secret store's, as it reads now: what streams in is scrubbed here, piece by piece.
    scrubber: Arc<LiveScrubber>,
}

/// How an action reached a process.
#[derive(Debug, PartialEq, Eq)]
pub enum Reach {
    Delivered,
    /// No connected process has it.
    Gone,
    /// The process is idle: there is no run to steer.
    Idle,
}

impl Default for Hub {
    fn default() -> Self {
        Hub::new(Arc::new(LiveScrubber::fixed(SecretScrubber::default())))
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

impl Hub {
    pub fn new(scrubber: Arc<LiveScrubber>) -> Hub {
        Hub { state: Mutex::default(), changes: broadcast::channel(4096).0, scrubber }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    /// Stored state changed outside any link (the owner acknowledged an item).
    pub fn nudge(&self) {
        self.changed(Change::Stored);
    }

    /// A process said a plane wrote a record to `log` (decision D122).
    pub fn committed(&self, log: CommittedLog, ids: Vec<String>) {
        self.changed(Change::Committed { log, ids });
    }

    fn changed(&self, change: Change) {
        let _ = self.changes.send(change);
    }

    /// A process connected; `down` reaches it. Returns the board's name for it.
    pub fn connect(&self, down: mpsc::UnboundedSender<LinkDown>) -> String {
        let mut state = self.state.lock().unwrap();
        state.next += 1;
        let id = format!("p{}", state.next);
        let process = Process {
            id: id.clone(),
            pid: 0,
            front_end: String::new(),
            agent: String::new(),
            model: String::new(),
            cwd: String::new(),
            session_id: String::new(),
            connected_at: now(),
            task: None,
            step: Step::Idle,
            context_tokens: 0,
            context_window: 0,
            run_cost: 0.0,
            run_started: None,
            dropped: 0,
        };
        let link = Link { process, down, approvals: BTreeMap::new(), before_approval: None, watchers: 0, flight: None };
        state.links.insert(id.clone(), link);
        id
    }

    pub fn disconnect(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        state.links.remove(id);
        // A plane whose process went away is doing nothing any more.
        state.planes.retain(|_, (from, _)| from != id);
        drop(state);
        self.changed(Change::Now);
        self.changed(Change::Stored);
    }

    /// What a plane (`chat`, `principal`) is doing now, with all it wrote, while it is in flight.
    pub fn plane(&self, plane: &str) -> Option<PlaneLive> {
        self.state.lock().unwrap().planes.get(plane).map(|(_, flying)| flying.live.clone())
    }

    /// The reply the process's run is writing, as far as a viewer has seen it (decision D101).
    pub fn flight(&self, process: &str) -> Option<PlaneLive> {
        let state = self.state.lock().unwrap();
        state.links.get(process).and_then(|link| link.flight.as_ref()).map(|flying| flying.live.clone())
    }

    pub fn processes(&self) -> Vec<Process> {
        self.state.lock().unwrap().links.values().map(|l| l.process.clone()).collect()
    }

    pub fn approvals(&self) -> Vec<Approval> {
        self.state.lock().unwrap().links.values().flat_map(|l| l.approvals.values().cloned()).collect()
    }

    /// The connected process working on this task.
    pub fn running(&self, task: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        state
            .links
            .values()
            .find(|l| l.process.task.as_ref().is_some_and(|t| t.id == task))
            .map(|l| l.process.id.clone())
    }

    /// Take in one message from a process's link.
    pub fn apply(&self, id: &str, message: LinkUp) {
        let mut changes = Vec::new();
        let scrubber = self.scrubber.current();
        let message = match self.apply_plane(id, message, &scrubber) {
            Ok(change) => return self.changed(change),
            Err(message) => *message,
        };
        {
            let mut state = self.state.lock().unwrap();
            let everyone = state.everyone > 0;
            let viewers = state.viewers > 0;
            let Some(link) = state.links.get_mut(id) else { return };
            // Unwatched, a link sends only the first words of a reply: not worth showing.
            let watched = everyone || link.watchers > 0;
            match message {
                LinkUp::Hello { pid, front_end, agent, model, context_window, cwd, session_id, task } => {
                    let process = &mut link.process;
                    process.pid = pid;
                    process.front_end = front_end;
                    process.agent = agent;
                    process.model = model;
                    process.context_window = context_window;
                    process.cwd = cwd;
                    process.session_id = session_id;
                    set_task(link, task);
                    // A board that restarts while someone watches would otherwise stay blind.
                    if link.watchers > 0 || everyone {
                        let _ = link.down.send(LinkDown::Watch { deltas: true });
                    }
                    let _ = link.down.send(LinkDown::Viewers { present: viewers });
                    changes.push(Change::Now);
                }
                // Events come through the runtime's forwarder and can arrive after the approval
                // notice they precede; while an approval holds the step, they move what follows it.
                LinkUp::Event { event } if !link.approvals.is_empty() && link.before_approval.is_some() => {
                    let held =
                        std::mem::replace(&mut link.process.step, link.before_approval.take().unwrap_or_default());
                    changes.extend(step(link, &event, watched, &scrubber));
                    let after = std::mem::replace(&mut link.process.step, held);
                    link.before_approval = Some(after);
                }
                LinkUp::Event { event } => changes.extend(step(link, &event, watched, &scrubber)),
                // A run's reply, told whole when a viewer began to watch (decision D101).
                LinkUp::Flight { flight, .. } if flight.plane == "worker" => {
                    let mut flying = Flying::new(&flight, &scrubber);
                    flying.live.id = id.to_string();
                    changes.push(Change::Plane(flying.live.clone()));
                    link.flight = Some(flying);
                }
                LinkUp::Pulse { pulse } => {
                    let kind = pulse["payload"]["kind"].as_str().unwrap_or_default();
                    if matches!(kind, "runSettled" | "alert" | "triggered") {
                        changes.push(Change::Stored);
                    }
                    if link.process.task.is_some() {
                        changes.push(Change::Story { process: id.to_string() });
                    }
                }
                LinkUp::Task { task } => {
                    set_task(link, task);
                    changes.extend([Change::Now, Change::Stored]);
                }
                LinkUp::Model { model, context_window } => {
                    link.process.model = model;
                    link.process.context_window = context_window;
                    changes.push(Change::Now);
                }
                LinkUp::Session { session_id } => {
                    link.process.session_id = session_id;
                    changes.push(Change::Now);
                }
                LinkUp::ApprovalWaiting { id: approval, tool, summary, reason } => {
                    let since = now();
                    if link.before_approval.is_none() {
                        link.before_approval = Some(link.process.step.clone());
                    }
                    link.process.step =
                        Step::Approval { since: since.clone(), id: approval.clone(), tool: tool.clone() };
                    let entry = Approval {
                        id: approval.clone(),
                        process: id.to_string(),
                        agent: link.process.agent.clone(),
                        tool,
                        summary,
                        reason,
                        task: link.process.task.clone(),
                        since,
                    };
                    link.approvals.insert(approval, entry);
                    changes.push(Change::Now);
                }
                LinkUp::ApprovalClosed { id: approval } => {
                    link.approvals.remove(&approval);
                    if link.approvals.is_empty()
                        && let Some(step) = link.before_approval.take()
                    {
                        link.process.step = step;
                    }
                    changes.push(Change::Now);
                }
                LinkUp::Dropped { count } => {
                    link.process.dropped = count;
                    changes.push(Change::Now);
                }
                // The link's reader takes the card away, and takes the process's hints of what
                // its planes wrote (`link` in lib.rs).
                LinkUp::Bye | LinkUp::LogCommitted { .. } => {}
                LinkUp::Plane { .. }
                | LinkUp::Flight { .. }
                | LinkUp::FlightDelta { .. }
                | LinkUp::FlightTool { .. }
                | LinkUp::FlightEnd { .. } => {}
            }
        }
        for change in changes {
            self.changed(change);
        }
    }

    /// Take in what a plane (chat, the Principal) reports of its turn or activation: its step
    /// (decision D88) and all it writes (decision D101). Hands back any other message.
    fn apply_plane(&self, from: &str, message: LinkUp, scrubber: &SecretScrubber) -> Result<Change, Box<LinkUp>> {
        let mut state = self.state.lock().unwrap();
        match message {
            LinkUp::Plane { plane, id, step, tail } => {
                if step == "idle" {
                    let ended = state.planes.remove(&plane).map(|(_, flying)| flying.live);
                    let at = now();
                    return Ok(Change::Plane(PlaneLive { plane, id, step, at, ..ended.unwrap_or_default() }));
                }
                let flying = state.planes.entry(plane.clone()).or_insert_with(|| {
                    (
                        from.to_string(),
                        Flying::new(&Flight { plane: plane.clone(), id: id.clone(), ..Default::default() }, scrubber),
                    )
                });
                if flying.1.live.id != id {
                    flying.1 = Flying::new(&Flight { plane, id, ..Default::default() }, scrubber);
                }
                flying.0 = from.to_string();
                let live = &mut flying.1.live;
                live.step = step;
                // The text itself comes piece by piece; an older hub's tail is all there is.
                if live.text.is_empty() {
                    live.tail = scrubber.scrub(&tail);
                }
                live.at = now();
                Ok(Change::Plane(live.clone()))
            }
            LinkUp::Flight { flight, whole } if flight.plane != "worker" => {
                let fresh = match state.planes.get(&flight.plane) {
                    Some((_, known)) => whole || known.live.id != flight.id,
                    None => true,
                };
                if fresh {
                    state.planes.insert(flight.plane.clone(), (from.to_string(), Flying::new(&flight, scrubber)));
                }
                Ok(Change::Plane(state.planes[&flight.plane].1.live.clone()))
            }
            LinkUp::FlightDelta { plane, id, thinking, delta } => {
                match state.planes.get_mut(&plane).filter(|(_, flying)| flying.live.id == id) {
                    Some((_, flying)) => Ok(Change::Flight(flying.delta(scrubber, thinking, &delta))),
                    None => Ok(Change::Now),
                }
            }
            LinkUp::FlightTool { plane, id, tool } => {
                match state.planes.get_mut(&plane).filter(|(_, flying)| flying.live.id == id) {
                    Some((_, flying)) => Ok(Change::Flight(flying.tool(tool_live(&tool, scrubber)))),
                    None => Ok(Change::Now),
                }
            }
            LinkUp::FlightEnd { plane, id, cancelled } => {
                if state.planes.get(&plane).is_some_and(|(_, flying)| flying.live.id == id) {
                    state.planes.remove(&plane);
                }
                Ok(Change::Flight(FlightChange::End { plane, id, cancelled }))
            }
            other => Err(Box::new(other)),
        }
    }

    /// Someone started (`true`) or stopped watching a process, or every process (None). A link
    /// sends reply text only while at least one viewer watches it.
    pub fn watch(&self, id: Option<&str>, watching: bool) {
        let mut state = self.state.lock().unwrap();
        let before: Vec<(String, bool)> = state.links.iter().map(|(k, l)| (k.clone(), state.watched(l))).collect();
        let count = |n: usize| if watching { n + 1 } else { n.saturating_sub(1) };
        match id {
            None => state.everyone = count(state.everyone),
            Some(id) => match state.links.get_mut(id) {
                Some(link) => link.watchers = count(link.watchers),
                None => return,
            },
        }
        for (id, was) in before {
            let link = &state.links[&id];
            let now = state.watched(link);
            if now != was {
                let _ = link.down.send(LinkDown::Watch { deltas: now });
            }
        }
    }

    /// One more live stream open, until the guard is dropped. Every process hears when the
    /// count goes from none to some, and back.
    pub fn viewer(&self) -> Viewer<'_> {
        self.view(true);
        Viewer { hub: self }
    }

    /// Live streams open now.
    #[cfg(test)]
    pub fn viewers(&self) -> usize {
        self.state.lock().unwrap().viewers
    }

    fn view(&self, opened: bool) {
        let mut state = self.state.lock().unwrap();
        let before = state.viewers > 0;
        state.viewers = if opened { state.viewers + 1 } else { state.viewers.saturating_sub(1) };
        let present = state.viewers > 0;
        if present != before {
            for link in state.links.values() {
                let _ = link.down.send(LinkDown::Viewers { present });
            }
        }
    }

    /// Answer an approval wherever it waits.
    pub fn answer(&self, approval: &str, approved: bool, reason: Option<String>) -> Reach {
        let state = self.state.lock().unwrap();
        let Some(link) = state.links.values().find(|l| l.approvals.contains_key(approval)) else { return Reach::Gone };
        let command = LinkDown::Answer { id: approval.to_string(), approved, reason };
        if link.down.send(command).is_ok() { Reach::Delivered } else { Reach::Gone }
    }

    /// Every task's run in flight, as far as the board has seen it (decision D107): what a
    /// stream that watches every process is told first.
    pub fn worker_flights(&self) -> Vec<PlaneLive> {
        let state = self.state.lock().unwrap();
        state.links.values().filter_map(|link| link.flight.as_ref()).map(|flying| flying.live.clone()).collect()
    }

    /// Cut short the tool call the process's run is carrying out now (decision D107).
    pub fn interrupt_tool(&self, process: &str) -> Reach {
        let state = self.state.lock().unwrap();
        let Some(link) = state.links.get(process) else { return Reach::Gone };
        if link.process.run_started.is_none() {
            return Reach::Idle;
        }
        if link.down.send(LinkDown::InterruptTool).is_ok() { Reach::Delivered } else { Reach::Gone }
    }

    pub fn stop(&self, process: &str) -> Reach {
        let state = self.state.lock().unwrap();
        let Some(link) = state.links.get(process) else { return Reach::Gone };
        if link.process.run_started.is_none() {
            return Reach::Idle;
        }
        if link.down.send(LinkDown::Stop).is_ok() { Reach::Delivered } else { Reach::Gone }
    }

    pub fn message(&self, process: &str, text: String) -> Reach {
        let state = self.state.lock().unwrap();
        let Some(link) = state.links.get(process) else { return Reach::Gone };
        if link.process.run_started.is_none() {
            return Reach::Idle;
        }
        if link.down.send(LinkDown::Message { text }).is_ok() { Reach::Delivered } else { Reach::Gone }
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

fn set_task(link: &mut Link, task: Option<LinkTask>) {
    link.process.task = task.map(|t| TaskRef { id: t.id, goal: nypi_core::ledger::short_title(&t.goal) });
}

/// Move the process's step along with one runtime event (`RuntimeEvent` JSON).
fn step(link: &mut Link, event: &Value, watched: bool, scrubber: &SecretScrubber) -> Vec<Change> {
    let id = link.process.id.clone();
    let flight = &mut link.flight;
    let process = &mut link.process;
    let story = Change::Story { process: id.clone() };
    let since = now();
    let waiting = || Step::Waiting { since: now() };
    match event["kind"].as_str().unwrap_or_default() {
        "agent" => {
            let event = &event["event"];
            match event["type"].as_str().unwrap_or_default() {
                "agent_start" => {
                    process.run_started = Some(since);
                    process.run_cost = 0.0;
                    process.step = waiting();
                    vec![Change::Now]
                }
                "message_start" if event["message"]["role"] == "assistant" => {
                    process.step = waiting();
                    // A new reply: what the last one wrote is in the story now.
                    if let Some(flying) = flight.as_mut() {
                        let tools = std::mem::take(&mut flying.live.tools);
                        let mut fresh = Flying::new(
                            &Flight { plane: "worker".into(), id: id.clone(), ..Default::default() },
                            scrubber,
                        );
                        fresh.live.tools = tools;
                        fresh.live.seq = flying.live.seq;
                        *flying = fresh;
                        return vec![Change::Now, Change::Plane(flying.live.clone())];
                    }
                    vec![Change::Now]
                }
                "message_update" => {
                    let delta = &event["event"];
                    let text = delta["delta"].as_str().unwrap_or_default();
                    match delta["type"].as_str().unwrap_or_default() {
                        "thinking_delta" => {
                            let mut changes = Vec::new();
                            if watched {
                                let flying = worker_flight(flight, &id, scrubber);
                                changes.push(Change::Flight(flying.delta(scrubber, true, text)));
                            }
                            if !matches!(process.step, Step::Thinking { .. }) {
                                process.step = Step::Thinking { since };
                                changes.push(Change::Now);
                            }
                            changes
                        }
                        "text_delta" => {
                            // Scrubbed as it streams: a secret split between pieces never shows.
                            let mut flown = None;
                            let text = match watched {
                                true => {
                                    let change = worker_flight(flight, &id, scrubber).delta(scrubber, false, text);
                                    let safe = match &change {
                                        FlightChange::Delta { text, .. } => text.clone(),
                                        _ => String::new(),
                                    };
                                    flown = Some(Change::Flight(change));
                                    safe
                                }
                                false => String::new(),
                            };
                            let text = text.as_str();
                            let mut changes = vec![Change::Delta { process: id, text: text.to_string() }];
                            changes.extend(flown);
                            match &mut process.step {
                                Step::Writing { tail, .. } => push_tail(tail, text),
                                step => {
                                    let mut tail = String::new();
                                    push_tail(&mut tail, text);
                                    *step = Step::Writing { since, tail };
                                    changes.push(Change::Now);
                                }
                            }
                            changes
                        }
                        _ => vec![],
                    }
                }
                "message_end" if event["message"]["role"] == "assistant" => {
                    let usage = &event["message"]["usage"];
                    let total = usage["totalTokens"].as_u64().unwrap_or(0);
                    let parts = ["input", "output", "cacheRead", "cacheWrite"];
                    let context = if total > 0 { total } else { parts.iter().filter_map(|k| usage[*k].as_u64()).sum() };
                    if context > 0 {
                        process.context_tokens = context;
                    }
                    process.run_cost += usage["cost"]["total"].as_f64().unwrap_or(0.0);
                    vec![Change::Now, story]
                }
                "tool_execution_start" => {
                    let name = event["tool_name"].as_str().unwrap_or_default().to_string();
                    let summary = scrubber.scrub(&argument_summary(&event["arguments"]));
                    let mut changes = vec![Change::Now, story];
                    // Watched, a run that calls a tool before it writes has a flight from then on.
                    if watched || flight.is_some() {
                        let flying = worker_flight(flight, &id, scrubber);
                        let call_id = event["call_id"].as_str().unwrap_or_default().to_string();
                        let tool = ToolLive {
                            call_id,
                            name: name.clone(),
                            summary: summary.clone(),
                            status: "running".into(),
                            duration_ms: None,
                            output_tail: String::new(),
                        };
                        changes.push(Change::Flight(flying.tool(tool)));
                    }
                    process.step = Step::Tool { since, name, summary };
                    changes
                }
                // A running command's output so far (decision D107): its end, scrubbed whole,
                // shown at most four times a second.
                "tool_execution_update" => {
                    let call_id = event["call_id"].as_str().unwrap_or_default();
                    let Some(flying) = flight.as_mut() else { return vec![] };
                    let due = flying.tail_shown.is_none_or(|shown| shown.elapsed() >= TAIL_EVERY);
                    let Some(known) = flying.live.tools.iter().find(|tool| tool.call_id == call_id).cloned() else {
                        return vec![];
                    };
                    let text: String = event["partial"]["content"]
                        .as_array()
                        .map(|blocks| blocks.iter().filter_map(|block| block["text"].as_str()).collect())
                        .unwrap_or_default();
                    let output_tail = scrubber.scrub(&nypi_board_proto::output_tail(&text));
                    if !due || output_tail == known.output_tail {
                        return vec![];
                    }
                    flying.tail_shown = Some(std::time::Instant::now());
                    vec![Change::Flight(flying.tool(ToolLive { output_tail, ..known }))]
                }
                "tool_execution_end" => {
                    process.step = waiting();
                    let mut changes = vec![Change::Now, story];
                    let call_id = event["call_id"].as_str().unwrap_or_default();
                    if let Some(flying) = flight.as_mut()
                        && let Some(known) = flying.live.tools.iter().find(|tool| tool.call_id == call_id).cloned()
                    {
                        let failed = event["output"]["isError"] == true || event["output"]["is_error"] == true;
                        let status = if failed { "failed" } else { "ok" }.to_string();
                        let tool = ToolLive { status, duration_ms: event["duration_ms"].as_u64(), ..known };
                        changes.push(Change::Flight(flying.tool(tool)));
                    }
                    changes
                }
                "agent_end" => {
                    process.step = Step::Idle;
                    process.run_started = None;
                    link.before_approval = None;
                    let mut changes = vec![Change::Now, story, Change::Stored];
                    if let Some(flying) = flight.take() {
                        changes.push(Change::Flight(flying.end(false)));
                    }
                    changes
                }
                _ => vec![],
            }
        }
        "retry" => {
            let notice = &event["notice"];
            match notice["type"].as_str().unwrap_or_default() {
                "auto_retry_start" | "summarization_retry_scheduled" => {
                    process.step = Step::Retrying {
                        since,
                        attempt: notice["attempt"].as_u64().unwrap_or(0) as u32,
                        max_attempts: notice["maxAttempts"].as_u64().unwrap_or(0) as u32,
                        delay_ms: notice["delayMs"].as_u64().unwrap_or(0),
                        error: notice["errorMessage"].as_str().unwrap_or_default().to_string(),
                    };
                    vec![Change::Now, story]
                }
                "auto_retry_end" => {
                    if matches!(process.step, Step::Retrying { .. }) {
                        process.step = waiting();
                    }
                    vec![Change::Now, story]
                }
                _ => vec![],
            }
        }
        "compaction_start" => {
            let reason = event["reason"].as_str().unwrap_or_default().to_string();
            process.step = Step::Compacting { since, reason };
            vec![Change::Now, story]
        }
        "compaction_end" => {
            process.step = if process.run_started.is_some() { waiting() } else { Step::Idle };
            vec![Change::Now, story]
        }
        "alert" => vec![Change::Stored],
        _ => vec![],
    }
}

/// The run's reply as viewers see it, begun when a viewer first sees it write.
/// How often a running command's output is shown, at most.
const TAIL_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

fn worker_flight<'a>(flight: &'a mut Option<Flying>, process: &str, scrubber: &SecretScrubber) -> &'a mut Flying {
    flight.get_or_insert_with(|| {
        Flying::new(&Flight { plane: "worker".into(), id: process.to_string(), ..Default::default() }, scrubber)
    })
}

fn push_tail(tail: &mut String, text: &str) {
    tail.push_str(text);
    if tail.len() > TAIL {
        let mut cut = tail.len() - TAIL;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail.drain(..cut);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn agent(event: Value) -> LinkUp {
        LinkUp::Event { event: json!({ "kind": "agent", "event": event }) }
    }

    /// What a plane is doing this moment (decision D88): kept while it is in flight, sent to
    /// every viewer, and gone when it ends or its process does.
    #[test]
    fn a_planes_progress_is_kept_while_in_flight() {
        let hub = Hub::default();
        let mut changes = hub.subscribe();
        let (down, _sent) = mpsc::unbounded_channel();
        let id = hub.connect(down);
        let plane = |step: &str, tail: &str| LinkUp::Plane {
            plane: "principal".into(),
            id: "a-1".into(),
            step: step.into(),
            tail: tail.into(),
        };
        hub.apply(&id, plane("Writing", "Started the price"));
        let live = hub.plane("principal").unwrap();
        assert_eq!((live.id.as_str(), live.step.as_str(), live.tail.as_str()), ("a-1", "Writing", "Started the price"));
        assert!(matches!(changes.try_recv(), Ok(Change::Plane(sent)) if sent == live));
        assert!(hub.plane("chat").is_none());
        hub.apply(&id, plane("idle", ""));
        assert!(hub.plane("principal").is_none());
        assert!(matches!(changes.try_recv(), Ok(Change::Plane(sent)) if sent.step == "idle"));
        hub.apply(&id, plane("Calling start_task", ""));
        hub.disconnect(&id);
        assert!(hub.plane("principal").is_none(), "its process went away");
    }

    fn secret_hub() -> Hub {
        use nypi_vault::secrets::{Handle, Secret};
        let handle = Handle::parse("cred://api/main").unwrap();
        let scrubber = SecretScrubber::new([(handle, Secret::new("tok-4f9a-very-secret"))]);
        Hub::new(Arc::new(LiveScrubber::fixed(scrubber)))
    }

    fn pieces(changes: &mut broadcast::Receiver<Change>) -> Vec<FlightChange> {
        std::iter::from_fn(|| changes.try_recv().ok())
            .filter_map(|change| match change {
                Change::Flight(flight) => Some(flight),
                _ => None,
            })
            .collect()
    }

    /// Everything a plane writes is kept while it is in flight, scrubbed as it streams, so a
    /// page that opens in the middle has it all and a split secret never shows (decision D101).
    #[test]
    fn a_planes_flight_is_kept_whole_and_scrubbed_across_pieces() {
        let hub = secret_hub();
        let (down, _sent) = mpsc::unbounded_channel();
        let id = hub.connect(down);
        let mut changes = hub.subscribe();
        let flight = Flight {
            plane: "chat".into(),
            id: "pulse-1".into(),
            origin: "the user".into(),
            model: "fast".into(),
            ..Default::default()
        };
        hub.apply(&id, LinkUp::Flight { flight: flight.clone(), whole: false });
        let delta = |thinking: bool, delta: &str| LinkUp::FlightDelta {
            plane: "chat".into(),
            id: "pulse-1".into(),
            thinking,
            delta: delta.into(),
        };
        hub.apply(&id, delta(true, "Look it up."));
        hub.apply(&id, delta(false, "The key is tok-4f9a-ve"));
        hub.apply(&id, delta(false, "ry-secret, rotate it."));
        let tool = FlightTool {
            call_id: "c1".into(),
            name: "vault_search".into(),
            summary: "keys".into(),
            status: "running".into(),
            duration_ms: None,
            output_tail: "found tok-4f9a-very-secret".into(),
        };
        hub.apply(&id, LinkUp::FlightTool { plane: "chat".into(), id: "pulse-1".into(), tool });
        let live = hub.plane("chat").unwrap();
        assert_eq!(
            (live.origin.as_str(), live.model.as_str(), live.thinking.as_str()),
            ("the user", "fast", "Look it up.")
        );
        assert_eq!(live.text, "The key is [REDACTED:cred://api/main], rotate it.");
        assert_eq!((live.seq, live.tools.len(), live.tools[0].status.as_str()), (4, 1, "running"));
        assert_eq!(live.tools[0].output_tail, "found [REDACTED:cred://api/main]");
        let streamed = pieces(&mut changes);
        let text: String = streamed
            .iter()
            .filter_map(|piece| match piece {
                FlightChange::Delta { thinking: false, text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert!(!text.contains("tok-4f9a"), "{text}");
        assert_eq!(text, live.text, "the pieces add up to the snapshot");

        // The start of another flight of the same plane does not wipe this one; a whole one does.
        hub.apply(&id, LinkUp::Flight { flight: flight.clone(), whole: false });
        assert_eq!(hub.plane("chat").unwrap().seq, 4);
        hub.apply(&id, LinkUp::Flight { flight: Flight { text: "Again".into(), ..flight }, whole: true });
        assert_eq!(hub.plane("chat").unwrap().text, "Again");
        hub.apply(&id, LinkUp::FlightEnd { plane: "chat".into(), id: "pulse-1".into(), cancelled: true });
        assert!(hub.plane("chat").is_none());
        assert!(matches!(pieces(&mut changes).last(), Some(FlightChange::End { cancelled: true, .. })));
    }

    /// A task's reply is followed while someone watches, and told whole when watching begins.
    #[test]
    fn a_watched_runs_reply_is_kept_for_its_task_view() {
        let hub = secret_hub();
        let (down, _sent) = mpsc::unbounded_channel();
        let id = hub.connect(down);
        let catch_up = Flight {
            plane: "worker".into(),
            text: "Checking the tok-4f9a".into(),
            thinking: "hm".into(),
            ..Default::default()
        };
        hub.apply(&id, LinkUp::Flight { flight: catch_up, whole: true });
        hub.watch(Some(&id), true);
        let delta = |text: &str| {
            agent(json!({ "type": "message_update", "event": { "type": "text_delta", "index": 0, "delta": text } }))
        };
        hub.apply(&id, delta("-very-secret now"));
        let live = hub.flight(&id).unwrap();
        assert_eq!((live.plane.as_str(), live.id.as_str(), live.thinking.as_str()), ("worker", id.as_str(), "hm"));
        assert_eq!(live.text, "Checking the [REDACTED:cred://api/main] now");
        hub.apply(&id, agent(json!({ "type": "tool_execution_start", "call_id": "c1", "tool_name": "bash", "arguments": { "command": "ls" } })));
        hub.apply(&id, agent(json!({ "type": "tool_execution_end", "call_id": "c1", "tool_name": "bash", "output": { "content": [], "isError": false }, "duration_ms": 12 })));
        let tool = &hub.flight(&id).unwrap().tools[0];
        assert_eq!((tool.status.as_str(), tool.duration_ms), ("ok", Some(12)));
        hub.apply(&id, agent(json!({ "type": "agent_end" })));
        assert!(hub.flight(&id).is_none());
    }

    /// Decision D107: a running command's output reaches the board as its last lines, scrubbed
    /// whole, at most four times a second; every watched run's flight is there for a stream that
    /// opens mid-run; and only the tool call under way is cut short on request.
    #[test]
    fn a_commands_output_tail_is_scrubbed_and_its_call_can_be_interrupted() {
        let hub = secret_hub();
        let (down, mut sent) = mpsc::unbounded_channel();
        let id = hub.connect(down);
        assert_eq!(hub.interrupt_tool(&id), Reach::Idle, "no run, no tool call to cut short");
        assert_eq!(hub.interrupt_tool("nobody"), Reach::Gone);
        hub.watch(None, true);
        hub.apply(&id, agent(json!({ "type": "agent_start" })));
        hub.apply(&id, agent(json!({ "type": "tool_execution_start", "call_id": "c1", "tool_name": "bash", "arguments": { "command": "make" } })));
        let output: String = (1..=40).map(|n| format!("step {n}\n")).collect::<String>() + "key tok-4f9a-very-secret\n";
        let update = |text: &str| {
            agent(
                json!({ "type": "tool_execution_update", "call_id": "c1", "tool_name": "bash", "partial": { "content": [{ "type": "text", "text": text }] } }),
            )
        };
        hub.apply(&id, update(&output));
        let flights = hub.worker_flights();
        assert_eq!(flights.len(), 1);
        let tail = &flights[0].tools[0].output_tail;
        assert_eq!(tail.lines().count(), nypi_board_proto::OUTPUT_TAIL_LINES);
        assert!(tail.ends_with("key [REDACTED:cred://api/main]"), "{tail}");
        assert!(!tail.contains("tok-4f9a"));
        // Another piece at once is held back: the next one after the pause shows it.
        hub.apply(&id, update(&format!("{output}more\n")));
        assert_eq!(&hub.worker_flights()[0].tools[0].output_tail, tail);

        while sent.try_recv().is_ok() {}
        assert_eq!(hub.interrupt_tool(&id), Reach::Delivered);
        assert!(matches!(sent.try_recv(), Ok(LinkDown::InterruptTool)));
        hub.apply(&id, agent(json!({ "type": "agent_end" })));
        assert!(hub.worker_flights().is_empty());
    }

    /// Decision D104: open live streams are counted while they live, and every process hears
    /// whether there is one, on its hello and when the count goes from none to some and back.
    #[test]
    fn viewers_are_counted_and_every_process_hears_of_them() {
        let hub = Hub::default();
        let (down, mut sent) = mpsc::unbounded_channel();
        let id = hub.connect(down);
        let hello = || LinkUp::Hello {
            pid: 1,
            front_end: "hub".into(),
            agent: "Lucia".into(),
            model: "faux".into(),
            context_window: 0,
            cwd: "work".into(),
            session_id: "s".into(),
            task: None,
        };
        let viewers = |sent: &mut mpsc::UnboundedReceiver<LinkDown>| {
            let mut said = Vec::new();
            while let Ok(message) = sent.try_recv() {
                if let LinkDown::Viewers { present } = message {
                    said.push(present);
                }
            }
            said
        };
        hub.apply(&id, hello());
        assert_eq!(viewers(&mut sent), [false], "the hello is answered with the truth");

        let first = hub.viewer();
        let second = hub.viewer();
        assert_eq!(hub.viewers(), 2);
        assert_eq!(viewers(&mut sent), [true], "once, when the first opens");
        let (later, mut later_sent) = mpsc::unbounded_channel();
        let other = hub.connect(later);
        hub.apply(&other, hello());
        assert_eq!(viewers(&mut later_sent), [true], "a process that links now hears of them at once");

        drop(first);
        assert_eq!(hub.viewers(), 1);
        assert!(viewers(&mut sent).is_empty(), "one still watches");
        drop(second);
        assert_eq!(hub.viewers(), 0);
        assert_eq!(viewers(&mut sent), [false]);
        assert_eq!(viewers(&mut later_sent), [false]);
        {
            let _again = hub.viewer();
        }
        assert_eq!(viewers(&mut sent), [true, false]);
        assert_eq!(hub.viewers(), 0);
    }

    #[test]
    fn steps_follow_the_run_and_approvals_interrupt_it() {
        let hub = Hub::default();
        let (down, mut sent) = mpsc::unbounded_channel();
        let id = hub.connect(down);
        let step = |hub: &Hub| hub.processes()[0].step.clone();
        hub.apply(&id, agent(json!({ "type": "agent_start" })));
        assert!(matches!(step(&hub), Step::Waiting { .. }));
        assert_eq!(hub.stop(&id), Reach::Delivered);
        assert!(matches!(sent.try_recv(), Ok(LinkDown::Stop)));

        let delta = |kind: &str, text: &str| {
            agent(json!({ "type": "message_update", "event": { "type": kind, "index": 0, "delta": text } }))
        };
        hub.apply(&id, delta("thinking_delta", "hm"));
        assert!(matches!(step(&hub), Step::Thinking { .. }));
        hub.apply(&id, delta("text_delta", "Unwatched"));
        assert!(
            matches!(step(&hub), Step::Writing { tail, .. } if tail.is_empty()),
            "the first words alone say nothing"
        );
        hub.watch(Some(&id), true);
        assert!(matches!(sent.try_recv(), Ok(LinkDown::Watch { deltas: true })));
        hub.apply(&id, agent(json!({ "type": "message_start", "message": { "role": "assistant" } })));
        hub.apply(&id, delta("text_delta", "Hello "));
        hub.apply(&id, delta("text_delta", "there"));
        assert!(matches!(step(&hub), Step::Writing { tail, .. } if tail == "Hello there"));

        hub.apply(
            &id,
            agent(json!({ "type": "tool_execution_start", "call_id": "c1", "tool_name": "bash", "arguments": { "command": "rm -rf build\nls" } })),
        );
        assert!(matches!(step(&hub), Step::Tool { name, summary, .. } if name == "bash" && summary == "rm -rf build…"));
        let waiting = LinkUp::ApprovalWaiting {
            id: "a1".into(),
            tool: "bash".into(),
            summary: "rm".into(),
            reason: "deletes".into(),
        };
        hub.apply(&id, waiting);
        assert!(matches!(step(&hub), Step::Approval { .. }));
        assert_eq!(hub.approvals().len(), 1);
        assert_eq!(hub.answer("a1", false, Some("no".into())), Reach::Delivered);
        assert!(matches!(sent.try_recv(), Ok(LinkDown::Answer { approved: false, .. })));
        hub.apply(&id, LinkUp::ApprovalClosed { id: "a1".into() });
        assert!(matches!(step(&hub), Step::Tool { .. }), "the approval gives the step back");
        assert_eq!(hub.answer("a1", true, None), Reach::Gone);

        let usage = json!({ "input": 900, "output": 100, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0, "cost": { "total": 0.25 } });
        hub.apply(&id, agent(json!({ "type": "message_end", "message": { "role": "assistant", "usage": usage } })));
        assert_eq!(hub.processes()[0].context_tokens, 1000);
        hub.apply(&id, agent(json!({ "type": "agent_end" })));
        assert_eq!(step(&hub), Step::Idle);
        assert!((hub.processes()[0].run_cost - 0.25).abs() < 1e-9);
        assert_eq!(hub.message(&id, "hi".into()), Reach::Idle, "no run to steer");

        hub.watch(None, true);
        hub.watch(Some(&id), false);
        assert!(sent.try_recv().is_err(), "the home screen still watches");
        hub.watch(None, false);
        assert!(matches!(sent.try_recv(), Ok(LinkDown::Watch { deltas: false })));
        hub.disconnect(&id);
        assert!(hub.processes().is_empty());
    }
}
