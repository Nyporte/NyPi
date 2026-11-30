//! A process's link to the board service (decisions D56 and D80): while `nypi board` runs, a
//! NyPi process holds one connection to `~/.nypi/run/board.sock`, and every runtime in it (the
//! hub's conversation, a task beside it, a job) reports on that one connection, each on a
//! channel of its own: what happens in it goes up, and the owner's actions for it come back.
//! Watching must never slow a run: events go through a bounded queue only while connected, a
//! full queue drops and counts them, and reply text is sent only while someone watches.
//! Without a board the link costs one look for the socket every 30 seconds. The board also says
//! whether anyone has its live stream open (`LinkDown::Viewers`), so the hub does not send a
//! notice of a reply the user is reading there (decision D104). The connection lasts as long as
//! a runtime of the process links to that board: when the last link goes, the connection is
//! closed, its task ends, and nothing of it is kept (decision D124).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use nypi_agent::{AgentEvent, AgentHandle};
use nypi_ai::{Message, StreamEvent};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::inspector::{ApprovalEvent, Inspector};
use crate::pulse::{Pulse, PulseTap};
use crate::runtime::{InputHandle, RuntimeEvent};

/// How long the link waits before looking for the board again.
const RECONNECT: Duration = Duration::from_secs(30);
/// Events the link holds for a slow board before it drops them.
const QUEUE: usize = 4096;
/// Kinds of reply delta, so an unwatched link sends one of each in a row.
const DELTA_OTHER: u8 = 0;
const DELTA_THINKING: u8 = 1;
const DELTA_TEXT: u8 = 2;
const DELTA_TOOL: u8 = 3;

/// What a process tells the board.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum LinkUp {
    Hello {
        pid: u32,
        front_end: String,
        agent: String,
        model: String,
        context_window: u64,
        cwd: String,
        session_id: String,
        task: Option<LinkTask>,
    },
    /// A runtime event as front ends get it (`RuntimeEvent` JSON).
    Event {
        event: Value,
    },
    /// A pulse, as the Inspector records it.
    Pulse {
        pulse: Value,
    },
    /// The run's task started (Some) or ended (None).
    Task {
        task: Option<LinkTask>,
    },
    Model {
        model: String,
        context_window: u64,
    },
    Session {
        session_id: String,
    },
    ApprovalWaiting {
        id: String,
        tool: String,
        summary: String,
        reason: String,
    },
    ApprovalClosed {
        id: String,
    },
    /// What chat or the Principal is doing this moment (decision D88): its step, and the end
    /// of the text it is writing. `idle` when the turn or activation ended.
    Plane {
        plane: String,
        id: String,
        step: String,
        tail: String,
    },
    /// A plane's turn or activation, or a task's run, began (`whole: false`), or is told whole
    /// after the board connected again or began to watch (`whole: true`), so a viewer that
    /// opens mid-turn sees everything written so far (decision D101).
    Flight {
        flight: Flight,
        whole: bool,
    },
    /// Text it just wrote: its reasoning (`thinking`) or its reply.
    FlightDelta {
        plane: String,
        id: String,
        thinking: bool,
        delta: String,
    },
    /// A tool call it began or finished.
    FlightTool {
        plane: String,
        id: String,
        tool: FlightTool,
    },
    /// It ended; `cancelled` when it was stopped and what it wrote is not its reply.
    FlightEnd {
        plane: String,
        id: String,
        cancelled: bool,
    },
    /// Events dropped so far because the board fell behind.
    Dropped {
        count: u64,
    },
    /// A plane just wrote a record to one of its logs (decision D122), so the board reads it now
    /// rather than at its next look. Only a hint: the record is on disk, and a board that misses
    /// the hint still finds it at its next look. The whole process's, on no channel.
    LogCommitted {
        log: CommittedLog,
        /// What the record is about: the activation, or the tasks; empty when it is the log's as a
        /// whole (a chat turn, a decision).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        ids: Vec<String>,
    },
    /// The runtime on this channel is gone; the process, and its other channels, go on.
    Bye,
}

/// The logs a plane writes that the board shows (decision D122).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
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
}

/// Tell the board this process links to that a plane wrote a record to `written` (decision
/// D122): the board of the NyPi home `written` is in, when a runtime of this process links to it
/// and it is connected now. Never waits: the hint goes through the link's bounded queue, and is
/// dropped when the queue is full (the board's next look finds the record anyway). Nothing
/// without a link, or outside a Tokio runtime.
pub fn committed(written: &std::path::Path, log: CommittedLog, ids: Vec<String>) {
    let lease = MUXES.find(|socket| board_home(socket).is_some_and(|home| written.starts_with(home)));
    let Some(lease) = lease.filter(|lease| lease.connected.load(Ordering::Relaxed)) else { return };
    let _ = lease.out.try_send((String::new(), LinkUp::LogCommitted { log, ids }));
}

/// A frame on the connection: a message, and the channel (one runtime of the process) it is
/// from or for. A frame without a channel is the whole process's, as before channels.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Framed<T> {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ch: String,
    #[serde(flatten)]
    pub message: T,
}

/// The process's one connection to a board, shared by its runtimes.
struct Mux {
    /// `<home>/run/board.sock`.
    socket: PathBuf,
    links: Mutex<HashMap<String, Weak<BoardLink>>>,
    out: mpsc::Sender<(String, LinkUp)>,
    connected: AtomicBool,
    /// Someone has the board's live stream open, as the board last said; false while it is not
    /// connected.
    viewed: Arc<AtomicBool>,
    next: AtomicU64,
    /// Counts the connections made, so a plane can tell the board it reconnected to.
    generation: AtomicU64,
}

/// The connection for each board socket this process reports to (one, outside tests), while
/// a runtime links to it.
static MUXES: crate::shared::SharedByKey<PathBuf, Lease> = crate::shared::SharedByKey::new();

/// The NyPi home whose board listens at `socket` (`<home>/run/board.sock`).
fn board_home(socket: &std::path::Path) -> Option<&std::path::Path> {
    socket.parent()?.parent()
}

/// The runtimes' hold on the process's connection to one board (decision D124). Each link
/// holds it; when the last lets go, the connection's task is told to end (after writing what
/// is queued, the last link's `bye` among it) and the socket leaves the table.
struct Lease {
    mux: Arc<Mux>,
    retire: CancellationToken,
}

impl std::ops::Deref for Lease {
    type Target = Mux;

    fn deref(&self) -> &Mux {
        &self.mux
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.retire.cancel();
        MUXES.sweep();
    }
}

impl Mux {
    /// The connection to the board at `socket`, started when the first runtime asks for it.
    fn lease(socket: &std::path::Path, runtime: &tokio::runtime::Handle) -> Arc<Lease> {
        MUXES.get_or_insert_with(socket.to_path_buf(), || {
            let (out, queue) = mpsc::channel(QUEUE);
            let mux = Arc::new(Mux {
                socket: socket.to_path_buf(),
                links: Mutex::default(),
                out,
                connected: AtomicBool::new(false),
                viewed: Arc::default(),
                next: AtomicU64::new(0),
                generation: AtomicU64::new(0),
            });
            let retire = CancellationToken::new();
            runtime.spawn(keep_linked(mux.clone(), queue, retire.clone()));
            Lease { mux, retire }
        })
    }

    fn live(&self) -> Vec<(String, Arc<BoardLink>)> {
        let mut links = self.links.lock().unwrap();
        links.retain(|_, link| link.strong_count() > 0);
        links.iter().filter_map(|(channel, link)| Some((channel.clone(), link.upgrade()?))).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkTask {
    pub id: String,
    pub goal: String,
    /// The pulse that started it, which everything it causes names.
    pub pulse: Option<String>,
}

/// What a plane (`chat`, `principal`) or a task's run (`worker`) has written so far in the
/// turn under way (decision D101).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Flight {
    pub plane: String,
    /// The activation (`a-...`), the pulse of chat's turn, or empty for a task's run.
    pub id: String,
    /// What it answers: the user, or the stimulus, trigger, or task.
    pub origin: String,
    pub model: String,
    pub started_at: String,
    pub thinking: String,
    pub text: String,
    pub tools: Vec<FlightTool>,
}

/// One tool call of a flight.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FlightTool {
    pub call_id: String,
    pub name: String,
    /// The argument that says what it does.
    pub summary: String,
    /// `running`, `ok`, or `failed`.
    pub status: String,
    pub duration_ms: Option<u64>,
    /// The last lines a running command printed (decision D107); the board scrubs it.
    pub output_tail: String,
}

/// How much of a running command's output a flight keeps: its last lines, within a size.
const OUTPUT_TAIL_LINES: usize = 24;
const OUTPUT_TAIL_BYTES: usize = 2048;

/// The end of a command's output so far, as the board shows it under the call.
fn command_tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let kept = lines[lines.len().saturating_sub(OUTPUT_TAIL_LINES)..].join("\n");
    if kept.len() <= OUTPUT_TAIL_BYTES {
        return kept;
    }
    let mut start = kept.len() - OUTPUT_TAIL_BYTES;
    while !kept.is_char_boundary(start) {
        start += 1;
    }
    kept[start..].to_string()
}

/// What the board asks a process to do.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum LinkDown {
    /// Send reply text as it is written, or stop.
    Watch {
        deltas: bool,
    },
    Answer {
        id: String,
        approved: bool,
        reason: Option<String>,
    },
    Stop,
    /// Cut short the tool call being carried out now; the run goes on (decision D107).
    InterruptTool,
    /// Steer the running run with the owner's message.
    Message {
        text: String,
    },
    /// Whether anyone has the board's live stream open: sent with the board's answer to a hello,
    /// and again whenever the number of viewers goes from none to some or back. It is the whole
    /// process's, whichever channel it comes on.
    Viewers {
        present: bool,
    },
}

/// What the link reports in its hello, kept current so a reconnect starts from the truth.
struct Identity {
    front_end: String,
    agent: String,
    model: String,
    context_window: u64,
    cwd: String,
    session_id: String,
    task: Option<LinkTask>,
}

pub struct BoardLink {
    /// The process's connection, and this runtime's channel on it. None outside a Tokio runtime.
    mux: Option<Arc<Lease>>,
    channel: String,
    watching: AtomicBool,
    dropped: AtomicU64,
    last_delta: AtomicU8,
    /// What the run's current reply has thought and written so far, for a viewer who starts
    /// watching in the middle of it (decision D101).
    current: Mutex<Flight>,
    identity: Mutex<Identity>,
    agent: AgentHandle,
    input: Mutex<InputHandle>,
    inspector: Arc<Inspector>,
}

/// The parts of a runtime a link reports and acts through.
pub struct LinkParts {
    pub socket: PathBuf,
    pub agent_name: String,
    pub model: String,
    pub context_window: u64,
    pub cwd: String,
    pub session_id: String,
    pub agent: AgentHandle,
    pub input: InputHandle,
    pub inspector: Arc<Inspector>,
}

impl BoardLink {
    /// Start looking for the board in the background. Outside a Tokio runtime the link stays idle.
    pub fn start(parts: LinkParts) -> Arc<BoardLink> {
        let mux = tokio::runtime::Handle::try_current().ok().map(|runtime| Mux::lease(&parts.socket, &runtime));
        let channel = mux.as_ref().map(|mux| mux.next.fetch_add(1, Ordering::Relaxed) + 1).unwrap_or_default();
        let link = Arc::new(BoardLink {
            mux,
            channel: channel.to_string(),
            watching: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            last_delta: AtomicU8::new(DELTA_OTHER),
            current: Mutex::new(Flight { plane: "worker".into(), ..Default::default() }),
            identity: Mutex::new(Identity {
                front_end: parts.input.channel().to_string(),
                agent: parts.agent_name,
                model: parts.model,
                context_window: parts.context_window,
                cwd: parts.cwd,
                session_id: parts.session_id,
                task: None,
            }),
            agent: parts.agent,
            input: Mutex::new(parts.input),
            inspector: parts.inspector.clone(),
        });
        if let Some(mux) = &link.mux {
            mux.links.lock().unwrap().insert(link.channel.clone(), Arc::downgrade(&link));
            // A board that is there already hears of this runtime now, not at its next connect.
            if mux.connected.load(Ordering::Relaxed) {
                link.announce();
            }
        }
        link
    }

    /// Whether a board is connected now.
    pub fn connected(&self) -> bool {
        self.mux.as_ref().is_some_and(|mux| mux.connected.load(Ordering::Relaxed))
    }

    /// Which connection to the board this is; 0 before the first.
    fn generation(&self) -> u64 {
        self.mux.as_ref().map_or(0, |mux| mux.generation.load(Ordering::Relaxed))
    }

    /// Whether someone watches the board's live stream now (decision D104).
    pub fn viewed(&self) -> bool {
        self.connected() && self.mux.as_ref().is_some_and(|mux| mux.viewed.load(Ordering::Relaxed))
    }

    /// The flag `viewed` reads, shared, for a part of the process that holds no link of its own
    /// (the hub's pump). It is false while no board is connected, and always without a Tokio
    /// runtime.
    pub fn viewers(&self) -> Arc<AtomicBool> {
        self.mux.as_ref().map(|mux| mux.viewed.clone()).unwrap_or_default()
    }

    fn send(&self, message: LinkUp) {
        let Some(mux) = self.mux.as_ref().filter(|mux| mux.connected.load(Ordering::Relaxed)) else { return };
        if mux.out.try_send((self.channel.clone(), message)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Say who this runtime is and what waits in it, and have its approvals follow: at each
    /// connect, and when a runtime starts while a board is connected. Approvals wait for the
    /// board only while it is connected, so a run with no one to ask is not kept waiting.
    fn announce(self: &Arc<Self>) {
        // The connection, not the hold on it: a forwarder must not keep the board linked.
        let Some(mux) = self.mux.as_ref().map(|lease| lease.mux.clone()) else { return };
        let (approvals, mut events) = mpsc::unbounded_channel();
        self.inspector.set_approval_listener(Some(approvals));
        self.send(self.hello());
        for waiting in self.inspector.waiting_approvals() {
            self.send(approval_message(waiting));
        }
        let channel = self.channel.clone();
        tokio::spawn(async move {
            // Through the same queue as events: an approval must not overtake its task.
            while let Some(event) = events.recv().await {
                if mux.out.send((channel.clone(), approval_message(event))).await.is_err() {
                    break;
                }
            }
        });
    }

    /// A runtime event, if the board wants it. Unwatched, a reply's deltas are reduced to the
    /// first of each kind (thinking, text, tool call), which is all the step needs.
    pub fn event(&self, event: &RuntimeEvent) {
        if !self.connected() {
            return;
        }
        self.keep_current(event);
        let watching = self.watching.load(Ordering::Relaxed);
        match event {
            RuntimeEvent::Agent { event: AgentEvent::MessageUpdate { event: delta } } => {
                let kind = match delta {
                    StreamEvent::ThinkingDelta { .. } => DELTA_THINKING,
                    StreamEvent::TextDelta { .. } => DELTA_TEXT,
                    StreamEvent::ToolCallStart { .. } | StreamEvent::ToolCallDelta { .. } => DELTA_TOOL,
                    _ => DELTA_OTHER,
                };
                let before = self.last_delta.swap(kind, Ordering::Relaxed);
                if !watching && (kind == before || kind == DELTA_OTHER) {
                    return;
                }
            }
            RuntimeEvent::Agent { event: AgentEvent::MessageStart { .. } } => {
                self.last_delta.store(DELTA_OTHER, Ordering::Relaxed);
            }
            RuntimeEvent::Agent { event: AgentEvent::ToolExecutionUpdate { .. } } if !watching => return,
            // The run's messages were each sent as they ended.
            RuntimeEvent::Agent { event: AgentEvent::AgentEnd { .. } } => {
                return self.send(LinkUp::Event {
                    event: serde_json::json!({ "kind": "agent", "event": { "type": "agent_end" } }),
                });
            }
            _ => {}
        }
        if let Ok(event) = serde_json::to_value(event) {
            self.send(LinkUp::Event { event });
        }
    }

    /// Keep what the current reply has thought and written, cheaply, whether or not anyone
    /// watches: a viewer who begins to watch is sent it whole (decision D101).
    fn keep_current(&self, event: &RuntimeEvent) {
        let RuntimeEvent::Agent { event } = event else { return };
        let mut current = self.current.lock().unwrap();
        match event {
            AgentEvent::MessageStart { .. } => {
                current.thinking.clear();
                current.text.clear();
                current.started_at = chrono::Utc::now().to_rfc3339();
            }
            AgentEvent::MessageUpdate { event: StreamEvent::ThinkingDelta { delta, .. } } => {
                current.thinking.push_str(delta)
            }
            AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { delta, .. } } => current.text.push_str(delta),
            AgentEvent::TurnStart => current.tools.clear(),
            AgentEvent::ToolExecutionStart { call_id, tool_name, arguments } => current.tools.push(FlightTool {
                call_id: call_id.clone(),
                name: tool_name.clone(),
                summary: argument_summary(arguments),
                status: "running".into(),
                duration_ms: None,
                output_tail: String::new(),
            }),
            AgentEvent::ToolExecutionUpdate { call_id, partial, .. } => {
                if let Some(tool) = current.tools.iter_mut().find(|tool| tool.call_id == *call_id) {
                    tool.output_tail = command_tail(&nypi_ai::text_of(&partial.content));
                }
            }
            AgentEvent::ToolExecutionEnd { call_id, output, duration_ms, .. } => {
                if let Some(tool) = current.tools.iter_mut().find(|tool| tool.call_id == *call_id) {
                    tool.status = if output.is_error { "failed" } else { "ok" }.into();
                    tool.duration_ms = *duration_ms;
                }
            }
            AgentEvent::AgentEnd { .. } => *current = Flight { plane: "worker".into(), ..Default::default() },
            _ => {}
        }
    }

    /// What a plane is doing this moment; nothing while no board is connected.
    pub fn plane(&self, plane: &str, id: &str, step: &str, tail: &str) {
        self.send(LinkUp::Plane { plane: plane.into(), id: id.into(), step: step.into(), tail: tail.into() });
    }

    pub fn task(&self, task: Option<LinkTask>) {
        self.identity.lock().unwrap().task = task.clone();
        self.send(LinkUp::Task { task });
    }

    pub fn model(&self, model: &str, context_window: u64) {
        {
            let mut identity = self.identity.lock().unwrap();
            identity.model = model.to_string();
            identity.context_window = context_window;
        }
        self.send(LinkUp::Model { model: model.to_string(), context_window });
    }

    pub fn session(&self, session_id: &str) {
        self.identity.lock().unwrap().session_id = session_id.to_string();
        self.send(LinkUp::Session { session_id: session_id.to_string() });
    }

    /// The front end changed its name (`Runtime::set_channel`); steering follows it, and a
    /// board that already heard the old name hears the new one.
    pub fn front_end(&self, input: InputHandle) {
        self.identity.lock().unwrap().front_end = input.channel().to_string();
        *self.input.lock().unwrap() = input;
        self.send(self.hello());
    }

    fn hello(&self) -> LinkUp {
        let identity = self.identity.lock().unwrap();
        LinkUp::Hello {
            pid: std::process::id(),
            front_end: identity.front_end.clone(),
            agent: identity.agent.clone(),
            model: identity.model.clone(),
            context_window: identity.context_window,
            cwd: identity.cwd.clone(),
            session_id: identity.session_id.clone(),
            task: identity.task.clone(),
        }
    }

    fn act(&self, command: LinkDown) {
        match command {
            LinkDown::Watch { deltas } => {
                let was = self.watching.swap(deltas, Ordering::Relaxed);
                if deltas && !was {
                    let flight = self.current.lock().unwrap().clone();
                    self.send(LinkUp::Flight { flight, whole: true });
                }
            }
            LinkDown::Answer { id, approved, reason } => {
                self.inspector
                    .record("board", serde_json::json!({ "approval": id, "approved": approved, "reason": &reason }));
                self.inspector.answer(&id, approved, reason);
            }
            LinkDown::Stop => {
                self.inspector.record("board", serde_json::json!({ "stop": true }));
                self.agent.abort();
            }
            LinkDown::InterruptTool => {
                self.inspector.record("board", serde_json::json!({ "interruptTool": true }));
                self.agent.interrupt_tool();
            }
            LinkDown::Message { text } => {
                self.inspector.record("board", serde_json::json!({ "steer": &text }));
                self.input.lock().unwrap().steer(Message::user_text(text));
            }
            // The connection's, not a runtime's: taken where frames are read (`linked`).
            LinkDown::Viewers { .. } => {}
        }
    }
}

impl Drop for BoardLink {
    fn drop(&mut self) {
        // The process goes on without this runtime: the board takes its card away.
        self.send(LinkUp::Bye);
        if let Some(mux) = &self.mux {
            mux.links.lock().unwrap().remove(&self.channel);
        }
    }
}

impl PulseTap for BoardLink {
    fn observe(&self, pulse: &Pulse) {
        if self.connected()
            && let Ok(pulse) = serde_json::to_value(pulse)
        {
            self.send(LinkUp::Pulse { pulse });
        }
    }
}

fn approval_message(event: ApprovalEvent) -> LinkUp {
    match event {
        ApprovalEvent::Waiting { id, tool, summary, reason } => LinkUp::ApprovalWaiting { id, tool, summary, reason },
        ApprovalEvent::Closed { id } => LinkUp::ApprovalClosed { id },
    }
}

/// Connect whenever a board listens, until the last runtime that links to it lets go (`retire`):
/// the connection is then closed, and made again on demand.
async fn keep_linked(mux: Arc<Mux>, mut queue: mpsc::Receiver<(String, LinkUp)>, retire: CancellationToken) {
    while !retire.is_cancelled() {
        let stream = tokio::select! {
            biased;
            () = retire.cancelled() => break,
            stream = UnixStream::connect(&mux.socket) => stream,
        };
        if let Ok(stream) = stream {
            linked(&mux, stream, &mut queue, &retire).await;
        }
        tokio::select! {
            () = retire.cancelled() => break,
            () = tokio::time::sleep(RECONNECT) => {}
        }
    }
}

async fn linked(
    mux: &Arc<Mux>,
    stream: UnixStream,
    queue: &mut mpsc::Receiver<(String, LinkUp)>,
    retire: &CancellationToken,
) {
    let (read, mut write) = stream.into_split();
    // Whatever waited from an earlier connection is stale: each hello carries the current state.
    while queue.try_recv().is_ok() {}
    mux.generation.fetch_add(1, Ordering::Relaxed);
    mux.connected.store(true, Ordering::Relaxed);
    for (_, link) in mux.live() {
        link.announce();
    }
    let mut reported_drops: HashMap<String, u64> = HashMap::new();
    let mut lines = BufReader::new(read).lines();
    loop {
        tokio::select! {
            biased;
            framed = queue.recv() => {
                let Some((ch, message)) = framed else { break };
                if write_line(&mut write, &Framed { ch: ch.clone(), message }).await.is_err() {
                    break;
                }
                let link = mux.links.lock().unwrap().get(&ch).and_then(Weak::upgrade);
                let dropped = link.map_or(0, |link| link.dropped.load(Ordering::Relaxed));
                if dropped != reported_drops.get(&ch).copied().unwrap_or(0) {
                    reported_drops.insert(ch.clone(), dropped);
                    let _ = write_line(&mut write, &Framed { ch, message: LinkUp::Dropped { count: dropped } }).await;
                }
            }
            // Nobody links to this board any more: what is queued (the last `bye`) goes, then
            // the connection closes.
            () = retire.cancelled() => {
                while let Ok((ch, message)) = queue.try_recv() {
                    if write_line(&mut write, &Framed { ch, message }).await.is_err() {
                        break;
                    }
                }
                break;
            }
            line = lines.next_line() => {
                let Ok(Some(line)) = line else { break };
                let Ok(framed) = serde_json::from_str::<Framed<LinkDown>>(&line) else { continue };
                if let LinkDown::Viewers { present } = framed.message {
                    mux.viewed.store(present, Ordering::Relaxed);
                    continue;
                }
                let link = mux.links.lock().unwrap().get(&framed.ch).and_then(Weak::upgrade);
                if let Some(link) = link {
                    link.act(framed.message);
                }
            }
        }
    }
    mux.connected.store(false, Ordering::Relaxed);
    // A board that is gone shows nobody anything.
    mux.viewed.store(false, Ordering::Relaxed);
    for (_, link) in mux.live() {
        link.watching.store(false, Ordering::Relaxed);
        link.inspector.set_approval_listener(None);
    }
}

async fn write_line(write: &mut tokio::net::unix::OwnedWriteHalf, framed: &Framed<LinkUp>) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(framed).map_err(std::io::Error::other)?;
    line.push(b'\n');
    write.write_all(&line).await
}

/// How much of the text being written a plane reports.
const PLANE_TAIL: usize = 600;
/// How often a plane's growing text is reported, at most.
const PLANE_EVERY: Duration = Duration::from_millis(250);
/// Tools that only look: a plane "reads" with them and "calls" the rest.
const LOOKS: [&str; 13] = [
    "read",
    "grep",
    "find",
    "ls",
    "vault_read",
    "vault_search",
    "vault_list",
    "inspect_task",
    "inspect_system",
    "task_status",
    "inspect_task_evidence",
    "memory",
    "web_fetch",
];

/// Follows a plane's agent events and tells the board what it is doing (decision D88) and
/// everything it writes (decision D101): its step at once, the end of its text at most four
/// times a second, and each piece of reasoning, reply, and tool call as it comes. A board that
/// connects again in the middle is told the whole flight first. Nothing while no board is
/// connected.
pub struct PlaneReporter {
    link: Option<Arc<BoardLink>>,
    flight: Flight,
    /// The connection the flight was last told on; None before it was told.
    told_on: Option<u64>,
    step: String,
    tail: String,
    sent: Option<std::time::Instant>,
    /// When a running command's output was last told.
    tool_sent: Option<std::time::Instant>,
}

impl PlaneReporter {
    pub fn new(link: Option<Arc<BoardLink>>, plane: &'static str, id: impl Into<String>) -> PlaneReporter {
        let link = link.filter(|link| link.mux.is_some());
        let flight = Flight {
            plane: plane.into(),
            id: id.into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            ..Default::default()
        };
        PlaneReporter {
            link,
            flight,
            told_on: None,
            step: String::new(),
            tail: String::new(),
            sent: None,
            tool_sent: None,
        }
    }

    /// What the flight answers and the model writing it, for the board's card.
    pub fn describe(mut self, origin: impl Into<String>, model: impl Into<String>) -> PlaneReporter {
        self.flight.origin = origin.into();
        self.flight.model = model.into();
        self
    }

    /// Send `message` about the flight, after the flight itself when this connection has not
    /// heard of it.
    fn tell(&mut self, link: &BoardLink, message: Option<LinkUp>) {
        let generation = link.generation();
        if self.told_on != Some(generation) {
            // The flight as it is now holds what `message` would add.
            let whole = self.told_on.is_some();
            self.told_on = Some(generation);
            return link.send(LinkUp::Flight { flight: self.flight.clone(), whole });
        }
        if let Some(message) = message {
            link.send(message);
        }
    }

    pub fn observe(&mut self, event: &AgentEvent) {
        let (plane, id) = (self.flight.plane.clone(), self.flight.id.clone());
        let mut told = None;
        let step = match event {
            AgentEvent::MessageStart { .. } => {
                if !self.flight.text.is_empty() && !self.flight.text.ends_with("\n\n") {
                    self.flight.text.push_str("\n\n");
                    told = Some(LinkUp::FlightDelta { plane, id, thinking: false, delta: "\n\n".into() });
                }
                self.tail.clear();
                "Thinking".to_string()
            }
            AgentEvent::MessageUpdate { event: StreamEvent::ThinkingDelta { delta, .. } } => {
                self.flight.thinking.push_str(delta);
                told = Some(LinkUp::FlightDelta { plane, id, thinking: true, delta: delta.clone() });
                "Thinking".into()
            }
            AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { delta, .. } } => {
                self.flight.text.push_str(delta);
                self.tail.push_str(delta);
                let chars = self.tail.chars().count();
                if chars > PLANE_TAIL {
                    self.tail = self.tail.chars().skip(chars - PLANE_TAIL).collect();
                }
                told = Some(LinkUp::FlightDelta { plane, id, thinking: false, delta: delta.clone() });
                "Writing".into()
            }
            AgentEvent::MessageUpdate { event: StreamEvent::ToolCallStart { name, .. } } => looking(name),
            AgentEvent::ToolExecutionStart { call_id, tool_name, arguments } => {
                let tool = FlightTool {
                    call_id: call_id.clone(),
                    name: tool_name.clone(),
                    summary: argument_summary(arguments),
                    status: "running".into(),
                    duration_ms: None,
                    output_tail: String::new(),
                };
                self.flight.tools.push(tool.clone());
                told = Some(LinkUp::FlightTool { plane, id, tool });
                looking(tool_name)
            }
            // A running command's output, told at most four times a second (decision D107).
            AgentEvent::ToolExecutionUpdate { call_id, partial, .. } => {
                let due = self.tool_sent.is_none_or(|sent| sent.elapsed() >= PLANE_EVERY);
                let Some(tool) = self.flight.tools.iter_mut().find(|tool| tool.call_id == *call_id) else { return };
                let tail = command_tail(&nypi_ai::text_of(&partial.content));
                if tail == tool.output_tail {
                    return;
                }
                tool.output_tail = tail;
                if !due {
                    return;
                }
                self.tool_sent = Some(std::time::Instant::now());
                told = Some(LinkUp::FlightTool { plane, id, tool: tool.clone() });
                self.step.clone()
            }
            AgentEvent::ToolExecutionEnd { call_id, output, duration_ms, .. } => {
                if let Some(tool) = self.flight.tools.iter_mut().find(|tool| tool.call_id == *call_id) {
                    tool.status = if output.is_error { "failed" } else { "ok" }.into();
                    tool.duration_ms = *duration_ms;
                    told = Some(LinkUp::FlightTool { plane, id, tool: tool.clone() });
                }
                "Thinking".into()
            }
            _ => return,
        };
        let Some(link) = self.link.clone().filter(|link| link.connected()) else { return };
        self.tell(&link, told);
        let changed = step != self.step;
        let due = self.sent.is_none_or(|sent| sent.elapsed() >= PLANE_EVERY);
        if changed || (step == "Writing" && due) {
            self.step = step;
            self.sent = Some(std::time::Instant::now());
            link.plane(&self.flight.plane, &self.flight.id, &self.step, &self.tail);
        }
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
        if let Some(link) = &self.link {
            let (plane, id) = (self.flight.plane.clone(), self.flight.id.clone());
            link.send(LinkUp::FlightEnd { plane, id, cancelled });
            link.plane(&self.flight.plane, &self.flight.id, "idle", "");
        }
        self.step.clear();
        self.tail.clear();
    }
}

fn looking(name: &str) -> String {
    if LOOKS.contains(&name) { format!("Reading {name}") } else { format!("Calling {name}") }
}

/// A tool call's arguments in one line: the argument that says what it does.
pub fn argument_summary(arguments: &Value) -> String {
    // A coding agent names its arguments its own way (`CommandLine`, `AbsolutePath`): a key is
    // matched without case or underscores.
    const KEYS: [&str; 16] = [
        "command",
        "commandline",
        "cmd",
        "path",
        "filepath",
        "absolutepath",
        "targetfile",
        "directorypath",
        "pattern",
        "query",
        "url",
        "uri",
        "task",
        "goal",
        "text",
        "name",
    ];
    let fields = arguments.as_object();
    let named = |key: &str| {
        fields?.iter().find_map(|(name, value)| {
            let plain: String = name.chars().filter(|c| *c != '_').collect::<String>().to_lowercase();
            (plain == key).then(|| value.as_str()).flatten()
        })
    };
    let text = KEYS.iter().find_map(|key| named(key)).map(str::to_string).unwrap_or_else(|| {
        let compact = arguments.to_string();
        if compact == "{}" || compact == "null" { String::new() } else { compact }
    });
    let line = text.lines().next().unwrap_or_default();
    let mut short: String = line.chars().take(140).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;
    use crate::runtime::{Runtime, RuntimeOptions, SessionMode};

    fn runtime(home: &std::path::Path) -> Runtime {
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

    /// Wait until `gone` says so, or fail after two seconds.
    async fn until(what: &str, gone: impl Fn() -> bool) {
        for _ in 0..200 {
            if gone() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what}");
    }

    /// Runtimes of one home share one connection while any of them lives; when the last goes,
    /// the connection's task ends and the socket leaves the table (decision D124), even while
    /// the task waits to look for the board again.
    #[tokio::test]
    async fn the_last_link_retires_the_connection_and_its_task() {
        let home = tempfile::tempdir().unwrap();
        let socket = Paths { home: home.path().to_path_buf() }.board_socket();
        let (first, second) = (runtime(home.path()), runtime(home.path()));
        let (a, b) = (first.board_link().unwrap(), second.board_link().unwrap());
        let (lease_a, lease_b) = (a.mux.as_ref().unwrap(), b.mux.as_ref().unwrap());
        assert!(Arc::ptr_eq(lease_a, lease_b), "one connection for the process");
        let task = Arc::downgrade(&lease_a.mux);
        assert!(MUXES.holds(&socket));
        drop((a, first));
        assert!(MUXES.holds(&socket), "the second runtime still reports");
        drop((b, second));
        assert!(!MUXES.holds(&socket), "nobody reports to that board any more");
        until("the connection's task ended", || task.upgrade().is_none()).await;
    }

    /// With a board listening, the last link's `bye` still goes out before the connection
    /// closes, and a hint for that home finds no link once it is gone.
    #[tokio::test]
    async fn a_connected_board_hears_the_last_bye_then_the_connection_closes() {
        let home = tempfile::tempdir().unwrap();
        let socket = Paths { home: home.path().to_path_buf() }.board_socket();
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let board = tokio::net::UnixListener::bind(&socket).unwrap();
        let only = runtime(home.path());
        let link = only.board_link().unwrap();
        let (stream, _) = tokio::time::timeout(Duration::from_secs(5), board.accept()).await.unwrap().unwrap();
        let mut lines = BufReader::new(stream).lines();
        let hello = tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await.unwrap().unwrap().unwrap();
        assert!(hello.contains("\"op\":\"hello\""), "{hello}");
        until("the link is connected", || link.connected()).await;
        let task = Arc::downgrade(&link.mux.as_ref().unwrap().mux);
        drop((link, only));
        let mut heard = Vec::new();
        let next = Duration::from_secs(5);
        while let Ok(Some(line)) = tokio::time::timeout(next, lines.next_line()).await.expect("the connection closes") {
            heard.push(line);
        }
        assert!(heard.iter().any(|line| line.contains("\"op\":\"bye\"")), "{heard:?}");
        assert!(!MUXES.holds(&socket));
        until("the connection's task ended", || task.upgrade().is_none()).await;
        committed(&home.path().join("chat/turns.jsonl"), CommittedLog::ChatTurn, Vec::new());
    }
}
