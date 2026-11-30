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

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::anyhow;
use nypi_agent::{Agent, AgentConfig, AgentEvent, AgentHandle, EventSink, ExecutionMode, Tool};
use nypi_ai::auth::resolve_model_key;
use nypi_ai::{ContentBlock, Message, StopReason, StreamFn, ThinkingLevel};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::config::Settings;
use crate::inspector::Inspector;
use crate::principal::{PrincipalHandle, Started, Stimulus, Trigger};
use crate::pulse::{Delivery, PulseBus, PulseId, PulseKind, PulsePayload, PulseSource, Subscription};
use crate::retry::{Next, RetryNotice, RetryState};
use crate::runtime::{RunOutcome, Runtime};
use crate::task_pool::TaskPool;
use crate::worker::{self, WorkerEvent, WorkerHandle};

/// The module name on pulses chat publishes.
pub const CHAT_MODULE: &str = "chat";
/// A long worker report is cut to this many characters in chat's context; the user saw all of it.
const RESULT_CONTEXT_CHARS: usize = 4000;
/// The recent conversation a signal is handed with: this many messages, the newest last.
const CONVERSATION_MESSAGES: usize = 12;
/// One message of it is cut past this many characters (a long stack trace fits), and all of
/// it past `CONVERSATION_CHARS`, the oldest first.
const CONVERSATION_MESSAGE_CHARS: usize = 4000;
const CONVERSATION_CHARS: usize = 12_000;
/// A read's output, as the turn log and a signal's digest keep it.
const LOGGED_OUTPUT_CHARS: usize = 2000;
const GATHERED_CHARS: usize = 600;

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

/// A lookup the first reply promised (decision D114): run right after it, unless the user
/// says something first.
struct LookupRequest {
    /// The turn whose reply it follows.
    parent_turn_id: String,
    user_text: String,
    /// What chat already told the user.
    opening: String,
    focus: Option<crate::place::Focus>,
    pulse: PulseId,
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

/// How a turn's events reach the user.
#[derive(Clone)]
struct Shown {
    /// Who or what the turn answers, for the board.
    origin: String,
    /// None: as they happen, since the user asked. Some: held while the reply could still be
    /// `SKIP`, then as they happen; the flag says whether they began to go out (decision D101).
    gate: Option<Arc<AtomicBool>>,
    /// When the first character of the reply went out (decision D114).
    first_text: Arc<Mutex<Option<Instant>>>,
}

impl Shown {
    fn new(origin: impl Into<String>, gate: Option<Arc<AtomicBool>>) -> Shown {
        Shown { origin: origin.into(), gate, first_text: Arc::default() }
    }

    fn open(&self) -> bool {
        self.gate.as_ref().is_none_or(|gate| gate.load(Ordering::SeqCst))
    }

    /// Whether any of the reply went out.
    fn showed_text(&self) -> bool {
        self.first_text.lock().unwrap().is_some()
    }

    /// From `began` to the first character shown, or to now when none was.
    fn ttft_ms(&self, began: Instant) -> u64 {
        let at = self.first_text.lock().unwrap().unwrap_or_else(Instant::now);
        u64::try_from(at.saturating_duration_since(began).as_millis()).unwrap_or(u64::MAX)
    }
}

/// Whether a reply that begins with `text` may still be `SKIP`: nothing yet but spaces and
/// punctuation, or a short beginning of the word, in any case.
fn may_be_skip(text: &str) -> bool {
    let text = text.trim_start_matches(|c: char| !c.is_alphanumeric());
    let word = text.trim_end_matches(|c: char| !c.is_alphanumeric());
    text.chars().count() <= 6
        && word.chars().all(|c| c.is_ascii_alphabetic())
        && "SKIP".starts_with(&word.to_ascii_uppercase())
}

async fn run_agent(agent: &mut Agent, prompts: Option<Vec<Message>>, tx: &EventSink) -> Vec<Message> {
    match prompts {
        Some(prompts) => agent.prompt(prompts, tx).await,
        None => agent.continue_run(tx).await,
    }
}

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

/// One turn of chat's, as `chat/turns.jsonl` keeps it (decision D84).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnRecord {
    pub turn_id: String,
    pub at: String,
    /// `userSay`, `chatLookup` (decision D114), or `principalStimulus`.
    pub origin: String,
    /// A `chatLookup` turn's `userSay` turn, whose reply it follows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_turn_id: Option<String>,
    pub focus: Option<crate::place::Focus>,
    pub user_text: Option<String>,
    pub stimulus: Option<Stimulus>,
    pub recalled_memories: Vec<String>,
    pub thinking: String,
    pub tool_calls: Vec<ToolStep>,
    pub signals_fired: Vec<SignalFired>,
    pub reply_text: String,
    pub skipped: bool,
    pub tokens: u64,
    pub cost: f64,
    /// How the turn's model calls were spent (decision D107): the model, the turn's time from
    /// its first message to its log line, and the tokens as the provider bills them (`input`
    /// is what was not read from its cache). Zero in turns logged before D107.
    pub model: String,
    pub duration_ms: u64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    /// From the turn's start to the first character the user saw (decision D114); the whole
    /// turn when none was shown. Zero in turns logged before.
    pub ttft_ms: u64,
    /// The causal trace it belongs to (decision D121): a user's turn begins one under its own
    /// id, a lookup is of its turn's, and a stimulus turn of the trace the Principal's work was
    /// of. None in turns logged before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

/// When a message was made, in milliseconds since the epoch.
pub(crate) fn message_time(message: &Message) -> i64 {
    match message {
        Message::System(m) => m.timestamp,
        Message::User(m) => m.timestamp,
        Message::Assistant(m) => m.timestamp,
        Message::ToolResult(m) => m.timestamp,
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolStep {
    pub name: String,
    pub arguments: Value,
    pub duration_ms: u64,
    pub output_excerpt: String,
    pub timed_out: bool,
    pub is_error: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SignalFired {
    pub topic: String,
    pub urgency: String,
    pub activation_id: String,
}

/// Every turn of the log, oldest first.
pub fn read_turns(paths: &crate::config::Paths) -> Vec<TurnRecord> {
    std::fs::read_to_string(paths.chat_turns())
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

impl Module {
    /// Run a chat turn, retrying a reply that failed with a transient error as worker runs do
    /// (decision D43). Its events and retry notices go out as they happen once `shown` lets
    /// them (decision D101). Every event is returned, for the turn log and to show a turn the
    /// gate held whole after all.
    async fn run_turn(
        &self,
        agent: &mut Agent,
        prompts: Vec<Message>,
        cause: &PulseId,
        shown: &Shown,
    ) -> (Vec<Message>, Vec<AgentEvent>) {
        let retry = RetryState::default();
        let mut seen = Vec::new();
        let mut added = self.run_once(agent, Some(prompts), cause, shown, &mut seen).await;
        let mut batch = 0;
        loop {
            let live = shown.open();
            let notify = |notice| {
                if live {
                    self.retry_notice(notice, cause);
                }
            };
            let Next::Retry { delay_ms } = retry.after_run(&self.retry, &added[batch..], notify) else { break };
            if !nypi_ai::retry::back_off(delay_ms, &agent.abort_signal()).await {
                if let Some(notice) = retry.cancelled().filter(|_| shown.open()) {
                    self.retry_notice(notice, cause);
                }
                break;
            }
            crate::retry::drop_failed_reply(agent);
            batch = added.len();
            added.extend(self.run_once(agent, None, cause, shown, &mut seen).await);
        }
        (added, seen)
    }

    /// One agent run: from `prompts`, or continued from the transcript when there are none.
    /// Its events go out as `shown` says; a gated turn's are held until its reply is clearly
    /// not `SKIP`, then the held ones go out together and the rest as they come (decision D101).
    async fn run_once(
        &self,
        agent: &mut Agent,
        prompts: Option<Vec<Message>>,
        cause: &PulseId,
        shown: &Shown,
        seen: &mut Vec<AgentEvent>,
    ) -> Vec<Message> {
        let (tx, mut rx) = mpsc::unbounded_channel::<AgentEvent>();
        let (out, inspector, cause) = (self.out.clone(), self.inspector.clone(), cause.clone());
        let (shown, preempted) = (shown.clone(), self.preempted.clone());
        let mut plane = crate::board_link::PlaneReporter::new(self.board.clone(), "chat", cause.0.clone())
            .describe(shown.origin.clone(), agent.config.model.id.clone());
        let forwarder = tokio::spawn(async move {
            let mut kept = Vec::new();
            let mut held = Vec::new();
            let mut text = String::new();
            // Markers are taken off as the reply streams (decision D114): nothing of them is
            // kept, logged, shown, or sent to the board.
            let mut markers = MarkerFilter::default();
            let first_text = shown.first_text.clone();
            let mut emit = |event: AgentEvent| {
                if let AgentEvent::MessageUpdate { event: nypi_ai::StreamEvent::TextDelta { delta, .. } } = &event
                    && !delta.is_empty()
                {
                    first_text.lock().unwrap().get_or_insert_with(Instant::now);
                }
                inspector.record_module_event(CHAT_MODULE, &event, Some(&cause));
                plane.observe(&event);
                let _ = out.send(ModuleEvent::Chat { event });
            };
            while let Some(raw) = rx.recv().await {
                for event in markers.filter(raw) {
                    kept.push(event.clone());
                    if let Some(gate) = shown.gate.as_ref().filter(|gate| !gate.load(Ordering::SeqCst)) {
                        if let AgentEvent::MessageUpdate { event: nypi_ai::StreamEvent::TextDelta { delta, .. } } =
                            &event
                        {
                            text.push_str(delta);
                        }
                        held.push(event);
                        if may_be_skip(&text) || preempted.load(Ordering::SeqCst) {
                            continue;
                        }
                        gate.store(true, Ordering::SeqCst);
                        held.drain(..).for_each(&mut emit);
                        continue;
                    }
                    emit(event);
                }
            }
            // Nothing of a turn still held went out, so there is nothing to end.
            if shown.open() {
                let aborted = kept.iter().rev().any(|event| {
                    matches!(event, AgentEvent::TurnEnd { message, .. } if message.stop_reason == StopReason::Aborted)
                });
                match preempted.load(Ordering::SeqCst) || aborted {
                    true => plane.cancel(),
                    false => plane.finish(),
                }
            }
            kept
        });
        let added = run_agent(agent, prompts, &tx).await;
        drop(tx);
        seen.extend(forwarder.await.unwrap_or_default());
        added
    }

    fn retry_notice(&self, notice: RetryNotice, cause: &PulseId) {
        self.inspector.record(CHAT_MODULE, json!({ "retry": &notice, "cause": cause }));
        let _ = self.out.send(ModuleEvent::Retry { notice });
    }

    /// Before a turn: the system prompt as it reads now, and the model and thinking level the
    /// settings chose since the last turn (decision D106). Turning chat on or off still takes
    /// a restart: a `chat.model` taken out keeps the model chat has.
    fn prepare(&mut self, agent: &mut Agent) {
        if let Some(warning) = crate::live_settings::follow(
            &mut agent.config,
            &self.live_settings,
            &mut self.live_cursor,
            &self.models,
            &self.paths.auth(),
            ("chat.model", "chat.thinking"),
        ) {
            self.inspector.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, warning));
        }
        agent.config.system_prompt = self.system_prompt();
    }

    /// The system prompt: who chat is, `<self>`, and the portrait, and nothing that changes
    /// from turn to turn, so the provider's cache of the conversation holds (decisions D104,
    /// D113). What does change goes with each turn's message (`runtime_status`).
    fn system_prompt(&self) -> String {
        self.stable_prompt("chat")
    }

    /// `name`'s charter with `<self>` and the portrait, warning when a version of the user's had
    /// to be set aside.
    fn stable_prompt(&self, name: &str) -> String {
        let (prompt, warning) = stable_prompt(&self.base_prompt, name, self.portrait_file.as_ref());
        if let Some(warning) = warning {
            self.inspector.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, warning));
        }
        prompt
    }

    /// What changes from turn to turn, attached to the turn's message (decision D113): the date,
    /// where the user is, the devices, the tasks, and what the Principal is doing.
    fn runtime_status(&self) -> String {
        let focus = self.focus.lock().unwrap().clone();
        let here = self.place.here_name().unwrap_or_else(|| "this computer".into());
        let devices = crate::place::devices_section(&here, &self.place.devices());
        let approvals: Vec<String> = self
            .pool
            .waiting_approvals()
            .into_iter()
            .filter_map(|(task, event)| match event {
                crate::inspector::ApprovalEvent::Waiting { tool, summary, .. } => {
                    let task = task.map(|task| format!(" (task {task})")).unwrap_or_default();
                    Some(format!("- {tool}: {}{task}", clip(&summary, 160)))
                }
                crate::inspector::ApprovalEvent::Closed { .. } => None,
            })
            .take(STATUS_APPROVALS)
            .collect();
        let hour_ago = chrono::Utc::now() - chrono::Duration::hours(1);
        let alerts: Vec<String> = self
            .inspector
            .recent_alerts(20)
            .into_iter()
            .filter(|alert| alert.level != crate::inspector::AlertLevel::Notice)
            .filter(|alert| {
                chrono::DateTime::parse_from_rfc3339(&alert.at)
                    .is_ok_and(|at| at.with_timezone(&chrono::Utc) > hour_ago)
            })
            .take(STATUS_ALERTS)
            .map(|alert| {
                let level = if alert.level == crate::inspector::AlertLevel::Error { "error" } else { "warning" };
                format!("- {level}: {}", clip(&self.scrubber.scrub(&alert.message), 200))
            })
            .collect();
        render_runtime_status(&RuntimeStatus {
            today: chrono::Local::now().format("%Y-%m-%d %A").to_string(),
            focus: focus.map(|focus| focus.to_string()),
            devices,
            tasks: self.pool.describe(None),
            principal: self.principal.status().describe(),
            approvals: (!approvals.is_empty()).then(|| approvals.join("\n")),
            alerts: (!alerts.is_empty()).then(|| alerts.join("\n")),
        })
    }

    /// The agent a lookup runs on (decision D114): chat's own, with every read side by side, its
    /// own charter, and `chat.lookupModel` / `chat.lookupThinking` as the settings say now (chat's
    /// model and level without them). Its transcript is its own: only its reply joins chat's.
    fn lookup_agent(&self, chat: &Agent) -> Agent {
        let mut config = AgentConfig {
            tools: self.lookup_tools.clone(),
            tool_execution: ExecutionMode::Parallel,
            system_prompt: self.stable_prompt("chat-lookup"),
            hooks: Vec::new(),
            turn_hooks: None,
            session_id: None,
            ..chat.config.clone()
        };
        let model = self.live_settings.model("chat.lookupModel").unwrap_or_else(|| self.lookup_started.0.clone());
        if let Some(reference) = model
            && let Err(error) = crate::live_settings::switch(&mut config, &self.models, &self.paths.auth(), &reference)
        {
            self.inspector.alert(crate::inspector::Alert::new(
                crate::inspector::AlertLevel::Warning,
                format!("chat.lookupModel: {error}"),
            ));
        }
        let thinking = match self.live_settings.changed("chat.lookupThinking") {
            Some(value) => value.as_str().map(str::to_string),
            None => self.lookup_started.1.clone(),
        };
        if let Some(level) = thinking.as_deref().and_then(ThinkingLevel::parse) {
            config.thinking = config.model.clamp_thinking(level);
        }
        Agent::new(config, Vec::new())
    }

    /// A turn the user sees. Messages that arrive meanwhile join it; what arrived too late for
    /// it is returned, to be the next turn.
    async fn turn(&mut self, agent: &mut Agent, text: &str) -> Vec<String> {
        {
            let mut running = self.live.running.lock().unwrap();
            let mut conversation = agent.messages.clone();
            conversation.push(Message::user_text(text));
            *self.live.conversation.lock().unwrap() = conversation;
            *running = true;
        }
        self.answer(agent, text).await;
        let mut running = self.live.running.lock().unwrap();
        *running = false;
        agent
            .handle()
            .steering
            .take_all()
            .iter()
            .filter_map(|message| match message {
                Message::User(user) => Some(nypi_ai::text_of(&user.content)),
                _ => None,
            })
            .collect()
    }

    /// The first reply to the user's message (decision D114): at once, with no tools and
    /// memories by words only. Its marker says what follows: nothing, a lookup, or the
    /// Principal.
    async fn answer(&mut self, agent: &mut Agent, text: &str) {
        let began = Instant::now();
        let pulse = self.bus.publish(
            PulseSource::user(&self.channel),
            None,
            PulsePayload::UserMessage { delivery: Delivery::Prompt, text: text.to_string() },
        );
        *self.cause.lock().unwrap() = Some(pulse.clone());
        // A settlement the Principal reviews comes to the user through its stimulus.
        let reviewed = |pulse: &crate::pulse::Pulse| {
            self.reviews && pulse.causation.as_ref().is_some_and(|cause| self.started.lock().unwrap().contains(cause))
        };
        let mut prompts: Vec<Message> = std::iter::from_fn(|| self.settled.try_recv())
            .filter(|pulse| !reviewed(pulse))
            .filter_map(result_note)
            .collect();
        let mut message = Message::user_text(text);
        let mut recalled = Vec::new();
        if let Some(valve) = &self.valve
            && let Some(decision) = valve.consider_now(text, &agent.messages)
        {
            recalled = decision.surfaced.iter().map(|memory| format!("{}: {}", memory.id, memory.text)).collect();
            crate::valve::attach(&mut message, &decision);
            self.bus.publish(
                PulseSource::module("memory"),
                Some(pulse.clone()),
                PulsePayload::MemoryValve { decision },
            );
        }
        self.prepare(agent);
        attach_status(&mut message, self.runtime_status());
        prompts.push(message);

        let shown = Shown::new("the user", None);
        let (mut added, seen) = self.run_turn(agent, prompts, &pulse, &shown).await;
        let ttft_ms = shown.ttft_ms(began);
        let action = strip_reply(&mut added);
        strip_reply(&mut agent.messages);
        // A reply that failed is never kept or sent again (decision D104): in its place, a plain
        // note of where the message went, so the history reads as it happened.
        if drop_failed_turn(&mut agent.messages) {
            let model = &agent.config.model;
            let mut note = nypi_ai::AssistantMessage::empty(model.api.as_str(), &model.provider, &model.id);
            note.content = vec![ContentBlock::text(
                "(My reply failed; the message went to the Principal as it was said, which takes it from here.)",
            )];
            note.stop_reason = StopReason::Stop;
            note.timestamp = nypi_ai::now_ms();
            agent.messages.push(Message::Assistant(note));
        }
        let last = added.iter().rev().find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        });
        let focus = self.focus.lock().unwrap().clone();
        // The user's turn begins a causal trace under its own id (decision D121): whatever it
        // hands up, and whatever that starts, carries it.
        let turn_id = new_turn_id();
        if let Some(failed) = last.filter(|a| a.stop_reason == StopReason::Error) {
            strip_tool_turns(&mut agent.messages);
            trim_history(&mut agent.messages, self.history);
            self.keep(&agent.messages);
            // The chat model being down must not cost the user their request (principle B6):
            // it goes up to the Principal as it was said.
            let error = failed.error_message.clone().unwrap_or_else(|| "unknown error".into());
            let conversation = conversation_slice(&self.live.conversation.lock().unwrap()).unwrap_or_default();
            let activation = crate::principal::new_activation_id();
            let trigger =
                Trigger::user_signal(text, "normal", conversation, String::new(), focus.clone()).with_trace(&turn_id);
            let topic = trigger.topic();
            self.principal.wake_caused(activation.clone(), trigger, Some(pulse.clone()));
            self.log_turn(
                TurnRecord {
                    trace_id: Some(turn_id.clone()),
                    turn_id,
                    origin: "userSay".into(),
                    focus,
                    user_text: Some(text.to_string()),
                    recalled_memories: recalled,
                    signals_fired: vec![SignalFired { topic, urgency: "normal".into(), activation_id: activation }],
                    reply_text: format!("(the chat model failed: {error})"),
                    ttft_ms,
                    ..Default::default()
                },
                &added,
                &seen,
            );
            let _ = self.out.send(ModuleEvent::ChatFailed { error, delegated: true });
            return;
        }
        if let Some(portrait) = &self.portrait {
            portrait.after_turn();
        }
        let reply = last.map(|a| a.text()).unwrap_or_default();
        // A reply that was nothing but its marker still leaves a line in the history, so every
        // provider reads one reply for each message.
        if reply.trim().is_empty() && action != HandoffAction::None {
            let placeholder = match action {
                HandoffAction::Lookup => "(Looking it up.)",
                _ => "(Handed to the Principal.)",
            };
            set_last_reply(&mut agent.messages, placeholder);
        }
        // Keep `[[PRINCIPAL]]` / `[[INTERRUPT]]` in Stage 1's own transcript so past handoffs
        // stay positive examples for the model (decision D114). `MarkerFilter` already kept them
        // off the stream, `turns.jsonl`, and `PulsePayload::Reply`, and `conversation_slice`
        // strips them before the Principal or a lookup reads the transcript.
        if let Some(marker) = action.principal_marker() {
            append_marker(&mut agent.messages, marker);
        }
        strip_tool_turns(&mut agent.messages);
        trim_history(&mut agent.messages, self.history);
        self.keep(&agent.messages);
        self.bus.publish(
            PulseSource::module(CHAT_MODULE),
            Some(pulse.clone()),
            PulsePayload::Reply { text: reply.clone() },
        );
        let lookup = action == HandoffAction::Lookup;
        if lookup {
            self.live.lookup_aborted.store(false, Ordering::SeqCst);
            self.live.lookup.store(true, Ordering::SeqCst);
            self.pending_lookup = Some(LookupRequest {
                parent_turn_id: turn_id.clone(),
                user_text: text.to_string(),
                opening: reply.clone(),
                focus: focus.clone(),
                pulse: pulse.clone(),
            });
        }
        let urgency = match action {
            HandoffAction::Principal { interrupt: true } => Some("interrupt"),
            HandoffAction::Principal { interrupt: false } => Some("normal"),
            _ => None,
        };
        let _ = self.out.send(ModuleEvent::Replied {
            text: reply.clone(),
            pulse: pulse.clone(),
            signalled: urgency.is_some(),
            lookup,
            stimulus: false,
        });
        // The reply is out: now the Principal gets the request, with everything the user was
        // told, chat's reply included. Its topic is the user's own words (decision D114).
        let mut fired = Vec::new();
        if let Some(urgency) = urgency {
            let conversation = conversation_slice(&agent.messages).unwrap_or_default();
            let trigger = Trigger::user_signal(text, urgency, conversation, gathered(&seen), focus.clone());
            fired.push(self.signal(trigger.with_trace(&turn_id), &pulse));
        }
        self.log_turn(
            TurnRecord {
                trace_id: Some(turn_id.clone()),
                turn_id,
                origin: "userSay".into(),
                focus,
                user_text: Some(text.to_string()),
                recalled_memories: recalled,
                signals_fired: fired,
                reply_text: reply,
                ttft_ms,
                ..Default::default()
            },
            &added,
            &seen,
        );
    }

    /// Hand the user's request to the Principal as a new activation of its own.
    fn signal(&self, trigger: Trigger, pulse: &PulseId) -> SignalFired {
        let activation = crate::principal::new_activation_id();
        let topic = trigger.topic();
        let urgency = match &trigger {
            Trigger::UserSignal { urgency, .. } => urgency.clone(),
            _ => "normal".into(),
        };
        self.principal.wake_caused(activation.clone(), trigger, Some(pulse.clone()));
        SignalFired { topic, urgency, activation_id: activation }
    }

    /// The lookup the first reply promised (decision D114): an agent of its own with every
    /// read side by side, told what chat already said, whose reply goes out as a second one and
    /// joins chat's history after the first. Its own steps never do. Ending with
    /// `[[PRINCIPAL]]`, it hands the request up with what it read.
    async fn investigate(&mut self, chat: &mut Agent, lookup: &mut Agent, request: LookupRequest) {
        let began = Instant::now();
        *self.cause.lock().unwrap() = Some(request.pulse.clone());
        let conversation = conversation_slice(&chat.messages).unwrap_or_default();
        let status = self.runtime_status();
        let opening = self.base_prompt.book.render(
            "chat-lookup-opening",
            &[("conversation", conversation.as_str()), ("status", &status), ("opening", request.opening.trim())],
        );
        let shown = Shown::new(format!("a lookup for the user: {}", clip(&request.user_text, 80)), None);
        let (mut added, seen) = self.run_turn(lookup, vec![Message::user_text(opening)], &request.pulse, &shown).await;
        self.live.lookup.store(false, Ordering::SeqCst);
        let user_aborted = self.live.lookup_aborted.swap(false, Ordering::SeqCst);
        if self.preempted.load(Ordering::SeqCst) {
            // What had begun to show is not the answer: interfaces take it away (decision D101).
            if shown.showed_text() {
                let _ = self.out.send(ModuleEvent::ChatCancelled);
            }
            return;
        }
        let ttft_ms = shown.ttft_ms(began);
        // A lookup asks for no second one.
        let action = match strip_reply(&mut added) {
            HandoffAction::Lookup => HandoffAction::None,
            other => other,
        };
        let last = added.iter().rev().find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        });
        if user_aborted || last.is_some_and(|a| a.stop_reason == StopReason::Aborted) {
            if shown.showed_text() {
                let _ = self.out.send(ModuleEvent::ChatCancelled);
            }
            let _ = self.out.send(ModuleEvent::Replied {
                text: String::new(),
                pulse: request.pulse.clone(),
                signalled: false,
                lookup: false,
                stimulus: false,
            });
            return;
        }
        let record = |reply_text: String, signals_fired: Vec<SignalFired>| TurnRecord {
            origin: "chatLookup".into(),
            parent_turn_id: Some(request.parent_turn_id.clone()),
            // A lookup is of the trace its turn began.
            trace_id: Some(request.parent_turn_id.clone()),
            focus: request.focus.clone(),
            signals_fired,
            reply_text,
            ttft_ms,
            ..Default::default()
        };
        if let Some(failed) = last.filter(|a| a.stop_reason == StopReason::Error) {
            // The user was promised an answer (principle B6): the request goes up as it was said,
            // with what the lookup read before it failed.
            let error = failed.error_message.clone().unwrap_or_else(|| "unknown error".into());
            let conversation = conversation_slice(&chat.messages).unwrap_or_default();
            let trigger = Trigger::user_signal(
                &request.user_text,
                "normal",
                conversation,
                gathered(&seen),
                request.focus.clone(),
            );
            let fired = self.signal(trigger.with_trace(&request.parent_turn_id), &request.pulse);
            self.log_turn(record(format!("(the lookup failed: {error})"), vec![fired]), &added, &seen);
            let _ = self.out.send(ModuleEvent::ChatFailed { error, delegated: true });
            return;
        }
        let reply = last.map(|a| a.text()).unwrap_or_default();
        let mut changed = false;
        if !reply.trim().is_empty() {
            append_to_last_reply(&mut chat.messages, reply.trim());
            changed = true;
        }
        if let Some(marker) = action.principal_marker() {
            append_marker(&mut chat.messages, marker);
            changed = true;
        }
        if changed {
            self.keep(&chat.messages);
        }
        self.bus.publish(
            PulseSource::module(CHAT_MODULE),
            Some(request.pulse.clone()),
            PulsePayload::Reply { text: reply.clone() },
        );
        let urgency = match action {
            HandoffAction::Principal { interrupt: true } => Some("interrupt"),
            HandoffAction::Principal { interrupt: false } => Some("normal"),
            _ => None,
        };
        let _ = self.out.send(ModuleEvent::Replied {
            text: reply.clone(),
            pulse: request.pulse.clone(),
            signalled: urgency.is_some(),
            lookup: false,
            stimulus: false,
        });
        // What the lookup read goes up with the request, so the Principal never reads it again.
        let mut fired = Vec::new();
        if let Some(urgency) = urgency {
            let conversation = conversation_slice(&chat.messages).unwrap_or_default();
            let trigger =
                Trigger::user_signal(&request.user_text, urgency, conversation, gathered(&seen), request.focus.clone());
            fired.push(self.signal(trigger.with_trace(&request.parent_turn_id), &request.pulse));
        }
        self.log_turn(record(reply, fired), &added, &seen);
    }

    /// Tell the user what the Principal asked (decision D84), in chat's own words. The reply
    /// streams as it is written once it is clearly not `SKIP` (decision D101); a `SKIP` shows
    /// nothing. Returns the stimulus when a message of the user's stopped the turn.
    async fn convey(&mut self, agent: &mut Agent, stimulus: Stimulus) -> Option<Stimulus> {
        let cause = self.bus.publish(
            PulseSource::module(crate::principal::PRINCIPAL_MODULE),
            None,
            PulsePayload::Delegated { delivery: Delivery::Prompt, text: stimulus.headline.clone() },
        );
        *self.cause.lock().unwrap() = Some(cause.clone());
        self.prepare(agent);
        let before = agent.messages.clone();
        let mut note =
            Message::user_text(stimulus_note(&self.base_prompt.book, &self.base_prompt.agent_name, &stimulus));
        attach_status(&mut note, self.runtime_status());
        let shown = Shown::new(format!("the Principal: {}", stimulus.headline), Some(Arc::default()));
        let (mut added, seen) = self.run_turn(agent, vec![note], &cause, &shown).await;
        // A marker means nothing here: what the Principal sent is the Principal's already.
        strip_reply(&mut added);
        strip_reply(&mut agent.messages);
        if self.preempted.load(Ordering::SeqCst) {
            agent.messages = before;
            // What had begun to show is not the reply: interfaces take it away (decision D101).
            if shown.open() {
                let _ = self.out.send(ModuleEvent::ChatCancelled);
            }
            return Some(stimulus);
        }
        // A phrasing that failed leaves nothing behind, its note included (decision D104): a
        // failed reply is never kept or sent again.
        let failed = drop_failed_turn(&mut agent.messages);
        if failed {
            agent.messages = before;
        }
        strip_tool_turns(&mut agent.messages);
        trim_history(&mut agent.messages, self.history);
        self.keep(&agent.messages);
        if failed {
            let error = added
                .iter()
                .rev()
                .find_map(|m| match m {
                    Message::Assistant(a) => a.error_message.clone(),
                    _ => None,
                })
                .unwrap_or_else(|| "unknown error".into());
            self.log_turn(
                TurnRecord {
                    origin: "principalStimulus".into(),
                    trace_id: stimulus.trace_id.clone(),
                    stimulus: Some(stimulus),
                    reply_text: format!("(the chat model failed: {error})"),
                    ..Default::default()
                },
                &added,
                &seen,
            );
            return None;
        }
        let reply = added
            .iter()
            .rev()
            .find_map(|m| match m {
                Message::Assistant(a) if a.stop_reason != StopReason::Error => Some(a.text()),
                _ => None,
            })
            .unwrap_or_default();
        let skipped = reply.trim().is_empty()
            || reply.trim().trim_matches(|c: char| !c.is_alphanumeric()).eq_ignore_ascii_case("SKIP");
        self.log_turn(
            TurnRecord {
                origin: "principalStimulus".into(),
                trace_id: stimulus.trace_id.clone(),
                stimulus: Some(stimulus.clone()),
                reply_text: reply.clone(),
                skipped,
                ..Default::default()
            },
            &added,
            &seen,
        );
        if skipped {
            return None;
        }
        // A short reply the gate held to the end (it might have been `SKIP`) goes out now.
        if !shown.open() {
            for event in seen {
                self.inspector.record_module_event(CHAT_MODULE, &event, Some(&cause));
                let _ = self.out.send(ModuleEvent::Chat { event });
            }
        }
        let pulse = self.bus.publish(
            PulseSource::module(CHAT_MODULE),
            Some(cause),
            PulsePayload::Reply { text: reply.clone() },
        );
        let _ =
            self.out.send(ModuleEvent::Replied { text: reply, pulse, signalled: false, lookup: false, stimulus: true });
        None
    }

    /// Append a turn's record to `chat/turns.jsonl`, its steps read from `seen`, scrubbed.
    fn log_turn(&self, mut record: TurnRecord, added: &[Message], seen: &[AgentEvent]) {
        if record.turn_id.is_empty() {
            record.turn_id = new_turn_id();
        }
        record.at = chrono::Utc::now().to_rfc3339();
        let mut started: HashMap<String, Value> = HashMap::new();
        for event in seen {
            match event {
                AgentEvent::ToolExecutionStart { call_id, arguments, .. } => {
                    started.insert(call_id.clone(), arguments.clone());
                }
                AgentEvent::ToolExecutionEnd { call_id, tool_name, output, duration_ms } => {
                    let text = nypi_ai::text_of(&output.content);
                    record.tool_calls.push(ToolStep {
                        name: tool_name.clone(),
                        arguments: started.remove(call_id).unwrap_or(Value::Null),
                        duration_ms: duration_ms.unwrap_or(0),
                        timed_out: text.contains("Read timed out"),
                        output_excerpt: clip(&text, LOGGED_OUTPUT_CHARS),
                        is_error: output.is_error,
                    });
                }
                _ => {}
            }
        }
        let mut thinking = Vec::new();
        let began = added.iter().map(message_time).filter(|at| *at > 0).min();
        if let Some(began) = began {
            record.duration_ms = u64::try_from(nypi_ai::now_ms() - began).unwrap_or(0);
        }
        for message in added {
            if let Message::Assistant(reply) = message {
                record.tokens += reply.usage.input + reply.usage.output;
                record.cost += reply.usage.cost.total;
                record.input_tokens += reply.usage.input;
                record.cache_read_tokens += reply.usage.cache_read;
                record.cache_write_tokens += reply.usage.cache_write;
                record.output_tokens += reply.usage.output;
                if !reply.model.is_empty() {
                    record.model = format!("{}/{}", reply.provider, reply.model);
                }
                thinking.extend(reply.content.iter().filter_map(|block| match block {
                    ContentBlock::Thinking { thinking, .. } => Some(thinking.clone()),
                    _ => None,
                }));
            }
        }
        record.thinking = thinking.join("\n\n");
        let line = serde_json::to_string(&record).unwrap_or_default();
        let clean: Value = serde_json::from_str(&self.scrubber.scrub(&line)).unwrap_or(Value::Null);
        let turns = self.paths.chat_turns();
        if crate::jsonl::append(&turns, &clean).is_ok() {
            crate::board_link::committed(&turns, crate::board_link::CommittedLog::ChatTurn, Vec::new());
        }
    }
}

/// A system prompt of chat's (`chat` for its replies, `chat-lookup` for its lookups) from its
/// charter (with `<self>`) and the portrait: the same from turn to turn until the user edits the
/// prompt or the portrait changes.
fn stable_prompt(
    base: &BasePrompt,
    name: &str,
    portrait: Option<&crate::portrait::Portrait>,
) -> (String, Option<String>) {
    let portrait = portrait
        .and_then(crate::portrait::Portrait::prompt_section)
        .map(|p| {
            let body = base.book.render("portrait-intro", &[("portrait", &p)]);
            format!("\n\n<portrait>\n{body}\n</portrait>")
        })
        .unwrap_or_default();
    let (prompt, warning) = base.render_checked(name);
    (format!("{prompt}{portrait}"), warning)
}

/// What changes from turn to turn, as a turn's message carries it.
struct RuntimeStatus {
    today: String,
    focus: Option<String>,
    devices: Option<String>,
    tasks: String,
    principal: String,
    /// Questions waiting for the user's answer, a line each (decision D114).
    approvals: Option<String>,
    /// Warnings and errors of the last hour, a line each.
    alerts: Option<String>,
}

fn render_runtime_status(status: &RuntimeStatus) -> String {
    let at = status
        .focus
        .as_ref()
        .map(|focus| format!("\n\n## Where\nThe user is at {focus}: relative paths you read start there."))
        .unwrap_or_default();
    let devices =
        status.devices.as_ref().map(|devices| format!("\n\n<devices>\n{devices}\n</devices>")).unwrap_or_default();
    let section = |title: &str, body: &Option<String>| {
        body.as_ref().map(|body| format!("\n\n## {title}\n{body}")).unwrap_or_default()
    };
    let approvals = section("Waiting for the user's approval", &status.approvals);
    let alerts = section("Recent alerts", &status.alerts);
    format!(
        "<runtime_status>\nToday is {}.{at}{devices}\n\n## Tasks\n{}\n\n## Principal\n{}{approvals}{alerts}\n</runtime_status>",
        status.today, status.tasks, status.principal
    )
}

/// A new chat turn's id.
fn new_turn_id() -> String {
    format!("c-{}", &uuid::Uuid::now_v7().simple().to_string()[16..])
}

/// Approvals and alerts the status shows, at most.
const STATUS_APPROVALS: usize = 5;
const STATUS_ALERTS: usize = 3;

/// Put the turn's status after what the message says (and any memories the valve recalled),
/// so `conversation_slice`, which reads a message's first block, leaves it out.
fn attach_status(message: &mut Message, status: String) {
    if let Message::User(user) = message {
        user.content.push(ContentBlock::text(status));
    }
}

/// What chat is asked to tell the user, as its turn begins.
/// `[tN]` citations are for the Principal's review of a worker's report (decision D87); the
/// user opens the report and its evidence beneath the bubble instead (decision D114), so chat
/// is never shown them.
fn stimulus_note(prompts: &crate::prompt_book::PromptBook, agent_name: &str, stimulus: &Stimulus) -> String {
    let facts: String =
        stimulus.must_convey.iter().map(|fact| format!("- {}", without_citations(fact))).collect::<Vec<_>>().join("\n");
    let headline = without_citations(&stimulus.headline);
    let ask =
        stimulus.ask_user.as_ref().map(|ask| format!("\nAsk the user: {}", without_citations(ask))).unwrap_or_default();
    let attached = !stimulus.task_ids.is_empty() || !stimulus.artifacts.is_empty() || stimulus.vault_ref.is_some();
    let vault_note = if attached {
        "\nThe full report, notes, and evidence are attached beneath your message for the user to open.".to_string()
    } else {
        String::new()
    };
    prompts.render(
        "chat-stimulus",
        &[
            ("kind", stimulus.kind.as_str()),
            ("activation", stimulus.activation.as_str()),
            ("headline", headline.as_str()),
            ("facts", &facts),
            ("ask", &ask),
            ("vault_note", &vault_note),
            ("agent_name", agent_name),
        ],
    )
}

/// What chat read in a turn, in brief, for the Principal.
fn gathered(seen: &[AgentEvent]) -> String {
    let lines: Vec<String> = seen
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolExecutionEnd { tool_name, output, .. } => {
                Some(format!("- {tool_name}: {}", clip(&nypi_ai::text_of(&output.content), GATHERED_CHARS)))
            }
            _ => None,
        })
        .collect();
    lines.join("\n")
}

/// The conversation as the Principal is handed it (decisions D82 and D84): the last messages
/// the user and chat exchanged, verbatim, newest last. Notes of the harness's (a task result,
/// a stimulus) and chat's `SKIP` are left out; so are memories recalled for a message.
fn conversation_slice(messages: &[Message]) -> Option<String> {
    let said: Vec<String> = messages
        .iter()
        .filter_map(|message| match message {
            Message::User(user) => {
                // The first block is what was said; the valve adds recalled memories after it.
                let text = user.content.iter().find_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text.trim().to_string()),
                    _ => None,
                })?;
                let note = ["[task result", "[A task settled", "[The Principal asks you"]
                    .iter()
                    .any(|prefix| text.starts_with(prefix));
                (!note && !text.is_empty()).then(|| format!("User: {}", clip(&text, CONVERSATION_MESSAGE_CHARS)))
            }
            Message::Assistant(reply) => {
                let raw = reply.text();
                let (text, _) = strip_trailing_marker(&raw);
                let text = text.trim();
                let skip = text.trim_matches(|c: char| !c.is_alphanumeric()).eq_ignore_ascii_case("SKIP");
                (!text.is_empty() && !skip).then(|| format!("You: {}", clip(text, CONVERSATION_MESSAGE_CHARS)))
            }
            _ => None,
        })
        .collect();
    let mut kept: Vec<String> = Vec::new();
    let mut size = 0;
    for line in said.iter().rev().take(CONVERSATION_MESSAGES) {
        if size + line.len() > CONVERSATION_CHARS && !kept.is_empty() {
            break;
        }
        size += line.len();
        kept.push(line.clone());
    }
    kept.reverse();
    (!kept.is_empty()).then(|| kept.join("\n\n"))
}

fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    format!("{}… [cut]", text.chars().take(chars).collect::<String>())
}

/// How the prompts name the user: "Ana's", or "the user's" without a name.
fn user_ref(settings: &Settings) -> String {
    match &settings.user_name {
        Some(name) => format!("{name}'s"),
        None => "the user's".to_string(),
    }
}

/// Chat's charter and who Lucia is: the head of its system prompt.
struct BasePrompt {
    book: crate::prompt_book::PromptBook,
    agent_name: String,
    user_ref: String,
    self_prompt: String,
}

impl BasePrompt {
    fn render_checked(&self, name: &str) -> (String, Option<String>) {
        let (rendered, warning) = self
            .book
            .render_checked(name, &[("agent_name", self.agent_name.as_str()), ("user_ref", self.user_ref.as_str())]);
        let mut prompt = rendered.trim().to_string();
        if !self.self_prompt.trim().is_empty() {
            prompt.push_str(&format!("\n\n<self>\n{}\n</self>", self.self_prompt.trim()));
        }
        (prompt, warning)
    }
}

fn result_note(pulse: crate::pulse::Pulse) -> Option<Message> {
    let PulsePayload::RunSettled { status, answer } = pulse.payload else { return None };
    Some(settled_note(&status, &answer))
}

/// A task's result as chat's context holds it: the user has seen the report already.
fn settled_note(status: &crate::status::RunStatus, answer: &str) -> Message {
    let mut answer: String = answer.trim().to_string();
    if answer.chars().count() > RESULT_CONTEXT_CHARS {
        answer =
            format!("{}… [cut; the user saw all of it]", answer.chars().take(RESULT_CONTEXT_CHARS).collect::<String>());
    }
    Message::user_text(format!(
        "[task result, already shown to the user · {}: {}]\n{answer}",
        status.kind.label(),
        status.text
    ))
}

impl Module {
    /// Write chat's history for the worker's current session. It is bounded by `historyMessages`,
    /// so the whole file is written each time, through a draft, never half.
    fn keep(&self, messages: &[Message]) {
        let path = history_file(&self.history_dir, &self.worker.session_id());
        let draft = path.with_extension("json.tmp");
        let written = std::fs::create_dir_all(&self.history_dir)
            .and_then(|()| serde_json::to_vec(messages).map_err(std::io::Error::other))
            .and_then(|bytes| std::fs::write(&draft, bytes))
            .and_then(|()| std::fs::rename(&draft, &path));
        if let Err(error) = written {
            self.inspector.record(CHAT_MODULE, json!({ "historyNotKept": error.to_string() }));
        }
    }
}

/// The file chat's history for `session` is kept in. A session id is NyPi's own, but only
/// letters, digits, and `-` are let through to a file name all the same.
fn history_file(dir: &std::path::Path, session: &str) -> std::path::PathBuf {
    let name: String = session.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    dir.join(format!("{name}.json"))
}

/// What chat said in `session` before, when it was kept; nothing when there is none or it does
/// not read. Tool calls and results from older versions (or a hallucinated call) are taken out
/// so Stage 1 sees only plain conversation turns (decision D114).
fn load_history(dir: &std::path::Path, session: &str) -> Vec<Message> {
    let mut messages: Vec<Message> = std::fs::read(history_file(dir, session))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    strip_tool_turns(&mut messages);
    messages
}

/// Take tool calls and tool results out of chat's Stage 1 history (decision D114). Stage 1
/// has no tools; keeping legacy pre-D114 `signal_principal` calls or a hallucinated call in
/// the transcript teaches models to keep calling removed tools. A legacy `signal_principal`
/// call becomes the canonical trailing marker on that turn's reply so old sessions keep
/// positive examples of the marker format.
fn strip_tool_turns(messages: &mut Vec<Message>) {
    let mut clean: Vec<Message> = Vec::with_capacity(messages.len());
    let mut legacy_marker: Option<&'static str> = None;
    for message in messages.drain(..) {
        match message {
            Message::ToolResult(result) => {
                if result.is_error && result.tool_name == "signal_principal" {
                    legacy_marker = None;
                }
            }
            Message::Assistant(mut reply) => {
                let mut had_tool_call = false;
                for block in &reply.content {
                    if let ContentBlock::ToolCall { name, arguments, .. } = block {
                        had_tool_call = true;
                        if name == "signal_principal" {
                            legacy_marker = Some(if arguments["urgency"].as_str() == Some("interrupt") {
                                "[[INTERRUPT]]"
                            } else {
                                "[[PRINCIPAL]]"
                            });
                        }
                    }
                }
                if had_tool_call {
                    reply.content.retain(|b| matches!(b, ContentBlock::Text { text, .. } if !text.trim().is_empty()));
                    if reply.content.is_empty() {
                        continue;
                    }
                    reply.stop_reason = StopReason::Stop;
                }
                if let Some(Message::Assistant(prev)) = clean.last_mut() {
                    let extra = reply.text();
                    if !extra.trim().is_empty() {
                        match prev.content.iter_mut().rev().find(|b| matches!(b, ContentBlock::Text { .. })) {
                            Some(ContentBlock::Text { text, .. }) => {
                                text.push_str("\n\n");
                                text.push_str(extra.trim());
                            }
                            _ => prev.content.push(ContentBlock::text(extra.trim())),
                        }
                    }
                } else {
                    clean.push(Message::Assistant(reply));
                }
                if !had_tool_call && let Some(marker) = legacy_marker.take() {
                    append_marker(&mut clean, marker);
                }
            }
            other => {
                if let Some(marker) = legacy_marker.take() {
                    append_marker(&mut clean, marker);
                }
                clean.push(other);
            }
        }
    }
    if let Some(marker) = legacy_marker.take() {
        append_marker(&mut clean, marker);
    }
    *messages = clean;
}

/// Text with its `[tN]` citations taken out, and the space before each.
fn without_citations(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("[t") {
        let after = &rest[at + 2..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && after[digits..].starts_with(']') {
            out.push_str(rest[..at].trim_end_matches(' '));
            rest = &after[digits + 1..];
        } else {
            out.push_str(&rest[..at + 2]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// What a reply's last line asks for (decision D114).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HandoffAction {
    #[default]
    None,
    /// `[[LOOKUP]]`: a read-only lookup follows as a second reply.
    Lookup,
    /// `[[PRINCIPAL]]`, or `[[INTERRUPT]]` to stop what the Principal is doing for the user.
    Principal { interrupt: bool },
}

impl HandoffAction {
    /// The Principal marker kept in Stage 1's own transcript so past handoffs remain positive
    /// examples of the marker format; `None` for direct answers and completed lookups.
    fn principal_marker(self) -> Option<&'static str> {
        match self {
            HandoffAction::Principal { interrupt: false } => Some("[[PRINCIPAL]]"),
            HandoffAction::Principal { interrupt: true } => Some("[[INTERRUPT]]"),
            HandoffAction::None | HandoffAction::Lookup => None,
        }
    }
}

/// The markers a reply may end with, upper case.
const MARKERS: [(&str, HandoffAction); 3] = [
    ("[[LOOKUP]]", HandoffAction::Lookup),
    ("[[PRINCIPAL]]", HandoffAction::Principal { interrupt: false }),
    ("[[INTERRUPT]]", HandoffAction::Principal { interrupt: true }),
];

/// How far back from the end of a streamed reply a marker is looked for: the longest marker,
/// with room for the blank lines before it.
const MARKER_LOOKBACK: usize = 64;

/// `text` with the marker on its end taken off, and what it asked for. Only a marker at the
/// very end counts (case aside, spaces and blank lines around it allowed).
fn strip_trailing_marker(text: &str) -> (String, HandoffAction) {
    let trimmed = text.trim_end();
    let upper = trimmed.to_ascii_uppercase();
    for (marker, action) in MARKERS {
        if upper.ends_with(marker) {
            return (trimmed[..trimmed.len() - marker.len()].trim_end().to_string(), action);
        }
    }
    (text.to_string(), HandoffAction::None)
}

/// Whether `tail` may still become a marker at the end of a reply: spaces or blank lines, then
/// the beginning of a marker (or the whole of one, and spaces after it). Spaces alone go out;
/// a line break is held, since the marker goes on a line of its own.
fn may_be_marker(tail: &str) -> bool {
    let rest = tail.trim_start();
    if rest.is_empty() {
        return tail.contains('\n');
    }
    let upper = rest.to_ascii_uppercase();
    MARKERS.iter().any(|(marker, _)| {
        marker.starts_with(upper.as_str()) || (upper.starts_with(marker) && upper[marker.len()..].trim().is_empty())
    })
}

/// Takes a reply's marker off as it streams (decision D114). What cannot be the start of a
/// marker goes out in the same piece it came in, so the first words are never held back; only
/// an ending that may still become one (`\n[[PRIN`, a blank line) waits for the next piece.
#[derive(Default)]
struct MarkerFilter {
    pending: String,
    index: usize,
}

impl MarkerFilter {
    /// What of the text so far, with `delta` added, may go out now.
    fn push(&mut self, delta: &str) -> String {
        self.pending.push_str(delta);
        let floor = self.pending.len().saturating_sub(MARKER_LOOKBACK);
        let hold = self
            .pending
            .char_indices()
            .map(|(at, _)| at)
            .filter(|at| *at >= floor)
            .find(|at| may_be_marker(&self.pending[*at..]))
            .unwrap_or(self.pending.len());
        let rest = self.pending.split_off(hold);
        std::mem::replace(&mut self.pending, rest)
    }

    /// The end of the reply: what was held, unless it is a marker (then nothing), and what the
    /// marker asked for.
    fn finish(&mut self) -> (String, HandoffAction) {
        let held = std::mem::take(&mut self.pending);
        let (left, action) = strip_trailing_marker(&held);
        match action {
            HandoffAction::None => (held, action),
            _ => (left, action),
        }
    }

    /// A run's event with any marker taken off: text pieces through `push`, the reply's end
    /// preceded by what was held (when it was not a marker), and every whole message stripped.
    fn filter(&mut self, event: AgentEvent) -> Vec<AgentEvent> {
        use nypi_ai::StreamEvent;
        match event {
            AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { index, delta } } => {
                self.index = index;
                let delta = self.push(&delta);
                if delta.is_empty() {
                    Vec::new()
                } else {
                    vec![AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { index, delta } }]
                }
            }
            AgentEvent::MessageUpdate { event: StreamEvent::Done { mut message } } => {
                let (held, _) = self.finish();
                strip_assistant(&mut message);
                let mut out = Vec::new();
                if !held.is_empty() {
                    let delta = StreamEvent::TextDelta { index: self.index, delta: held };
                    out.push(AgentEvent::MessageUpdate { event: delta });
                }
                out.push(AgentEvent::MessageUpdate { event: StreamEvent::Done { message } });
                out
            }
            AgentEvent::MessageEnd { mut message } => {
                if let Message::Assistant(reply) = &mut message {
                    strip_assistant(reply);
                }
                vec![AgentEvent::MessageEnd { message }]
            }
            AgentEvent::TurnEnd { mut message, tool_results } => {
                strip_assistant(&mut message);
                vec![AgentEvent::TurnEnd { message, tool_results }]
            }
            AgentEvent::AgentEnd { mut new_messages } => {
                strip_reply(&mut new_messages);
                vec![AgentEvent::AgentEnd { new_messages }]
            }
            other => vec![other],
        }
    }
}

/// Take the marker off the end of a reply's text, and say what it asked for.
fn strip_assistant(reply: &mut nypi_ai::AssistantMessage) -> HandoffAction {
    let Some(ContentBlock::Text { text, .. }) =
        reply.content.iter_mut().rev().find(|block| matches!(block, ContentBlock::Text { .. }))
    else {
        return HandoffAction::None;
    };
    let (left, action) = strip_trailing_marker(text);
    if action != HandoffAction::None {
        *text = left;
    }
    action
}

/// The same for the last reply in `messages`.
fn strip_reply(messages: &mut [Message]) -> HandoffAction {
    match messages.iter_mut().rev().find(|message| matches!(message, Message::Assistant(_))) {
        Some(Message::Assistant(reply)) => strip_assistant(reply),
        _ => HandoffAction::None,
    }
}

/// Put `text` as the last reply's text, when it has none.
fn set_last_reply(messages: &mut [Message], text: &str) {
    if let Some(Message::Assistant(reply)) = messages.iter_mut().rev().find(|m| matches!(m, Message::Assistant(_))) {
        reply.content.retain(|block| !matches!(block, ContentBlock::Text { text, .. } if text.trim().is_empty()));
        reply.content.push(ContentBlock::text(text));
    }
}

/// Add a lookup's answer to the reply it follows (decision D114), so chat's history keeps one
/// reply for each message and none of the lookup's own steps.
fn append_to_last_reply(messages: &mut [Message], text: &str) {
    let Some(Message::Assistant(reply)) = messages.iter_mut().rev().find(|m| matches!(m, Message::Assistant(_))) else {
        return;
    };
    match reply.content.iter_mut().rev().find(|block| matches!(block, ContentBlock::Text { .. })) {
        Some(ContentBlock::Text { text: before, .. }) => {
            before.push_str("\n\n");
            before.push_str(text);
        }
        _ => reply.content.push(ContentBlock::text(text)),
    }
}

/// Put a Principal handoff marker back on the last reply in Stage 1's own transcript.
fn append_marker(messages: &mut [Message], marker: &str) {
    let Some(Message::Assistant(reply)) = messages.iter_mut().rev().find(|m| matches!(m, Message::Assistant(_))) else {
        return;
    };
    match reply.content.iter_mut().rev().find(|block| matches!(block, ContentBlock::Text { .. })) {
        Some(ContentBlock::Text { text, .. }) => {
            let trimmed = text.trim_end();
            if !trimmed.to_ascii_uppercase().ends_with(marker) {
                *text = if trimmed.is_empty() { marker.to_string() } else { format!("{trimmed}\n{marker}") };
            }
        }
        _ => reply.content.push(ContentBlock::text(marker)),
    }
}

/// Take a reply that failed (`StopReason::Error`) off the end of the transcript. True when
/// there was one.
fn drop_failed_turn(messages: &mut Vec<Message>) -> bool {
    let failed = matches!(messages.last(), Some(Message::Assistant(reply)) if reply.stop_reason == StopReason::Error);
    if failed {
        messages.pop();
    }
    failed
}

/// Keep the history within `limit` messages, starting at a user message so tool calls keep their
/// results. Past `limit`, it is cut down to two thirds of it at once (decision D113): what is
/// left stays the same from its first message for the next `limit / 3` messages, so the
/// provider's cache of it holds, instead of the start moving on every turn.
fn trim_history(messages: &mut Vec<Message>, limit: usize) {
    if messages.len() <= limit {
        return;
    }
    let target = (limit * 2 / 3).max(1);
    let mut start = messages.len() - target;
    while start < messages.len() && !matches!(messages[start], Message::User(_)) {
        start += 1;
    }
    messages.drain(..start);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A turn logged before decision D107 reads with its spending at zero; a new one keeps
    /// the model, the time, and the tokens as the provider billed them.
    #[test]
    fn turns_from_before_the_spending_fields_still_read() {
        let old: TurnRecord =
            serde_json::from_str(r#"{"turnId":"c-1","origin":"userSay","replyText":"hi","tokens":40,"cost":0.1}"#)
                .unwrap();
        assert_eq!((old.tokens, old.input_tokens, old.duration_ms, old.model.as_str()), (40, 0, 0, ""));
        let new = TurnRecord {
            model: "faux/faux-1".into(),
            duration_ms: 950,
            input_tokens: 12,
            cache_read_tokens: 3000,
            cache_write_tokens: 100,
            output_tokens: 28,
            ..old
        };
        let line = serde_json::to_string(&new).unwrap();
        let back: TurnRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(
            (back.model.as_str(), back.duration_ms, back.input_tokens, back.cache_read_tokens, back.output_tokens),
            ("faux/faux-1", 950, 12, 3000, 28)
        );
    }

    /// A stimulus's reply is held only while it could still be `SKIP` (decision D101).
    #[test]
    fn a_reply_is_held_only_while_it_may_be_skip() {
        for held in ["", "  ", "\n", "S", "sk", "SKI", "SKIP", "SKIP.", " (skip)"] {
            assert!(may_be_skip(held), "{held:?}");
        }
        for shown in ["T", "The", "Sure", "Skipping the", "SKIP but", "skip it now", "Hi", "SKIPPED"] {
            assert!(!may_be_skip(shown), "{shown:?}");
        }
    }

    fn status(tasks: &str, principal: &str) -> String {
        render_runtime_status(&RuntimeStatus {
            today: "2026-11-23 Monday".into(),
            focus: Some("/work/site".into()),
            devices: None,
            tasks: tasks.into(),
            principal: principal.into(),
            approvals: None,
            alerts: None,
        })
    }

    /// The system prompt holds nothing that changes from turn to turn (decision D113): tasks
    /// starting and the Principal waking change only the status a turn's message carries.
    #[test]
    fn the_system_prompt_stays_the_same_while_the_work_changes() {
        let home = tempfile::tempdir().unwrap();
        let base = BasePrompt {
            book: crate::prompt_book::PromptBook::new(&crate::config::Paths { home: home.path().to_path_buf() }),
            agent_name: "Lucia".into(),
            user_ref: "the user's".into(),
            self_prompt: "I keep things short.".into(),
        };
        let (before, warning) = stable_prompt(&base, "chat", None);
        assert!(warning.is_none());
        let idle = status("Idle.", "idle");
        let busy = status("- t-1 working: count the files", "active: a-1 (user signal)");
        let (after, _) = stable_prompt(&base, "chat", None);
        assert_eq!(before, after);
        assert!(before.contains("<self>\nI keep things short.\n</self>"), "{before}");
        // The charter names the status's parts; their contents are never in it.
        for volatile in ["Today is", "## Where\n", "<devices>\n", "## Tasks\n", "## Principal\n", "</runtime_status>"] {
            assert!(!before.contains(volatile), "{volatile} in {before}");
        }
        assert_ne!(idle, busy);
        assert!(
            busy.starts_with("<runtime_status>\nToday is 2026-11-23 Monday.\n\n## Where\nThe user is at /work/site")
        );
        assert!(
            busy.contains("## Tasks\n- t-1 working") && busy.ends_with("active: a-1 (user signal)\n</runtime_status>")
        );
    }

    /// The Principal is handed what was said: neither the memories recalled for a message nor
    /// the status it carried (decision D113).
    #[test]
    fn the_conversation_handed_up_leaves_out_the_status() {
        let mut message = Message::user_text("Is the backup done?");
        if let Message::User(user) = &mut message {
            user.content
                .push(ContentBlock::text("<recalled-memories>\n- m-1: backups run at 03:00\n</recalled-memories>"));
        }
        attach_status(&mut message, status("Idle.", "idle"));
        let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
        reply.content = vec![ContentBlock::text("Yes, at 03:00.")];
        let slice = conversation_slice(&[message, Message::Assistant(reply)]).unwrap();
        assert_eq!(slice, "User: Is the backup done?\n\nYou: Yes, at 03:00.");
    }

    /// Past the limit the history is cut to two thirds of it at once, so its first message stays
    /// the same for the turns that follow (decision D113).
    #[test]
    fn trimming_leaves_the_start_alone_between_cuts() {
        let reply = || {
            let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
            reply.content = vec![ContentBlock::text("ok")];
            Message::Assistant(reply)
        };
        let first = |messages: &[Message]| match &messages[0] {
            Message::User(user) => nypi_ai::text_of(&user.content),
            other => panic!("{other:?}"),
        };
        let mut messages = Vec::new();
        let mut starts = Vec::new();
        for turn in 0..30 {
            messages.push(Message::user_text(format!("u{turn}")));
            messages.push(reply());
            trim_history(&mut messages, 12);
            assert!(messages.len() <= 12, "{}", messages.len());
            starts.push(first(&messages));
        }
        // A cut brings it to 8; the start then holds for two turns (four messages) before the next.
        let cuts = starts.windows(2).filter(|pair| pair[0] != pair[1]).count();
        assert!(cuts <= 30 / 2 - 2, "the start moved {cuts} times: {starts:?}");
        let after_first_cut = starts.iter().position(|start| start != "u0").unwrap();
        assert_eq!(starts[after_first_cut], starts[after_first_cut + 1], "{starts:?}");
        assert_eq!(starts[after_first_cut + 1], starts[after_first_cut + 2], "{starts:?}");
    }

    /// Pieces of a reply through the filter: what went out, and what the end said.
    fn streamed(pieces: &[&str]) -> (Vec<String>, String, HandoffAction) {
        let mut filter = MarkerFilter::default();
        let out: Vec<String> = pieces.iter().map(|piece| filter.push(piece)).collect();
        let (rest, action) = filter.finish();
        (out, rest, action)
    }

    /// Ordinary prose goes out in the piece it came in (decision D114): nothing is held back.
    #[test]
    fn prose_goes_out_at_once() {
        let (out, rest, action) = streamed(&["Hello", " there, ", "the build passed."]);
        assert_eq!(out, ["Hello", " there, ", "the build passed."]);
        assert_eq!((rest.as_str(), action), ("", HandoffAction::None));
        let (out, rest, _) = streamed(&["See [section 2]", " and array[[0]]", " too"]);
        assert_eq!(out.concat() + &rest, "See [section 2] and array[[0]] too");
        // A reply that ends in brackets that are no marker keeps them.
        let (out, rest, action) = streamed(&["the value is array[[0]]"]);
        assert_eq!((out.concat() + &rest, action), ("the value is array[[0]]".to_string(), HandoffAction::None));
    }

    /// A marker split across pieces, in any case, is taken off whole with the blank line before
    /// it; only the text before it went out.
    #[test]
    fn a_marker_split_across_pieces_never_shows() {
        let (out, rest, action) = streamed(&["On it.\n[", "[PRIN", "CIPAL]]"]);
        assert_eq!(out.concat(), "On it.");
        assert_eq!((rest.as_str(), action), ("", HandoffAction::Principal { interrupt: false }));
        for (marker, expected) in [
            ("[[lookup]]", HandoffAction::Lookup),
            ("[[Principal]]", HandoffAction::Principal { interrupt: false }),
            ("[[interrupt]]", HandoffAction::Principal { interrupt: true }),
        ] {
            let (out, rest, action) = streamed(&["Let me check.\n\n", marker, "\n"]);
            assert_eq!((out.concat(), rest.as_str(), action), ("Let me check.".to_string(), "", expected), "{marker}");
        }
        // A marker in the middle is no marker: it stays where it was written.
        let (out, rest, action) = streamed(&["Write [[LOOKUP]] to", " look"]);
        assert_eq!((out.concat() + &rest, action), ("Write [[LOOKUP]] to look".to_string(), HandoffAction::None));
    }

    #[test]
    fn a_whole_reply_loses_its_marker() {
        assert_eq!(
            strip_trailing_marker("On it.\n\n[[PRINCIPAL]]  \n"),
            ("On it.".into(), HandoffAction::Principal { interrupt: false })
        );
        assert_eq!(strip_trailing_marker("[[LOOKUP]]"), (String::new(), HandoffAction::Lookup));
        assert_eq!(strip_trailing_marker("plain\n"), ("plain\n".into(), HandoffAction::None));
    }

    /// The events a run sends on carry no marker: not the pieces, not the reply when it ends,
    /// not the messages the run added; what was held and is no marker goes out before the end.
    #[test]
    fn no_event_carries_a_marker() {
        use nypi_ai::StreamEvent;
        let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
        reply.content = vec![ContentBlock::text("Checking now.\n[[LOOKUP]]")];
        let mut filter = MarkerFilter::default();
        let mut events = Vec::new();
        for delta in ["Checking now.\n", "[[LOOK", "UP]]"] {
            let delta = StreamEvent::TextDelta { index: 0, delta: delta.into() };
            events.extend(filter.filter(AgentEvent::MessageUpdate { event: delta }));
        }
        events.extend(filter.filter(AgentEvent::MessageUpdate { event: StreamEvent::Done { message: reply.clone() } }));
        events.extend(filter.filter(AgentEvent::MessageEnd { message: Message::Assistant(reply.clone()) }));
        events.extend(filter.filter(AgentEvent::AgentEnd { new_messages: vec![Message::Assistant(reply)] }));
        let seen = format!("{events:?}");
        assert!(!seen.contains("[[") && !seen.contains("LOOK"), "{seen}");
        assert!(seen.contains("Checking now."), "{seen}");

        let mut filter = MarkerFilter::default();
        let piece = StreamEvent::TextDelta { index: 0, delta: "Done [".into() };
        let out = filter.filter(AgentEvent::MessageUpdate { event: piece });
        assert!(
            matches!(&out[0], AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { delta, .. } } if delta == "Done"),
            "{out:?}"
        );
        let mut end = nypi_ai::AssistantMessage::empty("api", "p", "m");
        end.content = vec![ContentBlock::text("Done [")];
        let out = filter.filter(AgentEvent::MessageUpdate { event: StreamEvent::Done { message: end } });
        assert!(
            matches!(&out[0], AgentEvent::MessageUpdate { event: StreamEvent::TextDelta { delta, .. } } if delta == " ["),
            "{out:?}"
        );
    }

    /// A lookup's answer joins the reply it follows, so the history stays one reply per message.
    #[test]
    fn a_lookup_answer_joins_the_reply_it_follows() {
        let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
        reply.content = vec![ContentBlock::text("Let me check.")];
        let mut messages = vec![Message::user_text("Is it done?"), Message::Assistant(reply)];
        append_to_last_reply(&mut messages, "Yes: it finished at 03:00.");
        assert_eq!(messages.len(), 2);
        let Message::Assistant(reply) = &messages[1] else { panic!() };
        assert_eq!(reply.text(), "Let me check.\n\nYes: it finished at 03:00.");
    }

    #[test]
    fn citations_never_reach_chat() {
        assert_eq!(
            without_citations("The tests pass [t3] and the build too [t12]."),
            "The tests pass and the build too."
        );
        assert_eq!(without_citations("arr[t] and [tx] stay"), "arr[t] and [tx] stay");
    }

    #[test]
    fn trimming_keeps_tool_calls_with_their_results() {
        let mut messages = vec![
            Message::user_text("a"),
            Message::user_text("b"),
            Message::Assistant(nypi_ai::AssistantMessage::empty("api", "p", "m")),
            Message::user_text("c"),
        ];
        trim_history(&mut messages, 2);
        assert_eq!(messages.len(), 1);
        assert!(matches!(&messages[0], Message::User(u) if nypi_ai::text_of(&u.content) == "c"));
    }

    /// Legacy pre-D114 `signal_principal` calls and hallucinated tool turns are stripped from
    /// chat's Stage 1 history without losing any user or assistant prose.
    #[test]
    fn strip_tool_turns_removes_legacy_calls_and_merges_replies() {
        let mut call_only = nypi_ai::AssistantMessage::empty("api", "p", "m");
        call_only.stop_reason = StopReason::ToolUse;
        call_only.content = vec![ContentBlock::ToolCall {
            id: "c1".into(),
            name: "signal_principal".into(),
            arguments: json!({ "topic": "old" }),
            thought_signature: None,
            arguments_error: None,
        }];
        let result = Message::ToolResult(nypi_ai::ToolResultMessage {
            tool_call_id: "c1".into(),
            tool_name: "signal_principal".into(),
            content: vec![ContentBlock::text("Handed to the Principal.")],
            details: None,
            is_error: false,
            duration_ms: None,
            timestamp: 2,
        });
        let mut reply = nypi_ai::AssistantMessage::empty("api", "p", "m");
        reply.content = vec![ContentBlock::text("On it.")];
        let mut mixed = nypi_ai::AssistantMessage::empty("api", "p", "m");
        mixed.stop_reason = StopReason::ToolUse;
        mixed.content = vec![
            ContentBlock::text("Checking."),
            ContentBlock::ToolCall {
                id: "c2".into(),
                name: "tasks_inspect".into(),
                arguments: json!({}),
                thought_signature: None,
                arguments_error: None,
            },
        ];
        let mut follow = nypi_ai::AssistantMessage::empty("api", "p", "m");
        follow.content = vec![ContentBlock::text("All clear.")];

        let mut messages = vec![
            Message::user_text("first"),
            Message::Assistant(call_only),
            result.clone(),
            Message::Assistant(reply),
            Message::user_text("second"),
            Message::Assistant(mixed),
            result,
            Message::Assistant(follow),
        ];
        strip_tool_turns(&mut messages);
        assert_eq!(messages.len(), 4, "{messages:?}");
        assert!(matches!(&messages[0], Message::User(_)));
        let Message::Assistant(a1) = &messages[1] else { panic!("{messages:?}") };
        assert_eq!(a1.text(), "On it.\n[[PRINCIPAL]]");
        assert!(matches!(&messages[2], Message::User(_)));
        let Message::Assistant(a2) = &messages[3] else { panic!("{messages:?}") };
        assert_eq!(a2.text(), "Checking.\n\nAll clear.");
        assert!(!format!("{messages:?}").contains("signal_principal"));
        // The conversation handed to the Principal or a lookup strips the marker back off.
        let slice = conversation_slice(&messages).unwrap();
        assert!(slice.contains("You: On it.") && !slice.contains("[[PRINCIPAL]]"), "{slice}");
    }
}
