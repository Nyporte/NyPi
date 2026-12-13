//! ACP sessions over a node's link: a harness played in memory, a session that runs and ends,
//! one that carries on when its device moves, one whose device goes away for good while it
//! starts, and a word of a session the hub does not know.

use super::*;

/// A harness played in memory: it answers each line with `echo: <line>`.
struct EchoHost;

#[async_trait]
impl nypi_node::HarnessHost for EchoHost {
    fn declarations(&self) -> Vec<nypi_node::proto::HarnessDeclaration> {
        vec![nypi_node::proto::HarnessDeclaration {
            profile: None,
            name: "agy".into(),
            protocol: "acp".into(),
            available: true,
            mcp_transport: Some(nypi_node::proto::FabricTransport::Http),
        }]
    }

    async fn spawn(&self, _agent: &str, _cwd: &str, _task: Option<&str>) -> Result<nypi_node::HarnessProcess, String> {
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
        Ok(nypi_node::HarnessProcess { reader: Box::new(reader), writer: Box::new(writer), stderr: None, killer: None })
    }
}

/// A harness that never says it started.
struct SilentHost;

#[async_trait]
impl nypi_node::HarnessHost for SilentHost {
    fn declarations(&self) -> Vec<nypi_node::proto::HarnessDeclaration> {
        EchoHost.declarations()
    }

    async fn spawn(&self, _agent: &str, _cwd: &str, _task: Option<&str>) -> Result<nypi_node::HarnessProcess, String> {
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
    let mut session = nypi_core::place::DeviceLookup::node(&*nodes, "vps").unwrap().open_acp(request).await.unwrap();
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

/// Decision D132: an open given up while the harness starts (its caller dropped) takes the
/// session off the register and closes the harness on the device, instead of leaving both.
#[tokio::test]
async fn an_open_dropped_while_the_harness_starts_is_let_go() {
    use nypi_core::place::DeviceLookup;
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let socket = home.path().join("n.sock");
    let nodes = Nodes::open_with(&paths, Duration::from_millis(300));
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
        session_id: "a-3".into(),
        agent: "agy".into(),
        cwd: "/srv/app".into(),
        task: None,
        fabric_server_name: None,
        fabric_transport: None,
    };
    let opening = tokio::spawn(async move { link.open_acp(request).await.map(|_| ()) });
    until("the session is registered", || nodes.acp.lock().unwrap().contains_key("a-3")).await;
    opening.abort();
    let _ = opening.await;
    assert!(!nodes.acp.lock().unwrap().contains_key("a-3"), "the session is let go with its open");
    device.shutdown_background();
}

/// The remote program accepts one prompt, asks permission while its link is away, and finishes
/// on the original session. The mock host can only start once.
#[tokio::test]
async fn a_dispatched_prompt_survives_disconnect_without_a_second_dispatch() {
    struct Once(std::sync::Mutex<Option<nypi_node::HarnessProcess>>);
    #[async_trait]
    impl nypi_node::HarnessHost for Once {
        fn declarations(&self) -> Vec<nypi_node::proto::HarnessDeclaration> {
            EchoHost.declarations()
        }
        async fn spawn(&self, _: &str, _: &str, _: Option<&str>) -> Result<nypi_node::HarnessProcess, String> {
            self.0.lock().unwrap().take().ok_or_else(|| "second process".into())
        }
    }
    let (device_pipe, program) = tokio::io::duplex(65536);
    let (reader, writer) = tokio::io::split(device_pipe);
    let host = Once(std::sync::Mutex::new(Some(nypi_node::HarnessProcess {
        reader: Box::new(reader),
        writer: Box::new(writer),
        stderr: None,
        killer: None,
    })));
    let home = tempfile::tempdir().unwrap();
    let nodes = Nodes::open_with(&Paths { home: home.path().into() }, Duration::from_secs(5));
    let node = Arc::new(Node::this_computer().named("vps").with_harnesses(Arc::new(host)));
    let connect = || {
        let (hub, device) = tokio::io::duplex(65536);
        let (read, write) = tokio::io::split(device);
        tokio::spawn(nypi_node::link::serve(node.clone(), read, write));
        let (read, write) = tokio::io::split(hub);
        let nodes = nodes.clone();
        tokio::spawn(async move {
            nodes.link_until(read, write, Some("vps"), Some("same-device"), CancellationToken::new()).await
        })
    };
    let first = connect();
    until("first link", || nodes.get("vps").is_some()).await;
    let mut session = nodes
        .open_acp_on(
            "vps",
            Some("same-device"),
            nypi_node::AcpOpenRequest {
                session_id: "s".into(),
                agent: "agy".into(),
                cwd: "/tmp".into(),
                task: None,
                fabric_server_name: None,
                fabric_transport: None,
            },
        )
        .await
        .unwrap();
    let (read, mut write) = tokio::io::split(program);
    let mut read = BufReader::new(read);
    let prompt = r#"{"id":1,"method":"session/prompt"}"#;
    session.tx_lines.send(prompt.into()).unwrap();
    assert_eq!(nypi_node::lines::read_line(&mut read, 65536).await.unwrap().as_deref(), Some(prompt));
    first.abort();
    let _ = first.await;
    until("disconnected", || nodes.get("vps").is_none()).await;
    let question = r#"{"id":2,"method":"session/request_permission"}"#;
    write.write_all(format!("{question}\n").as_bytes()).await.unwrap();
    let second = connect();
    let line = tokio::time::timeout(Duration::from_secs(3), session.rx_lines.recv()).await.unwrap();
    assert_eq!(line, Some(nypi_node::AcpIncoming::Line(question.into())));
    let denial = r#"{"id":2,"result":{"outcome":"cancelled"}}"#;
    session.tx_lines.send(denial.into()).unwrap();
    assert_eq!(nypi_node::lines::read_line(&mut read, 65536).await.unwrap().as_deref(), Some(denial));
    second.abort();
    let _ = second.await;
    until("disconnected again", || nodes.get("vps").is_none()).await;
    let reply = r#"{"id":1,"result":{"stopReason":"end_turn"}}"#;
    write.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
    let third = connect();
    let line = tokio::time::timeout(Duration::from_secs(3), session.rx_lines.recv()).await.unwrap();
    assert_eq!(line, Some(nypi_node::AcpIncoming::Line(reply.into())));
    third.abort();
}

/// A writer that works until it is told to fail, as a socket whose peer vanished does.
struct Breakable<W> {
    inner: W,
    broken: Arc<std::sync::atomic::AtomicBool>,
}

impl<W: AsyncWrite + Unpin> AsyncWrite for Breakable<W> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if self.broken.load(std::sync::atomic::Ordering::SeqCst) {
            return std::task::Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()));
        }
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A link whose writer fails ends at once (its writer's end cancels `gone`) and leaves the
/// register, though the device's side stays open and says nothing: it does not take frames into
/// a queue nobody writes out until `SILENT_LIMIT` runs out.
#[tokio::test]
async fn a_link_whose_writer_fails_ends_at_once() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let nodes = Nodes::open_with(&paths, Duration::from_secs(5));
    let (hub_side, device_side) = tokio::io::duplex(1 << 16);
    let (hub_read, hub_write) = tokio::io::split(hub_side);
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = Breakable { inner: hub_write, broken: broken.clone() };
    let linking = tokio::spawn({
        let nodes = nodes.clone();
        async move { nodes.link_as(hub_read, writer, Some("vps")).await }
    });
    let (_device_read, mut device_write) = tokio::io::split(device_side);
    say(&mut device_write, FromNode::Hello { report: Node::this_computer().named("vps").report() }).await;
    until("the link is registered", || nodes.get("vps").is_some()).await;
    let link = nodes.get("vps").unwrap();
    assert!(!link.gone.is_cancelled());

    broken.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = link.to_node.send(ToNode::Ping);
    tokio::time::timeout(Duration::from_secs(5), link.gone.cancelled()).await.expect("the failed write ended the link");
    tokio::time::timeout(Duration::from_secs(5), linking).await.expect("the link's loop ended").unwrap();
    assert!(nodes.get("vps").is_none(), "taken off the register");
    assert!(!read_register(&paths)["vps"].connected);
    drop(device_write);
}

/// A link that dies under an ACP session (its writer fails) is passed over, not handed a line it
/// cannot carry: the line waits for the device's next link and goes out there under the number
/// that link's resume expects, so the session is not closed for a miscount (`sent` is advanced
/// only for a line a live link took).
#[tokio::test]
async fn a_line_said_while_the_link_died_goes_out_on_the_next_without_ending_the_session() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let nodes = Nodes::open_with(&paths, Duration::from_secs(5));
    let node = Arc::new(Node::this_computer().named("vps").with_harnesses(Arc::new(EchoHost)));
    let link = |nodes: &Arc<Nodes>, node: &Arc<Node>| {
        let (hub_side, device_side) = tokio::io::duplex(1 << 20);
        let (hub_read, hub_write) = tokio::io::split(hub_side);
        let (device_read, device_write) = tokio::io::split(device_side);
        let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = Breakable { inner: hub_write, broken: broken.clone() };
        let nodes = nodes.clone();
        tokio::spawn(async move { nodes.link_as(hub_read, writer, Some("vps")).await });
        tokio::spawn(nypi_node::link::serve_with_lease(
            node.clone(),
            device_read,
            device_write,
            Duration::from_secs(60),
        ));
        broken
    };
    let first_broken = link(&nodes, &node);
    until("the first link", || nodes.get("vps").is_some()).await;
    let first = nodes.get("vps").unwrap();
    let request = nypi_node::AcpOpenRequest {
        session_id: "a-9".into(),
        agent: "agy".into(),
        cwd: "/srv/app".into(),
        task: None,
        fabric_server_name: None,
        fabric_transport: None,
    };
    let mut session = nypi_core::place::DeviceLookup::node(&*nodes, "vps").unwrap().open_acp(request).await.unwrap();
    session.tx_lines.send("before".into()).unwrap();
    assert_eq!(session.rx_lines.recv().await, Some(nypi_node::AcpIncoming::Line("echo: before".into())));

    // The first link's writer fails: the link ends, and no link is up.
    first_broken.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = first.to_node.send(ToNode::Ping);
    until("the dead link left the register", || nodes.get("vps").is_none()).await;
    assert!(first.gone.is_cancelled());
    session.tx_lines.send("during".into()).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(nodes.acp.lock().unwrap()["a-9"].sent, 1, "a line no link took is not counted");

    link(&nodes, &node);
    let next = tokio::time::timeout(Duration::from_secs(5), session.rx_lines.recv()).await.unwrap();
    assert_eq!(next, Some(nypi_node::AcpIncoming::Line("echo: during".into())), "carried by the next link");
    assert_eq!(nodes.acp.lock().unwrap()["a-9"].sent, 2);
    session.tx_lines.send("after".into()).unwrap();
    let next = tokio::time::timeout(Duration::from_secs(5), session.rx_lines.recv()).await.unwrap();
    assert_eq!(next, Some(nypi_node::AcpIncoming::Line("echo: after".into())), "the session went on");
}

/// A Fabric call in flight when the device's link drops is answered within seconds that its
/// outcome is unknown (never after `FABRIC_CALL_TIMEOUT`), and the hub's late answer, carried
/// over the device's next link, is dropped harmlessly: the session goes on and its next call
/// is answered.
#[tokio::test]
async fn a_fabric_call_in_flight_when_the_link_drops_ends_within_seconds() {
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
        let hub = tokio::spawn(async move { nodes.link_as(hub_read, hub_write, Some("vps")).await });
        tokio::spawn(nypi_node::link::serve_with_lease(
            node.clone(),
            device_read,
            device_write,
            Duration::from_secs(60),
        ));
        hub
    };
    let first = link(&nodes, &node);
    until("the first link", || nodes.get("vps").is_some()).await;
    let request = nypi_node::AcpOpenRequest {
        session_id: "a-7".into(),
        agent: "agy".into(),
        cwd: "/srv/app".into(),
        task: None,
        fabric_server_name: Some("nypi_0a1b2c3d".into()),
        fabric_transport: Some(nypi_node::proto::FabricTransport::Http),
    };
    let mut session = nypi_core::place::DeviceLookup::node(&*nodes, "vps").unwrap().open_acp(request).await.unwrap();
    let server = session.mcp_server.as_ref().unwrap().to_value();
    let call = move |id: u32| {
        let url = server["url"].as_str().unwrap().to_string();
        let bearer = server["headers"][0]["value"].as_str().unwrap().to_string();
        tokio::spawn(async move {
            let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let body =
                format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"nypi_bash"}}}}"#);
            let head = format!(
                "POST /mcp HTTP/1.1\r\nAuthorization: {bearer}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            answer
        })
    };
    let calling = call(1);
    let asked = tokio::time::timeout(Duration::from_secs(5), session.rx_fabric.recv()).await.unwrap().unwrap();

    // The link drops while the hub works on it.
    let started = tokio::time::Instant::now();
    first.abort();
    let answer = tokio::time::timeout(Duration::from_secs(10), calling).await.expect("well under 30 min").unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(answer.contains("whether the request ran is unknown"), "{answer}");

    // Its late answer goes over the next link and is dropped; the session's next call works.
    link(&nodes, &node);
    session.tx_fabric.send((asked.req_id, Some(json!({ "content": [] })), None)).unwrap();
    let calling = call(2);
    let asked = tokio::time::timeout(Duration::from_secs(5), session.rx_fabric.recv()).await.unwrap().unwrap();
    session
        .tx_fabric
        .send((asked.req_id, Some(json!({ "content": [{ "type": "text", "text": "ran" }] })), None))
        .unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(5), calling).await.unwrap().unwrap();
    assert!(answer.contains("\"ran\""), "{answer}");
    assert!(session.rx_lines.try_recv().is_err(), "nothing closed the session");
}

/// P1-10, the cutover race itself: the register still holds a link whose writer is gone (its
/// channel closed, `gone` not yet cancelled). A line said then is refused by that link without
/// being counted (`sent` stays), the dead link is marked gone, and the device's next link gets
/// the session's `AcpResume { sent: N }` and then that line as `AcpSend { sequence: N + 1 }`:
/// the session is never closed.
#[tokio::test]
async fn a_line_offered_to_a_link_whose_writer_is_gone_waits_for_the_next_under_the_next_number() {
    use tokio::io::AsyncBufReadExt;
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let nodes = Nodes::open_with(&paths, Duration::from_secs(5));
    let node = Arc::new(Node::this_computer().named("vps").with_harnesses(Arc::new(EchoHost)));
    let (hub_side, device_side) = tokio::io::duplex(1 << 20);
    let (hub_read, hub_write) = tokio::io::split(hub_side);
    let (device_read, device_write) = tokio::io::split(device_side);
    tokio::spawn({
        let nodes = nodes.clone();
        async move { nodes.link_as(hub_read, hub_write, Some("vps")).await }
    });
    tokio::spawn(nypi_node::link::serve_with_lease(node, device_read, device_write, Duration::from_secs(60)));
    until("the first link", || nodes.get("vps").is_some()).await;
    let request = nypi_node::AcpOpenRequest {
        session_id: "a-5".into(),
        agent: "agy".into(),
        cwd: "/srv/app".into(),
        task: None,
        fabric_server_name: None,
        fabric_transport: None,
    };
    let mut session = nypi_core::place::DeviceLookup::node(&*nodes, "vps").unwrap().open_acp(request).await.unwrap();
    session.tx_lines.send("one".into()).unwrap();
    assert_eq!(session.rx_lines.recv().await, Some(nypi_node::AcpIncoming::Line("echo: one".into())));
    assert_eq!(nodes.acp.lock().unwrap()["a-5"].sent, 1);

    // The register holds a link whose writer has ended: its channel is closed, and its end has
    // not yet been heard.
    let first = nodes.get("vps").unwrap();
    let (to_node, closed) = tokio::sync::mpsc::unbounded_channel();
    drop(closed);
    let dead = Arc::new(RemoteNode {
        peer_key: first.peer_key.clone(),
        report: std::sync::Mutex::new(first.report.lock().unwrap().clone()),
        to_node,
        waiting: first.waiting.clone(),
        lease: first.lease,
        gone: CancellationToken::new(),
        heard: tokio::sync::watch::Sender::new(tokio::time::Instant::now()),
        paired: first.paired,
        acp: first.acp.clone(),
        nodes: first.nodes.clone(),
    });
    nodes.connected.lock().unwrap().insert("vps".into(), dead.clone());

    session.tx_lines.send("two".into()).unwrap();
    until("the dead link is marked gone", || dead.gone.is_cancelled()).await;
    assert_eq!(nodes.acp.lock().unwrap()["a-5"].sent, 1, "a line the dead link refused is not counted");
    assert!(Arc::ptr_eq(&nodes.get("vps").unwrap(), &dead), "the register still holds it, passed over");

    // The device's next link: its resume names what was sent, and the line follows under the
    // next number.
    let (hub_side, device_side) = tokio::io::duplex(1 << 20);
    let (hub_read, hub_write) = tokio::io::split(hub_side);
    tokio::spawn({
        let nodes = nodes.clone();
        async move { nodes.link_as(hub_read, hub_write, Some("vps")).await }
    });
    let (device_read, mut device_write) = tokio::io::split(device_side);
    say(&mut device_write, FromNode::Hello { report: Node::this_computer().named("vps").report() }).await;
    let mut heard = BufReader::new(device_read).lines();
    let mut frames = Vec::new();
    while frames.len() < 2 {
        let line = tokio::time::timeout(Duration::from_secs(5), heard.next_line()).await.unwrap().unwrap().unwrap();
        match serde_json::from_str::<ToNode>(&line).unwrap() {
            ToNode::Ping => {}
            frame => frames.push(frame),
        }
    }
    assert!(matches!(&frames[0], ToNode::AcpResume { id, sent: 1 } if id == "a-5"), "{frames:?}");
    assert!(
        matches!(&frames[1], ToNode::AcpSend { id, sequence: 2, line } if id == "a-5" && line == "two"),
        "{frames:?}"
    );
    assert_eq!(nodes.acp.lock().unwrap()["a-5"].sent, 2);
    assert!(session.rx_lines.try_recv().is_err(), "nothing closed the session");
    assert!(nodes.acp.lock().unwrap().contains_key("a-5"));
    drop(device_write);
}
