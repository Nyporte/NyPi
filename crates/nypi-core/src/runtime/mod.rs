//! The runtime every front end drives: agent + session persistence + compaction + Inspector,
//! publishing what happens as pulses (docs/architecture.md §4.1).
//!
//! How one is put together is `assembly` (the harness every runtime stands on, then NyPi's own
//! model or an ACP agent fitted on it); what its model is told each turn is `preparation`;
//! compaction is `compactor`; a prompt becomes a run in `run`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, anyhow, bail};
use async_trait::async_trait;
use nypi_agent::{Agent, AgentConfig, AgentEvent, AgentHandle, Block, ExecutionMode, ToolHooks, ToolOutput};
use nypi_ai::auth::resolve_model_key;
use nypi_ai::{
    ContentBlock, Message, Model, ModelRegistry, StopReason, StreamFn, ThinkingLevel, ToolCall, ToolResultMessage,
    default_stream_fn, text_of,
};
use serde::Serialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::compaction;
use crate::config::{Paths, Settings, expand_home};
use crate::inspector::{Alert, AlertLevel, Approval, Inspector, call_summary};
use crate::ledger::{self, Ledger, LedgerEvent, RESTART_LIMIT, TaskId, TaskRecord, TaskState};
use crate::mcp::{McpClient, McpPrompt, parse_prompt_arguments};
use crate::prompt::{PromptInputs, load_context_files};
use crate::pulse::{Delivery, PulseBus, PulseId, PulsePayload, PulseSource};
use crate::retry::{Next, RetryNotice, RetryState};
use crate::session::SessionStore;
use crate::skills::{Skill, default_skill_dirs, load_skills};
use crate::status::{self, RunStatus};
use crate::tools::command::create_command_tools;
use crate::tools::create_tools;

mod assembly;
mod compactor;
mod controls;
mod mcp;
mod preparation;
mod run;
mod sessions;
mod tasks;

pub use assembly::Engine;
use assembly::{folder_fingerprint, resolve_model_scope};
use compactor::report_retry;
use preparation::{TurnPreparation, TurnSettings};

/// Whether the hub these runtimes work for is handing over to another machine (decision D95),
/// shared by the hub with every runtime it makes (decision D128). While it is, a run stopped
/// there stays running in the ledger: the hub that takes over finds it interrupted and resumes
/// it, as after a restart (decision D22), instead of seeing a task the user stopped.
#[derive(Clone, Debug, Default)]
pub struct HandingOver(Arc<std::sync::atomic::AtomicBool>);

impl HandingOver {
    pub fn set(&self, on: bool) {
        self.0.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_on(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Events delivered to front ends.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RuntimeEvent {
    Agent {
        event: AgentEvent,
    },
    Alert {
        alert: Alert,
    },
    CompactionStart {
        reason: String,
    },
    CompactionEnd {
        tokens_before: u64,
        error: Option<String>,
    },
    /// A retry of a failed reply or compaction summary (Pi's `auto_retry_*` and
    /// `summarization_retry_*` events).
    Retry {
        notice: RetryNotice,
    },
}

pub type RuntimeSink = mpsc::UnboundedSender<RuntimeEvent>;

/// Which session to open.
#[derive(Clone, Debug, Default)]
pub enum SessionMode {
    #[default]
    New,
    /// Most recent session for the working directory, or a new one.
    Continue,
    Open(PathBuf),
    /// Never written to disk.
    Ephemeral,
    /// The hub's one conversation, kept in `sessions/primary` (decision D79).
    Primary,
}

#[derive(Clone, Default)]
pub struct RuntimeOptions {
    pub cwd: PathBuf,
    pub paths: Option<Paths>,
    pub model: Option<String>,
    pub thinking: Option<ThinkingLevel>,
    /// Model patterns to cycle through, replacing `enabledModels` (Pi's `--models`).
    pub models: Option<Vec<String>>,
    pub tools: Option<Vec<String>>,
    pub session: SessionMode,
    /// Replaces the network stream function (tests).
    pub stream_fn: Option<StreamFn>,
    /// Extra model registered before resolution (tests, ad-hoc endpoints).
    pub extra_model: Option<Model>,
    /// Run as another agent: its name selects its own self-prompt layer (a native specialist).
    pub agent_name: Option<String>,
    /// Instructions appended to the situational prompt layer (a specialist's profile).
    pub append_prompt: Option<String>,
    /// The task this runtime's tasks belong to (work delegated by another agent).
    pub parent_task: Option<TaskId>,
    /// No `delegate` tool, even when specialists exist (a specialist's own runtime).
    pub no_delegation: bool,
    /// Tell the agent what else it is working on (a conversation of the hub, decision D79).
    pub active_tasks: bool,
    /// The hub's devices (decision D79). With them the runtime's place is routed: it works at
    /// the focus set for each run, its device tools take a `device`, and `on_device` reaches
    /// what only some device offers.
    pub devices: Option<Arc<dyn crate::place::DeviceLookup>>,
    /// The hub's pulse bus, as a handle scoped to this runtime's thread (`PulseBus::scoped`).
    /// Without one the runtime has a bus of its own, scoped to its working directory.
    pub pulses: Option<PulseBus>,
    /// The thread's place, when it is on another device (docs/devices.md): its file and shell
    /// tools are the ones that device's node declares, and `cwd` is only where the hub keeps
    /// this conversation. Without one the place is this computer, at `cwd`.
    pub place: Option<crate::place::Remote>,
    /// The model settings as the files say now, shared with the runtime this one was made
    /// beside (decision D106); a runtime of its own without one.
    pub live_settings: Option<Arc<crate::live_settings::LiveSettings>>,
    /// The hub's flag for a move under way, when a hub made this runtime.
    pub handing_over: Option<HandingOver>,
    /// How a task's ACP agent is reached (decision D109): starting its program when None, a
    /// connection in memory in the tests.
    pub acp: Option<crate::acp::AcpConnector>,
    /// How this computer's node starts coding harnesses (decision D110): this machine's own
    /// settings when None (`LocalHarnessHost`), a harness played in memory in the tests.
    pub harness_host: Option<Arc<dyn nypi_node::HarnessHost>>,
    /// What the runtime's turns run on (decision D124): NyPi's own model, or an ACP agent,
    /// whose runtime is fitted only with what the task's fabric offers.
    pub engine: Engine,
    /// The model catalog of the runtime this one is made beside (`beside`), read instead of
    /// loading one; loaded from the built-in catalog and `models.json` when None.
    pub registry: Option<ModelRegistry>,
}

/// How a prompt ended, for front ends that report status.
#[derive(Clone, Debug)]
pub struct RunOutcome {
    pub new_messages: Vec<Message>,
    pub final_stop: Option<StopReason>,
    pub error: Option<String>,
    /// Always present: stated by the agent, or derived by the harness (principle B6).
    pub status: RunStatus,
    /// The reply to show as the run's answer, including a status reply given after a nudge.
    pub answer: String,
    /// The user-message pulse that started the run; `nypi trace <id>` shows everything it caused.
    pub pulse: PulseId,
    /// The run's task in the ledger.
    pub task: Option<TaskId>,
    /// Schedules set during a run that ended `Continuing`: its way back (decision D59).
    pub wake: Vec<String>,
    /// What the answer cites, checked against the session's tool results (principle A4).
    pub citations: crate::citations::Citations,
}

/// Closes a runtime's thread on the pulse bus when the runtime is dropped, so the modules that
/// listen there (thinking, recall on drafts, chat) stop instead of waiting on a bus that other
/// threads keep alive.
struct ThreadEnd(PulseBus);

impl Drop for ThreadEnd {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// What a front end asks the runtime to run: a new prompt, or an interrupted task to resume.
#[derive(Clone, Debug)]
pub enum Job {
    Prompt(String),
    Resume(TaskId),
    /// A prompt that did not come from the user (a timer, a condition, a goal review, the DMN):
    /// its pulse names where it came from, so it is never mistaken for the user's own words.
    Sourced {
        text: String,
        source: PulseSource,
        /// The pulse that led to it (a timer firing in the hub), for the causal chain.
        cause: Option<PulseId>,
    },
}

/// How often a running task tells the ledger its process is alive, whatever the run is doing
/// (streaming, a long tool, waiting for approval). The watchdog treats silence as a hang.
pub const HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Pi's session statistics, for front ends (RPC `get_session_stats`).
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    /// None for a session never written to disk.
    pub session_file: Option<PathBuf>,
    pub session_id: String,
    pub user_messages: usize,
    pub assistant_messages: usize,
    pub tool_calls: usize,
    pub tool_results: usize,
    pub total_messages: usize,
    pub tokens: TokenTotals,
    pub cost: f64,
    pub context_usage: Option<ContextUsage>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenTotals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total: u64,
}

/// How full the context window is; `tokens` and `percent` are unknown right after a compaction.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub tokens: Option<u64>,
    pub context_window: u64,
    pub percent: Option<f64>,
}

/// A final reply that context recovery handles: compacting, then continuing the run once.
struct Recovery {
    failed: nypi_ai::AssistantMessage,
    /// An overflow, rather than a reply cut off by the length limit.
    overflow: bool,
}

/// The module name on pulses the runtime publishes about its runs.
pub const RUNTIME_MODULE: &str = "runtime";

/// Mid-run input from the user. It is published as a pulse before it reaches the agent, so the
/// audit log and other modules see it (principle A5).
#[derive(Clone)]
pub struct InputHandle {
    handle: AgentHandle,
    bus: PulseBus,
    channel: String,
}

impl InputHandle {
    /// The front end its messages are published as coming from.
    pub fn channel(&self) -> &str {
        &self.channel
    }

    pub fn steer(&self, message: Message) {
        self.publish(Delivery::Steer, &message);
        self.handle.steer(message);
    }

    pub fn follow_up(&self, message: Message) {
        self.publish(Delivery::FollowUp, &message);
        self.handle.follow_up(message);
    }

    fn publish(&self, delivery: Delivery, message: &Message) {
        self.bus.publish(
            PulseSource::user(&self.channel),
            None,
            PulsePayload::UserMessage { delivery, text: message_text(message) },
        );
    }
}

pub struct Runtime {
    pub paths: Paths,
    pub settings: Settings,
    pub cwd: PathBuf,
    pub registry: ModelRegistry,
    pub skills: Vec<Skill>,
    pub agent: Agent,
    session: Arc<Mutex<SessionStore>>,
    inspector: Arc<Inspector>,
    alerts: Option<mpsc::UnboundedReceiver<Alert>>,
    tool_names: Vec<String>,
    /// Connected MCP servers and the agent tool names each one provides.
    mcp: Vec<(Arc<McpClient>, Vec<String>)>,
    mcp_prompts: Vec<McpPrompt>,
    bus: PulseBus,
    /// Ends this runtime's thread on the bus when the runtime goes.
    #[allow(dead_code)]
    thread_end: ThreadEnd,
    /// Delegations that outlive the run that started them (decision D67, part 4).
    delegations: Arc<crate::delegate::Background>,
    /// Where this thread's device tools run: a node, and this folder on it.
    place: Arc<crate::place::Place>,
    /// The device read tools the worker was not given, which chat reads with (decision D84).
    quiet_reads: Vec<Arc<dyn nypi_agent::Tool>>,
    /// The device the place is on, when it is not this computer.
    device: Option<String>,
    /// The vault workspace of the task this runtime is on (relative to the vault): its brief
    /// and findings are pinned into the prompt on every turn (decision D78).
    workspace: Arc<Mutex<Option<String>>>,
    /// The goal the task serves and the activation that started it (decision D85): the goal's
    /// project plan is pinned above the workspace.
    campaign: Arc<Mutex<(Option<String>, Option<String>)>>,
    /// The causal trace the next task is of (decision D121), recorded with its campaign.
    trace: Mutex<Option<String>>,
    /// What the folder of a run on another device says about itself, read there when the run began.
    place_context: Arc<Mutex<Option<nypi_node::proto::PlaceContext>>>,
    /// What this runtime was made from, so a task run beside it can be made alike (`beside`).
    made_from: RuntimeOptions,
    /// The id the next task is recorded under, when whoever starts it has already named it.
    next_task: Option<TaskId>,
    /// The next task's name in lists, when whoever starts it gave one (decision D116).
    next_title: Option<String>,
    /// What the running task was asked to do, turns of it so far, and whether its context was
    /// compacted since the last turn: what the observer of its course goes by.
    goal: Arc<Mutex<String>>,
    turns: Arc<std::sync::atomic::AtomicU32>,
    compacted: Arc<std::sync::atomic::AtomicBool>,
    observing: bool,
    /// Front end named on user pulses.
    channel: String,
    ledger: Arc<Ledger>,
    /// The task being run, shared with the ledger's tool hooks.
    task: Arc<Mutex<Option<TaskId>>>,
    /// Who owns this runtime's tasks in the ledger (the agent, or "worker" behind chat).
    owner: String,
    parent_task: Option<TaskId>,
    /// The prompt carries what the agent's other conversations are doing.
    active_tasks: bool,
    /// Specialists the `delegate` tool can reach; listed in the system prompt.
    specialists: Vec<crate::specialist::Specialist>,
    /// Lucia's vault of notes, when the runtime offers it.
    vault: Option<Arc<nypi_vault::store::VaultStore>>,
    /// The `delegate` tool's roster, when it has one: reloaded with the folder's profiles.
    roster: Option<Arc<std::sync::RwLock<Vec<crate::specialist::Specialist>>>>,
    /// The `delegate` tool, offered while the roster has someone in it.
    delegate_tool: Option<Arc<dyn nypi_agent::Tool>>,
    /// The skills and specialists of a device's folder added for the current run (decision
    /// D83), by name: taken out again before the next run's are added.
    remote_added: (Vec<String>, Vec<String>),
    /// The hub's own per-run settings while a trusted device folder's replace them (decision
    /// D91): put back before the next run's place is applied.
    place_base: Option<PlaceBase>,
    /// How the next task's run sets its thinking level (decision D113), and the level it found,
    /// put back when the run settles.
    run_thinking: Option<RunThinking>,
    thinking_before_run: Option<ThinkingLevel>,
    /// What the folder's own configuration looked like when last loaded (`refresh_folder`).
    folder_seen: Vec<(PathBuf, Option<std::time::SystemTime>)>,
    live_settings: Arc<crate::live_settings::LiveSettings>,
    /// What of `live_settings` this runtime has taken (decision D106).
    live_cursor: crate::live_settings::LiveCursor,
    /// The hub's flag for a move under way: a run stopped while it is on stays running.
    handing_over: HandingOver,
    /// The session's tool result references.
    citations: Arc<Mutex<crate::citations::CitationIndex>>,
    /// Reflections running in the background; each yields a summary when it saved something.
    reflections: Vec<tokio::task::JoinHandle<Option<String>>>,
    /// Attaches relevant memories to prompts; present when the memory tool is on.
    valve: Option<crate::valve::MemoryValve>,
    /// Learns the user portrait from what they say; the agent the user talks to only.
    portrait: Option<Arc<crate::portrait::PortraitKeeper>>,
    /// The system prompt by section, as last built.
    prompt_parts: crate::prompt::PromptParts,
    /// Retries of the reply that keeps failing (crate::retry).
    retry: RetryState,
    /// The current run's settings for the turn hook (`TurnPreparation`).
    turn_run: Arc<Mutex<Option<TurnSettings>>>,
    /// Set when the run was stopped for making no progress (`stuckMinutes`): how long it was quiet.
    stuck: Arc<Mutex<Option<std::time::Duration>>>,
    /// The link to the board service, which reports this runtime while a board runs (D56).
    board: Option<Arc<crate::board_link::BoardLink>>,
    /// What its turns run on (decision D124).
    engine: Engine,
}

impl Runtime {
    pub fn handle(&self) -> AgentHandle {
        self.agent.handle()
    }

    pub fn model(&self) -> &Model {
        &self.agent.config.model
    }

    pub fn session_path(&self) -> PathBuf {
        self.session.lock().unwrap().path.clone()
    }

    pub fn session_id(&self) -> String {
        self.session.lock().unwrap().header.id.clone()
    }

    pub fn has_api_key(&self) -> bool {
        self.agent.config.api_key.is_some()
    }

    /// Alerts raised by the Inspector. Taken once by the front end.
    pub fn take_alerts(&mut self) -> Option<mpsc::UnboundedReceiver<Alert>> {
        self.alerts.take()
    }

    /// Put back an alert receiver taken with `take_alerts`.
    pub fn restore_alerts(&mut self, alerts: mpsc::UnboundedReceiver<Alert>) {
        self.alerts = Some(alerts);
    }

    /// Route approval requests to the caller. Front ends that can ask the user call this once;
    /// without it, calls that need approval are denied.
    pub fn enable_approvals(&self) -> mpsc::UnboundedReceiver<Approval> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.inspector.set_approver(tx);
        rx
    }

    pub fn inspector(&self) -> Arc<Inspector> {
        self.inspector.clone()
    }

    /// The pulse bus; subscribe to follow runs, tools, and alerts.
    /// This runtime is a conversation, and whoever holds it brings a background specialist's
    /// report back to it (a `reported` pulse on its bus): `delegate` may return at once.
    /// Returns the count of delegations started and not reported yet.
    pub fn allow_background_delegation(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        self.delegations.allow();
        self.delegations.pending()
    }

    /// The device this thread's place is on, when it is not this computer.
    pub fn device(&self) -> Option<&str> {
        self.device.as_deref()
    }

    /// The folder on another device this thread works at, when its place is not this computer.
    pub fn remote(&self) -> Option<crate::place::DeviceFolder> {
        if let Some(focus) = self.place.focus() {
            return focus.remote();
        }
        let device = self.device.clone()?;
        Some(crate::place::DeviceFolder { device, folder: self.place.folder().to_string() })
    }

    /// Work at `focus` from the next run on: where the owner was when they asked, or what a
    /// brief names (decision D79). None, or a runtime that was not given the hub's devices,
    /// works at its own place.
    pub fn set_focus(&self, focus: Option<crate::place::Focus>) {
        self.place.set_focus(focus);
    }

    /// Where the next run works, when that is not the runtime's own place.
    pub fn focus(&self) -> Option<crate::place::Focus> {
        self.place.focus()
    }

    /// The folder on this computer the run works in: the focus when it is here, else the
    /// runtime's own (for a focus on another device, where the hub keeps the conversation).
    pub fn working_folder(&self) -> PathBuf {
        match self.place.focus() {
            Some(crate::place::Focus { device: None, folder }) => PathBuf::from(folder),
            _ => self.cwd.clone(),
        }
    }

    /// Put the runtime on a task's workspace in the vault (None takes it off): `brief.md` and
    /// `findings.md` there are shown to the agent on every turn, whatever was compacted away.
    pub fn set_workspace(&self, workspace: Option<String>) {
        *self.workspace.lock().unwrap() = workspace;
    }

    /// Put the runtime's next task on a goal and an activation (None, None takes it off).
    pub fn set_campaign(&self, goal: Option<String>, activation: Option<String>) {
        *self.campaign.lock().unwrap() = (goal, activation);
    }

    /// The goal and activation the runtime's task is on.
    pub fn campaign(&self) -> (Option<String>, Option<String>) {
        self.campaign.lock().unwrap().clone()
    }

    /// Put the runtime's next task in a causal trace (decision D121); None leaves it to begin
    /// one of its own.
    pub fn set_trace(&self, trace: Option<String>) {
        *self.trace.lock().unwrap() = trace;
    }

    pub fn trace(&self) -> Option<String> {
        self.trace.lock().unwrap().clone()
    }

    pub fn workspace(&self) -> Option<String> {
        self.workspace.lock().unwrap().clone()
    }

    /// The options for a runtime that works beside this one on a task of its own (decision
    /// D78): the same home, folder, place, model, and tools, a new session, and a thread of its
    /// own, named `thread`, on the same pulse bus.
    pub fn beside(&self, thread: &str) -> RuntimeOptions {
        RuntimeOptions {
            session: SessionMode::New,
            model: Some(self.work_model_now()),
            pulses: Some(self.bus.root().scoped(thread)),
            parent_task: None,
            live_settings: Some(self.live_settings.clone()),
            handing_over: Some(self.handing_over.clone()),
            engine: Engine::Model,
            registry: Some(self.registry.clone()),
            ..self.made_from.clone()
        }
    }

    /// Share the hub's flag for a move (decision D95): set before the runtime's runs or the
    /// runtimes made beside it start, so every one of them sees the same.
    pub fn share_handover(&mut self, flag: HandingOver) {
        self.handing_over = flag;
    }

    /// Record the next task under `id`: whoever starts it has already told someone that name.
    pub fn preassign_task(&mut self, id: TaskId) {
        self.next_task = Some(id);
    }

    /// Name the next task in lists (decision D116); without one, its name is made from its text.
    pub fn preassign_title(&mut self, title: Option<String>) {
        self.next_title = title.filter(|t| !t.trim().is_empty());
    }

    /// Start the observer of this runtime's runs, once, where Thinking is on (decision D78).
    pub(super) fn ensure_observer(&mut self) {
        let thinking = &self.settings.thinking;
        if self.observing || !thinking.enabled {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        self.observing = true;
        let model = thinking
            .model
            .as_deref()
            .and_then(|reference| self.registry.find(reference).cloned())
            .unwrap_or_else(|| self.agent.config.model.clone());
        let api_key = if model == self.agent.config.model {
            self.agent.config.api_key.clone()
        } else {
            resolve_model_key(&model, &self.paths.auth())
        };
        let (goal, vault, workspace) = (self.goal.clone(), self.vault.clone(), self.workspace.clone());
        let task = Arc::new(move || {
            let view = Runtime::workspace_view(vault.as_ref(), &workspace);
            crate::thinking::ObservedTask {
                goal: goal.lock().unwrap().clone(),
                brief: view.as_ref().map(|view| view.brief.clone()),
                findings: view.map(|view| view.findings),
            }
        });
        crate::thinking::spawn_observer(
            &self.bus,
            crate::thinking::ObserverOptions {
                settings: thinking.clone(),
                model,
                stream_fn: self.agent.config.stream_fn.clone(),
                api_key,
                pick: Some(crate::live_settings::picker(
                    self.live_settings.clone(),
                    self.registry.clone(),
                    crate::live_settings::SlotId::Observer,
                )),
                retry: self.settings.retry.clone(),
                inspector: self.inspector.clone(),
                agent: self.agent.handle(),
                task,
                prompts: crate::prompt_book::PromptBook::new(&self.paths),
            },
        );
    }

    /// Lucia's vault of notes, when this runtime offers it.
    /// The process's link to the board, on this runtime's channel: the planes in front of it
    /// report what they are doing through it (decision D88).
    pub fn board_link(&self) -> Option<Arc<crate::board_link::BoardLink>> {
        self.board.clone()
    }

    pub fn vault(&self) -> Option<&Arc<nypi_vault::store::VaultStore>> {
        self.vault.as_ref()
    }

    /// The place this thread's device tools run at.
    pub fn place(&self) -> &Arc<crate::place::Place> {
        &self.place
    }

    /// The device read tools (`read`, `grep`, `find`, `ls`) as the agent calls them, through
    /// the place, whether or not the worker was given them: what chat reads with (D84).
    pub fn device_read_tools(&self) -> Vec<Arc<dyn nypi_agent::Tool>> {
        self.agent
            .config
            .tools
            .iter()
            .chain(&self.quiet_reads)
            .filter(|tool| crate::introspect::DEVICE_READS.contains(&tool.definition().name.as_str()))
            .cloned()
            .collect()
    }

    pub fn pulses(&self) -> &PulseBus {
        &self.bus
    }

    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// Name the front end on user pulses (cli, print, telegram, rpc).
    /// Name where the runs that follow come from (a fired schedule's `timer`), for the ledger
    /// and their pulses, without renaming this conversation on the board: it is the same
    /// conversation, and a name that changed for one run would relabel it mid-flight.
    pub fn set_origin(&mut self, origin: impl Into<String>) {
        self.channel = origin.into();
    }

    pub fn set_channel(&mut self, channel: impl Into<String>) {
        self.channel = channel.into();
        if let Some(board) = &self.board {
            board.front_end(self.input());
        }
    }

    /// Steering and follow-ups for the current run, published as user pulses.
    pub fn input(&self) -> InputHandle {
        InputHandle { handle: self.agent.handle(), bus: self.bus.clone(), channel: self.channel.clone() }
    }

    /// Rebuild the system prompt (re-reads self prompt, context files, and skills index).
    /// Pick up what changed in this folder's configuration since it was loaded: a trust answer
    /// given after the conversation opened, skills or specialist profiles added or removed.
    /// Skills and the roster apply at once; settings that made the tools and the approval
    /// policy apply when the conversation opens again, and the user is told so.
    /// What a trusted folder on another device offers, for the run working there (decision
    /// D83): its skills, read at the device, and its native specialists, which work through
    /// this runtime's tools at that folder. What the last run added is taken out first, and an
    /// external specialist's command is never run here. One of this machine's own of the same
    /// name keeps its place.
    pub(super) fn apply_place_context(&mut self) {
        if let Some(base) = self.place_base.take() {
            self.agent.config.thinking = base.thinking;
            self.settings.compaction = base.compaction;
            self.settings.retry = base.retry;
        }
        self.inspector.set_added_approval_tools(&[]);
        let (skills, specialists) = std::mem::take(&mut self.remote_added);
        self.skills.retain(|skill| !skills.contains(&skill.name));
        self.specialists.retain(|specialist| !specialists.contains(&specialist.name));
        let context = self.place_context.lock().unwrap().clone();
        let device = self.place.focus().and_then(|focus| focus.device);
        if let (Some(context), Some(device)) = (context, device) {
            if let Some(trusted) = &context.trusted_settings {
                self.apply_trusted_settings(trusted);
            }
            for note in context.skills {
                if !self.skills.iter().any(|skill| skill.name == note.name) && !note.path.is_empty() {
                    self.remote_added.0.push(note.name.clone());
                    self.skills.push(crate::skills::Skill {
                        name: note.name,
                        description: format!("{} (on {device})", note.description),
                        file_path: PathBuf::from(note.path),
                        disable_model_invocation: false,
                    });
                }
            }
            let plain = |text: &str| -> String {
                text.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect()
            };
            for note in context.specialist_profiles.into_iter().filter(|note| note.kind == "native") {
                let name = plain(&note.name);
                if name.is_empty() || self.specialists.iter().any(|specialist| specialist.name == name) {
                    continue;
                }
                // Its experience log is kept here, beside the device's other places.
                let dir = self.paths.home.join("places").join(plain(&device)).join("specialists").join(&name);
                if std::fs::create_dir_all(&dir).is_err() {
                    continue;
                }
                self.remote_added.1.push(name.clone());
                self.specialists.push(crate::specialist::Specialist {
                    name,
                    dir,
                    profile: crate::specialist::Profile {
                        description: format!("{} (from {device})", note.description),
                        model: note.model,
                        thinking: note.thinking,
                        tools: note.tools,
                        ..Default::default()
                    },
                    instructions: note.instructions,
                });
            }
        }
        if let Some(roster) = &self.roster {
            *roster.write().unwrap() = self.specialists.clone();
        }
        // `delegate` is offered while there is someone to delegate to.
        let wanted = !self.specialists.is_empty() && self.delegate_tool.is_some();
        let offered = self.agent.config.tools.iter().any(|tool| tool.definition().name == "delegate");
        match (wanted, offered) {
            (true, false) => {
                self.agent.config.tools.extend(self.delegate_tool.clone());
                self.tool_names.push("delegate".into());
            }
            (false, true) => {
                self.agent.config.tools.retain(|tool| tool.definition().name != "delegate");
                self.tool_names.retain(|name| name != "delegate");
            }
            _ => {}
        }
    }

    /// How the next task's run sets its thinking level; None leaves it to the settings.
    pub fn set_run_thinking(&mut self, thinking: Option<RunThinking>) {
        self.run_thinking = thinking;
    }

    /// Take the run's thinking level from `run_thinking`, after the place and the settings have
    /// set theirs, remembering what it was.
    pub(super) fn apply_run_thinking(&mut self) {
        let Some(thinking) = self.run_thinking else { return };
        let before = self.agent.config.thinking;
        let model = &self.agent.config.model;
        self.agent.config.thinking = match thinking {
            RunThinking::Set(level) => model.clamp_thinking(level),
            RunThinking::AtMost(level) => before.min(model.clamp_thinking(level)),
        };
        self.thinking_before_run = Some(before);
    }

    /// Put back the thinking level `apply_run_thinking` replaced.
    pub(super) fn restore_run_thinking(&mut self) {
        if let Some(before) = self.thinking_before_run.take() {
            self.agent.config.thinking = before;
        }
    }

    /// The thinking level the next request is made at.
    pub fn thinking(&self) -> ThinkingLevel {
        self.agent.config.thinking
    }

    /// A trusted device folder's settings, for the runs working there (decision D91). Only what
    /// shapes a run and cannot weaken the hub is taken: the thinking level (within what the
    /// model supports), compaction, retries, and tools to ask approval for, added to the hub's.
    /// The approval mode, env files, MCP servers, the sandbox, channels, the hub, the board,
    /// and command tools are the hub's own and are never read from a device.
    fn apply_trusted_settings(&mut self, trusted: &serde_json::Value) {
        self.place_base = Some(PlaceBase {
            thinking: self.agent.config.thinking,
            compaction: self.settings.compaction.clone(),
            retry: self.settings.retry.clone(),
        });
        if let Some(level) = trusted["defaultThinking"].as_str().and_then(ThinkingLevel::parse) {
            self.agent.config.thinking = self.agent.config.model.clamp_thinking(level);
        }
        let number = |section: &str, key: &str| trusted[section][key].as_u64();
        let flag = |section: &str| trusted[section]["enabled"].as_bool();
        let compaction = &mut self.settings.compaction;
        compaction.enabled = flag("compaction").unwrap_or(compaction.enabled);
        compaction.reserve_tokens = number("compaction", "reserveTokens").unwrap_or(compaction.reserve_tokens);
        compaction.keep_recent_tokens =
            number("compaction", "keepRecentTokens").unwrap_or(compaction.keep_recent_tokens);
        let retry = &mut self.settings.retry;
        retry.enabled = flag("retry").unwrap_or(retry.enabled);
        retry.max_retries = number("retry", "maxRetries").map_or(retry.max_retries, |n| n.min(u32::MAX as u64) as u32);
        retry.base_delay_ms = number("retry", "baseDelayMs").unwrap_or(retry.base_delay_ms);
        retry.max_agent_delay_ms = number("retry", "maxAgentDelayMs").unwrap_or(retry.max_agent_delay_ms);
        let tools: Vec<String> = trusted["approval"]["tools"]
            .as_array()
            .map(|tools| tools.iter().filter_map(|tool| tool.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        self.inspector.set_added_approval_tools(&tools);
    }

    /// The model settings as the files say now (decision D106).
    pub fn live_settings(&self) -> Arc<crate::live_settings::LiveSettings> {
        self.live_settings.clone()
    }

    /// The model a task started now works on: the one the settings chose since this runtime
    /// started, else this runtime's own.
    pub fn work_model_now(&self) -> String {
        match self.live_settings.model("defaultModel") {
            Some(Some(reference)) if self.registry.find(&reference).is_some() => reference,
            _ => self.model().reference(),
        }
    }

    /// Take what the settings files changed since this runtime last looked (decision D106): the
    /// work model and thinking level for its next run, and the models of the passes it starts.
    /// A specialist's runtime and delegated work keep the model they were given.
    pub fn refresh_live(&mut self, sink: &RuntimeSink) {
        if self.made_from.agent_name.is_some() || self.made_from.parent_task.is_some() {
            return;
        }
        use crate::live_settings::SlotId;
        let live = self.live_settings.clone();
        // Every slot's model and level, so what this runtime starts (the passes, the observer,
        // a chat or Principal it makes) sees what the files say; the work model also moves the
        // runtime itself.
        for slot in SlotId::ALL.into_iter().filter(|slot| *slot != SlotId::Work) {
            if let Some(model) = self.live_cursor.model(&live, slot.key()) {
                *crate::live_settings::model_setting(&mut self.settings, slot) = model;
            }
            if let Some(key) = slot.slot().thinking
                && self.live_cursor.thinking(&live, key).is_some()
                && let Some(text) = live.changed(key).and_then(|value| value.as_str().map(str::to_string))
            {
                crate::live_settings::set_thinking_setting(&mut self.settings, slot, text);
            }
        }
        if let Some(Some(reference)) = self.live_cursor.model(&live, SlotId::Work.key()) {
            self.settings.default_model = Some(reference.clone());
            if reference != self.model().reference()
                && let Err(error) = self.set_model(&reference)
            {
                self.raise(
                    sink,
                    Alert::new(
                        AlertLevel::Warning,
                        format!("defaultModel: {error:#}; staying on {}", self.model().reference()),
                    ),
                );
            }
        }
        if let Some(level) = self.live_cursor.thinking(&live, "defaultThinking") {
            if let Some(text) = live.changed("defaultThinking").and_then(|value| value.as_str().map(str::to_string)) {
                self.settings.default_thinking = text;
            }
            let _ = self.set_thinking(level);
        }
    }

    pub(super) fn refresh_folder(&mut self, sink: &RuntimeSink) {
        if self.device.is_some() {
            return;
        }
        let seen = folder_fingerprint(&self.paths, &self.cwd);
        if seen == self.folder_seen {
            return;
        }
        self.folder_seen = seen;
        let Ok(settings) = Settings::load(&self.paths, &self.cwd) else { return };
        let extra: Vec<PathBuf> = settings.skill_paths.iter().map(|p| expand_home(p)).collect();
        let trusted = crate::trust::TrustStore::new(&self.paths).resolve(&self.cwd).is_trusted();
        let project = (settings.untrusted_project.is_empty() && trusted).then_some(self.cwd.as_path());
        self.skills = load_skills(&default_skill_dirs(&self.paths.skills(), project, &extra));
        if let Some(roster) = &self.roster {
            let (specialists, _) = crate::specialist::load_all(&self.paths, &self.cwd);
            *roster.write().unwrap() = specialists.clone();
            self.specialists = specialists;
        }
        if settings.untrusted_project != self.settings.untrusted_project {
            self.settings.untrusted_project = settings.untrusted_project;
            self.raise(
                sink,
                Alert::new(
                    AlertLevel::Notice,
                    "This folder's trust or configuration changed: its skills and specialists apply now; its \
                     settings (approvals, command tools, MCP servers) apply when this conversation opens again",
                ),
            );
        }
    }

    /// Publish an alert (the pulse is its audit record) and deliver it to the front end.
    fn raise(&self, sink: &RuntimeSink, alert: Alert) {
        raise(&self.bus, &self.inspector, sink, alert);
    }

    /// Record a front-end action (input source, command) in the audit log.
    pub fn audit(&self, source: &str, payload: serde_json::Value) {
        self.inspector.record(source, payload);
    }
}

fn message_text(message: &Message) -> String {
    match message {
        Message::System(system) => nypi_ai::transcript::render(system),
        Message::User(user) => text_of(&user.content),
        Message::Assistant(assistant) => assistant.text(),
        Message::ToolResult(result) => text_of(&result.content),
    }
}

/// Publish an alert (the pulse is its audit record) and deliver it to the front end.
fn raise(bus: &PulseBus, inspector: &Inspector, sink: &RuntimeSink, alert: Alert) {
    bus.publish(PulseSource::module(RUNTIME_MODULE), inspector.cause(), PulsePayload::Alert { alert: alert.clone() });
    let _ = sink.send(RuntimeEvent::Alert { alert });
}

fn tool_pulse(event: &AgentEvent) -> Option<PulsePayload> {
    match event {
        AgentEvent::ToolExecutionStart { call_id, tool_name, .. } => {
            Some(PulsePayload::ToolStarted { call_id: call_id.clone(), tool: tool_name.clone() })
        }
        AgentEvent::ToolExecutionEnd { call_id, tool_name, output, duration_ms } => Some(PulsePayload::ToolFinished {
            call_id: call_id.clone(),
            tool: tool_name.clone(),
            is_error: output.is_error,
            duration_ms: *duration_ms,
        }),
        _ => None,
    }
}

fn last_assistant(messages: &[Message]) -> Option<&nypi_ai::AssistantMessage> {
    messages.iter().rev().find_map(|m| match m {
        Message::Assistant(a) => Some(a),
        _ => None,
    })
}

/// The last non-empty assistant text: a run may end with an empty message after tool calls.
fn last_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::Assistant(a) if !a.text().trim().is_empty() => Some(a.text()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The hub's own values of the settings a trusted device folder may set for its runs.
/// How one task's run sets its thinking level, for that run only (decision D113).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunThinking {
    /// The level the Principal chose for the task.
    Set(ThinkingLevel),
    /// At most this level: a quick lookup whose answer goes to the user unreviewed, for which no
    /// level was chosen. A level already lower is kept.
    AtMost(ThinkingLevel),
}

struct PlaceBase {
    thinking: ThinkingLevel,
    compaction: crate::config::CompactionSettings,
    retry: nypi_ai::retry::RetryPolicy,
}
