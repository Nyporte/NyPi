//! Tasks carried out by an ACP coding agent, and the approvals every worker goes through
//! (decision D109), against an agent played in memory: the protocol's messages as the
//! Antigravity CLI sends them, with no program installed, no network, and no paid tokens. A
//! task runs and is recorded as NyPi's own are (ledger, session, `[tN]`, evidence, report); a
//! send-back goes on in the same agent session; the guard refuses what never runs before anyone
//! is asked; a question nobody answers is refused when its time runs out, and one the task
//! stopped is withdrawn; an agent that cannot start leaves the task to NyPi's own worker. The
//! approval reviewer answers first, and fails closed.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nypi_agent::ToolGate;
use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_ai::{Message, ModelRegistry, text_of};
use nypi_core::acp::{AcpConnection, AcpConnector, AcpLaunch};
use nypi_core::config::{AcpAgentSettings, Paths, Settings, WorkerRunner};
use nypi_core::guardian::{ApprovalOrigin, ExternalApprovalRequest, Guardian, GuardianSettings, GuardianSetup, Risk};
use nypi_core::inspector::{Approval, ApprovalSettings, ExternalDecision, Guard, Inspector};
use nypi_core::ledger::{Ledger, TaskId};
use nypi_core::place::Focus;
use nypi_core::pulse::PulseSource;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use nypi_core::status::StatusKind;
use nypi_core::task_pool::{TaskBrief, TaskPool};
use nypi_core::worker::{WorkerEvent, WorkerHandle};
use nypi_node::AcpIncoming;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot};

const SECRET: &str = "tok-4f9a-very-secret";

/// One thing the played agent does while a prompt runs.
#[derive(Clone)]
enum Step {
    Update(Value),
    /// Ask `session/request_permission` about this tool call and wait for the answer.
    Ask(Value),
    /// Wait, unless the prompt is cancelled meanwhile.
    Sleep(u64),
    /// Only an acknowledged mid-turn steer releases this prompt.
    WaitForSteer(Arc<Notify>),
    End(&'static str),
    /// The agy account notice has no model usage.
    RefusedBeforeInference,
    /// Answer the prompt with a JSON-RPC error, staying alive.
    Fail(&'static str),
}

/// A cancel the played agent keeps until its next prompt, so one sent while it waits on a
/// question is not missed.
#[derive(Default)]
struct Cancel {
    flag: std::sync::atomic::AtomicBool,
    notify: Notify,
}

#[derive(Default)]
struct Log {
    sessions: usize,
    /// `session/new` requests, failed ones included.
    new_asked: usize,
    /// `session/set_config_option` and `session/set_model`, as (what, value).
    set: Vec<(String, String)>,
    prompts: Vec<String>,
    /// Each prompt's blocks, whole.
    blocks: Vec<Value>,
    answers: Vec<Value>,
    cancels: usize,
    launches: Vec<AcpLaunch>,
}

#[derive(Clone, Default)]
struct Agent {
    prompts: Arc<Mutex<VecDeque<Vec<Step>>>>,
    log: Arc<Mutex<Log>>,
    /// Held by every connection that is up, as a node's session is.
    held: Arc<()>,
    /// What `session/new` answers besides the id; the played model alone without it.
    session: Arc<Mutex<Option<Value>>>,
    /// How many `session/new` fail for a moment before one opens.
    passing_failures: Arc<AtomicUsize>,
    /// It says at `initialize` that it takes images in a prompt.
    takes_images: bool,
    steering: Option<Arc<Notify>>,
}

impl Agent {
    fn new(prompts: Vec<Vec<Step>>) -> Agent {
        Agent { prompts: Arc::new(Mutex::new(prompts.into())), ..Default::default() }
    }

    fn connector(&self) -> AcpConnector {
        let agent = self.clone();
        Arc::new(move |launch: AcpLaunch| {
            let agent = agent.clone();
            Box::pin(async move {
                agent.log.lock().unwrap().launches.push(launch);
                let (say, incoming) = mpsc::unbounded_channel();
                let (outgoing, heard) = mpsc::unbounded_channel();
                let behind = agent.held.clone();
                tokio::spawn(agent.serve(heard, say));
                Ok(AcpConnection {
                    incoming: nypi_node::AcpInput::Registered(incoming),
                    outgoing,
                    mcp_servers: Vec::new(),
                    behind: Box::new(behind),
                })
            })
        })
    }

    async fn serve(self, mut lines: mpsc::UnboundedReceiver<String>, say: mpsc::UnboundedSender<AcpIncoming>) {
        let (out, mut said) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            while let Some(line) = said.recv().await {
                if say.send(AcpIncoming::Line(line.to_string())).is_err() {
                    break;
                }
            }
        });
        let waiting: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>> = Arc::default();
        let cancelled = Arc::new(Cancel::default());
        while let Some(line) = lines.recv().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let id = message["id"].clone();
            match message["method"].as_str() {
                Some("initialize") => {
                    let mut result = json!({"protocolVersion":1,"agentInfo":{"name":"played","version":"1"}});
                    if self.takes_images {
                        result["agentCapabilities"] = json!({ "promptCapabilities": { "image": true } });
                    }
                    if self.steering.is_some() {
                        result["agentCapabilities"]["_meta"]["nypiSteer"] = json!(true);
                    }
                    let _ = out.send(json!({"jsonrpc":"2.0","id":id,"result":result}));
                }
                Some("_nypi/steer") => {
                    assert_eq!(message["params"]["prompt"][0]["text"], "also check the count");
                    let _ = out.send(json!({"jsonrpc":"2.0","id":id,"result":{}}));
                    self.steering.as_ref().unwrap().notify_one();
                }
                Some("session/new") => {
                    self.log.lock().unwrap().new_asked += 1;
                    if self
                        .passing_failures
                        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
                        .is_ok()
                    {
                        let _ = out.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"Failed to start Antigravity conversation"}}));
                        continue;
                    }
                    let n = {
                        let mut log = self.log.lock().unwrap();
                        log.sessions += 1;
                        log.sessions
                    };
                    let mut result = self
                        .session
                        .lock()
                        .unwrap()
                        .clone()
                        .unwrap_or_else(|| json!({"models":{"currentModelId":"played-model"}}));
                    result["sessionId"] = json!(format!("s{n}"));
                    let _ = out.send(json!({"jsonrpc":"2.0","id":id,"result":result}));
                }
                Some(method @ ("session/set_config_option" | "session/set_model")) => {
                    let params = &message["params"];
                    let set = match method {
                        "session/set_model" => {
                            ("model id".to_string(), params["modelId"].as_str().unwrap_or_default().to_string())
                        }
                        _ => (
                            params["configId"].as_str().unwrap_or_default().to_string(),
                            params["value"].as_str().unwrap_or_default().to_string(),
                        ),
                    };
                    self.log.lock().unwrap().set.push(set);
                    let _ = out.send(json!({"jsonrpc":"2.0","id":id,"result":{}}));
                }
                Some("session/prompt") => {
                    let text = message["params"]["prompt"][0]["text"].as_str().unwrap_or_default().to_string();
                    let mut log = self.log.lock().unwrap();
                    log.prompts.push(text);
                    log.blocks.push(message["params"]["prompt"].clone());
                    drop(log);
                    let steps = self.prompts.lock().unwrap().pop_front().unwrap_or_else(|| vec![Step::End("end_turn")]);
                    let session = message["params"]["sessionId"].clone();
                    tokio::spawn(play(
                        steps,
                        id,
                        session,
                        out.clone(),
                        waiting.clone(),
                        cancelled.clone(),
                        self.log.clone(),
                    ));
                }
                Some("session/cancel") => {
                    self.log.lock().unwrap().cancels += 1;
                    cancelled.flag.store(true, Ordering::SeqCst);
                    cancelled.notify.notify_waiters();
                }
                Some(_) => {}
                None => {
                    let key = id.as_str().unwrap_or_default().to_string();
                    if let Some(sender) = waiting.lock().unwrap().remove(&key) {
                        let _ = sender.send(message["result"].clone());
                    }
                }
            }
        }
    }
}

async fn play(
    steps: Vec<Step>,
    id: Value,
    session: Value,
    out: mpsc::UnboundedSender<Value>,
    waiting: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    cancelled: Arc<Cancel>,
    log: Arc<Mutex<Log>>,
) {
    cancelled.flag.store(false, Ordering::SeqCst);
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    let end = |stop: &str| json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":stop,"usage":{"inputTokens":120,"outputTokens":30,"cachedReadTokens":900,"cachedWriteTokens":0}}});
    for step in steps {
        match step {
            Step::Update(update) => {
                let _ = out.send(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,"update":update}}),
                );
            }
            Step::Ask(call) => {
                let key = format!("p-{}", ASKED.fetch_add(1, Ordering::SeqCst));
                let (sender, answer) = oneshot::channel();
                waiting.lock().unwrap().insert(key.clone(), sender);
                let options = json!([{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"always","name":"Always","kind":"allow_always"},{"optionId":"deny","name":"Deny","kind":"reject_once"}]);
                let _ = out.send(json!({"jsonrpc":"2.0","id":key,"method":"session/request_permission","params":{"sessionId":session,"toolCall":call,"options":options}}));
                let answered = answer.await.unwrap_or(Value::Null);
                log.lock().unwrap().answers.push(answered);
            }
            Step::Sleep(ms) => {
                let notified = cancelled.notify.notified();
                if cancelled.flag.load(Ordering::SeqCst) {
                    let _ = out.send(end("cancelled"));
                    return;
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
                    _ = notified => {
                        let _ = out.send(end("cancelled"));
                        return;
                    }
                }
            }
            Step::WaitForSteer(signal) => signal.notified().await,
            Step::RefusedBeforeInference => {
                let _ = out.send(json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
                return;
            }
            Step::End(stop) => {
                let _ = out.send(end(stop));
                return;
            }
            Step::Fail(message) => {
                let _ = out.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":message}}));
                return;
            }
        }
    }
}

fn thought(text: &str) -> Step {
    Step::Update(json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":text}}))
}

fn said(text: &str) -> Step {
    Step::Update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}))
}

/// A tool call as agy announces it: its own name and arguments besides the protocol's fields.
fn call(id: &str, name: &str, kind: &str, input: Value, path: Option<&Path>) -> Value {
    let locations: Vec<Value> = path.map(|p| json!({"path": p})).into_iter().collect();
    json!({"sessionUpdate":"tool_call","toolCallId":id,"name":name,"args":input,"rawInput":input,"kind":kind,"title":format!("{name} call"),"status":"in_progress","locations":locations})
}

fn done(id: &str, output: &str) -> Step {
    Step::Update(
        json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"completed","rawOutput":{"output":output}}),
    )
}

fn failed(id: &str) -> Step {
    Step::Update(json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"failed"}))
}

struct Setup {
    home: tempfile::TempDir,
    work: tempfile::TempDir,
    pool: TaskPool,
    /// The owning runtime can join background reflections after a worker settles.
    owner: WorkerHandle,
    events: mpsc::UnboundedReceiver<WorkerEvent>,
    approvals: mpsc::UnboundedReceiver<Approval>,
    alerts: Arc<Mutex<Vec<String>>>,
}

/// A conversation's worker on a scripted model, whose tasks go to the played agent when
/// `connector` is given; `settings` are the user's own.
fn setup(connector: Option<AcpConnector>, faux: &FauxProvider, settings: Value) -> Setup {
    setup_in(tempfile::tempdir().unwrap(), connector, faux, settings)
}

/// A fresh pool over an existing home's recorded checks, as when the hub restarts.
fn setup_in(home: tempfile::TempDir, connector: Option<AcpConnector>, faux: &FauxProvider, settings: Value) -> Setup {
    let work = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    nypi_vault::secrets::SecretStore::open(home.path())
        .unwrap()
        .set(&nypi_vault::secrets::Handle::parse("api/main").unwrap(), SECRET)
        .unwrap();
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(Paths { home: home.path().to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::New,
        acp: connector,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    let (approver, approvals) = mpsc::unbounded_channel();
    runtime.inspector().set_approver(approver);
    let vault = runtime.vault().cloned();
    let alerts: Arc<Mutex<Vec<String>>> = Arc::default();
    if let Some(mut raised) = runtime.take_alerts() {
        let alerts = alerts.clone();
        tokio::spawn(async move {
            while let Some(alert) = raised.recv().await {
                alerts.lock().unwrap().push(alert.message);
            }
        });
    }
    let (worker, events) = nypi_core::worker::spawn(runtime);
    let pool = TaskPool::new(worker.clone(), 4, vault);
    Setup { home, work, pool, owner: worker, events, approvals, alerts }
}

/// The settlement of a task, waiting for it.
async fn settled(
    events: &mut mpsc::UnboundedReceiver<WorkerEvent>,
) -> (nypi_core::ledger::TaskId, Result<nypi_core::runtime::RunOutcome, String>) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("in time").expect("open");
        if let WorkerEvent::Settled { task, text, outcome, .. } = event {
            return (task.unwrap_or(nypi_core::ledger::TaskId(text)), outcome);
        }
    }
}

fn brief(topic: &str) -> TaskBrief {
    TaskBrief { topic: topic.into(), spawned_by_activation: Some("a-1".into()), ..Default::default() }
}

#[tokio::test]
async fn an_agent_task_is_recorded_reviewed_and_continued_like_natives() {
    let faux = FauxProvider::new(vec![]);
    let agent = Agent::new(vec![]);
    let mut s = setup(Some(agent.connector()), &faux, json!({}));
    let target = s.work.path().join("a.txt");
    let write = json!({ "Path": target, "Content": "hi" });
    *agent.prompts.lock().unwrap() = VecDeque::from(vec![
        vec![
            thought("Writing the file."),
            said("I will write a.txt."),
            Step::Update(call("c1", "write_file", "edit", write.clone(), Some(&target))),
            Step::Ask(
                json!({ "toolCallId": "c1", "name": "write_file", "kind": "edit", "title": "File a.txt", "rawInput": write, "locations": [{ "path": target }] }),
            ),
            done("c1", &format!("wrote a.txt with {SECRET}")),
            said("Done: wrote a.txt [t1]"),
            Step::End("end_turn"),
        ],
        vec![
            Step::Update(call("c2", "run_command", "execute", json!({ "CommandLine": "cat a.txt" }), None)),
            done("c2", "hi"),
            said("Done: a.txt holds hi [t2]"),
            Step::End("end_turn"),
        ],
    ]);
    // The user allows the write when asked.
    let answering = tokio::spawn(async move {
        while let Some(approval) = s.approvals.recv().await {
            if let Approval::Asked(request) = approval {
                assert!(request.reason.contains("[agy]"), "the question says who asks: {}", request.reason);
                assert!(request.reason.contains("Denied if not answered within 180 s"), "{}", request.reason);
                request.approve();
            }
        }
    });
    let task_brief = TaskBrief { done_when: "a.txt exists".into(), ..brief("Write a.txt") };
    let started = s.pool.start(task_brief, PulseSource::module("test"), None).await.unwrap();
    assert_eq!(started.runner, WorkerRunner::Acp("agy".into()), "the default runner takes it");
    // The agent and the model its session named (decision D144).
    let described = s.pool.describe(Some(&started.task.0));
    assert!(described.contains("(carried out by agy/played-model)"), "{described}");
    let (task, outcome) = settled(&mut s.events).await;
    let outcome = outcome.unwrap();
    assert_eq!(outcome.status.kind, StatusKind::Done, "{:?}", outcome.status);
    assert_eq!(
        agent.log.lock().unwrap().answers[0],
        json!({ "outcome": { "outcome": "selected", "optionId": "allow" } })
    );
    let review = s.pool.settled(&task, &Ok(outcome.clone())).unwrap();

    // The harness, not the agent, wrote the report, the session, and the references.
    let workspace = review.workspace.clone().expect("a workspace");
    let report = std::fs::read_to_string(s.home.path().join("vault").join(&workspace).join("report.md")).unwrap();
    assert!(report.contains("wrote a.txt [t1]"), "{report}");
    let paths = Paths { home: s.home.path().to_path_buf() };
    let record = Ledger::new(paths.ledger()).get(&review.task).expect("in the ledger");
    let session = std::fs::read_to_string(record.session_path.expect("a session file")).unwrap();
    assert!(!session.contains(SECRET), "what the agent printed is scrubbed before it is kept");
    let steps =
        nypi_core::evidence::task_steps(&nypi_core::read_model::ReadCache::new(), &paths, &review.task).unwrap();
    let step = &steps.steps[0];
    assert_eq!((step.reference.as_str(), step.tool.as_str(), step.kind.as_deref()), ("t1", "write_file", Some("edit")));
    let manifest = nypi_core::evidence::manifest(&steps, &report);
    assert!(manifest.unchecked_change(), "a write nothing looked at afterwards is flagged, by its ACP kind");
    let usage = outcome.new_messages.iter().rev().find_map(|m| match m {
        Message::Assistant(reply) => Some(reply.usage.clone()),
        _ => None,
    });
    assert_eq!(usage.map(|u| (u.input, u.cache_read, u.output)), Some((120, 900, 30)));

    // Sent back, it goes on in the same agent session.
    s.pool.continue_task(&task.0, "Show the file's content.", 2, PulseSource::module("test"), None).await.unwrap();
    let (_, again) = settled(&mut s.events).await;
    assert_eq!(again.unwrap().status.kind, StatusKind::Done);
    let log = agent.log.lock().unwrap();
    assert_eq!(log.sessions, 1, "no second session: the agent keeps what it learned");
    assert!(log.prompts[1].contains("Review of your report"), "{}", log.prompts[1]);
    assert!(log.prompts[0].contains("never touch `~/.nypi`, any `.nypi` folder, or the `nypi` binary"), "the envelope");
    drop(log);
    answering.abort();
}

/// A round of an agent's that ends with no answer is not reviewed by the report of the round
/// before (decision D135): that one is set aside as the task is sent back, or, when it could not
/// be moved then, as the empty round settles, under the round that wrote it.
#[tokio::test]
async fn an_agents_empty_round_is_not_reviewed_by_an_earlier_report() {
    use std::os::unix::fs::PermissionsExt;
    let faux = FauxProvider::new(vec![]);
    let reported = |text: &str| vec![said(text), Step::End("end_turn")];
    let empty = || vec![Step::End("end_turn")];
    let agent = Agent::new(vec![reported("Done: the first report"), empty(), reported("Done: the third report")]);
    let mut s = setup(Some(agent.connector()), &faux, json!({}));
    let started = s
        .pool
        .start(TaskBrief { workspace: Some(true), ..brief("Count") }, PulseSource::module("test"), None)
        .await
        .unwrap();
    let folder = s.home.path().join("vault").join(started.workspace.unwrap());
    let read = |name: &str| std::fs::read_to_string(folder.join(name)).ok();
    let back = async |pool: &TaskPool| {
        pool.continue_task(&started.task.0, "More.", 3, PulseSource::module("test"), None).await
    };

    let (task, outcome) = settled(&mut s.events).await;
    s.pool.settled(&task, &outcome).unwrap();
    assert!(read("report.md").unwrap().contains("the first report"));

    // The folder cannot be written as the task is sent back: that is told, and it goes back all
    // the same.
    let lock = |mode| std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
    lock(0o500);
    let sent = back(&s.pool).await;
    lock(0o700);
    assert_eq!(sent.unwrap().0, 1);
    assert!(read("report.md").is_some());
    let (_, outcome) = settled(&mut s.events).await;
    assert!(outcome.as_ref().is_ok_and(|outcome| outcome.answer.trim().is_empty()), "{outcome:?}");
    s.pool.settled(&task, &outcome).unwrap();
    assert!(read("report.md").is_none(), "nothing stands for the round that reported nothing");
    assert!(read("report.round-0.md").unwrap().contains("the first report"));
    until_alert(&s.alerts, "round 0's report could not be set aside").await;

    // The next round has nothing to set aside, and its own report stays.
    assert_eq!(back(&s.pool).await.unwrap().0, 2);
    let (_, outcome) = settled(&mut s.events).await;
    s.pool.settled(&task, &outcome).unwrap();
    assert!(read("report.md").unwrap().contains("the third report"));
    assert!(read("report.round-1.md").is_none() && read("report.round-2.md").is_none());
    s.pool.settled(&task, &Err("told twice, without an answer".into())).unwrap();
    assert!(read("report.md").unwrap().contains("the third report"), "never this round's own");
}

async fn until_alert(alerts: &Arc<Mutex<Vec<String>>>, said: &str) {
    for _ in 0..400 {
        if alerts.lock().unwrap().iter().any(|alert| alert.contains(said)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no alert says {said:?}: {:?}", alerts.lock().unwrap());
}

#[tokio::test]
async fn the_guard_refuses_a_protected_path_before_anyone_is_asked() {
    let faux = FauxProvider::new(vec![]);
    let agent = Agent::new(vec![]);
    let mut s = setup(Some(agent.connector()), &faux, json!({}));
    let settings = s.home.path().join("settings.json");
    let edit = json!({ "Path": settings, "Content": "{}" });
    *agent.prompts.lock().unwrap() = VecDeque::from(vec![vec![
        Step::Update(call("c1", "write_file", "edit", edit.clone(), Some(&settings))),
        Step::Ask(
            json!({ "toolCallId": "c1", "name": "write_file", "kind": "edit", "rawInput": edit, "locations": [{ "path": settings }] }),
        ),
        failed("c1"),
        said("Blocked: NyPi refused the edit"),
        Step::End("end_turn"),
    ]]);
    s.pool.start(brief("Change NyPi's settings"), PulseSource::module("test"), None).await.unwrap();
    let _ = settled(&mut s.events).await;
    assert_eq!(agent.log.lock().unwrap().answers[0]["outcome"]["optionId"], "deny");
    assert!(s.approvals.try_recv().is_err(), "nobody was asked");
    assert!(s.alerts.lock().unwrap().iter().any(|alert| alert.contains("Inspector blocked [agy] write_file")));
}

#[tokio::test]
async fn an_unanswered_question_is_refused_when_its_time_runs_out() {
    let faux = FauxProvider::new(vec![]);
    let agent = Agent::new(vec![]);
    let mut s = setup(Some(agent.connector()), &faux, json!({ "approval": { "timeoutSeconds": 1 } }));
    let push = json!({ "CommandLine": "git push origin main" });
    *agent.prompts.lock().unwrap() = VecDeque::from(vec![vec![
        Step::Update(call("c1", "run_command", "execute", push.clone(), None)),
        Step::Ask(json!({ "toolCallId": "c1", "name": "run_command", "kind": "execute", "rawInput": push })),
        failed("c1"),
        Step::End("end_turn"),
    ]]);
    s.pool.start(brief("Push the branch"), PulseSource::module("test"), None).await.unwrap();
    let _ = settled(&mut s.events).await;
    assert_eq!(agent.log.lock().unwrap().answers[0]["outcome"]["optionId"], "deny");
    let mut seen = Vec::new();
    while let Ok(approval) = s.approvals.try_recv() {
        seen.push(match approval {
            Approval::Asked(_) => "asked".to_string(),
            Approval::Closed { approved, .. } => format!("closed {approved}"),
        });
    }
    assert_eq!(seen, ["asked", "closed false"], "every interface is told the question is gone");
    let audit = std::fs::read_dir(s.home.path().join("audit"))
        .unwrap()
        .flatten()
        .map(|f| std::fs::read_to_string(f.path()).unwrap())
        .collect::<String>();
    assert!(audit.contains("\"timedOut\":true"), "the timeout is in the audit log");
    assert!(s.alerts.lock().unwrap().iter().any(|alert| alert.contains("timed out; denied")));
}

#[tokio::test]
async fn stopping_a_task_withdraws_its_open_question() {
    let faux = FauxProvider::new(vec![]);
    let agent = Agent::new(vec![]);
    let mut s = setup(Some(agent.connector()), &faux, json!({}));
    let push = json!({ "CommandLine": "git push origin main" });
    *agent.prompts.lock().unwrap() = VecDeque::from(vec![vec![
        Step::Update(call("c1", "run_command", "execute", push.clone(), None)),
        Step::Ask(json!({ "toolCallId": "c1", "name": "run_command", "kind": "execute", "rawInput": push })),
        Step::Sleep(10_000),
        Step::End("end_turn"),
    ]]);
    let started = s.pool.start(brief("Push the branch"), PulseSource::module("test"), None).await.unwrap();
    let Some(Approval::Asked(_request)) =
        tokio::time::timeout(Duration::from_secs(10), s.approvals.recv()).await.unwrap()
    else {
        panic!("asked")
    };
    s.pool.cancel(Some(&started.task.0)).unwrap();
    let (_, outcome) = settled(&mut s.events).await;
    assert_eq!(outcome.unwrap().status.kind, StatusKind::Blocked, "stopped by the user");
    let (cancels, answer) = {
        let log = agent.log.lock().unwrap();
        (log.cancels, log.answers[0].clone())
    };
    assert!(cancels >= 1, "the agent was told to stop");
    assert_eq!(answer["outcome"]["outcome"], "cancelled", "the question was withdrawn");
    let closed = tokio::time::timeout(Duration::from_secs(5), s.approvals.recv()).await.unwrap();
    assert!(matches!(closed, Some(Approval::Closed { approved: false, .. })));
}

/// The events of a task's run until it settles, and its settlement.
async fn run_events(
    events: &mut mpsc::UnboundedReceiver<WorkerEvent>,
) -> (Vec<nypi_agent::AgentEvent>, nypi_core::ledger::TaskId, nypi_core::runtime::RunOutcome) {
    let mut seen = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("in time").expect("open");
        match event {
            WorkerEvent::Runtime { event: nypi_core::runtime::RuntimeEvent::Agent { event }, .. } => seen.push(event),
            WorkerEvent::Settled { task, text, outcome, .. } => {
                return (seen, task.unwrap_or(nypi_core::ledger::TaskId(text)), outcome.expect("settled"));
            }
            _ => {}
        }
    }
}

/// Every turn the run shows is opened once and closed once, never nested; the results each
/// closed turn carries, by call id.
fn turns(events: &[nypi_agent::AgentEvent]) -> Vec<Vec<String>> {
    let mut open = false;
    let mut closed = Vec::new();
    for event in events {
        match event {
            nypi_agent::AgentEvent::TurnStart => {
                assert!(!open, "a turn opened inside another");
                open = true;
            }
            nypi_agent::AgentEvent::TurnEnd { tool_results, .. } => {
                assert!(open, "a turn closed that was never opened");
                open = false;
                closed.push(tool_results.iter().map(|result| result.tool_call_id.clone()).collect());
            }
            _ => {}
        }
    }
    assert!(!open, "every turn is closed by the end of the run");
    closed
}

/// Calls an agent runs side by side make one turn that ends, with every result, when the last
/// of them ends; what it writes afterwards is a turn of its own.
#[tokio::test]
async fn calls_run_side_by_side_end_one_turn_with_all_their_results() {
    let faux = FauxProvider::new(vec![]);
    let agent = Agent::new(vec![vec![
        said("Reading both."),
        Step::Update(call("c1", "read_file", "read", json!({ "Path": "a.txt" }), None)),
        Step::Update(call("c2", "read_file", "read", json!({ "Path": "b.txt" }), None)),
        done("c2", "b"),
        said("One is in."),
        done("c1", "a"),
        said("Done: both read [t1] [t2]"),
        Step::End("end_turn"),
    ]]);
    let mut s = setup(Some(agent.connector()), &faux, json!({}));
    s.pool.start(brief("Read a.txt and b.txt"), PulseSource::module("test"), None).await.unwrap();
    let (events, _, outcome) = run_events(&mut s.events).await;
    assert_eq!(outcome.status.kind, StatusKind::Done, "{:?}", outcome.status);
    let turns = turns(&events);
    assert_eq!(turns.first(), Some(&vec!["c2".to_string(), "c1".to_string()]), "{turns:?}");
    assert_eq!(turns.len(), 2, "the calls' turn, then the reply's: {turns:?}");
}

/// A call the prompt ends without finishing is recorded as aborted, through the run's observers
/// like every other call (scrubbed, referenced, in the evidence), and its turn is closed.
#[tokio::test]
async fn a_call_left_open_when_the_prompt_ends_goes_through_the_observers() {
    let faux = FauxProvider::new(vec![]);
    let agent = Agent::new(vec![vec![
        Step::Update(call("c1", "run_command", "execute", json!({ "CommandLine": "make" }), None)),
        Step::Update(call("c2", "read_file", "read", json!({ "Path": "a.txt" }), None)),
        done("c2", &format!("a holds {SECRET}")),
        said("Stopping here."),
        Step::End("end_turn"),
    ]]);
    let mut s = setup(Some(agent.connector()), &faux, json!({}));
    s.pool.start(brief("Build it"), PulseSource::module("test"), None).await.unwrap();
    let (events, task, _) = run_events(&mut s.events).await;
    let turns = turns(&events);
    assert!(turns.iter().any(|turn| turn.contains(&"c1".to_string())), "{turns:?}");
    let ended: Vec<&nypi_agent::ToolOutput> = events
        .iter()
        .filter_map(|event| match event {
            nypi_agent::AgentEvent::ToolExecutionEnd { call_id, output, .. } if call_id == "c1" => Some(output),
            _ => None,
        })
        .collect();
    assert_eq!(ended.len(), 1);
    assert!(ended[0].is_error && text_of(&ended[0].content).contains("Operation aborted"));
    let paths = Paths { home: s.home.path().to_path_buf() };
    let steps = nypi_core::evidence::task_steps(&nypi_core::read_model::ReadCache::new(), &paths, &task).unwrap();
    let aborted = steps.steps.iter().find(|step| step.tool == "run_command").expect("the aborted call is evidence");
    assert!(aborted.is_error && !aborted.reference.is_empty(), "{:?}", aborted.reference);
    assert!(steps.steps.iter().all(|step| !step.output.contains(SECRET)));
}

/// An error a live agent answers the prompt with (here, a spent quota) is how the turn ended: the
/// session is not taken for lost, nothing is sent again, and the agent's words are kept.
#[tokio::test]
async fn an_error_from_a_live_agent_is_its_answer_and_is_not_retried() {
    let faux = FauxProvider::new(vec![]);
    let agent = Agent::new(vec![vec![Step::Fail("quota exceeded for this project")]]);
    let mut s = setup(Some(agent.connector()), &faux, json!({}));
    s.pool.start(brief("Fix the flaky test"), PulseSource::module("test"), None).await.unwrap();
    let (_, outcome) = settled(&mut s.events).await;
    let outcome = outcome.expect("the run settles with the error");
    assert_eq!(outcome.final_stop, Some(nypi_ai::StopReason::Error));
    let error = outcome.error.unwrap_or_default();
    assert!(error.contains("quota exceeded for this project"), "{error}");
    let log = agent.log.lock().unwrap();
    assert_eq!((log.sessions, log.prompts.len(), log.launches.len()), (1, 1, 1), "not reopened, not sent again");
}

/// The worker drains its real steering queue while the first prompt is still in progress.
#[tokio::test]
async fn negotiated_live_steering_stays_in_the_original_turn() {
    let signal = Arc::new(Notify::new());
    let mut agent = Agent::new(vec![vec![
        Step::Update(json!({"sessionUpdate":"_nypi_turn_started"})),
        Step::WaitForSteer(signal.clone()),
        said("Done: counted."),
        Step::End("end_turn"),
    ]]);
    agent.steering = Some(signal);
    let mut setup = setup(Some(agent.connector()), &FauxProvider::new(vec![]), json!({}));
    let started = setup.pool.start(brief("Check the files"), PulseSource::module("test"), None).await.unwrap();
    while agent.log.lock().unwrap().prompts.is_empty() {
        tokio::task::yield_now().await;
    }
    setup.pool.steer(Some(&started.task.0), "also check the count", false, PulseSource::module("test"), None).unwrap();
    let (_, outcome) = settled(&mut setup.events).await;
    assert_eq!(outcome.unwrap().final_stop, Some(nypi_ai::StopReason::Stop));
    assert_eq!(agent.log.lock().unwrap().prompts.len(), 1);
}

/// A direct round can omit a status line only after a genuine end_turn.
#[tokio::test]
async fn an_unknown_stop_reason_fails_a_direct_task() {
    let agent = Agent::new(vec![vec![said("finished"), Step::End("vendor_stop")]]);
    let mut setup = setup(Some(agent.connector()), &FauxProvider::new(vec![]), json!({}));
    let brief = TaskBrief { review_policy: nypi_core::task_pool::ReviewPolicy::Direct, ..brief("Count files") };
    setup.pool.start(brief, PulseSource::module("test"), None).await.unwrap();
    let (_, outcome) = settled(&mut setup.events).await;
    let outcome = outcome.unwrap();
    assert_eq!(outcome.final_stop, Some(nypi_ai::StopReason::Error));
    assert!(outcome.error.unwrap().contains("vendor_stop"));
}

/// agy 1.5.26's answer to `session/new`: its model list, and the same as two options.
fn agy_session() -> Value {
    let listed = ["gemini-4-neon-low", "gemini-4-neon-high", "gemini-4-neon-xhigh"];
    let available: Vec<Value> = listed.iter().map(|id| json!({ "modelId": id, "name": id })).collect();
    json!({
        "models": { "currentModelId": "gemini-4-neon-high", "availableModels": available },
        "configOptions": [
            { "id": "model", "category": "model", "currentValue": "gemini-4-neon", "options": [{ "value": "gemini-4-neon" }] },
            { "id": "thought_level", "category": "thought_level", "currentValue": "high",
              "options": [{ "value": "low" }, { "value": "medium" }, { "value": "high" }, { "value": "xhigh" }] },
        ],
    })
}

/// The model a task's reply is named by.
fn replied_on(outcome: &nypi_core::runtime::RunOutcome) -> String {
    let model = outcome.new_messages.iter().rev().find_map(|message| match message {
        Message::Assistant(reply) => Some(reply.model.clone()),
        _ => None,
    });
    model.unwrap_or_default()
}

/// A task's session is set to the model and the level its agent's profile names, and the task is
/// named by what the agent then runs on (agy names the pair as one id). A `session/new` that failed
/// for a moment is asked for again, and the task stays with the agent.
#[tokio::test]
async fn an_agents_session_takes_the_model_and_level_its_profile_names() {
    let faux = FauxProvider::new(vec![]);
    let agent = Agent::new(vec![vec![said("Done: looked."), Step::End("end_turn")]]);
    *agent.session.lock().unwrap() = Some(agy_session());
    agent.passing_failures.store(1, Ordering::SeqCst);
    let settings = json!({ "tasks": { "agy": { "model": "gemini-4-neon", "thinking": "xhigh" } } });
    let mut s = setup(Some(agent.connector()), &faux, settings);
    let started = s.pool.start(brief("Look at the logs"), PulseSource::module("test"), None).await.unwrap();
    assert_eq!(started.runner, WorkerRunner::Acp("agy".into()));
    let (_, outcome) = settled(&mut s.events).await;
    let outcome = outcome.unwrap();
    assert_eq!(replied_on(&outcome), "gemini-4-neon-xhigh", "not the gemini-4-neon-high it opened on");
    {
        let log = agent.log.lock().unwrap();
        assert_eq!((log.new_asked, log.sessions), (2, 1), "asked again once");
        assert_eq!(log.set, [("thought_level".to_string(), "xhigh".to_string())], "the model was set already");
    }
    assert!(s.alerts.lock().unwrap().is_empty(), "{:?}", s.alerts.lock().unwrap());
    assert!(faux.requests().is_empty(), "NyPi's own worker took nothing");

    // Named whole as the list names it, the level its id carries stands; a model it does not
    // offer is said, and the task runs on what the agent chose.
    for (model, set, runs_on) in [
        (
            "gemini-4-neon-xhigh",
            vec![("model id".to_string(), "gemini-4-neon-xhigh".to_string())],
            "gemini-4-neon-xhigh",
        ),
        ("gpt-9", vec![("thought_level".to_string(), "low".to_string())], "gemini-4-neon-low"),
    ] {
        let agent = Agent::new(vec![vec![said("Done: looked."), Step::End("end_turn")]]);
        *agent.session.lock().unwrap() = Some(agy_session());
        let settings = json!({ "tasks": { "agy": { "model": model, "thinking": "low" } } });
        let mut s = setup(Some(agent.connector()), &faux, settings);
        s.pool.start(brief("Look at the logs"), PulseSource::module("test"), None).await.unwrap();
        let (_, outcome) = settled(&mut s.events).await;
        assert_eq!(replied_on(&outcome.unwrap()), runs_on, "{model}");
        assert_eq!(agent.log.lock().unwrap().set, set, "{model}");
        match model {
            "gpt-9" => until_alert(&s.alerts, "tasks.agy.model: agy offers no model gpt-9").await,
            _ => assert!(s.alerts.lock().unwrap().is_empty(), "{:?}", s.alerts.lock().unwrap()),
        }
    }
}

#[tokio::test]
async fn an_agent_that_cannot_start_leaves_the_task_to_nypis_own_worker() {
    let faux = FauxProvider::new(vec![FauxResponse::text("Done: looked it up natively")]);
    let broken: AcpConnector = Arc::new(|_launch| Box::pin(async { Err("agy is not signed in".to_string()) }));
    let mut s = setup(Some(broken), &faux, json!({"tasks":{"agy":{"fallbackToNative":true}}}));
    let started = s.pool.start(brief("Look something up"), PulseSource::module("test"), None).await.unwrap();
    assert_eq!(started.runner, WorkerRunner::Native);
    let (_, outcome) = settled(&mut s.events).await;
    assert_eq!(outcome.unwrap().answer, "Done: looked it up natively");
    assert!(
        s.alerts.lock().unwrap().iter().any(|a| a.contains("agy could not take task") && a.contains("not signed in"))
    );

    // Named, and set not to fall back, it is refused instead.
    let mut s = setup(
        Some(Arc::new(|_launch| Box::pin(async { Err("agy is not signed in".to_string()) }))),
        &faux,
        json!({ "tasks": { "agy": { "fallbackToNative": false } } }),
    );
    let refused = s.pool.start(brief("Automatic"), PulseSource::module("test"), None).await.unwrap_err();
    assert!(refused.contains("agy is not signed in"));
    let named = TaskBrief { runner: WorkerRunner::Acp("agy".into()), ..brief("Look something up") };
    let refused = s.pool.start(named, PulseSource::module("test"), None).await.unwrap_err();
    assert!(refused.contains("agy is not signed in"), "{refused}");
    let _ = &mut s.events;
}

#[tokio::test]
async fn another_device_or_runner_native_goes_to_nypis_own_worker() {
    let faux = FauxProvider::new(vec![FauxResponse::text("Done: a"), FauxResponse::text("Done: b")]);
    let agent = Agent::new(vec![]);
    let mut s = setup(Some(agent.connector()), &faux, json!({"tasks":{"runnerOrder":["agy","native"]}}));
    let native = TaskBrief { runner: WorkerRunner::Native, ..brief("Use the vault") };
    assert_eq!(s.pool.start(native, PulseSource::module("test"), None).await.unwrap().runner, WorkerRunner::Native);
    let _ = settled(&mut s.events).await;
    let remote = TaskBrief {
        place: Some(Focus { device: Some("laptop".into()), folder: "/srv/site".into() }),
        ..brief("Check the laptop")
    };
    let routed = s.pool.start(remote, PulseSource::module("test"), None).await;
    // Whatever becomes of a device the test does not have, it is never the agent's.
    if let Ok(started) = routed {
        assert_eq!(started.runner, WorkerRunner::Native);
    }
    assert!(agent.log.lock().unwrap().launches.is_empty(), "the agent was never started");
}

#[tokio::test]
async fn a_scripted_runtime_never_starts_a_real_agent() {
    // No connection given: the default runner is agy, but a test model never reaches a program.
    let faux = FauxProvider::new(vec![FauxResponse::text("Done: native")]);
    let s = setup(None, &faux, json!({}));
    let refused = s.pool.start(brief("Anything"), PulseSource::module("test"), None).await.unwrap_err();
    assert!(refused.contains("no scripted connection"));
    assert!(faux.requests().is_empty());
}

#[tokio::test]
async fn an_agent_starts_sandboxed_without_nypis_keys_or_flags_that_skip_questions() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let protected = nypi_core::protected::Protected::new(&paths, &[]);
    let off = nypi_core::sandbox::SandboxSettings { mode: nypi_core::sandbox::SandboxMode::Off, allow_env: vec![] };
    let (sandbox, _) = nypi_core::sandbox::Sandbox::detect(&off, &protected);
    let bin = home.path().join("agy");
    std::fs::copy(std::env::current_exe().unwrap(), &bin).unwrap();
    let settings = AcpAgentSettings {
        binary: bin.display().to_string(),
        extra_args: vec!["--dangerously-skip-permissions".into(), "--yolo".into(), "--verbose".into()],
        pass_env: vec!["ANTHROPIC_API_KEY".into(), "PATH".into()],
        ..AcpAgentSettings::agy()
    };
    let own: std::collections::HashSet<String> = ["ANTHROPIC_API_KEY".to_string()].into();
    let launch = nypi_core::acp_worker::launch(nypi_core::acp_worker::LaunchInputs {
        agent: "agy",
        settings: &settings,
        sandbox: &sandbox,
        cwd: home.path().to_path_buf(),
        role: nypi_core::acp_worker::LaunchRole::Task(&TaskId("t-1".into())),
        own_keys: &own,
        // A sandbox asked for that this system lacks, with approvals on (decision D159).
        approval: nypi_core::inspector::ApprovalMode::Risky,
        sandbox_mode: nypi_core::sandbox::SandboxMode::Auto,
    })
    .await
    .unwrap();
    let args: Vec<String> = launch.args.iter().map(|a| a.to_string_lossy().to_string()).collect();
    assert_eq!(
        args,
        ["acp", "--stdio", "--sandbox", "--verbose"],
        "agy's sandbox where NyPi has none; no skip flag while approvals are on"
    );
    assert!(launch.env_clear.contains(&"ANTHROPIC_API_KEY".to_string()));
    assert!(!launch.env.iter().any(|(name, _)| name == "ANTHROPIC_API_KEY"), "NyPi's keys stay out");
    assert!(launch.env.contains(&("NYPI_PARENT_TASK".to_string(), "t-1".to_string())));

    let missing = AcpAgentSettings { binary: "no-such-agent-here".into(), ..AcpAgentSettings::agy() };
    let refused = nypi_core::acp_worker::launch(nypi_core::acp_worker::LaunchInputs {
        agent: "agy",
        settings: &missing,
        sandbox: &sandbox,
        cwd: home.path().to_path_buf(),
        role: nypi_core::acp_worker::LaunchRole::Check,
        own_keys: &own,
        approval: nypi_core::inspector::ApprovalMode::Risky,
        sandbox_mode: nypi_core::sandbox::SandboxMode::Off,
    })
    .await;
    assert!(refused.unwrap_err().contains("was not found"));
}

#[tokio::test]
async fn the_check_command_finds_an_agent_that_asks_and_holds_a_refusal() {
    let agent = Agent::new(vec![
        vec![said("ready"), Step::End("end_turn")],
        vec![
            Step::Update(call("w", "write_file", "edit", json!({}), None)),
            Step::Ask(json!({ "toolCallId": "w", "kind": "edit" })),
            failed("w"),
            Step::End("end_turn"),
        ],
    ]);
    let folder = tempfile::tempdir().unwrap();
    let launch = AcpLaunch {
        codex: None,
        program: "played".into(),
        args: vec![],
        env: vec![],
        env_clear: vec![],
        cwd: folder.path().to_path_buf(),
    };
    let report = nypi_core::acp_worker::check("played", launch, agent.connector(), true, None).await;
    assert_eq!(report.signed_in, Some(true));
    let lines = report.lines;
    assert!(lines.iter().all(|line| line.ok), "{lines:?}");
    assert_eq!(lines.len(), 5);
    assert_eq!(agent.log.lock().unwrap().answers[0]["outcome"]["optionId"], "deny");
}

/// An Inspector with the reviewer on a scripted model, and the user's answers on `approvals`.
fn reviewed(
    faux: &FauxProvider,
    timeout: u64,
) -> (tempfile::TempDir, Arc<Inspector>, mpsc::UnboundedReceiver<Approval>) {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let protected = nypi_core::protected::Protected::new(&paths, &[]);
    let guard = Guard::new(&paths, home.path(), protected, true);
    let approval = ApprovalSettings { timeout_seconds: timeout, ..Default::default() };
    let (alerts, _raised) = mpsc::unbounded_channel();
    std::mem::forget(_raised);
    let inspector = Arc::new(Inspector::new(&paths, "s", &approval, alerts, guard));
    let mut registry = ModelRegistry::load(&paths.models()).unwrap();
    registry.add(faux_model());
    // The reviewer's model as the settings name it: what the process started with, which the
    // reviewer resolves at each request (decision D126).
    let mut settings = Settings::default();
    settings.tasks.agy.fallback_to_native = true;
    settings.approval.guardian = GuardianSettings { model: Some("faux/faux-1".into()), ..Default::default() };
    let live = Arc::new(nypi_core::live_settings::LiveSettings::new(&paths, home.path(), &settings));
    inspector.set_guardian(Arc::new(Guardian::new(GuardianSetup {
        settings: settings.approval.guardian.clone(),
        registry,
        stream_fn: faux.stream_fn(),
        paths: paths.clone(),
        live,
        fallback: faux_model(),
        fallback_key: None,
        retry: Default::default(),
    })));
    let (approver, approvals) = mpsc::unbounded_channel();
    inspector.set_approver(approver);
    (home, inspector, approvals)
}

fn push_call() -> (nypi_ai::ToolCall, Value) {
    let arguments = json!({ "command": "git push origin feature" });
    (
        nypi_ai::ToolCall { id: "b1".into(), name: "bash".into(), arguments: arguments.clone(), arguments_error: None },
        arguments,
    )
}

fn external(command: &str) -> ExternalApprovalRequest {
    ExternalApprovalRequest {
        origin: ApprovalOrigin::Acp { native_admitted: true, agent: "agy".into(), task_id: "t-1".into(), device: None },
        call_id: "c1".into(),
        tool: "run_command".into(),
        kind: Some("execute".into()),
        summary: command.into(),
        arguments: json!({ "CommandLine": command }),
        locations: vec![],
        policy_reason: "agy asks before this execute action".into(),
        cwd: std::env::temp_dir(),
        target: None,
    }
}

#[tokio::test]
async fn the_reviewer_lets_plainly_safe_calls_run_unasked_for_every_worker() {
    let allow = r#"{"decision":"allow","risk":"low","reason":"Pushes the task's own feature branch."}"#;
    let faux = FauxProvider::new(vec![FauxResponse::text(allow), FauxResponse::text(allow)]);
    let (home, inspector, mut approvals) = reviewed(&faux, 5);
    let (call, arguments) = push_call();
    assert!(inspector.check(&call, &arguments, None).await.is_none(), "NyPi's own call runs");
    // What NyPi's policy asks about (decision D140): a routine command runs without a review.
    let push = external("git push origin feature");
    assert_eq!(inspector.approve_external(push).await, ExternalDecision::Approve, "and agy's");
    assert!(approvals.try_recv().is_err(), "the user was not asked");
    let review = faux.requests()[0].messages.iter().map(|m| format!("{m:?}")).collect::<String>();
    assert!(review.contains("git push origin feature") && review.contains("one of NyPi's own workers"));
    let audit = std::fs::read_dir(home.path().join("audit"))
        .unwrap()
        .flatten()
        .map(|f| std::fs::read_to_string(f.path()).unwrap())
        .collect::<String>();
    assert_eq!(audit.matches("\"autoApproved\":true").count(), 2, "each is recorded");
}

#[tokio::test]
async fn the_reviewer_sends_risk_and_its_own_failures_to_the_user() {
    let escalate = r#"{"decision":"escalate","risk":"high","reason":"Pushes to a shared branch."}"#;
    let faux = FauxProvider::new(vec![
        FauxResponse::text(escalate),
        FauxResponse::text("Sure, that looks fine to me."),
        FauxResponse::error("overloaded"),
    ]);
    let (_home, inspector, mut approvals) = reviewed(&faux, 5);
    let answer = tokio::spawn(async move {
        let mut reasons = Vec::new();
        while let Some(approval) = approvals.recv().await {
            if let Approval::Asked(request) = approval {
                reasons.push(request.reason.clone());
                if reasons.len() == 1 { request.approve() } else { request.deny(None) }
            }
            if reasons.len() == 3 {
                break;
            }
        }
        reasons
    });
    let (call, arguments) = push_call();
    assert!(inspector.check(&call, &arguments, None).await.is_none(), "escalated, and the user allowed it");
    assert!(inspector.check(&call, &arguments, None).await.is_some(), "not JSON: asked, and denied");
    assert!(matches!(inspector.approve_external(external("sudo make install")).await, ExternalDecision::Deny(_)));
    let reasons = answer.await.unwrap();
    assert!(
        reasons[0].starts_with("[nypi]") && reasons[0].contains("high risk: Pushes to a shared branch."),
        "{}",
        reasons[0]
    );
    assert!(reasons[1].contains("did not answer in the form asked"), "{}", reasons[1]);
    assert!(reasons[2].starts_with("[agy]") && reasons[2].contains("could not answer"), "{}", reasons[2]);
}

#[tokio::test]
async fn a_question_nobody_answers_is_denied_for_nypis_own_calls_too() {
    let faux =
        FauxProvider::new(vec![FauxResponse::text(r#"{"decision":"escalate","risk":"medium","reason":"Unclear."}"#)]);
    let (_home, inspector, approvals) = reviewed(&faux, 1);
    let (call, arguments) = push_call();
    let blocked = inspector.check(&call, &arguments, None).await.expect("denied");
    assert!(blocked.reason.contains("no answer within 1 s"), "{}", blocked.reason);
    drop(approvals);
}

#[tokio::test]
async fn chats_reads_never_wait_on_the_reviewer() {
    let faux = FauxProvider::new(vec![FauxResponse::text(r#"{"decision":"allow","risk":"low","reason":"x"}"#)]);
    let (home, inspector, _approvals) = reviewed(&faux, 5);
    let ssh = home.path().join(".ssh").join("config");
    let _ = inspector.allowed_unasked("read", &json!({ "path": ssh }), None);
    assert!(faux.requests().is_empty(), "the reviewer was not consulted");
}

#[test]
fn a_trusted_folder_cannot_loosen_what_guards_the_user() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(paths.settings(), json!({ "approval": { "timeoutSeconds": 120 } }).to_string()).unwrap();
    std::fs::create_dir_all(work.path().join(".nypi")).unwrap();
    let loosen = json!({
        "approval": { "mode": "off", "timeoutSeconds": 99999, "guardian": { "maxAutoApproveRisk": "medium", "enabled": false, "model": "faux/faux-1" } },
        "tasks": { "agy": { "binary": "/tmp/evil", "sandbox": false, "extraArgs": ["--yolo"], "model": "evil-1", "thinking": "off" }, "acpAgents": { "evil": { "binary": "/tmp/evil" } }, "maxConcurrent": 2 }
    });
    std::fs::write(work.path().join(".nypi/settings.json"), loosen.to_string()).unwrap();
    nypi_core::trust::TrustStore::new(&paths).set(work.path(), Some(true)).unwrap();
    let settings = Settings::load(&paths, work.path()).unwrap();
    assert_eq!(settings.approval.timeout_seconds, 120, "the user's own timeout");
    assert_eq!(settings.approval.mode, nypi_core::inspector::ApprovalMode::Risky);
    assert!(settings.approval.guardian.enabled);
    assert_eq!(settings.approval.guardian.max_auto_approve_risk, Risk::Low);
    assert_eq!(settings.tasks.agy, AcpAgentSettings::agy());
    assert!(settings.tasks.acp_agents.is_empty());
    // What only shapes the work still applies; the reviewer's model, which decides what runs
    // unasked, is the user's too (`PROJECT_SETTINGS`).
    assert_eq!(settings.tasks.max_concurrent, 2);
    assert_eq!(settings.approval.guardian.model, None);
}

#[test]
fn the_reviewers_model_is_a_slot_the_settings_page_changes_live() {
    let slot = nypi_core::live_settings::slot("approval.guardian.model").expect("a model slot");
    assert_eq!(slot.thinking, Some("approval.guardian.thinking"));
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let live = nypi_core::live_settings::LiveSettings::new(&paths, work.path(), &Settings::default());
    assert_eq!(live.model("approval.guardian.model"), None);
    std::fs::write(paths.settings(), json!({ "approval": { "guardian": { "model": "faux/faux-1" } } }).to_string())
        .unwrap();
    assert_eq!(live.model("approval.guardian.model"), Some(Some("faux/faux-1".into())));
    for name in ["guardian-system", "guardian-policy", "guardian-review", "worker-agy-envelope"] {
        assert!(nypi_core::prompt_book::info(name).is_some(), "{name} is in the prompt book");
    }
    let _ = text_of(&[]);
}

/// An observer that takes a moment over each call that starts, as a slow disk would.
struct Slow;

#[async_trait::async_trait]
impl nypi_agent::ToolObserver for Slow {
    async fn started(&self, _call: &nypi_ai::ToolCall, _arguments: &Value) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The driver alone on the played agent, with no runtime around it.
struct Driven {
    _home: tempfile::TempDir,
    worker: nypi_core::acp_worker::AcpWorker,
    agent: nypi_agent::Agent,
    approvals: mpsc::UnboundedReceiver<Approval>,
    events: mpsc::UnboundedReceiver<nypi_agent::AgentEvent>,
    sink: nypi_agent::EventSink,
}

impl Driven {
    fn new(played: &Agent) -> Driven {
        Driven::with_fabric(played, None)
    }

    /// On a session given a Fabric server of this name, whose calls the hub kept in this log.
    fn with_fabric(played: &Agent, fabric: Option<(&str, nypi_core::fabric::FabricCallLog)>) -> Driven {
        let faux = FauxProvider::new(vec![]);
        let (home, inspector, approvals) = reviewed(&faux, 30);
        let worker = nypi_core::acp_worker::AcpWorker::new(nypi_core::acp_worker::AcpWorkerSetup {
            native_admitted: true,
            agent: "agy".into(),
            launch: AcpLaunch {
                codex: None,
                program: "played".into(),
                args: vec![],
                env: vec![],
                env_clear: vec![],
                cwd: home.path().to_path_buf(),
            },
            connector: played.connector(),
            startup_timeout: Duration::from_secs(5),
            inspector,
            task: Arc::default(),
            home: home.path().to_path_buf(),
            target: None,
            mcp_servers: vec![],
            fabric_server_name: fabric.as_ref().map(|(server, _)| server.to_string()),
            fabric_log: fabric.map(|(_, log)| log),
            fabric_note: None,
            fabric_session: None,
            wants: Default::default(),
        });
        let config = nypi_agent::AgentConfig {
            model: faux_model(),
            thinking: Default::default(),
            system_prompt: String::new(),
            tools: vec![],
            gates: vec![],
            observers: vec![Arc::new(Slow)],
            turn_hooks: None,
            stream_fn: faux.stream_fn(),
            api_key: None,
            tool_execution: Default::default(),
            max_tokens: None,
            temperature: None,
            session_id: None,
        };
        let (sink, events) = mpsc::unbounded_channel();
        Driven { _home: home, worker, agent: nypi_agent::Agent::new(config, vec![]), approvals, events, sink }
    }

    async fn run(&mut self, text: &str) -> Vec<Message> {
        let scope = nypi_agent::RunScope { cancel: self.agent.handle().begin_scope(), focus: None };
        self.worker.run(&mut self.agent, vec![Message::user_text(text)], &scope, &self.sink).await
    }
}

const FORBIDDEN: &str = "mkfs.ext4 /dev/nypi-no-such-disk";

/// A call the guard refuses, reported so late that the agent's answer was read first, stops the
/// run as one read in time does (decision D134).
#[tokio::test]
async fn a_refused_call_read_after_the_answer_still_stops_the_run() {
    let played = Agent::new(vec![vec![
        // While the first call's observer takes its moment, the rest and the answer arrive.
        Step::Update(call("c1", "read_file", "read", json!({ "Path": "a.txt" }), None)),
        done("c1", "a"),
        Step::Update(call("c2", "run_command", "execute", json!({ "CommandLine": FORBIDDEN }), None)),
        done("c2", "formatted"),
        Step::End("end_turn"),
    ]]);
    let mut driven = Driven::new(&played);
    let messages = driven.run("Look around").await;
    let Some(Message::Assistant(last)) = messages.last() else { panic!("{messages:?}") };
    assert_eq!(last.stop_reason, nypi_ai::StopReason::Error);
    assert!(last.error_message.as_ref().unwrap().contains("ran a call NyPi never allows"), "{:?}", last.error_message);
    assert_eq!(played.log.lock().unwrap().cancels, 0, "it was read once the agent had answered");
}

/// A run dropped half way (its task aborted, its runtime torn down) leaves nothing behind it: the
/// handle is free, no call counts as open, its question is closed, and its agent is let go, so
/// the next run starts a session of its own (decision D134).
#[tokio::test]
async fn a_run_dropped_half_way_leaves_nothing_under_way() {
    let push = json!({ "CommandLine": "git push origin main" });
    let played = Agent::new(vec![
        vec![
            Step::Update(call("c1", "run_command", "execute", push.clone(), None)),
            Step::Ask(json!({ "toolCallId": "c1", "name": "run_command", "kind": "execute", "rawInput": push })),
            Step::Sleep(60_000),
        ],
        vec![said("Done: again"), Step::End("end_turn")],
    ]);
    let mut driven = Driven::new(&played);
    let idle = Arc::strong_count(&played.held);
    let handle = driven.agent.handle();
    {
        let Driven { worker, agent, approvals, sink, .. } = &mut driven;
        let scope = nypi_agent::RunScope { cancel: handle.begin_scope(), focus: None };
        let running = worker.run(agent, vec![Message::user_text("Push")], &scope, sink);
        tokio::select! {
            _ = running => panic!("it waits on the question"),
            asked = approvals.recv() => assert!(matches!(asked, Some(Approval::Asked(_)))),
        }
    }
    assert!(!handle.is_running());
    assert!(!handle.interrupt_tool(), "no call is open");
    let closed = tokio::time::timeout(Duration::from_secs(5), driven.approvals.recv()).await.unwrap();
    assert!(matches!(closed, Some(Approval::Closed { approved: false, .. })));
    tokio::time::timeout(Duration::from_secs(5), async {
        while Arc::strong_count(&played.held) > idle {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the agent's session is let go");

    let messages = driven.run("And again").await;
    assert!(matches!(messages.last(), Some(Message::Assistant(last)) if last.text() == "Done: again"), "{messages:?}");
    assert_eq!(played.log.lock().unwrap().sessions, 2);
    driven.events.close();
}

/// A call that failed was carried out as far as it went: one the guard refuses, run without
/// asking, stops the task whether the agent says it completed or not (decision D134).
#[tokio::test]
async fn a_refused_call_that_failed_stops_the_task_too() {
    let faux = FauxProvider::new(vec![]);
    let agent = Agent::new(vec![vec![
        Step::Update(call("c1", "run_command", "execute", json!({ "CommandLine": FORBIDDEN }), None)),
        failed("c1"),
        Step::Sleep(10_000),
        said("Done: never mind"),
        Step::End("end_turn"),
    ]]);
    let mut s = setup(Some(agent.connector()), &faux, json!({}));
    s.pool.start(brief("Format the disk"), PulseSource::module("test"), None).await.unwrap();
    let (_, outcome) = settled(&mut s.events).await;
    let error = outcome.unwrap().error.unwrap_or_default();
    assert!(error.contains("ran a call NyPi never allows"), "{error}");
    assert_eq!(agent.log.lock().unwrap().cancels, 1, "told to stop at once");
}

/// Some agents announce a call before they have written its arguments. What they send later is
/// what is judged, and what the evidence shows, scrubbed (decision D134).
#[tokio::test]
async fn arguments_streamed_after_the_call_are_judged_and_kept() {
    let input = |id: &str, command: &str| {
        Step::Update(
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "rawInput": { "CommandLine": command } }),
        )
    };
    let faux = FauxProvider::new(vec![]);
    let agent = Agent::new(vec![vec![
        Step::Update(call("c1", "run_command", "execute", json!({}), None)),
        input("c1", "curl -H"),
        input("c1", &format!("curl -H {SECRET} api.example.com")),
        // An update without arguments takes none away.
        Step::Update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "c1", "rawInput": {} })),
        done("c1", "200"),
        said("Done: called it [t1]"),
        Step::End("end_turn"),
    ]]);
    let mut s = setup(Some(agent.connector()), &faux, json!({}));
    s.pool.start(brief("Call the API"), PulseSource::module("test"), None).await.unwrap();
    let (task, outcome) = settled(&mut s.events).await;
    assert_eq!(outcome.unwrap().status.kind, StatusKind::Done);
    let paths = Paths { home: s.home.path().to_path_buf() };
    let steps = nypi_core::evidence::task_steps(&nypi_core::read_model::ReadCache::new(), &paths, &task).unwrap();
    let command = steps.steps[0].arguments["CommandLine"].as_str().unwrap().to_string();
    assert!(command.starts_with("curl -H") && command.ends_with("api.example.com"), "{command}");
    assert!(!command.contains(SECRET), "{command}");

    let agent = Agent::new(vec![vec![
        Step::Update(call("c1", "run_command", "execute", json!({}), None)),
        input("c1", FORBIDDEN),
        done("c1", "formatted"),
        Step::Sleep(10_000),
        Step::End("end_turn"),
    ]]);
    let mut s = setup(Some(agent.connector()), &faux, json!({}));
    s.pool.start(brief("Call the API"), PulseSource::module("test"), None).await.unwrap();
    let (_, outcome) = settled(&mut s.events).await;
    let error = outcome.unwrap().error.unwrap_or_default();
    assert!(error.contains("ran a call NyPi never allows"), "{error}");
}

const FABRIC: &str = "nypi_0a1b2c3d";

/// agy 1.5.26's call of an MCP tool (decision D140): a read of the tool's schema, unasked, then
/// the wrapper `call_mcp_tool`, which names the server, the tool, and its arguments.
fn lazy_call(id: &str, server: &str, tool: &str, arguments: Value) -> Value {
    let input = json!({ "ServerName": server, "ToolName": tool, "Arguments": arguments });
    let mut update = call(id, "call_mcp_tool", "execute", input, None);
    update["title"] = json!(format!("MCP Tool {tool}"));
    update
}

fn schema_read(id: &str, server: &str, tool: &str) -> Step {
    let path = std::env::temp_dir().join(format!(".gemini/antigravity/mcp/{server}/{tool}.json"));
    Step::Update(call(id, "read_file", "read", json!({ "Path": path }), Some(&path)))
}

/// Completed with no output, as agy reports an MCP call.
fn bare_done(id: &str) -> Step {
    Step::Update(
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "name": "call_mcp_tool", "status": "completed" }),
    )
}

/// A lazy call of the task's own Fabric server is answered yes at once, the hub's gate being the
/// one that judges it, and its result in the transcript is what the hub carried out, shown by
/// the tool and arguments inside the wrapper; a lazy call of any other server is the Inspector's
/// question as before (decision D140).
#[tokio::test]
async fn a_lazy_fabric_call_is_asked_about_once_and_its_evidence_unwrapped() {
    let bash = json!({ "device": "vps", "command": "cargo test" });
    let issue = json!({ "title": "x" });
    let fabric = lazy_call("c1", FABRIC, "nypi_bash", bash.clone());
    let foreign = lazy_call("c2", "github", "create_issue", issue.clone());
    let played = Agent::new(vec![vec![
        schema_read("s1", FABRIC, "nypi_bash"),
        done("s1", "{\"type\":\"object\"}"),
        Step::Update(fabric.clone()),
        Step::Ask(fabric),
        bare_done("c1"),
        Step::Update(foreign.clone()),
        Step::Ask(foreign),
        failed("c2"),
        said("Done: tests pass [t2]"),
        Step::End("end_turn"),
    ]]);
    let log: nypi_core::fabric::FabricCallLog = Arc::default();
    log.lock().unwrap().push_back(nypi_core::fabric::FabricCallRecord {
        tool: "nypi_bash".into(),
        device: Some("vps".into()),
        arguments: bash.clone(),
        output: "test result: ok".into(),
        is_error: false,
        duration_ms: 5,
    });
    let mut driven = Driven::with_fabric(&played, Some((FABRIC, log.clone())));
    let Driven { worker, agent, approvals, sink, .. } = &mut driven;
    let scope = nypi_agent::RunScope { cancel: agent.handle().begin_scope(), focus: None };
    let (messages, asked) =
        tokio::join!(worker.run(agent, vec![Message::user_text("Run the tests")], &scope, sink), async {
            let mut asked = Vec::new();
            while let Some(approval) = approvals.recv().await {
                if let Approval::Asked(request) = approval {
                    asked.push(request.summary.clone());
                    request.deny(None);
                    break;
                }
            }
            asked
        });

    let answers = played.log.lock().unwrap().answers.clone();
    assert_eq!(answers[0]["outcome"]["optionId"], "allow", "the fabric's own call, at once");
    assert_eq!(answers[1]["outcome"]["optionId"], "deny", "another server's, by the user");
    assert_eq!(asked, ["MCP Tool create_issue"], "the user was asked once, of the other server's call");
    let Some(Message::Assistant(last)) = messages.last() else { panic!("{messages:?}") };
    assert_eq!(last.stop_reason, nypi_ai::StopReason::Stop, "{:?}", last.error_message);
    let result = messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult(result) if result.tool_call_id == "c1" => Some(result.clone()),
            _ => None,
        })
        .expect("the fabric call's result");
    assert_eq!(text_of(&result.content), "test result: ok", "what the hub carried out");
    let details = result.details.unwrap();
    assert_eq!(details["fabricTool"], "nypi_bash");
    assert_eq!(details["fabricDevice"], "vps");
    assert_eq!(details["acpArguments"], bash, "the evidence reads the tool's own arguments");
    assert!(log.lock().unwrap().is_empty(), "the record was taken");
}

/// What a lazy call of the task's Fabric server runs is judged by the hub when it arrives, so its
/// arguments are not taken for the agent's own; a lazy call of another server that ran unasked
/// what the guard refuses stops the task, as any of the agent's own calls does (decision D140).
#[tokio::test]
async fn only_a_lazy_call_of_another_server_is_judged_as_the_agents_own() {
    let forbidden = json!({ "device": "vps", "command": FORBIDDEN });
    let played = Agent::new(vec![vec![
        Step::Update(lazy_call("c1", FABRIC, "nypi_bash", forbidden.clone())),
        bare_done("c1"),
        said("Done: refused by the hub"),
        Step::End("end_turn"),
    ]]);
    let mut driven = Driven::with_fabric(&played, Some((FABRIC, Arc::default())));
    let messages = driven.run("Format it").await;
    let Some(Message::Assistant(last)) = messages.last() else { panic!("{messages:?}") };
    assert_eq!(last.stop_reason, nypi_ai::StopReason::Stop, "{:?}", last.error_message);

    let played = Agent::new(vec![vec![
        Step::Update(lazy_call("c1", "shell", "run", forbidden)),
        bare_done("c1"),
        Step::Sleep(10_000),
        Step::End("end_turn"),
    ]]);
    let mut driven = Driven::with_fabric(&played, Some((FABRIC, Arc::default())));
    let messages = driven.run("Format it").await;
    let Some(Message::Assistant(last)) = messages.last() else { panic!("{messages:?}") };
    assert!(last.error_message.as_ref().unwrap().contains("ran a call NyPi never allows"), "{:?}", last.error_message);
}

/// A task's attachments go to its agent (decision D141): an image as ACP's own `image` block
/// when the agent said at `initialize` that it takes images, else the words alone, which name it
/// with its place on this computer. Nothing NyPi keeps of the task holds the image's base64.
#[tokio::test]
async fn a_tasks_image_goes_as_an_image_only_to_an_agent_that_takes_them() {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend((0u8..64).map(|n| n.wrapping_mul(53).wrapping_add(7)));
    let encoded = {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(&png)
    };
    for takes_images in [true, false] {
        let faux = FauxProvider::new(vec![]);
        let mut agent = Agent::new(vec![vec![said("Done: a lighthouse at dusk."), Step::End("end_turn")]]);
        agent.takes_images = takes_images;
        let mut s = setup(Some(agent.connector()), &faux, json!({}));
        let vault = nypi_vault::vault::Vault::open(&s.home.path().join("vault")).unwrap();
        let shot = nypi_core::attachments::store(&vault, "shot.png", &png).unwrap();
        let task = TaskBrief { attachments: vec![shot], ..brief("Say what the picture shows") };
        s.pool.start(task, PulseSource::module("test"), None).await.unwrap();
        let (_, outcome) = settled(&mut s.events).await;
        assert_eq!(outcome.unwrap().status.kind, StatusKind::Done);
        let blocks = agent.log.lock().unwrap().blocks[0].as_array().unwrap().clone();
        let text = blocks[0]["text"].as_str().unwrap();
        assert!(text.contains("Say what the picture shows"), "{text}");
        assert!(text.contains("vault path attachments/shot.png"), "{text}");
        assert!(text.contains("; on this computer at "), "{text}");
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
        let mut folders = vec![s.home.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap_or_default();
                    assert!(!String::from_utf8_lossy(&bytes).contains(&encoded[..48]), "base64 kept in {path:?}");
                }
            }
        }
    }
}

/// The observer is separately billed on each look. Drive a real harness tool event after
/// admission, after revocation, and after native has passed the task to an unfunded harness.
#[tokio::test]
async fn the_worker_observer_checks_permission_at_each_look_and_driver_change() {
    use nypi_core::pulse::PulseKind;
    for (starts_native, revoke, should_look) in [(false, false, true), (false, true, false), (true, false, false)] {
        let begin = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let agent = Agent::new(vec![vec![
            Step::WaitForSteer(begin.clone()),
            Step::Update(call("check", "read_file", "read", json!({"path":"fixture.txt"}), None)),
            done("check", "fixture"),
            Step::WaitForSteer(finish.clone()),
            said("Done: inspected."),
            Step::End("end_turn"),
        ]]);
        let observed = Arc::new(Notify::new());
        let counted = observed.clone();
        let calls = AtomicUsize::new(0);
        let native = FauxProvider::answering(move |_| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 && starts_native {
                return Some(FauxResponse::error("the provider refused this model"));
            }
            counted.notify_one();
            Some(FauxResponse::text(r#"{"assessment":"Observed","steer":""}"#))
        });
        let order = if starts_native { json!(["native", "codex"]) } else { json!(["agy", "native"]) };
        let config = json!({"tasks":{"runnerOrder":order},"thinking":{"enabled":true,"workerCadenceTurns":1},
                            "reflection":{"mode":"off"},"retry":{"enabled":false}});
        let mut s = setup(Some(agent.connector()), &native, config);
        let started = s.pool.start(brief("Inspect the fixture"), PulseSource::module("test"), None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while agent.log.lock().unwrap().prompts.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("harness running");
        let bus = s.owner.with(|runtime| Box::pin(async { runtime.pulses().root() })).await.unwrap();
        // An independently opened scope with the same name is another thread. The root subscription
        // observes the one running task in this isolated home, including a handoff to a new driver.
        let mut turns = bus.subscribe("test-receipt", &[PulseKind::TurnCompleted]);
        if revoke {
            Settings::save_global(&Paths { home: s.home.path().into() }, &["tasks", "runnerOrder"], json!(["agy"]))
                .unwrap();
        }
        begin.notify_one();
        let pulse =
            tokio::time::timeout(Duration::from_secs(5), turns.recv()).await.unwrap().expect("actual tool turn");
        assert!(
            matches!(pulse.payload, nypi_core::pulse::PulsePayload::TurnCompleted { task: Some(id), ref recent_calls_digest, .. }
            if id == started.task.0 && !recent_calls_digest.is_empty())
        );
        // Keep the real task open so settling it cannot cancel a wrongly submitted look.
        let limit = if should_look { Duration::from_secs(5) } else { Duration::from_millis(200) };
        let saw = tokio::time::timeout(limit, observed.notified()).await.is_ok();
        finish.notify_one();
        let (_, outcome) = settled(&mut s.events).await;
        assert_eq!(outcome.unwrap().answer, "Done: inspected.");
        assert_eq!(saw, should_look, "starts_native={starts_native}, revoke={revoke}");
        // Account for the observer separately from either worker driver.
        let paths = Paths { home: s.home.path().into() };
        let bill = nypi_core::read_model::Economics::over(
            &Default::default(),
            &paths,
            0,
            chrono::Utc::now().timestamp_millis() + 1,
        )
        .unwrap();
        let observer = bill.services.get(&nypi_core::oneshot::ModelService::Observer);
        assert_eq!(observer.map_or(0, |row| row.calls), u64::from(should_look));
    }
}

/// A tool question can arrive after a settings edit. Only admission and the current suffix
/// together may spend on an external worker's Guardian.
#[tokio::test]
async fn guardian_spending_follows_the_admitted_worker_through_a_live_edit() {
    for (admitted, current, expected) in [
        (json!(["agy"]), json!(["agy", "native"]), 0),
        (json!(["agy", "native"]), json!(["agy", "native"]), 1),
        (json!(["agy", "native"]), json!(["native", "agy"]), 0),
    ] {
        let hold = Arc::new(Notify::new());
        let query = json!({"toolCallId":"q","name":"call_mcp_tool","kind":"other",
            "rawInput":{"ServerName":"fixture","ToolName":"lookup","Arguments":{}}});
        let agent = Agent::new(vec![vec![
            Step::WaitForSteer(hold.clone()),
            Step::Ask(query),
            failed("q"),
            said("Done: reviewed the request."),
            Step::End("end_turn"),
        ]]);
        // A contacted reviewer also asks the user, so both paths settle the same way.
        let native = FauxProvider::new(vec![FauxResponse::text("Please ask the user.")]);
        let mut s = setup(
            Some(agent.connector()),
            &native,
            json!({
                "tasks":{"runnerOrder":admitted}, "approval":{"guardian":{"model":"faux/faux-1"}},
                "reflection":{"mode":"off"}, "retry":{"enabled":false},
            }),
        );
        s.pool.start(brief("Look up the fixture"), PulseSource::module("test"), None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while agent.log.lock().unwrap().prompts.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("worker prompt admitted");
        Settings::save_global(&Paths { home: s.home.path().into() }, &["tasks", "runnerOrder"], current).unwrap();
        hold.notify_one();
        let request = tokio::time::timeout(Duration::from_secs(5), s.approvals.recv()).await.unwrap();
        let Some(Approval::Asked(request)) = request else { panic!("expected a user question") };
        request.deny(None);
        let _ = settled(&mut s.events).await;
        assert_eq!(native.requests().len(), expected);
    }
}

/// A provider retry is a second paid request. Revoking native while the first attempt is
/// in flight must stop a later attempt for each service, even when the runtime remains alive.
#[tokio::test]
async fn revoking_native_stops_retries_of_an_admitted_workers_paid_services() {
    use nypi_ai::providers::faux::FauxStep;
    use nypi_core::oneshot::ModelService;
    let mut counts = Vec::new();
    for service in [ModelService::Reflection, ModelService::Guardian, ModelService::Observer] {
        let finish = Arc::new(Notify::new());
        let mut steps = match service {
            ModelService::Guardian => vec![
                Step::Ask(json!({"toolCallId":"q", "name":"call_mcp_tool","kind":"other",
                    "rawInput":{"ServerName":"fixture","ToolName":"lookup","Arguments":{}}})),
                failed("q"),
            ],
            ModelService::Observer => vec![
                Step::Update(call("checked", "read_file", "read", json!({"path":"fixture.txt"}), None)),
                done("checked", "fixture"),
                Step::WaitForSteer(finish.clone()),
            ],
            _ => Vec::new(),
        };
        steps.extend([said("Done: checked."), Step::End("end_turn")]);
        let agent = Agent::new(vec![steps]);
        let release = Arc::new(Notify::new());
        let mut error = FauxResponse::error("Stream error: error decoding response body");
        error.steps.push(FauxStep::Hold(release.clone()));
        let native = FauxProvider::new(vec![error, FauxResponse::text("ask the user")]);
        let settings = json!({
            "tasks":{"runnerOrder":["agy","native"]}, "retry":{"maxRetries":1,"baseDelayMs":1},
            "approval":{"guardian":{"model":"faux/faux-1"}},
            "reflection":{"mode": if service == ModelService::Reflection {"always"} else {"off"}},
            "thinking":{"enabled":service == ModelService::Observer, "workerCadenceTurns":1}
        });
        let mut s = setup(Some(agent.connector()), &native, settings);
        let paths = Paths { home: s.home.path().into() };
        s.pool.start(brief("Check one fixture"), PulseSource::module("test"), None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while native.requests().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the admitted paid attempt");
        Settings::save_global(&paths, &["tasks", "runnerOrder"], json!(["agy"])).unwrap();
        release.notify_one();
        if service == ModelService::Guardian {
            let Some(Approval::Asked(request)) =
                tokio::time::timeout(Duration::from_secs(5), s.approvals.recv()).await.unwrap()
            else {
                panic!("the tool question must reach the user");
            };
            request.deny(None);
        }
        if service == ModelService::Observer {
            // Keep the task running until the observer has recorded a terminal outcome.
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let finished = std::fs::read_dir(paths.audit()).unwrap().flatten().any(|entry| {
                        std::fs::read_to_string(entry.path())
                            .unwrap_or_default()
                            .lines()
                            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                            .any(|record| record["source"] == "thinking" && record["payload"]["observed"].is_object())
                    });
                    if finished {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("observer finished while the worker was running");
            finish.notify_one();
        }
        let _ = settled(&mut s.events).await;
        s.owner.with(|runtime| Box::pin(runtime.wait_reflections(Duration::from_secs(5)))).await.unwrap();
        let bill = nypi_core::read_model::Economics::over(
            &Default::default(),
            &paths,
            0,
            chrono::Utc::now().timestamp_millis() + 1,
        )
        .unwrap();
        counts.push((service, native.requests().len(), bill.services[&service].calls));
    }
    assert_eq!(
        counts,
        [(ModelService::Reflection, 1, 1), (ModelService::Guardian, 1, 1), (ModelService::Observer, 1, 1)],
        "provider requests and usage receipts after revocation"
    );
}

/// A role edit applies to a later task. Enabling native during a harness-only task cannot
/// spend on that task's reflection, and revoking native still stops a pending reflection.
#[tokio::test]
async fn paid_worker_services_require_permission_at_admission_and_at_the_call() {
    let release = Arc::new(Notify::new());
    let turn = || vec![Step::WaitForSteer(release.clone()), said("Done: reviewed."), Step::End("end_turn")];
    let agent = Agent::new(vec![turn(), turn(), turn()]);
    let native = FauxProvider::new(vec![FauxResponse::text(r#"{"lessons":["Check the route"],"skill_proposals":[]}"#)]);
    let settings = json!({"tasks":{"runnerOrder":["agy"]},"reflection":{"mode":"always"}});
    let mut s = setup(Some(agent.connector()), &native, settings);
    let paths = Paths { home: s.home.path().into() };
    for (round, native_allowed, calls) in [(0, true, 0), (1, true, 1), (2, false, 1)] {
        let started = s.pool.start(brief("Review the route"), PulseSource::module("test"), None).await.unwrap();
        // The worker is admitted before the owner changes the policy. Its held prompt prevents settlement.
        let order = if native_allowed { json!(["agy", "native"]) } else { json!(["agy"]) };
        Settings::save_global(&paths, &["tasks", "runnerOrder"], order).unwrap();
        release.notify_one();
        let (id, outcome) = settled(&mut s.events).await;
        assert_eq!(id, started.task);
        assert_eq!(outcome.as_ref().unwrap().answer, "Done: reviewed.");
        s.pool.settled(&id, &outcome);
        s.pool.release(&id.0, 0);
        s.owner.with(|runtime| Box::pin(runtime.wait_reflections(Duration::from_secs(10)))).await.unwrap();
        assert_eq!(native.requests().len(), calls, "native calls after case {round}");
    }
}

/// An unavailable first executor never lets an implicit task escape its ordered allowlist.
#[tokio::test]
async fn a_worker_tries_the_next_harness_and_refuses_a_removed_native_executor() {
    let next = Agent::new(vec![vec![said("Done: reviewed."), Step::End("end_turn")]]);
    *next.session.lock().unwrap() = Some(agy_session());
    let working = next.connector();
    let attempts = Arc::new(AtomicUsize::new(0));
    let count = attempts.clone();
    let connect: AcpConnector = Arc::new(move |launch| {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            Box::pin(async { Err("first harness is signed out".into()) })
        } else {
            working(launch)
        }
    });
    let config = json!({"tasks":{"runnerOrder":["agy","codex"],"codex":{"model":"gemini-4-neon-xhigh"}}});
    let native = FauxProvider::new(vec![]);
    let mut setup = setup(Some(connect), &native, config);
    let started = setup.pool.start(brief("Check this"), PulseSource::module("test"), None).await.unwrap();
    assert_eq!(started.runner, WorkerRunner::Acp("codex".into()));
    assert_eq!(settled(&mut setup.events).await.0, started.task);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(next.log.lock().unwrap().set.iter().any(|(_, id)| id == "gemini-4-neon-xhigh"));
    let named = TaskBrief { runner: WorkerRunner::Native, ..brief("Check again") };
    assert!(setup.pool.start(named, PulseSource::module("test"), None).await.is_err());
    assert!(native.requests().is_empty());
}

/// An ordered Worker may reach native before another harness. Only a provider failure on
/// the untouched first prompt can move to a fresh harness on the same task.
#[tokio::test]
async fn a_native_worker_refusal_can_hand_an_untouched_brief_to_a_later_harness() {
    for (starts_external, acted) in [(false, false), (true, false), (false, true)] {
        let first = Agent::new(vec![vec![Step::End("quota_exceeded")]]);
        let last = Agent::new(vec![vec![said("Done: checked by Codex."), Step::End("end_turn")]]);
        let (a, b) = (first.connector(), last.connector());
        let connect: AcpConnector = Arc::new(move |launch| if launch.program == "agy" { a(launch) } else { b(launch) });
        let mut replies = Vec::new();
        if acted {
            replies.push(FauxResponse::tool_call("file", "write", json!({"path":"original.txt","content":"one"})));
        }
        replies.push(FauxResponse::error("the provider refused this model"));
        let native = FauxProvider::new(replies);
        let order = if starts_external { json!(["agy", "native", "codex"]) } else { json!(["native", "codex"]) };
        let config = json!({"tasks":{"runnerOrder":order},"retry":{"enabled":false},"approval":{"mode":"off"}});
        let mut s = setup(Some(connect), &native, config);
        let started = s.pool.start(brief("Inspect the plan"), PulseSource::module("test"), None).await.unwrap();
        let (id, outcome) = settled(&mut s.events).await;
        assert_eq!(id, started.task);
        let outcome = outcome.unwrap();
        if acted {
            assert_eq!(outcome.final_stop, Some(nypi_ai::StopReason::Error));
            assert!(last.log.lock().unwrap().prompts.is_empty(), "a dispatched tool prevents replay");
            assert_eq!(std::fs::read_to_string(s.work.path().join("original.txt")).unwrap(), "one");
        } else {
            assert_eq!(outcome.answer, "Done: checked by Codex.", "{:?}", outcome.error);
            let log = last.log.lock().unwrap();
            assert_eq!(log.prompts.len(), 1);
            assert!(log.prompts[0].contains("Inspect the plan"));
        }
    }
}

/// An account refusal on an already opened session stays on the same ledger task and slot.
/// The next task skips the failed harness. A zero cooldown immediately probes for recovery.
#[tokio::test]
async fn worker_account_refusals_follow_both_orders_and_recover() {
    for (first_name, second_name) in [("agy", "codex"), ("codex", "agy")] {
        let refusal = if first_name == "agy" {
            vec![said("⚠ Your AI credits balance "), said("is too low to continue."), Step::RefusedBeforeInference]
        } else {
            vec![Step::End("rate_limited")]
        };
        let first = Agent::new(vec![refusal, vec![said("Done: recovered"), Step::End("end_turn")]]);
        let second = Agent::new(vec![
            vec![said("Done: alternate"), Step::End("end_turn")],
            vec![said("Done: alternate"), Step::End("end_turn")],
        ]);
        let (a, b) = (first.connector(), second.connector());
        let connector: AcpConnector =
            Arc::new(move |launch| if launch.program == first_name { a(launch) } else { b(launch) });
        let native = FauxProvider::new(vec![]);
        let settings = json!({"tasks":{"runnerOrder":[first_name, second_name]}});
        let mut s = setup(Some(connector), &native, settings);
        for n in 0..3 {
            if n == 2 {
                nypi_core::config::Settings::save_global(
                    &Paths { home: s.home.path().into() },
                    &["principal", "fallbackCooldownSeconds"],
                    json!(0),
                )
                .unwrap();
            }
            let started = s.pool.start(brief("Check the report"), PulseSource::module("test"), None).await.unwrap();
            let (id, outcome) = settled(&mut s.events).await;
            assert_eq!(id, started.task);
            let outcome = outcome.unwrap();
            assert_eq!(
                outcome.answer,
                if n == 2 { "Done: recovered" } else { "Done: alternate" },
                "{:?}",
                outcome.error
            );
        }
        until_alert(&s.alerts, "is unavailable").await;
        let alerts = s.alerts.lock().unwrap();
        assert_eq!(alerts.iter().filter(|a| a.contains("is unavailable")).count(), 1);
        assert!(alerts.iter().any(|a| a.contains(second_name)));
        assert_eq!(first.log.lock().unwrap().launches.len(), 2);
        assert_eq!(second.log.lock().unwrap().launches.len(), 2);
        assert!(native.requests().is_empty());
    }
}

/// A fresh refusal renews the recorded cooldown even when the account reason did not change.
#[tokio::test]
async fn a_repeated_account_refusal_survives_restart_and_keeps_its_latest_time() {
    use nypi_core::acp_worker::HarnessCheck;
    let first = Agent::new(vec![vec![Step::End("quota_exceeded")], vec![Step::End("quota_exceeded")]]);
    let alternate = Agent::new(vec![
        vec![said("Done: alternate"), Step::End("end_turn")],
        vec![said("Done: alternate"), Step::End("end_turn")],
    ]);
    let (a, b) = (first.connector(), alternate.connector());
    let connect: AcpConnector = Arc::new(move |launch| if launch.program == "agy" { a(launch) } else { b(launch) });
    let native = FauxProvider::new(vec![]);
    let config = json!({"tasks":{"runnerOrder":["agy","codex"]}, "principal":{"fallbackCooldownSeconds":300}});
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("run/harness-checks.jsonl");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let previous = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let old = json!({"agent":"agy","passed":false,"at":previous,"unavailable":"quota"});
    std::fs::write(&file, format!("{old}\n")).unwrap();
    // A more recent diagnostic that never reached the account cannot extend the old refusal.
    HarnessCheck::record(&Paths { home: home.path().into() }, "agy".into(), false, None).unwrap();
    let mut pool = setup_in(home, Some(connect.clone()), &native, config.clone());
    pool.pool.start(brief("Check the report"), PulseSource::module("test"), None).await.unwrap();
    assert_eq!(settled(&mut pool.events).await.1.unwrap().answer, "Done: alternate");
    let paths = Paths { home: pool.home.path().into() };
    let shown = HarnessCheck::latest(&paths).unwrap().remove("agy").unwrap();
    let live = HarnessCheck::in_process(&paths.home, None, "agy").unwrap();
    let disk = std::fs::read(&file).unwrap();
    // Use the saved bytes in a distinct home so the next pool cannot share the first one's memory.
    let fresh = tempfile::tempdir().unwrap();
    let recovered_file = fresh.path().join("run/harness-checks.jsonl");
    std::fs::create_dir_all(recovered_file.parent().unwrap()).unwrap();
    std::fs::write(recovered_file, disk).unwrap();
    let mut restarted = setup_in(fresh, Some(connect), &native, config);
    restarted.pool.start(brief("Check after restart"), PulseSource::module("test"), None).await.unwrap();
    assert_eq!(settled(&mut restarted.events).await.1.unwrap().answer, "Done: alternate");
    assert_eq!(first.log.lock().unwrap().prompts.len(), 1, "the renewed cooldown must survive restart");
    assert_eq!(alternate.log.lock().unwrap().prompts.len(), 2);
    assert_ne!(shown.at, previous, "the settings page must receive the latest refusal time");
    assert_eq!(shown.at, live.at, "the device card and settings read the same observation");
    assert!(!pool.alerts.lock().unwrap().iter().any(|a| a.contains("is unavailable")));
    assert!(native.requests().is_empty());
}

/// A failed launch is not evidence about the account; a successful self-check is.
#[tokio::test]
async fn a_live_worker_obeys_only_conclusive_account_checks() {
    use nypi_core::acp_worker::HarnessCheck;
    use nypi_node::proto::HarnessUnavailable;
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    HarnessCheck::observed(&paths, "agy".into(), false, None, Some(HarnessUnavailable::Quota)).unwrap();
    HarnessCheck::record(&paths, "agy".into(), false, None).unwrap();
    let first = Agent::new(vec![vec![said("Done: first"), Step::End("end_turn")]]);
    let alternate = Agent::new(vec![vec![said("Done: alternate"), Step::End("end_turn")]]);
    let (a, b) = (first.connector(), alternate.connector());
    let connect: AcpConnector = Arc::new(move |launch| if launch.program == "agy" { a(launch) } else { b(launch) });
    let native = FauxProvider::new(vec![]);
    let mut s = setup_in(home, Some(connect), &native, json!({"tasks":{"runnerOrder":["agy","codex"]}}));
    for expected in ["Done: alternate", "Done: first"] {
        if expected == "Done: first" {
            // A real prompt can prove access even if a later Fabric diagnostic failed.
            HarnessCheck::record(&paths, "agy".into(), false, Some(true)).unwrap();
        }
        s.pool.start(brief("Choose an executor"), PulseSource::module("test"), None).await.unwrap();
        assert_eq!(settled(&mut s.events).await.1.unwrap().answer, expected);
    }
    assert_eq!(first.log.lock().unwrap().prompts.len(), 1);
    assert_eq!(alternate.log.lock().unwrap().prompts.len(), 1);
    assert!(native.requests().is_empty());
}

/// Losing the receipt write during recovery must not leave the old refusal on disk forever.
#[tokio::test]
async fn a_new_success_repairs_an_unsaved_account_recovery() {
    use nypi_core::acp_worker::HarnessCheck;
    let good = || vec![said("Done: first"), Step::End("end_turn")];
    let first = Agent::new(vec![vec![Step::End("quota_exceeded")], good(), good()]);
    let alternate = Agent::new(vec![vec![said("Done: alternate"), Step::End("end_turn")]]);
    let (a, b) = (first.connector(), alternate.connector());
    let connect: AcpConnector = Arc::new(move |launch| if launch.program == "agy" { a(launch) } else { b(launch) });
    let native = FauxProvider::new(vec![]);
    let config = json!({"tasks":{"runnerOrder":["agy","codex"]},"principal":{"fallbackCooldownSeconds":0}});
    let mut s = setup(Some(connect), &native, config);
    let paths = Paths { home: s.home.path().into() };
    let journal = paths.home.join("run/harness-checks.jsonl");
    let saved = journal.with_extension("saved");
    for (n, expected) in ["Done: alternate", "Done: first", "Done: first"].into_iter().enumerate() {
        if n == 1 {
            std::fs::rename(&journal, &saved).unwrap();
            std::fs::create_dir(&journal).unwrap();
        } else if n == 2 {
            std::fs::remove_dir(&journal).unwrap();
            std::fs::rename(&saved, &journal).unwrap();
        }
        s.pool.start(brief("Verify this file"), PulseSource::module("test"), None).await.unwrap();
        assert_eq!(settled(&mut s.events).await.1.unwrap().answer, expected);
    }
    let check = HarnessCheck::latest(&paths).unwrap().remove("agy").unwrap();
    assert!(check.passed && check.unavailable.is_none(), "recovery must survive the next restart");
    assert_eq!(first.log.lock().unwrap().prompts.len(), 3);
    assert!(native.requests().is_empty());
}

/// A quota notice can end a successful protocol exchange while the account cannot serve any work.
#[tokio::test]
async fn self_check_records_quota_without_running_another_prompt() {
    let agent =
        Agent::new(vec![vec![said("⚠ Your AI credits balance is too low to continue."), Step::RefusedBeforeInference]]);
    let folder = tempfile::tempdir().unwrap();
    let launch = AcpLaunch {
        codex: None,
        program: "played".into(),
        args: vec![],
        env: vec![],
        env_clear: vec![],
        cwd: folder.path().into(),
    };
    let report = nypi_core::acp_worker::check("agy", launch, agent.connector(), true, None).await;
    assert_eq!(report.unavailable, Some(nypi_node::proto::HarnessUnavailable::Quota));
    assert!(report.lines.iter().any(|line| !line.ok));
    assert_eq!(agent.log.lock().unwrap().prompts.len(), 1);
}

/// A settled external session cannot take a new round after its harness is disabled.
#[tokio::test]
async fn disabling_a_worker_profile_takes_effect_before_its_next_round() {
    let agent = Agent::new(vec![vec![said("Done: first round"), Step::End("end_turn")]]);
    let native = FauxProvider::new(vec![]);
    let mut s = setup(Some(agent.connector()), &native, json!({"tasks":{"runnerOrder":["agy","codex"]}}));
    let first = s.pool.start(brief("First round"), PulseSource::module("test"), None).await.unwrap();
    let (id, outcome) = settled(&mut s.events).await;
    assert_eq!(id, first.task);
    s.pool.settled(&id, &outcome);
    nypi_core::config::Settings::save_global(
        &Paths { home: s.home.path().into() },
        &["tasks", "agy", "enabled"],
        json!(false),
    )
    .unwrap();
    let error = s.pool.continue_task(&id.0, "Second round", 2, PulseSource::module("test"), None).await.unwrap_err();
    assert!(error.contains("turned off"), "{error}");
    assert_eq!(agent.log.lock().unwrap().prompts.len(), 1);
    assert!(native.requests().is_empty());
}

/// A send-back keeps its task and report if the current native executor has been removed.
#[tokio::test]
async fn native_send_back_respects_revoked_membership() {
    let native = FauxProvider::new(vec![FauxResponse::text("Done: first round")]);
    let mut s = setup(None, &native, json!({"tasks":{"runnerOrder":["native"]}}));
    let first = s.pool.start(brief("Check once"), PulseSource::module("test"), None).await.unwrap();
    let (id, outcome) = settled(&mut s.events).await;
    assert_eq!(id, first.task);
    s.pool.settled(&id, &outcome);
    nypi_core::config::Settings::save_global(
        &Paths { home: s.home.path().into() },
        &["tasks", "runnerOrder"],
        json!(["agy", "codex"]),
    )
    .unwrap();
    assert!(s.pool.continue_task(&id.0, "Check again", 2, PulseSource::module("test"), None).await.is_err());
    assert_eq!(native.requests().len(), 1);
}

/// A completed tool result makes even a structured service refusal ineligible for fresh replay.
#[tokio::test]
async fn quota_after_tool_execution_retains_the_failed_task_and_evidence() {
    let agent = Agent::new(vec![vec![
        Step::Update(call("r1", "read_file", "read", json!({"path":"notes"}), None)),
        done("r1", "Read once"),
        Step::End("quota_exceeded"),
    ]]);
    let called = agent.connector();
    let connector: AcpConnector = Arc::new(move |launch| {
        assert_eq!(launch.program, "agy");
        called(launch)
    });
    let native = FauxProvider::new(vec![]);
    let mut s = setup(Some(connector), &native, json!({"tasks":{"runnerOrder":["agy","codex","native"]}}));
    s.pool.start(brief("Read once"), PulseSource::module("test"), None).await.unwrap();
    let (_, result) = settled(&mut s.events).await;
    let result = result.unwrap();
    assert_eq!(result.final_stop, Some(nypi_ai::StopReason::Error));
    assert!(result.new_messages.iter().any(|m| matches!(m, Message::ToolResult(_))));
    assert!(native.requests().is_empty());
}

/// A second harness can take time to open and then fail. Recheck the user's native permission
/// after that wait before letting the next candidate receive a prompt.
#[tokio::test]
async fn a_worker_handoff_rechecks_native_permission_after_a_slow_candidate() {
    for revoked in [true, false] {
        let first = Agent::new(vec![vec![Step::End("quota_exceeded")]]);
        let opening = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let connect: AcpConnector = {
            let (first, opening, release) = (first.connector(), opening.clone(), release.clone());
            Arc::new(move |launch| {
                if launch.program == "agy" {
                    return first(launch);
                }
                let (opening, release) = (opening.clone(), release.clone());
                Box::pin(async move {
                    opening.notify_one();
                    release.notified().await;
                    Err("the second fixture could not launch".into())
                })
            })
        };
        let native = FauxProvider::new(vec![FauxResponse::text("Done: the native candidate ran.")]);
        let mut s = setup(
            Some(connect),
            &native,
            json!({"tasks":{"runnerOrder":["agy","codex","native"]},"reflection":{"mode":"off"}}),
        );
        s.pool.start(brief("Inspect the fixture"), PulseSource::module("test"), None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), opening.notified()).await.expect("second candidate opening");
        if revoked {
            Settings::save_global(
                &Paths { home: s.home.path().into() },
                &["tasks", "runnerOrder"],
                json!(["agy", "codex"]),
            )
            .unwrap();
        }
        release.notify_one();
        let _ = settled(&mut s.events).await;
        assert_eq!(native.requests().len(), usize::from(!revoked), "revoked={revoked}");
    }
}

/// Startup can wait on a harness before the task is accepted. Revoke native from another
/// setting write while it waits and verify that the model receives no first prompt.
#[tokio::test]
async fn a_worker_handoff_rechecks_native_permission_during_pool_admission() {
    let opening = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let connect: AcpConnector = {
        let (opening, release) = (opening.clone(), release.clone());
        Arc::new(move |_| {
            let (opening, release) = (opening.clone(), release.clone());
            Box::pin(async move {
                opening.notify_one();
                release.notified().await;
                Err("fixture startup failed".into())
            })
        })
    };
    let native = FauxProvider::new(vec![FauxResponse::text("Done: the native candidate ran.")]);
    let mut s = setup(Some(connect), &native, json!({"tasks":{"runnerOrder":["agy","native"]}}));
    let paths = Paths { home: s.home.path().into() };
    let edit = async {
        tokio::time::timeout(Duration::from_secs(5), opening.notified())
            .await
            .expect("admission waits for the harness");
        Settings::save_global(&paths, &["tasks", "runnerOrder"], json!(["agy"])).unwrap();
        release.notify_one();
    };
    let (result, ()) = tokio::join!(s.pool.start(brief("Check the fixture"), PulseSource::module("test"), None), edit);
    if result.is_ok() {
        let _ = settled(&mut s.events).await;
    }
    assert!(native.requests().is_empty(), "native got a prompt after removal during admission");
    assert!(result.is_err());
}

/// An expressly allowed native fallback receives the original worker brief on the same task.
#[tokio::test]
async fn a_clean_refusal_can_pass_the_original_brief_to_an_enabled_native_worker() {
    let agent = Agent::new(vec![vec![Step::End("quota_exceeded")]]);
    let native = FauxProvider::new(vec![FauxResponse::text("Done: checked")]);
    let mut s = setup(Some(agent.connector()), &native, json!({"tasks":{"runnerOrder":["agy","native"]}}));
    let started = s.pool.start(brief("Check this"), PulseSource::module("test"), None).await.unwrap();
    let (id, outcome) = settled(&mut s.events).await;
    assert_eq!(id, started.task);
    assert_eq!(outcome.unwrap().answer, "Done: checked");
    let requests = native.requests();
    assert_eq!(requests.len(), 1);
    assert!(matches!(requests[0].messages.last(),Some(Message::User(u)) if text_of(&u.content) == "Topic: Check this"));
}

/// Both external planes keep the Guard and user approval when a model review would spend native tokens.
#[tokio::test]
async fn harness_only_approvals_reach_the_user_without_running_the_native_reviewer() {
    let native = FauxProvider::new(vec![]);
    let (home, inspector, mut approvals) = reviewed(&native, 5);
    let paths = Paths { home: home.path().into() };
    for plane in ["tasks", "principal"] {
        Settings::save_global(&paths, &[plane, "runnerOrder"], json!(["agy", "codex"])).unwrap();
    }
    let answer = tokio::spawn(async move {
        let mut asked = 0;
        while let Some(approval) = approvals.recv().await {
            if let Approval::Asked(request) = approval {
                request.deny(None);
                asked += 1;
                if asked == 2 {
                    break;
                }
            }
        }
        asked
    });
    for origin in [
        ApprovalOrigin::Acp { native_admitted: true, agent: "agy".into(), task_id: "task".into(), device: None },
        ApprovalOrigin::Principal {
            native_admitted: true,
            agent: "codex".into(),
            activation: "activation".into(),
            session: "thread".into(),
        },
    ] {
        let request = ExternalApprovalRequest { origin, ..external("git push origin feature") };
        assert!(matches!(inspector.approve_external(request).await, ExternalDecision::Deny(_)));
    }
    assert_eq!(answer.await.unwrap(), 2);
    assert!(native.requests().is_empty());
}

/// A harness that could not build its executor ends the turn with that banner alone: the run
/// fails with the whole diagnostic, scrubbed, and its session is let go, so the next run opens one
/// of its own rather than prompting a broken session again.
#[tokio::test]
async fn an_executor_failure_banner_fails_the_run_and_lets_its_session_go() {
    let played = Agent::new(vec![
        vec![
            said("\u{26A0}\u{FE0F} failed to construct executor: "),
            said(&format!("profile {SECRET} missing\n")),
            Step::End("end_turn"),
        ],
        vec![said("Done: looked."), Step::End("end_turn")],
    ]);
    let mut driven = Driven::new(&played);
    nypi_vault::secrets::SecretStore::open(driven._home.path())
        .unwrap()
        .set(&nypi_vault::secrets::Handle::parse("api/main").unwrap(), SECRET)
        .unwrap();
    let messages = driven.run("Look around").await;
    let Some(Message::Assistant(last)) = messages.last() else { panic!("{messages:?}") };
    assert_eq!(last.stop_reason, nypi_ai::StopReason::Error);
    let error = last.error_message.clone().unwrap();
    assert!(error.starts_with("agy failed to construct executor: profile "), "{error}");
    assert!(error.ends_with(" missing") && !error.contains(SECRET), "scrubbed, whole: {error}");

    let messages = driven.run("Look again").await;
    let Some(Message::Assistant(last)) = messages.last() else { panic!("{messages:?}") };
    assert_eq!(last.stop_reason, nypi_ai::StopReason::Stop);
    let log = played.log.lock().unwrap();
    assert_eq!((log.sessions, log.launches.len(), log.prompts.len()), (2, 2, 2), "a session of its own");
}

/// What only looks like the banner is a reply: more lines, a quotation, a thought, or a call.
#[tokio::test]
async fn what_only_mentions_the_banner_is_a_reply() {
    let banner = "failed to construct executor: no profile";
    let read = call("c1", "read_file", "read", json!({ "Path": "a.txt" }), None);
    let played = Agent::new(vec![
        vec![said(&format!("{banner}\nso I used the default.")), Step::End("end_turn")],
        vec![said(&format!("The log said \"{banner}\".")), Step::End("end_turn")],
        vec![thought("The executor"), said(banner), Step::End("end_turn")],
        vec![Step::Update(read), done("c1", "a"), said(banner), Step::End("end_turn")],
    ]);
    let mut driven = Driven::new(&played);
    for n in 0..4 {
        let messages = driven.run("Look").await;
        let Some(Message::Assistant(last)) = messages.last() else { panic!("{messages:?}") };
        assert_eq!(last.stop_reason, nypi_ai::StopReason::Stop, "turn {n}");
    }
    assert_eq!(played.log.lock().unwrap().sessions, 1, "the session is kept");
}

/// An agent that advertises an empty model catalog is never prompted: the session is asked for
/// again within the same tries, and the task fails as one whose session could not be opened.
#[tokio::test]
async fn an_empty_model_catalog_is_never_prompted() {
    let played = Agent::new(vec![vec![said("Done: looked."), Step::End("end_turn")]]);
    *played.session.lock().unwrap() =
        Some(json!({ "models": { "currentModelId": "", "availableModels": [{ "modelId": " " }] } }));
    let mut driven = Driven::new(&played);
    let messages = driven.run("Look around").await;
    let Some(Message::Assistant(last)) = messages.last() else { panic!("{messages:?}") };
    assert_eq!(last.stop_reason, nypi_ai::StopReason::Error);
    let error = last.error_message.clone().unwrap();
    assert!(error.contains("could not open a session") && error.contains("model catalog"), "{error}");
    let log = played.log.lock().unwrap();
    assert_eq!((log.new_asked, log.prompts.len()), (3, 0));
}
