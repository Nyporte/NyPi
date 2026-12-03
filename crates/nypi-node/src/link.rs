//! A node on a link (docs/devices.md section 7): the node says who it is and what it offers,
//! then takes the hub's calls, carries them out side by side, and says what became of each.
//! One message is one line of JSON, in both directions, no longer than `MAX_LINE`. The link is
//! any pair of byte streams: the hub's local socket, or a paired machine's link, directly or
//! through the relay. A device may move to a new link at any time (a relay link replaced by a
//! direct one), so everything but a pong (an answer about the link itself) is said on whichever
//! link is up when it is said: a call's messages, an ACP session's, and the answers to `update`
//! and `read_place_context`.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use nypi_node_proto::{FromNode, ToNode};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::Node;

/// How long calls go on after their link drops, for the hub to come back on another one (an
/// SSH tunnel that flapped, a laptop lid shut for a moment). Their results wait in the journal.
pub const LEASE: Duration = Duration::from_secs(120);
/// The longest line either end takes: a call's result with an image fits, a runaway does not.
pub const MAX_LINE: usize = 32 << 20;

/// One line of `reader`, without its newline; None at the end. A line longer than `limit`
/// ends the link with an error instead of filling memory.
pub async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R, limit: usize) -> std::io::Result<Option<String>> {
    let mut line = Vec::new();
    let read = (&mut *reader).take(limit as u64 + 1).read_until(b'\n', &mut line).await?;
    if read == 0 {
        return Ok(None);
    }
    if line.len() > limit {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "a line longer than the link takes"));
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    String::from_utf8(line).map(Some).map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// Serve `node` over the link until the hub closes it. Calls still running then go on for
/// `LEASE`; if no other link has come up by then, they are withdrawn.
pub async fn serve<R, W>(node: Arc<Node>, read: R, write: W) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    serve_with_lease(node, read, write, LEASE).await
}

/// `serve`, with calls given `lease` to outlive the link.
pub async fn serve_with_lease<R, W>(node: Arc<Node>, read: R, mut write: W, lease: Duration) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (events, mut outgoing) = mpsc::unbounded_channel::<FromNode>();
    let _ = events.send(FromNode::Hello { report: node.report() });
    // What ended while no link was up, or before the hub acknowledged it.
    for result in node.unacknowledged() {
        let _ = events.send(result);
    }
    // Numbered and made current under one lock: two links starting at once can never leave the
    // older one current with the newer number, which would send everything into the old link
    // and let its end take the newer one away.
    let generation = {
        let mut current = node.current.lock().unwrap();
        let generation = node.links.fetch_add(1, Ordering::SeqCst) + 1;
        *current = Some(events.clone());
        generation
    };
    // One writer, so two calls' messages never interleave within a line.
    let writing = tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            // Never longer than the other end takes, which would drop the link.
            let Some(line) = crate::frame::line(message) else { continue };
            if write.write_all(&line).await.is_err() {
                break;
            }
        }
    });
    // Whatever way serving ends (the link closed, or this future dropped by whoever awaited it),
    // the link stops being current, its writer stops, and the calls' lease starts.
    let _end = LinkEnd { node: node.clone(), generation, writing, lease };
    let mut reader = BufReader::new(read);
    loop {
        let line = match read_line(&mut reader, MAX_LINE).await {
            Ok(Some(line)) => line,
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        };
        // A line this node does not understand is a newer hub's; the rest still is.
        let Ok(message) = serde_json::from_str::<ToNode>(&line) else { continue };
        match message {
            ToNode::Call(call) => {
                // A call's messages go to whichever link is up when they are said.
                let (relay, mut said) = mpsc::unbounded_channel::<FromNode>();
                let to_link = node.clone();
                tokio::spawn(async move {
                    while let Some(event) = said.recv().await {
                        if let Some(link) = to_link.current.lock().unwrap().as_ref() {
                            let _ = link.send(event);
                        }
                    }
                });
                let node = node.clone();
                tokio::spawn(async move { node.call(call, relay).await });
            }
            ToNode::Cancel { id } => node.cancel(&id),
            ToNode::Ack { id } => node.ack(&id),
            // A pong is about this link, so it goes back on this one.
            ToNode::Ping => {
                let _ = events.send(FromNode::Pong);
            }
            ToNode::Hub { epoch, direct, proof } => node.hub_said(epoch, direct, proof),
            // Answers go to whichever link is up when they are ready, as a call's messages do:
            // the hub keeps the question on its register, so a link that replaced this one
            // (relay to direct) still finds who asked.
            ToNode::Update { id, version } => {
                let node = node.clone();
                tokio::spawn(async move {
                    let (ok, message) = match node.update(version).await {
                        Ok(message) => (true, message),
                        Err(message) => (false, message),
                    };
                    tell(&node, FromNode::Updated { id, ok, message });
                });
            }
            ToNode::AcpOpen { id, agent, cwd, task, fabric_server_name, fabric_transport } => {
                let request = crate::AcpOpenRequest {
                    session_id: id.clone(),
                    agent,
                    cwd,
                    task,
                    fabric_server_name,
                    fabric_transport,
                };
                tokio::spawn(carry_acp(node.clone(), request));
            }
            ToNode::AcpSend { id, line } => {
                if let Some(crate::ActiveAcp::Running { tx_lines, .. }) = node.acp_sessions.lock().unwrap().get(&id) {
                    let _ = tx_lines.send(line);
                }
            }
            ToNode::AcpClose { id } => {
                if let Some(session) = node.acp_sessions.lock().unwrap().get(&id) {
                    session.stop().cancel();
                }
            }
            ToNode::FabricResponse { session_id, req_id, result, error } => {
                if let Some(crate::ActiveAcp::Running { tx_fabric, .. }) =
                    node.acp_sessions.lock().unwrap().get(&session_id)
                {
                    let _ = tx_fabric.send((req_id, result, error));
                }
            }
            ToNode::ReadPlaceContext { id, folder } => {
                // Reading files may take a moment; the link goes on meanwhile.
                let node = node.clone();
                tokio::task::spawn_blocking(move || {
                    let context = node.place_context(&folder);
                    tell(&node, FromNode::PlaceContext { id, context });
                });
            }
        }
    }
}

/// The end of one link's serving, done when it is dropped.
struct LinkEnd {
    node: Arc<Node>,
    generation: u64,
    writing: tokio::task::JoinHandle<()>,
    lease: Duration,
}

impl Drop for LinkEnd {
    fn drop(&mut self) {
        {
            let mut current = self.node.current.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.node.links.load(Ordering::SeqCst) == self.generation {
                *current = None;
            }
        }
        self.writing.abort();
        // Calls go on for the lease; withdrawn after it unless another link took this one's
        // place. With no runtime left to wait on, nothing can collect them: withdrawn now.
        let (waiting, generation, lease) = (self.node.clone(), self.generation, self.lease);
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    tokio::time::sleep(lease).await;
                    if waiting.links.load(Ordering::SeqCst) == generation {
                        waiting.cancel_all();
                    }
                });
            }
            Err(_) => {
                if waiting.links.load(Ordering::SeqCst) == generation {
                    waiting.cancel_all();
                }
            }
        }
    }
}

/// Numbers each opening of an ACP session, so a session opened again under the same id is told
/// from the one it replaces.
static ACP_OPENINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Take session `id` off the node's list when the entry is still this opening's (`serial`); a
/// later opening under the same id keeps its own. True when it was this opening's.
fn forget_acp(node: &Node, id: &str, serial: u64) -> bool {
    let mut sessions = node.acp_sessions.lock().unwrap();
    if sessions.get(id).is_some_and(|session| session.serial() == serial) {
        sessions.remove(id);
        return true;
    }
    false
}

/// Say `event` on whichever link is up.
fn tell(node: &Node, event: FromNode) {
    if let Some(link) = node.current.lock().unwrap().as_ref() {
        let _ = link.send(event);
    }
}

/// Start an ACP session's harness on this device and carry it until it ends or is closed: its
/// lines and its Fabric requests go to the hub on whichever link is up.
async fn carry_acp(node: Arc<Node>, request: crate::AcpOpenRequest) {
    let id = request.session_id.clone();
    let Some(host) = node.harness_host() else {
        let reason = format!("{} hosts no coding harnesses", node.name());
        return tell(&node, FromNode::AcpOpenFailed { id, reason });
    };
    // Known before its harness starts: a close that comes while it starts stops it.
    let stop = tokio_util::sync::CancellationToken::new();
    let serial = ACP_OPENINGS.fetch_add(1, Ordering::SeqCst) + 1;
    let replaced =
        node.acp_sessions.lock().unwrap().insert(id.clone(), crate::ActiveAcp::Opening { serial, stop: stop.clone() });
    // The hub opened this id again: the harness of the earlier opening is stopped, never left
    // running unreachable beside the new one.
    if let Some(replaced) = replaced {
        replaced.stop().cancel();
    }
    // Said only when the entry was still this opening's: one replaced by a later opening of
    // the same id ends quietly, so the hub does not take the new session for closed.
    let closed = |node: &Node| {
        if forget_acp(node, &id, serial) {
            tell(
                node,
                FromNode::AcpClosed {
                    id: id.clone(),
                    reason: Some("the session was closed".into()),
                    stderr_tail: None,
                },
            );
        }
    };
    let opened = tokio::select! {
        biased;
        _ = stop.cancelled() => None,
        opened = crate::harness::host_session(&host, request) => Some(opened),
    };
    let mut session = match opened {
        None => return closed(&node),
        Some(Err(reason)) => {
            if forget_acp(&node, &id, serial) {
                tell(&node, FromNode::AcpOpenFailed { id, reason });
            }
            return;
        }
        Some(Ok(session)) => session,
    };
    {
        let mut sessions = node.acp_sessions.lock().unwrap();
        if stop.is_cancelled() || sessions.get(&id).is_none_or(|session| session.serial() != serial) {
            drop(sessions);
            // Closed as it started: the harness it started is stopped at once.
            drop(session);
            return closed(&node);
        }
        sessions.insert(
            id.clone(),
            crate::ActiveAcp::Running {
                serial,
                tx_lines: session.tx_lines.clone(),
                tx_fabric: session.tx_fabric.clone(),
                stop: stop.clone(),
            },
        );
    }
    tell(&node, FromNode::AcpOpened { id: id.clone(), mcp_server: session.mcp_server.clone() });
    loop {
        tokio::select! {
            line = session.rx_lines.recv() => match line {
                Some(crate::AcpIncoming::Line(line)) => {
                    let said = FromNode::AcpRecv { id: id.clone(), line };
                    if !crate::frame::fits(&said) {
                        // Left out, it would be an answer the hub waits for without end: the
                        // session ends, saying why.
                        if forget_acp(&node, &id, serial) {
                            let reason = Some("the harness sent a message longer than a link carries".into());
                            tell(&node, FromNode::AcpClosed { id: id.clone(), reason, stderr_tail: None });
                        }
                        break;
                    }
                    tell(&node, said)
                }
                Some(crate::AcpIncoming::Closed { reason, stderr_tail }) => {
                    if forget_acp(&node, &id, serial) {
                        tell(&node, FromNode::AcpClosed { id: id.clone(), reason, stderr_tail });
                    }
                    break;
                }
                None => {
                    if forget_acp(&node, &id, serial) {
                        let reason = Some("the harness ended".into());
                        tell(&node, FromNode::AcpClosed { id: id.clone(), reason, stderr_tail: None });
                    }
                    break;
                }
            },
            Some(request) = session.rx_fabric.recv() => tell(&node, FromNode::FabricRequest {
                session_id: id.clone(),
                req_id: request.req_id,
                method: request.method,
                params: request.params,
            }),
            _ = stop.cancelled() => {
                closed(&node);
                break;
            }
        }
    }
    forget_acp(&node, &id, serial);
    drop(session);
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use nypi_node_proto::{Call, CallResult, ToolDeclaration};
    use serde_json::{Value, json};

    use super::*;
    use crate::{CallContext, NodeTool};

    struct Wait;

    #[async_trait]
    impl NodeTool for Wait {
        fn declaration(&self) -> ToolDeclaration {
            ToolDeclaration {
                name: "wait".into(),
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
            CallResult::text(format!("done in {}", call.folder))
        }
    }

    #[tokio::test]
    async fn a_node_on_a_link_says_hello_runs_calls_side_by_side_and_lets_go_when_the_hub_does() {
        let mut node = Node::this_computer().named("laptop");
        node.register(Arc::new(Wait));
        let node = Arc::new(node);
        let (hub, device) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(device);
        let serving = tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_millis(100)));
        let (from_node, mut to_node) = tokio::io::split(hub);
        let mut heard = BufReader::new(from_node).lines();
        async fn say(to_node: &mut (impl AsyncWrite + Unpin), message: ToNode) {
            to_node.write_all(format!("{}\n", serde_json::to_string(&message).unwrap()).as_bytes()).await.unwrap();
        }
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            serde_json::from_str::<FromNode>(&heard.next_line().await.unwrap().unwrap()).unwrap()
        }

        let FromNode::Hello { report } = next(&mut heard).await else { panic!("a node says who it is first") };
        assert_eq!((report.identity.name.as_str(), report.tools[0].name.as_str()), ("laptop", "wait"));

        // A call that waits does not hold up the next one.
        let call = |id: &str, arguments: Value| {
            ToNode::Call(Call { id: id.into(), task: None, tool: "wait".into(), arguments, folder: "/site".into() })
        };
        say(&mut to_node, call("c-1", json!({ "forever": true }))).await;
        assert_eq!(next(&mut heard).await, FromNode::Started { id: "c-1".into() });
        say(&mut to_node, ToNode::Ping).await;
        assert_eq!(next(&mut heard).await, FromNode::Pong);
        say(&mut to_node, call("c-2", json!({}))).await;
        assert_eq!(next(&mut heard).await, FromNode::Started { id: "c-2".into() });
        let finished = FromNode::Finished { id: "c-2".into(), result: CallResult::text("done in /site") };
        assert_eq!(next(&mut heard).await, finished);
        to_node.write_all(b"{\"type\":\"something new\"}\n").await.unwrap();

        say(&mut to_node, ToNode::Cancel { id: "c-1".into() }).await;
        let withdrawn = FromNode::Finished { id: "c-1".into(), result: CallResult::error("withdrawn") };
        assert_eq!(next(&mut heard).await, withdrawn);

        // The hub goes away with a call under way: after the lease the call is withdrawn, and
        // the node is free.
        say(&mut to_node, call("c-3", json!({ "forever": true }))).await;
        assert_eq!(next(&mut heard).await, FromNode::Started { id: "c-3".into() });
        drop(to_node);
        drop(heard);
        serving.await.unwrap().unwrap();
        for _ in 0..100 {
            if node.report().running.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(node.report().running.is_empty());
    }

    /// The link drops while a call runs: the call goes on, and its result is handed over on the
    /// next link, until the hub acknowledges it. Asked again under the same id, the node answers
    /// with that result rather than running the call twice.
    #[tokio::test]
    async fn a_call_outlives_a_dropped_link_and_its_result_is_handed_over_on_the_next() {
        struct Slow;
        #[async_trait]
        impl NodeTool for Slow {
            fn declaration(&self) -> ToolDeclaration {
                ToolDeclaration {
                    name: "build".into(),
                    description: String::new(),
                    parameters: json!({}),
                    sequential: false,
                }
            }
            async fn run(&self, _arguments: Value, _call: CallContext) -> CallResult {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                CallResult::text("built")
            }
        }
        let mut node = Node::this_computer().named("laptop");
        node.register(Arc::new(Slow));
        let node = Arc::new(node);
        async fn link(
            node: &Arc<Node>,
        ) -> (
            tokio::io::WriteHalf<tokio::io::DuplexStream>,
            tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        ) {
            let (hub, device) = tokio::io::duplex(1 << 16);
            let (read, write) = tokio::io::split(device);
            tokio::spawn(serve_with_lease(node.clone(), read, write, std::time::Duration::from_secs(10)));
            let (from_node, to_node) = tokio::io::split(hub);
            (to_node, BufReader::new(from_node).lines())
        }
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            serde_json::from_str::<FromNode>(&heard.next_line().await.unwrap().unwrap()).unwrap()
        }
        async fn say(to_node: &mut (impl AsyncWrite + Unpin), message: ToNode) {
            to_node.write_all(format!("{}\n", serde_json::to_string(&message).unwrap()).as_bytes()).await.unwrap();
        }
        let call = ToNode::Call(Call {
            id: "c-1".into(),
            task: None,
            tool: "build".into(),
            arguments: json!({}),
            folder: "/site".into(),
        });

        let (mut to_node, mut heard) = link(&node).await;
        assert!(matches!(next(&mut heard).await, FromNode::Hello { .. }));
        say(&mut to_node, call.clone()).await;
        assert_eq!(next(&mut heard).await, FromNode::Started { id: "c-1".into() });
        drop(to_node);
        drop(heard);
        // The call ends while no link is up.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let finished = FromNode::Finished { id: "c-1".into(), result: CallResult::text("built") };

        let (mut to_node, mut heard) = link(&node).await;
        assert!(matches!(next(&mut heard).await, FromNode::Hello { .. }));
        assert_eq!(next(&mut heard).await, finished, "handed over on the new link");
        say(&mut to_node, call).await;
        assert_eq!(next(&mut heard).await, finished, "asked again, the answer and not a second run");
        say(&mut to_node, ToNode::Ack { id: "c-1".into() }).await;
        say(&mut to_node, ToNode::Ping).await;
        assert_eq!(next(&mut heard).await, FromNode::Pong);
        assert!(node.unacknowledged().is_empty(), "acknowledged, it is let go");
    }

    /// The device moves to a new link while it answers a question asked on the old one (a relay
    /// link replaced by a direct one): the answer goes out on the new link, where the hub still
    /// waits for it, not into the old one's dead channel.
    #[tokio::test]
    async fn an_answer_to_a_question_asked_on_an_old_link_goes_out_on_the_new_one() {
        let node = Arc::new(Node::this_computer().named("laptop"));
        let release = Arc::new(tokio::sync::Notify::new());
        let gate = release.clone();
        node.on_update(Arc::new(move |version| {
            let gate = gate.clone();
            Box::pin(async move {
                gate.notified().await;
                Ok(format!("{} in place", version.unwrap_or_default()))
            })
        }));
        let link = |node: &Arc<Node>| {
            let (hub, device) = tokio::io::duplex(1 << 16);
            let (read, write) = tokio::io::split(device);
            tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_secs(10)));
            let (from_node, to_node) = tokio::io::split(hub);
            (to_node, BufReader::new(from_node).lines())
        };
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            let line = tokio::time::timeout(Duration::from_secs(5), heard.next_line()).await.unwrap();
            serde_json::from_str::<FromNode>(&line.unwrap().unwrap()).unwrap()
        }
        let say = |message: ToNode| format!("{}\n", serde_json::to_string(&message).unwrap());

        let (mut old_to, mut old_heard) = link(&node);
        assert!(matches!(next(&mut old_heard).await, FromNode::Hello { .. }));
        let update = ToNode::Update { id: "u-1".into(), version: Some("v0.9.0".into()) };
        old_to.write_all(say(update).as_bytes()).await.unwrap();
        // The old link is still open, only no longer the one in use.
        let (_new_to, mut new_heard) = link(&node);
        assert!(matches!(next(&mut new_heard).await, FromNode::Hello { .. }));
        release.notify_one();
        let answer = FromNode::Updated { id: "u-1".into(), ok: true, message: "v0.9.0 in place".into() };
        assert_eq!(next(&mut new_heard).await, answer, "the answer goes out on the new link");
        old_to.write_all(say(ToNode::Ping).as_bytes()).await.unwrap();
        assert_eq!(next(&mut old_heard).await, FromNode::Pong, "and not on the old one, which only pongs");
    }

    /// A harness played in memory: it answers each line with `echo: <line>`, and says when it was
    /// stopped.
    struct EchoHost {
        killed: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl crate::HarnessHost for EchoHost {
        fn declarations(&self) -> Vec<nypi_node_proto::HarnessDeclaration> {
            vec![nypi_node_proto::HarnessDeclaration {
                name: "echo".into(),
                protocol: "acp".into(),
                available: true,
                mcp_transport: Some(nypi_node_proto::FabricTransport::Http),
            }]
        }

        async fn spawn(&self, agent: &str, cwd: &str, _task: Option<&str>) -> Result<crate::HarnessProcess, String> {
            if agent != "echo" {
                return Err(format!("no harness named {agent} here"));
            }
            let (ours, theirs) = tokio::io::duplex(1 << 16);
            let (their_read, mut their_write) = tokio::io::split(theirs);
            let cwd = cwd.to_string();
            tokio::spawn(async move {
                let mut lines = BufReader::new(their_read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let _ = their_write.write_all(format!("echo: {line} in {cwd}\n").as_bytes()).await;
                }
            });
            let (reader, writer) = tokio::io::split(ours);
            let killed = self.killed.clone();
            Ok(crate::HarnessProcess {
                reader: Box::new(reader),
                writer: Box::new(writer),
                stderr: None,
                killer: Some(Box::new(move || {
                    killed.fetch_add(1, Ordering::SeqCst);
                })),
            })
        }
    }

    #[tokio::test]
    async fn a_link_carries_an_acp_session_and_its_fabric_requests_and_stops_the_harness() {
        let killed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let node = Node::this_computer().named("vps").with_harnesses(Arc::new(EchoHost { killed: killed.clone() }));
        let node = Arc::new(node);
        let (hub, device) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(device);
        tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_millis(100)));
        let (from_node, mut to_node) = tokio::io::split(hub);
        let mut heard = BufReader::new(from_node).lines();
        async fn say(to_node: &mut (impl AsyncWrite + Unpin), message: ToNode) {
            to_node.write_all(format!("{}\n", serde_json::to_string(&message).unwrap()).as_bytes()).await.unwrap();
        }
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            serde_json::from_str::<FromNode>(&heard.next_line().await.unwrap().unwrap()).unwrap()
        }
        let FromNode::Hello { report } = next(&mut heard).await else { panic!("hello first") };
        assert_eq!(report.harnesses[0].name, "echo", "the node says what it hosts");

        let open = |id: &str, agent: &str| ToNode::AcpOpen {
            id: id.into(),
            agent: agent.into(),
            cwd: "/srv/app".into(),
            task: None,
            fabric_server_name: Some("nypi_0a1b2c3d".into()),
            fabric_transport: Some(nypi_node_proto::FabricTransport::Http),
        };
        say(&mut to_node, open("a-0", "missing")).await;
        assert!(
            matches!(next(&mut heard).await, FromNode::AcpOpenFailed { reason, .. } if reason.contains("no harness named missing"))
        );
        say(&mut to_node, open("a-1", "echo")).await;
        let FromNode::AcpOpened { id, mcp_server: Some(server) } = next(&mut heard).await else { panic!("opened") };
        let server = server.to_value();
        assert_eq!((id.as_str(), server["name"].as_str()), ("a-1", Some("nypi_0a1b2c3d")));
        say(&mut to_node, ToNode::AcpSend { id: "a-1".into(), line: "{\"jsonrpc\":\"2.0\"}".into() }).await;
        assert_eq!(
            next(&mut heard).await,
            FromNode::AcpRecv { id: "a-1".into(), line: "echo: {\"jsonrpc\":\"2.0\"} in /srv/app".into() }
        );

        // The harness calls the endpoint on the device's loopback; the request reaches the hub,
        // and the hub's answer reaches the harness.
        let url = server["url"].as_str().unwrap().to_string();
        let bearer = server["headers"][0]["value"].as_str().unwrap().to_string();
        let calling = tokio::spawn(async move {
            let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let body = r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#;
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
        let FromNode::FabricRequest { session_id, req_id, method, .. } = next(&mut heard).await else {
            panic!("a request")
        };
        assert_eq!((session_id.as_str(), method.as_str()), ("a-1", "tools/list"));
        let tools = json!({ "tools": [{ "name": "nypi_read" }] });
        say(&mut to_node, ToNode::FabricResponse { session_id, req_id, result: Some(tools), error: None }).await;
        assert!(calling.await.unwrap().contains("nypi_read"));

        say(&mut to_node, ToNode::AcpClose { id: "a-1".into() }).await;
        assert!(matches!(next(&mut heard).await, FromNode::AcpClosed { id, .. } if id == "a-1"));
        for _ in 0..100 {
            if killed.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(killed.load(Ordering::SeqCst), 1, "closed, the harness was stopped");

        // A session whose hub went away is stopped once the lease runs out.
        say(&mut to_node, open("a-2", "echo")).await;
        assert!(matches!(next(&mut heard).await, FromNode::AcpOpened { .. }));
        drop(to_node);
        drop(heard);
        for _ in 0..200 {
            if killed.load(Ordering::SeqCst) == 2 && node.acp_sessions.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(killed.load(Ordering::SeqCst), 2);
        assert!(node.acp_sessions.lock().unwrap().is_empty());
    }

    /// The hub opens a session id that is already open: the earlier harness is stopped, the new
    /// one carries the id, and the earlier one's end says nothing that would close the new one.
    #[tokio::test]
    async fn a_session_opened_again_under_its_id_stops_the_earlier_harness() {
        let killed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let node = Node::this_computer().named("vps").with_harnesses(Arc::new(EchoHost { killed: killed.clone() }));
        let node = Arc::new(node);
        let (hub, device) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(device);
        tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_secs(10)));
        let (from_node, mut to_node) = tokio::io::split(hub);
        let mut heard = BufReader::new(from_node).lines();
        let say = |message: ToNode| format!("{}\n", serde_json::to_string(&message).unwrap());
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            let line = tokio::time::timeout(Duration::from_secs(5), heard.next_line()).await.unwrap();
            serde_json::from_str::<FromNode>(&line.unwrap().unwrap()).unwrap()
        }
        assert!(matches!(next(&mut heard).await, FromNode::Hello { .. }));
        let open = || ToNode::AcpOpen {
            id: "a-1".into(),
            agent: "echo".into(),
            cwd: "/srv/app".into(),
            task: None,
            fabric_server_name: None,
            fabric_transport: None,
        };
        to_node.write_all(say(open()).as_bytes()).await.unwrap();
        assert!(matches!(next(&mut heard).await, FromNode::AcpOpened { .. }));
        to_node.write_all(say(open()).as_bytes()).await.unwrap();
        assert!(matches!(next(&mut heard).await, FromNode::AcpOpened { .. }), "no close of the earlier one");
        for _ in 0..100 {
            if killed.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(killed.load(Ordering::SeqCst), 1, "the earlier harness was stopped");
        // The id still reaches the new harness.
        to_node.write_all(say(ToNode::AcpSend { id: "a-1".into(), line: "hi".into() }).as_bytes()).await.unwrap();
        assert_eq!(next(&mut heard).await, FromNode::AcpRecv { id: "a-1".into(), line: "echo: hi in /srv/app".into() });
        assert_eq!(node.acp_sessions.lock().unwrap().len(), 1);
    }

    /// Links that start at the same moment leave the newest one current, whatever order their
    /// steps interleave in; and a link whose serving is dropped (not ended) is no longer current.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_newest_link_is_current_and_a_dropped_serve_lets_go() {
        let node = Arc::new(Node::this_computer().named("laptop"));
        let mut kept = Vec::new();
        let mut serving = Vec::new();
        for _ in 0..16 {
            let (hub, device) = tokio::io::duplex(1 << 16);
            let (read, write) = tokio::io::split(device);
            serving.push(tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_secs(10))));
            kept.push(hub);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        // The current link is the one with the last number: a pong-less `tell` reaches only it.
        tell(&node, FromNode::Pong);
        let mut reached = 0;
        for hub in &mut kept {
            let mut lines = BufReader::new(hub).lines();
            while let Ok(Ok(Some(line))) = tokio::time::timeout(Duration::from_millis(50), lines.next_line()).await {
                if line.contains("pong") {
                    reached += 1;
                }
            }
        }
        assert_eq!(reached, 1, "exactly one link is current");
        for task in serving {
            task.abort();
            let _ = task.await;
        }
        assert!(node.current.lock().unwrap().is_none(), "a dropped serve is no longer current");
    }

    /// A harness that takes a while to start: its process exists before it is handed back.
    struct SlowHost {
        killed: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl crate::HarnessHost for SlowHost {
        fn declarations(&self) -> Vec<nypi_node_proto::HarnessDeclaration> {
            Vec::new()
        }

        async fn spawn(&self, _agent: &str, _cwd: &str, _task: Option<&str>) -> Result<crate::HarnessProcess, String> {
            let (ours, _theirs) = tokio::io::duplex(1 << 10);
            let (reader, writer) = tokio::io::split(ours);
            let killed = self.killed.clone();
            let process = crate::HarnessProcess {
                reader: Box::new(reader),
                writer: Box::new(writer),
                stderr: None,
                killer: Some(Box::new(move || {
                    killed.fetch_add(1, Ordering::SeqCst);
                })),
            };
            tokio::time::sleep(Duration::from_millis(300)).await;
            Ok(process)
        }
    }

    /// A close that comes while the harness is still starting stops it: nothing is left running.
    #[tokio::test]
    async fn a_session_closed_while_it_starts_leaves_nothing_running() {
        let killed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let node =
            Arc::new(Node::this_computer().named("vps").with_harnesses(Arc::new(SlowHost { killed: killed.clone() })));
        let (hub, device) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(device);
        tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_secs(10)));
        let (from_node, mut to_node) = tokio::io::split(hub);
        let mut heard = BufReader::new(from_node).lines();
        let say = |message: ToNode| format!("{}\n", serde_json::to_string(&message).unwrap());
        assert!(heard.next_line().await.unwrap().unwrap().contains("hello"));
        let open = ToNode::AcpOpen {
            id: "a-1".into(),
            agent: "slow".into(),
            cwd: "/srv/app".into(),
            task: None,
            fabric_server_name: None,
            fabric_transport: None,
        };
        to_node.write_all(say(open).as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(node.acp_sessions.lock().unwrap().contains_key("a-1"), "known while it starts");
        to_node.write_all(say(ToNode::AcpClose { id: "a-1".into() }).as_bytes()).await.unwrap();
        let closed: FromNode = serde_json::from_str(&heard.next_line().await.unwrap().unwrap()).unwrap();
        assert!(matches!(closed, FromNode::AcpClosed { id, .. } if id == "a-1"), "the hub is told it is closed");
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(killed.load(Ordering::SeqCst), 1, "the harness it started was stopped");
        assert!(node.acp_sessions.lock().unwrap().is_empty());
    }
}
