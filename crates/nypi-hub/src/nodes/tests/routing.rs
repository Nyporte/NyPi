//! What goes over a device's current link: an update asked of a node, and a cancel, a question
//! about a folder, and an update's answer that come after the device moved to a new link.

use super::*;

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
    let heard = tokio::time::timeout(Duration::from_secs(5), calling).await.expect("well before the lease").unwrap();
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
    let ToNode::ReadPlaceContext { id, folder } = next_not_ping(&mut first_said).await else { panic!("a question") };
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
