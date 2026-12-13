//! The board's wire types (decision D56): what the board service sends its page, and the
//! actions the page sends back. The service (nypi-board) uses these; the page (nypi-board-ui) and
//! NyPi.app are held to them by the contract test (`contract.rs`, decision D123), which renders the
//! page's TypeScript from them and checks the golden fixture all three read. Times are RFC 3339
//! strings.
//!
//! The wire carries facts, and the page carries the words for them (decision D148): a state, a
//! kind, or an origin with a closed set of values is an enum here, which the page reads as a
//! union and words in one table that must name every member. An enum whose values are read back
//! from logs written long ago ends in a catch-all (`#[serde(other)]`), so a tag no version knows
//! is still read (`read_tag`).

use serde::{Deserialize, Serialize};

mod brain;
mod inbox;
mod planes;
mod settings;
mod telemetry;
mod traces;
pub use brain::*;
pub use inbox::*;
pub use planes::*;
pub use settings::*;
pub use telemetry::*;
pub use traces::*;

/// The home screen: what waits on the user, and what runs. It is made again every two seconds
/// while a stream follows it, so it holds only what the page or NyPi.app reads (decision D147).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Now {
    pub inbox: Vec<InboxItem>,
    pub processes: Vec<Process>,
    /// What is being worked on, as a tree: a task under the task it works for (decision D80).
    #[serde(default)]
    pub graph: Vec<TaskNode>,
    /// The hub's devices: the computers and phones whose nodes carry out calls.
    #[serde(default)]
    pub devices: Vec<DeviceCard>,
    /// Chat and the Principal (decision D86).
    #[serde(default)]
    pub planes: Planes,
    /// The open tasks and the newest settled ones, under the goals they serve (decision D85).
    #[serde(default)]
    pub campaigns: Vec<GoalGroup>,
}

/// The exact folder where work happens. A local folder has no named device.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Focus {
    pub folder: String,
    pub device: Option<String>,
}

/// Decision metadata on new user turns. Older records have no input metadata at all.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInput {
    pub reply_to: Option<String>,
    /// This addressed turn did not finish its decision. It stays available for an answer.
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

/// One task in the tree of what is being worked on.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskNode {
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_since: Option<String>,

    pub id: String,
    pub goal: String,
    pub state: TaskStanding,
    /// How deep under the task it works for: 0 for a task of its own.
    pub depth: u32,
    /// Where it works: a folder's name, and the device when it is another.
    pub place: Focus,
    /// The schedules a waiting task counts on to bring the agent back, by id (decision D150).
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<String>,
    /// Its workspace in the vault.
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// The card of the process working on it now.
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// The goal it serves, and the Principal's activation that started it (decision D85).
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activation: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeviceCard {
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<FleetPolicy>,
    pub role: DeviceRole,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_pid: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat: Option<String>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relayed: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<FleetHealth>,

    pub name: String,
    /// Absent until this device has reported its class.
    #[cfg_attr(test, ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<MachineKind>,
    pub system: String,
    /// The NyPi version it runs (decision D98).
    pub version: String,
    pub connected: bool,
    /// Connected since then, or last seen then.
    pub since: String,
    pub tools: Vec<String>,
    /// What it is paired as over the network (`node`, `interface`); empty for one that
    /// comes over a forwarded socket.
    pub paired: Vec<DeviceAdmission>,
    /// Calls it was carrying out when it last reported.
    pub running: u32,
    /// The coding agents it hosts (decision D110), as it last declared them.
    pub harnesses: Vec<HarnessBadge>,
}

/// The device class and admissions shown on a fleet card.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MachineKind {
    Computer,
    Android,
    Iphone,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeviceAdmission {
    Personal,
    ExecOnly,
    Browser,
}

/// The hub includes its local node. A paired browser is an interface.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeviceRole {
    Hub,
    #[default]
    Node,
    Interface,
}

/// OS counters reported by the machine at its last heartbeat.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetHealth {
    pub load_one: Option<f64>,
    pub memory_bytes: Option<u64>,
    pub available_memory: Option<u64>,
    pub free_disk: Option<u64>,
}

/// Profile facts sampled on the device, including live harness transports.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileFacts {
    pub installed: bool,
    pub enabled: bool,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub checked_at: Option<String>,
    #[serde(default)]
    pub signed_in: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub unavailable: Option<HarnessUnavailable>,
    pub passed: Option<bool>,
}

/// Facts specific to the operational overview, read only while that view is open.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    pub chat_model: Option<String>,
    /// Complete configured routes for new work, before checking executor availability.
    pub principal_order: Vec<String>,
    pub worker_order: Vec<String>,
    pub api_cost_today: f64,
    /// Which planes made metered calls today, from the same economics read.
    pub api_planes_today: Vec<Plane>,
    pub wechat_bound: bool,
    pub wechat_last_inbound: Option<String>,
    pub wechat_push: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FleetApproval {
    Off,
    #[default]
    Risky,
    All,
}

/// Settings on the reported device; omitted by older nodes and devices without a harness host.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FleetPolicy {
    pub approval: FleetApproval,
    pub sandbox: bool,
}

/// A coding agent a device hosts, and whether it can start there now (decision D111).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HarnessBadge {
    /// Open logical sessions held by the hub for this device and profile.
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfileFacts>,

    pub name: String,
    pub available: bool,
}

/// How a task stands now (`TaskRecord::standing` in nypi-core): what its ledger says, or that the
/// process that ran it is gone.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskStanding {
    #[default]
    Planned,
    Running,
    /// On other tasks, a schedule, or an approval.
    Waiting,
    /// On something only the user can do.
    Blocked,
    Done,
    Failed,
    Cancelled,
    /// It wrote nothing for too long.
    Stalled,
    /// Its ledger says it runs, and the process that ran it is gone.
    Interrupted,
}

/// How one run of a task ended, as its record says. A task runs again when it is sent back or
/// goes on, so this is the run's end, not the task's standing.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RunEnd {
    Done,
    Blocked,
    Failed,
    /// It stopped with more to do, and goes on in another run.
    Continuing,
    /// A status this version does not know.
    #[default]
    #[serde(other)]
    Other,
}

/// Read a tag as a log keeps it or a URL names it (`taskSettled`, `P2 Idle`) into its wire enum.
/// One the enum does not know is its catch-all where it has one (`#[serde(other)]`), and its
/// default otherwise.
pub fn read_tag<'a, T: Deserialize<'a> + Default>(tag: &'a str) -> T {
    known_tag(tag).unwrap_or_default()
}

/// The same, for an enum with no catch-all: None for a tag it does not know.
pub fn known_tag<'a, T: Deserialize<'a>>(tag: &'a str) -> Option<T> {
    T::deserialize(serde::de::value::BorrowedStrDeserializer::<serde::de::value::Error>::new(tag)).ok()
}

/// A note of the vault, as `/api/vault` lists it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VaultNote {
    /// Relative to the vault.
    pub path: String,
    pub modified: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRef {
    pub id: String,
    pub goal: String,
}

/// A NyPi process connected to the board.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Process {
    /// The board's name for the connection.
    pub id: String,
    pub pid: u32,
    /// Where it runs: tui, cli, telegram, print, rpc, ...
    pub front_end: String,
    pub agent: String,
    pub model: String,
    pub cwd: String,
    pub connected_at: String,
    /// The task it works on; None when idle.
    pub task: Option<TaskRef>,
    pub step: Step,
    /// Tokens the last request filled, and the model's window.
    pub context_tokens: u64,
    pub context_window: u64,
    /// The current run's cost so far.
    pub run_cost: f64,
    pub run_started: Option<String>,
    /// Events the process could not send because the board fell behind.
    pub dropped: u64,
}

/// What a process is doing at this moment, and what a flight is (`PlaneLive::step`): one set of
/// steps for a worker's card, chat's turn, and the Principal's activation (decision D148).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Step {
    #[default]
    Idle,
    /// Waiting for the model's first words.
    Waiting {
        since: String,
    },
    Thinking {
        since: String,
    },
    /// Writing its reply; the words are its flight's (`PlaneLive::text`, `tail`).
    Writing {
        since: String,
    },
    Tool {
        since: String,
        name: String,
        summary: String,
    },
    Retrying {
        since: String,
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        error: String,
    },
    Compacting {
        since: String,
        reason: String,
    },
    Approval {
        since: String,
        id: String,
        tool: String,
    },
}

/// One task as a story: its header and its steps, oldest first.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetail {
    pub id: String,
    pub goal: String,
    /// What it was asked, without a coding agent's standing first paragraph.
    pub prompt: String,
    pub state: TaskStanding,
    /// What its last state came with, without the `Blocked:`, `Done:`, or `Failed:` it began with:
    /// `state` says that.
    pub note: String,
    pub origin: String,
    pub created: String,
    pub updated: String,
    pub attempts: u32,
    pub parent: Option<TaskRef>,
    pub children: Vec<TaskRef>,
    /// What its model calls spent, split the way the provider bills them (decision D121).
    #[serde(default)]
    pub usage: Usage,
    pub steps: Vec<StoryStep>,
    /// The connected process running it, when it runs now.
    pub live: Option<String>,
    /// Its reply under way, with what it thought and wrote so far (decision D101).
    #[serde(default)]
    pub flight: Option<PlaneLive>,
    /// The goal it serves and the activation that started it (decision D85).
    #[serde(default)]
    pub goal_id: Option<String>,
    #[serde(default)]
    pub activation: Option<String>,
    /// Where it works: the folder, and the device when it is another.
    #[serde(default)]
    pub place: Focus,
    /// What the worker works under, as it reads now: the goal's plan, and its workspace's
    /// brief and findings (decision D86).
    #[serde(default)]
    pub plan: Option<PinnedNote>,
    #[serde(default)]
    pub brief: Option<String>,
    #[serde(default)]
    pub findings: Option<String>,
    /// How many times the Principal sent it back.
    #[serde(default)]
    pub rounds: u32,
    /// The worker's `report.md` and the evidence manifest the harness drew from the task's
    /// session, as the Principal reviews them (decision D87).
    #[serde(default)]
    pub report: Option<String>,
    #[serde(default)]
    pub manifest: Option<EvidenceManifest>,
    /// The references the report cites that resolve to a call of the task (`t3`), and those
    /// that match none.
    #[serde(default)]
    pub verified_refs: Vec<String>,
    #[serde(default)]
    pub unknown_refs: Vec<String>,
    /// The task changed a file and reported Done with nothing checking it afterwards.
    #[serde(default)]
    pub unchecked_change: bool,
}

/// The evidence manifest as a person reads it (decisions D87, D159): each step the report cites,
/// what it did, its call in a line and whole, and what came back, each cut in Rust. The Principal
/// reads the same facts as text; nothing here is parsed from that text.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceManifest {
    /// The session exceeded the evidence size bound; no step was inspected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub oversized_session_bytes: Option<u64>,
    /// The cited steps, in the order first cited.
    pub entries: Vec<EvidenceEntry>,
    /// Tool results of the task's latest run, and how many of them changed files.
    pub run_steps: u32,
    pub file_changes: u32,
    /// The reference of the latest run's last change to a file, and of the check that ran after
    /// it, if any.
    pub last_change: Option<String>,
    pub checked_after: Option<String>,
}

/// One cited step of a task, as the evidence manifest shows it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceEntry {
    /// `t3`.
    pub reference: String,
    pub action: EvidenceAction,
    /// The tool as it was called (`bash`, `nypi_read`, a coding agent's title), and the device it
    /// ran on when it was not this computer.
    pub tool: String,
    pub device: Option<String>,
    /// The call in a line, a command without the setup before it.
    pub headline: String,
    /// What the call was given, whole as far as it is shown, and what came back.
    pub call: String,
    pub output: String,
    pub ok: bool,
    pub duration_ms: Option<u64>,
}

/// What a step did, by its tool or the kind a coding agent gave its call.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EvidenceAction {
    Command,
    Write,
    Edit,
    Delete,
    Move,
    Read,
    Search,
    Request,
    #[default]
    Other,
}

/// One step of a task's story.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StoryStep {
    /// What the owner (or whoever started it) asked.
    Prompt { at: String, text: String, from: String },
    /// The model's reply in one turn.
    Said {
        at: String,
        model: String,
        text: String,
        thinking: String,
        /// The call's spending, split the way the provider bills it (decision D121).
        #[serde(default)]
        usage: Usage,
        error: Option<String>,
    },
    /// A tool call and, once finished, its result.
    Tool {
        at: String,
        call_id: String,
        name: String,
        summary: String,
        arguments: String,
        output: Option<String>,
        truncated: bool,
        is_error: bool,
        duration_ms: Option<u64>,
        /// The device the call was carried out on, when it was not this computer.
        #[serde(default)]
        device: Option<String>,
    },
    /// The observer of the run's course steered it (decision D78).
    Steer { at: String, text: String },
    /// The Principal's verdict on the report (decision D84): accepted, or sent back.
    Review { at: String, activation: String, accepted: bool, summary: String },
    /// Something the harness did or saw: a retry, a compaction, an approval, a steering message.
    Note { at: String, tone: Tone, what: NoteWhat, detail: String },
    /// Work handed to a specialist, as a child task.
    Child { at: String, task: TaskRef, state: TaskStanding },
    /// How the run ended.
    Ended { at: String, status: RunEnd, text: String, answer: String },
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    #[default]
    Plain,
    Good,
    Warning,
    Bad,
}

/// A row of the activity list: a task or a notable event, newest first.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRow {
    pub at: String,
    pub kind: ActivityKind,
    /// What happened, in its parts (decision D158): the page says it in words.
    pub what: ActivityWhat,
    /// What was said with it, as it was said: a task's note, an alert's message, an approval's
    /// summary and reason, a schedule's text.
    pub detail: String,
    pub task: Option<TaskRef>,
    /// How the row's task stands, for a row that is of one.
    pub state: Option<TaskStanding>,
    pub agent: String,
    pub origin: String,
}

/// What a row of the activity list is of.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActivityKind {
    /// A task, as it stands.
    Task,
    Alert,
    /// An approval asked for, or answered.
    Approval,
    /// A schedule fired.
    Trigger,
    /// The look back on a finished task.
    Reflection,
    /// Something the user did on the board.
    Board,
}

/// What a row of the activity list says happened (decision D158). The names, tools, and ids in
/// it are as they were recorded; the page has the words around them.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ActivityWhat {
    /// A task, named by what it was asked.
    Task { goal: String },
    /// An alert was raised.
    Alert { level: AlertLevel },
    /// Lucia asked the user to approve a call of `tool`.
    ApprovalAsked { tool: String },
    /// An approval was answered, wherever it was.
    ApprovalAnswered { approved: bool },
    /// The user stopped a run from the board.
    StoppedOnBoard,
    /// The user sent a run a message from the board.
    SteeredOnBoard,
    /// The user answered an approval on the board.
    AnsweredOnBoard { approved: bool },
    /// A finished task was looked back on.
    Reflected,
    /// A schedule fired.
    Fired { schedule: String },
}

/// How grave an alert is, as the audit log keeps it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AlertLevel {
    /// Something the user asked to be told, not a problem.
    Notice,
    Warning,
    Error,
    /// One this version does not know.
    #[default]
    #[serde(other)]
    Other,
}

/// Something the harness did or saw in a task's run, in its parts (decision D158). What was said
/// with it (an error, a message, a reason) is the step's `detail`, as it was said.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum NoteWhat {
    /// The user stopped the run from the board.
    StoppedOnBoard,
    /// A message steered the run; `from` is the channel or module it came by.
    Steered {
        from: String,
    },
    /// A message was queued for after the run's turn.
    FollowUp {
        from: String,
    },
    /// Memories were put before the run.
    MemoriesAttached,
    Alert {
        level: AlertLevel,
    },
    /// The run asked the user to approve a call of `tool`.
    ApprovalAsked {
        tool: String,
    },
    ApprovalAnswered {
        approved: bool,
    },
    /// A model call failed and is tried again after `delay_ms`.
    Retry {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
    },
    /// The retries ended with a call that went through.
    CameThrough {
        attempts: u32,
    },
    /// The retries ended with none that went through.
    GaveUp {
        attempts: u32,
    },
    /// The context was compacted from about `tokens_before` tokens.
    Compacted {
        tokens_before: u64,
    },
    /// The run went on with another model.
    ModelChanged,
    /// The task was taken up again after its process went.
    Resumed {
        attempt: u32,
    },
    /// A context that overflowed was cut down and the run went on.
    Recovered,
}

/// A file the user attached to a message (decision D141): kept once in the vault's
/// `attachments/`, and named everywhere else by this, never by its bytes. `mimeType` is what the
/// board read from the bytes, never what a browser said; `GET /api/attachment?path=` serves it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserAttachment {
    /// Where it is in the vault: `attachments/<name>`.
    pub path: String,
    /// What the user called it.
    pub name: String,
    pub mime_type: String,
    pub bytes: u64,
}

/// What the owner asks the board to do.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Action {
    Approve {
        id: String,
    },
    Deny {
        id: String,
        reason: Option<String>,
    },
    /// Cancel exactly the blocked record the user saw.
    CancelBlocked {
        task: String,
        since: String,
    },
    /// Abort the process's current run.
    Stop {
        process: String,
    },
    /// Cut short only the tool call the process is carrying out now; the run goes on with
    /// the call's result marked as interrupted (decision D107).
    InterruptTool {
        process: String,
    },
    /// Send a message into the process's run (steering), or start one when idle.
    Message {
        process: String,
        text: String,
    },
    /// Take an item out of the inbox.
    Acknowledge {
        key: String,
    },
    /// Say something to Lucia, as the owner, in the hub's one conversation (decision D86),
    /// optionally from a place (decision D102): a folder on the hub, or on a connected device.
    Say {
        text: String,
        /// The turn that asked the decision being answered.
        #[cfg_attr(test, ts(optional))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
        #[cfg_attr(test, ts(optional))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<String>,
        #[cfg_attr(test, ts(optional))]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
        /// Files the page uploaded first (`POST /api/attachments`), by what the board answered
        /// (decision D141); the text may be empty when there are some. The board checks each
        /// against the vault again before it says anything.
        #[cfg_attr(test, ts(as = "Option<Vec<UserAttachment>>", optional))]
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<UserAttachment>,
    },
    /// The user is writing a message (decision D120): the draft so far, so the hub can have the
    /// model's connection ready and recall memories for it before it is sent. Answered at once.
    Typing {
        text: String,
    },
    /// Answer a join request (decision D93): admit as the user's own, as exec-only, or refuse.
    Admit {
        code: String,
        exec_only: bool,
    },
    Refuse {
        code: String,
    },
    /// Choose the model a part of Lucia runs on (decision D106): `key` is one of the Settings
    /// page's (`chat.model`, ...); None goes back to what runs without one.
    SetModel {
        key: String,
        model: Option<String>,
    },
    /// Choose a thinking level (`chat.thinking`, ...).
    SetThinking {
        key: String,
        level: String,
    },
    /// Replace a plane’s executor order if it still matches the editing page.
    SetRunnerOrder {
        role: RunnerRole,
        expected_order: Vec<String>,
        order: Vec<String>,
    },
    /// A harness model id belongs to one plane and one executor.
    SetRunnerModel {
        role: RunnerRole,
        runner: String,
        model: Option<String>,
    },
    /// A harness's thinking level on one plane (decision D219); None clears it, to the
    /// Principal's own level or the harness's default. Native's is `SetThinking`'s.
    SetRunnerThinking {
        role: RunnerRole,
        runner: String,
        level: Option<String>,
    },
    /// Save the user's version of a prompt.
    SavePrompt {
        name: String,
        text: String,
    },
    /// Go back to a prompt's built-in text.
    ResetPrompt {
        name: String,
    },
    /// Turn the Global Duty Review on or off (decision D145); followed at once, with no restart.
    SetGlobalReview {
        enabled: bool,
    },
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionResult {
    pub ok: bool,
    /// What came of it (decision D158): the page and NyPi.app word it.
    pub outcome: Outcome,
    /// Why, in NyPi's own words, when there is more to say than the outcome (an error's text, a
    /// reason a check gave): a free diagnostic, shown as a technical line, never joined into a
    /// sentence. Empty when there is nothing more.
    pub detail: String,
}

impl ActionResult {
    pub fn done(outcome: Outcome) -> ActionResult {
        ActionResult { ok: true, outcome, detail: String::new() }
    }

    pub fn refused(outcome: Outcome) -> ActionResult {
        ActionResult { ok: false, outcome, detail: String::new() }
    }

    /// The same, with why in NyPi's own words.
    pub fn because(mut self, detail: impl Into<String>) -> ActionResult {
        self.detail = detail.into();
        self
    }
}

/// What came of an action or an upload, by code, with the parts its words name (decision D158).
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Outcome {
    // What was done.
    /// Done, with nothing to say (a signal such as typing).
    Done,
    Approved,
    Denied,
    /// The run is being stopped.
    Stopping,
    /// The tool call under way is being cut short; the run goes on.
    Interrupting,
    /// The message reached the run, which reads it before its next step.
    Steered,
    /// Taken out of the inbox.
    Cleared,
    /// Said in the conversation.
    Sent,
    /// A machine or browser was admitted.
    Admitted {
        name: String,
        exec_only: bool,
    },
    /// A join request was refused.
    TurnedAway {
        name: String,
    },
    /// A model was chosen for a slot; none means it runs on what it falls back to.
    ModelSaved {
        slot: ModelSlot,
        model: Option<String>,
    },
    ThinkingSaved {
        slot: ModelSlot,
        level: String,
    },
    /// An executor setting was saved for later work.
    ExecutorSaved,
    InvalidRunnerOrder,
    /// A different editor already saved a new order for this plane.
    RunnerOrderChanged,
    ReviewSaved {
        enabled: bool,
    },
    PromptSaved,
    PromptReset,
    // Why not.
    /// Only the board's own page may act.
    NotOwnPage,
    /// The page's CSRF value is not the board's now: reload and try again.
    StaleCsrf,
    TooLong,
    NotAnAction,
    /// What it answered is no longer waiting: the process moved on or ended.
    Gone,
    NothingRunning,
    /// Nothing runs there to take a message; the conversation is where to reply.
    NothingToSteer,
    EmptyMessage,
    HubStarting,
    /// No hub runs: this board only shows what is kept.
    HubNotRunning,
    HubStopping,
    /// The hub refused the place the message was said from.
    PlaceRefused,
    /// The attachments are not in the vault: upload them again.
    AttachmentsMissing,
    /// The attachments did not pass the check.
    AttachmentsRefused,
    /// The decision no longer accepts a reply from a previously open page.
    DecisionClosed,
    /// The board could not persist the dismissal, so the client keeps the item available.
    DismissalFailed,
    /// The board failed while doing it; nothing may have changed.
    Failed,
    NotAModelSetting,
    NeedsModel {
        slot: ModelSlot,
    },
    UnknownModel {
        model: String,
    },
    NotAThinkingSetting,
    UnknownThinking {
        level: String,
    },
    UnknownRunner {
        runner: String,
    },
    RunnerUnavailable {
        problem: RunnerProblem,
        agent: String,
    },
    /// The settings file does not read, so nothing was written into it.
    SettingsUnreadable,
    NotSaved,
    PromptRefused,
    /// The join request could not be answered.
    JoinFailed,
    /// A file larger than `limit` bytes.
    TooLarge {
        limit: u64,
    },
    /// The file did not arrive whole.
    Incomplete,
    EmptyFile,
    /// The vault would not take the file.
    FileRefused,
    /// The file could not be kept.
    NotKept,
}

/// What the live stream carries; the server-sent event's name is the variant's tag (`now`,
/// `task`, `chat`, `chatTurns`, `activation`, `plane`, ...).
// An event is made, serialized, and sent (or read and taken apart) at once; none is kept in a
// collection, where the size of the largest variant would cost.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum LiveEvent {
    Now {
        now: Now,
    },
    Task {
        task: Box<TaskDetail>,
    },
    /// The conversation as the stream opens (`chat=1`), and again whole after it fell behind.
    Chat {
        chat: Box<ChatView>,
    },
    /// The conversation's turns that were added or changed since the stream last said (decision
    /// D127), each whole: a page puts each in place by `turnId` and keeps the rest as they are.
    ChatTurns {
        turns: Vec<ChatTurn>,
        /// Turns outside the recent tail whose decisions no longer wait.
        #[serde(default)]
        removed: Vec<String>,
    },
    /// An activation's story as it grows (`activation=<id>`), and the Principal's stack with it.
    Activation {
        activation: Box<ActivationDetail>,
        principal: Box<PrincipalCard>,
    },
    /// What chat or the Principal is doing this moment, while a turn or an activation is in
    /// flight (decision D88), with all it wrote so far (decision D101); `step` is `idle` when
    /// it ended. A task's run (`worker`) comes only to a stream that watches its process or its
    /// task.
    Plane {
        live: PlaneLive,
    },
    /// A piece of reasoning (`thinking`) or reply it just wrote, scrubbed (decision D101).
    PlaneDelta {
        plane: Plane,
        id: String,
        seq: u64,
        thinking: bool,
        text: String,
    },
    /// A tool call it began or finished.
    PlaneTool {
        plane: Plane,
        id: String,
        seq: u64,
        tool: ToolLive,
    },
    /// It ended; `cancelled` when it was stopped and what it wrote is not its reply.
    PlaneEnd {
        plane: Plane,
        id: String,
        cancelled: bool,
    },
    /// The traces that changed since the stream last said (`traces=1`, decision D122), each
    /// whole as `/api/traces` lists it, so a page that read the list once keeps it current
    /// without reading it again. `removed` names traces that are gone though not old (a chat turn
    /// in flight that became its record). `resync` when the stream missed some: the page reads
    /// the list again.
    Traces {
        traces: Vec<TraceSummary>,
        #[serde(default)]
        removed: Vec<String>,
        #[serde(default)]
        resync: bool,
    },
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn changed_traces_go_out_as_the_page_reads_them() {
        let summary = TraceSummary { id: "tr-1".into(), status: TraceStatus::Running, ..Default::default() };
        let event = LiveEvent::Traces { traces: vec![summary], removed: vec!["live-c1".into()], resync: false };
        let wire = serde_json::to_value(&event).unwrap();
        assert_eq!(wire["event"], "traces");
        assert_eq!(
            (wire["traces"][0]["id"].as_str(), wire["traces"][0]["status"].as_str()),
            (Some("tr-1"), Some("running"))
        );
        assert_eq!(wire["removed"], serde_json::json!(["live-c1"]));
        let bare: LiveEvent = serde_json::from_str(r#"{"event":"traces","traces":[]}"#).unwrap();
        assert_eq!(bare, LiveEvent::Traces { traces: Vec::new(), removed: Vec::new(), resync: false });
    }

    #[test]
    fn actions_and_steps_keep_their_wire_shape() {
        let action: Action = serde_json::from_str(r#"{"action":"deny","id":"a1","reason":"not now"}"#).unwrap();
        assert_eq!(action, Action::Deny { id: "a1".into(), reason: Some("not now".into()) });
        // Said from nowhere in particular, as a board before D102 says it; or from a place.
        let said: Action = serde_json::from_str(r#"{"action":"say","text":"hi"}"#).unwrap();
        assert_eq!(
            said,
            Action::Say { text: "hi".into(), reply_to: None, device: None, folder: None, attachments: Vec::new() }
        );
        let placed = Action::Say {
            text: "hi".into(),
            reply_to: Some("c-question".into()),
            device: Some("laptop".into()),
            folder: Some("~/site".into()),
            attachments: Vec::new(),
        };
        let wire = serde_json::to_value(&placed).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({ "action": "say", "text": "hi", "device": "laptop", "folder": "~/site", "replyTo": "c-question" })
        );
        let step = Step::Retrying { since: "t".into(), attempt: 1, max_attempts: 3, delay_ms: 2000, error: "e".into() };
        assert_eq!(
            serde_json::to_value(&step).unwrap(),
            serde_json::json!({ "kind": "retrying", "since": "t", "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "error": "e" })
        );
    }

    #[test]
    fn interrupting_a_tool_and_the_new_fields_keep_their_wire_shape() {
        let action: Action = serde_json::from_str(r#"{"action":"interruptTool","process":"p1"}"#).unwrap();
        assert_eq!(action, Action::InterruptTool { process: "p1".into() });
        assert_eq!(
            serde_json::to_value(&action).unwrap(),
            serde_json::json!({ "action": "interruptTool", "process": "p1" })
        );
        // What a board before D107 sent reads with the new fields empty.
        let tool: ToolLive = serde_json::from_str(r#"{"callId":"c","name":"bash","status":"running"}"#).unwrap();
        assert_eq!(tool.output_tail, "");
        let turn: ChatTurn = serde_json::from_str(r#"{"turnId":"t","tokens":9}"#).unwrap();
        assert_eq!((turn.tokens, turn.trace_id, turn.duration_ms), (9, None, 0));
    }

    /// Decision D148: a tag kept in a log from before a variant had it, or written by a version
    /// after this one, reads as the catch-all and never fails the record it is in; a set the
    /// board works out itself has no catch-all, and a tag it has not names nothing.
    #[test]
    fn a_tag_no_variant_has_reads_as_the_catch_all() {
        assert_eq!(read_tag::<ActivationPriority>("P2 Idle"), ActivationPriority::P2);
        assert_eq!(read_tag::<ActivationPriority>("P9 Later"), ActivationPriority::Other);
        assert_eq!(read_tag::<ActivationKind>("idle"), ActivationKind::Idle);
        assert_eq!(read_tag::<ActivationKind>("taskDelivered"), ActivationKind::Other);
        assert_eq!(read_tag::<ActivationState>("stopped"), ActivationState::Stopped);
        assert_eq!(read_tag::<ActivationState>("created"), ActivationState::Other);
        assert_eq!(read_tag::<TurnOrigin>("chatLookup"), TurnOrigin::ChatLookup);
        assert_eq!(read_tag::<TurnOrigin>(""), TurnOrigin::Other);
        assert_eq!(read_tag::<RunEnd>("continuing"), RunEnd::Continuing);
        assert_eq!(read_tag::<RunEnd>(""), RunEnd::Other);
        // In a whole record too, and what was caught goes out under one tag.
        let row: ActivationRow =
            serde_json::from_str(r#"{"id":"a-1","priority":"P1 Event","kind":"taskDelivered","state":"created"}"#)
                .unwrap();
        assert_eq!(
            (row.priority, row.kind, row.state),
            (ActivationPriority::P1, ActivationKind::Other, ActivationState::Other)
        );
        let wire = serde_json::to_value(&row).unwrap();
        assert_eq!(
            (&wire["priority"], &wire["kind"], &wire["state"]),
            (&json!("P1 Event"), &json!("other"), &json!("other"))
        );
        assert_eq!(serde_json::to_value(ActivationPriority::Other).unwrap(), "other");
        let turn: ChatTurn = serde_json::from_str(r#"{"turnId":"t","origin":"somethingNew"}"#).unwrap();
        assert_eq!(turn.origin, TurnOrigin::Other);

        assert_eq!(known_tag::<TraceOrigin>("dmn"), Some(TraceOrigin::Dmn));
        assert_eq!(known_tag::<TraceOrigin>("autonomous"), None);
        assert_eq!(known_tag::<TaskStanding>("interrupted"), Some(TaskStanding::Interrupted));
        assert_eq!(known_tag::<TaskStanding>("Interrupted"), None);
        assert_eq!(known_tag::<TraceStatus>("ok"), Some(TraceStatus::Ok));
        assert!(serde_json::from_str::<TraceStatus>(r#""settled""#).is_err(), "a closed set catches nothing");
    }

    /// A flight's step follows the pieces that arrive: the first of its thinking or of its reply
    /// begins the step, the ones after leave when it began alone, and a piece taken already
    /// changes nothing. The page keeps the same rule (`lib/flight.ts`).
    #[test]
    fn a_piece_of_a_flight_moves_its_step() {
        let tool = Step::Tool { since: "t0".into(), name: "bash".into(), summary: "make".into() };
        let mut live = PlaneLive { step: tool, ..Default::default() };
        assert!(live.take_delta(1, true, "Hm", "t1"));
        assert!(live.take_delta(2, true, "m", "t2"));
        assert_eq!(live.step, Step::Thinking { since: "t1".into() });
        assert_eq!((live.thinking.as_str(), live.thinking_now, live.text.as_str()), ("Hmm", true, ""));
        assert!(live.take_delta(3, false, "On ", "t3"));
        assert!(live.take_delta(4, false, "it.", "t4"));
        assert_eq!(live.step, Step::Writing { since: "t3".into() });
        assert_eq!((live.text.as_str(), live.tail.as_str(), live.thinking_now), ("On it.", "On it.", false));
        assert!(!live.take_delta(4, false, "it.", "t5"), "a piece already taken");
        assert_eq!((live.text.as_str(), live.seq), ("On it.", 4));
        assert!(live.take_delta(5, false, &"é".repeat(TAIL_CHARS + 20), "t6"));
        assert_eq!(live.tail.chars().count(), TAIL_CHARS, "the tail keeps the last of the reply");
        // A flight sent only to say it is there holds its step and nothing of its words.
        let brief = live.in_brief();
        assert_eq!(
            (brief.step, brief.brief, brief.text.as_str(), brief.tail.as_str()),
            (live.step.clone(), true, "", "")
        );
        assert_eq!(
            serde_json::to_value(Step::Writing { since: "t".into() }).unwrap(),
            json!({ "kind": "writing", "since": "t" })
        );
    }

    #[test]
    fn an_output_tail_keeps_the_last_lines_within_its_bytes() {
        let text: String = (1..=40).map(|n| format!("line {n}\n")).collect();
        let tail = output_tail(&text);
        assert_eq!(tail.lines().count(), OUTPUT_TAIL_LINES);
        assert!(tail.starts_with("line 17") && tail.ends_with("line 40"));
        let wide = "é".repeat(OUTPUT_TAIL_BYTES);
        let cut = output_tail(&wide);
        assert!(cut.len() <= OUTPUT_TAIL_BYTES && cut.chars().all(|c| c == 'é'));
    }

    #[test]
    fn a_cache_hit_counts_reads_over_every_prompt_token() {
        let usage = Usage { input_tokens: 25, cache_read_tokens: 75, ..Default::default() };
        assert_eq!(usage.cache_hit_pct(), Some(75.0));
        let written = Usage { cache_write_tokens: 100, ..usage };
        assert_eq!(written.cache_hit_pct(), Some(37.5), "tokens written to the cache were not read from it");
        assert_eq!(Usage::default().cache_hit_pct(), None);
    }
}

#[cfg(test)]
mod contract;
