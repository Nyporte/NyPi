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
}

#[derive(Default)]
struct Seen {
    /// What `session/new` was given, and where the harness was started.
    new_session: Option<Value>,
    spawned_in: Option<String>,
    answers: Vec<Value>,
    mcp_results: Vec<Value>,
}

/// The vps's harness host: an ACP agent played in memory, which runs the scripts it is given.
#[derive(Clone)]
struct PlayedAgent {
    prompts: Arc<Mutex<VecDeque<Vec<Step>>>>,
    seen: Arc<Mutex<Seen>>,
}

#[async_trait]
impl HarnessHost for PlayedAgent {
    fn declarations(&self) -> Vec<HarnessDeclaration> {
        vec![HarnessDeclaration { name: "agy".into(), protocol: "acp".into(), available: true }]
    }

    async fn spawn(&self, agent: &str, cwd: &str, _task: Option<&str>) -> Result<HarnessProcess, String> {
        assert_eq!(agent, "agy", "the hub names the harness, never a program");
        self.seen.lock().unwrap().spawned_in = Some(cwd.to_string());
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
                if writer.write_all(format!("{line}\n").as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let waiting: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>> = Arc::default();
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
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
                    tokio::spawn(play(steps, id, server, out.clone(), waiting.clone(), self.seen.clone()));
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
            Step::End => {
                let _ = out.send(json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}));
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
                let report = node.report();
                DeviceInfo {
                    name: report.identity.name,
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
}

fn setup(faux: &FauxProvider) -> Setup {
    let (hub, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (laptop_home, laptop_work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(hub.path().join("settings.json"), json!({ "sandbox": "off" }).to_string()).unwrap();
    // The laptop's own settings name agy, but its program is not on this laptop.
    let laptop_settings = json!({ "sandbox": "off", "tasks": { "agy": { "binary": "no-such-agent-here" } } });
    std::fs::write(laptop_home.path().join("settings.json"), laptop_settings.to_string()).unwrap();
    nypi_vault::secrets::SecretStore::open(hub.path())
        .unwrap()
        .set(&nypi_vault::secrets::Handle::parse("api/main").unwrap(), SECRET)
        .unwrap();
    std::fs::write(laptop_work.path().join("notes.txt"), format!("the deploy key is {SECRET}")).unwrap();
    let agent = PlayedAgent { prompts: Arc::default(), seen: Arc::default() };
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
    let asked = questions.clone();
    tokio::spawn(async move {
        while let Some(approval) = approvals.recv().await {
            if let Approval::Asked(request) = approval {
                asked.lock().unwrap().push((request.summary.clone(), request.reason.clone()));
                if request.summary.contains("feature") {
                    request.deny(Some("not that branch".into()))
                } else {
                    request.approve()
                }
            }
        }
    });
    let (worker, events) = nypi_core::worker::spawn(runtime);
    let pool = TaskPool::new(worker, 4, None);
    std::mem::forget(work);
    Setup { hub, _laptop_home: laptop_home, laptop_work, agent, pool, events, questions }
}

async fn settled(
    events: &mut mpsc::UnboundedReceiver<WorkerEvent>,
) -> (String, Result<nypi_core::runtime::RunOutcome, String>) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(30), events.recv()).await.expect("in time").expect("open");
        let (task, inner) = match event {
            WorkerEvent::Beside { task, event } => (Some(task), *event),
            other => (None, other),
        };
        if let WorkerEvent::Settled { outcome, task: text, .. } = inner {
            return (task.unwrap_or(text), outcome);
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
    let steps = nypi_core::evidence::task_steps(&paths, &review.ledger_task).expect("the task's session");
    let first = &steps.steps[0];
    assert_eq!((first.fabric.as_deref(), first.device.as_deref()), (Some("nypi_read"), Some("laptop")));
    assert!(first.output.contains("the deploy key is") && !first.output.contains(SECRET), "{}", first.output);
    assert!(first.call().starts_with("nypi_read [laptop]"), "{}", first.call());
    let manifest = nypi_core::evidence::manifest(&steps, "Done: [t1] [t3]");
    assert!(manifest.unchecked_change(), "a write through the fabric that nothing checked is flagged");
    let session =
        std::fs::read_to_string(Ledger::new(paths.ledger()).get(&review.ledger_task).unwrap().session_path.unwrap())
            .unwrap();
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
    let mut s = setup(&faux);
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
