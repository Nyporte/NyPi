//! The node (docs/devices.md, decision D66): what carries out a hub's calls on one device. It
//! holds the tools that device offers, declares them to the hub, and runs each call it is sent,
//! once, under the device's own rules. It has no model, no session, and no provider code, so it
//! builds for a phone as well as a computer: a device's tools register into it from wherever
//! they are written.
//!
//! On the machine the hub runs on, the hub's node is in the hub's process, and calls reach it
//! by a function call (`Node::call`). A node that is a process of its own serves the same
//! messages over a link (`link::serve`), one JSON line each. Either way the hub sees a
//! `NodeLink`. Its journal (`journal`) keeps every call id it took and each result until the
//! hub has it, so a call outlives a dropped link and its result is handed over on the next one.
//!
//! A node may also host coding harnesses (decision D110, `harness`): ACP agents its device's own
//! settings name, started in its own sandbox, their lines carried to the hub, with the task's
//! Fabric MCP endpoint on the device's loopback (`fabric_mcp`).

pub mod accept;
pub mod fabric_mcp;
mod frame;
pub mod harness;
mod health;
pub mod identity;
mod journal;
pub mod lines;
pub mod link;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
pub use harness::{
    AcpIncoming, AcpInput, AcpOpenRequest, FabricIncoming, FabricReply, HarnessHost, HarnessProcess, NodeAcpSession,
};
pub use nypi_node_proto as proto;
use nypi_node_proto::{Call, CallResult, FromNode, Identity, Report, ToolDeclaration};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// What a tool gets with a call besides its arguments.
#[derive(Clone)]
pub struct CallContext {
    pub id: String,
    /// The folder of the thread the call comes from.
    pub folder: String,
    /// Cancelled when the hub withdraws the call.
    pub cancel: CancellationToken,
    events: Option<mpsc::UnboundedSender<FromNode>>,
}

impl CallContext {
    /// Quiet calls do not need to construct or translate partial output.
    pub fn observes_progress(&self) -> bool {
        self.events.is_some()
    }

    /// Say what the call has produced so far.
    pub fn output(&self, partial: CallResult) {
        if let Some(events) = &self.events {
            let _ = events.send(FromNode::Output { id: self.id.clone(), partial });
        }
    }
}

/// A tool of a device. A failure is a result the model reads, never a panic.
#[async_trait]
pub trait NodeTool: Send + Sync {
    fn declaration(&self) -> ToolDeclaration;

    /// Put near-miss arguments into the declared shape, before the hub checks them against it.
    fn prepare(&self, arguments: Value) -> Value {
        arguments
    }

    async fn run(&self, arguments: Value, call: CallContext) -> CallResult;
}

/// A node as the hub reaches it: in the hub's own process, or over a link.
#[async_trait]
pub trait NodeLink: Send + Sync {
    /// What the node last said about itself.
    fn report(&self) -> Report;

    /// A sample for the fleet view; remote links already hold the node's last sample.
    fn fleet_report(&self) -> Report {
        self.report()
    }

    /// A tool's own fix-up of near-miss arguments, where the node can be asked without a round trip.
    fn prepare(&self, _tool: &str, arguments: Value) -> Value {
        arguments
    }

    /// Have the node carry out `call`; what happens comes through `events`, ending with
    /// `finished` or `refused`. Returns when the call is over.
    async fn call(&self, call: Call, events: mpsc::UnboundedSender<FromNode>);

    /// Withdraw a call that is running.
    fn cancel(&self, id: &str);

    /// What `folder` on the node's device says about how to work in it (decision D80). None
    /// when the node cannot be asked now.
    async fn place_context(&self, _folder: &str) -> Option<proto::PlaceContext> {
        None
    }

    /// Start a coding harness on the node's device for an ACP session (decision D110).
    async fn open_acp(&self, _request: AcpOpenRequest) -> Result<NodeAcpSession, String> {
        Err("this device does not host coding harnesses".into())
    }
}

#[async_trait]
impl NodeLink for Node {
    fn report(&self) -> Report {
        Node::report(self)
    }

    fn fleet_report(&self) -> Report {
        let mut report = self.report();
        report.health = Some(Box::new(health::sample()));
        if let Some(host) = &self.harnesses {
            host.describe_device(&mut report);
        }
        report
    }

    fn prepare(&self, tool: &str, arguments: Value) -> Value {
        Node::prepare(self, tool, arguments)
    }

    async fn call(&self, call: Call, events: mpsc::UnboundedSender<FromNode>) {
        Node::call(self, call, events).await
    }

    fn cancel(&self, id: &str) {
        Node::cancel(self, id)
    }

    async fn place_context(&self, folder: &str) -> Option<proto::PlaceContext> {
        Some(Node::place_context(self, folder))
    }

    async fn open_acp(&self, request: AcpOpenRequest) -> Result<NodeAcpSession, String> {
        match &self.harnesses {
            Some(host) => harness::host_session(host, request).await,
            None => Err(format!("{} hosts no coding harnesses", self.identity.name)),
        }
    }
}

/// An ACP session a link carries, as the node keeps it: from before its harness starts, so a
/// close that comes meanwhile is not lost (decision D111).
/// `serial` tells one opening of a session id from a later one under the same id, so the task
/// carrying a replaced session never takes its successor's entry away.
pub(crate) enum ActiveAcp {
    Opening {
        serial: u64,
        stop: CancellationToken,
    },
    Running {
        serial: u64,
        received: u64,
        mcp_server: Option<proto::McpServerConfig>,
        tx_lines: mpsc::UnboundedSender<String>,
        tx_fabric: mpsc::UnboundedSender<FabricReply>,
        stop: CancellationToken,
    },
}

impl ActiveAcp {
    /// Ends the session: its harness is stopped.
    pub(crate) fn stop(&self) -> &CancellationToken {
        match self {
            ActiveAcp::Opening { stop, .. } | ActiveAcp::Running { stop, .. } => stop,
        }
    }

    pub(crate) fn serial(&self) -> u64 {
        match self {
            ActiveAcp::Opening { serial, .. } | ActiveAcp::Running { serial, .. } => *serial,
        }
    }
}

/// How long an update waits for the calls and sessions under way to end.
const UPDATE_WAIT: Duration = Duration::from_secs(60);
/// What a call or a session that comes while the machine updates is told.
pub(crate) const UPDATING: &str = "this device is updating NyPi and starts again in a moment; ask again then";

/// A mark taken off when this is dropped.
struct Cleared<'a>(&'a AtomicBool);

impl Drop for Cleared<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// A call's place in `Node::running`, taken out when the call ends or is dropped.
struct Running<'a> {
    node: &'a Node,
    id: &'a str,
    cancel: CancellationToken,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        // What a dropped call's tool spawned is told to stop as well.
        self.cancel.cancel();
        self.node.running.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(self.id);
    }
}

/// The device's own last word on a call: Some(why) refuses it. The hub asks the owner; a node
/// only ever refuses.
pub type Gate = Arc<dyn Fn(&Call) -> Option<String> + Send + Sync>;

/// What a folder on this device says about how to work in it (its context files, and what
/// else the device chooses to tell), read by whoever built the node.
pub type ContextReader = Arc<dyn Fn(&str) -> proto::PlaceContext + Send + Sync>;

pub struct Node {
    identity: Identity,
    tools: Vec<Arc<dyn NodeTool>>,
    gate: Option<Gate>,
    context: Option<ContextReader>,
    /// Every call id this node has taken (an id is carried out at most once) and the results
    /// the hub has not acknowledged.
    journal: Mutex<journal::Journal>,
    running: Mutex<HashMap<String, CancellationToken>>,
    /// Where a call's messages go now: the link that is up, which may not be the one the call
    /// came on (`link::serve`).
    current: Mutex<Option<link::Output>>,
    /// Counts the links served, so a link that ended can tell whether another took its place.
    links: std::sync::atomic::AtomicU64,
    /// Told what the hub says of itself (`ToNode::Hub`): its epoch, its direct addresses, and the
    /// proof of the epoch.
    hub_news: Mutex<Option<HubNews>>,
    /// How this machine updates itself when the hub asks (`ToNode::Update`, decision D98).
    updater: Mutex<Option<Updater>>,
    /// An update was asked for and has not been answered: one at a time.
    update_asked: AtomicBool,
    /// The updater is at work, so nothing new starts here: it would be cut off by the restart.
    /// Set only under the locks of `running` and `acp_sessions`, both found empty, and read under
    /// the one a new call or session is entered in, so none starts in between (decision D134).
    updating: AtomicBool,
    /// This machine runs the relay too.
    relay: AtomicBool,
    /// How this device starts its coding harnesses, when it hosts any (decision D110).
    harnesses: Option<Arc<dyn HarnessHost>>,
    /// The ACP sessions links carry now, by id.
    pub(crate) replay: Mutex<link::Replay>,
    pub(crate) acp_sessions: Mutex<HashMap<String, ActiveAcp>>,
}

/// What a node does when the hub asks it to update: the program checks and puts in place the
/// release (`version`, or the latest), and says what it did, or why not.
pub type Updater = Arc<
    dyn Fn(Option<String>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send>>
        + Send
        + Sync,
>;

/// What a node does with the hub's news of itself: the program keeps it in `instance.json`.
pub type HubNews = Arc<dyn Fn(u64, Vec<String>, Option<nypi_node_proto::EpochProof>) + Send + Sync>;

impl Node {
    pub fn new(identity: Identity) -> Self {
        Node {
            identity,
            tools: Vec::new(),
            gate: None,
            context: None,
            journal: Mutex::default(),
            running: Mutex::default(),
            current: Mutex::default(),
            hub_news: Mutex::default(),
            updater: Mutex::default(),
            update_asked: AtomicBool::new(false),
            updating: AtomicBool::new(false),
            relay: AtomicBool::new(false),
            links: std::sync::atomic::AtomicU64::new(0),
            harnesses: None,
            replay: Mutex::default(),
            acp_sessions: Mutex::default(),
        }
    }

    /// Host coding harnesses with `host` (decision D110).
    pub fn with_harnesses(mut self, host: Arc<dyn HarnessHost>) -> Self {
        self.harnesses = Some(host);
        self
    }

    pub(crate) fn harness_host(&self) -> Option<Arc<dyn HarnessHost>> {
        self.harnesses.clone()
    }

    /// This computer, as the node in the hub's own process names itself.
    pub fn this_computer() -> Self {
        let name =
            std::env::var("HOSTNAME").ok().filter(|name| !name.is_empty()).unwrap_or_else(|| "this computer".into());
        Node::new(Identity {
            name,
            kind: proto::DeviceKind::Computer,
            system: std::env::consts::OS.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            home: std::env::var("HOME").ok().filter(|home| !home.is_empty()),
        })
    }

    /// Offer `tool`. A later tool of the same name replaces an earlier one.
    pub fn register(&mut self, tool: Arc<dyn NodeTool>) {
        let name = tool.declaration().name;
        self.tools.retain(|known| known.declaration().name != name);
        self.tools.push(tool);
    }

    /// Keep the journal in `file`, so taken ids and unacknowledged results outlive the process.
    pub fn with_journal(self, file: std::path::PathBuf) -> std::io::Result<Self> {
        *self.journal.lock().unwrap() = journal::Journal::open(file)?;
        Ok(self)
    }

    /// Hand the hub's news of itself to `news` (decision D94).
    pub fn on_hub_news(&self, news: HubNews) {
        *self.hub_news.lock().unwrap() = Some(news);
    }

    /// Update this machine with `updater` when the hub asks (decision D98).
    pub fn on_update(&self, updater: Updater) {
        *self.updater.lock().unwrap() = Some(updater);
    }

    /// Say in the report that this machine runs the relay too.
    pub fn set_relay(&self, relay: bool) {
        self.relay.store(relay, Ordering::SeqCst);
    }

    /// Update as the hub asked: with the program's updater, once the calls and sessions under way
    /// have ended. Its answer, or why there is none: an update is asked for already, or the node
    /// was still at work after `UPDATE_WAIT` (an update ends whatever runs, so it never begins
    /// over a call; the hub asks again).
    pub(crate) async fn update(&self, version: Option<String>) -> Result<String, String> {
        self.update_within(version, UPDATE_WAIT).await
    }

    async fn update_within(&self, version: Option<String>, wait: Duration) -> Result<String, String> {
        let updater = self.updater.lock().unwrap().clone();
        let Some(updater) = updater else { return Err("this node cannot update itself".into()) };
        if self.update_asked.swap(true, Ordering::SeqCst) {
            return Err("an update of this machine is already under way".into());
        }
        // Cleared however this ends: answered, refused, or dropped.
        let _asked = Cleared(&self.update_asked);
        let deadline = tokio::time::Instant::now() + wait;
        while let Err(busy) = self.begin_updating() {
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "still at work after {} s ({busy} call(s) or session(s) under way), so nothing was changed; ask \
                     again when they have ended",
                    wait.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _updating = Cleared(&self.updating);
        updater(version).await
    }

    /// Let nothing new start, when nothing is under way; else how much is.
    fn begin_updating(&self) -> Result<(), usize> {
        let running = self.running.lock().unwrap();
        let sessions = self.acp_sessions.lock().unwrap();
        match running.len() + sessions.len() {
            0 => {
                self.updating.store(true, Ordering::SeqCst);
                Ok(())
            }
            busy => Err(busy),
        }
    }

    /// Whether the updater is at work: asked while holding `running` or `acp_sessions`.
    pub(crate) fn is_updating(&self) -> bool {
        self.updating.load(Ordering::SeqCst)
    }

    pub(crate) fn hub_said(&self, epoch: u64, direct: Vec<String>, proof: Option<nypi_node_proto::EpochProof>) {
        let news = self.hub_news.lock().unwrap().clone();
        if let Some(news) = news {
            news(epoch, direct, proof);
        }
    }

    /// The hub has the result of call `id`.
    pub fn ack(&self, id: &str) -> std::io::Result<()> {
        self.journal.lock().unwrap().ack(id)
    }

    /// The results the hub has not acknowledged, for a new link to hand over.
    pub fn unacknowledged(&self) -> Vec<FromNode> {
        self.journal.lock().unwrap().unacknowledged()
    }

    pub fn with_gate(mut self, gate: Gate) -> Self {
        self.gate = Some(gate);
        self
    }

    pub fn declarations(&self) -> Vec<ToolDeclaration> {
        self.tools.iter().map(|tool| tool.declaration()).collect()
    }

    /// What this node tells the hub about itself. An ACP session a coding harness runs is work
    /// under way too, so it counts as running (`acp:<id>`): a machine whose node hosts one is not
    /// idle, and an update in the background must not stop the harness mid-task (decision D98).
    pub fn report(&self) -> Report {
        let mut running: Vec<String> = self.running.lock().unwrap().keys().cloned().collect();
        running.extend(self.acp_sessions.lock().unwrap().keys().map(|id| format!("acp:{id}")));
        running.sort();
        let relay = self.relay.load(Ordering::SeqCst);
        let harnesses = self.harnesses.as_ref().map(|host| host.declarations()).unwrap_or_default();
        Report {
            health: None,
            policy: None,
            identity: self.identity.clone(),
            tools: self.declarations(),
            running,
            relay,
            harnesses,
        }
    }

    fn tool(&self, name: &str) -> Option<&Arc<dyn NodeTool>> {
        self.tools.iter().find(|tool| tool.declaration().name == name)
    }

    /// A tool's own fix-up of near-miss arguments; unknown tools leave them as they are.
    pub fn prepare(&self, tool: &str, arguments: Value) -> Value {
        match self.tool(tool) {
            Some(tool) => tool.prepare(arguments),
            None => arguments,
        }
    }

    /// Carry out `call` and say what happened through `events`: `started`, any `output`, then
    /// `finished`; or `refused`, when the id was seen before, the tool is not offered, or the
    /// device's own rules say no. Returns when the call is over.
    pub async fn call(&self, call: Call, events: mpsc::UnboundedSender<FromNode>) {
        // The last word on a call is journaled before it is said, so it is never lost; and it is
        // kept to what a link carries before that, since a journaled one that did not fit would
        // drop every link it was handed over on (decision D133).
        let last = |event: FromNode| {
            let event = frame::fitted(event);
            let event = match self.journal.lock().unwrap().ended(&event) {
                Ok(()) => event,
                Err(error) => FromNode::Refused {
                    id: call.id.clone(),
                    reason: format!("could not journal the outcome of the accepted call: {error}"),
                },
            };
            let _ = events.send(event);
        };
        let refuse = |reason: String| last(FromNode::Refused { id: call.id.clone(), reason });
        let taken = self.journal.lock().unwrap().take(&call.id);
        let taken = match taken {
            Ok(taken) => taken,
            Err(error) => {
                let reason = format!("could not journal call acceptance: {error}");
                let _ = events.send(FromNode::Refused { id: call.id.clone(), reason });
                return;
            }
        };
        if !taken {
            // Asked again about a call that ended (the hub lost the link before the answer):
            // the answer, not a second run.
            let known = self.journal.lock().unwrap().result(&call.id);
            if let Some(result) = known {
                let _ = events.send(result);
                return;
            }
            // Still running, or ended and acknowledged: refused, but not journaled as this id's
            // last word, which would stand for a run still under way (or come back as an
            // unacknowledged result of one the hub already has).
            let reason = "this call was already taken; a call is carried out at most once".to_string();
            let _ = events.send(FromNode::Refused { id: call.id.clone(), reason });
            return;
        }
        let Some(tool) = self.tool(&call.tool) else {
            return refuse(format!("{} is not a tool of {}", call.tool, self.identity.name));
        };
        if let Some(reason) = self.gate.as_ref().and_then(|gate| gate(&call)) {
            return refuse(reason);
        }
        let cancel = CancellationToken::new();
        {
            let mut running = self.running.lock().unwrap();
            if self.is_updating() {
                drop(running);
                return refuse(UPDATING.to_string());
            }
            running.insert(call.id.clone(), cancel.clone());
        }
        // Taken out however the call ends, the future dropped mid-run included, so the report
        // never names a call nothing runs and `update` never waits on one.
        let running = Running { node: self, id: &call.id, cancel: cancel.clone() };
        let _ = events.send(FromNode::Started { id: call.id.clone() });
        let context = CallContext {
            id: call.id.clone(),
            folder: call.folder.clone(),
            cancel,
            events: (!call.quiet).then(|| events.clone()),
        };
        // The hub may not have known this tool's fix-ups (a newer node, a phone's own tool).
        let result = tool.run(tool.prepare(call.arguments.clone()), context).await;
        drop(running);
        last(FromNode::Finished { id: call.id.clone(), result });
    }

    /// Withdraw a call that is running. The tool is told, and ends the call in its own time.
    pub fn cancel(&self, id: &str) {
        if let Some(cancel) = self.running.lock().unwrap().get(id) {
            cancel.cancel();
        }
    }

    /// Withdraw every call that is running (the link to the hub is gone, and nothing is kept
    /// of a result nobody can collect yet).
    pub fn cancel_all(&self) {
        for cancel in self.running.lock().unwrap().values() {
            cancel.cancel();
        }
        // A harness nobody can reach is stopped, so none outlives its hub on a lost link.
        for session in self.acp_sessions.lock().unwrap().values() {
            session.stop().cancel();
        }
        self.replay.lock().unwrap().clear();
    }

    /// Answer the hub's questions about a folder with `reader`.
    pub fn with_context(mut self, reader: ContextReader) -> Self {
        self.context = Some(reader);
        self
    }

    /// What `folder` on this device says about how to work in it; nothing, for a node that
    /// was given no way to read it.
    pub fn place_context(&self, folder: &str) -> proto::PlaceContext {
        self.context.as_ref().map(|read| read(folder)).unwrap_or_default()
    }

    /// The name the device goes by.
    pub fn name(&self) -> &str {
        &self.identity.name
    }

    /// Take another name than the machine's own (the owner's word for this device).
    pub fn named(mut self, name: &str) -> Self {
        self.identity.name = name.to_string();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Echoes its argument, in two pieces; `wait` holds it until it is cancelled.
    struct Echo;

    #[async_trait]
    impl NodeTool for Echo {
        fn declaration(&self) -> ToolDeclaration {
            ToolDeclaration {
                name: "echo".into(),
                description: "Say it back".into(),
                parameters: json!({ "type": "object", "properties": { "text": { "type": "string" } } }),
                sequential: false,
            }
        }

        fn prepare(&self, arguments: Value) -> Value {
            match arguments {
                Value::String(text) => json!({ "text": text }),
                other => other,
            }
        }

        async fn run(&self, arguments: Value, call: CallContext) -> CallResult {
            let text = arguments["text"].as_str().unwrap_or_default().to_string();
            if arguments["wait"] == true {
                call.cancel.cancelled().await;
                return CallResult::error("cancelled");
            }
            for _ in 0..arguments["chunks"].as_u64().unwrap_or(1) {
                call.output(CallResult::text("working"));
            }
            CallResult::text(format!("{text} (in {})", call.folder))
        }
    }

    fn call(id: &str, tool: &str, arguments: Value) -> Call {
        Call { quiet: false, id: id.into(), task: None, tool: tool.into(), arguments, folder: "/site".into() }
    }

    async fn all(node: &Node, call: Call) -> Vec<FromNode> {
        let (events, mut heard) = mpsc::unbounded_channel();
        node.call(call, events).await;
        std::iter::from_fn(|| heard.try_recv().ok()).collect()
    }

    /// The quiet wire disposition suppresses progress at the producer even during a large burst.
    #[tokio::test]
    async fn thousands_of_unobserved_chunks_leave_only_the_final_result() {
        let mut node = Node::this_computer();
        node.register(Arc::new(Echo));
        let mut quiet = call("quiet", "echo", json!({"chunks":10000}));
        quiet.quiet = true;
        let frames = all(&node, quiet).await;
        assert!(frames.len() <= 2, "{} frames", frames.len());
        assert!(frames.iter().any(|f| matches!(f, FromNode::Finished { .. })));
    }

    /// Failure to write Taken neither enters the tool nor reserves the id in memory. The
    /// retry after repair executes once, and the durable result survives reopening the node.
    #[tokio::test]
    async fn a_failed_acceptance_never_enters_the_tool() {
        let dir = std::env::temp_dir().join(format!("nypi-node-accept-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("journal.jsonl");
        let mut node = Node::this_computer().with_journal(file.clone()).unwrap();
        node.register(Arc::new(Echo));
        std::fs::create_dir(&file).unwrap();
        let ask = || call("same", "echo", json!("hello"));
        let failed = all(&node, ask()).await;
        assert!(
            matches!(&failed[..], [FromNode::Refused { reason, .. }] if reason.contains("journal call acceptance"))
        );
        assert!(node.unacknowledged().is_empty());
        std::fs::remove_dir(&file).unwrap();
        let heard = all(&node, ask()).await;
        assert!(matches!(
            heard.as_slice(),
            [FromNode::Started { .. }, FromNode::Output { .. }, FromNode::Finished { .. }]
        ));
        let reopened = Node::this_computer().with_journal(file).unwrap();
        assert_eq!(all(&reopened, ask()).await, heard[2..]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_node_declares_its_tools_and_carries_out_a_call_once() {
        let mut node = Node::this_computer();
        node.register(Arc::new(Echo));
        node.register(Arc::new(Echo));
        let report = node.report();
        assert_eq!(report.tools.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(), ["echo"]);
        assert_eq!(report.identity.kind, proto::DeviceKind::Computer);
        assert_eq!(node.prepare("echo", json!("hi")), json!({ "text": "hi" }));

        let heard = all(&node, call("c-1", "echo", json!({ "text": "hi" }))).await;
        assert_eq!(
            heard,
            [
                FromNode::Started { id: "c-1".into() },
                FromNode::Output { id: "c-1".into(), partial: CallResult::text("working") },
                FromNode::Finished { id: "c-1".into(), result: CallResult::text("hi (in /site)") },
            ]
        );
        // The same id again is answered from the journal while the hub has not acknowledged it,
        // and refused after, whatever it asks for; so is a tool the device does not have.
        let again = all(&node, call("c-1", "echo", json!({ "text": "twice" }))).await;
        assert_eq!(again, [FromNode::Finished { id: "c-1".into(), result: CallResult::text("hi (in /site)") }]);
        node.ack("c-1").unwrap();
        let again = all(&node, call("c-1", "echo", json!({ "text": "twice" }))).await;
        assert!(matches!(&again[..], [FromNode::Refused { reason, .. }] if reason.contains("at most once")));
        let unknown = all(&node, call("c-2", "tap", json!({}))).await;
        assert!(matches!(&unknown[..], [FromNode::Refused { reason, .. }] if reason.contains("tap is not a tool")));
        assert!(node.report().running.is_empty());
    }

    #[tokio::test]
    async fn the_device_has_the_last_word_and_a_call_can_be_withdrawn() {
        let gate: Gate =
            Arc::new(|call| (call.arguments["text"] == "secret").then(|| "not on this device".to_string()));
        let mut node = Node::this_computer().with_gate(gate);
        node.register(Arc::new(Echo));
        let refused = all(&node, call("c-1", "echo", json!({ "text": "secret" }))).await;
        assert_eq!(refused, [FromNode::Refused { id: "c-1".into(), reason: "not on this device".into() }]);

        let node = Arc::new(node);
        let (events, mut heard) = mpsc::unbounded_channel();
        let running = tokio::spawn({
            let node = node.clone();
            async move { node.call(call("c-2", "echo", json!({ "wait": true })), events).await }
        });
        assert_eq!(heard.recv().await, Some(FromNode::Started { id: "c-2".into() }));
        assert_eq!(node.report().running, ["c-2"]);
        node.cancel("c-2");
        running.await.unwrap();
        assert_eq!(
            heard.recv().await,
            Some(FromNode::Finished { id: "c-2".into(), result: CallResult::error("cancelled") })
        );
    }

    /// A call whose future is dropped mid-run (the hub's process gave up on it) leaves nothing
    /// named as running.
    #[tokio::test]
    async fn a_call_dropped_mid_run_is_no_longer_running() {
        let mut node = Node::this_computer();
        node.register(Arc::new(Echo));
        let (events, mut heard) = mpsc::unbounded_channel();
        let mut call = Box::pin(node.call(call("c-1", "echo", json!({ "wait": true })), events));
        assert!(tokio::time::timeout(std::time::Duration::from_millis(50), &mut call).await.is_err());
        assert_eq!(heard.recv().await, Some(FromNode::Started { id: "c-1".into() }));
        assert_eq!(node.report().running, ["c-1"]);
        drop(call);
        assert!(node.report().running.is_empty(), "the dropped call is let go");
    }

    /// The same id sent while its call still runs is refused, and the refusal is not journaled:
    /// the run's own result is what the hub gets, once, and nothing stale is handed over later.
    #[tokio::test]
    async fn a_repeated_id_of_a_running_call_is_refused_without_a_journal_entry() {
        let mut node = Node::this_computer();
        node.register(Arc::new(Echo));
        let node = Arc::new(node);
        let (events, mut heard) = mpsc::unbounded_channel();
        let running = tokio::spawn({
            let node = node.clone();
            async move { node.call(call("c-1", "echo", json!({ "wait": true })), events).await }
        });
        assert_eq!(heard.recv().await, Some(FromNode::Started { id: "c-1".into() }));
        let again = all(&node, call("c-1", "echo", json!({ "text": "twice" }))).await;
        assert!(matches!(&again[..], [FromNode::Refused { reason, .. }] if reason.contains("at most once")));
        assert!(node.unacknowledged().is_empty(), "no refusal stands as the call's result");
        node.cancel("c-1");
        running.await.unwrap();
        assert_eq!(
            node.unacknowledged(),
            [FromNode::Finished { id: "c-1".into(), result: CallResult::error("cancelled") }]
        );
        // Acknowledged, then asked again: refused, and still nothing left to hand over.
        node.ack("c-1").unwrap();
        let again = all(&node, call("c-1", "echo", json!({}))).await;
        assert!(matches!(&again[..], [FromNode::Refused { .. }]));
        assert!(node.unacknowledged().is_empty());
    }

    /// A result longer than a link's line (a huge image, a runaway tool) is an error that fits
    /// before it is journaled, so a link it is handed over on is never dropped for it.
    #[tokio::test]
    async fn an_oversized_result_is_a_bounded_error_before_it_is_journaled() {
        struct Huge;
        #[async_trait]
        impl NodeTool for Huge {
            fn declaration(&self) -> ToolDeclaration {
                ToolDeclaration {
                    name: "huge".into(),
                    description: String::new(),
                    parameters: json!({}),
                    sequential: false,
                }
            }
            async fn run(&self, _arguments: Value, _call: CallContext) -> CallResult {
                let data = "A".repeat(link::MAX_LINE + 1);
                let image = proto::Block::Image { data, mime_type: "image/png".into() };
                CallResult { content: vec![image], ..Default::default() }
            }
        }
        let dir = std::env::temp_dir().join(format!("nypi-node-huge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("journal.jsonl");
        let mut node = Node::this_computer().with_journal(file.clone()).unwrap();
        node.register(Arc::new(Huge));
        let heard = all(&node, call("c-1", "huge", json!({}))).await;
        let [FromNode::Started { .. }, FromNode::Finished { result, .. }] = &heard[..] else {
            panic!("{}", heard.len())
        };
        assert!(result.is_error);
        assert!(matches!(&result.content[..], [proto::Block::Text { text }] if text.contains("larger than the 32 MB")));
        assert!(std::fs::metadata(&file).unwrap().len() < 10_000, "only the error is journaled");
        assert_eq!(node.unacknowledged(), heard[1..]);

        // Served: the hub hears it, acknowledges it, and the link stays up.
        let node = Arc::new(node);
        let (hub, device) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(device);
        tokio::spawn(link::serve(node.clone(), read, write));
        let (from_node, mut to_node) = tokio::io::split(hub);
        let mut reader = tokio::io::BufReader::new(from_node);
        use tokio::io::AsyncWriteExt;
        let mut kinds = Vec::new();
        for _ in 0..2 {
            let line = lines::read_line(&mut reader, link::MAX_LINE).await.unwrap().unwrap();
            kinds.push(serde_json::from_str::<Value>(&line).unwrap()["type"].clone());
        }
        assert_eq!(kinds, ["hello", "finished"]);
        for message in [proto::ToNode::Ack { id: "c-1".into() }, proto::ToNode::Ping] {
            to_node.write_all(format!("{}\n", serde_json::to_string(&message).unwrap()).as_bytes()).await.unwrap();
        }
        let pong = lines::read_line(&mut reader, link::MAX_LINE).await.unwrap().unwrap();
        assert!(pong.contains("pong"));
        assert!(node.unacknowledged().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An ACP session the node hosts is work under way: the report counts it, so the machine is
    /// not taken for idle and updated under a running harness.
    #[test]
    fn an_acp_session_counts_as_running() {
        let node = Node::this_computer();
        assert!(node.report().running.is_empty());
        node.acp_sessions
            .lock()
            .unwrap()
            .insert("a-1".into(), ActiveAcp::Opening { serial: 1, stop: CancellationToken::new() });
        assert_eq!(node.report().running, ["acp:a-1"]);
        node.acp_sessions.lock().unwrap().remove("a-1");
        assert!(node.report().running.is_empty());
    }

    /// One update at a time, and while the updater is at work nothing new starts here: a call and
    /// a session are refused, saying why, and taken again once it has answered (decision D134).
    #[tokio::test]
    async fn one_update_at_a_time_and_nothing_starts_under_it() {
        let mut node = Node::this_computer();
        node.register(Arc::new(Echo));
        let node = Arc::new(node);
        let (begun, finish) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        node.on_update(Arc::new({
            let (begun, finish, runs) = (begun.clone(), finish.clone(), runs.clone());
            move |_| {
                let (begun, finish) = (begun.clone(), finish.clone());
                runs.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    begun.notify_one();
                    finish.notified().await;
                    Ok("in place".into())
                })
            }
        }));
        let first = tokio::spawn({
            let node = node.clone();
            async move { node.update(None).await }
        });
        begun.notified().await;
        assert!(node.update(None).await.unwrap_err().contains("already under way"));
        let refused = all(&node, call("c-1", "echo", json!({ "text": "hi" }))).await;
        assert!(
            matches!(&refused[..], [FromNode::Refused { reason, .. }] if reason.contains("updating")),
            "{refused:?}"
        );
        assert!(node.report().running.is_empty());
        finish.notify_one();
        assert_eq!(first.await.unwrap().unwrap(), "in place");
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(all(&node, call("c-2", "echo", json!({ "text": "hi" }))).await.len(), 3, "taken again");
        // Asked again, it runs again; one dropped half way leaves nothing held either.
        let again = tokio::time::timeout(Duration::from_millis(50), node.update(None)).await;
        assert!(again.is_err() && runs.load(Ordering::SeqCst) == 2);
        assert_eq!(all(&node, call("c-3", "echo", json!({ "text": "hi" }))).await.len(), 3);
    }

    /// A node still at work when the wait is over is not updated under the call: the updater never
    /// runs, and the hub is told how much was under way.
    #[tokio::test]
    async fn an_update_never_begins_over_a_call_or_a_session() {
        let mut node = Node::this_computer();
        node.register(Arc::new(Echo));
        let node = Arc::new(node);
        node.on_update(Arc::new(|_| Box::pin(async { panic!("the updater ran over work under way") })));
        let (events, mut heard) = mpsc::unbounded_channel();
        let running = tokio::spawn({
            let node = node.clone();
            async move { node.call(call("c-1", "echo", json!({ "wait": true })), events).await }
        });
        assert_eq!(heard.recv().await, Some(FromNode::Started { id: "c-1".into() }));
        let refused = node.update_within(None, Duration::from_millis(150)).await.unwrap_err();
        assert!(refused.contains("1 call(s)") && refused.contains("nothing was changed"), "{refused}");
        node.cancel("c-1");
        running.await.unwrap();
        let session = ActiveAcp::Opening { serial: 1, stop: CancellationToken::new() };
        node.acp_sessions.lock().unwrap().insert("a-1".into(), session);
        assert!(node.update_within(None, Duration::ZERO).await.is_err());
    }
}
