//! One node's link to the register, from its hello to its end: one node per name (a machine's
//! new link takes its earlier one's place at once; on the local socket a silent link gives way
//! to its device come back), pings and silence, the lines the node says passed on to whoever
//! waits for them, and the node socket the hub listens on.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use nypi_node::accept::accepted;
use nypi_node::lines::read_line;
use nypi_node::link::MAX_LINE;
use nypi_node::proto::{FromNode, ToNode};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use super::{Nodes, RemoteNode};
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
pub(super) const PROBE_WAIT: Duration = Duration::from_secs(3);

impl RemoteNode {
    /// Whether this link says anything within `wait` of a ping: woken as soon as it does, or
    /// as soon as the link ends, and never later than `wait`.
    pub(super) async fn answers_within(&self, wait: Duration) -> bool {
        let asked = tokio::time::Instant::now();
        let mut heard = self.heard.subscribe();
        let _ = self.to_node.send(ToNode::Ping);
        let answered = tokio::select! {
            said = tokio::time::timeout(wait, heard.wait_for(|at| *at >= asked)) => matches!(said, Ok(Ok(_))),
            _ = self.gone.cancelled() => false,
        };
        answered && !self.gone.is_cancelled()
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

/// A node's link in the register, until it ends: its end (or its future dropped) cancels `gone`,
/// so the calls and sessions that wait on it move on, and takes it off the register unless a
/// newer link of the device took its place.
struct Linked {
    nodes: Arc<Nodes>,
    node: Arc<RemoteNode>,
    name: String,
}

impl Drop for Linked {
    fn drop(&mut self) {
        self.node.gone.cancel();
        let replaced = {
            let mut connected = self.nodes.connected.lock().unwrap();
            let current = connected.get(&self.name).is_some_and(|now| Arc::ptr_eq(now, &self.node));
            if current {
                connected.remove(&self.name);
            }
            !current
        };
        if !replaced {
            self.nodes.note(&self.node, false);
            log(&format!("node {} went away", self.name));
        }
    }
}

impl Nodes {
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
        self.link_until(read, write, paired, None, CancellationToken::new()).await
    }

    /// `link_as`, ending when `stop` is cancelled (the device was unpaired, decision D83), with
    /// the register told as for any link that ends.
    pub async fn link_until<R, W>(
        self: &Arc<Self>,
        read: R,
        mut write: W,
        paired: Option<&str>,
        peer_key: Option<&str>,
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
            peer_key: peer_key.map(str::to_owned),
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
        //
        // The earlier link is not ended here but once this one has taken its place in
        // `connected` (below): ended first, its end would take the device off the register and
        // leave whatever carries a session's lines or answers (acp.rs) with no link to find
        // during the cutover, and its sessions' resume watermark would be read before this link
        // is the one they go over.
        if paired.is_some() && self.get(&name).is_some() {
            log(&format!("node {name} linked again; its earlier link is closed"));
        } else if let Some(earlier) = self.get(&name) {
            if earlier.answers_within(PROBE_WAIT).await {
                return log(&format!("refused a second node named {name}: one is connected"));
            }
            log(&format!("node {name} came back; its silent link is dropped"));
        }
        // The link this one displaces (the earlier one, or another put in while this one probed
        // the earlier) ends now, after the swap, rather than run on beside it unseen.
        // A node can lose its harness while absent (including a full replay buffer).
        // Its retained frames arrive before the answer to this probe.
        let displaced = {
            let mut connected = self.connected.lock().unwrap();
            self.acp.lock().unwrap().retain(|id, session| {
                if session.device != name {
                    return true;
                }
                if session.peer_key != node.peer_key {
                    let _ = session.lines.send(nypi_node::AcpIncoming::Closed {
                        reason: Some("the device name now belongs to a different pairing".into()),
                        stderr_tail: None,
                    });
                    return false;
                }
                if session.legacy {
                    // An old node cannot prove delivery across links. End only this session.
                    let _ = session.lines.send(nypi_node::AcpIncoming::Closed {
                        reason: Some("legacy ACP link disconnected; prompt outcome unknown".into()),
                        stderr_tail: None,
                    });
                    let _ = to_node.send(ToNode::AcpClose { id: id.clone() });
                    return false;
                }
                let _ = to_node.send(ToNode::AcpResume { id: id.clone(), sent: session.sent });
                true
            });
            connected.insert(name.clone(), node.clone())
        };
        if let Some(displaced) = displaced.filter(|displaced| !Arc::ptr_eq(displaced, &node)) {
            displaced.gone.cancel();
        }
        // However this link ends, at its end or dropped with whatever held it, the register
        // is told.
        let _linked = Linked { nodes: self.clone(), node: node.clone(), name: name.clone() };
        self.linked.notify_waiters();
        log(&format!("node {name} connected ({} tools)", report.tools.len()));
        self.note(&node, true);
        // Both end with this link, however it ends: dropped with it as well as at its end. The
        // writer's own end ends the link too (its guard cancels `gone`): a write that fails
        // leaves a half-open connection that would take frames into a queue nobody writes out
        // until `SILENT_LIMIT`; ended at once, what it carried moves to the device's next link.
        let writer_gone = node.gone.clone();
        let _writing = AbortOnDropHandle::new(tokio::spawn(async move {
            let _gone = writer_gone.drop_guard();
            while let Some(message) = outgoing.recv().await {
                let Ok(mut line) = serde_json::to_vec(&message) else { continue };
                line.push(b'\n');
                if write.write_all(&line).await.is_err() {
                    break;
                }
            }
        }));
        let _pinging = AbortOnDropHandle::new(tokio::spawn(async move {
            let mut ticks = tokio::time::interval(PING_EVERY);
            loop {
                ticks.tick().await;
                if to_node.send(ToNode::Ping).is_err() {
                    break;
                }
            }
        }));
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
                Ok(FromNode::Hello { mut report }) if paired.is_some() || report.identity.name == name => {
                    // A paired link keeps its authenticated name on every heartbeat.
                    report.identity.name.clone_from(&name);
                    *node.report.lock().unwrap() = report;
                    self.note(&node, true);
                }
                // A legacy node has no periodic report. Its pong still dates its last heartbeat.
                Ok(FromNode::Pong) if node.report.lock().unwrap().health.is_none() => self.note(&node, true),
                Ok(event) => node.deliver(event),
                // A line the hub does not understand is a newer node's; the rest still is.
                Err(_) => {}
            }
        }
    }

    /// Take nodes' connections until this is dropped: the links taken
    /// here are held by it and end with it, so a hub that stops leaves no node linked to it.
    pub async fn serve(self: Arc<Self>, listener: UnixListener) {
        let mut links = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                (stream, _) = accepted(|| listener.accept()) => {
                    let nodes = self.clone();
                    links.spawn(async move {
                        if crate::daemon::started_by_this_process(&stream).await {
                            return log("refused a node connection from a program Lucia started");
                        }
                        let (read, write) = stream.into_split();
                        nodes.link(read, write).await;
                    });
                }
                Some(_) = links.join_next(), if !links.is_empty() => {}
            }
        }
    }
}

/// Connect to the hub's node socket (the hub's own path, or one forwarded from another machine).
pub async fn dial(socket: &std::path::Path) -> std::io::Result<UnixStream> {
    UnixStream::connect(socket).await
}
