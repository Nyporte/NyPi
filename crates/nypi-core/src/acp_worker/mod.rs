//! A task carried out by a coding agent that speaks the Agent Client Protocol (decision D109):
//! the Antigravity CLI (`agy acp`) by default, or any agent the user sets up under
//! `tasks.acpAgents`. It is a runtime's driver (decision D129): it takes the run's prompts, drives
//! the agent's handle (steering, follow-ups, the run's abort scope, `interrupt_tool`), and reports
//! what happens as the in-process loop's events and messages, so the task is NyPi's in every
//! other way: its ledger record and session file, the `[tN]` reference each tool result gets, the
//! evidence manifest the Principal reviews by, the board's live card, steering, stopping, and a
//! send-back that goes on in the same agent session. The run's observers (the Inspector's
//! scrubbing, the ledger's record, the citations) follow its calls; its gate does not, since the
//! agent's own questions already went through the Inspector (`ask`).
//!
//! The agent holds its own model, context, and tools. NyPi keeps it safe in three places:
//! - The operating system: the agent and everything it starts run inside NyPi's tool sandbox,
//!   which keeps them from what `Protected` names whatever the agent decides to ask about. (An
//!   agent may run commands it judges safe without asking; agy does.)
//! - Its questions: each `session/request_permission` goes through the Inspector, the guard
//!   first, then NyPi's own approval policy and mode as for a worker's call (decision D140), then
//!   the approval reviewer, then the user, with the same timeout as NyPi's own calls. An approval
//!   is always for this call only, never "always". A question about a call of the task's own
//!   Fabric server, named eagerly or through agy's lazy `call_mcp_tool` (`mcp_call.rs`), is
//!   answered yes at once: the hub's Fabric gate judges the call itself.
//! - What it reports: a call the guard would refuse that ran without asking stops the task.
//!
//! Only the protocol's standard fields are relied on (a tool call's `kind`, `title`, `content`,
//! `locations`, `rawInput`, `rawOutput`, and the `stopReason` and `usage` of a prompt), so a new
//! version of an agent works as long as it speaks ACP. What starts it is settings.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nypi_agent::{Agent, AgentEvent, AgentHandle, EventSink, RunScope, ToolObserver, ToolOutput};
use nypi_ai::{Message, StopReason, ToolCall};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use crate::acp::{AcpClient, AcpConnector, AcpLaunch, Incoming, RequestError};
use crate::guardian::{ApprovalOrigin, ExternalApprovalRequest};
use crate::inspector::{Alert, AlertLevel, ExternalDecision, Inspector};
use crate::ledger::TaskId;

mod open_sessions;
pub use open_sessions::OpenSession;
pub(crate) mod availability;
mod check;
mod launch;
pub(crate) mod mcp_call;
mod session;
mod translate;

pub use check::{CheckLine, CheckReport, HarnessCheck, ModelProbe, ModelProbeError, ProbeAccount, check, probe_models};
pub use launch::{LaunchInputs, LaunchRole, launch, resolve_binary};
pub use session::SessionWants;
pub(crate) use session::{CANCEL_GRACE, configure, handshake, new_session};
pub(crate) use translate::{ARGUMENTS_DETAIL, AcpTurn, Translate, chunk_text, raw_input, usage_of};
use translate::{ToolRun, finish_failed, output_text, summary_of};
pub(crate) use translate::{arguments_of, locations_of, tool_name};

/// The same call metadata reaches the Inspector from either ACP plane.
pub(crate) fn permission_request(
    call: &Value,
    agent: &str,
    origin: ApprovalOrigin,
    cwd: &std::path::Path,
    target: Option<crate::place::CallTarget>,
    scrubber: &nypi_vault::secrets::LiveScrubber,
) -> ExternalApprovalRequest {
    let tool = tool_name(call);
    let arguments = arguments_of(call);
    let kind = call["kind"].as_str().map(str::to_string);
    let summary = scrubber.scrub(&summary_of(call, &tool, &arguments));
    let what = kind.as_deref().unwrap_or("tool");
    ExternalApprovalRequest {
        origin,
        call_id: call["toolCallId"].as_str().unwrap_or_default().to_owned(),
        policy_reason: format!("{agent} asks before this {what} action"),
        tool,
        kind,
        summary,
        arguments,
        locations: locations_of(call),
        cwd: cwd.into(),
        target,
    }
}

/// Select a once-only option. Withdrawal or a missing option cancels the request.
pub(crate) fn permission_answer(options: &Value, allowed: Option<bool>) -> Value {
    let selected = allowed.and_then(|allow| {
        let kind = if allow { "allow_once" } else { "reject_once" };
        options.as_array()?.iter().find(|o| o["kind"] == kind)?["optionId"].as_str()
    });
    let outcome = match selected {
        Some(id) => json!({"outcome": "selected", "optionId": id}),
        None => json!({"outcome": "cancelled"}),
    };
    json!({ "outcome": outcome })
}

/// The protocol version spoken.
pub const PROTOCOL_VERSION: u64 = 1;

/// What a runtime needs to run its turns in an ACP agent.
pub struct AcpWorkerSetup {
    /// Whether native is a later candidate in this session's admitted route.
    pub native_admitted: bool,
    pub agent: String,
    pub launch: AcpLaunch,
    pub connector: AcpConnector,
    pub startup_timeout: Duration,
    pub inspector: Arc<Inspector>,
    /// The runtime's task in the ledger, for the approval requests' origin.
    pub task: Arc<Mutex<Option<TaskId>>>,
    pub home: PathBuf,
    /// Where the agent runs when that is another device than the hub's (decision D110): its own
    /// actions are judged against that device's home and folder.
    pub target: Option<crate::place::CallTarget>,
    /// The MCP servers given in `session/new`: the task's Fabric server, when there is one.
    pub mcp_servers: Vec<Value>,
    /// The Fabric server's name, a fresh nonce per session (`nypi_<hex>`): a permission request
    /// for one of its tools is answered at once, since the hub's Fabric gate judges the call itself.
    pub fabric_server_name: Option<String>,
    /// The Fabric calls the hub carried out, for the evidence of calls the agent reports bare.
    pub fabric_log: Option<crate::fabric::FabricCallLog>,
    /// What the agent's brief says of the fabric (`worker-acp-fabric`), when it has one.
    pub fabric_note: Option<String>,
    /// The task's Fabric session: each prompt is a turn of it, and stopping or interrupting the
    /// turn withdraws its calls (decision D111).
    pub fabric_session: Option<Arc<crate::fabric::FabricSession>>,
    /// The model and the thinking level each session is set to (`tasks.agy`, `tasks.codex`, `tasks.acpAgents`).
    pub wants: SessionWants,
}

/// An agent session that lives as long as the runtime, so a task sent back goes on where it
/// stopped.
struct Live {
    _open: OpenSession,
    can_steer: bool,
    client: Arc<AcpClient>,
    id: String,
    incoming: mpsc::UnboundedReceiver<Incoming>,
    /// What the agent said at `initialize` it takes in a prompt (decision D141).
    capabilities: crate::attachments::PromptCapabilities,
}

pub struct AcpWorker {
    setup: AcpWorkerSetup,
    /// The credential of the link that provided the current harness connection.
    peer_key: Mutex<Option<String>>,
    live: tokio::sync::Mutex<Option<Live>>,
    /// The model the agent named for its session, for the board and the session file.
    model: Mutex<String>,
    scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
    /// What the agent did not offer of `wants`: all of it, so each is said once even when a
    /// session is opened again, and what is still to be said. Said when a run begins, since what a
    /// task's runtime raises while it is made is not news (`TaskPool::spawn_beside`).
    unmet: Mutex<(HashSet<String>, Vec<String>)>,
}

impl AcpWorker {
    pub fn new(setup: AcpWorkerSetup) -> AcpWorker {
        let scrubber = crate::shared::live_scrubber(&setup.home);
        let model = Mutex::new(setup.agent.clone());
        AcpWorker {
            setup,
            peer_key: Mutex::default(),
            live: tokio::sync::Mutex::new(None),
            model,
            scrubber,
            unmet: Mutex::default(),
        }
    }

    pub(crate) fn account(&self) -> Option<availability::RemoteAccount> {
        self.device().map(|name| availability::RemoteAccount {
            device: name.to_string(),
            peer_key: self.peer_key.lock().unwrap().clone(),
        })
    }

    pub(crate) fn device(&self) -> Option<&str> {
        self.setup.target.as_ref().and_then(|t| t.device.as_deref())
    }

    pub fn agent(&self) -> &str {
        &self.setup.agent
    }

    /// What the agent's brief says of the task's fabric.
    pub fn fabric_note(&self) -> Option<&str> {
        self.setup.fabric_note.as_deref()
    }

    /// The agent's model as it named it, else the agent's name.
    pub fn model(&self) -> String {
        self.model.lock().unwrap().clone()
    }

    /// Start the agent and open its session, unless that is done; bounded by the startup
    /// timeout. The error says why, for the user and the pool's next admission candidate.
    pub async fn connect(&self) -> Result<(), String> {
        self.connect_reporting(&self.setup.inspector, None).await
    }

    /// During admission the worker has no event receiver yet. Send its outage to the caller
    /// that owns the task and knows which executor can be tried next.
    pub(crate) async fn connect_reporting(&self, inspector: &Inspector, next: Option<&str>) -> Result<(), String> {
        self.connected().await.map_err(|error| {
            if let Some(reason) = availability::rpc_refusal(error.code) {
                availability::Outages::for_home(&self.setup.home).observe(
                    self.account().as_ref(),
                    &self.setup.agent,
                    Some(reason),
                    next,
                    inspector,
                );
            }
            error.message
        })
    }

    /// Keep the protocol code if the session closed between pool admission and prompt dispatch.
    async fn connected(&self) -> Result<(), RequestError> {
        let mut live = self.live.lock().await;
        if live.as_ref().is_some_and(|live| live.client.is_alive()) {
            return Ok(());
        }
        *live = None;
        let opened = tokio::time::timeout(self.setup.startup_timeout, self.open()).await.map_err(|_| {
            before_prompt(format!(
                "{} did not start within {} s",
                self.setup.agent,
                self.setup.startup_timeout.as_secs()
            ))
        })??;
        *live = Some(opened);
        Ok(())
    }

    async fn open(&self) -> Result<Live, RequestError> {
        let connection = (self.setup.connector)(self.setup.launch.clone()).await.map_err(before_prompt)?;
        *self.peer_key.lock().unwrap() = connection.incoming.peer_key().map(str::to_owned);
        // The servers the setup names, and the ones the connection brought (the task's Fabric
        // server, served by the agent's node).
        let mut mcp_servers = self.setup.mcp_servers.clone();
        mcp_servers.extend(connection.mcp_servers.iter().cloned());
        let (client, incoming) = AcpClient::start(connection);
        let client = Arc::new(client);
        let init = handshake(&client, &self.setup.agent).await?;
        let params = json!({ "cwd": self.setup.launch.cwd.display().to_string(), "mcpServers": mcp_servers });
        let opened = new_session(&client, params).await.map_err(|mut error| {
            error.message = format!("{} could not open a session: {}", self.setup.agent, error.message);
            error
        })?;
        if !opened.passed.is_empty() {
            let passed: Vec<String> = opened.passed.iter().map(|error| self.scrubber.scrub(error)).collect();
            self.setup
                .inspector
                .record("harness", json!({ "acpSessionRetried": { "agent": self.setup.agent, "failed": passed } }));
        }
        let session = opened.answer;
        let id = session["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| before_prompt(format!("{} opened a session without an id", self.setup.agent)))?
            .to_string();
        let configured = configure(&client, &id, &self.setup.agent, &session, &self.setup.wants).await;
        *self.model.lock().unwrap() = configured.model;
        // Not a reason to stop: the task runs on what the agent chose, and the user is told.
        let mut said = self.unmet.lock().unwrap();
        for unmet in configured.unmet {
            if said.0.insert(unmet.clone()) {
                said.1.push(unmet);
            }
        }
        let capabilities = crate::attachments::PromptCapabilities::of(&init);
        Ok(Live {
            _open: OpenSession::new(
                &self.setup.home,
                self.setup.target.as_ref().and_then(|t| t.device.as_deref()),
                &self.setup.agent,
            ),
            can_steer: init["agentCapabilities"]["_meta"]["nypiSteer"] == true,
            client,
            id,
            incoming,
            capabilities,
        })
    }

    /// Warn of what the settings asked of the session and the agent did not offer, once.
    fn tell_unmet(&self) {
        let unmet = std::mem::take(&mut self.unmet.lock().unwrap().1);
        for unmet in unmet {
            self.setup.inspector.alert(Alert::new(AlertLevel::Warning, self.scrubber.scrub(&unmet)));
        }
    }

    fn origin(&self) -> ApprovalOrigin {
        let task = self.setup.task.lock().unwrap().as_ref().map(|task| task.0.clone()).unwrap_or_default();
        let device = self.setup.target.as_ref().and_then(|target| target.device.clone());
        ApprovalOrigin::Acp {
            native_admitted: self.setup.native_admitted,
            agent: self.setup.agent.clone(),
            task_id: task,
            device,
        }
    }
}

/// A local failure during session setup precedes the prompt's dispatch.
fn before_prompt(message: String) -> RequestError {
    RequestError { dispatch: crate::acp::Dispatch::NotDispatched, code: None, message }
}

/// The account declined this prompt. Earlier actions can still prevent replay.
#[derive(Clone, Copy)]
pub(crate) struct Refusal {
    pub(crate) reason: nypi_node::proto::HarnessUnavailable,
    pub(crate) safe_to_replay: bool,
}

/// How one prompt ended.
enum Ended {
    /// The transport never accepted the prompt. A fresh session can safely take it.
    NotDispatched(String),
    Unavailable(Refusal),
    /// The agent did not end its turn when told to stop: the session is let go.
    Unresponsive,
    /// The agent finished its turn, or stopped at the user's request.
    Done,
    /// A tool call was cut short to take up a steer: the run goes on with it.
    Interrupted,
    /// The run is over: aborted, failed, or stopped for a refused call.
    Over,
    /// The run failed, and its session cannot take another prompt (the harness could not build
    /// what carries a turn out): the session is let go, never kept for the next run.
    Broken,
}

/// One run: its transcript, what stops it, the handle it answers to, and who follows its calls.
struct Run<'a> {
    turn: AcpTurn<'a>,
    cancel: &'a CancellationToken,
    handle: &'a AgentHandle,
    observers: Vec<Arc<dyn ToolObserver>>,
    unavailable: Option<Refusal>,
}

/// The handle says a run is under way until this is dropped, however the run ends.
struct Running<'a>(&'a AgentHandle);

impl<'a> Running<'a> {
    fn begin(handle: &'a AgentHandle) -> Running<'a> {
        handle.set_running(true);
        Running(handle)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.set_running(false);
    }
}

/// The calls open at once, as `interrupt_tool` reaches them: one token for all of them (decision
/// D129), so a second never replaces the first's. Dropped with calls open, it cancels them.
struct OpenCalls<'a> {
    handle: &'a AgentHandle,
    token: Option<CancellationToken>,
}

impl OpenCalls<'_> {
    fn end(&mut self) {
        self.handle.end_tools();
        self.token = None;
    }
}

impl Drop for OpenCalls<'_> {
    fn drop(&mut self) {
        if let Some(token) = &self.token {
            token.cancel();
        }
        self.handle.end_tools();
    }
}

/// What a prompt holds open beyond itself: the questions it put to the user and its calls through
/// the fabric. Both are withdrawn when it is stopped, and when it ends in any way.
struct Outstanding<'a> {
    questions: CancellationToken,
    fabric: Option<&'a crate::fabric::FabricSession>,
}

impl<'a> Outstanding<'a> {
    fn begin(fabric: Option<&'a crate::fabric::FabricSession>) -> Outstanding<'a> {
        if let Some(fabric) = fabric {
            fabric.begin_turn();
        }
        Outstanding { questions: CancellationToken::new(), fabric }
    }

    fn withdraw(&self) {
        self.questions.cancel();
        if let Some(fabric) = self.fabric {
            fabric.cancel_turn();
        }
    }
}

impl Drop for Outstanding<'_> {
    fn drop(&mut self) {
        self.withdraw();
    }
}

impl AcpWorker {
    /// Carry out `prompts` and anything steered or queued as a follow-up meanwhile, within
    /// `scope`, on `agent`'s transcript and handle. Returns every message the run added. Dropped
    /// half way, it leaves the handle free, its questions and fabric calls withdrawn, and the
    /// agent's session let go (decision D134).
    pub async fn run(
        &self,
        agent: &mut Agent,
        prompts: Vec<Message>,
        scope: &RunScope,
        sink: &EventSink,
    ) -> Vec<Message> {
        self.run_with_status(agent, prompts, scope, sink).await.0
    }

    /// Keep the account outcome beside the transcript. Only the pool can select another driver.
    pub(crate) async fn run_with_status(
        &self,
        agent: &mut Agent,
        prompts: Vec<Message>,
        scope: &RunScope,
        sink: &EventSink,
    ) -> (Vec<Message>, Option<Refusal>) {
        let (handle, observers) = (agent.handle(), agent.config.observers.clone());
        let running = Running::begin(&handle);
        let turn = AcpTurn { messages: &mut agent.messages, new_messages: Vec::new(), sink, turn_open: false };
        let mut run = Run { turn, cancel: &scope.cancel, handle: &handle, observers, unavailable: None };
        run.turn.emit(AgentEvent::AgentStart);
        run.turn.open_turn();
        for message in prompts {
            run.turn.append(message);
        }
        self.drive(&mut run).await;
        let new_messages = std::mem::take(&mut run.turn.new_messages);
        drop(running);
        let _ = sink.send(AgentEvent::AgentEnd { new_messages: new_messages.clone() });
        (new_messages, run.unavailable)
    }

    /// An account refusal while opening is safe to retry under the same history checks as a refused turn.
    fn open_failed(&self, run: &mut Run<'_>, error: RequestError) {
        if let Some(reason) = availability::rpc_refusal(error.code) {
            run.unavailable = Some(Refusal {
                reason,
                safe_to_replay: run.handle.steering.is_empty() && run.handle.follow_up.is_empty(),
            });
        } else {
            self.setup.inspector.alert(Alert::new(AlertLevel::Error, error.message.clone()));
        }
        finish_failed(&mut run.turn, &self.model(), &error.message);
    }

    async fn drive(&self, run: &mut Run<'_>) {
        // The prompts are the user messages the run began with. A run continued with none (a
        // retry, a resume) sends the transcript's last prompt again: the agent holds the rest.
        let mut text = prompt_text(&run.turn.new_messages);
        // The messages whose images go with the prompt (decision D141): the run's own, else the
        // transcript's last prompt, sent again.
        let mut asked: Vec<Message> =
            run.turn.new_messages.iter().filter(|message| matches!(message, Message::User(_))).cloned().collect();
        if text.trim().is_empty() {
            text = last_prompt(run.turn.messages);
            asked = run
                .turn
                .messages
                .iter()
                .rev()
                .find(|message| matches!(message, Message::User(_)))
                .cloned()
                .into_iter()
                .collect();
        }
        if let Err(error) = self.connected().await {
            self.open_failed(run, error);
            return;
        }
        self.tell_unmet();
        let mut live = self.live.lock().await;
        let mut reopened = false;
        while !text.trim().is_empty() {
            // Taken out while a prompt is under way, and put back once it has ended: a run dropped
            // half way lets the session go, rather than leave it working on what nobody follows,
            // with the rest of that prompt waiting to be read as the next one's.
            let Some(mut session) = live.take() else { break };
            let prompt = crate::attachments::acp_prompt(&text, &asked, session.capabilities);
            let ended = self.prompt(&mut session, prompt, run).await;
            if let Ended::Unavailable(refusal) = ended {
                run.unavailable = Some(refusal);
                break;
            }
            if let Ended::NotDispatched(why) = &ended {
                // Its harness ended since the last turn: once, a new session takes the prompt.
                drop(session);
                let opened = match reopened {
                    true => Err(before_prompt(why.clone())),
                    false => tokio::time::timeout(self.setup.startup_timeout, self.open()).await.unwrap_or_else(|_| {
                        Err(before_prompt(format!("{} did not start again in time", self.setup.agent)))
                    }),
                };
                reopened = true;
                match opened {
                    Ok(session) => {
                        *live = Some(session);
                        self.tell_unmet();
                        continue;
                    }
                    Err(error) => {
                        self.open_failed(run, error);
                        break;
                    }
                }
            }
            if matches!(ended, Ended::Over | Ended::Unresponsive | Ended::Broken) {
                if matches!(ended, Ended::Over) && session.client.is_alive() {
                    *live = Some(session);
                } else if matches!(ended, Ended::Broken) {
                    // The next run opens a session of its own; this one is closed where it is.
                    session.client.request_unheard("session/close", json!({ "sessionId": session.id }));
                }
                break;
            }
            *live = Some(session);
            // What was steered meanwhile goes next, then what was queued to follow.
            let mut next = run.handle.steering.drain();
            if next.is_empty() && matches!(ended, Ended::Done) {
                next = run.handle.follow_up.drain();
            }
            text = next.iter().map(message_text).collect::<Vec<_>>().join("\n\n");
            asked = next.clone();
            for message in next {
                run.turn.append(message);
            }
            if run.cancel.is_cancelled() {
                break;
            }
        }
    }

    /// Send one prompt and follow what the agent does until it answers.
    async fn prompt(&self, session: &mut Live, prompt: Value, run: &mut Run<'_>) -> Ended {
        let client = session.client.clone();
        let id = session.id.clone();
        let outstanding = Outstanding::begin(self.setup.fabric_session.as_deref());
        let params = json!({ "sessionId": id, "prompt": prompt });
        let mut answer = {
            let client = client.clone();
            AbortOnDropHandle::new(tokio::spawn(
                async move { client.request_with_code("session/prompt", params).await },
            ))
        };
        let mut tr = Translate::new(&self.model(), &self.setup.agent)
            .with_fabric(self.setup.fabric_server_name.as_deref(), self.setup.fabric_log.as_ref());
        let mut calls = OpenCalls { handle: run.handle, token: None };
        let mut asked: HashSet<String> = HashSet::new();
        let mut cancel_sent: Option<Instant> = None;
        let mut interrupted = false;
        let mut refused: Option<String> = None;
        let mut unresponsive = false;
        // A steer belongs to the current turn. Only an explicit rejection returns it to the queue.
        let mut can_steer = false;
        let mut sending = None;
        let mut steering = Vec::new();
        let mut steered = Vec::new();
        use crate::acp::{Dispatch, RequestError, TurnStop};
        // Ask the agent to stop. Nothing the stopped prompt asked or started through the fabric
        // goes on while the agent winds down.
        let stop = || {
            client.notify("session/cancel", json!({ "sessionId": id }));
            outstanding.withdraw();
            Some(Instant::now())
        };
        let result = loop {
            let tool = calls.token.clone();
            let deadline = cancel_sent.map(|at| tokio::time::Instant::from_std(at + CANCEL_GRACE));
            tokio::select! {
                biased;
                _ = run.cancel.cancelled(), if cancel_sent.is_none() => cancel_sent = stop(),
                _ = async { match &tool { Some(token) => token.cancelled().await, None => std::future::pending().await } },
                    if cancel_sent.is_none() =>
                {
                    // `interrupt_tool`: cut the call short and take up what was steered.
                    interrupted = true;
                    cancel_sent = stop();
                }
                _ = async { match deadline { Some(at) => tokio::time::sleep_until(at).await, None => std::future::pending().await } } => {
                    unresponsive = true;
                    break Err(RequestError::ended(format!("{} did not stop within {} s of being asked to", self.setup.agent, CANCEL_GRACE.as_secs())));
                }
                _ = run.handle.steering.ready(), if can_steer && sending.is_none() && cancel_sent.is_none() => {
                    steering = run.handle.steering.drain();
                    let blocks = crate::attachments::acp_prompt(&prompt_text(&steering), &steering, session.capabilities);
                    let params = json!({"sessionId": id, "prompt": blocks});
                    sending = Some(Box::pin(client.request_with_code("_nypi/steer", params)));
                }
                sent = async { sending.as_mut().expect("pending steer").await }, if sending.is_some() => {
                    sending = None;
                    match sent {
                        Err(error) if error.dispatch != Dispatch::DispatchedOutcomeUnknown => {
                            can_steer = false;
                            run.handle.steering.put_back(std::mem::take(&mut steering));
                        }
                        _ => steered.append(&mut steering),
                    }
                }
                done = &mut answer => {
                    break done.unwrap_or_else(|error| Err(RequestError::ended(format!("the prompt was lost: {error}"))));
                }
                incoming = session.incoming.recv() => {
                    let Some(incoming) = incoming else {
                        // Closed only after every request on it was answered: with why it ended, or
                        // with the agent's last word when it answered first.
                        break (&mut answer).await.unwrap_or_else(|error| Err(RequestError::ended(format!("the prompt was lost: {error}"))));
                    };
                    match incoming {
                        Incoming::Notification { method, params } if method == "session/update" => {
                            if session.can_steer && params["update"]["sessionUpdate"] == "_nypi_turn_started" {
                                can_steer = true;
                            }
                            let why = self.update(&mut tr, &params["update"], run, &mut calls, &asked).await;
                            if why.is_some() && refused.is_none() {
                                refused = why;
                                cancel_sent = stop();
                            }
                        }
                        Incoming::Notification { .. } => {}
                        Incoming::Request { id: request, method, params } if method == "session/request_permission" => {
                            if let Some(call) = params["toolCall"]["toolCallId"].as_str() {
                                asked.insert(call.to_string());
                            }
                            self.ask(&client, request, params, outstanding.questions.clone());
                        }
                        Incoming::Request { id: request, method, .. } => refuse_method(&client, request, &method),
                    }
                }
            }
        };
        if let Some(sent) = sending {
            // A racing turn completion can precede the steer response. Never replay uncertain input.
            match tokio::time::timeout(CANCEL_GRACE, sent).await {
                Ok(Err(error)) if error.dispatch != Dispatch::DispatchedOutcomeUnknown => {
                    run.handle.steering.put_back(steering)
                }
                _ => steered.append(&mut steering),
            }
        }
        // What was sent before the answer and not read yet. A call the guard refuses counts here
        // as it does during the prompt (decision D134).
        while let Ok(incoming) = session.incoming.try_recv() {
            match incoming {
                Incoming::Notification { method, params } if method == "session/update" => {
                    let why = self.update(&mut tr, &params["update"], run, &mut calls, &asked).await;
                    refused = refused.or(why);
                }
                Incoming::Notification { .. } => {}
                // The prompt it belongs to is over: nobody is asked.
                Incoming::Request { id: request, method, .. } if method == "session/request_permission" => {
                    client.respond(request, json!({ "outcome": { "outcome": "cancelled" } }));
                }
                Incoming::Request { id: request, method, .. } => refuse_method(&client, request, &method),
            }
        }
        // The turn is over: nothing it asked, or started through the fabric, goes on.
        drop(outstanding);
        // Calls the prompt ended without finishing are recorded as aborted, so every call has its
        // result, and the observers see each one end, as they saw it start.
        while let Some((id, tool)) = tr.take_open() {
            self.finish_call(&mut tr, run, &mut calls, &id, tool, ToolOutput::error("Operation aborted")).await;
        }
        drop(calls);
        // Keep accepted steering outside tool spans, before the assistant's terminal reply.
        let had_steering = !steered.is_empty();
        for message in steered {
            run.turn.append(message);
        }
        let aborted = run.cancel.is_cancelled();
        let turn = &mut run.turn;
        let over = if unresponsive { Ended::Unresponsive } else { Ended::Over };
        let usage = result.as_ref().map(|answer| usage_of(&answer["usage"])).unwrap_or_default();
        // However the agent went on to end, what it ran is what the user is told.
        if let Some(why) = refused {
            let message = format!("{} ran a call NyPi never allows ({why}); the task was stopped", self.setup.agent);
            self.setup.inspector.alert(Alert::new(AlertLevel::Error, message.clone()));
            tr.close(turn, StopReason::Error, Some(message), usage);
            return over;
        }
        if !aborted && cancel_sent.is_none() {
            let reason = match &result {
                Ok(answer) => tr.refusal(answer),
                Err(error) => availability::rpc_refusal(error.code),
            };
            if let Some(reason) = reason {
                let safe = asked.is_empty()
                    && run.handle.steering.is_empty()
                    && run.handle.follow_up.is_empty()
                    && !had_steering
                    && !self
                        .setup
                        .fabric_session
                        .as_ref()
                        .is_some_and(|fabric| fabric.dispatched.load(std::sync::atomic::Ordering::SeqCst))
                    && !turn.new_messages.iter().any(|m| matches!(m, Message::ToolResult(_)));
                tr.close(turn, StopReason::Error, Some(reason.to_string()), usage);
                return Ended::Unavailable(Refusal { reason, safe_to_replay: safe });
            }
        }
        match result {
            // Silence after dispatch says nothing about effects on the device.
            Err(error) if error.dispatch == Dispatch::NotDispatched && !aborted => {
                Ended::NotDispatched(self.scrubber.scrub(&error.message))
            }
            // Stopped by the user is how it ended, even when the agent was slow to stop.
            Err(_) if aborted => {
                tr.close(turn, StopReason::Aborted, None, usage);
                over
            }
            Err(error) => {
                let error = match error.dispatch {
                    Dispatch::DispatchedOutcomeUnknown => {
                        format!("Prompt outcome unknown after dispatch: {}", error.message)
                    }
                    _ => error.message,
                };
                let error = self.scrubber.scrub(&error);
                tr.close(turn, StopReason::Error, Some(error), usage);
                over
            }
            Ok(_) if interrupted && !aborted => {
                tr.close(turn, StopReason::Aborted, None, usage);
                Ended::Interrupted
            }
            Ok(answer) => {
                // Read after `refusal` above, so an account notice keeps its own meaning.
                let broken = match TurnStop::read(&answer) {
                    TurnStop::EndTurn if !aborted => tr.executor_failure(),
                    _ => None,
                };
                if let Some(banner) = broken {
                    let error = self.scrubber.scrub(&format!("{} {banner}", self.setup.agent));
                    tr.close(turn, StopReason::Error, Some(error), usage);
                    return Ended::Broken;
                }
                let (reason, error) = match TurnStop::read(&answer) {
                    _ if aborted => (StopReason::Aborted, None),
                    TurnStop::Cancelled => (StopReason::Aborted, None),
                    TurnStop::EndTurn => (StopReason::Stop, None),
                    TurnStop::MaxTokens => (StopReason::Length, None),
                    TurnStop::MaxTurnRequests => (
                        StopReason::Error,
                        Some("The harness reached its turn request limit (max_turn_requests)".into()),
                    ),
                    TurnStop::Other(raw) => {
                        (StopReason::Error, Some(self.scrubber.scrub(&format!("ACP turn stopped: {raw}"))))
                    }
                };
                tr.close(turn, reason, error, usage);
                if reason == StopReason::Stop { Ended::Done } else { over }
            }
        }
    }

    /// Put one `session/request_permission` to the Inspector, answering when it decides; a
    /// prompt that ends first cancels the question.
    fn ask(&self, client: &Arc<AcpClient>, request: Value, params: Value, questions: CancellationToken) {
        let call = &params["toolCall"];
        // The hub inspects its own Fabric calls at dispatch.
        if self.is_fabric(&tool_name(call), &arguments_of(call)) {
            client.respond(request, permission_answer(&params["options"], Some(true)));
            return;
        }
        let req = permission_request(
            call,
            &self.setup.agent,
            self.origin(),
            &self.setup.launch.cwd,
            self.setup.target.clone(),
            &self.scrubber,
        );
        let (inspector, client) = (self.setup.inspector.clone(), client.clone());
        tokio::spawn(async move {
            let decision = tokio::select! {
                decision = inspector.approve_external(req) => Some(decision),
                _ = questions.cancelled() => None,
            };
            let allowed = decision.map(|decision| matches!(decision, ExternalDecision::Approve));
            client.respond(request, permission_answer(&params["options"], allowed));
        });
    }

    /// Whether a call the agent names `name`, with `input`, is of this session's Fabric server.
    fn is_fabric(&self, name: &str, input: &Value) -> bool {
        self.setup
            .fabric_server_name
            .as_deref()
            .is_some_and(|server| crate::fabric::fabric_call(name, input, server).is_some())
    }

    /// Follow one `session/update`. Returns why the run must stop, when a call the guard
    /// refuses ran without asking.
    async fn update(
        &self,
        tr: &mut Translate,
        update: &Value,
        run: &mut Run<'_>,
        calls: &mut OpenCalls<'_>,
        asked: &HashSet<String>,
    ) -> Option<String> {
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_thought_chunk" => tr.delta(&mut run.turn, true, &chunk_text(&update["content"])),
            "agent_message_chunk" => tr.delta(&mut run.turn, false, &chunk_text(&update["content"])),
            "tool_call" | "tool_call_update" => {
                let id = update["toolCallId"].as_str()?;
                if tr.tools.contains_key(id) {
                    tr.refresh_tool(id, update, &self.scrubber);
                } else {
                    let call = tr.start_tool(&mut run.turn, id, update, &self.scrubber);
                    calls.token = Some(run.handle.begin_tools(run.cancel));
                    for observer in &run.observers {
                        observer.started(&call, &call.arguments).await;
                    }
                }
                let status = update["status"].as_str().unwrap_or_default();
                if matches!(status, "completed" | "failed") {
                    let (tool, output) = tr.end_tool(id, update, status == "failed", &self.scrubber)?;
                    // A call that failed was carried out too, as far as it went.
                    let refused = if asked.contains(id) || self.is_fabric(&tool.name, &tool.arguments) {
                        None
                    } else {
                        let target = self.setup.target.as_ref();
                        self.setup.inspector.refused_unasked_at(target, &tool.kind, &tool.arguments, &tool.locations)
                    };
                    self.finish_call(tr, run, calls, id, tool, output).await;
                    return refused;
                } else if let Some(partial) = output_text(update).filter(|text| !text.is_empty()) {
                    tr.progress(&run.turn, id, &self.scrubber.scrub(&partial));
                }
            }
            // Other updates (a plan, the commands it offers, usage, a title) change nothing here.
            _ => {}
        }
        None
    }

    /// End one call: its result goes through the run's observers (the Inspector's scrubbing, the
    /// ledger, the `[tN]` reference) as every call's does, then into the transcript.
    async fn finish_call(
        &self,
        tr: &mut Translate,
        run: &mut Run<'_>,
        calls: &mut OpenCalls<'_>,
        id: &str,
        tool: ToolRun,
        mut output: ToolOutput,
    ) {
        let call = ToolCall {
            id: id.to_string(),
            name: tool.name.clone(),
            arguments: tool.arguments.clone(),
            arguments_error: None,
        };
        for observer in &run.observers {
            output = observer.finished(&call, &tool.arguments, output).await;
        }
        tr.finish_tool(&mut run.turn, id, tool, output);
        if tr.tools.is_empty() {
            calls.end();
        }
    }
}

fn refuse_method(client: &AcpClient, request: Value, method: &str) {
    client.respond_error(request, -32601, &format!("NyPi does not offer {method}"));
}

/// The text of the user messages a run was given.
fn prompt_text(messages: &[Message]) -> String {
    messages
        .iter()
        .filter(|message| matches!(message, Message::User(_)))
        .map(message_text)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The text of the transcript's last user message.
fn last_prompt(messages: &[Message]) -> String {
    messages.iter().rev().find(|message| matches!(message, Message::User(_))).map(message_text).unwrap_or_default()
}

fn message_text(message: &Message) -> String {
    match message {
        Message::User(user) => nypi_ai::text_of(&user.content),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use nypi_ai::AssistantMessage;

    use super::*;

    #[test]
    fn a_continued_run_sends_the_last_prompt_again() {
        let messages = vec![
            Message::user_text("Fix the importer."),
            Message::Assistant(AssistantMessage::empty("acp", "agy", "m")),
            Message::user_text("And add a test."),
            Message::Assistant(AssistantMessage::empty("acp", "agy", "m")),
        ];
        assert_eq!(last_prompt(&messages), "And add a test.");
        assert_eq!(last_prompt(&[]), "");
    }
}
