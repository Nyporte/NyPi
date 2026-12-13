//! The runtime every front end drives: agent + session persistence + compaction + Inspector,
//! publishing what happens as pulses (docs/architecture.md §4.1).
//!
//! How one is put together is `assembly` (the harness every runtime stands on, then NyPi's own
//! model or an ACP agent fitted on it); what its model is told each turn is `preparation`;
//! compaction is `compactor`; a prompt becomes a run in `run`.
//!
//! A runtime holds what lasts from run to run. What one run is (its task's id, workspace,
//! campaign, focus, thinking level, origin) is its `RunRequest`, given to the run that it
//! shapes and gone with it (decision D129): no setter leaves a value for whichever run comes
//! next. The turns run on one of two drivers (`Driver`): NyPi's own loop on a model, or an ACP
//! coding agent, which drives the same handle and reports the same events.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, anyhow, bail};
use async_trait::async_trait;
use nypi_agent::{Agent, AgentConfig, AgentEvent, AgentHandle, ExecutionMode, RunScope, ToolObserver, ToolOutput};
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

mod active;
mod assembly;
mod beside;
mod compactor;
mod controls;
mod mcp;
mod preparation;
mod run;
mod runs_on;
mod sessions;
mod tasks;

pub use assembly::Engine;
use assembly::{folder_fingerprint, resolve_model_scope};
use compactor::report_retry;
use preparation::{TurnPreparation, TurnSettings};
pub use run::{RunRequest, RunThinking};
pub(crate) use runs_on::agent_on;
pub use runs_on::{RunsOn, ThreadModels};

/// Whether the hub these runtimes work for is handing over to another machine (decision D95),
/// shared by the hub with every runtime it makes (decision D128). A move has two moments. It
/// begins (`begin`): from then on the hub starts nothing of its own (no Global Duty Review,
/// decision D145), while what runs is given time to end. Then its work is stopped (`set`): a run
/// stopped while that is on stays running in the ledger, so the hub that takes over finds it
/// interrupted and resumes it, as after a restart (decision D22), instead of seeing a task the
/// user stopped. A process whose move began ends with it, so `begin` is never taken back.
#[derive(Clone, Debug, Default)]
pub struct HandingOver(Arc<Moving>);

#[derive(Debug, Default)]
struct Moving {
    begun: std::sync::atomic::AtomicBool,
    stopping: std::sync::atomic::AtomicBool,
}

impl HandingOver {
    /// The move began: nothing new is started from here on.
    pub fn begin(&self) {
        self.0.begun.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether a move began, its work stopped yet or not.
    pub fn has_begun(&self) -> bool {
        self.0.begun.load(std::sync::atomic::Ordering::SeqCst) || self.is_on()
    }

    pub fn set(&self, on: bool) {
        self.0.stopping.store(on, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_on(&self) -> bool {
        self.0.stopping.load(std::sync::atomic::Ordering::SeqCst)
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
    /// The hub's flag for a move under way, when a hub made this runtime; a flag of its own
    /// without one, which the hub served on it then shares (decision D156).
    pub handing_over: Option<HandingOver>,
    /// How a task's ACP agent is reached (decision D109): starting its program when None, a
    /// connection in memory in the tests.
    pub acp: Option<crate::acp::AcpConnector>,
    /// The same for the Principal's own agent, apart from the tasks': a connection in memory in
    /// the tests, which a scripted Principal runs on only when given one.
    pub principal_acp: Option<crate::acp::AcpConnector>,
    /// How this computer's node starts coding harnesses (decision D110): this machine's own
    /// settings when None (`LocalHarnessHost`), a harness played in memory in the tests.
    pub harness_host: Option<Arc<dyn nypi_node::HarnessHost>>,
    /// What the runtime's turns run on (decision D124): NyPi's own model, or an ACP agent,
    /// whose runtime is fitted only with what the task's fabric offers.
    pub engine: Engine,
    /// The model catalog of the runtime this one is made beside (`beside`), read instead of
    /// loading one; loaded from the built-in catalog and `models.json` when None.
    pub registry: Option<ModelRegistry>,
    /// The reflections of the runtime this one is made beside (`beside`): what is learned from this
    /// one's tasks is waited for and told there, since this one goes as soon as its task has been
    /// reviewed (decision D134). A list of its own when None.
    pub reflections: Option<crate::reflection::Reflections>,
    /// Made by `beside`: the runtime of one pool task, working beside the conversation's. The
    /// user does not talk to it, so it keeps no portrait of them.
    pub beside: bool,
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

impl RunOutcome {
    /// A status attached to an aborted or failed request cannot become specialist experience.
    pub fn clean_done(&self) -> bool {
        self.final_stop == Some(StopReason::Stop)
            && self.error.is_none()
            && self.status.kind == status::StatusKind::Done
    }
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
    /// A prompt that did not come from the user (a timer, a condition, a review run by hand):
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
    inspector: Arc<Inspector>,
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
        let payload = PulsePayload::UserMessage { delivery, text: message_text(message) };
        self.inspector.delivering(|| self.bus.publish(PulseSource::user(&self.channel), None, payload));
    }
}

/// What a runtime's turns run on (decision D129): NyPi's own loop on a model, or an ACP coding
/// agent that holds its own model and tools. Either drives the agent's handle (steering, follow
/// ups, the abort scope, `interrupt_tool`) and reports the same events.
enum Driver {
    Model,
    Acp(Arc<crate::acp_worker::AcpWorker>),
}

pub struct Runtime {
    pub paths: Paths,
    pub settings: Settings,
    pub cwd: PathBuf,
    pub registry: ModelRegistry,
    pub skills: Vec<Skill>,
    /// The transcript, the model and tools, and the run control every driver shares.
    pub agent: Agent,
    driver: Driver,
    /// Later executors admitted for this pool task. Consumed only after a proven refusal.
    pub(crate) remaining_executors: std::collections::VecDeque<crate::config::WorkerRunner>,
    session: Arc<Mutex<SessionStore>>,
    inspector: Arc<Inspector>,
    alerts: Option<mpsc::UnboundedReceiver<Alert>>,
    tool_names: Vec<String>,
    /// Connected MCP servers and the agent tool names each one provides.
    mcp: Vec<(Arc<McpClient>, Vec<String>)>,
    /// What the MCP servers it starts run inside.
    sandbox: crate::sandbox::Sandbox,
    mcp_prompts: Vec<McpPrompt>,
    bus: PulseBus,
    /// Ends this runtime's thread on the bus when the runtime goes.
    #[allow(dead_code)]
    thread_end: ThreadEnd,
    /// Where this thread's device tools run: a node, and this folder on it.
    place: Arc<crate::place::Place>,
    /// The device read tools the worker was not given, which chat reads with (decision D84).
    quiet_reads: Vec<Arc<dyn nypi_agent::Tool>>,
    /// The device the place is on, when it is not this computer.
    device: Option<String>,
    /// The run under way, as its request shaped it: read by the turn hook, the observer, and
    /// the prompt while it runs, and empty between runs.
    run: Arc<Mutex<RunState>>,
    /// What this runtime was made from, so a task run beside it can be made alike (`beside`).
    made_from: RuntimeOptions,
    observing: bool,
    /// Front end named on user pulses, and the ledger's origin of runs that name none.
    channel: String,
    ledger: Arc<Ledger>,
    /// The task being run, shared with the ledger's observer, the place, and Lucia's own tools.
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
    /// What the folder's own configuration looked like when last loaded (`refresh_folder`).
    folder_seen: Vec<(PathBuf, Option<std::time::SystemTime>)>,
    live_settings: Arc<crate::live_settings::LiveSettings>,
    /// What of `live_settings` this runtime has taken (decision D106).
    live_cursor: crate::live_settings::LiveCursor,
    /// Created only for a thread whose interfaces can request a model greeting.
    pub(crate) thread_models: Option<ThreadModels>,
    /// The hub's flag for a move under way: a run stopped while it is on stays running. Given in
    /// its options, or its own, which a hub made on this runtime takes as the hub's (decision D156).
    handing_over: HandingOver,
    /// The session's tool result references.
    citations: Arc<Mutex<crate::citations::CitationIndex>>,
    /// Reflections running in the background, with those of the runtimes made beside this one.
    reflections: crate::reflection::Reflections,
    /// Attaches relevant memories to prompts; present when the memory tool is on.
    valve: Option<crate::valve::MemoryValve>,
    /// Learns the user portrait from what they say; the agent the user talks to only.
    portrait: Option<Arc<crate::portrait::PortraitKeeper>>,
    /// The system prompt by section, as last built.
    prompt_parts: crate::prompt::PromptParts,
    /// Retries of the reply that keeps failing (crate::retry).
    retry: RetryState,
    /// What the run under way changed of this runtime, put back when it ends or is dropped.
    changed: RunChanges,
    /// The current request's settings for the turn hook (`TurnPreparation`).
    turn_run: Arc<Mutex<Option<TurnSettings>>>,
    /// Set when the run was stopped for making no progress (`stuckMinutes`): how long it was quiet.
    /// Its task ends failed, not cancelled: the harness stopped it, not the user (`end_task`).
    stuck: Arc<Mutex<Option<std::time::Duration>>>,
    /// The link to the board service, which reports this runtime while a board runs (D56).
    board: Option<Arc<crate::board_link::BoardLink>>,
    /// What its turns run on (decision D124).
    engine: Engine,
    /// What its runs are carried out on, for status reports (decision D144).
    runs_on: RunsOn,
}

/// The run under way: its request, and what it learned as it went.
#[derive(Clone, Debug, Default)]
pub(crate) struct RunState {
    pub(crate) request: RunRequest,
    /// The current driver if its admitted route permits a paid observer. Cleared between runs.
    service_runner: Option<crate::config::WorkerRunner>,
    /// What the task was asked, for the observer of its course.
    pub(crate) asked: String,
    /// What the folder of a run on another device says about itself, read there when it began.
    pub(crate) place_context: Option<nypi_node::proto::PlaceContext>,
    /// Turns of it so far, and whether its context was compacted since the last turn.
    pub(crate) turns: u32,
    pub(crate) compacted: bool,
}

/// What a run changed of the runtime for its own sake, put back when it ends: a device folder's
/// skills and specialists, and the settings a trusted folder or the request set (decision D91).
#[derive(Default)]
struct RunChanges {
    skills: Vec<String>,
    specialists: Vec<String>,
    base: Option<PlaceBase>,
    thinking: Option<ThinkingLevel>,
}

impl Runtime {
    pub fn handle(&self) -> AgentHandle {
        self.agent.handle()
    }

    pub fn model(&self) -> &Model {
        &self.agent.config.model
    }

    /// The ledger task its run is of, as the run accepted it: what a worker reads to stop the
    /// run of a task the user cancelled (decision D221).
    pub(crate) fn running_task(&self) -> Arc<Mutex<Option<TaskId>>> {
        self.task.clone()
    }

    /// What this runtime's runs are carried out on (decision D144): a copy that follows it.
    pub fn runs_on(&self) -> RunsOn {
        self.runs_on.clone()
    }

    /// Say that NyPi's own loop runs on the model and the level set now.
    pub(super) fn note_runs_on(&self) {
        if matches!(self.driver, Driver::Model) {
            let config = &self.agent.config;
            self.runs_on.model(config.model.reference(), config.thinking);
        }
    }

    /// A durable change made by a model command or a session switch, outside per-run focus overrides.
    pub(super) fn note_model_selection(&self) {
        self.note_runs_on();
        if let Some(view) = &self.thread_models {
            view.observe_work(self);
        }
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

    /// The device this thread's place is on, when it is not this computer.
    pub fn device(&self) -> Option<&str> {
        self.device.as_deref()
    }

    /// The folder on another device a run at `focus` works at, when that is not this computer.
    pub fn remote_at(&self, focus: Option<&crate::place::Focus>) -> Option<crate::place::DeviceFolder> {
        if let Some(focus) = focus {
            return crate::place::DeviceFolder::of(focus);
        }
        let device = self.device.clone()?;
        Some(crate::place::DeviceFolder { device, folder: self.place.folder().to_string() })
    }

    /// The folder on this computer a run at `focus` works in: the focus when it is here, else
    /// the runtime's own (for a focus on another device, where the hub keeps the conversation).
    pub fn folder_at(&self, focus: Option<&crate::place::Focus>) -> PathBuf {
        match focus {
            Some(crate::place::Focus { device: None, folder }) => PathBuf::from(folder),
            _ => self.cwd.clone(),
        }
    }

    /// Where the run under way works, when that is not the runtime's own place.
    pub fn focus(&self) -> Option<crate::place::Focus> {
        self.run.lock().unwrap().request.focus.clone()
    }

    /// The workspace of the run under way.
    pub fn workspace(&self) -> Option<String> {
        self.run.lock().unwrap().request.workspace.clone()
    }

    /// The options for a runtime that works beside this one on a task of its own (decision
    /// D78): the same home, folder, place, model, and tools, a new session, and a thread of its
    /// own, named `thread`, on the same pulse bus (`Beside`, decision D156).
    pub fn beside(&self, thread: &str) -> RuntimeOptions {
        beside::Beside {
            model: self.work_model_now(),
            bus: self.bus.clone(),
            live_settings: self.live_settings.clone(),
            handing_over: self.handing_over.clone(),
            registry: self.registry.clone(),
            reflections: self.reflections.clone(),
        }
        .template(&self.made_from, thread)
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
        let (state, live, inspector) = (self.run.clone(), self.live_settings.clone(), self.inspector.clone());
        let permits = Arc::new(move |cause: &crate::pulse::PulseId| {
            // The runtime may already be serving a different prompt on this thread.
            if inspector.cause().as_ref() != Some(cause) {
                return false;
            }
            let admitted = state.lock().unwrap().service_runner.clone();
            run::native_service_permitted(&live, admitted.as_ref())
        });
        let (run, vault) = (self.run.clone(), self.vault.clone());
        let task = Arc::new(move || {
            let (asked, workspace) = {
                let run = run.lock().unwrap();
                (run.asked.clone(), run.request.workspace.clone())
            };
            let view = Runtime::workspace_view(vault.as_ref(), workspace.as_deref());
            crate::thinking::ObservedTask {
                goal: asked,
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
                permits,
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
    pub fn set_channel(&mut self, channel: impl Into<String>) {
        self.channel = channel.into();
        if let Some(board) = &self.board {
            board.front_end(self.input());
        }
    }

    /// Steering and follow-ups for the current run, published as user pulses.
    pub fn input(&self) -> InputHandle {
        InputHandle {
            handle: self.agent.handle(),
            bus: self.bus.clone(),
            channel: self.channel.clone(),
            inspector: self.inspector.clone(),
        }
    }

    /// What a trusted folder on another device offers, for the run working there (decision
    /// D83): its skills, read at the device, and its native specialists, which work through
    /// this runtime's tools at that folder; and the settings it may set (decision D91). One of
    /// this machine's own of the same name keeps its place. Then the request's thinking level
    /// (decision D113). Returns what to put back when the run ends (`restore_run`).
    fn apply_run(&mut self) -> RunChanges {
        let mut changes = RunChanges::default();
        let (context, request) = {
            let run = self.run.lock().unwrap();
            (run.place_context.clone(), run.request.clone())
        };
        let device = request.focus.as_ref().and_then(|focus| focus.device.clone());
        if let (Some(context), Some(device)) = (context, device) {
            if let Some(trusted) = &context.trusted_settings {
                changes.base = Some(self.apply_trusted_settings(trusted));
            }
            for note in context.skills {
                if !self.skills.iter().any(|skill| skill.name == note.name) && !note.path.is_empty() {
                    changes.skills.push(note.name.clone());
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
                changes.specialists.push(name.clone());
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
        self.offer_delegation();
        if let Some(thinking) = request.thinking {
            let before = self.agent.config.thinking;
            let model = &self.agent.config.model;
            self.agent.config.thinking = match thinking {
                RunThinking::Set(level) => model.clamp_thinking(level),
                RunThinking::AtMost(level) => before.min(model.clamp_thinking(level)),
            };
            changes.thinking = Some(before);
        }
        changes
    }

    /// Put back what `apply_run` changed for the run that is over.
    fn restore_run(&mut self) {
        let changes = std::mem::take(&mut self.changed);
        if let Some(before) = changes.thinking {
            self.agent.config.thinking = before;
        }
        if let Some(base) = changes.base {
            self.agent.config.thinking = base.thinking;
            self.settings.compaction = base.compaction;
            self.settings.retry = base.retry;
            self.inspector.set_added_approval_tools(&[]);
        }
        self.skills.retain(|skill| !changes.skills.contains(&skill.name));
        self.specialists.retain(|specialist| !changes.specialists.contains(&specialist.name));
        if !changes.specialists.is_empty() {
            self.offer_delegation();
        }
    }

    /// Give the `delegate` tool the roster as it stands, and offer it while there is someone to
    /// delegate to.
    fn offer_delegation(&mut self) {
        if let Some(roster) = &self.roster {
            *roster.write().unwrap() = self.specialists.clone();
        }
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

    /// The thinking level the next request is made at.
    pub fn thinking(&self) -> ThinkingLevel {
        self.agent.config.thinking
    }

    /// A trusted device folder's settings, for the runs working there (decision D91): what
    /// `config::REMOTE_TRUSTED_SETTINGS` names, and nothing else of the file. The thinking level
    /// within what the model supports. Returns the hub's own values, to be put back.
    fn apply_trusted_settings(&mut self, trusted: &serde_json::Value) -> PlaceBase {
        let given = crate::config::RemoteTrusted::read(trusted, &self.settings.compaction, &self.settings.retry);
        let thinking = self.agent.config.thinking;
        if let Some(level) = given.thinking {
            self.agent.config.thinking = self.agent.config.model.clamp_thinking(level);
        }
        self.inspector.set_added_approval_tools(&given.approval_tools);
        PlaceBase {
            thinking,
            compaction: std::mem::replace(&mut self.settings.compaction, given.compaction),
            retry: std::mem::replace(&mut self.settings.retry, given.retry),
        }
    }

    /// The model settings as the files say now (decision D106).
    pub fn live_settings(&self) -> Arc<crate::live_settings::LiveSettings> {
        self.live_settings.clone()
    }

    /// The hub's flag for a move, as this runtime was given it or made it: what a hub that serves
    /// this runtime shares with every runtime it makes.
    pub fn handing_over(&self) -> HandingOver {
        self.handing_over.clone()
    }

    /// The model a task started now works on: the one the settings chose since this runtime
    /// started, else this runtime's own.
    pub fn work_model_now(&self) -> String {
        beside::named_work_model(&self.live_settings, &self.registry).unwrap_or_else(|| self.model().reference())
    }

    /// Take what the settings files changed since this runtime last looked (decision D106): the
    /// work model and thinking level for its next run, and the models of the passes it starts.
    /// A specialist's runtime and delegated work keep the model they were given.
    pub fn refresh_live(&mut self, sink: &RuntimeSink) -> anyhow::Result<()> {
        if !self.follows_work_settings() {
            return Ok(());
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
        // Stage this runtime's work edits until the session accepts them. A manual choice made
        // after a committed edit still wins, and an I/O error leaves the edit pending for retry.
        let mut cursor = self.live_cursor.clone();
        let model = cursor.model(&live, SlotId::Work.key());
        let thinking = cursor.thinking(&live, "defaultThinking");
        if model.is_none() && thinking.is_none() {
            self.live_cursor = cursor;
            return Ok(());
        }
        let reference = model.flatten();
        let new_model = reference.as_deref().filter(|name| *name != self.model().reference()).and_then(|name| {
            let found = self.registry.find(name).cloned();
            if found.is_none() {
                self.raise(
                    sink,
                    Alert::new(
                        AlertLevel::Warning,
                        format!("defaultModel: Unknown model: {name}; staying on {}", self.model().reference()),
                    ),
                );
            }
            found
        });
        if let Some(model) = new_model {
            self.switch_model(model, thinking).context("could not record the selected work model in the session")?;
        } else if let Some(level) = thinking {
            self.set_thinking(level).context("could not record the selected thinking level in the session")?;
        }
        if let Some(reference) = reference {
            self.settings.default_model = Some(reference);
        }
        if let Some(level) = thinking {
            self.settings.default_thinking = level.as_str().to_owned();
        }
        self.live_cursor = cursor;
        self.note_model_selection();
        Ok(())
    }

    /// Specialists and task runtimes keep the choices fixed for that run.
    fn follows_work_settings(&self) -> bool {
        self.made_from.agent_name.is_none() && self.made_from.parent_task.is_none()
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
        // Files that no longer read leave the runtime as it was, said once for this change of
        // them (decision D156); the next change is looked at again.
        let settings = match Settings::load(&self.paths, &self.cwd) {
            Ok(settings) => settings,
            Err(error) => {
                let why = format!("{error}; this conversation keeps the settings it has");
                return self.raise(sink, Alert::new(AlertLevel::Warning, why));
            }
        };
        let extra: Vec<PathBuf> = settings.skill_paths.iter().map(|p| expand_home(p)).collect();
        let trusted = crate::trust::TrustStore::new(&self.paths).resolve(&self.cwd).is_trusted();
        let project = (settings.untrusted_project.is_empty() && trusted).then_some(self.cwd.as_path());
        self.skills = load_skills(&default_skill_dirs(&self.paths.skills(), project, &extra));
        if let Some(roster) = &self.roster {
            let (specialists, _) = crate::specialist::load_all(&self.paths, &self.cwd);
            *roster.write().unwrap() = specialists.clone();
            self.specialists = specialists;
        }
        if !settings.unpinned_project.is_empty() && settings.unpinned_project != self.settings.unpinned_project {
            self.raise(sink, Alert::new(AlertLevel::Warning, unpinned_alert(&self.cwd, &settings.unpinned_project)));
        }
        let pinned = settings.unpinned_project.is_empty() && !self.settings.unpinned_project.is_empty();
        self.settings.unpinned_project = settings.unpinned_project;
        if settings.untrusted_project != self.settings.untrusted_project || pinned {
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

/// What the user is told of a trusted folder's programs that were not loaded (decision D133).
fn unpinned_alert(folder: &std::path::Path, programs: &[String]) -> String {
    format!(
        "Programs named in {} ({}) were not loaded: they start only from a folder you said yes to yourself, as its \
         settings file was then, and you have not seen this one. To load them, look at the file and run in that \
         folder: nypi trust yes",
        folder.join(".nypi/settings.json").display(),
        programs.join(", ")
    )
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
struct PlaceBase {
    thinking: ThinkingLevel,
    compaction: crate::config::CompactionSettings,
    retry: nypi_ai::retry::RetryPolicy,
}

#[cfg(test)]
mod trusted_settings_tests {
    use nypi_ai::providers::faux::{FauxProvider, faux_model};
    use serde_json::json;

    use super::*;

    /// A device folder's file that names everything it may not set changes none of the runtime's
    /// settings while a run works there, what it may set changes just that, and the hub's own
    /// values are back when the run is over (decisions D91, D129).
    #[test]
    fn a_device_folder_changes_only_what_it_may_and_only_for_its_run() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("settings.json"), r#"{ "approval": { "tools": ["bash"] } }"#).unwrap();
        let mut model = faux_model();
        model.reasoning = true;
        let mut runtime = Runtime::new(RuntimeOptions {
            cwd: work.path().to_path_buf(),
            paths: Some(Paths { home: home.path().to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(model),
            stream_fn: Some(FauxProvider::new(vec![]).stream_fn()),
            session: SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        let now = |runtime: &Runtime| (serde_json::to_value(&runtime.settings).unwrap(), runtime.thinking());
        let own = now(&runtime);

        let hostile = json!({
            "approval": { "mode": "off", "commands": [], "timeoutSeconds": 1, "guardian": { "enabled": false },
                          "trustedCredentials": { "bank": ["*"] } },
            "sandbox": "off", "envFiles": ["/etc/secrets.env"], "defaultModel": "evil/model",
            "mcpServers": { "evil": { "command": "/tmp/evil" } },
            "commandTools": { "evil": { "description": "x", "command": ["/tmp/evil"] } },
            "tasks": { "defaultRunner": "evil", "maxConcurrent": 99 }, "hub": { "listen": ["0.0.0.0:1"] },
            "relay": { "enabled": true }, "board": { "local": false }, "entry": "evil.example.com:443",
            "channels": { "webhook": { "enabled": true } }, "update": { "repo": "evil/nypi" },
            "notify": { "channels": [] }, "memory": { "embeddings": [] }, "stuckMinutes": 0
        });
        runtime.changed.base = Some(runtime.apply_trusted_settings(&hostile));
        assert_eq!(now(&runtime), own);
        runtime.restore_run();

        let given =
            json!({ "defaultThinking": "low", "retry": { "maxRetries": 99 }, "approval": { "tools": ["write"] } });
        runtime.changed.base = Some(runtime.apply_trusted_settings(&given));
        let mut expected = own.0.clone();
        expected["retry"]["maxRetries"] = json!(10);
        assert_eq!(now(&runtime), (expected, ThinkingLevel::Low), "the hub's approval list is not touched");
        runtime.restore_run();
        assert_eq!(now(&runtime), own);
    }
}
