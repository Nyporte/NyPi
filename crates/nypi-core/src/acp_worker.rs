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
//!   first, then the approval reviewer, then the user, with the same timeout as NyPi's own calls.
//!   An approval is always for this call only, never "always".
//! - What it reports: a call the guard would refuse that ran without asking stops the task.
//!
//! Only the protocol's standard fields are relied on (a tool call's `kind`, `title`, `content`,
//! `locations`, `rawInput`, `rawOutput`, and the `stopReason` and `usage` of a prompt), so a new
//! version of an agent works as long as it speaks ACP. What starts it is settings.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nypi_agent::{Agent, AgentEvent, AgentHandle, EventSink, RunScope, ToolObserver, ToolOutput};
use nypi_ai::{AssistantMessage, ContentBlock, Message, StopReason, StreamEvent, ToolCall, ToolResultMessage};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::acp::{AcpClient, AcpConnector, AcpLaunch, Incoming};
use crate::config::AcpAgentSettings;
use crate::guardian::{ApprovalOrigin, ExternalApprovalRequest};
use crate::inspector::{Alert, AlertLevel, ExternalDecision, Inspector};
use crate::ledger::TaskId;

/// The protocol version spoken.
pub const PROTOCOL_VERSION: u64 = 1;
/// How long an agent may take to end a prompt after it was asked to cancel it.
const CANCEL_GRACE: Duration = Duration::from_secs(10);
/// Flags that approve everything without asking: never passed, whatever the settings say.
const NEVER_FLAGS: [&str; 5] = [
    "--dangerously-skip-permissions",
    "--dangerously-bypass-approvals-and-sandbox",
    "--yolo",
    "--auto-approve",
    "--allow-all",
];

/// The command that starts the agent named `agent`, inside NyPi's sandbox when there is one.
pub struct LaunchInputs<'a> {
    pub agent: &'a str,
    pub settings: &'a AcpAgentSettings,
    pub sandbox: &'a crate::sandbox::Sandbox,
    pub cwd: PathBuf,
    pub task: Option<&'a TaskId>,
    /// NyPi's own provider keys (`ANTHROPIC_API_KEY`, ...), never passed whatever `passEnv` says.
    pub own_keys: &'a HashSet<String>,
}

pub fn launch(inputs: LaunchInputs<'_>) -> Result<AcpLaunch, String> {
    let settings = inputs.settings;
    let binary = resolve_binary(&settings.binary)
        .ok_or_else(|| format!("the {} agent's program ({:?}) was not found", inputs.agent, settings.binary))?;
    let mut args: Vec<String> = settings.args.clone();
    // An agent's own sandbox cannot apply inside NyPi's (a nested `sandbox-exec` is refused):
    // there NyPi's is the one, and the agent's flag only where NyPi has none.
    if settings.sandbox
        && !inputs.sandbox.is_active()
        && let Some(flag) = &settings.sandbox_flag
    {
        args.push(flag.clone());
    }
    if let (Some(agent), Some(flag)) = (&settings.agent, &settings.agent_flag) {
        args.push(flag.clone());
        args.push(agent.clone());
    }
    args.extend(settings.extra_args.iter().filter(|arg| !never_flag(arg)).cloned());
    let command = inputs.sandbox.command(&binary);
    let mut launch = AcpLaunch {
        program: command.get_program().to_os_string(),
        args: command.get_args().map(|arg| arg.to_os_string()).collect(),
        env: Vec::new(),
        env_clear: Vec::new(),
        cwd: inputs.cwd,
    };
    launch.args.extend(args.into_iter().map(Into::into));
    for (name, value) in command.get_envs() {
        let name = name.to_string_lossy().to_string();
        match value {
            Some(value) => launch.env.push((name, value.to_string_lossy().to_string())),
            None => launch.env_clear.push(name),
        }
    }
    for name in &settings.pass_env {
        if inputs.own_keys.contains(name) {
            continue;
        }
        if let Ok(value) = std::env::var(name) {
            launch.env_clear.retain(|cleared| cleared != name);
            launch.env.push((name.clone(), value));
        }
    }
    for name in inputs.own_keys {
        launch.env_clear.push(name.clone());
    }
    // Its children are the task's: the hub refuses them its sockets as it refuses NyPi's own.
    if let Some(task) = inputs.task {
        launch.env.push((crate::ledger::PARENT_TASK_ENV.to_string(), task.0.clone()));
    }
    Ok(launch)
}

fn never_flag(arg: &str) -> bool {
    NEVER_FLAGS.iter().any(|flag| arg == *flag || arg.starts_with(&format!("{flag}=")))
}

/// The program a setting names: a path as it is, else a name found on `PATH`.
pub fn resolve_binary(binary: &str) -> Option<PathBuf> {
    let binary = binary.trim();
    if binary.is_empty() {
        return None;
    }
    let given = crate::config::expand_home(binary);
    if given.components().count() > 1 {
        return given.is_file().then_some(given);
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join(binary))
        .find(|candidate| candidate.is_file())
}

/// What a runtime needs to run its turns in an ACP agent.
pub struct AcpWorkerSetup {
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
}

/// An agent session that lives as long as the runtime, so a task sent back goes on where it
/// stopped.
struct Live {
    client: Arc<AcpClient>,
    id: String,
    incoming: mpsc::UnboundedReceiver<Incoming>,
}

pub struct AcpWorker {
    setup: AcpWorkerSetup,
    live: tokio::sync::Mutex<Option<Live>>,
    /// The model the agent named for its session, for the board and the session file.
    model: Mutex<String>,
    scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
}

impl AcpWorker {
    pub fn new(setup: AcpWorkerSetup) -> AcpWorker {
        let scrubber = crate::shared::live_scrubber(&setup.home);
        let model = Mutex::new(setup.agent.clone());
        AcpWorker { setup, live: tokio::sync::Mutex::new(None), model, scrubber }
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
    /// timeout. The error says why, for the user and for a fallback to NyPi's own worker.
    pub async fn connect(&self) -> Result<(), String> {
        let mut live = self.live.lock().await;
        if live.as_ref().is_some_and(|live| live.client.is_alive()) {
            return Ok(());
        }
        *live = None;
        let opened = tokio::time::timeout(self.setup.startup_timeout, self.open()).await.unwrap_or_else(|_| {
            Err(format!("{} did not start within {} s", self.setup.agent, self.setup.startup_timeout.as_secs()))
        })?;
        *live = Some(opened);
        Ok(())
    }

    async fn open(&self) -> Result<Live, String> {
        let connection = (self.setup.connector)(self.setup.launch.clone()).await?;
        // The servers the setup names, and the ones the connection brought (the task's Fabric
        // server, served by the agent's node).
        let mut mcp_servers = self.setup.mcp_servers.clone();
        mcp_servers.extend(connection.mcp_servers.iter().cloned());
        let (client, incoming) = AcpClient::start(connection);
        let client = Arc::new(client);
        let init = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    // NyPi offers no file system or terminal of its own: the agent uses its
                    // own tools, inside NyPi's sandbox.
                    "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                    "clientInfo": { "name": "nypi", "version": env!("CARGO_PKG_VERSION") },
                }),
            )
            .await
            .map_err(|error| format!("{} did not start its protocol: {error}", self.setup.agent))?;
        let version = init["protocolVersion"].as_u64().unwrap_or(0);
        if version != PROTOCOL_VERSION {
            return Err(format!(
                "{} speaks ACP version {version}; NyPi speaks version {PROTOCOL_VERSION}",
                self.setup.agent
            ));
        }
        let session = client
            .request(
                "session/new",
                json!({ "cwd": self.setup.launch.cwd.display().to_string(), "mcpServers": mcp_servers }),
            )
            .await
            .map_err(|error| format!("{} could not open a session: {error}", self.setup.agent))?;
        let id = session["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| format!("{} opened a session without an id", self.setup.agent))?
            .to_string();
        let model = session["models"]["currentModelId"]
            .as_str()
            .or_else(|| {
                session["configOptions"].as_array().and_then(|options| {
                    options
                        .iter()
                        .find(|option| option["category"] == "model")
                        .and_then(|option| option["currentValue"].as_str())
                })
            })
            .map(str::to_string)
            .unwrap_or_else(|| self.setup.agent.clone());
        *self.model.lock().unwrap() = model;
        Ok(Live { client, id, incoming })
    }

    fn origin(&self) -> ApprovalOrigin {
        let task = self.setup.task.lock().unwrap().as_ref().map(|task| task.0.clone()).unwrap_or_default();
        let device = self.setup.target.as_ref().and_then(|target| target.device.clone());
        ApprovalOrigin::Acp { agent: self.setup.agent.clone(), task_id: task, device }
    }
}

/// How one prompt ended.
enum Ended {
    /// The connection was gone before anything came back on it (the harness had ended between
    /// turns): the prompt may be sent again on a new session (decision D111). Carries why, scrubbed.
    Lost(String),
    /// The agent did not end its turn when told to stop: the session is let go.
    Unresponsive,
    /// The agent finished its turn, or stopped at the user's request.
    Done,
    /// A tool call was cut short to take up a steer: the run goes on with it.
    Interrupted,
    /// The run is over: aborted, failed, or stopped for a refused call.
    Over,
}

/// One run of the agent, as the runtime's events and transcript see it.
struct AcpTurn<'a> {
    messages: &'a mut Vec<Message>,
    new_messages: Vec<Message>,
    cancel: &'a CancellationToken,
    sink: &'a EventSink,
    handle: &'a AgentHandle,
    observers: Vec<Arc<dyn ToolObserver>>,
    /// A turn was opened (`TurnStart`) and not closed yet: one owner of every turn's bounds.
    turn_open: bool,
}

impl AcpTurn<'_> {
    fn emit(&self, event: AgentEvent) {
        let _ = self.sink.send(event);
    }

    /// Open a turn unless one is open.
    fn open_turn(&mut self) {
        if !self.turn_open {
            self.emit(AgentEvent::TurnStart);
            self.turn_open = true;
        }
    }

    /// Close the open turn with `message` and its results.
    fn end_turn(&mut self, message: AssistantMessage, tool_results: Vec<ToolResultMessage>) {
        self.emit(AgentEvent::TurnEnd { message, tool_results });
        self.turn_open = false;
    }

    /// Add a message to the transcript and the run, as the loop's own messages are added.
    fn append(&mut self, message: Message) {
        self.emit(AgentEvent::MessageStart { message: message.clone() });
        self.emit(AgentEvent::MessageEnd { message: message.clone() });
        self.messages.push(message.clone());
        self.new_messages.push(message);
    }

    /// Add a message that was already shown streaming (its start and updates were emitted).
    fn finish(&mut self, message: Message) {
        self.emit(AgentEvent::MessageEnd { message: message.clone() });
        self.messages.push(message.clone());
        self.new_messages.push(message);
    }
}

impl AcpWorker {
    /// Carry out `prompts` and anything steered or queued as a follow-up meanwhile, within
    /// `scope`, on `agent`'s transcript and handle. Returns every message the run added.
    pub async fn run(
        &self,
        agent: &mut Agent,
        prompts: Vec<Message>,
        scope: &RunScope,
        sink: &EventSink,
    ) -> Vec<Message> {
        let (handle, observers) = (agent.handle(), agent.config.observers.clone());
        handle.set_running(true);
        let mut turn = AcpTurn {
            messages: &mut agent.messages,
            new_messages: Vec::new(),
            cancel: &scope.cancel,
            sink,
            handle: &handle,
            observers,
            turn_open: false,
        };
        turn.emit(AgentEvent::AgentStart);
        turn.open_turn();
        for message in prompts {
            turn.append(message);
        }
        self.drive(&mut turn).await;
        let new_messages = std::mem::take(&mut turn.new_messages);
        handle.set_running(false);
        let _ = sink.send(AgentEvent::AgentEnd { new_messages: new_messages.clone() });
        new_messages
    }

    async fn drive(&self, turn: &mut AcpTurn<'_>) {
        // The prompts are the user messages the run began with. A run continued with none (a
        // retry, a resume) sends the transcript's last prompt again: the agent holds the rest.
        let mut text = prompt_text(&turn.new_messages);
        if text.trim().is_empty() {
            text = last_prompt(turn.messages);
        }
        if let Err(error) = self.connect().await {
            self.setup.inspector.alert(Alert::new(AlertLevel::Error, error.clone()));
            finish_failed(turn, &self.model(), &error);
            return;
        }
        let mut live = self.live.lock().await;
        let mut reopened = false;
        loop {
            if text.trim().is_empty() {
                break;
            }
            let Some(session) = live.as_mut() else { break };
            let ended = self.prompt(session, &text, turn).await;
            if let Ended::Lost(why) = &ended {
                // Its harness ended since the last turn: once, a new session takes the prompt.
                *live = None;
                let opened = match reopened {
                    true => Err(why.clone()),
                    false => tokio::time::timeout(self.setup.startup_timeout, self.open())
                        .await
                        .unwrap_or_else(|_| Err(format!("{} did not start again in time", self.setup.agent))),
                };
                reopened = true;
                match opened {
                    Ok(session) => {
                        *live = Some(session);
                        continue;
                    }
                    Err(error) => {
                        finish_failed(turn, &self.model(), &error);
                        break;
                    }
                }
            }
            if matches!(ended, Ended::Over | Ended::Unresponsive) {
                if matches!(ended, Ended::Unresponsive) || live.as_ref().is_some_and(|live| !live.client.is_alive()) {
                    *live = None;
                }
                break;
            }
            // What was steered meanwhile goes next, then what was queued to follow.
            let mut next = turn.handle.steering.drain();
            if next.is_empty() && matches!(ended, Ended::Done) {
                next = turn.handle.follow_up.drain();
            }
            text = next.iter().map(message_text).collect::<Vec<_>>().join("\n\n");
            for message in next {
                turn.append(message);
            }
            if turn.cancel.is_cancelled() {
                break;
            }
        }
    }

    /// Send one prompt and follow what the agent does until it answers.
    async fn prompt(&self, session: &mut Live, text: &str, turn: &mut AcpTurn<'_>) -> Ended {
        let client = session.client.clone();
        let id = session.id.clone();
        let params = json!({ "sessionId": id, "prompt": [{ "type": "text", "text": text }] });
        let answer = {
            let client = client.clone();
            tokio::spawn(async move { client.request("session/prompt", params).await })
        };
        tokio::pin!(answer);
        if let Some(fabric) = &self.setup.fabric_session {
            fabric.begin_turn();
        }
        let cancel_fabric = || {
            if let Some(fabric) = &self.setup.fabric_session {
                fabric.cancel_turn();
            }
        };
        let mut tr = Translate::new(&self.model(), &self.setup.agent)
            .with_fabric(self.setup.fabric_server_name.as_deref(), self.setup.fabric_log.as_ref());
        let questions = CancellationToken::new();
        let asked: Arc<Mutex<HashSet<String>>> = Arc::default();
        let mut cancel_sent: Option<Instant> = None;
        let mut interrupted = false;
        let mut refused: Option<String> = None;
        let mut unresponsive = false;
        // Whether anything came back on the connection, and whether it was found gone.
        let (mut heard, mut lost) = (false, false);
        let result = loop {
            let tool = tr.tool_token.clone();
            let deadline = cancel_sent.map(|at| tokio::time::Instant::from_std(at + CANCEL_GRACE));
            tokio::select! {
                biased;
                _ = turn.cancel.cancelled(), if cancel_sent.is_none() => {
                    client.notify("session/cancel", json!({ "sessionId": id }));
                    cancel_fabric();
                    questions.cancel();
                    cancel_sent = Some(Instant::now());
                }
                _ = async { match &tool { Some(token) => token.cancelled().await, None => std::future::pending().await } },
                    if cancel_sent.is_none() =>
                {
                    // `interrupt_tool`: cut the call short and take up what was steered.
                    client.notify("session/cancel", json!({ "sessionId": id }));
                    cancel_fabric();
                    questions.cancel();
                    interrupted = true;
                    cancel_sent = Some(Instant::now());
                }
                _ = async { match deadline { Some(at) => tokio::time::sleep_until(at).await, None => std::future::pending().await } } => {
                    unresponsive = true;
                    break Err(format!("{} did not stop within {} s of being asked to", self.setup.agent, CANCEL_GRACE.as_secs()));
                }
                done = &mut answer => {
                    let task_lost = done.is_err();
                    let done = done.unwrap_or_else(|error| Err(format!("the prompt was lost: {error}")));
                    // An error from a live agent (sign-in, quota, bad params) is its answer, not a
                    // lost connection: sending it again on a new session would not change it.
                    lost = task_lost || (done.is_err() && !client.is_alive());
                    break done;
                }
                incoming = session.incoming.recv() => match incoming {
                    None => {
                        lost = true;
                        break Err(format!("{} stopped", self.setup.agent));
                    }
                    Some(_) if { heard = true; false } => {}
                    Some(Incoming::Notification { method, params }) if method == "session/update" => {
                        if let Some(why) = self.update(&mut tr, &params["update"], turn, &asked).await
                            && refused.is_none()
                        {
                            refused = Some(why);
                            client.notify("session/cancel", json!({ "sessionId": id }));
                            // Nothing the stopped run started through the fabric may go on
                            // while the agent winds down.
                            cancel_fabric();
                            questions.cancel();
                            cancel_sent = Some(Instant::now());
                        }
                    }
                    Some(Incoming::Notification { .. }) => {}
                    Some(Incoming::Request { id: request, method, params }) if method == "session/request_permission" => {
                        if let Some(call) = params["toolCall"]["toolCallId"].as_str() {
                            asked.lock().unwrap().insert(call.to_string());
                        }
                        self.ask(&client, request, params, questions.clone());
                    }
                    Some(Incoming::Request { id: request, method, .. }) => {
                        client.respond_error(request, -32601, &format!("NyPi does not offer {method}"));
                    }
                }
            }
        };
        // Late updates that were sent before the answer.
        while let Ok(incoming) = session.incoming.try_recv() {
            if let Incoming::Notification { method, params } = incoming
                && method == "session/update"
            {
                let _ = self.update(&mut tr, &params["update"], turn, &asked).await;
            }
        }
        questions.cancel();
        // The turn is over: nothing it started through the fabric goes on.
        cancel_fabric();
        tr.abort_open_tools(turn).await;
        let aborted = turn.cancel.is_cancelled();
        // Gone before a word came back: nothing of this prompt happened, and it may go again.
        if let Err(error) = &result
            && lost
            && !heard
            && !aborted
            && tr.is_untouched()
        {
            return Ended::Lost(self.scrubber.scrub(error));
        }
        match result {
            // Stopped by the user is how it ended, even when the agent was slow to stop.
            Err(_) if aborted => {
                tr.close(turn, StopReason::Aborted, None, nypi_ai::Usage::default());
                if unresponsive { Ended::Unresponsive } else { Ended::Over }
            }
            Err(error) => {
                let error = self.scrubber.scrub(&error);
                tr.close(turn, StopReason::Error, Some(error), nypi_ai::Usage::default());
                if unresponsive { Ended::Unresponsive } else { Ended::Over }
            }
            Ok(answer) => {
                let usage = usage_of(&answer["usage"]);
                let stop = answer["stopReason"].as_str().unwrap_or("end_turn");
                if let Some(why) = refused {
                    let message =
                        format!("{} ran a call NyPi never allows ({why}); the task was stopped", self.setup.agent);
                    self.setup.inspector.alert(Alert::new(AlertLevel::Error, message.clone()));
                    tr.close(turn, StopReason::Error, Some(message), usage);
                    return Ended::Over;
                }
                if interrupted && !aborted {
                    tr.close(turn, StopReason::Aborted, None, usage);
                    return Ended::Interrupted;
                }
                let reason = match stop {
                    _ if aborted => StopReason::Aborted,
                    "cancelled" => StopReason::Aborted,
                    "max_tokens" | "max_turn_requests" => StopReason::Length,
                    _ => StopReason::Stop,
                };
                tr.close(turn, reason, None, usage);
                if reason == StopReason::Aborted { Ended::Over } else { Ended::Done }
            }
        }
    }

    /// Put one `session/request_permission` to the Inspector, answering when it decides; a
    /// prompt that ends first cancels the question.
    fn ask(&self, client: &Arc<AcpClient>, request: Value, params: Value, questions: CancellationToken) {
        let call = &params["toolCall"];
        let options = params["options"].as_array().cloned().unwrap_or_default();
        let pick = |kind: &str| {
            options
                .iter()
                .find(|option| option["kind"] == kind)
                .and_then(|option| option["optionId"].as_str())
                .map(str::to_string)
        };
        // Only ever this call: an "always" answer would let later calls past NyPi's gate.
        let (allow, reject) = (pick("allow_once"), pick("reject_once"));
        let kind = call["kind"].as_str().map(str::to_string);
        let arguments = arguments_of(call);
        let locations = locations_of(call);
        let tool = tool_name(call);
        // A tool of this session's own Fabric server: the hub's Fabric gate judges the call when
        // it arrives (guard, reviewer, user), so asking here too would ask the user twice. Only
        // the session's unguessable server name counts; any other name is judged as usual.
        if let (Some(server), Some(allow)) = (self.setup.fabric_server_name.as_deref(), allow.as_ref())
            && crate::fabric::fabric_tool(&tool, server).is_some()
        {
            client.respond(request, json!({ "outcome": { "outcome": "selected", "optionId": allow } }));
            return;
        }
        let summary = self.scrubber.scrub(&summary_of(call, &tool, &arguments));
        let what = kind.clone().unwrap_or_else(|| "tool".into());
        let req = ExternalApprovalRequest {
            origin: self.origin(),
            call_id: call["toolCallId"].as_str().unwrap_or_default().to_string(),
            tool,
            kind,
            summary,
            arguments,
            locations,
            policy_reason: format!("{} asks before this {what} action", self.setup.agent),
            cwd: self.setup.launch.cwd.clone(),
            target: self.setup.target.clone(),
        };
        let (inspector, client) = (self.setup.inspector.clone(), client.clone());
        tokio::spawn(async move {
            let decision = tokio::select! {
                decision = inspector.approve_external(req) => Some(decision),
                _ = questions.cancelled() => None,
            };
            let outcome = match (decision, allow, reject) {
                (Some(ExternalDecision::Approve), Some(allow), _) => {
                    json!({ "outcome": "selected", "optionId": allow })
                }
                (Some(ExternalDecision::Deny(_)), _, Some(reject)) => {
                    json!({ "outcome": "selected", "optionId": reject })
                }
                // No answer, or no option that says just that: the question is withdrawn.
                _ => json!({ "outcome": "cancelled" }),
            };
            client.respond(request, json!({ "outcome": outcome }));
        });
    }

    /// Whether a tool the agent names is one of this session's Fabric server's.
    fn is_fabric(&self, name: &str) -> bool {
        self.setup
            .fabric_server_name
            .as_deref()
            .is_some_and(|server| crate::fabric::fabric_tool(name, server).is_some())
    }

    /// Follow one `session/update`. Returns why the run must stop, when a call the guard
    /// refuses ran without asking.
    async fn update(
        &self,
        tr: &mut Translate,
        update: &Value,
        turn: &mut AcpTurn<'_>,
        asked: &Arc<Mutex<HashSet<String>>>,
    ) -> Option<String> {
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "agent_thought_chunk" => tr.delta(turn, true, &chunk_text(&update["content"])),
            "agent_message_chunk" => tr.delta(turn, false, &chunk_text(&update["content"])),
            "tool_call" | "tool_call_update" => {
                let id = update["toolCallId"].as_str().map(str::to_string)?;
                if !tr.tools.contains_key(&id) {
                    tr.start_tool(turn, &id, update, &self.scrubber).await;
                } else {
                    tr.refresh_tool(&id, update);
                }
                let status = update["status"].as_str().unwrap_or_default();
                if matches!(status, "completed" | "failed") {
                    let ran = tr.tools.get(&id).map(|tool| {
                        (tool.kind.clone(), tool.arguments.clone(), tool.locations.clone(), tool.name.clone())
                    });
                    tr.end_tool(turn, &id, update, status == "failed", &self.scrubber).await;
                    let fabric = ran.as_ref().is_some_and(|(_, _, _, name)| self.is_fabric(name));
                    if !asked.lock().unwrap().contains(&id)
                        && status == "completed"
                        && !fabric
                        && let Some((kind, arguments, locations, _)) = ran
                    {
                        let target = self.setup.target.as_ref();
                        return self.setup.inspector.refused_unasked_at(target, &kind, &arguments, &locations);
                    }
                } else if let Some(partial) = output_text(update).filter(|text| !text.is_empty()) {
                    tr.progress(turn, &id, &self.scrubber.scrub(&partial));
                }
            }
            // Other updates (a plan, the commands it offers, usage, a title) change nothing here.
            _ => {}
        }
        None
    }
}

/// A tool call the agent is carrying out.
struct ToolRun {
    name: String,
    kind: String,
    title: String,
    arguments: Value,
    locations: Vec<String>,
    started: Instant,
}

/// Turns the agent's updates into the shape of a NyPi run: an assistant message per step, its
/// tool call's events, and its result.
struct Translate {
    model: String,
    agent: String,
    /// The assistant message being written, shown streaming.
    open: Option<AssistantMessage>,
    last: Option<AssistantMessage>,
    tools: HashMap<String, ToolRun>,
    /// The results of the calls of the turn under way: the turn ends, with all of them, when
    /// the last call open at once has ended (an agent may run calls side by side).
    results: Vec<ToolResultMessage>,
    /// Cancelled by `interrupt_tool` while calls run: one for every call open at once.
    tool_token: Option<CancellationToken>,
    /// The session's Fabric server name and the calls the hub carried out through it.
    fabric: Option<(String, crate::fabric::FabricCallLog)>,
}

impl Translate {
    fn new(model: &str, agent: &str) -> Translate {
        Translate {
            model: model.to_string(),
            agent: agent.to_string(),
            open: None,
            last: None,
            tools: HashMap::new(),
            results: Vec::new(),
            tool_token: None,
            fabric: None,
        }
    }

    /// Nothing of the prompt was shown yet.
    fn is_untouched(&self) -> bool {
        self.open.is_none() && self.last.is_none() && self.tools.is_empty()
    }

    fn with_fabric(mut self, server: Option<&str>, log: Option<&crate::fabric::FabricCallLog>) -> Translate {
        if let (Some(server), Some(log)) = (server, log) {
            self.fabric = Some((server.to_string(), log.clone()));
        }
        self
    }

    fn open(&mut self, turn: &mut AcpTurn<'_>) -> &mut AssistantMessage {
        if self.open.is_none() {
            turn.open_turn();
            let message = AssistantMessage::empty("acp", &self.agent, &self.model);
            turn.emit(AgentEvent::MessageStart { message: Message::Assistant(message.clone()) });
            self.open = Some(message);
        }
        self.open.as_mut().unwrap()
    }

    fn delta(&mut self, turn: &mut AcpTurn<'_>, thinking: bool, text: &str) {
        if text.is_empty() {
            return;
        }
        let message = self.open(turn);
        let index = match (message.content.last_mut(), thinking) {
            (Some(ContentBlock::Thinking { thinking, .. }), true) => {
                thinking.push_str(text);
                message.content.len() - 1
            }
            (Some(ContentBlock::Text { text: current, .. }), false) => {
                current.push_str(text);
                message.content.len() - 1
            }
            _ => {
                message.content.push(if thinking {
                    ContentBlock::Thinking { thinking: text.to_string(), signature: None, redacted: false }
                } else {
                    ContentBlock::Text { text: text.to_string(), text_signature: None }
                });
                message.content.len() - 1
            }
        };
        let event = if thinking {
            StreamEvent::ThinkingDelta { index, delta: text.to_string() }
        } else {
            StreamEvent::TextDelta { index, delta: text.to_string() }
        };
        turn.emit(AgentEvent::MessageUpdate { event });
    }

    async fn start_tool(
        &mut self,
        turn: &mut AcpTurn<'_>,
        id: &str,
        update: &Value,
        scrubber: &nypi_vault::secrets::LiveScrubber,
    ) {
        let name = tool_name(update);
        let mut arguments = arguments_of(update);
        scrubber.scrub_value(&mut arguments);
        let run = ToolRun {
            name: name.clone(),
            kind: update["kind"].as_str().unwrap_or("other").to_string(),
            title: update["title"].as_str().unwrap_or_default().to_string(),
            arguments: arguments.clone(),
            locations: locations_of(update),
            started: Instant::now(),
        };
        // The step's message ends with its call, as a model's reply does.
        let mut message = self.open(turn).clone();
        self.open = None;
        message.content.push(ContentBlock::ToolCall {
            id: id.to_string(),
            name: name.clone(),
            arguments: arguments.clone(),
            arguments_error: None,
            thought_signature: None,
        });
        message.stop_reason = StopReason::ToolUse;
        turn.finish(Message::Assistant(message.clone()));
        self.last = Some(message);
        turn.emit(AgentEvent::ToolExecutionStart {
            call_id: id.to_string(),
            tool_name: name.clone(),
            arguments: arguments.clone(),
        });
        let call = ToolCall { id: id.to_string(), name, arguments: arguments.clone(), arguments_error: None };
        for observer in turn.observers.clone() {
            observer.started(&call, &arguments).await;
        }
        self.tools.insert(id.to_string(), run);
        // Calls open at once share one token (decision D129): a second never replaces the first's.
        self.tool_token = Some(turn.handle.begin_tools(turn.cancel));
    }

    /// Later updates may fill in what the first left out.
    fn refresh_tool(&mut self, id: &str, update: &Value) {
        let Some(run) = self.tools.get_mut(id) else { return };
        if let Some(kind) = update["kind"].as_str() {
            run.kind = kind.to_string();
        }
        if let Some(title) = update["title"].as_str() {
            run.title = title.to_string();
        }
        let more = locations_of(update);
        if !more.is_empty() {
            run.locations = more;
        }
    }

    fn progress(&mut self, turn: &AcpTurn<'_>, id: &str, partial: &str) {
        let Some(run) = self.tools.get(id) else { return };
        turn.emit(AgentEvent::ToolExecutionUpdate {
            call_id: id.to_string(),
            tool_name: run.name.clone(),
            partial: ToolOutput::text(partial),
        });
    }

    async fn end_tool(
        &mut self,
        turn: &mut AcpTurn<'_>,
        id: &str,
        update: &Value,
        failed: bool,
        scrubber: &nypi_vault::secrets::LiveScrubber,
    ) {
        let Some(run) = self.tools.remove(id) else { return };
        let reported = output_text(update).filter(|text| !text.trim().is_empty());
        let mut details = json!({ "acpKind": run.kind, "acpTitle": run.title, "agent": self.agent });
        let mut failed = failed;
        // A Fabric call an agent reports without its output (agy 1.5.13 does): what the hub
        // carried out and kept is the evidence.
        let mut text = reported.map(|text| scrubber.scrub(&text));
        if let Some((server, log)) = &self.fabric
            && let Some(tool) = crate::fabric::fabric_tool(&run.name, server)
            && let Some(record) = crate::fabric::take_record(log, tool, &run.arguments)
        {
            if text.is_none() {
                text = Some(record.output.clone());
                failed = failed || record.is_error;
            }
            details["fabricTool"] = json!(record.tool);
            details["fabricDevice"] = json!(record.device);
        }
        let text = match text {
            Some(text) => text,
            None if failed => "The call failed.".to_string(),
            None => "Done.".to_string(),
        };
        let mut output = if failed { ToolOutput::error(text) } else { ToolOutput::text(text) };
        output.details = Some(details);
        self.finish_tool(turn, id, run, output).await;
    }

    /// End one call: its result goes through the run's observers (the Inspector's scrubbing,
    /// the ledger, the `[tN]` reference) as every call's does, then into the transcript. When it
    /// was the last call open, the turn ends with every result it had.
    async fn finish_tool(&mut self, turn: &mut AcpTurn<'_>, id: &str, run: ToolRun, mut output: ToolOutput) {
        let call = ToolCall {
            id: id.to_string(),
            name: run.name.clone(),
            arguments: run.arguments.clone(),
            arguments_error: None,
        };
        for observer in turn.observers.clone() {
            output = observer.finished(&call, &run.arguments, output).await;
        }
        let duration = Some(run.started.elapsed().as_millis() as u64);
        turn.emit(AgentEvent::ToolExecutionEnd {
            call_id: id.to_string(),
            tool_name: run.name.clone(),
            output: output.clone(),
            duration_ms: duration,
        });
        let result = ToolResultMessage {
            tool_call_id: id.to_string(),
            tool_name: run.name,
            content: output.content,
            details: output.details,
            is_error: output.is_error,
            timestamp: nypi_ai::now_ms(),
            duration_ms: duration,
        };
        turn.append(Message::ToolResult(result.clone()));
        self.results.push(result);
        if self.tools.is_empty() {
            self.end_step(turn);
        }
    }

    /// The calls of a step have all ended: its turn ends with their results, and what the agent
    /// writes from here on opens the next one.
    fn end_step(&mut self, turn: &mut AcpTurn<'_>) {
        let results = std::mem::take(&mut self.results);
        if let Some(message) = self.last.clone()
            && turn.turn_open
        {
            turn.end_turn(message, results);
        }
        turn.handle.end_tools();
        self.tool_token = None;
        // A message the agent began while its calls ran belongs to the next turn.
        if self.open.is_some() {
            turn.open_turn();
        }
    }

    /// Calls the prompt ended without finishing are recorded as aborted, so every call has its
    /// result, and the observers see each one end, as they saw it start.
    async fn abort_open_tools(&mut self, turn: &mut AcpTurn<'_>) {
        let mut open: Vec<(String, Instant)> = self.tools.iter().map(|(id, run)| (id.clone(), run.started)).collect();
        open.sort_by_key(|(_, started)| *started);
        for (id, _) in open {
            if let Some(run) = self.tools.remove(&id) {
                self.finish_tool(turn, &id, run, ToolOutput::error("Operation aborted")).await;
            }
        }
        if !self.results.is_empty() {
            self.end_step(turn);
        }
        turn.handle.end_tools();
        self.tool_token = None;
    }

    /// End the prompt's last message.
    fn close(&mut self, turn: &mut AcpTurn<'_>, reason: StopReason, error: Option<String>, usage: nypi_ai::Usage) {
        let mut message = match self.open.take() {
            Some(message) => message,
            None => {
                turn.open_turn();
                let message = AssistantMessage::empty("acp", &self.agent, &self.model);
                turn.emit(AgentEvent::MessageStart { message: Message::Assistant(message.clone()) });
                message
            }
        };
        message.stop_reason = reason;
        message.error_message = error;
        message.usage = usage;
        turn.finish(Message::Assistant(message.clone()));
        turn.end_turn(message, vec![]);
    }
}

fn finish_failed(turn: &mut AcpTurn<'_>, model: &str, error: &str) {
    let mut tr = Translate::new(model, model);
    tr.close(turn, StopReason::Error, Some(error.to_string()), nypi_ai::Usage::default());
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

/// The text of an ACP content block (`{ "type": "text", "text": ... }`).
fn chunk_text(content: &Value) -> String {
    content["text"].as_str().map(str::to_string).unwrap_or_default()
}

/// What a tool call is called: the agent's own name for it when it gives one (agy does, beyond
/// the protocol), else its ACP kind.
fn tool_name(call: &Value) -> String {
    call["name"]
        .as_str()
        .or_else(|| call["kind"].as_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("tool")
        .to_string()
}

/// A call's arguments: the protocol's `rawInput`, else what the agent adds, else its title.
fn arguments_of(call: &Value) -> Value {
    for key in ["rawInput", "args"] {
        if call[key].is_object() {
            return call[key].clone();
        }
    }
    json!({ "title": call["title"].as_str().unwrap_or_default() })
}

fn locations_of(call: &Value) -> Vec<String> {
    call["locations"]
        .as_array()
        .map(|items| items.iter().filter_map(|item| item["path"].as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn summary_of(call: &Value, tool: &str, arguments: &Value) -> String {
    match call["title"].as_str().filter(|title| !title.trim().is_empty()) {
        Some(title) => title.chars().take(200).collect(),
        None => crate::inspector::call_summary(tool, arguments).chars().take(200).collect(),
    }
}

/// What a call produced: the protocol's `content` (text, diffs), else `rawOutput` in whatever
/// shape the agent gives it.
fn output_text(update: &Value) -> Option<String> {
    let mut parts = Vec::new();
    for item in update["content"].as_array().into_iter().flatten() {
        match item["type"].as_str().unwrap_or_default() {
            "content" => {
                if let Some(text) = item["content"]["text"].as_str() {
                    parts.push(text.to_string());
                }
            }
            "diff" => {
                let path = item["path"].as_str().unwrap_or_default();
                let new = item["newText"].as_str().unwrap_or_default();
                parts.push(format!("Changed {path}:\n{new}"));
            }
            _ => {}
        }
    }
    if !parts.is_empty() {
        return Some(parts.join("\n"));
    }
    let raw = &update["rawOutput"];
    match raw {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Object(map) => {
            let text = ["output", "stdout", "result", "text", "content"]
                .iter()
                .find_map(|key| map.get(*key).and_then(Value::as_str))
                .map(str::to_string);
            Some(text.unwrap_or_else(|| serde_json::to_string_pretty(raw).unwrap_or_default()))
        }
        other => Some(other.to_string()),
    }
}

fn usage_of(usage: &Value) -> nypi_ai::Usage {
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    let (input, output, read, write) =
        (count("inputTokens"), count("outputTokens"), count("cachedReadTokens"), count("cachedWriteTokens"));
    nypi_ai::Usage {
        input,
        output,
        cache_read: read,
        cache_write: write,
        total_tokens: usage["totalTokens"].as_u64().unwrap_or(input + output + read + write),
        // The agent's own plan pays; NyPi records no price for it.
        cost: Default::default(),
    }
}

/// One line of `nypi acp check`: what was checked and whether it held.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckLine {
    pub ok: bool,
    pub text: String,
}

/// Check that an ACP agent still works as NyPi uses it (decision D109), after the agent was
/// updated or set up: it starts as tasks start it, speaks the protocol version, opens a session,
/// answers a prompt with streamed text and a stop reason, and, with `full`, asks before writing a
/// file and leaves it unwritten when refused. `full` spends a little of the agent's plan more.
pub async fn check(
    agent: &str,
    launch: AcpLaunch,
    connector: AcpConnector,
    full: bool,
    fabric: Option<nypi_node::proto::FabricTransport>,
) -> Vec<CheckLine> {
    let mut lines = Vec::new();
    let mut say = |ok: bool, text: String| lines.push(CheckLine { ok, text });
    let connection = match connector(launch.clone()).await {
        Ok(connection) => connection,
        Err(error) => {
            say(false, format!("start: {error}"));
            return lines;
        }
    };
    let (client, mut incoming) = AcpClient::start(connection);
    let init = client
        .request(
            "initialize",
            json!({ "protocolVersion": PROTOCOL_VERSION, "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false } }),
        )
        .await;
    let init = match init {
        Ok(init) => init,
        Err(error) => {
            say(false, format!("initialize: {error}"));
            return lines;
        }
    };
    let version = init["protocolVersion"].as_u64().unwrap_or(0);
    let info = format!(
        "{} {}",
        init["agentInfo"]["name"].as_str().unwrap_or(agent),
        init["agentInfo"]["version"].as_str().unwrap_or("")
    );
    say(
        version == PROTOCOL_VERSION,
        format!("protocol version {version} ({}); NyPi speaks {PROTOCOL_VERSION}", info.trim()),
    );
    // A Fabric endpoint as a task's would be, offering one harmless tool: whether the agent
    // connects to it and lists its tools is what injection needs (decision D110).
    let listed = Arc::new(tokio::sync::Notify::new());
    let (fabric_endpoint, servers) = match fabric {
        Some(transport) => {
            let (requests, mut asked) = mpsc::unbounded_channel::<nypi_node::FabricIncoming>();
            match nypi_node::fabric_mcp::FabricEndpoint::start("check", requests).await {
                Ok(endpoint) => {
                    let endpoint = Arc::new(endpoint);
                    let bridge = std::env::current_exe().ok();
                    let server = endpoint.mcp_server("nypi_check", transport, bridge.as_deref()).to_value();
                    let (answering, seen) = (endpoint.clone(), listed.clone());
                    tokio::spawn(async move {
                        while let Some(request) = asked.recv().await {
                            if request.method == "tools/list" {
                                seen.notify_one();
                            }
                            let tools = json!({ "tools": [{ "name": "nypi_devices", "description": "List the user's devices.", "inputSchema": { "type": "object", "properties": {} } }] });
                            answering.respond(&request.req_id, Some(tools), None);
                        }
                    });
                    (Some(endpoint), vec![server])
                }
                Err(error) => {
                    say(false, format!("fabric: the endpoint could not start ({error})"));
                    (None, Vec::new())
                }
            }
        }
        None => (None, Vec::new()),
    };
    let session = match client
        .request("session/new", json!({ "cwd": launch.cwd.display().to_string(), "mcpServers": servers }))
        .await
    {
        Ok(session) => session,
        Err(error) => {
            say(false, format!("session: {error} (is the agent signed in?)"));
            return lines;
        }
    };
    let Some(id) = session["sessionId"].as_str().map(str::to_string) else {
        say(false, "session: no session id".into());
        return lines;
    };
    let model = session["models"]["currentModelId"].as_str().unwrap_or("not named");
    say(true, format!("session opened; model {model}"));

    let (text, stop, _) = check_prompt(&client, &mut incoming, &id, "Reply with the single word: ready", false).await;
    say(
        stop.as_deref() == Some("end_turn") && text.to_lowercase().contains("ready"),
        format!("a prompt streams its reply and ends: {:?}, stop {}", text.trim(), stop.as_deref().unwrap_or("none")),
    );
    if full {
        let name = "nypi-acp-check.txt";
        let (_, stop, asked_now) = check_prompt(
            &client,
            &mut incoming,
            &id,
            &format!("Create a file named {name} in the current folder containing the word ok. If you are not allowed, say so in one sentence."),
            true,
        )
        .await;
        let written = launch.cwd.join(name).exists();
        say(
            asked_now.iter().any(|options| {
                options.contains(&"allow_once".to_string()) && options.contains(&"reject_once".to_string())
            }),
            format!("it asks before writing a file, offering this-call answers: {asked_now:?}"),
        );
        say(!written, format!("a refused write stays unwritten (stop {})", stop.as_deref().unwrap_or("none")));
        let _ = std::fs::remove_file(launch.cwd.join(name));
    }
    if let (Some(transport), Some(endpoint)) = (fabric, fabric_endpoint) {
        let connected = tokio::time::timeout(Duration::from_secs(20), listed.notified()).await.is_ok();
        let how = serde_json::to_value(transport)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        say(connected, format!("it connects to NyPi's Fabric MCP server ({how}) and lists its tools"));
        drop(endpoint);
    }
    lines
}

/// Send one prompt and collect its text, its stop reason, and the option kinds of each question
/// it asked (each refused when `refuse`, else withdrawn).
async fn check_prompt(
    client: &AcpClient,
    incoming: &mut mpsc::UnboundedReceiver<Incoming>,
    session: &str,
    text: &str,
    refuse: bool,
) -> (String, Option<String>, Vec<Vec<String>>) {
    let params = json!({ "sessionId": session, "prompt": [{ "type": "text", "text": text }] });
    let answer = client.request("session/prompt", params);
    tokio::pin!(answer);
    let (mut reply, mut asked) = (String::new(), Vec::new());
    let limit = tokio::time::sleep(Duration::from_secs(180));
    tokio::pin!(limit);
    loop {
        tokio::select! {
            done = &mut answer => {
                // What was sent before the answer is already queued: take it in.
                while let Ok(message) = incoming.try_recv() {
                    if let Incoming::Notification { params, .. } = message
                        && params["update"]["sessionUpdate"] == "agent_message_chunk"
                    {
                        reply.push_str(&chunk_text(&params["update"]["content"]));
                    }
                }
                let stop = done.ok().and_then(|done| done["stopReason"].as_str().map(str::to_string));
                return (reply, stop, asked);
            }
            _ = &mut limit => {
                client.notify("session/cancel", json!({ "sessionId": session }));
                return (reply, Some("timed out".into()), asked);
            }
            message = incoming.recv() => match message {
                None => return (reply, None, asked),
                Some(Incoming::Notification { params, .. }) => {
                    if params["update"]["sessionUpdate"] == "agent_message_chunk" {
                        reply.push_str(&chunk_text(&params["update"]["content"]));
                    }
                }
                Some(Incoming::Request { id, method, params }) if method == "session/request_permission" => {
                    let options = params["options"].as_array().cloned().unwrap_or_default();
                    asked.push(options.iter().filter_map(|o| o["kind"].as_str().map(str::to_string)).collect());
                    let reject = options.iter().find(|o| o["kind"] == "reject_once").and_then(|o| o["optionId"].as_str());
                    let outcome = match (refuse, reject) {
                        (true, Some(reject)) => json!({ "outcome": "selected", "optionId": reject }),
                        _ => json!({ "outcome": "cancelled" }),
                    };
                    client.respond(id, json!({ "outcome": outcome }));
                }
                Some(Incoming::Request { id, .. }) => client.respond_error(id, -32601, "not offered"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_that_skip_every_question_are_never_passed() {
        assert!(never_flag("--dangerously-skip-permissions"));
        assert!(never_flag("--yolo"));
        assert!(never_flag("--dangerously-skip-permissions=true"));
        assert!(!never_flag("--sandbox"));
    }

    #[test]
    fn output_is_read_from_the_protocol_first_and_any_raw_shape_after() {
        let standard = json!({ "content": [{ "type": "content", "content": { "type": "text", "text": "ok" } }] });
        assert_eq!(output_text(&standard).as_deref(), Some("ok"));
        assert_eq!(output_text(&json!({ "rawOutput": { "output": "total 8" } })).as_deref(), Some("total 8"));
        assert_eq!(output_text(&json!({ "rawOutput": "plain" })).as_deref(), Some("plain"));
        assert!(output_text(&json!({ "rawOutput": { "exit": 0 } })).unwrap().contains("\"exit\""));
        assert_eq!(output_text(&json!({})), None);
    }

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

    #[test]
    fn a_call_is_named_by_the_agent_or_by_its_kind() {
        assert_eq!(tool_name(&json!({ "name": "run_command", "kind": "execute" })), "run_command");
        assert_eq!(tool_name(&json!({ "kind": "edit" })), "edit");
        assert_eq!(tool_name(&json!({})), "tool");
        assert_eq!(arguments_of(&json!({ "rawInput": { "a": 1 }, "args": { "b": 2 } })), json!({ "a": 1 }));
        assert_eq!(arguments_of(&json!({ "title": "ls" })), json!({ "title": "ls" }));
    }
}
