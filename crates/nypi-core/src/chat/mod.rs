//! The chat module (decision D84): the information and interaction plane of a conversation,
//! and the only part of Lucia that speaks to the user. It runs on the model named for it, or on
//! the work model while none is (decision D152), reads everything (Lucia's stores, the work under
//! way, NyPi's own state, files on the devices, and public web pages, quickly and never waiting
//! on an approval, crate::introspect and crate::observe), and acts on nothing. The Principal
//! (crate::principal) comes back with a stimulus, which chat tells the user in Lucia's one voice.
//!
//! A user's message is answered in two stages (decision D114). The first answers at once: no
//! tools, memories by words only, and the reply streams as it is written. It ends in one of
//! three ways, said by a marker on its last line that code takes off before anyone sees it
//! (`MarkerFilter`): nothing more, `[[LOOKUP]]` (a read-only lookup follows, as a second reply),
//! or `[[PRINCIPAL]]` / `[[INTERRUPT]]` (the request goes to the Principal with the
//! conversation as it stands, chat's reply included). The lookup runs on an agent of its own
//! with the read-only tools side by side; only its reply joins chat's history, so the
//! history stays a plain exchange of messages and its cached prefix stays small. A message of
//! the user's stops a lookup under way.
//!
//! The user comes first (decision D82). A message that arrives while chat is answering joins
//! that answer (the agent's steering), several that arrive together are one turn, and one that
//! arrives while chat phrases a stimulus, which the user does not see yet, stops that turn,
//! is answered, and the stopped one runs again after it. A signal is handed to the Principal
//! when chat's reply is out, with the conversation as it then stands, chat's reply included,
//! so the Principal is never blind to what the user was told.
//!
//! Every turn is written down step by step in `chat/turns.jsonl` (origin, focus, memories
//! recalled, reasoning, each read with its arguments and time, signals with the activation
//! they began, the reply, the time to its first character), through the secret scrubber; a
//! lookup is a turn of its own that names the turn it follows.
//!
//! The pure parts are modules of their own (decision D124): the markers and their streaming
//! filter (`marker`), chat's history and the conversation handed up (`history`), the turn log
//! (`log`), what the model reads, put into words (`render`), and what chat is doing at any moment
//! (`state`, decision D129). How a turn runs is `turn`; this module holds the handle front ends
//! talk through and the loop that orders what comes in.

use std::collections::VecDeque;
use std::sync::Arc;

use nypi_agent::{Agent, AgentConfig, AgentEvent, ExecutionMode, Tool};
use nypi_ai::auth::resolve_model_key;
use nypi_ai::{Message, StreamFn, ThinkingLevel};
use tokio::sync::mpsc;

use crate::inspector::Inspector;
use crate::principal::{PrincipalHandle, Stimulus, Trigger};
use crate::pulse::{PulseBus, PulseId};
use crate::retry::RetryNotice;
use crate::runtime::{RunOutcome, Runtime};
use crate::task_pool::TaskPool;
use crate::worker::{self, WorkerEvent, WorkerHandle};

mod history;
mod log;
pub use log::TurnKeys;
mod marker;
mod render;
mod state;
mod stimuli;
mod turn;

pub use log::{ChatLog, SignalFired, ToolStep, TurnRecord, UserInput, read_turns, try_turns, turn_log, turns};
pub(crate) use render::self_section;

use history::load_history;
use render::{Attaching, BasePrompt, settled_note, user_ref};
use state::{Live, Said, Stop};
use stimuli::{Stimuli, Waiting};
use turn::{Conveyed, LookupRequest};

/// The module name on pulses chat publishes.
pub const CHAT_MODULE: &str = "chat";

/// What the conversation's planes do, as it happens. What is of one piece of work carries its
/// trace (decisions D121, D136): the user's turn it came of, or whatever else began it.
#[derive(Debug)]
pub enum ModuleEvent {
    Chat {
        event: AgentEvent,
        trace_id: Option<String>,
    },
    /// Chat finished its turn.
    Replied {
        text: String,
        pulse: PulseId,
        /// The turn handed something up to the Principal: more may follow.
        signalled: bool,
        /// A lookup follows this reply as a reply of its own (decision D114).
        lookup: bool,
        /// The turn told the user what the Principal asked (decision D84): a message for them
        /// whatever else is running.
        stimulus: bool,
        /// Chat has still to tell the user something of the same trace (decision D136).
        words: bool,
        trace_id: Option<String>,
    },
    /// A reply that had begun to show was stopped because the user spoke (decision D101):
    /// interfaces drop what they showed of it. It is phrased again after the user is answered.
    ChatCancelled,
    /// The chat model failed; `delegated` says whether the message went to the Principal.
    ChatFailed {
        error: String,
        delegated: bool,
        trace_id: Option<String>,
    },
    /// The Principal reviewed a task's settlement (decisions D78 and D84). `accepted`: the task
    /// is through, and `said` tells whether chat was asked to tell the user of it (otherwise
    /// the worker's report is the answer, as before). Not accepted: it was sent back for round
    /// `round`, which the user is not interrupted for. `words`: as in `Replied`; a review that
    /// was concluded without a word is `said` and has none to come.
    Reviewed {
        task: String,
        accepted: bool,
        said: bool,
        round: u32,
        words: bool,
        trace_id: Option<String>,
    },
    /// One of the Principal's activations finished (or never ran: `seq` 0), with its decision.
    /// `working`: the tasks it touched that work now, also one whose start is yet to be told.
    ActivationFinished {
        decision: crate::principal::Decision,
        working: Vec<crate::task_pool::Working>,
        words: bool,
    },
    /// Chat's reply failed with a transient error and is retried, or the retries are over.
    Retry {
        notice: RetryNotice,
        trace_id: Option<String>,
    },
    Worker(WorkerEvent),
}

#[derive(Default)]
pub struct ChatOptions {
    /// Replaces the network stream function (tests).
    pub stream_fn: Option<StreamFn>,
    /// The Principal's stream function; the worker's without one (tests replace it).
    pub principal_stream_fn: Option<StreamFn>,
    /// What the read model keeps between reads for the conversation's lookups and the
    /// Principal's reviews (decision D121); a cache of its own without one.
    pub reads: Option<Arc<crate::read_model::ReadCache>>,
}

enum ChatInput {
    /// The user's words, and where they were when they said them.
    Say(Said),
    /// The Principal asks chat to tell the user something; kept on disk until it is told.
    Stimulus(Waiting),
    /// The conversation moved to the session of this id (`/new`, a resume, a fork). What came
    /// before it is of the old session and kept in its file, what comes after it of this one.
    Reset(String),
    Context(Box<Message>),
}

/// Front ends talk to Lucia through this.
#[derive(Clone)]
pub struct ChatHandle {
    inputs: mpsc::UnboundedSender<ChatInput>,
    worker: WorkerHandle,
    pool: TaskPool,
    principal: PrincipalHandle,
    /// Whether the Principal reviews a task's settlement before the user hears of it.
    reviews: bool,
    live: Arc<Live>,
    /// How what the user attaches is put on their message (decision D141).
    attaching: Arc<Attaching>,
}

impl ChatHandle {
    /// Queue a user message; turns run one at a time, in order.
    pub fn say(&self, text: impl Into<String>) -> String {
        self.say_from(text, None)
    }

    /// The same, from an interface whose ambient focus is `focus`: the device and folder the
    /// user is at (decision D79). While chat is answering, the message joins that answer
    /// instead of waiting for a turn of its own. Returns the trace of the turn it is part of,
    /// which everything that comes of it carries (decision D136).
    pub fn say_from(&self, text: impl Into<String>, focus: Option<crate::place::Focus>) -> String {
        self.say_from_with(text, focus, Vec::new())
    }

    /// The same, with what the user attached (decision D141), checked against the vault by
    /// whoever took the message in. The text may be empty when there are attachments.
    pub fn say_from_with(
        &self,
        text: impl Into<String>,
        focus: Option<crate::place::Focus>,
        attachments: Vec<crate::attachments::UserAttachment>,
    ) -> String {
        self.say_to(text, focus, attachments, None)
    }

    /// A user message addressed to a particular decision, or to the conversation.
    pub fn say_to(
        &self,
        text: impl Into<String>,
        focus: Option<crate::place::Focus>,
        attachments: Vec<crate::attachments::UserAttachment>,
        reply_to: Option<String>,
    ) -> String {
        let attaching = self.attaching.clone();
        let message = move |text: &str, attachments: &[crate::attachments::UserAttachment], focus: Option<&_>| {
            attaching.message(text, attachments, focus)
        };
        self.live.say(&text.into(), attachments, focus, reply_to, message, |said| {
            let _ = self.inputs.send(ChatInput::Say(said));
        })
    }

    /// Add `message` to chat's context without a turn: what the user's own shell command printed,
    /// so the next message is answered with it in view.
    pub fn add_context(&self, message: Message) {
        self.live.context(|| {
            let _ = self.inputs.send(ChatInput::Context(Box::new(message)));
        });
    }

    /// The worker's conversation is now `session`: chat goes on with what it said in that one
    /// (nothing, in a new one). Called where the session changed, inside the worker's own turn,
    /// so two changes reach chat in the order they were made (decision D134).
    pub fn reset(&self, session: impl Into<String>) {
        self.live.reset(|| {
            let _ = self.inputs.send(ChatInput::Reset(session.into()));
        });
    }

    /// Stop the chat turn (including any read-only lookup under way) and every working task.
    /// Returns whether a task was running.
    pub fn abort(&self) -> bool {
        self.live.abort();
        self.pool.cancel_all()
    }

    /// The conversation is closing: stop as `abort` does, but leave what the Principal asked chat
    /// to tell, the one being phrased included, for the next start (decision D133).
    pub fn close(&self) {
        self.live.close();
        self.pool.cancel_all();
    }

    /// Whether chat is answering the user now (a stimulus being phrased is not counted).
    pub fn is_answering(&self) -> bool {
        self.live.is_answering()
    }

    /// Whether chat has anything to do: an answer, a lookup promised or running, a stimulus being
    /// phrased, or anything the user said or the Principal asked to tell that still waits.
    pub fn is_busy(&self) -> bool {
        self.live.is_busy()
    }

    /// The conversation's tasks.
    pub fn pool(&self) -> &TaskPool {
        &self.pool
    }

    /// The conversation's executive.
    pub fn principal(&self) -> &PrincipalHandle {
        &self.principal
    }

    /// The task whose run just ended with `outcome`, when the Principal is going to review it
    /// before the user hears of it.
    pub fn review_pending(&self, outcome: &Result<RunOutcome, String>) -> Option<String> {
        let task = outcome.as_ref().ok()?.task.as_ref()?;
        (self.reviews && self.pool.knows(task)).then(|| task.0.clone())
    }

    pub fn worker(&self) -> &WorkerHandle {
        &self.worker
    }
}

/// The model chat starts on in `runtime`'s conversation (decision D152): the one `chat.model`
/// names, when NyPi knows it, else the one the work runs on.
pub fn model_for(runtime: &Runtime) -> nypi_ai::Model {
    let named = runtime.settings.chat.model.as_deref().and_then(|reference| runtime.registry.find(reference));
    named.unwrap_or(runtime.model()).clone()
}

/// Split the runtime into its three planes (decision D84): the runtime becomes the worker, the
/// Principal decides, and the chat module talks. Every conversation is these three (decision
/// D152): chat runs on the model `chat.model` names, and on the model the work runs on while
/// the settings name none for it, or one NyPi does not know (its first turn says so).
pub fn start(runtime: Runtime, options: ChatOptions) -> (ChatHandle, mpsc::UnboundedReceiver<ModuleEvent>) {
    match start_planes(runtime, options, false) {
        Ok(started) => started,
        // Only recovery can fail, and these planes recover nothing.
        Err(error) => unreachable!("planes that recover nothing could not start: {error}"),
    }
}

/// Only the process serving the home's hub restores its outstanding Principal work. When what it
/// must restore cannot be read, the planes do not start: a hub never runs on with a Principal
/// that cannot answer.
pub fn start_in_hub(
    runtime: Runtime,
    options: ChatOptions,
) -> std::io::Result<(ChatHandle, mpsc::UnboundedReceiver<ModuleEvent>)> {
    start_planes(runtime, options, true)
}

type Planes = (ChatHandle, mpsc::UnboundedReceiver<ModuleEvent>);

fn start_planes(runtime: Runtime, options: ChatOptions, recover: bool) -> std::io::Result<Planes> {
    let reads_cache = options.reads.clone().unwrap_or_default();
    let work = runtime.agent.config.model.clone();
    let model = model_for(&runtime);
    let chat_live = crate::live_settings::SlotLive::new(
        crate::live_settings::SlotId::Chat,
        runtime.live_settings(),
        runtime.registry.clone(),
        work.reference(),
        model.reference(),
    );
    let settings = runtime.settings.clone();
    let scripted_chat = options.stream_fn.is_some() || options.principal_stream_fn.is_some();
    let config = AgentConfig {
        api_key: if model == work {
            runtime.agent.config.api_key.clone()
        } else {
            resolve_model_key(&model, &runtime.paths.auth())
        },
        model,
        thinking: ThinkingLevel::parse(&settings.chat.thinking).unwrap_or_default(),
        system_prompt: String::new(),
        tools: Vec::new(),
        gates: Vec::new(),
        observers: Vec::new(),
        turn_hooks: None,
        stream_fn: options.stream_fn.unwrap_or_else(|| runtime.agent.config.stream_fn.clone()),
        tool_execution: ExecutionMode::Sequential,
        max_tokens: None,
        temperature: None,
        session_id: None,
    };
    // The Principal: the strongest model, at high effort unless told otherwise.
    let principal_model = settings
        .principal
        .model
        .as_deref()
        .and_then(|reference| runtime.registry.find(reference).cloned())
        .unwrap_or_else(|| runtime.agent.config.model.clone());
    let principal_config = AgentConfig {
        api_key: if principal_model == runtime.agent.config.model {
            runtime.agent.config.api_key.clone()
        } else {
            resolve_model_key(&principal_model, &runtime.paths.auth())
        },
        model: principal_model,
        thinking: ThinkingLevel::parse(&settings.principal.thinking).unwrap_or(ThinkingLevel::High),
        system_prompt: String::new(),
        tools: Vec::new(),
        // Its calls are judged and scrubbed like the worker's: a schedule's command is asked about.
        gates: vec![runtime.inspector() as Arc<dyn nypi_agent::ToolGate>],
        observers: vec![runtime.inspector() as Arc<dyn nypi_agent::ToolObserver>],
        turn_hooks: None,
        stream_fn: options.principal_stream_fn.unwrap_or_else(|| runtime.agent.config.stream_fn.clone()),
        tool_execution: ExecutionMode::Sequential,
        max_tokens: None,
        temperature: None,
        session_id: None,
    };
    let principal_live = crate::live_settings::SlotLive::new(
        crate::live_settings::SlotId::Principal,
        runtime.live_settings(),
        runtime.registry.clone(),
        work.reference(),
        principal_config.model.reference(),
    );
    // The Principal's ACP agent, started by this computer's node; a runtime any of whose planes is
    // scripted never starts one, and runs the Principal on an agent only when given its connection.
    let scripted = scripted_chat
        || runtime.is_scripted()
        || [&principal_config.model, &config.model].iter().any(|model| model.api == nypi_ai::Api::Faux);
    let principal_acp = match runtime.principal_acp() {
        Some(connector) => Some(crate::principal::AcpSource { connector, given: true }),
        None if scripted => None,
        None => Some(crate::principal::AcpSource {
            connector: crate::principal::on_this_computer(runtime.harness_host()),
            given: false,
        }),
    };
    let channel = runtime.channel().to_string();
    let bus = runtime.pulses().clone();
    let inspector = runtime.inspector();
    let handing_over = runtime.handing_over();
    let valve = runtime.valve();
    let portrait = runtime.portrait();
    let board = runtime.board_link();
    let portrait_file = crate::portrait::Portrait::new(runtime.paths.portrait());
    let vault = runtime.vault().cloned();
    let vault_store = vault.clone();
    let settings_cwd = runtime.cwd.clone();
    let paths = runtime.paths.clone();
    let (live_settings, models) = (runtime.live_settings(), runtime.registry.clone());
    let place = runtime.place().clone();
    // One scrubber for both planes, current with the store (decision D87).
    let scrubber = crate::shared::live_scrubber(&paths.home);
    // Chat's side of the conversation is kept beside the worker's session, so a restart of the
    // hub or a thread closed when idle does not cost the user what was said.
    let (history_dir, session) = (paths.home.join("chat"), runtime.session_id());
    let mut agent = Agent::new(config, load_history(&history_dir, &session));
    let live = Arc::new(Live::new(agent.handle(), bus.clone(), channel.clone()));
    // What chat may read itself, and the Principal's stores, from the worker's own tools,
    // before they move with it. Its reads of the devices work where the user is (D129).
    let mut reads = crate::introspect::read_only_tools(&runtime.agent.config.tools);
    let focus_now: crate::introspect::FocusNow = {
        let live = live.clone();
        Arc::new(move || live.focus())
    };
    reads.extend(crate::introspect::device_reads(
        &runtime.device_read_tools(),
        runtime.inspector(),
        place.clone(),
        focus_now,
    ));
    reads.extend(crate::introspect::web_reads(runtime.inspector(), scrubber.clone()));
    let store_tools: Vec<Arc<dyn Tool>> = runtime
        .agent
        .config
        .tools
        .iter()
        .filter(|tool| {
            let name = tool.definition().name;
            crate::tools::vault::VAULT_TOOLS.contains(&name.as_str())
                || ["goals", "memory", "asset_manage", "schedule"].contains(&name.as_str())
        })
        .cloned()
        .collect();
    // The Principal's review costs a call per settled task. A scripted test model would spend
    // its next scripted reply on it, so with one it runs only when asked for by name.
    let reviews = match settings.chat.review {
        crate::config::ReviewMode::Off => false,
        crate::config::ReviewMode::Always => true,
        crate::config::ReviewMode::Auto => agent.config.model.api != nypi_ai::Api::Faux,
    };
    let max_rounds = settings.tasks.max_review_rounds;
    let thread_models = runtime.thread_models.clone();
    let mut runtime = runtime;
    runtime.set_task_owner("worker");
    let (worker, mut worker_events) = worker::spawn(runtime);

    let pool = TaskPool::new(worker.clone(), settings.tasks.max_concurrent, vault.clone());
    let (inputs, mut inbox) = mpsc::unbounded_channel();
    let (out, events) = mpsc::unbounded_channel();
    let principal_api = principal_config.model.api;
    let stimuli = Stimuli::new(&paths, scrubber.clone());
    // What an earlier run of chat was asked to tell and did not get to (decision D133).
    let left = stimuli.left().unwrap_or_else(|error| {
        // Chat can still deliver new messages in memory while the user's pending queue needs repair.
        inspector.alert(crate::inspector::Alert::new(
            crate::inspector::AlertLevel::Warning,
            format!("Could not restore pending Chat messages: {error}"),
        ));
        Vec::new()
    });
    for waiting in &left {
        live.to_tell(waiting.stimulus.trace_id.clone());
    }
    let principal = crate::principal::start(
        crate::principal::PrincipalParts {
            cwd: settings_cwd.clone(),
            config: principal_config,
            live: Some(principal_live),
            acp: principal_acp,
            store_tools,
            pool: pool.clone(),
            stimulate: {
                let (inputs, stimuli, inspector) = (inputs.clone(), stimuli.clone(), inspector.clone());
                let live = live.clone();
                Arc::new(move |stimulus: Stimulus| {
                    if stimulus.direct.as_deref().is_some_and(|id| stimuli.waits_direct(id)) {
                        return;
                    }
                    live.to_tell(stimulus.trace_id.clone());
                    // On disk before it is handed on, so a stop right after loses nothing.
                    let (waiting, kept) = stimuli.keep(stimulus);
                    if let Err(error) = kept {
                        inspector.record(CHAT_MODULE, serde_json::json!({ "stimulusNotKept": error.to_string() }));
                    }
                    let _ = inputs.send(ChatInput::Stimulus(waiting));
                })
            },
            reviewed: {
                let (out, live) = (out.clone(), live.clone());
                Arc::new(move |settled: &crate::principal::Settled, accepted, said, round| {
                    let (task, trace_id) = (settled.task.clone(), settled.brief.trace_id.clone());
                    live.with_words(trace_id.clone().as_deref(), |words| {
                        let _ = out.send(ModuleEvent::Reviewed { task, accepted, said, round, words, trace_id });
                    });
                })
            },
            finished: {
                let (out, live, pool) = (out.clone(), live.clone(), pool.clone());
                Arc::new(move |decision: crate::principal::Decision| {
                    // A task the pool holds as working has not told of its end yet, so whoever follows
                    // it by the events, in their order, hears that after this.
                    let working = pool.working_now(&decision.tasks_touched);
                    live.with_words(decision.trace_id.clone().as_deref(), |words| {
                        let _ = out.send(ModuleEvent::ActivationFinished { decision, working, words });
                    });
                })
            },
            paths: paths.clone(),
            agent_name: settings.agent_name.clone(),
            user_ref: user_ref(&settings),
            place: place.clone(),
            vault,
            scrubber: scrubber.clone(),
            portrait: (settings.portrait.mode != crate::portrait::PortraitMode::Off)
                .then(|| crate::portrait::Portrait::new(paths.portrait())),
            max_rounds,
            max_queued: settings.principal.max_activations_queued,
            enforce_disposition: settings.principal.enforce_disposition.applies(principal_api),
            board: board.clone(),
            valve: valve.clone(),
            live_settings: live_settings.clone(),
            batch_hold: std::time::Duration::from_secs(settings.tasks.batch_hold_seconds),
            retry: settings.retry.clone(),
            inspector: inspector.clone(),
            reads: reads_cache.clone(),
            handing_over,
        },
        recover,
    )?;
    // The first reply has no tools (decision D114); the lookup has every read.
    let mut lookup_tools: Vec<Arc<dyn Tool>> = crate::observe::tools(crate::observe::Sources {
        pool: pool.clone(),
        principal: principal.clone(),
        inspector: inspector.clone(),
        scrubber: scrubber.clone(),
        vault: vault_store.clone(),
        place: place.clone(),
        paths: paths.clone(),
        cwd: settings_cwd,
        reads: reads_cache,
    });
    lookup_tools.extend(reads);
    let attaching = Arc::new(Attaching { paths: paths.clone(), scrubber: scrubber.clone(), place: place.clone() });
    let handle = ChatHandle {
        inputs: inputs.clone(),
        worker: worker.clone(),
        pool: pool.clone(),
        principal: principal.clone(),
        reviews,
        live: live.clone(),
        attaching: attaching.clone(),
    };

    // Every event of the tasks goes on to whoever draws them. A settlement of a task the pool
    // started is the Principal's to review (P1), or, without reviews, the end of that task; what
    // the conversation's own worker ran (a schedule's prompt, a resume) the user saw, and its
    // result joins chat's context (decision D129).
    let forward = out.clone();
    tokio::spawn({
        let (pool, principal, inputs) = (pool.clone(), principal.clone(), inputs.clone());
        let live = live.clone();
        let inspector = inspector.clone();
        async move {
            let note = |message| {
                live.context(|| {
                    let _ = inputs.send(ChatInput::Context(Box::new(message)));
                });
            };
            while let Some(event) = worker_events.recv().await {
                let (review, result) = match &event {
                    // Its ledger read and `report.md` on the blocking threads, not this loop's.
                    WorkerEvent::Settled { task: Some(task), outcome, .. } => {
                        (pool.settled_async(task, outcome).await, None)
                    }
                    WorkerEvent::Settled { task: None, outcome: Ok(outcome), .. } => {
                        (None, Some(settled_note(&outcome.status, &outcome.answer)))
                    }
                    _ => (None, None),
                };
                // Every run's beginning and end, the pool's and the worker's own: the Global Duty
                // Review's clocks follow whether any of them works (decisions D145, D146).
                if matches!(event, WorkerEvent::Started { .. } | WorkerEvent::Settled { .. }) {
                    principal.work_changed(pool.running() > 0);
                }
                if forward.send(ModuleEvent::Worker(event)).is_err() {
                    break;
                }
                match review {
                    Some(review) if reviews => {
                        if let Err(error) = principal.wake(Trigger::settled(&review)) {
                            inspector.alert(crate::inspector::Alert::new(
                                crate::inspector::AlertLevel::Error,
                                format!("Could not hand task {} to the Principal: {error}", review.task.0),
                            ));
                            // Nobody will review it: the pool lets the round go, unreviewed (so it
                            // teaches no specialist), rather than hold it for a review that never comes,
                            // chat's context has its result, and whoever holds its report for
                            // the verdict (the hub's shell) hears it ended unsaid, so the report
                            // is shown as it is rather than waiting for ever.
                            note(settled_note(&review.settlement.status, &review.settlement.answer));
                            pool.release(&review.task.0, review.round);
                            let (task, round, trace_id) =
                                (review.task.0.clone(), review.round, review.brief.trace_id.clone());
                            live.with_words(trace_id.clone().as_deref(), |words| {
                                let accepted = true;
                                let reviewed =
                                    ModuleEvent::Reviewed { task, accepted, said: false, round, words, trace_id };
                                let _ = forward.send(reviewed);
                            });
                        }
                    }
                    Some(review) => {
                        // A task settles on a bus thread of its own, out of chat's hearing: its
                        // result reaches chat's context from here.
                        note(settled_note(&review.settlement.status, &review.settlement.answer));
                        pool.accept_round(&review.task.0, review.round)
                    }
                    None => {}
                }
                if let Some(result) = result {
                    note(result);
                }
            }
        }
    });
    let mut module = Module {
        base_prompt: BasePrompt {
            book: crate::prompt_book::PromptBook::new(&paths),
            agent_name: settings.agent_name.clone(),
            user_ref: user_ref(&settings),
            self_file: paths.self_prompt(&settings.agent_name),
        },
        history: settings.chat.history_messages.max(4),
        channel,
        bus,
        inspector,
        out,
        valve,
        portrait,
        portrait_file: (settings.portrait.mode != crate::portrait::PortraitMode::Off).then_some(portrait_file),
        retry: settings.retry.clone(),
        history_dir,
        session,
        pool,
        live,
        principal,
        place,
        paths,
        scrubber,
        board,
        live_settings,
        chat_live,
        thread_models,
        models,
        lookup_tools,
        pending_lookup: None,
        stimuli,
        attaching,
    };
    tokio::spawn(async move {
        // What the user sent and no turn has taken yet, and stimuli a message stopped.
        let mut pending: VecDeque<ChatInput> = VecDeque::new();
        let mut deferred: VecDeque<Waiting> = left.into();
        let mut open = true;
        loop {
            // The user first, whatever else waits.
            while let Ok(input) = inbox.try_recv() {
                pending.push_back(input);
            }
            let says = pending.iter().position(|input| !matches!(input, ChatInput::Stimulus(_)));
            if let Some(at) = says {
                let input = pending.remove(at).expect("found");
                match input {
                    ChatInput::Say(mut said) => {
                        // Live assigns traces under its lock. Each trace has one destination and
                        // fits one turn, including every attachment supplied by the user.
                        module.live.take_up(&said.trace);
                        while let Ok(input) = inbox.try_recv() {
                            pending.push_back(input);
                        }
                        let mut texts = vec![said.text];
                        while let Some(at) = pending
                            .iter()
                            .position(|input| matches!(input, ChatInput::Say(more) if more.trace == said.trace))
                        {
                            let Some(ChatInput::Say(more)) = pending.remove(at) else { unreachable!() };
                            texts.push(more.text);
                            said.attachments.extend(more.attachments);
                        }
                        let count = texts.len();
                        texts.retain(|text| !text.trim().is_empty());
                        said.text = texts.join("\n\n");
                        let left = module.turn(&mut agent, said).await;
                        // What joined the answer too late for it is the next turn, from where
                        // it was said.
                        for said in left.into_iter().rev() {
                            pending.push_front(ChatInput::Say(said));
                        }
                        // The lookup the reply promised runs next, unless the user already
                        // said more, reset the session, or aborted (decision D114).
                        if let Some(request) = module.pending_lookup.take() {
                            while let Ok(input) = inbox.try_recv() {
                                pending.push_back(input);
                            }
                            let said = pending.iter().any(|input| matches!(input, ChatInput::Say(..)));
                            let moved = pending.iter().any(|input| matches!(input, ChatInput::Reset(_)));
                            if said || moved || module.live.stopped().is_some() {
                                module.live.finish();
                                // Nothing else of chat's answers the promise: it settles without
                                // words.
                                if !said {
                                    module.settle(request.pulse, request.parent_turn_id);
                                }
                            } else {
                                investigate_unseen(
                                    &mut module,
                                    &mut agent,
                                    request,
                                    &mut inbox,
                                    &mut pending,
                                    &mut open,
                                )
                                .await;
                            }
                        }
                        module.live.answered(count);
                    }
                    ChatInput::Reset(session) => {
                        // The history and the session it is of change together, so nothing said
                        // in the one is ever written into the file of the other.
                        agent.messages = load_history(&module.history_dir, &session);
                        module.session = session;
                        module.live.reset_done();
                    }
                    ChatInput::Context(message) => agent.messages.push(*message),
                    ChatInput::Stimulus(_) => unreachable!("taken below"),
                }
                continue;
            }
            // Then what the Principal asked chat to say: stopped ones first.
            let stimulus = deferred.pop_front().or_else(|| match pending.pop_front() {
                Some(ChatInput::Stimulus(stimulus)) => Some(stimulus),
                Some(other) => {
                    pending.push_front(other);
                    None
                }
                None => None,
            });
            if let Some(waiting) = stimulus {
                // Nobody hears it any more: it stays on disk for the next start.
                if module.live.closing() || module.out.is_closed() {
                    break;
                }
                let ended = convey_unseen(&mut module, &mut agent, &waiting, &mut inbox, &mut pending, &mut open).await;
                match ended {
                    Conveyed::Again => deferred.push_front(waiting),
                    Conveyed::Left => break,
                    Conveyed::Told { recorded: true } => module.told(&waiting),
                    // The live reply reached its listener. The pending file still owes the turn to the board.
                    Conveyed::Told { recorded: false } => {}
                    // Nothing was said: it settles all the same, with no words, so what follows
                    // its trace (`nypi send`, Telegram) does not wait for a reply that never comes
                    // (decision D133), unless more of the trace is to be told.
                    Conveyed::Quiet(pulse) => {
                        module.told(&waiting);
                        let trace_id = waiting.stimulus.trace_id.clone();
                        module.live.told(trace_id.clone().as_deref(), |words| {
                            if !words {
                                let _ = module.out.send(ModuleEvent::Replied {
                                    text: String::new(),
                                    pulse,
                                    signalled: false,
                                    lookup: false,
                                    stimulus: true,
                                    words,
                                    trace_id,
                                });
                            }
                        });
                    }
                }
                continue;
            }
            if !open {
                break;
            }
            match inbox.recv().await {
                Some(input) => pending.push_back(input),
                None => open = false,
            }
        }
    });
    Ok((handle, events))
}

/// What came in while a turn the user does not see yet runs: their words, and a move to another
/// session, stop it.
fn stop_for(live: &Live, input: &ChatInput) {
    match input {
        ChatInput::Say(..) => live.stop_unseen(Stop::Message),
        ChatInput::Reset(_) => live.stop_unseen(Stop::Reset),
        ChatInput::Stimulus(_) | ChatInput::Context(_) => false,
    };
}

/// Phrase a stimulus for the user, watching for them meanwhile. A message from them stops the
/// turn, to be phrased again after the user has been answered, and a move to another session, to
/// be phrased again there; the hub letting go of the
/// conversation stops it too, and leaves it for the next start (decision D133).
async fn convey_unseen(
    module: &mut Module,
    agent: &mut Agent,
    waiting: &Waiting,
    inbox: &mut mpsc::UnboundedReceiver<ChatInput>,
    pending: &mut VecDeque<ChatInput>,
    open: &mut bool,
) -> Conveyed {
    let (live, out) = (module.live.clone(), module.out.clone());
    let Some(scope) = live.begin_convey() else { return Conveyed::Left };
    let turn = module.convey(agent, waiting, scope);
    tokio::pin!(turn);
    loop {
        tokio::select! {
            ended = &mut turn => {
                live.finish();
                return ended;
            }
            _ = out.closed(), if !live.closing() => live.close(),
            input = inbox.recv(), if *open => match input {
                Some(input) => {
                    stop_for(&live, &input);
                    pending.push_back(input);
                }
                None => *open = false,
            },
        }
    }
}

/// Run the lookup a reply promised, watching for the user meanwhile (decision D114). A message
/// from them stops it for good: what it had begun to show is taken back, and the new message is
/// answered instead.
async fn investigate_unseen(
    module: &mut Module,
    agent: &mut Agent,
    request: LookupRequest,
    inbox: &mut mpsc::UnboundedReceiver<ChatInput>,
    pending: &mut VecDeque<ChatInput>,
    open: &mut bool,
) {
    let mut lookup = module.lookup_agent(agent);
    let live = module.live.clone();
    let scope = live.lookup_runs(lookup.handle());
    let run = module.investigate(agent, &mut lookup, request, scope);
    tokio::pin!(run);
    loop {
        tokio::select! {
            () = &mut run => return,
            input = inbox.recv(), if *open => match input {
                Some(input) => {
                    stop_for(&live, &input);
                    pending.push_back(input);
                }
                None => *open = false,
            },
        }
    }
}

/// Chat's side of the conversation across turns: what it reads and tells with, where it writes,
/// and what the turn under way shares with the user's side (`turn.rs` runs the turns).
struct Module {
    /// Read again at every turn, so a prompt saved on the board applies from the next one (D106).
    base_prompt: BasePrompt,
    history: usize,
    channel: String,
    bus: PulseBus,
    inspector: Arc<Inspector>,
    out: mpsc::UnboundedSender<ModuleEvent>,
    /// Chat is where conversation happens, so it gets relevant memories too (decision D32).
    valve: Option<crate::valve::MemoryValve>,
    /// And it is where the user says the most about themselves (decision D35).
    portrait: Option<Arc<crate::portrait::PortraitKeeper>>,
    portrait_file: Option<crate::portrait::Portrait>,
    retry: nypi_ai::retry::RetryPolicy,
    /// Where chat's history is kept, one file per worker session.
    history_dir: std::path::PathBuf,
    /// The worker session chat's history is of.
    session: String,
    pool: TaskPool,
    /// What chat is doing, shared with the user's side, and where the user was (decision D129).
    live: Arc<Live>,
    principal: PrincipalHandle,
    place: Arc<crate::place::Place>,
    paths: crate::config::Paths,
    scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
    /// Where chat says what it is doing while a turn is in flight (decision D88).
    board: Option<Arc<crate::board_link::BoardLink>>,
    live_settings: Arc<crate::live_settings::LiveSettings>,
    /// How chat follows the Conversation model (`chat.model`, else the work model; decision D152).
    chat_live: crate::live_settings::SlotLive,
    /// The last model Chat actually selected, for a reconnect while a new setting is invalid.
    thread_models: Option<crate::runtime::ThreadModels>,
    models: nypi_ai::models::ModelRegistry,
    /// What a lookup reads with (decision D114): NyPi's own state, the stores, the devices, and
    /// the web, all read-only.
    lookup_tools: Vec<Arc<dyn Tool>>,
    /// The lookup the last reply promised, run next.
    pending_lookup: Option<LookupRequest>,
    /// What chat was asked to tell and has not yet (decision D133).
    stimuli: Stimuli,
    /// How what the user attaches is put on their message (decision D141).
    attaching: Arc<Attaching>,
}

impl Module {
    /// `waiting` needs no telling any more.
    fn told(&self, waiting: &Waiting) {
        if let Err(error) = self.stimuli.told(&waiting.id) {
            self.inspector.record(CHAT_MODULE, serde_json::json!({ "stimulusNotCleared": error.to_string() }));
        }
    }
}
