//! The Principal's activations on an ACP agent, against an agent played in memory, with scripted
//! models behind it: no program is started, nothing leaves the loopback, no tokens are paid. The
//! played agent speaks as agy does: one connection with many sessions, MCP calls over HTTP that it
//! then reports without their output. An activation acts through its own tools alone; the user's
//! signal runs in a session of its own while the stopped one waits; and an agent that fails at any
//! point leaves the activation to NyPi's own loop with nothing lost and nothing done twice.

use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_ai::{Context, Message, text_of};
use nypi_core::acp::{AcpConnection, AcpConnector, AcpLaunch};
use nypi_core::chat::{self, ChatHandle, ChatOptions, ModuleEvent};
use nypi_core::config::{Paths, Settings};
use nypi_core::inspector::{Alert, AlertLevel, Approval, Inspector};
use nypi_core::principal::{ActivationEvent, Decision, DecisionJournal, Trigger, read_activation};
use nypi_core::read_model::{ReadCache, activations};
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use nypi_node::AcpIncoming;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

type Ends = Result<&'static str, &'static str>;

/// What the played agent was sent.
#[derive(Default)]
struct Log {
    launches: Vec<AcpLaunch>,
    /// The `session/new` requests answered, refused ones included.
    opened: usize,
    /// Working directories received in session/new.
    folders: Vec<String>,
    prompts: Vec<(String, String)>,
    /// Each prompt's blocks, whole.
    blocks: Vec<Value>,
    cancelled: Vec<String>,
    closed: Vec<String>,
    configured: Vec<Value>,
    /// The `modelId`s `session/set_model` was sent.
    models_set: Vec<String>,
    answers: Vec<Value>,
}

#[derive(Clone)]
struct Agent {
    log: Arc<Mutex<Log>>,
    plays: Arc<dyn Fn(Prompt) -> BoxFuture<'static, Ends> + Send + Sync>,
    /// `session/new` is refused while this is set.
    signed_out: Arc<AtomicBool>,
    /// How many `session/new` fail for a moment before one opens, as agy's do now and then.
    passing_failures: Arc<AtomicUsize>,
    /// Its model list (`models` of `session/new`), when it has one besides its options.
    models: Arc<Mutex<Option<Value>>>,
    /// What each connection says; null is the end of its program.
    connections: Arc<Mutex<Vec<mpsc::UnboundedSender<Value>>>>,
    /// The program ends once it has answered this many prompts.
    ends_after: Option<usize>,
    /// It says at `initialize` that it takes images in a prompt.
    takes_images: bool,
    /// Quota notices are returned before the model produces tokens.
    metered: bool,
}

type PendingAnswers = Arc<Mutex<Vec<(String, oneshot::Sender<Value>)>>>;

/// One prompt of the played agent.
#[derive(Clone)]
struct Prompt {
    /// Which session: `s1`, `s2`, in the order they were opened.
    session: String,
    text: String,
    /// The MCP server its session was given.
    server: Value,
    out: mpsc::UnboundedSender<Value>,
    waiting: PendingAnswers,
    stop: CancellationToken,
    log: Arc<Mutex<Log>>,
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn fresh(prefix: &str) -> String {
    format!("{prefix}-{}", NEXT.fetch_add(1, Ordering::SeqCst))
}

impl Prompt {
    fn update(&self, update: Value) {
        let params = json!({ "sessionId": self.session, "update": update });
        let _ = self.out.send(json!({ "jsonrpc": "2.0", "method": "session/update", "params": params }));
    }

    fn say(&self, text: &str) {
        self.update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }));
    }

    fn think(&self, text: &str) {
        self.update(json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": text } }));
    }

    /// Ask to run `call`; the outcome of the answer.
    async fn ask(&self, call: Value) -> Value {
        let key = fresh("q");
        let (sender, answer) = oneshot::channel();
        self.waiting.lock().unwrap().push((key.clone(), sender));
        let options = json!([
            { "optionId": "always", "kind": "allow_always" },
            { "optionId": "allow", "kind": "allow_once" },
            { "optionId": "deny", "kind": "reject_once" },
        ]);
        let params = json!({ "sessionId": self.session, "toolCall": call, "options": options });
        let request = json!({ "jsonrpc": "2.0", "id": key, "method": "session/request_permission", "params": params });
        self.out.send(request).unwrap();
        let outcome = answer.await.unwrap_or(Value::Null)["outcome"].clone();
        self.log.lock().unwrap().answers.push(outcome.clone());
        outcome
    }

    /// Call one of the session's MCP tools as agy does: announced under a prefixed name, asked
    /// about, sent over HTTP with a `toolSummary` of its own, and reported without its output.
    async fn call(&self, tool: &str, arguments: Value) -> (String, bool) {
        let id = fresh("call");
        let name = format!("mcp_{}_{tool}", self.server["name"].as_str().unwrap());
        let call = json!({ "toolCallId": id, "name": name, "kind": "other", "title": tool, "status": "in_progress" });
        let mut announced = call.clone();
        announced["sessionUpdate"] = json!("tool_call");
        self.update(announced);
        assert_eq!(self.ask(call).await["optionId"], "allow", "{tool}");
        let mut arguments = arguments;
        arguments["toolSummary"] = json!("what this call is for");
        let answer = self.mcp("tools/call", json!({ "name": tool, "arguments": arguments })).await;
        self.update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed" }));
        let result = &answer["result"];
        (result["content"][0]["text"].as_str().unwrap_or_default().to_string(), result["isError"] == true)
    }

    async fn mcp(&self, method: &str, params: Value) -> Value {
        let bearer = self.server["headers"][0]["value"].as_str().unwrap().to_string();
        post(&self.server, &bearer, json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })).await.1
    }

    /// Wait to be cancelled.
    async fn held(&self) -> Ends {
        tokio::time::timeout(Duration::from_secs(20), self.stop.cancelled()).await.expect("cancelled in time");
        Ok("cancelled")
    }
}

/// One JSON-RPC request to a session's MCP server; the status line and the body.
async fn post(server: &Value, bearer: &str, body: Value) -> (String, Value) {
    let address = server["url"].as_str().unwrap().trim_start_matches("http://").split('/').next().unwrap().to_string();
    let Ok(mut stream) = tokio::net::TcpStream::connect(address).await else { return Default::default() };
    let body = body.to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {bearer}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer).await;
    let (head, body) = answer.split_once("\r\n\r\n").unwrap_or_default();
    (head.lines().next().unwrap_or_default().into(), serde_json::from_str(body).unwrap_or_default())
}

impl Agent {
    fn new<F: Future<Output = Ends> + Send + 'static>(plays: impl Fn(Prompt) -> F + Send + Sync + 'static) -> Agent {
        Agent {
            log: Arc::default(),
            plays: Arc::new(move |prompt| Box::pin(plays(prompt))),
            signed_out: Arc::default(),
            passing_failures: Arc::default(),
            models: Arc::default(),
            connections: Arc::default(),
            ends_after: None,
            takes_images: false,
            metered: true,
        }
    }

    fn connector(&self) -> AcpConnector {
        let agent = self.clone();
        Arc::new(move |launch: AcpLaunch| {
            let agent = agent.clone();
            Box::pin(async move {
                agent.log.lock().unwrap().launches.push(launch);
                let (say, incoming) = mpsc::unbounded_channel();
                let (outgoing, heard) = mpsc::unbounded_channel();
                tokio::spawn(agent.serve(heard, say));
                Ok(AcpConnection {
                    incoming: nypi_node::AcpInput::Registered(incoming),
                    outgoing,
                    mcp_servers: Vec::new(),
                    behind: Box::new(()),
                })
            })
        })
    }

    async fn serve(self, mut lines: mpsc::UnboundedReceiver<String>, say: mpsc::UnboundedSender<AcpIncoming>) {
        let (out, mut said) = mpsc::unbounded_channel::<Value>();
        self.connections.lock().unwrap().push(out.clone());
        tokio::spawn(async move {
            while let Some(line) = said.recv().await {
                if line.is_null() {
                    let _ = say.send(AcpIncoming::Closed { reason: Some("it crashed".into()), stderr_tail: None });
                    return;
                }
                let _ = say.send(AcpIncoming::Line(line.to_string()));
            }
        });
        let waiting: PendingAnswers = Arc::default();
        // By session: its MCP server, and what stops its prompt.
        let mut sessions: std::collections::HashMap<String, (Value, CancellationToken)> = Default::default();
        while let Some(line) = lines.recv().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let (id, params) = (message["id"].clone(), &message["params"]);
            let answer = |result: Value| {
                let _ = out.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
            };
            let session = params["sessionId"].as_str().unwrap_or_default().to_string();
            match message["method"].as_str() {
                Some("initialize") => answer(match self.takes_images {
                    true => {
                        json!({ "protocolVersion": 1, "agentCapabilities": { "promptCapabilities": { "image": true } } })
                    }
                    false => json!({ "protocolVersion": 1 }),
                }),
                Some("session/new") => {
                    let n = {
                        let mut log = self.log.lock().unwrap();
                        log.folders.push(params["cwd"].as_str().unwrap().into());
                        log.opened += 1;
                        log.opened
                    };
                    if self.signed_out.load(Ordering::SeqCst) {
                        let error = json!({ "code": -32000, "message": "not signed in" });
                        out.send(json!({ "jsonrpc": "2.0", "id": id, "error": error })).unwrap();
                        continue;
                    }
                    let failing = self
                        .passing_failures
                        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1));
                    if failing.is_ok() {
                        let error = json!({ "code": -32603, "message": "Failed to start Antigravity conversation" });
                        out.send(json!({ "jsonrpc": "2.0", "id": id, "error": error })).unwrap();
                        continue;
                    }
                    let name = format!("s{n}");
                    let models = self.models.lock().unwrap().clone();
                    sessions.insert(name.clone(), (params["mcpServers"][0].clone(), CancellationToken::new()));
                    answer(json!({
                        "sessionId": name,
                        "models": models.unwrap_or_else(|| json!({ "currentModelId": "played-pro" })),
                        "configOptions": [
                            { "id": "model", "category": "model", "currentValue": "played-pro",
                              "options": [{ "value": "played-pro" }, { "value": "played-flash" }] },
                            { "id": "effort", "category": "thought_level", "currentValue": "medium",
                              "options": [{ "value": "low" }, { "value": "medium" }, { "value": "high" }] },
                        ],
                    }));
                }
                Some("session/set_config_option") => {
                    self.log.lock().unwrap().configured.push(params.clone());
                    answer(json!({}));
                }
                Some("session/set_model") => {
                    self.log.lock().unwrap().models_set.push(params["modelId"].as_str().unwrap().to_string());
                    answer(json!({}));
                }
                Some("session/prompt") => {
                    let text = params["prompt"][0]["text"].as_str().unwrap().to_string();
                    let asked = {
                        let mut log = self.log.lock().unwrap();
                        log.prompts.push((session.clone(), text.clone()));
                        log.blocks.push(params["prompt"].clone());
                        log.prompts.len()
                    };
                    let ends = self.ends_after == Some(asked);
                    let entry = sessions.get_mut(&session).expect("an open session");
                    entry.1 = CancellationToken::new();
                    let prompt = Prompt {
                        session,
                        text,
                        server: entry.0.clone(),
                        out: out.clone(),
                        waiting: waiting.clone(),
                        stop: entry.1.clone(),
                        log: self.log.clone(),
                    };
                    let metered = self.metered;
                    let (playing, out) = ((self.plays)(prompt), out.clone());
                    tokio::spawn(async move {
                        let ended = match playing.await {
                            Ok(stop) => json!({ "jsonrpc": "2.0", "id": id, "result": {
                                "stopReason": stop,
                                "usage": metered.then(||json!({ "inputTokens": 100, "outputTokens": 20, "cachedReadTokens": 300 })),
                            }}),
                            Err(error) => {
                                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": error } })
                            }
                        };
                        let _ = out.send(ended);
                        if ends {
                            let _ = out.send(Value::Null);
                        }
                    });
                }
                Some("session/cancel") => {
                    self.log.lock().unwrap().cancelled.push(session.clone());
                    if let Some((_, stop)) = sessions.get(&session) {
                        stop.cancel();
                    }
                }
                Some("session/close") => {
                    self.log.lock().unwrap().closed.push(session.clone());
                    sessions.remove(&session);
                    answer(json!({}));
                }
                Some(other) => panic!("the agent is not asked {other}"),
                None => {
                    let mut waiting = waiting.lock().unwrap();
                    if let Some(at) = waiting.iter().position(|(key, _)| id == key.as_str()) {
                        let _ = waiting.swap_remove(at).1.send(message["result"].clone());
                    }
                }
            }
        }
    }

    fn log<T>(&self, read: impl FnOnce(&Log) -> T) -> T {
        read(&self.log.lock().unwrap())
    }
}

/// A conversation whose Principal runs on `agent`, with a scripted model as NyPi's own.
struct Planes {
    home: tempfile::TempDir,
    _work: tempfile::TempDir,
    chat: ChatHandle,
    inspector: Arc<Inspector>,
    _events: mpsc::UnboundedReceiver<ModuleEvent>,
}

impl Planes {
    fn start(agent: Option<&Agent>, native: &FauxProvider, principal: Value) -> Planes {
        Planes::start_with(agent, native, principal, "risky", |_| ())
    }

    fn start_with(
        agent: Option<&Agent>,
        native: &FauxProvider,
        principal: Value,
        approval: &str,
        with: impl FnOnce(&Runtime),
    ) -> Planes {
        Self::with_connector(agent.map(Agent::connector), native, principal, approval, with)
    }

    /// Exercise the real router while assigning each local harness a separate test connection.
    fn with_connector(
        connector: Option<AcpConnector>,
        native: &FauxProvider,
        mut principal: Value,
        approval: &str,
        with: impl FnOnce(&Runtime),
    ) -> Planes {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // Legacy takeover fixtures use the scripted native model only by explicit policy.
        if principal.get("fallbackToNative").is_none() {
            principal["fallbackToNative"] = json!(true);
        }
        // Select the approval mode before the runtime builds its Inspector.
        let settings = json!({"sandbox":"off","tasks":{"agy":{"fallbackToNative":true}},"principal":principal,"approval":{"mode":approval}});
        std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
        let mut runtime = Runtime::new(RuntimeOptions {
            cwd: work.path().to_path_buf(),
            paths: Some(Paths { home: home.path().to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(FauxProvider::answering(|_| Some(FauxResponse::text("Done: looked."))).stream_fn()),
            principal_acp: connector,
            session: SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        runtime.set_channel("test");
        with(&runtime);
        let inspector = runtime.inspector();
        let options = ChatOptions {
            stream_fn: Some(FauxProvider::answering(|_| Some(FauxResponse::text("Told."))).stream_fn()),
            principal_stream_fn: Some(native.stream_fn()),
            reads: None,
        };
        let (chat, events) = chat::start(runtime, options);
        Planes { home, _work: work, chat, inspector, _events: events }
    }

    fn paths(&self) -> Paths {
        Paths { home: self.home.path().to_path_buf() }
    }

    fn asks(&self, topic: &str) -> String {
        self.chat.principal().wake(signal(topic)).unwrap()
    }

    fn fires(&self, text: &str) -> String {
        let trigger = Trigger::SchedulePrompt {
            occurrence: None,
            schedule: "s-1".into(),
            text: text.into(),
            goal: None,
            focus: None,
        };
        self.chat.principal().wake(trigger).unwrap()
    }

    /// The decision of activation `id`, once it ended.
    async fn decided(&self, id: &str) -> Decision {
        let find = || DecisionJournal::new(&self.paths()).load().into_iter().find(|d| d.activation_id == id);
        until("the decision", || find().is_some()).await;
        find().unwrap()
    }

    fn story(&self, id: &str) -> Vec<ActivationEvent> {
        read_activation(&self.paths(), id).unwrap()
    }

    /// The tools an activation's log says were called, in order.
    fn tools(&self, id: &str) -> Vec<String> {
        let tool = |event: ActivationEvent| match event {
            ActivationEvent::ToolResult { tool, .. } => Some(tool),
            _ => None,
        };
        self.story(id).into_iter().filter_map(tool).collect()
    }

    fn alerts(&self, level: AlertLevel) -> Vec<Alert> {
        self.inspector.recent_alerts(20).into_iter().filter(|alert| alert.level == level).collect()
    }

    fn runner(&self) -> String {
        let settings = Settings::load(&self.paths(), self.home.path()).unwrap();
        self.chat.principal().describe_runner(&settings)
    }
}

fn write_settings(home: &Path, principal: &Value) {
    // These legacy takeover scenarios opt in to the paid native executor.
    let mut principal = principal.clone();
    if principal.get("fallbackToNative").is_none() {
        principal["fallbackToNative"] = json!(true);
    }
    let settings = json!({ "sandbox": "off", "tasks":{"agy":{"fallbackToNative":true}}, "principal": principal });
    std::fs::write(home.join("settings.json"), settings.to_string()).unwrap();
}

fn signal(topic: &str) -> Trigger {
    Trigger::user_signal(topic, "normal", format!("User: {topic}"), String::new(), None)
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what} never happened");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A native Principal that must not be asked anything.
fn never() -> FauxProvider {
    FauxProvider::answering(|_| Some(FauxResponse::text("The native Principal was asked.")))
}

fn native() -> FauxProvider {
    FauxProvider::answering(|ctx| {
        Some(match ctx.messages.last() {
            Some(Message::User(_)) => FauxResponse::tool_call("n1", "conclude_activation", noted("the native way")),
            _ => FauxResponse::text("Concluded."),
        })
    })
}

fn noted(reason: &str) -> Value {
    json!({ "disposition": "noted_only", "reason": reason })
}

fn told(headline: &str) -> Value {
    json!({ "kind": "result", "headline": headline, "must_convey": ["It is fine."], "done": true })
}

fn a_task() -> Value {
    json!({ "instruction": "Look at the backup.", "workspace": false, "review_policy": "direct" })
}

fn users(ctx: &Context) -> Vec<String> {
    let text = |message: &Message| match message {
        Message::User(user) => Some(text_of(&user.content)),
        _ => None,
    };
    ctx.messages.iter().filter_map(text).collect()
}

/// Everything an activation does on the agent is NyPi's: the steps, the stimulus, the attribution,
/// and the model are recorded under the tools' own names, and the session is closed at its end.
#[tokio::test]
async fn an_activation_runs_on_the_agent_through_the_principals_tools() {
    let listed: Arc<Mutex<Vec<Value>>> = Arc::default();
    let agent = Agent::new({
        let listed = listed.clone();
        move |prompt: Prompt| {
            let listed = listed.clone();
            async move {
                // A caller without the token is refused.
                let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });
                assert!(post(&prompt.server, "Bearer 00", list).await.0.contains("401"));
                let tools = prompt.mcp("tools/list", json!({})).await["result"]["tools"].clone();
                *listed.lock().unwrap() = tools.as_array().unwrap().clone();
                prompt.think("What is asked? ");
                prompt.say("Let me set that up.");
                let goal = json!({ "action": "add", "text": "Renew the passport", "term": "short" });
                let (text, failed) = prompt.call("goals", goal).await;
                assert!(!failed, "{text}");
                let (text, failed) = prompt.call("start_task", a_task()).await;
                assert!(!failed, "{text}");
                // An error is a result the agent reads.
                let (text, failed) = prompt.call("conclude_activation", json!({ "disposition": "gone" })).await;
                assert!(failed, "{text}");
                let (text, failed) = prompt.call("stimulate_chat", told("The passport is under way")).await;
                assert!(!failed, "{text}");
                prompt.say("Told the user.");
                Ok("end_turn")
            }
        }
    });
    let native = never();
    let planes = Planes::start(Some(&agent), &native, json!({ "acpModel": "played-flash", "thinking": "high" }));
    let id = planes.asks("Renew my passport");
    let decision = planes.decided(&id).await;
    assert!(native.requests().is_empty(), "no API call was made");

    let names: Vec<String> =
        listed.lock().unwrap().iter().map(|tool| tool["name"].as_str().unwrap().to_string()).collect();
    for tool in [
        "stimulate_chat",
        "start_task",
        "steer_task",
        "cancel_task",
        "task_status",
        "continue_task",
        "inspect_task_evidence",
        "conclude_activation",
        "goals",
        "memory",
        "asset_manage",
        "schedule",
        "vault_read",
    ] {
        assert!(names.contains(&tool.to_string()), "{tool} in {names:?}");
    }
    assert!(!names.iter().any(|name| ["bash", "write", "read", "http_request"].contains(&name.as_str())), "{names:?}");

    assert_eq!(planes.tools(&id), ["goals", "start_task", "conclude_activation", "stimulate_chat"]);
    let story = planes.story(&id);
    assert!(story.iter().any(|event| matches!(event, ActivationEvent::StimulatedChat { stimulus, .. }
        if stimulus.headline == "The passport is under way" && stimulus.activation == id)));
    let arguments = story.iter().find_map(|event| match event {
        ActivationEvent::ToolResult { tool, arguments, .. } if tool == "start_task" => Some(arguments.clone()),
        _ => None,
    });
    assert_eq!(arguments.unwrap(), a_task(), "without the agent's own toolSummary");

    assert!(std::fs::read_to_string(planes.paths().goals()).unwrap().contains("Renew the passport"));
    assert_eq!(decision.goals_touched.len(), 1, "attributed to the activation");
    assert!(decision.stimulated_chat && decision.disposition.contains("tasks_touched"), "{decision:?}");
    assert_eq!(decision.summary, "Told the user.");
    assert_eq!((decision.model.as_str(), decision.cost), ("agy/played-flash", 0.0));
    assert_eq!((decision.input_tokens, decision.output_tokens, decision.cache_read_tokens), (100, 20, 300));
    let act = activations::act(&ReadCache::default(), &planes.paths(), &id).unwrap();
    assert!(act.started() && !act.error && act.model == "agy/played-flash", "{}", act.model);

    until("the session closed", || agent.log(|log| log.closed == ["s1"])).await;
    agent.log(|log| {
        let prompt = &log.prompts[0].1;
        // The charter, the rules of the tools, and the activation, once.
        for part in ["You are the Principal", "<your_tools>", "<situational_radar>", "Renew my passport"] {
            assert!(prompt.contains(part), "{part}");
        }
        let set: Vec<_> = log.configured.iter().map(|set| (set["configId"].clone(), set["value"].clone())).collect();
        assert_eq!(set, [(json!("model"), json!("played-flash")), (json!("effort"), json!("high"))]);
        // The session and the agent process both use the hub's working directory.
        assert_eq!(log.launches[0].cwd, planes._work.path());
        assert_eq!(log.folders, [planes._work.path().display().to_string()]);
        assert_eq!(log.launches[0].program, "agy");
        assert!(log.cancelled.is_empty());
    });
    assert!(planes.runner().starts_with("agy, no failure") && planes.runner().contains("agy/played-flash"));
}

/// The model may be named as the agent's list names it, its level with it (agy's
/// `gemini-4-neon-xhigh`): it is set with `session/set_model`, and the thinking setting does not
/// undo that level. Named as the options name it, the level is set beside it, and the activation
/// is named by the pair as the list names it. A `session/new` that failed for a moment is asked
/// for again: nothing falls back and nobody is told.
#[tokio::test]
async fn the_model_is_set_as_either_list_names_it_and_a_passing_failure_is_asked_again() {
    let agent = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("the agent's way")).await;
        Ok("end_turn")
    });
    let listed = ["played-pro-medium", "played-pro-high", "played-flash-high"];
    let available: Vec<Value> = listed.iter().map(|id| json!({ "modelId": id, "name": id })).collect();
    *agent.models.lock().unwrap() =
        Some(json!({ "currentModelId": "played-pro-medium", "availableModels": available }));
    agent.passing_failures.store(1, Ordering::SeqCst);
    let native = never();
    let planes = Planes::start(Some(&agent), &native, json!({ "acpModel": "played-pro-high", "thinking": "low" }));
    let id = planes.asks("first");
    let decision = planes.decided(&id).await;
    assert_eq!(
        (decision.disposition.as_str(), decision.model.as_str()),
        ("noted_only: the agent's way", "agy/played-pro-high")
    );
    agent.log(|log| {
        assert_eq!(log.opened, 2, "asked again once");
        assert_eq!(log.models_set, ["played-pro-high"]);
        assert!(log.configured.is_empty(), "the level its id names stands: {:?}", log.configured);
    });

    write_settings(planes.home.path(), &json!({ "acpModel": "played-flash", "thinking": "xhigh" }));
    let id = planes.asks("second");
    assert_eq!(planes.decided(&id).await.model, "agy/played-flash-high", "not the played-pro-medium it opened on");
    agent.log(|log| {
        let set: Vec<_> = log.configured.iter().map(|set| (set["configId"].clone(), set["value"].clone())).collect();
        assert_eq!(set, [(json!("model"), json!("played-flash")), (json!("effort"), json!("high"))]);
    });
    assert!(native.requests().is_empty());
    assert!(planes.alerts(AlertLevel::Warning).is_empty(), "{:?}", planes.alerts(AlertLevel::Warning));
    assert!(planes.runner().starts_with("agy, no failure"), "{}", planes.runner());
}

/// Decision D219: a harness's own level on the Principal's plane is what its session is set to,
/// read again at each activation; cleared, the plane's own level applies.
#[tokio::test]
async fn a_principal_harness_thinks_at_its_own_level_read_at_each_activation() {
    let agent = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("thought")).await;
        Ok("end_turn")
    });
    let native = never();
    let planes =
        Planes::start(Some(&agent), &native, json!({ "thinking": "high", "runnerThinking": { "agy": "low" } }));
    let efforts = || {
        agent.log(|log| {
            let set = log.configured.iter().filter(|set| set["configId"] == "effort");
            set.map(|set| set["value"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        })
    };
    let id = planes.asks("first");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: thought");
    assert_eq!(efforts(), ["low"]);

    write_settings(planes.home.path(), &json!({ "thinking": "high", "runnerThinking": { "agy": null } }));
    let id = planes.asks("second");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: thought");
    assert_eq!(efforts(), ["low", "high"], "the plane's own level once the harness has none");
    assert!(planes.alerts(AlertLevel::Warning).is_empty(), "{:?}", planes.alerts(AlertLevel::Warning));
    assert!(native.requests().is_empty());
}

/// One program serves every activation, each in a session of its own.
#[tokio::test]
async fn one_program_is_kept_and_each_activation_has_a_session_of_its_own() {
    let agent = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("seen")).await;
        Ok("end_turn")
    });
    let planes = Planes::start(Some(&agent), &never(), json!({}));
    for topic in ["first", "second"] {
        let id = planes.asks(topic);
        assert_eq!(planes.decided(&id).await.disposition, "noted_only: seen");
    }
    until("both closed", || agent.log(|log| log.closed == ["s1", "s2"])).await;
    agent.log(|log| {
        assert_eq!(log.launches.len(), 1);
        assert!(!log.prompts[1].1.contains("User: first"), "nothing of the first is in the second's request");
    });
    // It ended in between, unnoticed: started again, with no failure to speak of.
    agent.connections.lock().unwrap()[0].send(Value::Null).unwrap();
    let id = planes.asks("third");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: seen");
    assert_eq!(agent.log(|log| log.launches.len()), 2);
    assert!(planes.alerts(AlertLevel::Warning).is_empty());
}

/// Turning off a harness affects the next activation even if its process is still warm.
#[tokio::test]
async fn a_disabled_warm_principal_hands_the_next_activation_to_the_next_enabled_harness() {
    let first = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("first")).await;
        Ok("end_turn")
    });
    let second = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("second")).await;
        Ok("end_turn")
    });
    let (a, b) = (first.connector(), second.connector());
    let connector: AcpConnector = Arc::new(move |launch| if launch.program == "agy" { a(launch) } else { b(launch) });
    let native = never();
    let planes =
        Planes::with_connector(Some(connector), &native, json!({"runnerOrder":["agy","codex"]}), "off", |_| ());
    let id = planes.asks("First activation");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: first");
    // Keep the order and the hub process intact. Only this harness's enable switch changes.
    Settings::save_global(&planes.paths(), &["tasks", "agy", "enabled"], json!(false)).unwrap();
    let id = planes.asks("Second activation");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: second");
    assert_eq!(first.log(|log| log.prompts.len()), 1);
    assert!(native.requests().is_empty());
}

/// More from the user while theirs runs is the next prompt of the same session.
#[tokio::test]
async fn what_the_user_adds_joins_the_session_that_runs() {
    let hold = Arc::new(Notify::new());
    let agent = Agent::new({
        let hold = hold.clone();
        move |prompt: Prompt| {
            let hold = hold.clone();
            async move {
                if prompt.text.contains("User: and the hotel") {
                    prompt.call("conclude_activation", noted("both seen")).await;
                } else {
                    hold.notified().await;
                    prompt.say("The flight.");
                }
                Ok("end_turn")
            }
        }
    });
    let planes = Planes::start(Some(&agent), &never(), json!({}));
    let id = planes.asks("the flight");
    until("its prompt", || agent.log(|log| log.prompts.len() == 1)).await;
    planes.asks("and the hotel");
    until("it joined", || planes.story(&id).iter().any(|e| matches!(e, ActivationEvent::Joined { .. }))).await;
    hold.notify_one();
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: both seen");
    agent.log(|log| {
        assert_eq!(log.prompts.iter().map(|(session, _)| session.as_str()).collect::<Vec<_>>(), ["s1", "s1"]);
        assert!(!log.prompts[1].1.contains("You are the Principal"), "the charter is said once");
    });
}

/// Each new session receives the current activation's local focus or the hub's own folder.
#[tokio::test]
async fn principal_focus_is_local_existing_and_scoped_to_one_session() {
    let agent = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("checked")).await;
        Ok("end_turn")
    });
    let planes = Planes::start(Some(&agent), &never(), json!({}));
    let focused = tempfile::tempdir().unwrap();
    let local = nypi_agent::Focus::here(focused.path());
    let mut remote = local.clone();
    remote.device = Some("other-device".into());
    for focus in [local, remote, nypi_agent::Focus::here(&focused.path().join("missing"))] {
        let trigger = Trigger::user_signal("Check", "normal", "Check".into(), String::new(), Some(focus));
        let id = planes.chat.principal().wake(trigger).unwrap();
        planes.decided(&id).await;
    }
    let default = planes._work.path().display().to_string();
    assert_eq!(agent.log(|log| log.folders.clone()), [focused.path().display().to_string(), default.clone(), default]);
}

/// Native tools run under the Inspector and remain visible even when a declaration fails.
#[tokio::test]
async fn native_calls_and_validation_failures_stay_in_the_activation() {
    let agent = Agent::new(|prompt: Prompt| async move {
        // A link into the protected run directory still looks like the session's own schema.
        let path = format!("mcp/{}/goals.json", prompt.server["name"].as_str().unwrap());
        let schema = json!({"toolCallId":"protected","kind":"read","name":"read_file","rawInput":{"Path":path}});
        assert_eq!(prompt.ask(schema).await["optionId"], "deny");
        prompt.update(json!({"sessionUpdate":"tool_call_update","toolCallId":"protected","status":"failed"}));
        let call = json!({"toolCallId":"read", "kind":"read", "name":"read_file", "rawInput":{"Path":"report.md"}});
        assert_eq!(prompt.ask(call).await["optionId"], "allow");
        prompt.update(
            json!({"sessionUpdate":"tool_call_update","toolCallId":"read","status":"completed","rawOutput":"Report."}),
        );
        // A malformed lazy call can fail before execution without a permission round trip.
        prompt.update(json!({"sessionUpdate":"tool_call","toolCallId":"typo","name":"call_mcp_tool",
            "rawInput":{"ServerName":"misspelled","ToolName":"goals"},"status":"failed","rawOutput":"invalid_args"}));
        prompt.update(json!({"sessionUpdate":"tool_call","toolCallId":"edit","kind":"edit","name":"edit_file",
            "rawInput":{"path":"report.md"},"status":"completed","rawOutput":"Saved."}));
        prompt.call("conclude_activation", noted("report checked")).await;
        Ok("end_turn")
    });
    let planes = Planes::start_with(Some(&agent), &never(), json!({}), "off", |_| ());
    let run = planes.home.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    std::os::unix::fs::symlink(run, planes._work.path().join("mcp")).unwrap();
    let id = planes.asks("Check the report");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: report checked");
    assert_eq!(
        planes.tools(&id),
        ["acp_read_file", "acp_read_file", "acp_call_mcp_tool", "acp_edit_file", "conclude_activation"]
    );
    assert_eq!(planes.alerts(AlertLevel::Warning).len(), 1, "only the protected read warned");
    assert!(
        planes
            .story(&id)
            .iter()
            .any(|event| matches!(event, ActivationEvent::Dispatching {tool,..} if tool == "session/prompt"))
    );
}

/// An unrelated MCP server is subject to the user's policy even when its tool name
/// matches a listed Principal tool. The approver can allow that single call.
#[tokio::test]
async fn external_mcp_uses_the_principals_approval_origin() {
    let agent = Agent::new(|prompt: Prompt| async move {
        let call = json!({"toolCallId":"external", "name":"call_mcp_tool","kind":"other",
            "rawInput":{"ServerName":"docs","ToolName":"goals","Arguments":{}}});
        assert_eq!(prompt.ask(call).await["optionId"], "allow");
        prompt.update(json!({"sessionUpdate":"tool_call_update","toolCallId":"external","status":"completed"}));
        prompt.call("conclude_activation", noted("checked")).await;
        Ok("end_turn")
    });
    let mut approvals = None;
    let planes = Planes::start_with(Some(&agent), &never(), json!({}), "risky", |runtime| {
        approvals = Some(runtime.enable_approvals());
    });
    let mut approvals = approvals.unwrap();
    let id = planes.asks("Look up the goals");
    let approval = tokio::time::timeout(Duration::from_secs(10), approvals.recv()).await.unwrap();
    let Some(Approval::Asked(request)) = approval else { panic!("expected an external MCP question") };
    assert!(request.tool.contains("call_mcp_tool"));
    // This handoff was already durable while the first native call still awaits permission.
    assert!(
        planes
            .story(&id)
            .iter()
            .any(|e| matches!(e, ActivationEvent::Dispatching { tool, .. } if tool == "session/prompt"))
    );
    request.approve();
    planes.decided(&id).await;
    assert_eq!(planes.tools(&id), ["acp_call_mcp_tool", "conclude_activation"]);
}

/// A warm ACP Principal must keep the paid-review permission of this activation and honor a later revocation.
#[tokio::test]
async fn guardian_spending_follows_the_admitted_principal_through_a_live_edit() {
    for (admitted, current, expected) in [
        (json!(["agy"]), json!(["agy", "native"]), 0),
        (json!(["agy", "native"]), json!(["agy", "native"]), 1),
        (json!(["agy", "native"]), json!(["native", "agy"]), 0),
    ] {
        let hold = Arc::new(Notify::new());
        let agent = Agent::new({
            let hold = hold.clone();
            move |prompt: Prompt| {
                let hold = hold.clone();
                async move {
                    hold.notified().await;
                    let call = json!({"toolCallId":"q","name":"call_mcp_tool","kind":"other",
                        "rawInput":{"ServerName":"fixture","ToolName":"lookup","Arguments":{}}});
                    assert_eq!(prompt.ask(call).await["optionId"], "deny");
                    prompt.call("conclude_activation", noted("checked")).await;
                    Ok("end_turn")
                }
            }
        });
        let mut approvals = None;
        let planes = Planes::start_with(Some(&agent), &never(), json!({"runnerOrder":admitted}), "risky", |runtime| {
            approvals = Some(runtime.enable_approvals());
        });
        let mut approvals = approvals.unwrap();
        let paths = planes.paths();
        Settings::save_global(&paths, &["approval", "guardian", "model"], json!("faux/faux-1")).unwrap();
        let id = planes.asks("Look up the fixture");
        until("admitted prompt", || agent.log(|log| log.prompts.len() == 1)).await;
        Settings::save_global(&paths, &["principal", "runnerOrder"], current).unwrap();
        hold.notify_one();
        let request = tokio::time::timeout(Duration::from_secs(5), approvals.recv()).await.unwrap();
        let Some(Approval::Asked(request)) = request else { panic!("expected a user question") };
        request.deny(None);
        planes.decided(&id).await;
        // The fixture provider returns plain text, so every consulted Guardian refers to the user.
        let bill = nypi_core::read_model::Economics::over(
            &ReadCache::new(),
            &paths,
            0,
            chrono::Utc::now().timestamp_millis() + 1,
        )
        .unwrap();
        assert_eq!(bill.services.get(&nypi_core::oneshot::ModelService::Guardian).map_or(0, |r| r.calls), expected);
    }
}

/// The guard denies a dangerous permission request and stops a turn reporting actual execution.
#[tokio::test]
async fn a_guard_violation_is_checked_on_execution_and_survives_fallback() {
    let agent = Agent::new(|prompt: Prompt| async move {
        let call = json!({"toolCallId":"x","kind":"execute","name":"run_command","rawInput":{"command":"rm -rf /"}});
        assert_eq!(prompt.ask(call.clone()).await["optionId"], "deny");
        let mut refused = call;
        refused["sessionUpdate"] = json!("tool_call_update");
        refused["status"] = json!("failed");
        prompt.update(refused.clone());
        refused["toolCallId"] = json!("unasked");
        // A nonzero process exit proves that the harness actually launched the command.
        refused["rawOutput"] = json!({"exitCode": 1, "output": "failed"});
        prompt.update(refused);
        prompt.held().await
    });
    let model = native();
    let planes = Planes::start_with(Some(&agent), &model, json!({}), "off", |_| ());
    let id = planes.asks("Check the folder");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: the native way");
    assert!(
        model.requests()[0]
            .messages
            .iter()
            .any(|m| matches!(m, nypi_ai::Message::ToolResult(r) if r.tool_name == "acp_run_command"))
    );
}

/// A Principal's call is judged by the Inspector as NyPi's own loop has it judged, and the
/// question goes when the user's signal stops the turn.
#[tokio::test]
async fn a_call_passes_the_gate_and_its_question_is_withdrawn_with_the_turn() {
    let agent = Agent::new(|prompt: Prompt| async move {
        if prompt.text.contains("User: stop") {
            prompt.call("conclude_activation", noted("stopped")).await;
        } else if prompt.text.contains("<resumption_delta>") {
            prompt.call("conclude_activation", noted("not set")).await;
        } else {
            let schedule = json!({
                "action": "add", "then": "notify", "text": "It was pushed",
                "trigger": { "kind": "command", "command": "git push origin main", "when": "succeeds" },
            });
            let (text, failed) = prompt.call("schedule", schedule).await;
            assert!(failed, "{text}");
            return prompt.held().await;
        }
        Ok("end_turn")
    });
    let approvals: Arc<Mutex<Option<mpsc::UnboundedReceiver<Approval>>>> = Arc::default();
    let planes = Planes::start_with(Some(&agent), &never(), json!({}), "risky", |runtime| {
        *approvals.lock().unwrap() = Some(runtime.enable_approvals());
    });
    let mut approvals = approvals.lock().unwrap().take().unwrap();
    let event = planes.fires("Watch the branch.");
    let asked = tokio::time::timeout(Duration::from_secs(20), approvals.recv()).await.expect("asked").unwrap();
    let Approval::Asked(request) = asked else { panic!("a question") };
    assert_eq!(request.tool, "schedule");
    let user = planes.asks("stop");
    planes.decided(&user).await;
    planes.decided(&event).await;
    assert!(matches!(approvals.recv().await, Some(Approval::Closed { .. })), "withdrawn");
    assert!(nypi_core::schedule::ScheduleStore::new(planes.paths().schedules()).active().is_empty());
}

/// The user's signal stops an event's session, runs in one of its own in the same program, and the
/// stopped session is prompted again with what was decided; what it still says meanwhile, and what
/// it still calls, reaches nothing.
#[tokio::test]
async fn the_users_signal_runs_in_its_own_session_and_the_stopped_one_goes_on() {
    let late: Arc<Mutex<Option<(String, bool)>>> = Arc::default();
    let first: Arc<Mutex<Option<Prompt>>> = Arc::default();
    let agent = Agent::new({
        let (late, first) = (late.clone(), first.clone());
        move |prompt: Prompt| {
            let (late, first) = (late.clone(), first.clone());
            async move {
                if prompt.text.contains("<resumption_delta>") {
                    prompt.say("Reviewed the goals after all.");
                } else if prompt.session == "s1" {
                    prompt.call("goals", json!({ "action": "list" })).await;
                    prompt.say("half a thought");
                    *first.lock().unwrap() = Some(prompt.clone());
                    return prompt.held().await;
                } else {
                    // The stopped session is not quiet yet.
                    let stopped = first.lock().unwrap().clone().unwrap();
                    stopped.say("STALE");
                    assert_eq!(stopped.ask(json!({"toolCallId":"late","kind":"read"})).await["outcome"], "cancelled");
                    let params = json!({ "name": "conclude_activation", "arguments": noted("stale") });
                    let answer = stopped.mcp("tools/call", params).await["result"].clone();
                    let text = answer["content"][0]["text"].as_str().unwrap_or_default().to_string();
                    *late.lock().unwrap() = Some((text, answer["isError"] == true));
                    prompt.say("The flight waits for a date.");
                    prompt.call("conclude_activation", noted("a date is needed")).await;
                }
                Ok("end_turn")
            }
        }
    });
    let planes = Planes::start(Some(&agent), &never(), json!({}));
    let event = planes.fires("Review the goals.");
    until("its step", || first.lock().unwrap().is_some()).await;
    let user = planes.asks("Plan me a flight");
    let (decided, resumed) = (planes.decided(&user).await, planes.decided(&event).await);
    assert!(decided.seq < resumed.seq, "the user's first");
    assert_eq!(resumed.summary, "Reviewed the goals after all.");
    let (text, refused) = late.lock().unwrap().clone().unwrap();
    assert!(refused && text.contains("did not run"), "{text}");
    assert!(!format!("{:?}{:?}", planes.story(&user), planes.story(&event)).contains("STALE"));
    assert_eq!(planes.tools(&event), ["goals"]);
    let suspended = planes.story(&event).into_iter().find_map(|event| match event {
        ActivationEvent::Suspended { by_activation, step_count, .. } => Some((by_activation, step_count)),
        _ => None,
    });
    assert_eq!(suspended, Some((user, 2)), "the call and its result, not the reply that was stopped");
    until("both closed", || agent.log(|log| log.closed == ["s2", "s1"])).await;
    agent.log(|log| {
        assert_eq!((log.launches.len(), log.opened), (1, 2));
        assert_eq!(log.cancelled, ["s1"]);
        assert_eq!(log.prompts.iter().map(|(session, _)| session.as_str()).collect::<Vec<_>>(), ["s1", "s2", "s1"]);
        assert!(log.prompts[2].1.contains("<resumption_delta>") && log.prompts[2].1.contains("Plan me a flight"));
    });
}

/// Stage A: no session is opened, so NyPi's own loop takes the activation whole. The agent is
/// then left alone until its cooldown is over, tried again, and the user told it is back.
#[tokio::test]
async fn an_agent_that_opens_no_session_is_left_alone_and_tried_again() {
    let agent = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("the agent's way")).await;
        Ok("end_turn")
    });
    agent.signed_out.store(true, Ordering::SeqCst);
    let native = native();
    let planes = Planes::start(Some(&agent), &native, json!({ "fallbackCooldownSeconds": 600 }));
    for topic in ["first", "second"] {
        let id = planes.asks(topic);
        let decision = planes.decided(&id).await;
        assert_eq!(
            (decision.disposition.as_str(), decision.model.as_str()),
            ("noted_only: the native way", "faux/faux-1")
        );
    }
    assert_eq!(agent.log(|log| log.opened), 1, "in cooldown it is not tried");
    let warned = planes.alerts(AlertLevel::Warning);
    assert!(warned.len() == 1 && warned[0].message.contains("sign-in required"), "{warned:?}");
    let runner = planes.runner();
    assert!(runner.contains("agy failed 1 time(s)") && runner.contains("in cooldown"), "{runner}");
    assert!(runner.contains("not signed in") && runner.contains("last on faux/faux-1"), "{runner}");

    // The cooldown is followed live: a shorter one is over now.
    write_settings(planes.home.path(), &json!({ "fallbackCooldownSeconds": 0 }));
    let id = planes.asks("still out");
    assert_eq!(planes.decided(&id).await.model, "faux/faux-1");
    assert_eq!(agent.log(|log| log.opened), 2);
    assert_eq!(planes.alerts(AlertLevel::Warning).len(), 1, "said once per outage");
    agent.signed_out.store(false, Ordering::SeqCst);
    let id = planes.asks("back");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: the agent's way");
    let notices = planes.alerts(AlertLevel::Notice);
    assert!(notices.len() == 1 && notices[0].message.contains("agy is serving requests again"), "{notices:?}");
    assert!(planes.runner().starts_with("agy, no failure"));
}

/// A lost prompt may have executed a native tool before its first report. The successor
/// keeps the known read and the user's words, and checks for missing effects.
#[tokio::test]
async fn a_lost_prompt_keeps_its_transcript_even_if_only_a_read_was_reported() {
    let agent = Agent::new(|prompt: Prompt| async move {
        prompt.think("hm");
        prompt.call("goals", json!({ "action": "list" })).await;
        prompt.say("half a reply");
        // The user adds to it just before it fails.
        tokio::time::sleep(Duration::from_millis(200)).await;
        Err("quota exhausted")
    });
    let native = native();
    let planes = Planes::start(Some(&agent), &native, json!({}));
    let id = planes.asks("the flight");
    until("its prompt", || agent.log(|log| log.prompts.len() == 1)).await;
    planes.asks("and the hotel");
    let decision = planes.decided(&id).await;
    assert_eq!(decision.disposition, "noted_only: the native way");
    let request = &native.requests()[0];
    assert!(
        request
            .messages
            .iter()
            .any(|message| matches!(message, Message::ToolResult(result) if result.tool_name == "goals"))
    );
    let asked = users(request);
    assert!(
        asked[0].contains("User: the flight") && asked.iter().any(|text| text.contains("Verify the current state"))
    );
    assert!(native.requests().iter().any(|ctx| users(ctx).iter().any(|text| text.contains("and the hotel"))));
    until("the session closed", || agent.log(|log| log.closed == ["s1"])).await;
    assert!(planes.alerts(AlertLevel::Warning)[0].message.contains("quota exhausted"));
}

/// Stage C1: the call that ends the activation succeeded, and then the agent failed: the
/// activation is done, and no model is asked to say so.
#[tokio::test]
async fn an_agent_that_fails_after_the_last_call_has_finished() {
    let agent = Agent::new(|prompt: Prompt| async move {
        prompt.call("stimulate_chat", told("The backup is fine")).await;
        prompt.say("I hav");
        Err("connection reset")
    });
    let native = never();
    let planes = Planes::start(Some(&agent), &native, json!({}));
    let id = planes.asks("How is the backup?");
    let decision = planes.decided(&id).await;
    assert_eq!(decision.disposition, "stimulated_chat");
    assert_eq!(decision.summary, "Told the user: The backup is fine.");
    assert!(native.requests().is_empty());
    assert_eq!(planes.tools(&id), ["stimulate_chat"]);
    // The agent did fail: the next activation does not wait on it.
    assert!(planes.runner().contains("in cooldown"), "{}", planes.runner());
}

/// Decision D220: an ACP Principal puts a Chairman's decision through the bridge's
/// `ask_chairman` like any NyPi tool: it disposes of the activation, `done` ends it, and no
/// native model is asked; a question handed to `stimulate_chat` is refused there and tells
/// nothing.
#[tokio::test]
async fn an_agent_asks_the_chairman_through_the_bridge() {
    let agent = Agent::new(|prompt: Prompt| async move {
        let question = json!({ "kind": "question", "headline": "Buy it?", "must_convey": [], "ask_user": "Buy it?" });
        prompt.call("stimulate_chat", question).await;
        let asked = json!({ "category": "irreversible_outward", "headline": "The release is ready",
                            "must_convey": ["Tests pass."], "ask_user": "Publish v2 to the public registry?", "done": true });
        prompt.call("ask_chairman", asked).await;
        Ok("end_turn")
    });
    let native = never();
    let planes = Planes::start(Some(&agent), &native, json!({}));
    let id = planes.asks("Is the release ready?");
    let decision = planes.decided(&id).await;
    assert_eq!(decision.disposition, "stimulated_chat, asked_chairman");
    assert_eq!(decision.summary, "Told the user: The release is ready.");
    assert!(native.requests().is_empty());
    assert_eq!(planes.tools(&id), ["stimulate_chat", "ask_chairman"]);
    let refused = planes.story(&id).into_iter().any(
        |event| matches!(event, ActivationEvent::ToolResult { tool, is_error: true, .. } if tool == "stimulate_chat"),
    );
    assert!(refused, "stimulate_chat has no question");
}

/// Stage C2: it had started a task and then failed: NyPi's own loop goes on from what was done,
/// told so, and does not start it again.
#[tokio::test]
async fn an_agent_that_fails_half_way_leaves_what_it_did() {
    let agent = Agent::new(|prompt: Prompt| async move {
        prompt.think("a task first");
        let (text, failed) = prompt.call("start_task", a_task()).await;
        assert!(!failed, "{text}");
        prompt.think("and now");
        Err("overloaded")
    });
    let native = native();
    let planes = Planes::start(Some(&agent), &native, json!({}));
    let id = planes.asks("How is the backup?");
    let decision = planes.decided(&id).await;
    assert_eq!(decision.disposition, "noted_only: the native way");
    assert_eq!(decision.tasks_touched.len(), 1, "one task: {decision:?}");
    assert_eq!(planes.tools(&id), ["start_task", "conclude_activation"]);
    let request = &native.requests()[0];
    let kinds: Vec<&str> = request
        .messages
        .iter()
        .map(|message| match message {
            Message::User(_) => "user",
            Message::Assistant(reply) => {
                assert!(!reply.content.is_empty(), "no empty reply is left");
                assert_eq!(reply.tool_calls()[0].name, "start_task");
                "call"
            }
            Message::ToolResult(result) => {
                assert_eq!(result.tool_name, "start_task");
                "result"
            }
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["user", "call", "result", "user"]);
    let handover = users(request).pop().unwrap();
    assert!(handover.contains("overloaded") && handover.contains("Do not make a call again"), "{handover}");
}

/// A turn-level limit or RPC error in P0 leaves the suspended activation on its own warm thread.
#[tokio::test]
async fn a_failed_sibling_preserves_the_review_session() {
    for ending in [Ok("max_tokens"), Ok("max_turn_requests"), Ok("quota_exceeded"), Err("turn error")] {
        let agent = Agent::new(move |prompt: Prompt| async move {
            if prompt.session == "s1" {
                if prompt.text.contains("<resumption_delta>") {
                    prompt.call("conclude_activation", noted("review finished")).await;
                    return Ok("end_turn");
                }
                prompt.call("goals", json!({ "action": "list" })).await;
                return prompt.held().await;
            }
            prompt.call("conclude_activation", noted("a date is needed")).await;
            ending
        });
        let native = never();
        let planes = Planes::start(Some(&agent), &native, json!({}));
        let review =
            planes.chat.principal().wake(Trigger::Idle { why: "manual".into(), digest: String::new() }).unwrap();
        until("its step", || planes.tools(&review) == ["goals"]).await;
        let user = planes.asks("Plan me a flight");
        assert_eq!(planes.decided(&user).await.disposition, "noted_only: a date is needed");
        assert_eq!(planes.decided(&review).await.disposition, "noted_only: review finished");
        agent.log(|log| assert_eq!((log.launches.len(), log.opened), (1, 2)));
        assert!(native.requests().is_empty());
    }
}

/// The same when the program ends while the activation waits, with nothing else wrong: that it is
/// gone is found when the activation comes back.
#[tokio::test]
async fn a_program_gone_while_an_activation_waited_does_not_lose_it() {
    let mut agent = Agent::new(|prompt: Prompt| async move {
        if prompt.session == "s1" {
            prompt.call("goals", json!({ "action": "list" })).await;
            return prompt.held().await;
        }
        prompt.call("conclude_activation", noted("seen")).await;
        Ok("end_turn")
    });
    agent.ends_after = Some(2);
    let native = native();
    let planes = Planes::start(Some(&agent), &native, json!({}));
    let event = planes.fires("Review the goals.");
    until("its step", || planes.tools(&event) == ["goals"]).await;
    let user = planes.asks("Plan me a flight");
    assert_eq!(planes.decided(&user).await.disposition, "noted_only: seen");
    assert_eq!(planes.decided(&event).await.disposition, "noted_only: the native way");
    let request = &native.requests()[0];
    assert!(request.messages.iter().any(|message| matches!(message, Message::ToolResult(_))), "its steps are kept");
    // The resumption and the handover both reach the successor, in that order.
    let messages = users(request);
    assert!(messages[..messages.len() - 1].iter().any(|text| text.contains("<resumption_delta>")));
    assert!(messages.last().unwrap().contains("Verify the current state"));
    assert_eq!(agent.log(|log| log.launches.len()), 1);
}

/// With the fallback off a failed activation ends as one whose model failed (decision D104), and
/// no cooldown keeps the next one from the agent.
#[tokio::test]
async fn without_the_fallback_the_activation_fails_and_says_so() {
    let agent = Agent::new(|_: Prompt| async move { Err("quota exhausted") });
    let native = never();
    let planes = Planes::start(Some(&agent), &native, json!({ "fallbackToNative": false }));
    let id = planes.asks("How is the backup?");
    let decision = planes.decided(&id).await;
    assert!(decision.disposition == "error" && decision.summary.contains("quota exhausted"), "{decision:?}");
    agent.signed_out.store(true, Ordering::SeqCst);
    let id = planes.asks("And now?");
    let decision = planes.decided(&id).await;
    assert!(decision.disposition == "error" && decision.summary.contains("not signed in"), "{decision:?}");
    assert_eq!(agent.log(|log| log.opened), 2);
    assert!(native.requests().is_empty());
}

/// A scripted Principal given no connection never reaches an agent, though `agy` is the default;
/// and `native` keeps a connection given unused, read at the start of each activation.
#[tokio::test]
async fn a_scripted_principal_starts_no_agent_and_the_runner_is_followed_live() {
    let native = native();
    let planes = Planes::start(None, &native, json!({}));
    let id = planes.asks("Hello");
    assert_eq!(planes.decided(&id).await.model, "faux/faux-1");
    assert!(planes.alerts(AlertLevel::Warning).is_empty(), "nothing was tried, so nothing failed");

    let agent = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("the agent's way")).await;
        Ok("end_turn")
    });
    let planes = Planes::start(Some(&agent), &native, json!({ "runner": "native" }));
    let id = planes.asks("Hello");
    assert_eq!(planes.decided(&id).await.model, "faux/faux-1");
    assert!(agent.log(|log| log.launches.is_empty()));
    assert!(planes.runner().starts_with("NyPi's own loop"));
    write_settings(planes.home.path(), &json!({ "runner": "auto" }));
    let id = planes.asks("Hello again");
    assert_eq!(planes.decided(&id).await.model, "agy/played-pro");
}

/// The user's image goes to an agent that said at `initialize` it takes images as ACP's own
/// `image` block, after the words that name it (decision D141); to one that said nothing, the
/// words alone, which give its vault path.
#[tokio::test]
async fn the_users_image_goes_as_an_image_only_to_an_agent_that_takes_them() {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend((0u8..64).map(|n| n.wrapping_mul(29)));
    let encoded = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(&png)
    };
    for takes_images in [true, false] {
        let mut agent = Agent::new(|prompt: Prompt| async move {
            prompt.call("conclude_activation", noted("looked")).await;
            Ok("end_turn")
        });
        agent.takes_images = takes_images;
        let planes = Planes::start(Some(&agent), &never(), json!({}));
        let vault = nypi_vault::vault::Vault::open(&planes.paths().vault()).unwrap();
        let shot = nypi_core::attachments::store(&vault, "shot.png", &png).unwrap();
        let id = planes.chat.principal().wake(signal("What is this?").with_attachments(vec![shot])).unwrap();
        assert_eq!(planes.decided(&id).await.disposition, "noted_only: looked");
        agent.log(|log| {
            let blocks = log.blocks[0].as_array().unwrap();
            let text = blocks[0]["text"].as_str().unwrap();
            assert!(text.contains("User: What is this?"), "{text}");
            assert!(text.contains("vault path attachments/shot.png"), "{text}");
            assert!(!text.contains(&encoded), "no base64 in the words");
            let images: Vec<&Value> = blocks.iter().filter(|block| block["type"] == "image").collect();
            match takes_images {
                true => {
                    assert_eq!(images.len(), 1, "{blocks:?}");
                    assert_eq!(
                        (images[0]["mimeType"].as_str(), images[0]["data"].as_str()),
                        (Some("image/png"), Some(encoded.as_str()))
                    );
                }
                false => assert_eq!(blocks.len(), 1, "the words alone: {blocks:?}"),
            }
        });
    }
}

/// A later executor is a new dispatch. Keep the order admitted for this activation while
/// checking that the user still allows the chosen executor after an earlier harness refuses.
#[tokio::test]
async fn a_principal_handoff_rechecks_native_permission_before_spending() {
    for (admitted, current, expect_native) in [
        (json!(["agy", "native", "codex"]), json!(["agy", "codex"]), false),
        (json!(["agy", "codex"]), json!(["agy", "native", "codex"]), false),
        (json!(["agy", "native", "codex"]), json!(["agy", "native", "codex"]), true),
    ] {
        let hold = Arc::new(Notify::new());
        let first = Agent::new({
            let hold = hold.clone();
            move |_| {
                let hold = hold.clone();
                async move {
                    hold.notified().await;
                    Ok("quota_exceeded")
                }
            }
        });
        let second = Agent::new(|prompt: Prompt| async move {
            prompt.call("conclude_activation", noted("second harness")).await;
            Ok("end_turn")
        });
        let (a, b) = (first.connector(), second.connector());
        let connect: AcpConnector = Arc::new(move |launch| if launch.program == "agy" { a(launch) } else { b(launch) });
        let model = native();
        let planes = Planes::with_connector(Some(connect), &model, json!({"runnerOrder":admitted}), "off", |_| ());
        let id = planes.asks("Check the fixture");
        until("the first prompt", || first.log(|log| !log.prompts.is_empty())).await;
        Settings::save_global(&planes.paths(), &["principal", "runnerOrder"], current).unwrap();
        hold.notify_one();
        let decision = planes.decided(&id).await;
        assert_eq!(!model.requests().is_empty(), expect_native, "native calls for {}", decision.disposition);
        assert_eq!(
            decision.disposition,
            if expect_native { "noted_only: the native way" } else { "noted_only: second harness" }
        );
    }
}

/// An answered quota refusal before tool use sends one activation to the next configured
/// harness. Each session negotiates its own model and the native provider stays idle.
#[tokio::test]
async fn an_ordered_principal_tries_the_second_harness_with_its_own_model() {
    let first = Agent::new(|_| async { Ok("quota_exceeded") });
    let second = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("second harness")).await;
        Ok("end_turn")
    });
    let catalog = json!({"currentModelId":"base","availableModels":[{"modelId":"first"},{"modelId":"second"}]});
    *first.models.lock().unwrap() = Some(catalog.clone());
    *second.models.lock().unwrap() = Some(catalog);
    let (a, b) = (first.connector(), second.connector());
    let connect: AcpConnector = Arc::new(move |launch| if launch.program == "agy" { a(launch) } else { b(launch) });
    let native = never();
    let config = json!({"runnerOrder":["agy","codex"],"runnerModels":{"agy":"first","codex":"second"}});
    let planes = Planes::with_connector(Some(connect), &native, config, "off", |_| ());
    let id = planes.asks("Use the available executor");
    let decision = planes.decided(&id).await;
    assert_eq!(decision.disposition, "noted_only: second harness");
    first.log(|log| assert_eq!(log.models_set, ["first"]));
    second.log(|log| assert_eq!(log.models_set, ["second"]));
    assert!(native.requests().is_empty());
}

/// A joined user request can already have reached a native retry. A clean handoff still owes
/// that request to the next harness, exactly once and in its original position.
#[tokio::test]
async fn a_clean_principal_handoff_preserves_input_consumed_by_a_native_retry() {
    use nypi_ai::providers::faux::FauxStep;
    let release = Arc::new(Notify::new());
    let mut transient = FauxResponse::error("Stream error: error decoding response body");
    transient.steps.push(FauxStep::Hold(release.clone()));
    let native = FauxProvider::new(vec![transient, FauxResponse::error("unknown model for this request")]);
    let next = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("handled")).await;
        Ok("end_turn")
    });
    let planes = Planes::start(Some(&next), &native, json!({"runnerOrder":["native","codex"]}));
    let id = planes.asks("Review the main report");
    until("in-flight native request", || !native.requests().is_empty()).await;
    planes.asks("Also review the appendix");
    until("accepted join", || planes.story(&id).iter().any(|e| matches!(e, ActivationEvent::Joined { .. }))).await;
    release.notify_one();
    let decision = planes.decided(&id).await;
    assert_eq!(decision.disposition, "noted_only: handled");
    let requests = native.requests();
    assert_eq!(requests.len(), 2, "initial request and a provider retry");
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|m| matches!(m, Message::User(u) if text_of(&u.content).contains("Also review the appendix")))
    );
    next.log(|log| {
        assert_eq!(log.prompts.len(), 1);
        let prompt = &log.prompts[0].1;
        assert_eq!(prompt.matches("Also review the appendix").count(), 1, "joined request lost in the handoff");
        assert!(prompt.find("Review the main report").unwrap() < prompt.find("Also review the appendix").unwrap());
    });
}

/// A model error after a suspension cannot turn an earlier native tool call into a fresh task.
#[tokio::test]
async fn a_native_principal_keeps_prior_tool_dispatches_across_suspension() {
    use nypi_ai::providers::faux::FauxStep;
    let native = FauxProvider::answering(|ctx| {
        // The schedule has already used a tool when the user's P0 interrupts it.
        let input = users(ctx);
        let original = input.first().map(String::as_str).unwrap_or_default();
        // The radar may mention the suspended task in the P0; only its opening trigger owns it.
        if original.contains("[Schedule") && original.contains("Review the archived report") {
            if input.last().is_some_and(|message| message.contains("<resumption_delta>")) {
                return Some(FauxResponse::error("unknown model after resume"));
            }
            if ctx.messages.iter().any(|m| matches!(m, Message::ToolResult(_))) {
                let mut pending = FauxResponse::text("never delivered");
                pending.steps.insert(0, FauxStep::Hold(Arc::new(Notify::new())));
                return Some(pending);
            }
            return Some(FauxResponse::tool_call("before", "goals", json!({"action":"list"})));
        }
        Some(match ctx.messages.last() {
            Some(Message::User(_)) => FauxResponse::tool_call("urgent", "conclude_activation", noted("answered")),
            _ => FauxResponse::text("Answered."),
        })
    });
    let next = Agent::new(|prompt: Prompt| async move {
        prompt.call("conclude_activation", noted("replayed")).await;
        Ok("end_turn")
    });
    let planes = Planes::start(Some(&next), &native, json!({"runnerOrder":["native","codex"]}));
    let scheduled = planes.fires("Review the archived report");
    until("native tool finished", || native.requests().len() >= 2).await;
    let user = planes.asks("Answer this first");
    planes.decided(&user).await;
    let decision = planes.decided(&scheduled).await;
    assert!(next.log(|log| log.prompts.is_empty()), "a fresh session received previously dispatched work");
    assert_eq!(decision.disposition, "error", "{decision:?}");
}

/// Exercise app-server frames through the real adapter, Inspector, loopback MCP and journal.
#[tokio::test]
async fn codex_principal_uses_its_session_bridge_and_a_native_command() {
    let connect: AcpConnector = Arc::new(|mut launch| {
        launch.program = "node".into();
        launch.codex = Some(nypi_core::acp::CodexMode::Principal);
        launch.args =
            vec![concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/app-server.mjs").into(), "principal".into()];
        nypi_core::acp::connect(launch)
    });
    let native = never();
    let planes = Planes::with_connector(Some(connect), &native, json!({"runnerOrder":["codex"]}), "off", |_| ());
    let id = planes.asks("Check both tools");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: checked both tools");
    assert_eq!(planes.tools(&id), ["acp_commandExecution", "conclude_activation"]);
    assert!(native.requests().is_empty());
}

/// A successful manual account check releases the failed harness on the next activation.
#[tokio::test]
async fn a_live_principal_tries_the_account_after_a_successful_self_check() {
    let down = Arc::new(AtomicBool::new(true));
    let refusing = down.clone();
    let first = Agent::new(move |p: Prompt| {
        let down = refusing.load(Ordering::SeqCst);
        async move {
            if down {
                return Ok("quota_exceeded");
            }
            p.call("conclude_activation", noted("account restored")).await;
            Ok("end_turn")
        }
    });
    let alternate = Agent::new(|p: Prompt| async move {
        p.call("conclude_activation", noted("alternate")).await;
        Ok("end_turn")
    });
    let (a, b) = (first.connector(), alternate.connector());
    let connect: AcpConnector = Arc::new(move |launch| if launch.program == "agy" { a(launch) } else { b(launch) });
    let native = never();
    let planes = Planes::with_connector(Some(connect), &native, json!({"runnerOrder":["agy","codex"]}), "off", |_| ());
    let id = planes.asks("First task");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: alternate");
    down.store(false, Ordering::SeqCst);
    nypi_core::acp_worker::HarnessCheck::record(&planes.paths(), "agy".into(), true, Some(true)).unwrap();
    let id = planes.asks("Task after successful self-check");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: account restored");
    assert_eq!(first.log(|log| log.prompts.len()), 2);
    assert_eq!(alternate.log(|log| log.prompts.len()), 1);
    assert!(native.requests().is_empty());
}

/// Recovery needs a real successful prompt. Opening the next session cannot clear an outage.
#[tokio::test]
async fn principal_account_refusals_follow_both_orders_and_recover() {
    for (first_name, second_name) in [("agy", "codex"), ("codex", "agy")] {
        let down = Arc::new(AtomicBool::new(true));
        let refusing = down.clone();
        let mut first = Agent::new(move |p: Prompt| {
            let down = refusing.load(Ordering::SeqCst);
            async move {
                if down {
                    if first_name == "codex" {
                        return Ok("authentication_required");
                    }
                    p.say("⚠ Your AI credits balance is too low to continue.");
                } else {
                    p.call("conclude_activation", noted("recovered")).await;
                }
                Ok("end_turn")
            }
        });
        first.metered = false;
        let second = Agent::new(|p: Prompt| async move {
            p.call("conclude_activation", noted("alternate")).await;
            Ok("end_turn")
        });
        let (a, b) = (first.connector(), second.connector());
        let connect: AcpConnector =
            Arc::new(move |launch| if launch.program == first_name { a(launch) } else { b(launch) });
        let config = json!({"runnerOrder":[first_name,second_name]});
        let native = never();
        let planes = Planes::with_connector(Some(connect), &native, config, "off", |_| ());
        for n in 0..3 {
            if n == 2 {
                down.store(false, Ordering::SeqCst);
                Settings::save_global(&planes.paths(), &["principal", "fallbackCooldownSeconds"], json!(0)).unwrap();
            }
            let id = planes.asks("Check the report");
            assert_eq!(
                planes.decided(&id).await.disposition,
                if n == 2 { "noted_only: recovered" } else { "noted_only: alternate" }
            );
        }
        let alerts = planes.alerts(AlertLevel::Warning);
        assert_eq!(alerts.iter().filter(|alert| alert.message.contains("is unavailable")).count(), 1);
        assert!(alerts.iter().any(|alert| alert.message.contains(second_name)));
        assert_eq!(first.log(|log| log.prompts.len()), 2);
        assert_eq!(second.log(|log| log.prompts.len()), 2);
        assert!(native.requests().is_empty());
    }
}

/// A harness that could not build its executor said so as its whole reply: a failure, never a
/// turn that is done. Its session is closed, and NyPi's own loop takes the activation over, told
/// why.
#[tokio::test]
async fn an_executor_failure_banner_fails_the_turn_and_closes_its_session() {
    let agent = Agent::new(|prompt: Prompt| async move {
        prompt.say("\u{26A0} failed to construct executor: sandbox profile missing");
        Ok("end_turn")
    });
    let native = native();
    let planes = Planes::start(Some(&agent), &native, json!({}));
    let id = planes.asks("How is the backup?");
    assert_eq!(planes.decided(&id).await.disposition, "noted_only: the native way");
    let handover = users(&native.requests()[0]).pop().unwrap();
    assert!(handover.contains("failed to construct executor: sandbox profile missing"), "{handover}");
    until("its session closed", || agent.log(|log| log.closed.contains(&"s1".to_string()))).await;
}
