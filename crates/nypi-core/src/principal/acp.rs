//! The Principal's turns in an ACP agent. One agent program is kept warm for all activations, and
//! each activation opens a session of its own in it, so nothing of one activation is in another's
//! context; the session is closed when the activation lets go of it. What the program sends is
//! sorted by its `sessionId` alone, so what a stopped session still says reaches no other.
//!
//! The bridge runs NyPi tools through the Principal's ordinary gates. Native permissions go
//! through the same Inspector as a worker's. Both routes feed the activation's transcript.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use nypi_agent::{Agent, AgentEvent, EventSink, RunScope, ToolOutput};
use nypi_ai::{ContentBlock, Message, StopReason, ThinkingLevel, ToolCall, ToolDefinition, Usage};
use nypi_node::proto::FabricTransport;
use nypi_node::{FabricIncoming, fabric_mcp::FabricEndpoint};
use nypi_vault::secrets::LiveScrubber;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;

use super::harness::{OwnTools, Question, Reports};
use crate::acp::{AcpClient, AcpConnection, AcpConnector, AcpLaunch, Incoming};
use crate::acp_worker::permission_request;
use crate::acp_worker::{
    AcpTurn, CANCEL_GRACE, SessionWants, Translate, chunk_text, configure, handshake, new_session, usage_of,
};
use crate::guardian::ApprovalOrigin;
use crate::inspector::{ExternalDecision, Inspector};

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
    /// Permission fixed at activation admission for a paid review during this session.
    pub(super) native_admitted: bool,
    pub(super) agent: String,
    pub(super) cwd: PathBuf,
    pub(super) inspector: Arc<Inspector>,
    pub(super) activation: String,
    pub(super) logs: super::journal::Logs,
    pub(super) startup: Duration,
    pub(super) transport: FabricTransport,
    /// This harness's model selection on the Principal plane.
    pub(super) model: Option<String>,
    /// The Principal's slot's level (`principal.thinking`), set as far as the agent offers levels.
    pub(super) thinking: ThinkingLevel,
    pub(super) tools: Vec<ToolDefinition>,
}

impl Plan {
    /// A sign-in or quota refusal can arrive before a session exists.
    fn observe_open_error(&self, code: Option<i64>) {
        if let Some(reason) = crate::acp_worker::availability::rpc_refusal(code) {
            crate::acp_worker::availability::Outages::for_home(&self.logs.paths.home).observe(
                None,
                &self.agent,
                Some(reason),
                None,
                &self.inspector,
            );
        }
    }

    fn wants(&self) -> SessionWants {
        SessionWants {
            model: self.model.clone(),
            model_setting: format!("principal.runnerModels.{}", self.agent),
            thinking: Some(self.thinking),
            thinking_setting: "principal.thinking".into(),
            thinking_by_default: true,
            unreadable: Vec::new(),
        }
    }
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
            match slot
                .as_ref()
                .filter(|daemon| daemon.agent == plan.agent && daemon.cwd == plan.cwd && daemon.client.is_alive())
            {
                Some(daemon) => (daemon.clone(), true),
                None => {
                    *slot = None;
                    let daemon = Arc::new(Daemon::start(&connector, &plan).await?);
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
    /// Launch and session agree even for harness tools relative to the process directory.
    cwd: PathBuf,
    /// What it said at `initialize` it takes in a prompt (decision D141): the user's images go to
    /// it as images only when it takes them.
    capabilities: crate::attachments::PromptCapabilities,
}

impl Daemon {
    async fn start(connector: &AcpConnector, plan: &Plan) -> Result<Daemon, String> {
        let (agent, cwd) = (plan.agent.as_str(), plan.cwd.as_path());
        let launch = AcpLaunch {
            codex: None,
            program: agent.into(),
            args: Vec::new(),
            env: Vec::new(),
            env_clear: Vec::new(),
            cwd: cwd.to_owned(),
        };
        let connection = connector(launch).await?;
        let sessions: Arc<Sessions> = Arc::default();
        let (sorted, out) = (sessions.clone(), connection.outgoing.clone());
        let client = AcpClient::start_with(connection, move |incoming| {
            if let Some(answer) = sorted.take(incoming, &out) {
                let _ = out.send(answer.to_string());
            }
        });
        let init = handshake(&client, agent).await.map_err(|error| {
            plan.observe_open_error(error.code);
            error.message
        })?;
        let capabilities = crate::attachments::PromptCapabilities::of(&init);
        Ok(Daemon { agent: agent.to_string(), client, sessions, cwd: cwd.to_owned(), capabilities })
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
    Tool(Value),
    Question(Question),
}

/// Only active turns have a receiver. Routing never waits for an approval.
#[derive(Default)]
struct Sessions(Mutex<HashMap<String, mpsc::UnboundedSender<Frame>>>);

impl Sessions {
    fn take(&self, incoming: Incoming, out: &mpsc::UnboundedSender<String>) -> Option<Value> {
        let (session, frame) = match incoming {
            Incoming::Notification { method, params } if method == "session/update" => {
                let update = &params["update"];
                let frame = match update["sessionUpdate"].as_str() {
                    Some("agent_thought_chunk" | "agent_message_chunk") => Frame::Text {
                        thinking: update["sessionUpdate"] == "agent_thought_chunk",
                        text: chunk_text(&update["content"]),
                    },
                    Some("tool_call" | "tool_call_update") => Frame::Tool(update.clone()),
                    _ => Frame::Other,
                };
                (params["sessionId"].as_str()?.to_owned(), frame)
            }
            Incoming::Notification { .. } => return None,
            Incoming::Request { id, method, params } if method == "session/request_permission" => {
                let session = params["sessionId"].as_str().unwrap_or_default().to_owned();
                (session, Frame::Question(Question::new(id, params, out)))
            }
            Incoming::Request { id, method, .. } => {
                return Some(json!({
                    "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("{method} is not offered") }
                }));
            }
        };
        if let Some(turn) = self.0.lock().unwrap().get(&session) {
            let _ = turn.send(frame);
        }
        None
    }

    /// Follow a session's turn until the guard is dropped.
    fn listen(self: &Arc<Self>, id: &str) -> (mpsc::UnboundedReceiver<Frame>, Listening) {
        let (turn, frames) = mpsc::unbounded_channel();
        self.0.lock().unwrap().insert(id.to_owned(), turn);
        (frames, Listening { sessions: self.clone(), id: id.to_string() })
    }
}

struct Listening {
    sessions: Arc<Sessions>,
    id: String,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.sessions.0.lock().unwrap().remove(&self.id);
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
    /// A sent prompt lost its outcome. Starting it on another executor could repeat effects.
    Unknown(String),
    /// Account refusal with an answered prompt. The runner checks for prior effects.
    Unavailable(nypi_node::proto::HarnessUnavailable),
}

pub(super) struct Ended {
    pub(super) added: Vec<Message>,
    pub(super) end: End,
    /// A call of this turn that succeeded asked for the activation to end.
    pub(super) terminated: bool,
}

type Answer = AbortOnDropHandle<Result<Value, crate::acp::RequestError>>;

/// One activation's session in the agent. Dropped, it is closed there.
pub(super) struct AcpSession {
    _open: crate::acp_worker::OpenSession,
    daemon: Arc<Daemon>,
    id: String,
    /// The model the agent named for it.
    model: String,
    pub(super) tools: OwnTools,
    pub(super) plan: Plan,
    bridge: Bridge,
    pub(super) scrubber: Arc<LiveScrubber>,
    /// The answer of a prompt that was stopped and has not ended yet.
    stopping: Option<Answer>,
    /// A prompt that was stopped before it could be sent: it goes before the next one.
    unsent: Option<String>,
    /// No prompt was sent yet: the first one carries the charter.
    pub(super) fresh: bool,
    /// What the settings asked of the session and the agent does not offer.
    pub(super) unmet: Vec<String>,
    /// How many times `session/new` failed for a moment before it opened.
    pub(super) retried: usize,
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        let session = json!({ "sessionId": self.id });
        if self.stopping.is_some() {
            self.daemon.client.notify("session/cancel", session.clone());
        }
        self.daemon.client.request_unheard("session/close", session);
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
        let params = json!({ "cwd": plan.cwd.display().to_string(), "mcpServers": [config] });
        let opened = new_session(&daemon.client, params).await.map_err(|error| {
            plan.observe_open_error(error.code);
            format!("{} could not open a session: {}", plan.agent, error.message)
        })?;
        let answer = opened.answer;
        let id = answer["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| format!("{} opened a session without an id", plan.agent))?
            .to_string();
        let names = plan.tools.iter().map(|tool| tool.name.clone());
        // Made before anything else is asked of it, so it is closed however that goes.
        let mut session = AcpSession {
            _open: crate::acp_worker::OpenSession::new(&plan.logs.paths.home, None, &plan.agent),
            daemon,
            id,
            model: plan.agent.clone(),
            tools: OwnTools::new(server, names),
            plan: plan.clone(),
            bridge,
            scrubber,
            stopping: None,
            unsent: None,
            fresh: true,
            unmet: Vec::new(),
            retried: opened.passed.len(),
        };
        let configured = configure(&session.daemon.client, &session.id, &plan.agent, &answer, &plan.wants()).await;
        (session.model, session.unmet) = (configured.model, configured.unmet);
        Ok(session)
    }

    /// The agent and its model, as the board and the journal name them: `agy/<model>`.
    pub(super) fn reference(&self) -> String {
        crate::runtime::agent_on(&self.daemon.agent, &self.model)
    }

    /// The name of the MCP server its tools are on.
    pub(super) fn server(&self) -> &str {
        &self.tools.server
    }

    /// Why it cannot be prompted again, when it cannot.
    fn lost(&self) -> Option<String> {
        if !self.daemon.client.is_alive() {
            return Some(format!("{} ended while the activation was suspended", self.daemon.agent));
        }
        None
    }

    /// Native calls go to the local session folder, including when the user's focus is remote.
    pub(super) fn target(&self) -> crate::place::CallTarget {
        crate::place::CallTarget { folder: self.plan.cwd.clone(), device: None, home: None }
    }

    /// Process a turn frame. Approval futures live only as long as this turn.
    fn frame(
        &self,
        frame: Frame,
        reports: &mut Reports,
        questions: &mut FuturesUnordered<BoxFuture<'static, ()>>,
        tr: &mut Translate,
        turn: &mut AcpTurn<'_>,
    ) -> Option<String> {
        match frame {
            Frame::Other => {}
            Frame::Text { thinking, text } => tr.delta(turn, thinking, &self.scrubber.scrub(&text)),
            Frame::Tool(update) => return reports.update(&update, self, tr, turn),
            Frame::Question(mut question) => {
                if question.params["toolCall"]["toolCallId"].as_str().is_none_or(str::is_empty) {
                    return None; // A permission must identify the call it would allow.
                }
                let call = reports.merge(&question.params["toolCall"]);
                // A schema filename is still subject to Protected, including through symlinks.
                if self.tools.owns(call) || (self.tools.reads_schema(call) && self.guard_violation(call).is_none()) {
                    question.answer(Some(true));
                } else {
                    let agent = &self.daemon.agent;
                    let origin = ApprovalOrigin::Principal {
                        native_admitted: self.plan.native_admitted,
                        agent: agent.clone(),
                        activation: self.plan.activation.clone(),
                        session: self.id.clone(),
                    };
                    let request =
                        permission_request(call, agent, origin, &self.plan.cwd, Some(self.target()), &self.scrubber);
                    let inspector = self.plan.inspector.clone();
                    questions.push(Box::pin(async move {
                        let decision = inspector.approve_external(request).await;
                        question.answer(Some(matches!(decision, ExternalDecision::Approve)));
                    }));
                }
            }
        }
        None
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
        // The images of what it is asked (decision D141): of what came before the session too,
        // when the session is new and is told that as well (`wire`).
        let images: Vec<Message> = match self.fresh {
            true => agent.messages.iter().chain(&prompts).cloned().collect(),
            false => prompts.clone(),
        };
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
            None => {
                let prompt = crate::attachments::acp_prompt(&text, &images, self.daemon.capabilities);
                self.follow(config, &mut tr, &mut turn, prompt, scope, &mut terminated).await
            }
        };
        let (reason, error) = match &end {
            End::Unavailable(why) => (StopReason::Error, Some(why.to_string())),
            End::Done => (StopReason::Stop, None),
            End::Stopped => (StopReason::Aborted, None),
            End::Failed(error) | End::Unknown(error) => (StopReason::Error, Some(error.clone())),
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
                    self.daemon.client.terminate();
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
        prompt: Value,
        scope: &RunScope,
        terminated: &mut bool,
    ) -> (End, Usage) {
        let daemon = self.daemon.clone();
        // An ACP harness can execute before even its first notification. Sync the handoff
        // before sending the prompt so a crash in that window cannot replay its effects.
        let dispatch = super::ActivationEvent::Dispatching {
            at: crate::memory::now(),
            tool: "session/prompt".into(),
            call_id: self.id.clone(),
        };
        if let Err(error) = self.plan.logs.event(&self.plan.activation, &dispatch) {
            return (End::Failed(format!("could not record ACP prompt dispatch: {error}")), Usage::default());
        }
        let mut reports = Reports::default();
        let mut questions = FuturesUnordered::new();
        let (mut frames, listening) = daemon.sessions.listen(&self.id);
        let mut calls = self.bridge.listen();
        // What its calls wait for (an approval) is withdrawn when the turn ends in any way.
        let calling = RunScope { cancel: scope.cancel.child_token(), focus: scope.focus.clone() };
        let withdraw = calling.cancel.clone().drop_guard();
        self.fresh = false;
        let mut answer: Answer = {
            let (daemon, params) = (daemon.clone(), json!({ "sessionId": self.id, "prompt": prompt }));
            AbortOnDropHandle::new(tokio::spawn(async move {
                daemon.client.request_with_code("session/prompt", params).await
            }))
        };
        let mut running: Option<Running<'_>> = None;
        let mut heard = Instant::now();
        let mut closing: Option<Instant> = None;
        enum Break {
            Stopped,
            Closed,
            Failed(String),
            Quiet,
            Answered(Result<Value, crate::acp::RequestError>),
        }
        let ended = loop {
            tokio::select! {
                biased;
                _ = scope.cancel.cancelled() => break Break::Stopped,
                Some(frame) = frames.recv() => {
                    heard = Instant::now();
                    if let Some(why) = self.frame(frame, &mut reports, &mut questions, tr, turn) {
                        break Break::Failed(why);
                    }
                }
                Some(()) = questions.next(), if !questions.is_empty() => { heard = Instant::now(); }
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
                _ = until(closing), if running.is_none() => break Break::Closed,
                _ = tokio::time::sleep_until(heard + QUIET), if running.is_none() && questions.is_empty() => {
                    break Break::Quiet;
                }
                done = &mut answer => {
                    break Break::Answered(done.unwrap_or_else(|error| Err(crate::acp::RequestError::ended(format!("the prompt was lost: {error}")))));
                }
            }
        };
        if !matches!(ended, Break::Answered(_)) {
            daemon.client.notify("session/cancel", json!({ "sessionId": self.id }));
        }
        // A call under way is told to stop and waited for (the loop's own grace bounds that), so
        // what it did is in the transcript; the ones not begun are refused.
        drop(listening);
        drop(questions);
        drop(calls);
        drop(withdraw);
        if let Some(mut call) = running.take() {
            let output = call.output.as_mut().await;
            *terminated |= output.terminate && !output.is_error;
            self.end_call(tr, turn, call.id, &call.request, output);
        }
        // Drain updates ordered ahead of the prompt response. Late questions withdraw on drop.
        let mut late = None;
        while let Ok(frame) = frames.try_recv() {
            match frame {
                Frame::Tool(update) => late = reports.update(&update, self, tr, turn).or(late),
                Frame::Text { thinking, text } => tr.delta(turn, thinking, &self.scrubber.scrub(&text)),
                Frame::Question(_) | Frame::Other => {}
            }
        }
        reports.close(&self.tools, tr, turn, &self.scrubber);
        let scrubbed = |why: String| End::Failed(self.scrubber.scrub(&why));
        match ended {
            Break::Stopped => {
                self.stopping = Some(answer);
                (late.map_or(End::Stopped, scrubbed), Usage::default())
            }
            Break::Quiet => {
                // A quiet turn may still answer cancellation; reset its process only if wedged.
                if tokio::time::timeout(CANCEL_GRACE, &mut answer).await.is_err() {
                    daemon.client.terminate();
                }
                (End::Unknown(format!("{} said nothing for {} s", daemon.agent, QUIET.as_secs())), Usage::default())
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
            Break::Answered(Err(error)) => {
                if late.is_none()
                    && let Some(reason) = crate::acp_worker::availability::rpc_refusal(error.code)
                {
                    return (End::Unavailable(reason), Usage::default());
                }
                let why = self.scrubber.scrub(&late.unwrap_or(error.message));
                let end = match error.dispatch {
                    crate::acp::Dispatch::DispatchedOutcomeUnknown => End::Unknown(why),
                    _ => End::Failed(why),
                };
                (end, Usage::default())
            }
            Break::Answered(Ok(answer)) => {
                let usage = usage_of(&answer["usage"]);
                let end = match crate::acp::TurnStop::read(&answer) {
                    _ if late.is_some() => scrubbed(late.unwrap_or_default()),
                    _ if let Some(why) = tr.refusal(&answer) => End::Unavailable(why),
                    crate::acp::TurnStop::EndTurn => End::Done,
                    _ => scrubbed(format!("{} ended its turn early ({})", daemon.agent, answer["stopReason"])),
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
