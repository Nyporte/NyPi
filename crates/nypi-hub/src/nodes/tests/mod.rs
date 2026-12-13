//! The register's tests: a node over the socket and over a machine's link, a device come back on
//! a new link, and the helpers the others share (a node with an `echo` tool, a paired `vps` over
//! a pipe, and one played line by line).

use async_trait::async_trait;
use nypi_node::NodeLink;
use nypi_node::proto::{Call, PlaceContext};
use nypi_node::proto::{CallResult, ToolDeclaration};
use nypi_node::{CallContext, Node, NodeTool};
use serde_json::{Value, json};
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

use super::link::PROBE_WAIT;
use super::*;

mod accounts;
mod acp;
mod routing;

struct Echo;

#[async_trait]
impl NodeTool for Echo {
    fn declaration(&self) -> ToolDeclaration {
        ToolDeclaration { name: "echo".into(), description: String::new(), parameters: json!({}), sequential: false }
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
    let call = Call { quiet: false, id: id.into(), task: None, tool: "echo".into(), arguments, folder: "/site".into() };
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

/// Decision D157: every write of the register tells the board of the hub's home, after the
/// register is on disk: the hub's own start, a device coming on its link, and its going away.
#[tokio::test]
async fn the_register_tells_the_board_whenever_it_is_written() {
    use nypi_core::board_link::{CommittedLog, Desk, Report};
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let (_desk, mut reports) = Desk::open(home.path()).unwrap();
    let mut written = async || loop {
        let report = tokio::time::timeout(Duration::from_secs(10), reports.recv()).await.expect("a hint within 10 s");
        match report {
            Some(Report::Committed { log: CommittedLog::Devices, ids }) => {
                return read_register(&paths).len() + ids.len();
            }
            Some(_) => continue,
            None => panic!("the desk closed"),
        }
    };
    let socket = home.path().join("n.sock");
    let nodes = Nodes::open_with(&paths, Duration::from_millis(300));
    assert_eq!(written().await, 0, "the hub's start writes the register");
    let serving = tokio::spawn(nodes.clone().serve(UnixListener::bind(&socket).unwrap()));
    let device = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let at = socket.clone();
    device.spawn(async move {
        let (read, write) = dial(&at).await.unwrap().into_split();
        nypi_node::link::serve(laptop(), read, write).await
    });
    assert_eq!(written().await, 1, "a device on its link is in the register by the hint");
    assert!(read_register(&paths)["laptop"].connected);
    device.shutdown_background();
    loop {
        written().await;
        if !read_register(&paths)["laptop"].connected {
            break;
        }
    }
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

/// Link `device` to the register as the paired machine `vps`, over a pipe, as a machine's
/// link (direct or through the relay) does: each new one takes the earlier one's place.
fn link_vps(nodes: &Arc<Nodes>, device: &Arc<Node>) {
    let (hub_side, device_side) = tokio::io::duplex(1 << 20);
    let (hub_read, hub_write) = tokio::io::split(hub_side);
    let (device_read, device_write) = tokio::io::split(device_side);
    let nodes = nodes.clone();
    tokio::spawn(async move { nodes.link_as(hub_read, hub_write, Some("vps")).await });
    tokio::spawn(nypi_node::link::serve_with_lease(device.clone(), device_read, device_write, Duration::from_secs(60)));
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
    until("the newcomer took the old link's place", || nodes.get("laptop").is_some_and(|now| !Arc::ptr_eq(&now, &old)))
        .await;
    assert!(ended.elapsed() < PROBE_WAIT / 2, "woken by the end, not the clock: {:?}", ended.elapsed());
    back.abort();
    serving.abort();
}

/// The links taken on the node socket are held by `serve` and end when it is dropped, as it is
/// when the hub stops (decision D130): the node hears its link close and links again later.
#[tokio::test]
async fn the_node_sockets_links_end_with_the_register_that_took_them() {
    let home = tempfile::tempdir().unwrap();
    let nodes = Nodes::open(&Paths { home: home.path().to_path_buf() });
    let socket = home.path().join("nodes.sock");
    let serving = tokio::spawn(nodes.clone().serve(UnixListener::bind(&socket).unwrap()));
    let (read, write) = dial(&socket).await.unwrap().into_split();
    let device = tokio::spawn(nypi_node::link::serve(laptop(), read, write));
    until("the laptop linked", || nodes.get("laptop").is_some()).await;

    serving.abort();
    let ended = tokio::time::timeout(Duration::from_secs(5), device).await;
    assert!(ended.is_ok(), "the node's link ended with the register's service");
}

/// Decision D132: what waits on a node is taken off the register when the waiter is dropped,
/// not only when it ends in order: a call whose caller stopped waiting, a question about a
/// folder given up early, and a link whose future was dropped (it is taken off `connected`,
/// with `gone` cancelled for whatever waits on it).
#[tokio::test]
async fn what_waits_on_a_node_is_let_go_when_its_waiter_is_dropped() {
    let home = tempfile::tempdir().unwrap();
    let nodes = Nodes::open(&Paths { home: home.path().to_path_buf() });
    let socket = home.path().join("nodes.sock");
    let serving = tokio::spawn(nodes.clone().serve(UnixListener::bind(&socket).unwrap()));
    let (read, write) = dial(&socket).await.unwrap().into_split();
    let device = tokio::spawn(nypi_node::link::serve(laptop(), read, write));
    until("the laptop linked", || nodes.get("laptop").is_some()).await;
    let node = nodes.get("laptop").unwrap();

    let calling = tokio::spawn({
        let node = node.clone();
        async move { all(&node, "c-forever", json!({ "forever": true })).await }
    });
    until("the call waits", || nodes.waiting.lock().unwrap().contains_key("c-forever")).await;
    calling.abort();
    let _ = calling.await;
    assert!(!nodes.waiting.lock().unwrap().contains_key("c-forever"), "a dropped call is not waited for");

    let asking = tokio::spawn({
        let nodes = nodes.clone();
        // A question to a device that is not linked waits for it to come back: dropped meanwhile.
        async move { nodes.update("nowhere", None, Duration::from_secs(30)).await }
    });
    until("the question waits", || nodes.updates.len() == 1).await;
    asking.abort();
    let _ = asking.await;
    assert_eq!(nodes.updates.len(), 0, "a question given up is forgotten");

    serving.abort();
    let _ = tokio::time::timeout(Duration::from_secs(5), device).await;
    until("the dropped link is off the register", || nodes.get("laptop").is_none()).await;
    assert!(node.gone.is_cancelled(), "whatever waited on the dropped link is let go");
}
