//! ACP sessions over a node's link (decisions D110, D111): a harness started on a device for a
//! task, its lines and its Fabric MCP requests carried by session id over whichever link the
//! device is on. A session is the register's, not a link's: a link replaced by another or back
//! within the grace period carries on, a device that stays away past it ends the session, and a
//! word of a session the hub does not know is answered with a close.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nypi_node::proto::{FromNode, McpServerConfig, ToNode};
use tokio::sync::{mpsc, oneshot};

use super::{Nodes, RemoteNode};

/// One ACP session, as the hub's side holds it: whichever link its device is on.
pub(super) struct RemoteAcp {
    /// Bind retries and observations to the machine that accepted this session.
    pub(super) peer_key: Option<String>,
    pub(super) device: String,
    received: u64,
    pub(super) sent: u64,
    pub(super) legacy: bool,
    /// Waits for the node to say whether the harness started.
    opened: Option<oneshot::Sender<Result<Option<McpServerConfig>, String>>>,
    pub(super) lines: mpsc::UnboundedSender<nypi_node::AcpIncoming>,
    fabric: mpsc::UnboundedSender<nypi_node::FabricIncoming>,
}

pub(super) type AcpSessions = Arc<Mutex<HashMap<String, RemoteAcp>>>;

/// How long a node gets to start a harness and say so.
const ACP_OPEN_WAIT: Duration = Duration::from_secs(90);

/// A session being opened, until it is: dropped before then (the open failed, or whoever opened
/// it stopped waiting), it takes the session off the register and closes its harness over the
/// link the device is on now, so no harness is left running for a session nobody holds.
struct Opening {
    peer_key: Option<String>,
    nodes: Arc<Nodes>,
    device: String,
    id: String,
    /// Whether the node was asked to start a harness, so that there is one to close.
    asked: bool,
    opened: bool,
}

impl Drop for Opening {
    fn drop(&mut self) {
        if self.opened {
            return;
        }
        self.nodes.acp.lock().unwrap().remove(&self.id);
        // Only over a link it is on now: one that comes back later has its harness closed when
        // the unknown session speaks (`deliver_acp`).
        if self.asked
            && let Some(node) = self.nodes.get(&self.device).filter(|node| node.peer_key == self.peer_key)
        {
            let _ = node.to_node.send(ToNode::AcpClose { id: self.id.clone() });
        }
    }
}

impl RemoteNode {
    /// Pass on a word of an ACP session to the session it is about. A word of a session the hub
    /// does not know (it gave the session up while the device was away) is answered with a
    /// close, so the harness it comes from is stopped rather than left running (decision D111).
    pub(super) fn deliver_acp(&self, event: FromNode) {
        // Only the device a session runs on speaks for it.
        let me = self.name();
        let mut sessions = self.acp.lock().unwrap();
        let orphan = |id: String| {
            let _ = self.to_node.send(ToNode::AcpClose { id });
        };
        let event = match event.acp_id() {
            Some(id)
                if sessions
                    .get(id)
                    .is_some_and(|session| session.device != me || session.peer_key != self.peer_key) =>
            {
                return;
            }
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
            FromNode::AcpDelivery { id, sequence, line } => match sessions.get_mut(&id) {
                Some(session) => {
                    if sequence > session.received {
                        let _ = session.lines.send(nypi_node::AcpIncoming::Line(line));
                        session.received = sequence;
                    }
                    let _ = self.to_node.send(ToNode::AcpAck { id, sequence });
                }
                None => orphan(id),
            },
            FromNode::AcpRecv { id, line } => match sessions.get_mut(&id) {
                Some(session) => {
                    session.legacy = true;
                    let _ = session.lines.send(nypi_node::AcpIncoming::Line(line));
                }
                None => orphan(id),
            },
            FromNode::AcpClosed { id, reason, stderr_tail } => {
                if let Some(mut session) = sessions.remove(&id) {
                    if let Some(opened) = session.opened.take() {
                        let _ =
                            opened.send(Err(reason.clone().unwrap_or_else(|| "harness closed while opening".into())));
                    }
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

/// Give a link a frame it can still carry: None once it took it. A link whose end has begun
/// (`gone`), or whose writer has stopped (the send fails), takes nothing: the frame comes back,
/// and the link is marked gone so that `link_within` passes over it instead of handing it out
/// again at once.
fn offer(link: &RemoteNode, frame: ToNode) -> Option<ToNode> {
    if link.gone.is_cancelled() {
        return Some(frame);
    }
    let refused = link.to_node.send(frame).err()?;
    link.gone.cancel();
    Some(refused.0)
}

/// Carry one line of session `sid` to its harness over the device's link, numbered in order.
/// The number is taken and published under the register's lock and the sessions' lock (in that
/// order, as a new link publishes its `AcpResume` watermark), and advanced only for a line a live
/// link took: a line a dead link refused is offered to the next link within the grace, under
/// the same number, so the node's count and `sent` never part and a live session is never ended
/// by a resume that miscounts. False when the session is over (closed, no link within the
/// grace, or the device now under another pairing).
async fn carry_line(nodes: &Arc<Nodes>, name: &str, sid: &str, line: String) -> bool {
    let mut line = line;
    loop {
        let Some(link) = nodes.link_within(name, nodes.grace()).await else { return false };
        let connected = nodes.connected.lock().unwrap();
        if !connected.get(name).is_some_and(|current| Arc::ptr_eq(current, &link)) {
            continue;
        }
        let mut sessions = nodes.acp.lock().unwrap();
        let Some(session) = sessions.get_mut(sid) else { return false };
        if session.peer_key != link.peer_key {
            return false;
        }
        let sequence = session.sent + 1;
        match offer(&link, ToNode::AcpSend { id: sid.to_string(), sequence, line }) {
            None => {
                session.sent = sequence;
                return true;
            }
            Some(ToNode::AcpSend { line: refused, .. }) => line = refused,
            // `offer` gives back the very frame it was given.
            Some(_) => return false,
        }
    }
}

/// Carry the hub's answer to a Fabric request over the device's link as it is when it goes,
/// through a cutover too: refused by a link that is ending, it is offered to the next within
/// the grace. False when no link of the same pairing comes back within it.
async fn carry_answer(nodes: &Nodes, name: &str, key: Option<&str>, answer: ToNode) -> bool {
    let mut answer = answer;
    loop {
        let Some(link) = nodes.link_within(name, nodes.grace()).await else { return false };
        if link.peer_key.as_deref() != key {
            return false;
        }
        match offer(&link, answer) {
            None => return true,
            Some(refused) => answer = refused,
        }
    }
}

impl Nodes {
    /// Start a harness on `device` for an ACP session, and carry it over whichever link the
    /// device is on: a link replaced by another (relay to direct) or back within the grace
    /// period carries on; only a device that stays away ends it (decision D111).
    pub async fn open_acp_on(
        self: &Arc<Self>,
        device: &str,
        expected_peer: Option<&str>,
        request: nypi_node::AcpOpenRequest,
    ) -> Result<nypi_node::NodeAcpSession, String> {
        let host = self
            .get(device)
            .filter(|node| !node.gone.is_cancelled())
            .ok_or_else(|| format!("{device} is not connected"))?;
        // Compare the exact link about to receive the folder and task, including when a round reopens its harness.
        if host.peer_key.as_deref() != expected_peer {
            return Err(format!("{device} is connected under a different pairing"));
        }
        let peer_key = host.peer_key.clone();
        let id = request.session_id.clone();
        let (lines_in, rx_lines) = mpsc::unbounded_channel();
        let (fabric_in, rx_fabric) = mpsc::unbounded_channel();
        let (opened, answer) = tokio::sync::oneshot::channel();
        let entry = RemoteAcp {
            peer_key: peer_key.clone(),
            legacy: false,
            sent: 0,
            received: 0,
            device: device.to_string(),
            opened: Some(opened),
            lines: lines_in.clone(),
            fabric: fabric_in,
        };
        self.acp.lock().unwrap().insert(id.clone(), entry);
        let mut opening = Opening {
            peer_key: peer_key.clone(),
            nodes: self.clone(),
            device: device.to_string(),
            id: id.clone(),
            asked: false,
            opened: false,
        };
        let open = ToNode::AcpOpen {
            replay: true,
            id: id.clone(),
            agent: request.agent,
            cwd: request.cwd,
            task: request.task,
            fabric_server_name: request.fabric_server_name,
            fabric_transport: request.fabric_transport,
        };
        if host.gone.is_cancelled() || host.to_node.send(open).is_err() {
            return Err(format!("{device} is not connected"));
        }
        opening.asked = true;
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
        // A failed start is closed by `opening` as it is dropped.
        let mcp_server = started?;
        opening.opened = true;
        // Lines and the hub's Fabric answers go over the device's link as it is when they go.
        let (tx_lines, mut outgoing) = mpsc::unbounded_channel::<String>();
        let (tx_fabric, mut answers) = mpsc::unbounded_channel::<nypi_node::FabricReply>();
        let (nodes, name, sid) = (self.clone(), device.to_string(), id.clone());
        let carrying_key = peer_key.clone();
        let carrying = tokio::spawn(async move {
            loop {
                tokio::select! {
                    line = outgoing.recv() => match line {
                        Some(line) => {
                            if !carry_line(&nodes, &name, &sid, line).await {
                                return;
                            }
                        }
                        None => break,
                    },
                    Some((req_id, result, error)) = answers.recv() => {
                        let answer = ToNode::FabricResponse { session_id: sid.clone(), req_id, result, error };
                        if !carry_answer(&nodes, &name, carrying_key.as_deref(), answer).await {
                            return;
                        }
                    }
                }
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
        let closing_key = peer_key.clone();
        let close = Box::new(move || {
            carrying.abort();
            watching.abort();
            nodes.acp.lock().unwrap().remove(&sid);
            // Over the link the device is on now, if it is on one.
            if let Some(node) = nodes.get(&name).filter(|node| node.peer_key == closing_key) {
                let _ = node.to_node.send(ToNode::AcpClose { id: sid });
            }
        });
        Ok(nypi_node::NodeAcpSession::new(
            mcp_server,
            match peer_key {
                Some(key) => nypi_node::AcpInput::Paired { key, input: rx_lines },
                None => nypi_node::AcpInput::Registered(rx_lines),
            },
            tx_lines,
            rx_fabric,
            tx_fabric,
            close,
        ))
    }
}
