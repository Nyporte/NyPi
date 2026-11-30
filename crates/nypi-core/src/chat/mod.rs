//! The chat module (decision D84): the information and interaction plane of a conversation,
//! and the only part of Lucia that speaks to the user. It runs on the fast model, reads
//! everything (Lucia's stores, the work under way, NyPi's own state, files on the devices, and
//! public web pages, quickly and never waiting on an approval, crate::introspect and
//! crate::observe), and acts on nothing. The Principal (crate::principal) comes back with a
//! stimulus, which chat tells the user in Lucia's one voice.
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
//! (`log`), and what the model reads, put into words (`render`). How a turn runs is `turn`; this
//! module holds the handle front ends talk through and the loop that orders what comes in.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::anyhow;
use nypi_agent::{Agent, AgentConfig, AgentEvent, AgentHandle, ExecutionMode, Tool};
use nypi_ai::auth::resolve_model_key;
use nypi_ai::{Message, StreamFn, ThinkingLevel};
use tokio::sync::mpsc;

use crate::inspector::Inspector;
use crate::principal::{PrincipalHandle, Started, Stimulus, Trigger};
use crate::pulse::{Delivery, PulseBus, PulseId, PulseKind, PulsePayload, PulseSource, Subscription};
use crate::retry::RetryNotice;
use crate::runtime::{RunOutcome, Runtime};
use crate::task_pool::TaskPool;
use crate::worker::{self, WorkerEvent, WorkerHandle};

mod history;
mod log;
mod marker;
mod render;
mod turn;

pub use log::{SignalFired, ToolStep, TurnRecord, read_turns};

use history::load_history;
use render::{BasePrompt, settled_note, user_ref};
use turn::LookupRequest;

/// The module name on pulses chat publishes.
pub const CHAT_MODULE: &str = "chat";

#[derive(Debug)]
pub enum ModuleEvent {
    Chat {
        event: AgentEvent,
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
    },
    /// A reply that had begun to show was stopped because the user spoke (decision D101):
    /// interfaces drop what they showed of it. It is phrased again after the user is answered.
    ChatCancelled,
    /// The chat model failed; `delegated` says whether the message went to the Principal.
    ChatFailed {
        error: String,
        delegated: bool,
    },
    /// The Principal reviewed a task's settlement (decisions D78 and D84). `accepted`: the task
    /// is through, and `said` tells whether chat was asked to tell the user of it (otherwise
    /// the worker's report is the answer, as before). Not accepted: it was sent back for round
    /// `round`, which the user is not interrupted for.
    Reviewed {
        task: String,
        accepted: bool,
        said: bool,
        round: u32,
    },
    /// One of the Principal's activations finished (or never ran: `seq` 0), with its decision.
    ActivationFinished {
        decision: crate::principal::Decision,
    },
    /// Chat's reply failed with a transient error and is retried, or the retries are over.
    Retry {
        notice: RetryNotice,
    },
    Worker(WorkerEvent),
}

#[derive(Default)]
pub struct ChatOptions {
    /// `provider/id`; defaults to `settings.chat.model`.
    pub model: Option<String>,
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
    Say(String, Option<crate::place::Focus>),
    /// The Principal asks chat to tell the user something.
    Stimulus(Stimulus),
    Reset,
    Context(Box<Message>),
}

/// What the user's side and chat's turns share (decision D82): whether a turn the user sees
/// is running, so a message joins it, and the conversation as it stands.
struct Live {
    /// Held while a message is placed, so a turn that is ending cannot miss it.
    running: Mutex<bool>,
    agent: AgentHandle,
    /// The messages of the conversation up to now, and those that joined the running turn.
    conversation: Mutex<Vec<Message>>,
    focus: Arc<Mutex<Option<crate::place::Focus>>>,
    bus: PulseBus,
    channel: String,
    /// A lookup is promised or under way (decision D114): chat is still answering, but a
    /// message stops it rather than joining it.
    lookup: AtomicBool,
    /// The handle of a lookup currently running, so `ChatHandle::abort` stops it too.
    lookup_agent: Mutex<Option<AgentHandle>>,
    /// Set by `ChatHandle::abort` while a lookup is promised or running, closing any race
    /// before `lookup_agent` is registered.
    lookup_aborted: AtomicBool,
}

/// Front ends talk to Lucia through this when the chat module is on.
#[derive(Clone)]
pub struct ChatHandle {
    inputs: mpsc::UnboundedSender<ChatInput>,
    agent: AgentHandle,
    worker: WorkerHandle,
    pool: TaskPool,
    principal: PrincipalHandle,
    /// Whether the Principal reviews a task's settlement before the user hears of it.
    reviews: bool,
    live: Arc<Live>,
}

impl ChatHandle {
    /// Queue a user message; turns run one at a time, in order.
    pub fn say(&self, text: impl Into<String>) {
        self.say_from(text, None);
    }

    /// The same, from an interface whose ambient focus is `focus`: the device and folder the
    /// user is at (decision D79). While chat is answering, the message joins that answer
    /// instead of waiting for a turn of its own.
    pub fn say_from(&self, text: impl Into<String>, focus: Option<crate::place::Focus>) {
        let text = text.into();
        let running = self.live.running.lock().unwrap();
        if *running {
            if focus.is_some() {
                *self.live.focus.lock().unwrap() = focus;
            }
            let message = Message::user_text(text.clone());
            self.live.conversation.lock().unwrap().push(message.clone());
            self.live.bus.publish(
                PulseSource::user(&self.live.channel),
                None,
                PulsePayload::UserMessage { delivery: Delivery::Steer, text },
            );
            self.live.agent.steer(message);
            return;
        }
        let _ = self.inputs.send(ChatInput::Say(text, focus));
    }

    /// Add `message` to chat's context without a turn: what the user's own shell command printed,
    /// so the next message is answered with it in view.
    pub fn add_context(&self, message: Message) {
        let _ = self.inputs.send(ChatInput::Context(Box::new(message)));
    }

    /// Forget the chat history (with a new worker session).
    pub fn reset(&self) {
        let _ = self.inputs.send(ChatInput::Reset);
    }

    /// Stop the chat turn (including any read-only lookup under way) and every working task.
    /// Returns whether a task was running.
    pub fn abort(&self) -> bool {
        self.agent.abort();
        if self.live.lookup.load(Ordering::SeqCst) {
            self.live.lookup_aborted.store(true, Ordering::SeqCst);
        }
        if let Some(lookup) = self.live.lookup_agent.lock().unwrap().as_ref() {
            lookup.abort();
        }
        self.pool.cancel_all()
    }

    /// The conversation's tasks.
    /// Whether chat is answering the user now (a stimulus being phrased is not counted).
    pub fn is_answering(&self) -> bool {
        *self.live.running.lock().unwrap() || self.live.lookup.load(Ordering::SeqCst)
    }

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
        self.reviews.then(|| self.pool.key_of(task)).flatten()
    }

    pub fn worker(&self) -> &WorkerHandle {
        &self.worker
    }
}

/// Split the runtime into its three planes (decision D84): the runtime becomes the worker, the
/// Principal decides on the strongest model, and the chat module on the fast model talks.
pub fn start(
    runtime: Runtime,
    options: ChatOptions,
) -> anyhow::Result<(ChatHandle, mpsc::UnboundedReceiver<ModuleEvent>)> {
    let reads_cache = options.reads.clone().unwrap_or_default();
    let reference = options
        .model
        .or_else(|| runtime.settings.chat.model.clone())
        .ok_or_else(|| anyhow!("No chat model: set chat.model in settings"))?;
    let model = runtime.registry.find(&reference).cloned().ok_or_else(|| anyhow!("Unknown chat model: {reference}"))?;
    let settings = runtime.settings.clone();
    let config = AgentConfig {
        api_key: resolve_model_key(&model, &runtime.paths.auth()),
        model,
        thinking: ThinkingLevel::parse(&settings.chat.thinking).unwrap_or_default(),
        system_prompt: String::new(),
        tools: Vec::new(),
        hooks: Vec::new(),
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
        // Its calls are judged and recorded like the worker's: a schedule's command is asked about.
        hooks: vec![runtime.inspector() as Arc<dyn nypi_agent::ToolHooks>],
        turn_hooks: None,
        stream_fn: options.principal_stream_fn.unwrap_or_else(|| runtime.agent.config.stream_fn.clone()),
        tool_execution: ExecutionMode::Sequential,
        max_tokens: None,
        temperature: None,
        session_id: None,
    };
    let principal_live = {
        let alerts = runtime.inspector();
        crate::principal::PrincipalLive {
            settings: runtime.live_settings(),
            models: runtime.registry.clone(),
            started: (settings.principal.model.clone(), runtime.model().reference()),
            on: principal_config.model.reference(),
            cursor: Default::default(),
            warn: Arc::new(move |warning| {
                alerts.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, warning))
            }),
        }
    };
    let self_prompt = std::fs::read_to_string(runtime.paths.self_prompt(&settings.agent_name)).unwrap_or_default();
    let channel = runtime.channel().to_string();
    let bus = runtime.pulses().clone();
    let inspector = runtime.inspector();
    let settled = bus.subscribe(CHAT_MODULE, &[PulseKind::RunSettled]);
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
    let scrubber = Arc::new(nypi_vault::secrets::LiveScrubber::new(&paths.home));
    let focus: Arc<Mutex<Option<crate::place::Focus>>> = Arc::default();
    // What chat may read itself, and the Principal's stores, from the worker's own tools,
    // before they move with it.
    let mut reads = crate::introspect::read_only_tools(&runtime.agent.config.tools);
    reads.extend(crate::introspect::device_reads(
        &runtime.device_read_tools(),
        runtime.inspector(),
        focus.clone(),
        place.is_routed().then(|| place.here_name()).flatten(),
    ));
    reads.extend(crate::introspect::web_reads(runtime.inspector(), scrubber.clone()));
    let store_tools: Vec<Arc<dyn Tool>> = runtime
        .agent
        .config
        .tools
        .iter()
        .filter(|tool| {
            let name = tool.definition().name;
            nypi_vault::tools::VAULT_TOOLS.contains(&name.as_str())
                || ["goals", "memory", "asset_manage", "schedule"].contains(&name.as_str())
        })
        .cloned()
        .collect();
    // The Principal's review costs a call per settled task. A scripted test model would spend
    // its next scripted reply on it, so with one it runs only when asked for by name.
    let reviews = match settings.chat.review {
        crate::config::ReviewMode::Off => false,
        crate::config::ReviewMode::Always => true,
        crate::config::ReviewMode::Auto => config.model.api != nypi_ai::Api::Faux,
    };
    let max_rounds = settings.tasks.max_review_rounds;
    // Chat's side of the conversation is kept beside the worker's session, so a restart of the
    // hub or a thread closed when idle does not cost the user what was said.
    let history_dir = paths.home.join("chat");
    let earlier = load_history(&history_dir, &runtime.session_id());
    let mut runtime = runtime;
    runtime.set_task_owner("worker");
    let (worker, mut worker_events) = worker::spawn(runtime);

    let pool = TaskPool::new(worker.clone(), settings.tasks.max_concurrent, vault.clone());
    let started: Started = Arc::default();
    let (inputs, mut inbox) = mpsc::unbounded_channel();
    let (out, events) = mpsc::unbounded_channel();
    let principal_api = principal_config.model.api;
    let principal = crate::principal::start(crate::principal::PrincipalParts {
        config: principal_config,
        live: Some(principal_live),
        store_tools,
        pool: pool.clone(),
        started: started.clone(),
        stimulate: {
            let inputs = inputs.clone();
            Arc::new(move |stimulus| {
                let _ = inputs.send(ChatInput::Stimulus(stimulus));
            })
        },
        reviewed: {
            let out = out.clone();
            Arc::new(move |task, accepted, said, round| {
                let _ = out.send(ModuleEvent::Reviewed { task, accepted, said, round });
            })
        },
        finished: {
            let out = out.clone();
            Arc::new(move |decision| {
                let _ = out.send(ModuleEvent::ActivationFinished { decision });
            })
        },
        paths: paths.clone(),
        agent_name: settings.agent_name.clone(),
        user_ref: user_ref(&settings),
        self_prompt: self_prompt.clone(),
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
        dmn: settings.dmn.clone(),
        batch_hold: std::time::Duration::from_secs(settings.tasks.batch_hold_seconds),
        retry: settings.retry.clone(),
        inspector: inspector.clone(),
        reads: reads_cache.clone(),
    });
    let mut agent = Agent::new(config, earlier);
    let live = Arc::new(Live {
        running: Mutex::new(false),
        agent: agent.handle(),
        conversation: Mutex::default(),
        focus: focus.clone(),
        bus: bus.clone(),
        channel: channel.clone(),
        lookup: AtomicBool::new(false),
        lookup_agent: Mutex::default(),
        lookup_aborted: AtomicBool::new(false),
    });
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
    let handle = ChatHandle {
        inputs: inputs.clone(),
        agent: agent.handle(),
        worker: worker.clone(),
        pool: pool.clone(),
        principal: principal.clone(),
        reviews,
        live: live.clone(),
    };

    // Every event of the tasks goes on to whoever draws them. A settlement of a task the pool
    // started is the Principal's to review (P1), or, without reviews, the end of that task.
    let forward = out.clone();
    tokio::spawn({
        let (pool, principal, inputs) = (pool.clone(), principal.clone(), inputs.clone());
        async move {
            while let Some(event) = worker_events.recv().await {
                let (review, beside) = match &event {
                    WorkerEvent::Settled { outcome, .. } => {
                        (pool.own_task().and_then(|task| pool.settled(&task, outcome)), false)
                    }
                    WorkerEvent::Beside { task, event } => match &**event {
                        WorkerEvent::Settled { outcome, .. } => (pool.settled(task, outcome), true),
                        _ => (None, false),
                    },
                    _ => (None, false),
                };
                if forward.send(ModuleEvent::Worker(event)).is_err() {
                    break;
                }
                match review {
                    Some(review) if reviews => {
                        principal.wake(Trigger::settled(&review));
                    }
                    Some(review) => {
                        // A task beside the conversation settles on a bus thread of its own, out
                        // of chat's hearing: its result reaches chat's context from here.
                        if beside {
                            let note = settled_note(&review.settlement.status, &review.settlement.answer);
                            let _ = inputs.send(ChatInput::Context(Box::new(note)));
                        }
                        pool.release(&review.task)
                    }
                    None => {}
                }
            }
        }
    });
    let mut module = Module {
        base_prompt: BasePrompt {
            book: crate::prompt_book::PromptBook::new(&paths),
            agent_name: settings.agent_name.clone(),
            user_ref: user_ref(&settings),
            self_prompt,
        },
        history: settings.chat.history_messages.max(4),
        channel,
        bus,
        inspector,
        settled,
        worker,
        cause: Arc::default(),
        out,
        valve,
        portrait,
        portrait_file: (settings.portrait.mode != crate::portrait::PortraitMode::Off).then_some(portrait_file),
        retry: settings.retry.clone(),
        history_dir,
        pool,
        started,
        reviews,
        focus,
        live,
        principal,
        place,
        paths,
        scrubber,
        board,
        preempted: Arc::default(),
        live_settings,
        live_cursor: Default::default(),
        models,
        lookup_tools,
        lookup_started: (settings.chat.lookup_model.clone(), settings.chat.lookup_thinking.clone()),
        pending_lookup: None,
    };
    tokio::spawn(async move {
        // What the user sent and no turn has taken yet, and stimuli a message stopped.
        let mut pending: VecDeque<ChatInput> = VecDeque::new();
        let mut deferred: VecDeque<Stimulus> = VecDeque::new();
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
                    ChatInput::Say(text, focus) => {
                        // Several messages that arrived together are one turn.
                        let (mut texts, mut focus) = (vec![text], focus);
                        while let Some(ChatInput::Say(..)) = pending.get(at) {
                            let Some(ChatInput::Say(text, more)) = pending.remove(at) else { break };
                            texts.push(text);
                            focus = more.or(focus);
                        }
                        *module.focus.lock().unwrap() = focus;
                        let left = module.turn(&mut agent, &texts.join("\n\n")).await;
                        // What joined the answer too late for it is the next turn.
                        for text in left.into_iter().rev() {
                            pending.push_front(ChatInput::Say(text, None));
                        }
                        // The lookup the reply promised runs next, unless the user already
                        // said more, reset the session, or aborted (decision D114).
                        if let Some(request) = module.pending_lookup.take() {
                            while let Ok(input) = inbox.try_recv() {
                                pending.push_back(input);
                            }
                            let superseded =
                                pending.iter().any(|input| matches!(input, ChatInput::Say(..) | ChatInput::Reset));
                            let aborted = module.live.lookup_aborted.swap(false, Ordering::SeqCst);
                            if superseded || aborted {
                                module.live.lookup.store(false, Ordering::SeqCst);
                                if aborted && !superseded {
                                    let _ = module.out.send(ModuleEvent::Replied {
                                        text: String::new(),
                                        pulse: request.pulse,
                                        signalled: false,
                                        lookup: false,
                                        stimulus: false,
                                    });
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
                    }
                    ChatInput::Reset => agent.messages.clear(),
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
            if let Some(stimulus) = stimulus {
                if let Some(again) =
                    convey_unseen(&mut module, &mut agent, stimulus, &mut inbox, &mut pending, &mut open).await
                {
                    deferred.push_front(again);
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

/// Phrase a stimulus for the user, watching for them meanwhile. A message from them stops the
/// turn: the stimulus is handed back (Some) to be phrased after the user has been answered.
async fn convey_unseen(
    module: &mut Module,
    agent: &mut Agent,
    stimulus: Stimulus,
    inbox: &mut mpsc::UnboundedReceiver<ChatInput>,
    pending: &mut VecDeque<ChatInput>,
    open: &mut bool,
) -> Option<Stimulus> {
    let (preempted, abort) = (module.preempted.clone(), agent.handle());
    preempted.store(false, Ordering::SeqCst);
    let turn = module.convey(agent, stimulus);
    tokio::pin!(turn);
    loop {
        tokio::select! {
            again = &mut turn => return again,
            input = inbox.recv(), if *open => match input {
                Some(input) => {
                    if matches!(input, ChatInput::Say(..)) && !preempted.swap(true, Ordering::SeqCst) {
                        abort.abort();
                    }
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
    struct ClearLookup<'a>(&'a Mutex<Option<AgentHandle>>);
    impl Drop for ClearLookup<'_> {
        fn drop(&mut self) {
            *self.0.lock().unwrap() = None;
        }
    }

    let preempted = module.preempted.clone();
    preempted.store(false, Ordering::SeqCst);
    let mut lookup = module.lookup_agent(agent);
    let abort = lookup.handle();
    let live = module.live.clone();
    *live.lookup_agent.lock().unwrap() = Some(abort.clone());
    let _clear = ClearLookup(&live.lookup_agent);
    if live.lookup_aborted.load(Ordering::SeqCst) {
        abort.abort();
    }
    let run = module.investigate(agent, &mut lookup, request);
    tokio::pin!(run);
    loop {
        tokio::select! {
            () = &mut run => return,
            input = inbox.recv(), if *open => match input {
                Some(input) => {
                    if matches!(input, ChatInput::Say(..) | ChatInput::Reset)
                        && !preempted.swap(true, Ordering::SeqCst)
                    {
                        abort.abort();
                    }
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
    settled: Subscription,
    worker: WorkerHandle,
    cause: Arc<Mutex<Option<PulseId>>>,
    out: mpsc::UnboundedSender<ModuleEvent>,
    /// Chat is where conversation happens, so it gets relevant memories too (decision D32).
    valve: Option<crate::valve::MemoryValve>,
    /// And it is where the user says the most about themselves (decision D35).
    portrait: Option<Arc<crate::portrait::PortraitKeeper>>,
    portrait_file: Option<crate::portrait::Portrait>,
    retry: nypi_ai::retry::RetryPolicy,
    /// Where chat's history is kept, one file per worker session.
    history_dir: std::path::PathBuf,
    pool: TaskPool,
    /// The pulses of the runs the Principal started: their settlements are reviewed, not noted.
    started: Started,
    reviews: bool,
    /// Where the user was when they said the message being answered.
    focus: Arc<Mutex<Option<crate::place::Focus>>>,
    live: Arc<Live>,
    principal: PrincipalHandle,
    place: Arc<crate::place::Place>,
    paths: crate::config::Paths,
    scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
    /// Where chat says what it is doing while a turn is in flight (decision D88).
    board: Option<Arc<crate::board_link::BoardLink>>,
    /// Set when a user message stopped the unseen turn under way.
    preempted: Arc<AtomicBool>,
    live_settings: Arc<crate::live_settings::LiveSettings>,
    live_cursor: crate::live_settings::LiveCursor,
    models: nypi_ai::models::ModelRegistry,
    /// What a lookup reads with (decision D114): NyPi's own state, the stores, the devices, and
    /// the web, all read-only.
    lookup_tools: Vec<Arc<dyn Tool>>,
    /// `chat.lookupModel` and `chat.lookupThinking` when the hub started.
    lookup_started: (Option<String>, Option<String>),
    /// The lookup the last reply promised, run next.
    pending_lookup: Option<LookupRequest>,
}
