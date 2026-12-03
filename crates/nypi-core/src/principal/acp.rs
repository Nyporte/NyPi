//! The Principal's turns in an ACP agent. One agent program is kept warm for all activations, and
//! each activation opens a session of its own in it, so nothing of one activation is in another's
//! context; the session is closed when the activation lets go of it. What the program sends is
//! sorted by its `sessionId` alone, so what a stopped session still says reaches no other.
//!
//! The agent has no hands but the Principal's: its tools are served to it over MCP on the loopback
//! (`FabricEndpoint`: a random bearer token, and a server name nobody can guess), each call
//! carried out here as the in-process loop carries its own out (`AgentConfig::carry_out`: the
//! Inspector first, then its scrubbing), one at a time, and only while a turn of that session is
//! under way. What was called is taken from these calls, not from the agent's word: agy reports
//! them without their output. Anything the agent would do with a tool of its own is refused, and
//! a turn in which it did something unasked is stopped (`lockdown.rs`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use nypi_agent::{Agent, AgentEvent, EventSink, RunScope, ToolOutput};
use nypi_ai::{ContentBlock, Message, StopReason, ThinkingLevel, ToolCall, ToolDefinition, Usage};
use nypi_node::proto::FabricTransport;
use nypi_node::{FabricIncoming, fabric_mcp::FabricEndpoint};
use nypi_vault::secrets::LiveScrubber;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;

use super::lockdown::{Lockdown, permission_answer};
use crate::acp::{AcpClient, AcpConnection, AcpConnector, AcpLaunch, Incoming};
use crate::acp_worker::{AcpTurn, PROTOCOL_VERSION, Translate, chunk_text, usage_of};

/// How long a stopped prompt may take to end before its session is given up.
const CANCEL_GRACE: Duration = Duration::from_secs(10);
/// How long the agent may go on after a call that ended the activation: its closing words, and
/// calls it made beside that one.
const CLOSING: Duration = Duration::from_secs(20);
/// How long the answer to a prompt cut after that is waited for, for the usage it reports.
const CUT_GRACE: Duration = Duration::from_secs(2);
/// How long the agent may say and call nothing before its turn counts as hung.
const QUIET: Duration = Duration::from_secs(5 * 60);

/// What the agent is started and spoken to as, read from the settings at the start of an activation.
#[derive(Clone)]
pub(super) struct Plan {
    pub(super) agent: String,
    pub(super) startup: Duration,
    pub(super) transport: FabricTransport,
    /// The agent's own model; what it chooses without one.
    pub(super) model: Option<String>,
    pub(super) thinking: ThinkingLevel,
    pub(super) tools: Vec<ToolDefinition>,
}

/// The connection to a real agent: started by this computer's node as a task's is (the agent's
/// settings, NyPi's sandbox, NyPi's own keys taken out), in the folder the launch names.
pub(crate) fn on_this_computer(host: Arc<dyn nypi_node::HarnessHost>) -> AcpConnector {
    let node = Arc::new(nypi_node::Node::this_computer().with_harnesses(host));
    Arc::new(move |launch: AcpLaunch| {
        let node = node.clone();
        Box::pin(async move {
            let request = nypi_node::AcpOpenRequest {
                session_id: format!("acp-{}", uuid::Uuid::now_v7().simple()),
                agent: launch.program.to_string_lossy().to_string(),
                cwd: launch.cwd.display().to_string(),
                task: None,
                fabric_server_name: None,
                fabric_transport: None,
            };
            let node: &dyn nypi_node::NodeLink = node.as_ref();
            Ok(AcpConnection::of_session(node.open_acp(request).await?, ()))
        })
    })
}

/// The agent's program, kept between activations, and the sessions being opened in it.
pub(super) struct WarmAgent {
    connector: AcpConnector,
    scrubber: Arc<LiveScrubber>,
    daemon: Arc<tokio::sync::Mutex<Option<Arc<Daemon>>>>,
    /// An opening the activation stopped waiting for goes on to its end here, so the session it
    /// may still get is closed rather than left in the program.
    opening: tokio::task::JoinSet<()>,
}

impl WarmAgent {
    pub(super) fn new(connector: AcpConnector, scrubber: Arc<LiveScrubber>) -> WarmAgent {
        WarmAgent { connector, scrubber, daemon: Arc::default(), opening: tokio::task::JoinSet::new() }
    }

    /// Open a session for one activation, starting the program when it is not running.
    pub(super) fn open(&mut self, plan: Plan) -> oneshot::Receiver<Result<AcpSession, String>> {
        while self.opening.try_join_next().is_some() {}
        let (opened, waiting) = oneshot::channel();
        let (slot, connector, scrubber) = (self.daemon.clone(), self.connector.clone(), self.scrubber.clone());
        self.opening.spawn(async move {
            let (agent, startup) = (plan.agent.clone(), plan.startup);
            let session = tokio::time::timeout(startup, open(&slot, connector, scrubber.clone(), plan))
                .await
                .unwrap_or_else(|_| Err(format!("{agent} did not open a session within {} s", startup.as_secs())));
            let _ = opened.send(session.map_err(|error| scrubber.scrub(&error)));
        });
        waiting
    }

    /// Let the program go: what is opened next starts it again. Sessions still held keep theirs.
    pub(super) fn let_go(&mut self) {
        // An opening under way may hold the slot; it starts over on a slot of its own.
        self.daemon = Arc::default();
    }
}

async fn open(
    slot: &tokio::sync::Mutex<Option<Arc<Daemon>>>,
    connector: AcpConnector,
    scrubber: Arc<LiveScrubber>,
    plan: Plan,
) -> Result<AcpSession, String> {
    loop {
        let (daemon, reused) = {
            let mut slot = slot.lock().await;
            match slot.as_ref().filter(|daemon| daemon.agent == plan.agent && daemon.client.is_alive()) {
                Some(daemon) => (daemon.clone(), true),
                None => {
                    *slot = None;
                    let daemon = Arc::new(Daemon::start(&connector, &plan.agent).await?);
                    *slot = Some(daemon.clone());
                    (daemon, false)
                }
            }
        };
        match AcpSession::open(daemon.clone(), &plan, scrubber.clone()).await {
            // It had ended since the last activation, unnoticed: a new one is started, once.
            Err(_) if reused && !daemon.client.is_alive() => continue,
            session => return session,
        }
    }
}

/// The agent's running program.
struct Daemon {
    agent: String,
    client: AcpClient,
    sessions: Arc<Sessions>,
    /// Where it runs: an empty folder of its own, never one of the user's, gone with it.
    cwd: tempfile::TempDir,
}

impl Daemon {
    async fn start(connector: &AcpConnector, agent: &str) -> Result<Daemon, String> {
        let cwd = tempfile::Builder::new()
            .prefix("nypi-principal-")
            .tempdir()
            .map_err(|error| format!("no folder for {agent} to run in: {error}"))?;
        let launch = AcpLaunch {
            program: agent.into(),
            args: Vec::new(),
            env: Vec::new(),
            env_clear: Vec::new(),
            cwd: cwd.path().to_path_buf(),
        };
        let connection = connector(launch).await?;
        let sessions: Arc<Sessions> = Arc::default();
        let (sorted, out) = (sessions.clone(), connection.outgoing.clone());
        let client = AcpClient::start_with(connection, move |incoming| {
            if let Some(answer) = sorted.take(incoming) {
                let _ = out.send(answer.to_string());
            }
        });
        let init = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                    "clientInfo": { "name": "nypi", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
            .await
            .map_err(|error| format!("{agent} did not start its protocol: {error}"))?;
        let version = init["protocolVersion"].as_u64().unwrap_or(0);
        if version != PROTOCOL_VERSION {
            return Err(format!("{agent} speaks ACP version {version}; NyPi speaks version {PROTOCOL_VERSION}"));
        }
        Ok(Daemon { agent: agent.to_string(), client, sessions, cwd })
    }
}

/// What the program said of a session, for the turn of it under way.
enum Frame {
    Text {
        thinking: bool,
        text: String,
    },
    /// It said or did something else: it is at work.
    Other,
    /// The agent used a tool of its own unasked.
    Violation(String),
}

/// The program's sessions, by id.
#[derive(Default)]
struct Sessions(Mutex<HashMap<String, Entry>>);

struct Entry {
    lockdown: Lockdown,
    /// The turn under way. Between turns (a suspended activation) what the session still says is
    /// dropped, and a tool of its own it used is remembered.
    turn: Option<mpsc::UnboundedSender<Frame>>,
    violation: Option<String>,
}

impl Sessions {
    /// Sort what the program sent; a request gets the answer to send back. Questions are answered
    /// here, at once and in every state of the session: only the session's own MCP tools may run,
    /// and nobody is asked about anything else.
    fn take(&self, incoming: Incoming) -> Option<Value> {
        let mut sessions = self.0.lock().unwrap();
        match incoming {
            Incoming::Notification { method, params } if method == "session/update" => {
                let entry = sessions.get_mut(params["sessionId"].as_str()?)?;
                let update = &params["update"];
                let frame = match update["sessionUpdate"].as_str().unwrap_or_default() {
                    "agent_thought_chunk" => Frame::Text { thinking: true, text: chunk_text(&update["content"]) },
                    "agent_message_chunk" => Frame::Text { thinking: false, text: chunk_text(&update["content"]) },
                    "tool_call" | "tool_call_update" => match entry.lockdown.update(update, Instant::now()) {
                        Some(why) => Frame::Violation(why),
                        None => Frame::Other,
                    },
                    _ => Frame::Other,
                };
                match (&entry.turn, frame) {
                    (Some(turn), frame) => {
                        let _ = turn.send(frame);
                    }
                    (None, Frame::Violation(why)) => entry.violation = Some(why),
                    (None, _) => {}
                }
                None
            }
            Incoming::Notification { .. } => None,
            Incoming::Request { id, method, params } if method == "session/request_permission" => {
                let entry = params["sessionId"].as_str().and_then(|id| sessions.get_mut(id));
                let allowed = match entry {
                    Some(entry) => {
                        let own = entry.lockdown.asked(&params["toolCall"]);
                        if let Some(turn) = &entry.turn {
                            let _ = turn.send(Frame::Other);
                        }
                        // Between turns nothing is let run.
                        own && entry.turn.is_some()
                    }
                    None => false,
                };
                let outcome = permission_answer(&params["options"], allowed);
                Some(json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": outcome } }))
            }
            Incoming::Request { id, method, .. } => {
                let message = format!("{method} is not offered");
                Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": message } }))
            }
        }
    }

    /// When a call of a tool of the agent's own that said it is running, and did not ask, has had
    /// its moment to: the turn looks then.
    fn look_again_at(&self, id: &str) -> Option<Instant> {
        self.0.lock().unwrap().get(id)?.lockdown.look_again_at()
    }

    fn overdue(&self, id: &str) -> Option<String> {
        self.0.lock().unwrap().get(id)?.lockdown.overdue(Instant::now())
    }

    /// Why the session may not be used any more, when it did something between turns.
    fn violation(&self, id: &str) -> Option<String> {
        self.0.lock().unwrap().get(id)?.violation.clone()
    }

    /// Follow a session's turn until the guard is dropped.
    fn listen(self: &Arc<Self>, id: &str) -> (mpsc::UnboundedReceiver<Frame>, Listening) {
        let (turn, frames) = mpsc::unbounded_channel();
        if let Some(entry) = self.0.lock().unwrap().get_mut(id) {
            entry.turn = Some(turn);
        }
        (frames, Listening { sessions: self.clone(), id: id.to_string() })
    }
}

struct Listening {
    sessions: Arc<Sessions>,
    id: String,
}

impl Drop for Listening {
    fn drop(&mut self) {
        if let Some(entry) = self.sessions.0.lock().unwrap().get_mut(&self.id) {
            entry.turn = None;
        }
    }
}

/// The session's MCP server: its tools are listed whenever it is asked, and a call goes to the
/// turn under way, or is refused when there is none (a call a suspended session still makes).
struct Bridge {
    endpoint: Arc<FabricEndpoint>,
    turn: CallSlot,
    _serving: AbortOnDropHandle<()>,
}

type CallSlot = Arc<Mutex<Option<mpsc::UnboundedSender<FabricIncoming>>>>;

impl Bridge {
    async fn start(tools: &[ToolDefinition]) -> Result<Bridge, String> {
        let (requests, mut asked) = mpsc::unbounded_channel::<FabricIncoming>();
        let endpoint = FabricEndpoint::start("principal", requests)
            .await
            .map_err(|error| format!("the Principal's tools could not be served: {error}"))?;
        let endpoint = Arc::new(endpoint);
        let turn = CallSlot::default();
        let tools: Vec<Value> = tools
            .iter()
            .map(|tool| json!({ "name": tool.name, "description": tool.description, "inputSchema": tool.parameters }))
            .collect();
        let (answering, calls) = (endpoint.clone(), turn.clone());
        let serving = tokio::spawn(async move {
            while let Some(request) = asked.recv().await {
                if request.method == "tools/list" {
                    answering.respond(&request.req_id, Some(json!({ "tools": tools })), None);
                    continue;
                }
                let turn = calls.lock().unwrap().clone();
                let refused = match turn {
                    Some(turn) => turn.send(request).err().map(|unsent| unsent.0),
                    None => Some(request),
                };
                if let Some(request) = refused {
                    refuse(&answering, &request);
                }
            }
        });
        Ok(Bridge { endpoint, turn, _serving: AbortOnDropHandle::new(serving) })
    }

    /// Take the session's calls until the returned receiver is dropped.
    fn listen(&self) -> Calls {
        let (turn, calls) = mpsc::unbounded_channel();
        *self.turn.lock().unwrap() = Some(turn);
        Calls { calls, turn: self.turn.clone(), endpoint: self.endpoint.clone() }
    }
}

/// The calls of a turn under way. Dropped, it refuses those not begun.
struct Calls {
    calls: mpsc::UnboundedReceiver<FabricIncoming>,
    turn: CallSlot,
    endpoint: Arc<FabricEndpoint>,
}

impl Drop for Calls {
    fn drop(&mut self) {
        *self.turn.lock().unwrap() = None;
        self.calls.close();
        while let Ok(request) = self.calls.try_recv() {
            refuse(&self.endpoint, &request);
        }
    }
}

fn refuse(endpoint: &FabricEndpoint, request: &FabricIncoming) {
    let output = ToolOutput::error("This turn is over: the call did not run.");
    endpoint.respond(&request.req_id, Some(mcp_result(&output)), None);
}

fn mcp_result(output: &ToolOutput) -> Value {
    json!({
        "content": [{ "type": "text", "text": nypi_ai::text_of(&output.content) }],
        "isError": output.is_error,
    })
}

/// How a turn ended.
pub(super) enum End {
    /// The agent finished it, or it was cut after a call that ended the activation.
    Done,
    /// The run's scope was cancelled: the session keeps its context and can be prompted again.
    Stopped,
    /// The agent failed, or may not go on. Scrubbed.
    Failed(String),
}

pub(super) struct Ended {
    pub(super) added: Vec<Message>,
    pub(super) end: End,
    /// A call of this turn that succeeded asked for the activation to end.
    pub(super) terminated: bool,
}

type Answer = AbortOnDropHandle<Result<Value, String>>;

/// One activation's session in the agent. Dropped, it is closed there.
pub(super) struct AcpSession {
    daemon: Arc<Daemon>,
    id: String,
    /// The model the agent named for it.
    model: String,
    /// The MCP server's name, unguessable: what a permission question must name to be answered yes.
    server: String,
    bridge: Bridge,
    scrubber: Arc<LiveScrubber>,
    /// The answer of a prompt that was stopped and has not ended yet.
    stopping: Option<Answer>,
    /// A prompt that was stopped before it could be sent: it goes before the next one.
    unsent: Option<String>,
    /// No prompt was sent yet: the first one carries the charter.
    pub(super) fresh: bool,
    /// What the settings asked of the session and the agent does not offer.
    pub(super) unmet: Vec<String>,
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        let session = json!({ "sessionId": self.id });
        if self.stopping.is_some() {
            self.daemon.client.notify("session/cancel", session.clone());
        }
        self.daemon.client.request_unheard("session/close", session);
        self.daemon.sessions.0.lock().unwrap().remove(&self.id);
    }
}

impl AcpSession {
    async fn open(daemon: Arc<Daemon>, plan: &Plan, scrubber: Arc<LiveScrubber>) -> Result<AcpSession, String> {
        let bridge = Bridge::start(&plan.tools).await?;
        // Short enough that an agent's prefixed name of any tool stays within the 64 characters
        // models take.
        let server = format!("nypi_{}", nypi_node::fabric_mcp::nonce(8));
        let relay = std::env::current_exe().ok();
        let config = bridge.endpoint.mcp_server(&server, plan.transport, relay.as_deref()).to_value();
        let answer = daemon
            .client
            .request("session/new", json!({ "cwd": daemon.cwd.path().display().to_string(), "mcpServers": [config] }))
            .await
            .map_err(|error| format!("{} could not open a session: {error}", plan.agent))?;
        let id = answer["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| format!("{} opened a session without an id", plan.agent))?
            .to_string();
        let names = plan.tools.iter().map(|tool| tool.name.clone());
        let entry = Entry { lockdown: Lockdown::new(&server, names), turn: None, violation: None };
        daemon.sessions.0.lock().unwrap().insert(id.clone(), entry);
        // Made before anything else is asked of it, so it is closed however that goes.
        let model = answer["models"]["currentModelId"].as_str().unwrap_or(&plan.agent).to_string();
        let mut session = AcpSession {
            daemon,
            id,
            model,
            server,
            bridge,
            scrubber,
            stopping: None,
            unsent: None,
            fresh: true,
            unmet: Vec::new(),
        };
        session.configure(&answer["configOptions"], plan).await;
        Ok(session)
    }

    /// Set the model and the thinking level the settings name, as far as the agent offers them.
    async fn configure(&mut self, options: &Value, plan: &Plan) {
        let of = |category: &str| {
            options.as_array().into_iter().flatten().find(|option| option["category"] == category).cloned()
        };
        let model = of("model");
        let current = model.as_ref().and_then(|option| option["currentValue"].as_str()).map(str::to_string);
        if let Some(current) = current.as_ref().filter(|_| self.model == plan.agent) {
            self.model = current.clone();
        }
        if let Some(wanted) = plan.model.as_deref().map(str::trim).filter(|wanted| !wanted.is_empty())
            && wanted != current.as_deref().unwrap_or(&self.model)
        {
            let offered = model.filter(|option| offered(option).iter().any(|value| value == wanted));
            match offered {
                Some(option) => match self.set(&option, wanted).await {
                    Ok(()) => self.model = wanted.to_string(),
                    Err(error) => self.unmet.push(format!("principal.acpModel {wanted}: {error}")),
                },
                None => self.unmet.push(format!(
                    "principal.acpModel: {} offers no model {wanted}; it runs on {}",
                    plan.agent, self.model
                )),
            }
        }
        if let Some(option) = of("thought_level")
            && let Some(level) = nearest_level(plan.thinking, &offered(&option))
            && option["currentValue"] != level.as_str()
            && let Err(error) = self.set(&option, &level).await
        {
            self.unmet.push(format!("principal.thinking {level}: {error}"));
        }
    }

    async fn set(&self, option: &Value, value: &str) -> Result<(), String> {
        let params = json!({ "sessionId": self.id, "configId": option["id"], "value": value });
        self.daemon.client.request("session/set_config_option", params).await.map(|_| ())
    }

    pub(super) fn agent(&self) -> &str {
        &self.daemon.agent
    }

    /// The agent and its model, as the board and the journal name them: `agy/<model>`.
    pub(super) fn reference(&self) -> String {
        format!("{}/{}", self.daemon.agent, self.model)
    }

    /// The name of the MCP server its tools are on.
    pub(super) fn server(&self) -> &str {
        &self.server
    }

    /// Why it cannot be prompted again, when it cannot.
    fn lost(&self) -> Option<String> {
        if !self.daemon.client.is_alive() {
            return Some(format!("{} ended while the activation was suspended", self.daemon.agent));
        }
        self.daemon.sessions.violation(&self.id)
    }

    /// One prompt turn: add `prompts` to the transcript, send `text` (what they say, with what the
    /// session has to be told besides), and follow the agent until it ends its turn. `agent` lends
    /// its transcript and its tools; its own loop does not run.
    pub(super) async fn prompt(
        &mut self,
        agent: &mut Agent,
        prompts: Vec<Message>,
        text: String,
        scope: &RunScope,
        sink: &EventSink,
    ) -> Ended {
        let config = &agent.config;
        let mut turn = AcpTurn { messages: &mut agent.messages, new_messages: Vec::new(), sink, turn_open: false };
        turn.emit(AgentEvent::AgentStart);
        turn.open_turn();
        for message in prompts {
            turn.append(message);
        }
        let mut tr = Translate::new(&self.model, &self.daemon.agent);
        let mut terminated = false;
        let ready = match self.lost() {
            Some(why) => Some(End::Failed(self.scrubber.scrub(&why))),
            None => self.settle_last(scope).await,
        };
        let text = match self.unsent.take() {
            Some(before) => format!("{before}\n\n{text}"),
            None => text,
        };
        let (end, usage) = match ready {
            Some(end) => {
                self.unsent = Some(text);
                (end, Usage::default())
            }
            None => self.follow(config, &mut tr, &mut turn, text, scope, &mut terminated).await,
        };
        let (reason, error) = match &end {
            End::Done => (StopReason::Stop, None),
            End::Stopped => (StopReason::Aborted, None),
            End::Failed(error) => (StopReason::Error, Some(error.clone())),
        };
        tr.close(&mut turn, reason, error, usage);
        let added = std::mem::take(&mut turn.new_messages);
        turn.emit(AgentEvent::AgentEnd { new_messages: added.clone() });
        Ended { added, end, terminated }
    }

    /// Wait for the prompt that was stopped before this one to end: the agent takes one at a time.
    async fn settle_last(&mut self, scope: &RunScope) -> Option<End> {
        let mut last = self.stopping.take()?;
        tokio::select! {
            biased;
            _ = scope.cancel.cancelled() => {
                self.stopping = Some(last);
                Some(End::Stopped)
            }
            ended = tokio::time::timeout(CANCEL_GRACE, &mut last) => match ended {
                // How it ended does not matter, only that it did; a connection gone is found next.
                Ok(_) => None,
                Err(_) => {
                    let agent = &self.daemon.agent;
                    Some(End::Failed(format!("{agent} did not end the turn it was asked to stop")))
                }
            },
        }
    }

    async fn follow(
        &mut self,
        config: &nypi_agent::AgentConfig,
        tr: &mut Translate,
        turn: &mut AcpTurn<'_>,
        text: String,
        scope: &RunScope,
        terminated: &mut bool,
    ) -> (End, Usage) {
        let daemon = self.daemon.clone();
        let (mut frames, listening) = daemon.sessions.listen(&self.id);
        let mut calls = self.bridge.listen();
        // What its calls wait for (an approval) is withdrawn when the turn ends in any way.
        let calling = RunScope { cancel: scope.cancel.child_token(), focus: scope.focus.clone() };
        let withdraw = calling.cancel.clone().drop_guard();
        self.fresh = false;
        let mut answer: Answer = {
            let (daemon, params) =
                (daemon.clone(), json!({ "sessionId": self.id, "prompt": [{ "type": "text", "text": text }] }));
            AbortOnDropHandle::new(tokio::spawn(async move { daemon.client.request("session/prompt", params).await }))
        };
        let mut running: Option<Running<'_>> = None;
        let mut heard = Instant::now();
        let mut closing: Option<Instant> = None;
        enum Break {
            Stopped,
            Closed,
            Failed(String),
            Answered(Result<Value, String>),
        }
        let ended = loop {
            let look = daemon.sessions.look_again_at(&self.id);
            tokio::select! {
                biased;
                _ = scope.cancel.cancelled() => break Break::Stopped,
                Some(frame) = frames.recv() => {
                    heard = Instant::now();
                    match frame {
                        Frame::Text { thinking, text } => tr.delta(turn, thinking, &text),
                        Frame::Other => {}
                        Frame::Violation(why) => break Break::Failed(why),
                    }
                }
                output = async { running.as_mut().expect("guarded").output.as_mut().await }, if running.is_some() => {
                    heard = Instant::now();
                    if let Some(call) = running.take() {
                        if output.terminate && !output.is_error {
                            *terminated = true;
                            closing = Some(Instant::now() + CLOSING);
                        }
                        self.end_call(tr, turn, call.id, &call.request, output);
                    }
                }
                Some(request) = calls.calls.recv(), if running.is_none() => {
                    heard = Instant::now();
                    running = Some(self.begin_call(config, tr, turn, request, &calling));
                }
                _ = until(look) => {
                    if let Some(why) = daemon.sessions.overdue(&self.id) {
                        break Break::Failed(why);
                    }
                }
                _ = until(closing), if running.is_none() => break Break::Closed,
                _ = tokio::time::sleep_until(heard + QUIET), if running.is_none() => {
                    break Break::Failed(format!("{} said nothing for {} s", daemon.agent, QUIET.as_secs()));
                }
                done = &mut answer => {
                    break Break::Answered(done.unwrap_or_else(|error| Err(format!("the prompt was lost: {error}"))));
                }
            }
        };
        if !matches!(ended, Break::Answered(_)) {
            daemon.client.notify("session/cancel", json!({ "sessionId": self.id }));
        }
        // A call under way is told to stop and waited for (the loop's own grace bounds that), so
        // what it did is in the transcript; the ones not begun are refused.
        drop(withdraw);
        if let Some(mut call) = running.take() {
            let output = call.output.as_mut().await;
            *terminated |= output.terminate && !output.is_error;
            self.end_call(tr, turn, call.id, &call.request, output);
        }
        drop(calls);
        // Read in order with the answer: what is here was said before it.
        drop(listening);
        let mut late = None;
        while let Ok(frame) = frames.try_recv() {
            match frame {
                Frame::Text { thinking, text } => tr.delta(turn, thinking, &text),
                Frame::Violation(why) => late = late.or(Some(why)),
                Frame::Other => {}
            }
        }
        let scrubbed = |why: String| End::Failed(self.scrubber.scrub(&why));
        match ended {
            Break::Stopped => {
                self.stopping = Some(answer);
                (late.map_or(End::Stopped, scrubbed), Usage::default())
            }
            Break::Failed(why) => (scrubbed(why), Usage::default()),
            Break::Closed => {
                let usage = match tokio::time::timeout(CUT_GRACE, &mut answer).await {
                    Ok(Ok(Ok(answer))) => usage_of(&answer["usage"]),
                    Ok(_) => Usage::default(),
                    Err(_) => {
                        self.stopping = Some(answer);
                        Usage::default()
                    }
                };
                (late.map_or(End::Done, scrubbed), usage)
            }
            Break::Answered(Err(error)) => (scrubbed(late.unwrap_or(error)), Usage::default()),
            Break::Answered(Ok(answer)) => {
                let usage = usage_of(&answer["usage"]);
                let end = match answer["stopReason"].as_str().unwrap_or("end_turn") {
                    _ if late.is_some() => scrubbed(late.unwrap_or_default()),
                    "end_turn" => End::Done,
                    other => scrubbed(format!("{} ended its turn early ({other})", daemon.agent)),
                };
                (end, usage)
            }
        }
    }

    fn begin_call<'a>(
        &self,
        config: &'a nypi_agent::AgentConfig,
        tr: &mut Translate,
        turn: &mut AcpTurn<'_>,
        request: FabricIncoming,
        scope: &RunScope,
    ) -> Running<'a> {
        let name = request.params["name"].as_str().unwrap_or_default().to_string();
        let mut arguments = match &request.params["arguments"] {
            given @ Value::Object(_) => given.clone(),
            _ => json!({}),
        };
        // agy adds a summary of its own to every call; a tool that does not take one never sees it.
        let declared = config.tools.iter().map(|tool| tool.definition()).find(|tool| tool.name == name);
        if declared.is_none_or(|tool| tool.parameters["properties"].get("toolSummary").is_none())
            && let Some(map) = arguments.as_object_mut()
        {
            map.remove("toolSummary");
        }
        let id = format!("p-{}", uuid::Uuid::now_v7().simple());
        let call = ToolCall { id: id.clone(), name, arguments, arguments_error: None };
        let mut shown = call.clone();
        self.scrubber.scrub_value(&mut shown.arguments);
        tr.begin_own(turn, &shown);
        let scope = scope.clone();
        let output = Box::pin(async move { config.carry_out(&call, &scope).await });
        Running { id, request, output }
    }

    /// Keep what a call gave, whole, and then tell the agent.
    fn end_call(
        &self,
        tr: &mut Translate,
        turn: &mut AcpTurn<'_>,
        id: String,
        request: &FabricIncoming,
        output: ToolOutput,
    ) {
        let answer = mcp_result(&output);
        tr.end_own(turn, &id, output);
        self.bridge.endpoint.respond(&request.req_id, Some(answer), None);
    }
}

/// The call being carried out.
struct Running<'a> {
    id: String,
    request: FabricIncoming,
    output: BoxFuture<'a, ToolOutput>,
}

async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// The values a session's option offers, whether the agent lists them flat or in groups.
fn offered(option: &Value) -> Vec<String> {
    let mut values = Vec::new();
    for choice in option["options"].as_array().into_iter().flatten() {
        match choice["value"].as_str() {
            Some(value) => values.push(value.to_string()),
            None => values.extend(offered(choice)),
        }
    }
    values
}

/// The offered level nearest to `wanted`: the highest not above it, else the lowest there is.
fn nearest_level(wanted: ThinkingLevel, offered: &[String]) -> Option<String> {
    let rank =
        |level: &str| ["off", "minimal", "low", "medium", "high", "xhigh", "max"].iter().position(|l| *l == level);
    let wanted = rank(wanted.as_str())?;
    let mut known: Vec<(usize, &String)> = offered.iter().filter_map(|level| Some((rank(level)?, level))).collect();
    known.sort_by_key(|(rank, _)| *rank);
    let at_most = known.iter().rev().find(|(rank, _)| *rank <= wanted);
    at_most.or(known.first()).map(|(_, level)| (*level).clone())
}

/// Make a transcript an ACP agent wrote one that NyPi's own loop can go on from: its replies that
/// failed or were stopped, its reasoning (another model's), and what is left empty by that are
/// taken out; every call stays with its result. NyPi's own replies are left as they are.
pub(super) fn readable_by_native(messages: &mut Vec<Message>) {
    messages.retain_mut(|message| {
        let Message::Assistant(reply) = message else { return true };
        if reply.api != "acp" {
            return true;
        }
        reply.content.retain(|block| match block {
            ContentBlock::Thinking { .. } => false,
            ContentBlock::Text { text, .. } => !text.trim().is_empty(),
            _ => true,
        });
        !reply.content.is_empty() && !matches!(reply.stop_reason, StopReason::Aborted | StopReason::Error)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_thinking_level_offered_is_chosen() {
        let offered: Vec<String> = ["low", "medium", "high", "xhigh"].map(String::from).into();
        let nearest = |level| nearest_level(level, &offered).unwrap();
        assert_eq!(nearest(ThinkingLevel::Off), "low");
        assert_eq!(nearest(ThinkingLevel::Minimal), "low");
        assert_eq!(nearest(ThinkingLevel::High), "high");
        assert_eq!(nearest_level(ThinkingLevel::Max, &offered).unwrap(), "xhigh");
        assert_eq!(nearest_level(ThinkingLevel::High, &["fast".into()]), None, "none it knows");
    }

    #[test]
    fn offered_values_are_read_flat_or_in_groups() {
        let flat = json!({ "options": [{ "value": "a" }, { "value": "b" }] });
        let grouped = json!({ "options": [{ "group": "g", "options": [{ "value": "a" }] }, { "value": "b" }] });
        assert_eq!(offered(&flat), ["a", "b"]);
        assert_eq!(offered(&grouped), ["a", "b"]);
        assert!(offered(&json!({})).is_empty());
    }

    #[test]
    fn a_transcript_handed_over_keeps_calls_and_drops_what_failed_or_is_empty() {
        let reply = |api: &str, content: Vec<ContentBlock>, stop| {
            let mut reply = nypi_ai::AssistantMessage::empty(api, "agy", "m");
            (reply.content, reply.stop_reason) = (content, stop);
            Message::Assistant(reply)
        };
        let thinking = || ContentBlock::Thinking { thinking: "hm".into(), signature: None, redacted: false };
        let text = |text: &str| ContentBlock::Text { text: text.into(), text_signature: None };
        let call = ContentBlock::ToolCall {
            id: "p-1".into(),
            name: "goals".into(),
            arguments: json!({}),
            arguments_error: None,
            thought_signature: None,
        };
        let mut messages = vec![
            Message::user_text("go"),
            reply("acp", vec![thinking(), call], StopReason::ToolUse),
            reply("acp", vec![thinking()], StopReason::Stop),
            reply("acp", vec![], StopReason::Stop),
            reply("acp", vec![text("half")], StopReason::Error),
            reply("faux", vec![thinking()], StopReason::Stop),
        ];
        readable_by_native(&mut messages);
        assert_eq!(messages.len(), 3, "{messages:?}");
        let Message::Assistant(kept) = &messages[1] else { panic!("the call") };
        assert!(matches!(kept.content.as_slice(), [ContentBlock::ToolCall { .. }]));
    }
}
