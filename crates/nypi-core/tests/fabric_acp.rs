//! A coding agent on one device reaching the user's others through NyPi's Fabric MCP server
//! (decision D110), offline: a hub on a scripted model, a `vps` node whose harness is an ACP agent
//! played in memory, and a `laptop` node that is this computer's real node code over a folder of
//! its own. The agent calls the Fabric endpoint its node serves on the loopback, over real HTTP,
//! as agy does; the hub judges each call once (a permission request for the session's own server
//! is not asked twice, one for any other name is, and a call made with no request at all is still
//! judged); what comes back is scrubbed; and the task's evidence holds what the hub carried out,
//! though the agent reports it bare. An agent on another device is judged at that device.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nypi_ai::providers::faux::{FauxProvider, faux_model};
use nypi_core::config::{Paths, WorkerRunner};
use nypi_core::inspector::Approval;
use nypi_core::ledger::Ledger;
use nypi_core::place::{DeviceInfo, DeviceLookup, Focus};
use nypi_core::pulse::PulseSource;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use nypi_core::task_pool::{TaskBrief, TaskPool};
use nypi_core::worker::WorkerEvent;
use nypi_node::proto::{DeviceKind, HarnessDeclaration, Identity};
use nypi_node::{HarnessHost, HarnessProcess, Node, NodeLink};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

const SECRET: &str = "tok-4f9a-very-secret";

/// What the played agent does while a prompt runs.
#[derive(Clone)]
enum Step {
    Update(Value),
    /// Ask `session/request_permission` about this tool call and wait for the answer.
    Ask(Value),
    /// Call a tool of the session's Fabric MCP server over HTTP, as an MCP client does.
    Mcp(&'static str, Value),
    End,
    /// A service refusal before this request carried out any work.
    Quota,
    /// The harness ends: its stdout closes, as a process that exits.
    Exit,
}

#[derive(Default)]
struct Seen {
    /// What `session/new` was given, and where the harness was started.
    new_session: Option<Value>,
    spawned_in: Option<String>,
    spawned: usize,
    /// Detect a Codex launch even when its session cannot complete.
    codex_spawned: usize,
    answers: Vec<Value>,
    mcp_results: Vec<Value>,
}

/// The vps's harness host: an ACP agent played in memory, which runs the scripts it is given.
#[derive(Clone)]
struct PlayedAgent {
    /// The node's private self-check journal is separate from the hub's account.
    paths: Paths,
    prompts: Arc<Mutex<VecDeque<Vec<Step>>>>,
    seen: Arc<Mutex<Seen>>,
}

#[async_trait]
impl HarnessHost for PlayedAgent {
    fn declarations(&self) -> Vec<HarnessDeclaration> {
        ["agy", "codex"]
            .map(|name| HarnessDeclaration {
                profile: None,
                name: name.into(),
                protocol: "acp".into(),
                available: true,
                mcp_transport: Some(nypi_node::proto::FabricTransport::Http),
            })
            .to_vec()
    }

    /// Put the real local host's self-check results on this node's fleet report.
    fn describe_device(&self, report: &mut nypi_node::proto::Report) {
        nypi_core::device::LocalHarnessHost::new(self.paths.clone()).describe_device(report);
    }

    /// The vps's own settings say how its agy reaches the fabric: the hub does not (D111).
    fn mcp_transport(&self, _agent: &str) -> nypi_node::proto::FabricTransport {
        nypi_node::proto::FabricTransport::Http
    }

    async fn spawn(&self, agent: &str, cwd: &str, _task: Option<&str>) -> Result<HarnessProcess, String> {
        if agent == "codex" {
            self.seen.lock().unwrap().codex_spawned += 1;
            // Only this deterministic protocol peer is spawned, on the node that owns the Fabric endpoint.
            return nypi_core::acp::spawn(&nypi_core::acp::AcpLaunch {
                codex: Some(nypi_core::acp::CodexMode::Inspect),
                program: "node".into(),
                args: vec![
                    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/app-server.mjs").into(),
                    "worker".into(),
                ],
                env: vec![],
                env_clear: vec![],
                cwd: std::env::current_dir().unwrap(),
            });
        }
        assert_eq!(agent, "agy", "the hub names the harness, never a program");
        {
            let mut seen = self.seen.lock().unwrap();
            seen.spawned_in = Some(cwd.to_string());
            seen.spawned += 1;
        }
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        tokio::spawn(self.clone().serve(theirs));
        let (reader, writer) = tokio::io::split(ours);
        Ok(HarnessProcess { reader: Box::new(reader), writer: Box::new(writer), stderr: None, killer: None })
    }
}

impl PlayedAgent {
    async fn serve(self, stream: tokio::io::DuplexStream) {
        let (reader, mut writer) = tokio::io::split(stream);
        let (out, mut lines) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                // `Exit`: the harness's stdout closes, as when its process ends.
                if line.is_null() {
                    let _ = writer.shutdown().await;
                    break;
                }
                if writer.write_all(format!("{line}\n").as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let waiting: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>> = Arc::default();
        // An agent that exited reads nothing more, as a process that ended.
        let exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if exited.load(Ordering::SeqCst) {
                break;
            }
            let message: Value = serde_json::from_str(&line).unwrap();
            let id = message["id"].clone();
            match message["method"].as_str() {
                Some("initialize") => {
                    let _ = out.send(json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":1}}));
                }
                Some("session/new") => {
                    self.seen.lock().unwrap().new_session = Some(message["params"].clone());
                    let _ = out.send(json!({"jsonrpc":"2.0","id":id,"result":{"sessionId":"s1"}}));
                }
                Some("session/prompt") => {
                    let steps = self.prompts.lock().unwrap().pop_front().unwrap_or_else(|| vec![Step::End]);
                    let server = self.seen.lock().unwrap().new_session.as_ref().unwrap()["mcpServers"][0].clone();
                    tokio::spawn(play(
                        steps,
                        id,
                        server,
                        out.clone(),
                        waiting.clone(),
                        self.seen.clone(),
                        exited.clone(),
                    ));
                }
                Some(_) => {}
                None => {
                    if let Some(sender) = waiting.lock().unwrap().remove(id.as_str().unwrap_or_default()) {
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
    server: Value,
    out: mpsc::UnboundedSender<Value>,
    waiting: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>>,
    seen: Arc<Mutex<Seen>>,
    exited: Arc<std::sync::atomic::AtomicBool>,
) {
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    // The script names the server `SERVER`: the session's nonce, known once it opened.
    let name = server["name"].as_str().unwrap_or_default().to_string();
    let named = |value: Value| -> Value {
        serde_json::from_str(&value.to_string().replace("mcp_SERVER_", &format!("mcp_{name}_"))).unwrap()
    };
    for step in steps {
        let step = match step {
            Step::Update(value) => Step::Update(named(value)),
            Step::Ask(value) => Step::Ask(named(value)),
            other => other,
        };
        match step {
            Step::Update(update) => {
                let _ = out.send(
                    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":update}}),
                );
            }
            Step::Ask(call) => {
                let key = format!("p-{}", ASKED.fetch_add(1, Ordering::SeqCst));
                let (sender, answer) = oneshot::channel();
                waiting.lock().unwrap().insert(key.clone(), sender);
                let options =
                    json!([{"optionId":"allow","kind":"allow_once"},{"optionId":"deny","kind":"reject_once"}]);
                let _ = out.send(json!({"jsonrpc":"2.0","id":key,"method":"session/request_permission","params":{"sessionId":"s1","toolCall":call,"options":options}}));
                let answered = answer.await.unwrap_or(Value::Null);
                seen.lock().unwrap().answers.push(answered);
            }
            Step::Mcp(tool, arguments) => {
                let result = mcp_call(
                    &server,
                    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":arguments}}),
                )
                .await;
                seen.lock().unwrap().mcp_results.push(result);
            }
            Step::Quota => {
                let _ = out.send(json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"quota_exceeded"}}));
            }
            Step::End => {
                let _ = out.send(json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
            }
            Step::Exit => {
                exited.store(true, Ordering::SeqCst);
                let _ = out.send(Value::Null);
                return;
            }
        }
    }
}

/// One JSON-RPC request to the session's Fabric server, over HTTP as its `McpServer` says.
async fn mcp_call(server: &Value, body: Value) -> Value {
    let url = server["url"].as_str().expect("an http server");
    let bearer = server["headers"][0]["value"].as_str().unwrap();
    let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let body = body.to_string();
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {bearer}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    let body = answer.split_once("\r\n\r\n").unwrap().1;
    serde_json::from_str::<Value>(body).unwrap()["result"].clone()
}

/// The hub's devices: the vps and the laptop, each a node in this process.
struct Devices(Vec<Arc<dyn NodeLink>>);

impl DeviceLookup for Devices {
    fn devices(&self) -> Vec<DeviceInfo> {
        self.0
            .iter()
            .map(|node| {
                let report = node.fleet_report();
                DeviceInfo {
                    name: report.identity.name,
                    peer_key: None,
                    kind: "computer".into(),
                    system: report.identity.system,
                    home: report.identity.home,
                    connected: true,
                    tools: report.tools,
                    harnesses: report.harnesses,
                }
            })
            .collect()
    }

    fn node(&self, device: &str) -> Result<Arc<dyn NodeLink>, String> {
        self.0.iter().find(|node| node.report().identity.name == device).cloned().ok_or_else(|| format!("no {device}"))
    }
}

struct Setup {
    hub: tempfile::TempDir,
    _laptop_home: tempfile::TempDir,
    laptop_work: tempfile::TempDir,
    agent: PlayedAgent,
    pool: TaskPool,
    events: mpsc::UnboundedReceiver<WorkerEvent>,
    questions: Arc<Mutex<Vec<(String, String)>>>,
    /// Questions closed without an answer from the user.
    closed: Arc<Mutex<Vec<bool>>>,
}

fn setup(faux: &FauxProvider) -> Setup {
    setup_with(faux, json!({ "sandbox": "off" }))
}

fn setup_with(faux: &FauxProvider, hub_settings: Value) -> Setup {
    let (hub, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (laptop_home, laptop_work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(hub.path().join("settings.json"), hub_settings.to_string()).unwrap();
    // The laptop's own settings name agy, but its program is not on this laptop.
    let laptop_settings = json!({ "sandbox": "off", "tasks": { "agy": { "binary": "no-such-agent-here" } } });
    std::fs::write(laptop_home.path().join("settings.json"), laptop_settings.to_string()).unwrap();
    nypi_vault::secrets::SecretStore::open(hub.path())
        .unwrap()
        .set(&nypi_vault::secrets::Handle::parse("api/main").unwrap(), SECRET)
        .unwrap();
    std::fs::write(laptop_work.path().join("notes.txt"), format!("the deploy key is {SECRET}")).unwrap();
    let agent = PlayedAgent {
        paths: Paths { home: hub.path().join("remote-home") },
        prompts: Arc::default(),
        seen: Arc::default(),
    };
    let vps = Node::new(Identity {
        name: "vps".into(),
        kind: DeviceKind::Computer,
        system: "linux".into(),
        version: "0.0.0".into(),
        home: Some("/home/user".into()),
    })
    .with_harnesses(Arc::new(agent.clone()));
    let laptop =
        nypi_core::device::this_computer(&Paths { home: laptop_home.path().to_path_buf() }, Some("laptop")).unwrap();
    let devices = Arc::new(Devices(vec![Arc::new(vps), Arc::new(laptop)]));
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(Paths { home: hub.path().to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::New,
        devices: Some(devices),
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    // The user answers: yes, except to a push of the feature branch.
    let (approver, mut approvals) = mpsc::unbounded_channel::<Approval>();
    runtime.inspector().set_approver(approver);
    let questions: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let closed: Arc<Mutex<Vec<bool>>> = Arc::default();
    let (asked, shut) = (questions.clone(), closed.clone());
    tokio::spawn(async move {
        // A question about `hold` is left open: nobody answers it.
        let mut held = Vec::new();
        while let Some(approval) = approvals.recv().await {
            match approval {
                Approval::Asked(request) => {
                    asked.lock().unwrap().push((request.summary.clone(), request.reason.clone()));
                    if request.summary.contains("hold") {
                        held.push(request);
                    } else if request.summary.contains("feature") {
                        request.deny(Some("not that branch".into()))
                    } else {
                        request.approve()
                    }
                }
                Approval::Closed { approved, .. } => shut.lock().unwrap().push(approved),
            }
        }
    });
    let (worker, events) = nypi_core::worker::spawn(runtime);
    let pool = TaskPool::new(worker, 4, None);
    std::mem::forget(work);
    Setup { hub, _laptop_home: laptop_home, laptop_work, agent, pool, events, questions, closed }
}

async fn settled(
    events: &mut mpsc::UnboundedReceiver<WorkerEvent>,
) -> (nypi_core::ledger::TaskId, Result<nypi_core::runtime::RunOutcome, String>) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(30), events.recv()).await.expect("in time").expect("open");
        if let WorkerEvent::Settled { task, text, outcome, .. } = event {
            return (task.unwrap_or(nypi_core::ledger::TaskId(text)), outcome);
        }
    }
}

fn tool_call(id: &str, name: &str, kind: &str, input: Value) -> Value {
    json!({"sessionUpdate":"tool_call","toolCallId":id,"name":name,"kind":kind,"title":name,"status":"in_progress","rawInput":input})
}

/// As agy 1.5.13 reports a finished MCP call: no content, no output.
fn bare_completion(id: &str) -> Step {
    Step::Update(json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"completed"}))
}

fn on_vps(topic: &str) -> TaskBrief {
    TaskBrief {
        topic: topic.into(),
        place: Some(Focus { device: Some("vps".into()), folder: "/srv/app".into() }),
        spawned_by_activation: Some("a-1".into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn an_agent_on_one_device_reaches_another_through_the_fabric_judged_once() {
    let faux = FauxProvider::new(vec![]);
    let mut s = setup(&faux);
    let notes = s.laptop_work.path().join("notes.txt");
    let written = s.laptop_work.path().join("out.txt");
    let read = json!({ "device": "laptop", "path": notes });
    let push = json!({ "device": "laptop", "command": "git push origin main", "toolSummary": "Push" });
    let write = json!({ "device": "laptop", "path": written, "content": "ok" });
    // The server's name is the session's nonce: the agent learns it from `session/new`.
    let name = |tool: &str| format!("mcp_SERVER_{tool}");
    *s.agent.prompts.lock().unwrap() = VecDeque::from(vec![vec![
        // 1. Asked first, as agy does: answered at once; the hub's gate judges the call itself.
        Step::Update(tool_call(
            "c1",
            &name("nypi_read"),
            "other",
            json!({ "device": "laptop", "path": notes, "toolSummary": "Read notes" }),
        )),
        Step::Ask(json!({ "toolCallId": "c1", "name": name("nypi_read"), "kind": "other" })),
        Step::Mcp("nypi_read", read),
        bare_completion("c1"),
        // 2. A push: the agent's request is answered at once, the hub asks the user once.
        Step::Update(tool_call("c2", &name("nypi_bash"), "other", push.clone())),
        Step::Ask(json!({ "toolCallId": "c2", "name": name("nypi_bash"), "kind": "other" })),
        Step::Mcp("nypi_bash", json!({ "device": "laptop", "command": "git push origin main" })),
        bare_completion("c2"),
        // 3. Another server's name is not this session's: judged as any request.
        Step::Ask(
            json!({ "toolCallId": "c3", "name": "mcp_other_server_nypi_bash", "kind": "execute", "rawInput": { "CommandLine": "git push origin main" } }),
        ),
        // 4. No request at all: the hub's gate still asks, and the user says no.
        Step::Mcp("nypi_bash", json!({ "device": "laptop", "command": "git push origin feature" })),
        // 5. A write on the laptop that nothing looks at afterwards.
        Step::Update(tool_call("c5", &name("nypi_write"), "other", write.clone())),
        Step::Mcp("nypi_write", write),
        bare_completion("c5"),
        Step::Update(
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Done: read the notes [t1] and wrote out.txt [t3]"}}),
        ),
        Step::End,
    ]]);
    let started = s.pool.start(on_vps("Check the laptop's notes"), PulseSource::module("test"), None).await.unwrap();
    assert_eq!(started.runner, WorkerRunner::Acp("agy".into()), "the vps hosts agy: the task goes there");
    let (task, outcome) = settled(&mut s.events).await;
    let outcome = outcome.unwrap();

    let seen = s.agent.seen.lock().unwrap();
    // Started on the vps, in the vps's folder, never the hub's.
    assert_eq!(seen.spawned_in.as_deref(), Some("/srv/app"));
    let new_session = seen.new_session.clone().unwrap();
    assert_eq!(new_session["cwd"], "/srv/app");
    let server = new_session["mcpServers"][0].clone();
    let server_name = server["name"].as_str().unwrap().to_string();
    assert!(server_name.starts_with("nypi_") && server_name.len() == 13, "{server_name}");
    assert_eq!(server["type"], "http");
    assert!(server["url"].as_str().unwrap().starts_with("http://127.0.0.1:"));
    // Answers to the agent's requests: the session's own server's at once, the spoofed one's
    // after the user said yes.
    let options: Vec<&str> =
        seen.answers.iter().map(|answer| answer["outcome"]["optionId"].as_str().unwrap_or("cancelled")).collect();
    assert_eq!(options, ["allow", "allow", "allow"]);
    // What came back to the agent: scrubbed, and the user's no for the feature push.
    let results = seen.mcp_results.clone();
    drop(seen);
    let read_back = results[0]["content"][0]["text"].as_str().unwrap();
    assert!(read_back.contains("the deploy key is") && !read_back.contains(SECRET), "{read_back}");
    assert_eq!(results[2]["isError"], true, "the user said no: {}", results[2]);
    assert!(results[2]["content"][0]["text"].as_str().unwrap().contains("did not approve"));
    assert_eq!(std::fs::read_to_string(&written).unwrap(), "ok", "the write ran on the laptop");

    // The user was asked three times: the push through the fabric (once, not twice), the spoofed
    // request, and the push made with no request.
    let questions = s.questions.lock().unwrap().clone();
    assert_eq!(questions.len(), 3, "{questions:#?}");
    assert!(questions[0].1.starts_with("[agy@vps]"), "who asks: {}", questions[0].1);
    assert!(
        questions[0].0.contains("git push origin main") && questions[0].0.contains("on laptop"),
        "{}",
        questions[0].0
    );
    assert!(questions[1].0.contains("git push origin main") && questions[1].1.starts_with("[agy@vps]"));
    assert!(questions[2].0.contains("feature"));

    // The evidence holds what the hub carried out, though the agent reported it bare.
    let paths = Paths { home: s.hub.path().to_path_buf() };
    let review = s.pool.settled(&task, &Ok(outcome)).unwrap();
    let steps = nypi_core::evidence::task_steps(&nypi_core::read_model::ReadCache::new(), &paths, &review.task)
        .expect("the task's session");
    let first = &steps.steps[0];
    assert_eq!((first.fabric.as_deref(), first.device.as_deref()), (Some("nypi_read"), Some("laptop")));
    assert!(first.output.contains("the deploy key is") && !first.output.contains(SECRET), "{}", first.output);
    assert!(first.call().starts_with("nypi_read [laptop]"), "{}", first.call());
    let manifest = nypi_core::evidence::manifest(&steps, "Done: [t1] [t3]");
    assert!(manifest.unchecked_change(), "a write through the fabric that nothing checked is flagged");
    let session =
        std::fs::read_to_string(Ledger::new(paths.ledger()).get(&review.task).unwrap().session_path.unwrap()).unwrap();
    assert!(!session.contains(SECRET));
}

#[tokio::test]
async fn an_agent_on_another_device_is_judged_at_that_device() {
    let faux = FauxProvider::new(vec![]);
    let mut s = setup(&faux);
    let keys = "/home/user/.ssh/authorized_keys";
    *s.agent.prompts.lock().unwrap() = VecDeque::from(vec![vec![
        Step::Ask(
            json!({ "toolCallId": "e1", "name": "write_file", "kind": "edit", "rawInput": { "Path": keys, "Content": "ssh-ed25519 AAAA" }, "locations": [{ "path": keys }] }),
        ),
        Step::End,
    ]]);
    s.pool.start(on_vps("Add a key"), PulseSource::module("test"), None).await.unwrap();
    let _ = settled(&mut s.events).await;
    let questions = s.questions.lock().unwrap().clone();
    assert_eq!(questions.len(), 1, "{questions:#?}");
    // The vps's own home decides what is its shell and security setup, not the hub's.
    assert!(
        questions[0].1.contains("/home/user/.ssh") && questions[0].1.contains("security setup"),
        "{}",
        questions[0].1
    );
    assert!(questions[0].1.starts_with("[agy@vps]"));
}

#[tokio::test]
async fn a_device_without_the_agent_leaves_the_task_to_nypis_own_worker() {
    let faux = FauxProvider::new(vec![nypi_ai::providers::faux::FauxResponse::text("Done: natively")]);
    // The hub's executor list explicitly authorizes native when the target has no harness.
    let mut s = setup_with(&faux, json!({"sandbox":"off","tasks":{"runnerOrder":["agy","native"]}}));
    let on_laptop =
        TaskBrief { place: Some(Focus { device: Some("laptop".into()), folder: "/".into() }), ..on_vps("Look") };
    let started = s.pool.start(on_laptop, PulseSource::module("test"), None).await.unwrap();
    assert_eq!(started.runner, WorkerRunner::Native, "agy cannot start on the laptop");
    let _ = settled(&mut s.events).await;
    // Named, and set not to fall back, it is refused instead.
    std::fs::write(
        s.hub.path().join("settings.json"),
        json!({ "sandbox": "off", "tasks": { "agy": { "fallbackToNative": false } } }).to_string(),
    )
    .unwrap();
    let named = TaskBrief {
        runner: WorkerRunner::Acp("agy".into()),
        place: Some(Focus { device: Some("laptop".into()), folder: "/".into() }),
        ..on_vps("Look")
    };
    let refused = s.pool.start(named, PulseSource::module("test"), None).await.unwrap_err();
    assert!(refused.contains("laptop has the coding agent agy, but it cannot start there"), "{refused}");
}

/// The hub admits a task using the target's latest account evidence, even before it has
/// opened any sessions there. A diagnostic that never reached the service cannot renew a refusal.
#[tokio::test]
async fn remote_admission_tracks_the_hosting_nodes_self_checks() {
    use nypi_core::acp_worker::HarnessCheck;
    use nypi_node::proto::HarnessUnavailable;
    let native = FauxProvider::new(vec![]);
    let mut s = setup_with(&native, json!({"tasks":{"runnerOrder":["agy"]},"sandbox":"off"}));
    let paths = &s.agent.paths;
    let file = paths.home.join("run/harness-checks.jsonl");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let run = || {
        vec![
            Step::Update(json!({"sessionUpdate":"agent_message_chunk",
        "content":{"type":"text","text":"Done: on the node"}})),
            Step::End,
        ]
    };
    *s.agent.prompts.lock().unwrap() = [run(), run()].into();
    HarnessCheck::observed(paths, "agy".into(), false, None, Some(HarnessUnavailable::Quota)).unwrap();
    HarnessCheck::record(paths, "agy".into(), false, None).unwrap();
    let blocked = s.pool.start(on_vps("Use the node"), PulseSource::module("test"), None).await;
    assert!(blocked.is_err(), "a node-confirmed refusal must prevent the harness from starting");
    assert_eq!(s.agent.seen.lock().unwrap().spawned, 0);

    // A subsequent successful account check re-admits this node even if the hub's own agy is depleted.
    HarnessCheck::observed(
        &Paths { home: s.hub.path().into() },
        "agy".into(),
        false,
        None,
        Some(HarnessUnavailable::Quota),
    )
    .unwrap();
    HarnessCheck::record(paths, "agy".into(), true, Some(true)).unwrap();
    // A second process can finish appending an earlier refusal after the successful check was saved.
    let recovered = HarnessCheck::latest(paths).unwrap().remove("agy").unwrap().at;
    let at = (chrono::Utc::now() - chrono::Duration::seconds(10)).to_rfc3339();
    let stale = json!({"agent":"agy","at":at,"passed":false,"unavailable":"quota"});
    nypi_vault::jsonl::append(&file, &stale).unwrap();
    let shown = HarnessCheck::latest(paths).unwrap().remove("agy").unwrap();
    assert_eq!(shown.at, recovered, "a delayed journal append must not rewind the device diagnostic");
    assert!(shown.unavailable.is_none());
    s.pool.start(on_vps("Try after signing in"), PulseSource::module("test"), None).await.unwrap();
    assert_eq!(settled(&mut s.events).await.1.unwrap().answer, "Done: on the node");

    // A fresh hub sees an hour-old remote refusal followed by a launch failure today.
    let mut fresh = setup_with(&native, json!({"tasks":{"runnerOrder":["agy"]},"sandbox":"off"}));
    let paths = &fresh.agent.paths;
    let file = paths.home.join("run/harness-checks.jsonl");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let at = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let old = json!({"agent":"agy","at":at,"passed":false,"unavailable":"quota"});
    std::fs::write(file, format!("{old}\n")).unwrap();
    HarnessCheck::record(paths, "agy".into(), false, None).unwrap();
    *fresh.agent.prompts.lock().unwrap() = [run()].into();
    fresh.pool.start(on_vps("Check after the cooldown"), PulseSource::module("test"), None).await.unwrap();
    assert_eq!(settled(&mut fresh.events).await.1.unwrap().answer, "Done: on the node");
    assert!(native.requests().is_empty());
}

/// A refusal on the first executor must not start a second exhausted account on the node.
#[tokio::test]
async fn remote_failover_checks_the_next_executors_account_before_launch() {
    use nypi_core::acp_worker::HarnessCheck;
    use nypi_node::proto::HarnessUnavailable;
    let native = FauxProvider::new(vec![]);
    let mut s = setup_with(&native, json!({"tasks":{"runnerOrder":["agy","codex"]},"sandbox":"off"}));
    HarnessCheck::observed(&s.agent.paths, "codex".into(), false, None, Some(HarnessUnavailable::Quota)).unwrap();
    *s.agent.prompts.lock().unwrap() = [vec![Step::Quota]].into();
    s.pool.start(on_vps("Inspect the node"), PulseSource::module("test"), None).await.unwrap();
    let (_, outcome) = settled(&mut s.events).await;
    assert_eq!(
        s.agent.seen.lock().unwrap().codex_spawned,
        0,
        "falling through the order still needs a current account check"
    );
    assert!(outcome.is_err() || outcome.unwrap().error.is_some());
    assert!(native.requests().is_empty());
}

/// A review round stays on its original executor. A newly exhausted account leaves it retryable.
#[tokio::test]
async fn remote_review_round_waits_for_its_original_account_to_recover() {
    use nypi_core::acp_worker::HarnessCheck;
    use nypi_node::proto::HarnessUnavailable;
    let native = FauxProvider::new(vec![]);
    let mut s = setup_with(&native, json!({"tasks":{"runnerOrder":["agy","codex"]},"sandbox":"off"}));
    let answer = || {
        vec![
            Step::Update(json!({"sessionUpdate":"agent_message_chunk",
        "content":{"type":"text","text":"Done: checked"}})),
            Step::End,
        ]
    };
    *s.agent.prompts.lock().unwrap() = [answer(), answer()].into();
    s.pool.start(on_vps("Check the notes"), PulseSource::module("test"), None).await.unwrap();
    let (task, outcome) = settled(&mut s.events).await;
    s.pool.settled(&task, &outcome).unwrap();
    HarnessCheck::observed(&s.agent.paths, "agy".into(), false, None, Some(HarnessUnavailable::Quota)).unwrap();
    let again = s.pool.continue_task(&task.0, "Check one more line", 2, PulseSource::module("test"), None).await;
    assert!(again.is_err(), "feedback must not be dispatched while its executor is in cooldown");
    assert_eq!(s.agent.prompts.lock().unwrap().len(), 1);
    HarnessCheck::record(&s.agent.paths, "agy".into(), true, Some(true)).unwrap();
    s.pool.continue_task(&task.0, "Check one more line", 2, PulseSource::module("test"), None).await.unwrap();
    let (resumed, outcome) = settled(&mut s.events).await;
    assert_eq!(resumed, task);
    assert_eq!(outcome.unwrap().answer, "Done: checked");
    assert_eq!(s.agent.seen.lock().unwrap().codex_spawned, 0);
    assert!(native.requests().is_empty());
}

#[test]
fn no_agent_may_run_the_fabric_bridge_or_the_acp_commands_itself() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let protected = nypi_core::protected::Protected::new(&paths, &[]);
    let guard = nypi_core::inspector::Guard::new(&paths, home.path(), protected, true);
    for command in
        ["nypi mcp-bridge --url http://127.0.0.1:4000/mcp", "~/.nypi/bin/nypi acp check agy", "nypi --json mcp-bridge"]
    {
        assert!(guard.check("bash", &json!({ "command": command })).is_some(), "{command} must be refused");
    }
    assert!(guard.check("bash", &json!({ "command": "cargo test" })).is_none());
}

/// The agent's harness ends after a round; sent back, the task reconnects to a new harness, and
/// the fabric serves the new connection (decision D111); its calls carry the new round's task.
#[tokio::test]
async fn a_send_back_reconnects_and_the_fabric_serves_the_new_round() {
    let faux = FauxProvider::new(vec![]);
    let mut s = setup(&faux);
    let notes = s.laptop_work.path().join("notes.txt");
    *s.agent.prompts.lock().unwrap() = VecDeque::from(vec![
        vec![Step::Mcp("nypi_read", json!({ "device": "laptop", "path": notes })), Step::End, Step::Exit],
        vec![
            Step::Mcp("nypi_read", json!({ "device": "laptop", "path": notes })),
            Step::Mcp("nypi_bash", json!({ "device": "laptop", "command": "git push origin main" })),
            Step::End,
        ],
    ]);
    s.pool.start(on_vps("Read the notes"), PulseSource::module("test"), None).await.unwrap();
    let (task, outcome) = settled(&mut s.events).await;
    let first = s.pool.settled(&task, &outcome).unwrap();
    s.pool.continue_task(&task.0, "Read them again.", 2, PulseSource::module("test"), None).await.unwrap();
    let (_, outcome) = settled(&mut s.events).await;
    let second = s.pool.settled(&task, &outcome).unwrap();
    assert_eq!(first.task, second.task, "one task, round after round (decision D129)");
    let paths = Paths { home: s.hub.path().to_path_buf() };
    assert_eq!(Ledger::new(paths.ledger()).get(&task).unwrap().round, 1);

    let seen = s.agent.seen.lock().unwrap();
    assert_eq!(seen.spawned, 2, "the ended harness was started again");
    let results = seen.mcp_results.clone();
    drop(seen);
    assert_eq!(results.len(), 3, "{results:#?}");
    for read in &results[..2] {
        assert_eq!(read["isError"], false, "the fabric served both connections: {read}");
    }
    assert!(results[1]["content"][0]["text"].as_str().unwrap().contains("the deploy key is"));
    // The push ran on the laptop (a folder that is no repository says so): not withdrawn.
    let pushed = results[2]["content"][0]["text"].as_str().unwrap();
    assert!(pushed.contains("git") && !pushed.contains("Operation aborted"), "{pushed}");
    // The second round's call is recorded under the task.
    let audit = std::fs::read_dir(s.hub.path().join("audit"))
        .unwrap()
        .flatten()
        .map(|file| std::fs::read_to_string(file.path()).unwrap())
        .collect::<String>();
    let push = audit
        .lines()
        .find(|line| line.contains("\"fabric\"") && line.contains("nypi_bash") && line.contains("\"call\""))
        .expect("the push's record");
    assert!(push.contains(&second.task.0), "{push}");
}

/// Stopping the task while a fabric call waits for the user closes the question at once, and
/// the call comes back aborted (decision D111).
#[tokio::test]
async fn stopping_a_turn_withdraws_its_fabric_call_waiting_for_the_user() {
    let faux = FauxProvider::new(vec![]);
    let mut s = setup(&faux);
    *s.agent.prompts.lock().unwrap() = VecDeque::from(vec![vec![
        Step::Mcp("nypi_bash", json!({ "device": "laptop", "command": "git push origin hold" })),
        Step::End,
    ]]);
    let started = s.pool.start(on_vps("Push"), PulseSource::module("test"), None).await.unwrap();
    for _ in 0..200 {
        if !s.questions.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(s.questions.lock().unwrap().len(), 1, "the push is asked about");
    s.pool.cancel(Some(&started.task.0)).unwrap();
    let _ = settled(&mut s.events).await;
    assert_eq!(*s.closed.lock().unwrap(), [false], "the question was closed, not answered");
    let results = s.agent.seen.lock().unwrap().mcp_results.clone();
    assert_eq!(results[0]["isError"], true);
    assert_eq!(results[0]["content"][0]["text"], "Operation aborted");
}

/// A cross-device call may name the folder it works in: it runs there and is judged there.
#[tokio::test]
async fn a_cross_device_call_works_and_is_judged_in_the_folder_it_names() {
    let faux = FauxProvider::new(vec![]);
    let mut s = setup(&faux);
    let folder = s.laptop_work.path().display().to_string();
    *s.agent.prompts.lock().unwrap() = VecDeque::from(vec![vec![
        Step::Mcp("nypi_read", json!({ "device": "laptop", "folder": folder, "path": "notes.txt" })),
        Step::End,
    ]]);
    s.pool.start(on_vps("Read"), PulseSource::module("test"), None).await.unwrap();
    let _ = settled(&mut s.events).await;
    let results = s.agent.seen.lock().unwrap().mcp_results.clone();
    assert!(results[0]["content"][0]["text"].as_str().unwrap().contains("the deploy key is"), "{}", results[0]);

    // And the hub judges it at that folder.
    let laptop =
        nypi_core::device::this_computer(&Paths { home: s.hub.path().join("laptop-home") }, Some("laptop")).unwrap();
    let devices = Arc::new(Devices(vec![Arc::new(laptop)]));
    let mut tools: Vec<Arc<dyn nypi_agent::Tool>> = Vec::new();
    let here = Arc::new(nypi_node::Node::this_computer());
    let place = nypi_core::place::Place::local(s.hub.path(), here, Arc::default());
    let (place, _) = place.routed(&mut tools, devices, None);
    let arguments = json!({ "device": "laptop", "folder": "/srv/proj", "path": "a.txt" });
    let judged = place.judged(None, "read", &arguments).unwrap();
    let target = judged.target.unwrap();
    assert_eq!(
        (target.device.as_deref(), target.folder.display().to_string()),
        (Some("laptop"), "/srv/proj".to_string())
    );
}

/// An ACP task never starts the hub's MCP servers: the agent never uses them (decision D111).
#[tokio::test]
async fn an_acp_task_starts_none_of_the_hubs_mcp_servers() {
    let faux = FauxProvider::new(vec![]);
    let marker = tempfile::tempdir().unwrap();
    let touched = marker.path().join("started");
    let settings = json!({
        "sandbox": "off",
        "mcpServers": { "probe": { "command": "sh", "args": ["-c", format!("touch {}; sleep 5", touched.display())] } }
    });
    let mut s = setup_with(&faux, settings);
    *s.agent.prompts.lock().unwrap() = VecDeque::from(vec![vec![Step::End]]);
    s.pool.start(on_vps("Nothing much"), PulseSource::module("test"), None).await.unwrap();
    let _ = settled(&mut s.events).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!touched.exists(), "the hub's MCP server was started for an ACP task");
}

/// An agent's `nypi_on_device` is judged as the call it carries, however the tool is spelled
/// (decision D133): the push is asked about and the user's no stands, and what the guard never
/// allows is refused.
#[tokio::test]
async fn a_spaced_tool_name_through_the_fabric_meets_the_same_gate() {
    let faux = FauxProvider::new(vec![]);
    let mut s = setup(&faux);
    let carried = |tool: &str, command: &str| {
        Step::Mcp("nypi_on_device", json!({ "device": "laptop", "tool": tool, "arguments": { "command": command } }))
    };
    *s.agent.prompts.lock().unwrap() = VecDeque::from(vec![vec![
        carried(" bash ", "git push origin feature"),
        carried(" bash ", "mkfs.ext4 /dev/nypi-no-such-disk"),
        Step::Mcp("nypi_bash", json!({ "device": "laptop", "command": "git push origin feature" })),
        Step::End,
    ]]);
    s.pool.start(on_vps("Push"), PulseSource::module("test"), None).await.unwrap();
    let _ = settled(&mut s.events).await;
    let results = s.agent.seen.lock().unwrap().mcp_results.clone();
    let text = |n: usize| results[n]["content"][0]["text"].as_str().unwrap_or_default().to_string();
    assert!(results.iter().all(|result| result["isError"] == true), "{results:?}");
    assert!(text(0).contains("did not approve") && text(0).contains("not that branch"), "{}", text(0));
    assert!(text(1).contains("Inspector blocked bash call on laptop"), "{}", text(1));
    let questions = s.questions.lock().unwrap().clone();
    assert_eq!(questions.len(), 2, "{questions:?}");
    assert_eq!(questions[0], questions[1], "asked as the direct call is");
}

/// A fabric call announced before its arguments were written is still matched with what the hub
/// carried out for it, by the arguments that came after (decision D134).
#[tokio::test]
async fn a_fabric_call_with_streamed_arguments_finds_its_record() {
    let faux = FauxProvider::new(vec![]);
    let mut s = setup(&faux);
    let notes = s.laptop_work.path().join("notes.txt");
    let read = json!({ "device": "laptop", "path": notes });
    *s.agent.prompts.lock().unwrap() = VecDeque::from(vec![vec![
        Step::Update(tool_call("c1", "mcp_SERVER_nypi_read", "other", json!({}))),
        Step::Update(json!({ "sessionUpdate": "tool_call_update", "toolCallId": "c1", "rawInput": read })),
        Step::Mcp("nypi_read", read),
        bare_completion("c1"),
        Step::End,
    ]]);
    s.pool.start(on_vps("Read the notes"), PulseSource::module("test"), None).await.unwrap();
    let (task, _) = settled(&mut s.events).await;
    let paths = Paths { home: s.hub.path().to_path_buf() };
    let steps = nypi_core::evidence::task_steps(&nypi_core::read_model::ReadCache::new(), &paths, &task).unwrap();
    let step = &steps.steps[0];
    assert_eq!((step.fabric.as_deref(), step.device.as_deref()), (Some("nypi_read"), Some("laptop")));
    assert!(step.output.contains("the deploy key is"), "{}", step.output);
    assert_eq!(step.arguments["path"], json!(notes), "{}", step.arguments);
}

/// A dispatched remote prompt can call Fabric without emitting a single ACP update before EOF.
#[tokio::test]
async fn dispatch_without_a_reply_never_starts_a_second_harness() {
    let mut s = setup(&FauxProvider::new(vec![]));
    let path = s.laptop_work.path().join("notes.txt");
    *s.agent.prompts.lock().unwrap() =
        [vec![Step::Mcp("nypi_read", json!({"device":"laptop","path":path})), Step::Exit]].into();
    s.pool.start(on_vps("Read once"), PulseSource::module("test"), None).await.unwrap();
    let (_, outcome) = settled(&mut s.events).await;
    assert_eq!(outcome.unwrap().final_stop, Some(nypi_ai::StopReason::Error));
    let seen = s.agent.seen.lock().unwrap();
    assert_eq!((seen.spawned, seen.mcp_results.len()), (1, 1));
}

/// A node-hosted Codex task must both reach the hub's Fabric and report its local native command.
#[tokio::test]
async fn codex_worker_uses_fabric_and_records_its_native_command() {
    let native = FauxProvider::new(vec![]);
    let mut s = setup_with(&native, json!({"tasks":{"runnerOrder":["codex"]},"approval":{"mode":"off"}}));
    let brief = TaskBrief { runner: WorkerRunner::Auto, ..on_vps("Check both tools") };
    let started = s.pool.start(brief, PulseSource::module("test"), None).await.unwrap();
    let (id, outcome) = settled(&mut s.events).await;
    assert_eq!(id, started.task);
    let outcome = outcome.unwrap();
    assert_eq!(outcome.answer, "Done: checked both tools", "{:?}", outcome.error);
    let calls: Vec<_> = outcome
        .new_messages
        .iter()
        .filter_map(|m| match m {
            nypi_ai::Message::ToolResult(result) => Some(result.tool_name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 2);
    assert!(calls.contains(&"commandExecution"));
    assert!(calls.iter().any(|name| name.ends_with("nypi_devices")));
    assert!(native.requests().is_empty());
}

/// Agy's native command and its Fabric call both enter the same worker transcript.
#[tokio::test]
async fn agy_worker_uses_fabric_and_records_its_native_command() {
    let native = FauxProvider::new(vec![]);
    let mut s = setup_with(&native, json!({"approval":{"mode":"off"},"tasks":{"runnerOrder":["agy"]}}));
    let native_call = tool_call("cmd", "run_command", "execute", json!({"command":"pwd"}));
    *s.agent.prompts.lock().unwrap() = [vec![
        Step::Update(native_call.clone()),
        Step::Ask(native_call),
        bare_completion("cmd"),
        Step::Update(tool_call("mcp", "mcp_SERVER_nypi_devices", "other", json!({}))),
        Step::Mcp("nypi_devices", json!({})),
        bare_completion("mcp"),
        Step::Update(
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Done: checked both tools"}}),
        ),
        Step::End,
    ]]
    .into();
    s.pool.start(on_vps("Check both tools"), PulseSource::module("test"), None).await.unwrap();
    let (_, outcome) = settled(&mut s.events).await;
    let outcome = outcome.unwrap();
    let names: Vec<_> = outcome
        .new_messages
        .iter()
        .filter_map(|message| match message {
            nypi_ai::Message::ToolResult(r) => Some(r.tool_name.as_str()),
            _ => None,
        })
        .collect();
    assert!(names.contains(&"run_command") && names.iter().any(|name| name.ends_with("nypi_devices")), "{names:?}");
    let log = s.agent.seen.lock().unwrap();
    assert_eq!(log.answers[0]["outcome"]["optionId"], "allow");
    assert_ne!(log.mcp_results[0]["isError"], true);
    assert!(native.requests().is_empty());
}
