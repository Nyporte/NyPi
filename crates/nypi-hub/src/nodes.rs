//! The hub's register of nodes (docs/devices.md section 8, decision D66): which devices have a
//! node, what each last said about itself, and which are connected now. A node that is a
//! process of its own (`nypi node`) connects to a Unix socket in NyPi's run folder, says who it
//! is, and then answers the hub's calls; a thread whose place is on that device sends its
//! device tools' calls there (nypi-core/src/place.rs).
//!
//! The socket carries the node's protocol and nothing else: what connects there can answer
//! calls, and cannot give Lucia a task or answer an approval. It can still feed her false
//! results, so the agent's own tools must not reach it: the sandbox denies sockets in the run
//! folder, the guard refuses `nypi node` in a command, and a peer that is a process the hub
//! started is turned away, as on the daemon's socket.
//!
//! A node on another computer links over a machine's link (`daemon/remote.rs`), directly or
//! through the relay, under the name its key was admitted with, and may move to a new link at
//! any time (a relay link replaced by a direct one, decision D94). So what waits on a device is
//! kept on the register, not on a link, and what the hub says about it goes over the device's
//! link as it is when it is said: a call's events (by call id), a call's cancel, the answers to
//! a question about a folder or to an update (by question id, from the device asked only), and
//! ACP sessions (by session id). A call whose link drops is not given up at once: the node keeps
//! it running and journals its result (nypi-node/src/journal.rs), and the call waits up to the
//! lease for the device to come back on a new link and hand the result over, which the hub then
//! acknowledges (decision D74).
//!
//! A node may host coding harnesses (decision D110): an ACP session's lines and its Fabric MCP
//! requests travel the device's link, by session id. A session outlives a link that is replaced
//! or back within a grace period (decision D111); a device that stays away past it ends the
//! session, so the task settles rather than waits (the node stops the harness when its lease
//! runs out).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nypi_core::config::Paths;
use nypi_node::NodeLink;
use nypi_node::link::{MAX_LINE, read_line};
use nypi_node::proto::{Call, FromNode, McpServerConfig, PlaceContext, Report, ToNode};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::daemon::log;

/// A node says who it is within this long, or the connection is dropped.
const HELLO_WAIT: Duration = Duration::from_secs(10);
/// How often a connected node is asked whether it is there.
const PING_EVERY: Duration = Duration::from_secs(20);
/// A link silent for this long is lost.
const SILENT_LIMIT: Duration = Duration::from_secs(65);
/// When a node of a connected name says hello again, the link it had gets this long to show
/// it is still there; a link that says nothing is a dead one (a dropped SSH tunnel) and the new
/// one takes its place, instead of waiting out `SILENT_LIMIT`.
const PROBE_WAIT: Duration = Duration::from_secs(3);

/// Calls under way, by id (new for every call, so unique across devices).
type Calls = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<FromNode>>>>;

/// Questions put to devices that wait for an answer, by id, each with the device it was put to:
/// an answer counts only from that device, on whichever link it is on when it answers.
struct Pending<T>(Mutex<HashMap<String, (String, oneshot::Sender<T>)>>);

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Pending(Mutex::default())
    }
}

impl<T> Pending<T> {
    fn ask(&self, id: &str, device: &str) -> oneshot::Receiver<T> {
        let (answer, answered) = oneshot::channel();
        self.0.lock().unwrap().insert(id.to_string(), (device.to_string(), answer));
        answered
    }

    fn answer(&self, id: &str, device: &str, value: T) {
        let mut pending = self.0.lock().unwrap();
        if pending.get(id).is_some_and(|(asked, _)| asked == device)
            && let Some((_, waiting)) = pending.remove(id)
        {
            let _ = waiting.send(value);
        }
    }

    fn forget(&self, id: &str) {
        self.0.lock().unwrap().remove(id);
    }
}

/// Why a question got no answer.
enum Unanswered {
    /// The device was on no link to put it over.
    Away,
    /// No answer within the time it was given.
    Late,
}

/// One device in the register.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Known {
    /// What its node last said about itself.
    pub report: Report,
    pub connected: bool,
    /// Connected since then, or last seen then.
    pub since: String,
}

/// A node the hub reaches over a link.
pub struct RemoteNode {
    report: Mutex<Report>,
    to_node: mpsc::UnboundedSender<ToNode>,
    /// The calls under way on any link, each with where its events go: shared by every link of
    /// the register, so a result handed over on a new link reaches the call that waits for it.
    waiting: Calls,
    /// How long a call waits for its device to come back after its link drops.
    lease: Duration,
    /// Cancelled when the link is gone.
    gone: CancellationToken,
    /// When the node last said anything on its link: watched by a second link of the same name
    /// that asks whether this one is still there.
    heard: watch::Sender<tokio::time::Instant>,
    /// It came over a machine's link, under the name its key was admitted with.
    paired: bool,
    /// The ACP sessions of every link, by id (decisions D110, D111): the register's, so a session
    /// outlives the link it began on.
    acp: AcpSessions,
    /// The register, where questions, cancels, and ACP sessions go on over the device's next
    /// link.
    nodes: std::sync::Weak<Nodes>,
}

/// One ACP session, as the hub's side holds it: whichever link its device is on.
struct RemoteAcp {
    device: String,
    /// Waits for the node to say whether the harness started.
    opened: Option<oneshot::Sender<Result<Option<McpServerConfig>, String>>>,
    lines: mpsc::UnboundedSender<nypi_node::AcpIncoming>,
    fabric: mpsc::UnboundedSender<nypi_node::FabricIncoming>,
}

type AcpSessions = Arc<Mutex<HashMap<String, RemoteAcp>>>;

/// How long an ACP session waits for its device to be back on a link (a relay link replaced by
/// a direct one, a flapping connection) before it is given up (decision D111).
const ACP_RECONNECT_GRACE: Duration = Duration::from_secs(15);

/// How long a node gets to start a harness and say so.
const ACP_OPEN_WAIT: Duration = Duration::from_secs(90);

/// How long a node gets to say what a folder holds.
const CONTEXT_WAIT: Duration = Duration::from_secs(5);

impl RemoteNode {
    fn name(&self) -> String {
        self.report.lock().unwrap().identity.name.clone()
    }

    /// Whether this link says anything within `wait` of a ping: woken as soon as it does, or
    /// as soon as the link ends, and never later than `wait`.
    async fn answers_within(&self, wait: Duration) -> bool {
        let asked = tokio::time::Instant::now();
        let mut heard = self.heard.subscribe();
        let _ = self.to_node.send(ToNode::Ping);
        let answered = tokio::select! {
            said = tokio::time::timeout(wait, heard.wait_for(|at| *at >= asked)) => matches!(said, Ok(Ok(_))),
            _ = self.gone.cancelled() => false,
        };
        answered && !self.gone.is_cancelled()
    }

    /// Ask the node to update to `version` (or the latest release), and wait up to `wait` for
    /// its answer: what it did, or why not (decision D98). Asked of the device, over whichever
    /// link it is on.
    pub async fn update(&self, version: Option<String>, wait: Duration) -> Result<String, String> {
        match self.nodes.upgrade() {
            Some(nodes) => nodes.update(&self.name(), version, wait).await,
            None => Err("the hub is stopping".into()),
        }
    }

    /// Pass on what the node said to whoever waits for it. The last word on a call is
    /// acknowledged, so the node's journal lets it go, whether or not anyone still waits.
    fn deliver(&self, event: FromNode) {
        if event.acp_id().is_some() {
            return self.deliver_acp(event);
        }
        let event = match event {
            FromNode::Updated { id, ok, message } => {
                if let Some(nodes) = self.nodes.upgrade() {
                    nodes.updates.answer(&id, &self.name(), (ok, message));
                }
                return;
            }
            FromNode::PlaceContext { id, context } => {
                if let Some(nodes) = self.nodes.upgrade() {
                    nodes.asked.answer(&id, &self.name(), context);
                }
                return;
            }
            event => event,
        };
        let Some(id) = event.id().map(str::to_string) else { return };
        let last = event.ends_call();
        if let Some(caller) = self.waiting.lock().unwrap().get(&id) {
            let _ = caller.send(event);
        }
        if last {
            let _ = self.to_node.send(ToNode::Ack { id });
        }
    }
}

impl RemoteNode {
    /// Pass on a word of an ACP session to the session it is about. A word of a session the hub
    /// does not know (it gave the session up while the device was away) is answered with a
    /// close, so the harness it comes from is stopped rather than left running (decision D111).
    fn deliver_acp(&self, event: FromNode) {
        // Only the device a session runs on speaks for it.
        let me = self.name();
        let mut sessions = self.acp.lock().unwrap();
        let orphan = |id: String| {
            let _ = self.to_node.send(ToNode::AcpClose { id });
        };
        let event = match event.acp_id() {
            Some(id) if sessions.get(id).is_some_and(|session| session.device != me) => return,
            _ => event,
        };
        match event {
            FromNode::AcpOpened { id, mcp_server } => match sessions.get_mut(&id) {
                Some(session) => {
                    if let Some(opened) = session.opened.take() {
                        let _ = opened.send(Ok(mcp_server));
                    }
                }
                None => orphan(id),
            },
            FromNode::AcpOpenFailed { id, reason } => {
                if let Some(mut session) = sessions.remove(&id)
                    && let Some(opened) = session.opened.take()
                {
                    let _ = opened.send(Err(reason));
                }
            }
            FromNode::AcpRecv { id, line } => match sessions.get(&id) {
                Some(session) => {
                    let _ = session.lines.send(nypi_node::AcpIncoming::Line(line));
                }
                None => orphan(id),
            },
            FromNode::AcpClosed { id, reason, stderr_tail } => {
                if let Some(session) = sessions.remove(&id) {
                    let _ = session.lines.send(nypi_node::AcpIncoming::Closed { reason, stderr_tail });
                }
            }
            FromNode::FabricRequest { session_id, req_id, method, params } => match sessions.get(&session_id) {
                Some(session) => {
                    let _ = session.fabric.send(nypi_node::FabricIncoming { req_id, method, params });
                }
                None => orphan(session_id),
            },
            _ => {}
        }
    }
}

impl Nodes {
    /// The device's link now, waiting up to `grace` for it to be back on one.
    async fn link_within(&self, device: &str, grace: Duration) -> Option<Arc<RemoteNode>> {
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            let linked = self.linked.notified();
            tokio::pin!(linked);
            linked.as_mut().enable();
            if let Some(node) = self.get(device).filter(|node| !node.gone.is_cancelled()) {
                return Some(node);
            }
            if tokio::time::timeout_at(deadline, linked).await.is_err() {
                return None;
            }
        }
    }

    fn grace(&self) -> Duration {
        ACP_RECONNECT_GRACE.min(self.lease)
    }

    /// Returns once `device` has been off every link for longer than the grace period: a link
    /// replaced by another, or back within the grace, keeps it waiting.
    async fn away_past_grace(&self, device: &str) {
        loop {
            match self.get(device).filter(|node| !node.gone.is_cancelled()) {
                Some(link) => link.gone.cancelled().await,
                None => {
                    if self.link_within(device, self.grace()).await.is_none() {
                        return;
                    }
                }
            }
        }
    }

    /// Say `message` to `device` over the link it is on now, waiting a little for one.
    async fn tell(&self, device: &str, message: ToNode) -> bool {
        match self.link_within(device, self.grace()).await {
            Some(node) => node.to_node.send(message).is_ok(),
            None => false,
        }
    }

    /// Put `question` (whose id is `id`) to `device` over the link it is on now, and wait up to
    /// `wait` in all for its answer, which may come back on a later link of the device.
    async fn ask<T>(
        &self,
        pending: &Pending<T>,
        device: &str,
        id: &str,
        question: ToNode,
        wait: Duration,
    ) -> Result<T, Unanswered> {
        let answered = pending.ask(id, device);
        let asking = async {
            if !self.tell(device, question).await {
                return Err(Unanswered::Away);
            }
            answered.await.map_err(|_| Unanswered::Away)
        };
        let said = tokio::time::timeout(wait, asking).await;
        pending.forget(id);
        said.unwrap_or(Err(Unanswered::Late))
    }

    /// Ask `device` to update to `version` (or the latest release), and wait up to `wait` for
    /// its answer: what it did, or why not (decision D98).
    pub async fn update(&self, device: &str, version: Option<String>, wait: Duration) -> Result<String, String> {
        let id = format!("u-{}", uuid::Uuid::now_v7().simple());
        let question = ToNode::Update { id: id.clone(), version };
        match self.ask(&self.updates, device, &id, question, wait).await {
            Ok((true, message)) => Ok(message),
            Ok((false, message)) => Err(message),
            Err(Unanswered::Away) => Err("the node's link is gone".into()),
            Err(Unanswered::Late) => Err("the node did not answer in time".into()),
        }
    }

    /// What `folder` on `device` says about how to work in it, or None when the device does not
    /// answer within `CONTEXT_WAIT`.
    async fn place_context_of(&self, device: &str, folder: &str) -> Option<PlaceContext> {
        let id = format!("x-{}", uuid::Uuid::now_v7().simple());
        let question = ToNode::ReadPlaceContext { id: id.clone(), folder: folder.to_string() };
        self.ask(&self.asked, device, &id, question, CONTEXT_WAIT).await.ok()
    }

    /// Withdraw call `id` on `device`, over the link the device is on now, or else the one it
    /// comes back on within the lease: the node keeps a call going that long after its link
    /// drops, and a cancel said on the call's own link would be lost once that link is replaced.
    fn cancel_on(self: &Arc<Self>, device: &str, id: &str) {
        let cancel = ToNode::Cancel { id: id.to_string() };
        if let Some(node) = self.get(device).filter(|node| !node.gone.is_cancelled())
            && node.to_node.send(cancel.clone()).is_ok()
        {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let (nodes, device) = (self.clone(), device.to_string());
        runtime.spawn(async move {
            if let Some(node) = nodes.link_within(&device, nodes.lease).await {
                let _ = node.to_node.send(cancel);
            }
        });
    }

    /// Start a harness on `device` for an ACP session, and carry it over whichever link the
    /// device is on: a link replaced by another (relay to direct) or back within the grace
    /// period carries on; only a device that stays away ends it (decision D111).
    pub async fn open_acp_on(
        self: &Arc<Self>,
        device: &str,
        request: nypi_node::AcpOpenRequest,
    ) -> Result<nypi_node::NodeAcpSession, String> {
        let id = request.session_id.clone();
        let (lines_in, rx_lines) = mpsc::unbounded_channel();
        let (fabric_in, rx_fabric) = mpsc::unbounded_channel();
        let (opened, answer) = tokio::sync::oneshot::channel();
        let entry =
            RemoteAcp { device: device.to_string(), opened: Some(opened), lines: lines_in.clone(), fabric: fabric_in };
        self.acp.lock().unwrap().insert(id.clone(), entry);
        let open = ToNode::AcpOpen {
            id: id.clone(),
            agent: request.agent,
            cwd: request.cwd,
            task: request.task,
            fabric_server_name: request.fabric_server_name,
            fabric_transport: request.fabric_transport,
        };
        let sent = match self.get(device).filter(|node| !node.gone.is_cancelled()) {
            Some(node) => node.to_node.send(open).is_ok(),
            None => false,
        };
        if !sent {
            self.acp.lock().unwrap().remove(&id);
            return Err(format!("{device} is not connected"));
        }
        // A device that stays away while its harness starts will not say so: no waiting out the
        // whole start time for it.
        let started = tokio::select! {
            answer = tokio::time::timeout(ACP_OPEN_WAIT, answer) => match answer {
                Ok(Ok(started)) => started,
                Ok(Err(_)) => Err("the node did not say whether the harness started".to_string()),
                Err(_) => Err(format!("the harness did not start within {} s", ACP_OPEN_WAIT.as_secs())),
            },
            _ = self.away_past_grace(device) => Err(format!("{device} disconnected while the harness was starting")),
        };
        let mcp_server = match started {
            Ok(server) => server,
            Err(why) => {
                self.acp.lock().unwrap().remove(&id);
                // Only over a link it is on now: one that comes back later has its harness closed
                // when the unknown session speaks (`deliver_acp`).
                if let Some(node) = self.get(device) {
                    let _ = node.to_node.send(ToNode::AcpClose { id });
                }
                return Err(why);
            }
        };
        // Lines and the hub's Fabric answers go over the device's link as it is when they go.
        let (tx_lines, mut outgoing) = mpsc::unbounded_channel::<String>();
        let (tx_fabric, mut answers) = mpsc::unbounded_channel::<nypi_node::FabricReply>();
        let (nodes, name, sid) = (self.clone(), device.to_string(), id.clone());
        let carrying = tokio::spawn(async move {
            loop {
                let message = tokio::select! {
                    line = outgoing.recv() => match line {
                        Some(line) => ToNode::AcpSend { id: sid.clone(), line },
                        None => break,
                    },
                    Some((req_id, result, error)) = answers.recv() => {
                        ToNode::FabricResponse { session_id: sid.clone(), req_id, result, error }
                    }
                };
                nodes.tell(&name, message).await;
            }
        });
        // A link that ends is not the session's end: the device's next link takes it up, unless
        // the device stays away past the grace period.
        let (nodes, name, sid, watched) = (self.clone(), device.to_string(), id.clone(), lines_in);
        let watching = tokio::spawn(async move {
            loop {
                let Some(link) = nodes.get(&name).filter(|node| !node.gone.is_cancelled()) else {
                    if nodes.link_within(&name, nodes.grace()).await.is_some() {
                        continue;
                    }
                    break;
                };
                link.gone.cancelled().await;
                if !nodes.acp.lock().unwrap().contains_key(&sid) {
                    return;
                }
            }
            if nodes.acp.lock().unwrap().remove(&sid).is_some() {
                let reason = format!("{name} disconnected during the ACP session");
                let _ = watched.send(nypi_node::AcpIncoming::Closed { reason: Some(reason), stderr_tail: None });
            }
        });
        let (nodes, name, sid) = (self.clone(), device.to_string(), id);
        let close = Box::new(move || {
            carrying.abort();
            watching.abort();
            nodes.acp.lock().unwrap().remove(&sid);
            // Over the link the device is on now, if it is on one.
            if let Some(node) = nodes.get(&name) {
                let _ = node.to_node.send(ToNode::AcpClose { id: sid });
            }
        });
        Ok(nypi_node::NodeAcpSession::new(mcp_server, rx_lines, tx_lines, rx_fabric, tx_fabric, close))
    }
}

#[async_trait]
impl NodeLink for RemoteNode {
    fn report(&self) -> Report {
        self.report.lock().unwrap().clone()
    }

    async fn call(&self, call: Call, events: mpsc::UnboundedSender<FromNode>) {
        let id = call.id.clone();
        let away = |why: &str| FromNode::Refused { id: id.clone(), reason: format!("{} {why}", self.name()) };
        let (answers, mut heard) = mpsc::unbounded_channel();
        self.waiting.lock().unwrap().insert(id.clone(), answers);
        if self.gone.is_cancelled() || self.to_node.send(ToNode::Call(call)).is_err() {
            let _ = events.send(away("is not connected"));
        } else {
            loop {
                tokio::select! {
                    event = heard.recv() => {
                        let Some(event) = event else { break };
                        let last = event.ends_call();
                        let _ = events.send(event);
                        if last {
                            break;
                        }
                    }
                    // The node keeps the call going and its result in its journal: wait for it
                    // to come back on a new link. Past the lease, say so, and let the model
                    // decide what to do about a step that may or may not have happened.
                    _ = self.gone.cancelled() => {
                        let back = tokio::time::timeout(self.lease, async {
                            while let Some(event) = heard.recv().await {
                                let last = event.ends_call();
                                let _ = events.send(event);
                                if last {
                                    return true;
                                }
                            }
                            false
                        });
                        if !back.await.unwrap_or(false) {
                            let _ = events.send(away("went away during this call; whether it was carried out is not known"));
                        }
                        break;
                    }
                }
            }
        }
        self.waiting.lock().unwrap().remove(&id);
    }

    /// Over the device's link as it is now, not necessarily the one the call went out on.
    fn cancel(&self, id: &str) {
        if let Some(nodes) = self.nodes.upgrade() {
            nodes.cancel_on(&self.name(), id);
        }
    }

    async fn place_context(&self, folder: &str) -> Option<PlaceContext> {
        self.nodes.upgrade()?.place_context_of(&self.name(), folder).await
    }

    async fn open_acp(&self, request: nypi_node::AcpOpenRequest) -> Result<nypi_node::NodeAcpSession, String> {
        match self.nodes.upgrade() {
            Some(nodes) => nodes.open_acp_on(&self.name(), request).await,
            None => Err("the hub is stopping".into()),
        }
    }
}

/// A device by its name, whichever link its node is on at the moment: what a thread whose place
/// is on that device holds, so the thread outlives the node going away and coming back.
struct ByName {
    nodes: Arc<Nodes>,
    name: String,
}

#[async_trait]
impl NodeLink for ByName {
    /// What the node says now, or what it last said before it went away.
    fn report(&self) -> Report {
        match self.nodes.get(&self.name) {
            Some(node) => node.report(),
            None => {
                self.nodes.known.lock().unwrap().get(&self.name).map(|known| known.report.clone()).unwrap_or(Report {
                    identity: nypi_node::proto::Identity {
                        name: self.name.clone(),
                        kind: nypi_node::proto::DeviceKind::Computer,
                        system: String::new(),
                        version: String::new(),
                        home: None,
                    },
                    tools: Vec::new(),
                    running: Vec::new(),
                    relay: false,
                    harnesses: Vec::new(),
                })
            }
        }
    }

    async fn call(&self, call: Call, events: mpsc::UnboundedSender<FromNode>) {
        match self.nodes.get(&self.name) {
            Some(node) => node.call(call, events).await,
            None => {
                let reason = format!("{} is not connected (nypi devices shows when it was last seen)", self.name);
                let _ = events.send(FromNode::Refused { id: call.id, reason });
            }
        }
    }

    fn cancel(&self, id: &str) {
        self.nodes.cancel_on(&self.name, id);
    }

    async fn place_context(&self, folder: &str) -> Option<PlaceContext> {
        self.nodes.get(&self.name)?;
        self.nodes.place_context_of(&self.name, folder).await
    }

    async fn open_acp(&self, request: nypi_node::AcpOpenRequest) -> Result<nypi_node::NodeAcpSession, String> {
        match self.nodes.get(&self.name) {
            Some(_) => self.nodes.open_acp_on(&self.name, request).await,
            None => Err(format!("{} is not connected (nypi devices shows when it was last seen)", self.name)),
        }
    }
}

/// The register: every device the hub has heard from, and the links that are open now.
pub struct Nodes {
    paths: Paths,
    connected: Mutex<HashMap<String, Arc<RemoteNode>>>,
    known: Mutex<BTreeMap<String, Known>>,
    waiting: Calls,
    /// How long a call waits for its device after the link drops (the node's own lease).
    lease: Duration,
    /// The register itself, for the links it hands out by name.
    me: std::sync::Weak<Nodes>,
    /// The ACP sessions on any link, by id (decision D111).
    acp: AcpSessions,
    /// Questions about a folder that wait for a device's answer (decision D80).
    asked: Pending<PlaceContext>,
    /// Updates asked of a device that wait for its answer (decision D98).
    updates: Pending<(bool, String)>,
    /// Told whenever a device comes on a link, for whatever waits for its device.
    linked: tokio::sync::Notify,
}

/// A runtime reaches the hub's devices through the register (decision D79): each by its name,
/// on whichever link its node is on when a call is made.
impl nypi_core::place::DeviceLookup for Nodes {
    fn devices(&self) -> Vec<nypi_core::place::DeviceInfo> {
        self.list()
            .into_values()
            .map(|known| nypi_core::place::DeviceInfo {
                name: known.report.identity.name,
                kind: format!("{:?}", known.report.identity.kind).to_lowercase(),
                system: known.report.identity.system,
                home: known.report.identity.home,
                connected: known.connected,
                tools: known.report.tools,
                harnesses: known.report.harnesses,
            })
            .collect()
    }

    fn node(&self, device: &str) -> Result<Arc<dyn NodeLink>, String> {
        let Some(nodes) = self.me.upgrade() else { return Err("the hub is stopping".to_string()) };
        if self.get(device).is_some() {
            return Ok(Arc::new(ByName { nodes, name: device.to_string() }));
        }
        match self.known.lock().unwrap().contains_key(device) {
            true => Err(format!("{device} is not connected (nypi devices shows when it was last seen)")),
            false => Err(format!("no device named {device} is known to this hub (nypi devices lists them)")),
        }
    }
}

/// The register as it was last written: what `nypi devices` reads.
pub fn read_register(paths: &Paths) -> BTreeMap<String, Known> {
    std::fs::read_to_string(paths.devices()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

impl Nodes {
    /// Open the register. Whatever it says was connected is not, until its node says so again.
    pub fn open(paths: &Paths) -> Arc<Nodes> {
        Nodes::open_with(paths, nypi_node::link::LEASE)
    }

    /// The register for a daemon that is about to start: read, and not written until `started`,
    /// so a second `nypi hub run` that finds one running leaves that one's register as it is.
    pub fn starting(paths: &Paths) -> Arc<Nodes> {
        Nodes::read(paths, nypi_node::link::LEASE)
    }

    /// The daemon holds its socket: the register on disk is this one from now on.
    pub fn started(&self) {
        self.save();
    }

    /// `open`, with calls waiting `lease` for a device whose link dropped.
    pub(crate) fn open_with(paths: &Paths, lease: Duration) -> Arc<Nodes> {
        let nodes = Nodes::read(paths, lease);
        nodes.save();
        nodes
    }

    fn read(paths: &Paths, lease: Duration) -> Arc<Nodes> {
        let mut known = read_register(paths);
        for device in known.values_mut() {
            device.connected = false;
        }
        Arc::new_cyclic(|me| Nodes {
            paths: paths.clone(),
            connected: Mutex::default(),
            known: Mutex::new(known),
            waiting: Calls::default(),
            lease,
            me: me.clone(),
            acp: AcpSessions::default(),
            asked: Pending::default(),
            updates: Pending::default(),
            linked: tokio::sync::Notify::new(),
        })
    }

    /// The node of the device named `name`, when it is connected.
    pub fn get(&self, name: &str) -> Option<Arc<RemoteNode>> {
        self.connected.lock().unwrap().get(name).cloned()
    }

    /// The device named `name`, for a thread to work at. None when no node of that name is
    /// connected now: a conversation is not opened at a device that is away.
    pub fn place(self: &Arc<Self>, name: &str, folder: &str) -> Option<nypi_core::place::Remote> {
        self.get(name)?;
        let node = Arc::new(ByName { nodes: self.clone(), name: name.to_string() });
        Some(nypi_core::place::Remote { node, folder: folder.to_string() })
    }

    pub fn list(&self) -> BTreeMap<String, Known> {
        self.known.lock().unwrap().clone()
    }

    /// Write the register whole, through a draft of its own, with the register held: two saves
    /// at once can never put an older picture over a newer one (decision D126).
    fn save(&self) {
        let known = self.known.lock().unwrap();
        let written = serde_json::to_vec_pretty(&*known)
            .map_err(std::io::Error::other)
            .and_then(|bytes| nypi_vault::atomic::write(&self.paths.devices(), &bytes));
        if let Err(error) = written {
            log(&format!("the register of devices was not written: {error}"));
        }
    }

    fn note(&self, report: Report, connected: bool) {
        let name = report.identity.name.clone();
        let since = chrono::Utc::now().to_rfc3339();
        self.known.lock().unwrap().insert(name, Known { report, connected, since });
        self.save();
    }

    /// One node's link, from its hello to its end.
    pub async fn link<R, W>(self: &Arc<Self>, read: R, write: W)
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        self.link_as(read, write, None).await
    }

    /// `link`, for a node that was paired under `paired` (decision D80): it is that device and
    /// no other, whatever name it gives itself.
    pub async fn link_as<R, W>(self: &Arc<Self>, read: R, write: W, paired: Option<&str>)
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        self.link_until(read, write, paired, CancellationToken::new()).await
    }

    /// `link_as`, ending when `stop` is cancelled (the device was unpaired, decision D83), with
    /// the register told as for any link that ends.
    pub async fn link_until<R, W>(
        self: &Arc<Self>,
        read: R,
        mut write: W,
        paired: Option<&str>,
        stop: CancellationToken,
    ) where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let mut lines = BufReader::new(read);
        let hello = tokio::time::timeout(HELLO_WAIT, read_line(&mut lines, MAX_LINE)).await;
        let Ok(Ok(Some(line))) = hello else { return };
        let Ok(FromNode::Hello { mut report }) = serde_json::from_str::<FromNode>(&line) else {
            return log("a connection to the node socket did not begin with a node's hello");
        };
        if let Some(paired) = paired
            && report.identity.name != paired
        {
            log(&format!("the node paired as {paired} calls itself {}; it is {paired} here", report.identity.name));
            report.identity.name = paired.to_string();
        }
        let name = report.identity.name.clone();
        let (to_node, mut outgoing) = mpsc::unbounded_channel::<ToNode>();
        let node = Arc::new(RemoteNode {
            report: Mutex::new(report.clone()),
            to_node: to_node.clone(),
            waiting: self.waiting.clone(),
            lease: self.lease,
            gone: CancellationToken::new(),
            heard: watch::Sender::new(tokio::time::Instant::now()),
            paired: paired.is_some(),
            acp: self.acp.clone(),
            nodes: self.me.clone(),
        });
        // One node per name. A machine's link is that machine's (its key says so), so a new one
        // takes the earlier one's place at once: the machine moved to another way to the hub
        // (decision D94). On the local socket, where a node names itself, a link of that name
        // that still answers is that device, and the newcomer is not; one that stays silent is a
        // dead link its device has come back from.
        if let Some(earlier) = self.get(&name).filter(|_| paired.is_some()) {
            log(&format!("node {name} linked again; its earlier link is closed"));
            earlier.gone.cancel();
        } else if let Some(earlier) = self.get(&name) {
            if earlier.answers_within(PROBE_WAIT).await {
                return log(&format!("refused a second node named {name}: one is connected"));
            }
            log(&format!("node {name} came back; its silent link is dropped"));
            earlier.gone.cancel();
        }
        self.connected.lock().unwrap().insert(name.clone(), node.clone());
        self.linked.notify_waiters();
        log(&format!("node {name} connected ({} tools)", report.tools.len()));
        self.note(report, true);
        let writing = tokio::spawn(async move {
            while let Some(message) = outgoing.recv().await {
                let Ok(mut line) = serde_json::to_vec(&message) else { continue };
                line.push(b'\n');
                if write.write_all(&line).await.is_err() {
                    break;
                }
            }
        });
        let pinging = tokio::spawn(async move {
            let mut ticks = tokio::time::interval(PING_EVERY);
            loop {
                ticks.tick().await;
                if to_node.send(ToNode::Ping).is_err() {
                    break;
                }
            }
        });
        // A node answers a ping, so a link that says nothing for this long is not there; one
        // whose device came back on a new link ends at once.
        loop {
            let line = tokio::select! {
                read = tokio::time::timeout(SILENT_LIMIT, read_line(&mut lines, MAX_LINE)) => match read {
                    Ok(Ok(Some(line))) => line,
                    _ => break,
                },
                _ = node.gone.cancelled() => break,
                _ = stop.cancelled() => break,
            };
            node.heard.send_replace(tokio::time::Instant::now());
            match serde_json::from_str::<FromNode>(&line) {
                Ok(FromNode::Hello { report }) if report.identity.name == name => {
                    *node.report.lock().unwrap() = report.clone();
                    self.note(report, true);
                }
                Ok(event) => node.deliver(event),
                // A line the hub does not understand is a newer node's; the rest still is.
                Err(_) => {}
            }
        }
        node.gone.cancel();
        writing.abort();
        pinging.abort();
        // A link replaced by its device's new one leaves the register to the new one.
        let replaced = {
            let mut connected = self.connected.lock().unwrap();
            let current = connected.get(&name).is_some_and(|now| Arc::ptr_eq(now, &node));
            if current {
                connected.remove(&name);
            }
            !current
        };
        if !replaced {
            let last = node.report();
            self.note(last, false);
            log(&format!("node {name} went away"));
        }
    }

    /// The nodes connected over machines' links, by name, with what each last said.
    pub fn paired(&self) -> Vec<(String, Arc<RemoteNode>)> {
        let mut nodes: Vec<(String, Arc<RemoteNode>)> = self
            .connected
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, node)| node.paired)
            .map(|(name, node)| (name.clone(), node.clone()))
            .collect();
        nodes.sort_by(|a, b| a.0.cmp(&b.0));
        nodes
    }

    /// Tell every node that came over a machine's link the hub's epoch and direct addresses
    /// (decision D94).
    pub fn tell_paired(&self, epoch: u64, direct: &[String]) {
        for node in self.connected.lock().unwrap().values().filter(|node| node.paired) {
            let _ = node.to_node.send(ToNode::Hub { epoch, direct: direct.to_vec() });
        }
    }

    /// Take nodes' connections until the listener closes.
    pub async fn serve(self: Arc<Self>, listener: UnixListener) {
        while let Ok((stream, _)) = listener.accept().await {
            let nodes = self.clone();
            tokio::spawn(async move {
                if crate::daemon::started_by_this_process(&stream).await {
                    return log("refused a node connection from a program Lucia started");
                }
                let (read, write) = stream.into_split();
                nodes.link(read, write).await;
            });
        }
    }
}

/// Connect to the hub's node socket (the hub's own path, or one forwarded from another machine).
pub async fn dial(socket: &std::path::Path) -> std::io::Result<UnixStream> {
    UnixStream::connect(socket).await
}

#[cfg(test)]
mod tests {
    use nypi_node::proto::{CallResult, ToolDeclaration};
    use nypi_node::{CallContext, Node, NodeTool};
    use serde_json::{Value, json};

    use super::*;

    struct Echo;

    #[async_trait]
    impl NodeTool for Echo {
        fn declaration(&self) -> ToolDeclaration {
            ToolDeclaration {
                name: "echo".into(),
                description: String::new(),
                parameters: json!({}),
                sequential: false,
            }
        }

        async fn run(&self, arguments: Value, call: CallContext) -> CallResult {
            if arguments["forever"] == true {
                call.cancel.cancelled().await;
                return CallResult::error("withdrawn");
            }
            call.output(CallResult::text("working"));
            CallResult::text(format!("{} in {}", arguments["text"].as_str().unwrap_or_default(), call.folder))
        }
    }

    fn laptop() -> Arc<Node> {
        let mut node = Node::this_computer().named("laptop");
        node.register(Arc::new(Echo));
        Arc::new(node)
    }

    async fn until(what: &str, ready: impl Fn() -> bool) {
        for _ in 0..200 {
            if ready() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never: {what}");
    }

    async fn all(node: &RemoteNode, id: &str, arguments: Value) -> Vec<FromNode> {
        let (events, mut heard) = mpsc::unbounded_channel();
        let call = Call { id: id.into(), task: None, tool: "echo".into(), arguments, folder: "/site".into() };
        node.call(call, events).await;
        std::iter::from_fn(|| heard.try_recv().ok()).collect()
    }

    #[tokio::test]
    async fn a_node_registers_over_a_socket_answers_calls_and_is_kept_in_the_register_when_away() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let socket = home.path().join("n.sock");
        // A device that does not come back is given up on after the lease.
        let nodes = Nodes::open_with(&paths, Duration::from_millis(300));
        let serving = tokio::spawn(nodes.clone().serve(UnixListener::bind(&socket).unwrap()));

        // A node that is another process connects and says who it is. It gets a runtime of its
        // own here, so that it can die as a process does: everything of it at once.
        let device = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let at = socket.clone();
        device.spawn(async move {
            let (read, write) = dial(&at).await.unwrap().into_split();
            nypi_node::link::serve(laptop(), read, write).await
        });
        until("the node is registered", || nodes.get("laptop").is_some()).await;
        let node = nodes.get("laptop").unwrap();
        assert_eq!(node.report().tools[0].name, "echo");
        let register = read_register(&paths);
        assert!(register["laptop"].connected, "{register:?}");

        // A call goes over the link, and its output and result come back.
        let heard = all(&node, "c-1", json!({ "text": "hello" })).await;
        assert_eq!(
            heard,
            [
                FromNode::Started { id: "c-1".into() },
                FromNode::Output { id: "c-1".into(), partial: CallResult::text("working") },
                FromNode::Finished { id: "c-1".into(), result: CallResult::text("hello in /site") },
            ]
        );
        // The node's own "at most once" holds over the link too.
        let again = all(&node, "c-1", json!({ "text": "twice" })).await;
        assert!(matches!(&again[..], [FromNode::Refused { reason, .. }] if reason.contains("at most once")));

        // A second device claiming the same name is not let in beside the first.
        let (read, write) = dial(&socket).await.unwrap().into_split();
        let imposter = tokio::spawn(nypi_node::link::serve(laptop(), read, write));
        imposter.await.unwrap().unwrap();
        assert!(Arc::ptr_eq(&nodes.get("laptop").unwrap(), &node));

        // The device goes away in the middle of a call: the caller is told, and the register
        // keeps what the device last said, as away.
        let waiting = tokio::spawn({
            let node = node.clone();
            async move { all(&node, "c-2", json!({ "forever": true })).await }
        });
        until("the call is under way", || node.waiting.lock().unwrap().contains_key("c-2")).await;
        device.shutdown_background();
        let heard = waiting.await.unwrap();
        let Some(FromNode::Refused { reason, .. }) = heard.last() else { panic!("{heard:?}") };
        assert!(reason.starts_with("laptop went away during this call"), "{reason}");
        until("the node is marked away", || nodes.get("laptop").is_none()).await;
        let register = read_register(&paths);
        assert_eq!((register["laptop"].connected, register["laptop"].report.tools.len()), (false, 1));
        let late = all(&node, "c-3", json!({ "text": "anyone?" })).await;
        assert!(matches!(&late[..], [FromNode::Refused { reason, .. }] if reason == "laptop is not connected"));

        // A hub that starts again does not believe an old register about who is connected.
        std::fs::write(paths.devices(), serde_json::to_vec(&nodes.list()).unwrap().as_slice()).unwrap();
        let mut stale = nodes.list();
        stale.get_mut("laptop").unwrap().connected = true;
        std::fs::write(paths.devices(), serde_json::to_vec(&stale).unwrap()).unwrap();
        assert!(!Nodes::open(&paths).list()["laptop"].connected);
        serving.abort();
    }

    /// A device whose old link died without a word (a dropped SSH tunnel) is let back in at
    /// once on its new link, not after the old one has been silent for a minute.
    #[tokio::test]
    async fn a_device_back_on_a_new_link_replaces_its_silent_one() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let socket = home.path().join("n.sock");
        let nodes = Nodes::open(&paths);
        let serving = tokio::spawn(nodes.clone().serve(UnixListener::bind(&socket).unwrap()));

        // The old link: it says hello, then nothing ever again, and keeps the socket open.
        let mut dead = dial(&socket).await.unwrap();
        let hello = FromNode::Hello { report: laptop().report() };
        let mut line = serde_json::to_vec(&hello).unwrap();
        line.push(b'\n');
        dead.write_all(&line).await.unwrap();
        until("the old link is registered", || nodes.get("laptop").is_some()).await;
        let old = nodes.get("laptop").unwrap();

        let started = std::time::Instant::now();
        let (read, write) = dial(&socket).await.unwrap().into_split();
        let back = tokio::spawn(nypi_node::link::serve(laptop(), read, write));
        while nodes.get("laptop").is_none_or(|now| Arc::ptr_eq(&now, &old)) {
            assert!(started.elapsed() < Duration::from_secs(10), "the new link never replaced the silent one");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "well before the silent limit");
        assert!(old.gone.is_cancelled());
        // The old link's end leaves the new one in the register, connected.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(nodes.get("laptop").is_some() && read_register(&paths)["laptop"].connected);
        back.abort();
        serving.abort();
        drop(dead);
    }

    /// A fleet update (decision D98): the hub asks a node to update, the node's own updater runs
    /// once its calls are done, and its answer comes back; the version a node says it runs is in
    /// the register; a node with no updater says so.
    #[tokio::test]
    async fn a_node_updates_itself_when_the_hub_asks() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let socket = home.path().join("n.sock");
        let nodes = Nodes::open(&paths);
        tokio::spawn(nodes.clone().serve(UnixListener::bind(&socket).unwrap()));
        let node = laptop();
        let asked = Arc::new(Mutex::new(None::<Option<String>>));
        let seen = asked.clone();
        node.on_update(Arc::new(move |version| {
            *seen.lock().unwrap() = Some(version.clone());
            Box::pin(async move { Ok(format!("{} in place", version.unwrap_or_default())) })
        }));
        node.set_relay(true);
        let (read, write) = dial(&socket).await.unwrap().into_split();
        tokio::spawn(nypi_node::link::serve(node, read, write));
        until("the node is registered", || nodes.get("laptop").is_some()).await;
        let remote = nodes.get("laptop").unwrap();
        let report = remote.report();
        assert_eq!(report.identity.version, env!("CARGO_PKG_VERSION"), "the version it runs");
        assert!(report.relay, "and that it runs the relay");
        assert_eq!(read_register(&paths)["laptop"].report.identity.version, env!("CARGO_PKG_VERSION"));
        let said = remote.update(Some("v0.4.1".into()), Duration::from_secs(5)).await.unwrap();
        assert_eq!(said, "v0.4.1 in place");
        assert_eq!(*asked.lock().unwrap(), Some(Some("v0.4.1".to_string())));

        // A node with no updater says it cannot.
        let plain = Node::this_computer().named("other");
        let (read, write) = dial(&socket).await.unwrap().into_split();
        tokio::spawn(nypi_node::link::serve(Arc::new(plain), read, write));
        until("the other node", || nodes.get("other").is_some()).await;
        let refused = nodes.get("other").unwrap().update(None, Duration::from_secs(5)).await.unwrap_err();
        assert!(refused.contains("cannot update itself"), "{refused}");
    }

    /// A harness played in memory: it answers each line with `echo: <line>`.
    struct EchoHost;

    #[async_trait]
    impl nypi_node::HarnessHost for EchoHost {
        fn declarations(&self) -> Vec<nypi_node::proto::HarnessDeclaration> {
            vec![nypi_node::proto::HarnessDeclaration {
                name: "agy".into(),
                protocol: "acp".into(),
                available: true,
                mcp_transport: Some(nypi_node::proto::FabricTransport::Http),
            }]
        }

        async fn spawn(
            &self,
            _agent: &str,
            _cwd: &str,
            _task: Option<&str>,
        ) -> Result<nypi_node::HarnessProcess, String> {
            use tokio::io::AsyncBufReadExt;
            let (ours, theirs) = tokio::io::duplex(1 << 16);
            let (their_read, mut their_write) = tokio::io::split(theirs);
            tokio::spawn(async move {
                let mut lines = BufReader::new(their_read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let _ = their_write.write_all(format!("echo: {line}\n").as_bytes()).await;
                }
            });
            let (reader, writer) = tokio::io::split(ours);
            Ok(nypi_node::HarnessProcess {
                reader: Box::new(reader),
                writer: Box::new(writer),
                stderr: None,
                killer: None,
            })
        }
    }

    /// A harness that never says it started.
    struct SilentHost;

    #[async_trait]
    impl nypi_node::HarnessHost for SilentHost {
        fn declarations(&self) -> Vec<nypi_node::proto::HarnessDeclaration> {
            EchoHost.declarations()
        }

        async fn spawn(
            &self,
            _agent: &str,
            _cwd: &str,
            _task: Option<&str>,
        ) -> Result<nypi_node::HarnessProcess, String> {
            std::future::pending().await
        }
    }

    /// A device that goes away for good while its harness starts ends the open once the grace
    /// period is over, not when the whole start time (`ACP_OPEN_WAIT`) runs out (decision D111).
    #[tokio::test]
    async fn opening_a_session_fails_soon_when_its_device_goes_away_for_good() {
        use nypi_core::place::DeviceLookup;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let socket = home.path().join("n.sock");
        let nodes = Nodes::open_with(&paths, Duration::from_millis(300));
        assert_eq!(nodes.grace(), Duration::from_millis(300));
        tokio::spawn(nodes.clone().serve(UnixListener::bind(&socket).unwrap()));
        let device = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let at = socket.clone();
        device.spawn(async move {
            let node = Arc::new(Node::this_computer().named("vps").with_harnesses(Arc::new(SilentHost)));
            let (read, write) = dial(&at).await.unwrap().into_split();
            nypi_node::link::serve(node, read, write).await
        });
        until("the node is registered", || nodes.get("vps").is_some()).await;
        let link = nodes.node("vps").unwrap();
        let request = nypi_node::AcpOpenRequest {
            session_id: "a-2".into(),
            agent: "agy".into(),
            cwd: "/srv/app".into(),
            task: None,
            fabric_server_name: None,
            fabric_transport: None,
        };
        let opening = tokio::spawn(async move { link.open_acp(request).await.map(|_| ()) });
        until("the session is registered", || nodes.acp.lock().unwrap().contains_key("a-2")).await;
        tokio::time::sleep(Duration::from_millis(50)).await;

        let started = tokio::time::Instant::now();
        device.shutdown_background();
        let refused = tokio::time::timeout(Duration::from_secs(10), opening).await.expect("well under 90 s").unwrap();
        let why = refused.unwrap_err();
        assert!(why.contains("vps disconnected while the harness was starting"), "{why}");
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!nodes.acp.lock().unwrap().contains_key("a-2"), "the session is let go");
    }

    /// A harness on another device (decision D110): the node says it hosts one, a session's lines
    /// and its Fabric requests cross the link both ways, and when the device goes away the
    /// session is told at once rather than left waiting.
    #[tokio::test]
    async fn an_acp_session_runs_over_a_nodes_link_and_ends_when_the_link_does() {
        use nypi_core::place::DeviceLookup;
        use tokio::io::AsyncReadExt;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let socket = home.path().join("n.sock");
        let nodes = Nodes::open_with(&paths, Duration::from_millis(300));
        tokio::spawn(nodes.clone().serve(UnixListener::bind(&socket).unwrap()));
        let device = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let at = socket.clone();
        device.spawn(async move {
            let node = Arc::new(Node::this_computer().named("vps").with_harnesses(Arc::new(EchoHost)));
            let (read, write) = dial(&at).await.unwrap().into_split();
            nypi_node::link::serve(node, read, write).await
        });
        until("the node is registered", || nodes.get("vps").is_some()).await;
        let listed = nodes.devices();
        assert_eq!(listed[0].harnesses[0].name, "agy", "the register says what it hosts");

        let link = nodes.node("vps").unwrap();
        let request = nypi_node::AcpOpenRequest {
            session_id: "a-1".into(),
            agent: "agy".into(),
            cwd: "/srv/app".into(),
            task: Some("t-1".into()),
            fabric_server_name: Some("nypi_0a1b2c3d".into()),
            fabric_transport: Some(nypi_node::proto::FabricTransport::Http),
        };
        let mut session = link.open_acp(request).await.unwrap();
        let server = session.mcp_server.as_ref().expect("an endpoint on the device").to_value();
        session.tx_lines.send("hello".into()).unwrap();
        assert_eq!(session.rx_lines.recv().await, Some(nypi_node::AcpIncoming::Line("echo: hello".into())));

        // The harness calls its endpoint on the device; the request crosses the link to the hub.
        let url = server["url"].as_str().unwrap().to_string();
        let bearer = server["headers"][0]["value"].as_str().unwrap().to_string();
        let calling = tokio::spawn(async move {
            let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
            let head = format!(
                "POST /mcp HTTP/1.1\r\nAuthorization: {bearer}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            answer
        });
        let asked = session.rx_fabric.recv().await.unwrap();
        assert_eq!(asked.method, "tools/list");
        session.tx_fabric.send((asked.req_id, Some(json!({ "tools": [{ "name": "nypi_devices" }] })), None)).unwrap();
        assert!(calling.await.unwrap().contains("nypi_devices"));

        // The device goes away mid-session: the session is told, and settles.
        device.shutdown_background();
        let ended = tokio::time::timeout(Duration::from_secs(80), session.rx_lines.recv()).await.unwrap();
        let Some(nypi_node::AcpIncoming::Closed { reason: Some(reason), .. }) = ended else { panic!("{ended:?}") };
        assert!(reason.contains("vps disconnected during the ACP session"), "{reason}");
    }

    /// A device's link is replaced by another (decision D94: a relay link by a direct one, about
    /// a minute in): the ACP session under way carries on over the new link, lines and Fabric
    /// requests both ways, and is not closed (decision D111).
    #[tokio::test]
    async fn an_acp_session_carries_on_when_its_device_moves_to_another_link() {
        use tokio::io::AsyncReadExt;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let nodes = Nodes::open_with(&paths, Duration::from_secs(5));
        let node = Arc::new(Node::this_computer().named("vps").with_harnesses(Arc::new(EchoHost)));
        let link = |nodes: &Arc<Nodes>, node: &Arc<Node>| {
            let (hub_side, device_side) = tokio::io::duplex(1 << 20);
            let (hub_read, hub_write) = tokio::io::split(hub_side);
            let (device_read, device_write) = tokio::io::split(device_side);
            let nodes = nodes.clone();
            tokio::spawn(async move { nodes.link_as(hub_read, hub_write, Some("vps")).await });
            tokio::spawn(nypi_node::link::serve_with_lease(
                node.clone(),
                device_read,
                device_write,
                Duration::from_secs(60),
            ));
        };
        link(&nodes, &node);
        until("the first link", || nodes.get("vps").is_some()).await;
        let first = nodes.get("vps").unwrap();
        let request = nypi_node::AcpOpenRequest {
            session_id: "a-1".into(),
            agent: "agy".into(),
            cwd: "/srv/app".into(),
            task: None,
            fabric_server_name: Some("nypi_0a1b2c3d".into()),
            fabric_transport: Some(nypi_node::proto::FabricTransport::Http),
        };
        let mut session =
            nypi_core::place::DeviceLookup::node(&*nodes, "vps").unwrap().open_acp(request).await.unwrap();
        session.tx_lines.send("before".into()).unwrap();
        assert_eq!(session.rx_lines.recv().await, Some(nypi_node::AcpIncoming::Line("echo: before".into())));

        link(&nodes, &node);
        until("the second link replaced the first", || nodes.get("vps").is_some_and(|now| !Arc::ptr_eq(&now, &first)))
            .await;
        assert!(first.gone.is_cancelled());
        session.tx_lines.send("after".into()).unwrap();
        let next = tokio::time::timeout(Duration::from_secs(5), session.rx_lines.recv()).await.unwrap();
        assert_eq!(next, Some(nypi_node::AcpIncoming::Line("echo: after".into())), "the session went on");

        let server = session.mcp_server.as_ref().unwrap().to_value();
        let url = server["url"].as_str().unwrap().to_string();
        let bearer = server["headers"][0]["value"].as_str().unwrap().to_string();
        let calling = tokio::spawn(async move {
            let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
            let head = format!(
                "POST /mcp HTTP/1.1\r\nAuthorization: {bearer}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            answer
        });
        let asked = tokio::time::timeout(Duration::from_secs(5), session.rx_fabric.recv()).await.unwrap().unwrap();
        session.tx_fabric.send((asked.req_id, Some(json!({ "tools": [] })), None)).unwrap();
        assert!(calling.await.unwrap().contains("\"tools\""), "Fabric requests cross the new link too");
        assert!(session.rx_lines.try_recv().is_err(), "nothing closed the session");
    }

    /// A word of a session the hub does not know is answered with a close: a harness the hub
    /// gave up on while its device was away is stopped the moment it speaks (decision D111).
    #[tokio::test]
    async fn a_word_of_an_unknown_session_is_answered_with_a_close() {
        use tokio::io::AsyncBufReadExt;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let nodes = Nodes::open_with(&paths, Duration::from_secs(5));
        let (hub_side, device_side) = tokio::io::duplex(1 << 16);
        let (hub_read, hub_write) = tokio::io::split(hub_side);
        tokio::spawn({
            let nodes = nodes.clone();
            async move { nodes.link_as(hub_read, hub_write, Some("vps")).await }
        });
        let (device_read, mut device_write) = tokio::io::split(device_side);
        let mut said = BufReader::new(device_read).lines();
        let hello = FromNode::Hello { report: Node::this_computer().named("vps").report() };
        for message in [hello, FromNode::AcpRecv { id: "ghost".into(), line: "{}".into() }] {
            device_write.write_all(format!("{}\n", serde_json::to_string(&message).unwrap()).as_bytes()).await.unwrap();
        }
        loop {
            let line = tokio::time::timeout(Duration::from_secs(5), said.next_line()).await.unwrap().unwrap().unwrap();
            match serde_json::from_str::<ToNode>(&line).unwrap() {
                ToNode::AcpClose { id } => {
                    assert_eq!(id, "ghost");
                    break;
                }
                ToNode::Ping => continue,
                other => panic!("{other:?}"),
            }
        }
    }

    /// Link `device` to the register as the paired machine `vps`, over a pipe, as a machine's
    /// link (direct or through the relay) does: each new one takes the earlier one's place.
    fn link_vps(nodes: &Arc<Nodes>, device: &Arc<Node>) {
        let (hub_side, device_side) = tokio::io::duplex(1 << 20);
        let (hub_read, hub_write) = tokio::io::split(hub_side);
        let (device_read, device_write) = tokio::io::split(device_side);
        let nodes = nodes.clone();
        tokio::spawn(async move { nodes.link_as(hub_read, hub_write, Some("vps")).await });
        tokio::spawn(nypi_node::link::serve_with_lease(
            device.clone(),
            device_read,
            device_write,
            Duration::from_secs(60),
        ));
    }

    /// A machine's link played by hand: the device's end of a pipe whose other end the register
    /// holds as `vps`, after its hello.
    async fn raw_vps(
        nodes: &Arc<Nodes>,
    ) -> (
        tokio::io::WriteHalf<tokio::io::DuplexStream>,
        tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    ) {
        use tokio::io::AsyncBufReadExt;
        let (hub_side, device_side) = tokio::io::duplex(1 << 16);
        let (hub_read, hub_write) = tokio::io::split(hub_side);
        let nodes = nodes.clone();
        tokio::spawn(async move { nodes.link_as(hub_read, hub_write, Some("vps")).await });
        let (device_read, mut device_write) = tokio::io::split(device_side);
        let hello = FromNode::Hello { report: Node::this_computer().named("vps").report() };
        device_write.write_all(format!("{}\n", serde_json::to_string(&hello).unwrap()).as_bytes()).await.unwrap();
        (device_write, BufReader::new(device_read).lines())
    }

    /// The next thing the hub says on a link that is not a ping.
    async fn next_not_ping(said: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> ToNode {
        loop {
            let line = tokio::time::timeout(Duration::from_secs(5), said.next_line()).await.unwrap().unwrap().unwrap();
            match serde_json::from_str::<ToNode>(&line).unwrap() {
                ToNode::Ping => continue,
                other => return other,
            }
        }
    }

    async fn say(to_hub: &mut (impl AsyncWrite + Unpin), message: FromNode) {
        to_hub.write_all(format!("{}\n", serde_json::to_string(&message).unwrap()).as_bytes()).await.unwrap();
    }

    /// A call goes out on one link and its device moves to another (a relay link replaced by a
    /// direct one): withdrawing the call still reaches the device, over the link it is on now,
    /// and the call ends at once rather than when its lease runs out.
    #[tokio::test]
    async fn a_cancel_goes_over_the_link_that_replaced_the_calls_own() {
        let home = tempfile::tempdir().unwrap();
        let nodes = Nodes::open_with(&Paths { home: home.path().to_path_buf() }, Duration::from_secs(60));
        let mut device = Node::this_computer().named("vps");
        device.register(Arc::new(Echo));
        let device = Arc::new(device);
        link_vps(&nodes, &device);
        until("the first link", || nodes.get("vps").is_some()).await;
        let first = nodes.get("vps").unwrap();
        let calling = tokio::spawn({
            let first = first.clone();
            async move { all(&first, "c-1", json!({ "forever": true })).await }
        });
        until("the call runs on the device", || device.report().running.contains(&"c-1".to_string())).await;

        link_vps(&nodes, &device);
        until("the second link replaced the first", || nodes.get("vps").is_some_and(|now| !Arc::ptr_eq(&now, &first)))
            .await;
        assert!(first.gone.is_cancelled());
        first.cancel("c-1");
        let heard =
            tokio::time::timeout(Duration::from_secs(5), calling).await.expect("well before the lease").unwrap();
        let withdrawn = FromNode::Finished { id: "c-1".into(), result: CallResult::error("withdrawn") };
        assert_eq!(heard.last(), Some(&withdrawn), "{heard:?}");
    }

    /// A question about a folder put on one link is answered on the device's next: the answer
    /// still reaches who asked. An answer from another device to that question does not count.
    #[tokio::test]
    async fn a_place_context_answer_on_the_devices_new_link_reaches_who_asked() {
        let home = tempfile::tempdir().unwrap();
        let nodes = Nodes::open_with(&Paths { home: home.path().to_path_buf() }, Duration::from_secs(5));
        let (_first_write, mut first_said) = raw_vps(&nodes).await;
        until("the first link", || nodes.get("vps").is_some()).await;
        let first = nodes.get("vps").unwrap();
        let asking = tokio::spawn({
            let first = first.clone();
            async move { first.place_context("/srv/app").await }
        });
        let ToNode::ReadPlaceContext { id, folder } = next_not_ping(&mut first_said).await else {
            panic!("a question")
        };
        assert_eq!(folder, "/srv/app");

        // Another device that names the question is not the one asked.
        let (other, device) = tokio::io::duplex(1 << 16);
        let (other_read, other_write) = tokio::io::split(other);
        tokio::spawn({
            let nodes = nodes.clone();
            async move { nodes.link_as(other_read, other_write, Some("laptop")).await }
        });
        let (_device_read, mut device_write) = tokio::io::split(device);
        say(&mut device_write, FromNode::Hello { report: Node::this_computer().named("laptop").report() }).await;
        let forged = PlaceContext { specialists: vec!["forged".into()], ..Default::default() };
        say(&mut device_write, FromNode::PlaceContext { id: id.clone(), context: forged }).await;

        let (mut second_write, _second_said) = raw_vps(&nodes).await;
        until("the second link replaced the first", || nodes.get("vps").is_some_and(|now| !Arc::ptr_eq(&now, &first)))
            .await;
        let context = PlaceContext { specialists: vec!["reviewer".into()], ..Default::default() };
        say(&mut second_write, FromNode::PlaceContext { id, context: context.clone() }).await;
        let answer = tokio::time::timeout(Duration::from_secs(5), asking).await.unwrap().unwrap();
        assert_eq!(answer, Some(context), "the device's own answer, on its new link");
    }

    /// An update asked on one link is answered after the device moved to another: the answer
    /// goes out on the device's new link and reaches the hub's waiter (decision D98).
    #[tokio::test]
    async fn an_update_answered_after_the_device_moved_to_a_new_link_reaches_who_asked() {
        let home = tempfile::tempdir().unwrap();
        let nodes = Nodes::open_with(&Paths { home: home.path().to_path_buf() }, Duration::from_secs(5));
        let device = Arc::new(Node::this_computer().named("vps"));
        let (started, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
        device.on_update(Arc::new({
            let (started, release) = (started.clone(), release.clone());
            move |version| {
                let (started, release) = (started.clone(), release.clone());
                Box::pin(async move {
                    started.notify_one();
                    release.notified().await;
                    Ok(format!("{} in place", version.unwrap_or_default()))
                })
            }
        }));
        link_vps(&nodes, &device);
        until("the first link", || nodes.get("vps").is_some()).await;
        let first = nodes.get("vps").unwrap();
        let asking = tokio::spawn({
            let first = first.clone();
            async move { first.update(Some("v0.9.0".into()), Duration::from_secs(10)).await }
        });
        tokio::time::timeout(Duration::from_secs(5), started.notified()).await.expect("the device began its update");
        link_vps(&nodes, &device);
        until("the second link replaced the first", || nodes.get("vps").is_some_and(|now| !Arc::ptr_eq(&now, &first)))
            .await;
        release.notify_one();
        let said = tokio::time::timeout(Duration::from_secs(5), asking).await.unwrap().unwrap();
        assert_eq!(said.as_deref(), Ok("v0.9.0 in place"));
    }

    /// When a node of a connected name says hello on the local socket, the hub asks the link it
    /// has whether it is still there, and is woken by what happens rather than by a clock: a
    /// link that answers turns the newcomer away at once, and one that ends while asked lets the
    /// newcomer in at once, not when `PROBE_WAIT` runs out.
    #[tokio::test]
    async fn the_probe_of_an_earlier_link_wakes_as_soon_as_it_is_answered_or_ends() {
        use tokio::io::AsyncBufReadExt;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let socket = home.path().join("n.sock");
        let nodes = Nodes::open(&paths);
        let serving = tokio::spawn(nodes.clone().serve(UnixListener::bind(&socket).unwrap()));

        let (old_read, mut old_write) = dial(&socket).await.unwrap().into_split();
        let mut old_said = BufReader::new(old_read).lines();
        let hello = FromNode::Hello { report: laptop().report() };
        say(&mut old_write, hello).await;
        until("the old link is registered", || nodes.get("laptop").is_some()).await;
        let old = nodes.get("laptop").unwrap();
        // The ping every link gets when it begins.
        let first = tokio::time::timeout(Duration::from_secs(5), old_said.next_line()).await.unwrap().unwrap().unwrap();
        assert!(first.contains("ping"), "{first}");

        // A link that answers: the newcomer is turned away well within the wait.
        let asked = tokio::time::Instant::now();
        let (read, write) = dial(&socket).await.unwrap().into_split();
        let turned_away = tokio::spawn(nypi_node::link::serve(laptop(), read, write));
        let probe = tokio::time::timeout(Duration::from_secs(5), old_said.next_line()).await.unwrap().unwrap().unwrap();
        assert!(probe.contains("ping"), "{probe}");
        say(&mut old_write, FromNode::Pong).await;
        tokio::time::timeout(PROBE_WAIT, turned_away).await.expect("turned away at once").unwrap().unwrap();
        assert!(asked.elapsed() < PROBE_WAIT / 2, "{:?}", asked.elapsed());
        assert!(nodes.get("laptop").is_some_and(|now| Arc::ptr_eq(&now, &old)));

        // A link that ends while it is asked: the newcomer takes its place at once.
        let (read, write) = dial(&socket).await.unwrap().into_split();
        let back = tokio::spawn(nypi_node::link::serve(laptop(), read, write));
        let probe = tokio::time::timeout(Duration::from_secs(5), old_said.next_line()).await.unwrap().unwrap().unwrap();
        assert!(probe.contains("ping"), "{probe}");
        let ended = tokio::time::Instant::now();
        drop(old_write);
        drop(old_said);
        until("the newcomer took the old link's place", || {
            nodes.get("laptop").is_some_and(|now| !Arc::ptr_eq(&now, &old))
        })
        .await;
        assert!(ended.elapsed() < PROBE_WAIT / 2, "woken by the end, not the clock: {:?}", ended.elapsed());
        back.abort();
        serving.abort();
    }
}
