//! A remote account refusal must survive a hub restart and still belong to its paired device.

use super::*;
use nypi_ai::providers::faux::{FauxProvider, faux_model};
use nypi_core::place::Focus;
use nypi_core::pulse::PulseSource;
use nypi_core::runtime::{Runtime, RuntimeOptions};
use nypi_core::task_pool::{TaskBrief, TaskPool};
use nypi_core::worker::WorkerEvent;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The node alone hosts this ACP peer. It receives real protocol lines through the hub.
struct Account {
    refused: bool,
    prompts: Arc<AtomicUsize>,
}

#[async_trait]
impl nypi_node::HarnessHost for Account {
    fn declarations(&self) -> Vec<nypi_node::proto::HarnessDeclaration> {
        vec![nypi_node::proto::HarnessDeclaration {
            name: "agy".into(),
            protocol: "acp".into(),
            available: true,
            mcp_transport: None,
            profile: Some(nypi_node::proto::HarnessProfile { installed: true, enabled: true, ..Default::default() }),
        }]
    }

    async fn spawn(&self, _: &str, _: &str, _: Option<&str>) -> Result<nypi_node::HarnessProcess, String> {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let prompts = self.prompts.clone();
        let refused = self.refused;
        tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(theirs);
            let mut reader = BufReader::new(read);
            while let Ok(Some(line)) = nypi_node::lines::read_line(&mut reader, 1 << 20).await {
                let req: Value = serde_json::from_str(&line).unwrap();
                let result = match req["method"].as_str() {
                    Some("initialize") => json!({"protocolVersion":1}),
                    Some("session/new") => json!({"sessionId":"test"}),
                    Some("session/prompt") => {
                        prompts.fetch_add(1, Ordering::SeqCst);
                        if !refused {
                            let notice = json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"test",
                                "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Done: ready"}}}});
                            write.write_all(format!("{notice}\n").as_bytes()).await.unwrap();
                        }
                        json!({"stopReason":if refused { "quota_exceeded" } else { "end_turn" }})
                    }
                    _ => continue,
                };
                let reply = json!({"jsonrpc":"2.0","id":req["id"],"result":result});
                if write.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let (reader, writer) = tokio::io::split(ours);
        Ok(nypi_node::HarnessProcess { reader: Box::new(reader), writer: Box::new(writer), stderr: None, killer: None })
    }
}

/// Supply a device to the register, as the paired transport does after it authenticates the peer.
async fn attach(nodes: &Arc<Nodes>, account: Arc<Account>, key: &str) -> tokio::task::JoinHandle<()> {
    let node = Arc::new(Node::this_computer().named("studio").with_harnesses(account));
    let (hub, device) = tokio::io::duplex(1 << 18);
    let (hr, hw) = tokio::io::split(hub);
    let (dr, dw) = tokio::io::split(device);
    let entries = nodes.clone();
    let authenticated = key.to_owned();
    let receiver = tokio::spawn(async move {
        entries.link_until(hr, hw, Some("studio"), Some(&authenticated), CancellationToken::new()).await
    });
    tokio::spawn(nypi_node::link::serve(node, dr, dw));
    until("the paired node", || {
        nodes.list().get("studio").is_some_and(|n| n.connected && n.peer_key.as_deref() == Some(key))
    })
    .await;
    receiver
}

/// Start the real worker pool against an isolated hub and an empty simulated native provider.
fn pool(
    home: &std::path::Path,
    nodes: Arc<Nodes>,
    native: &FauxProvider,
) -> (TaskPool, mpsc::UnboundedReceiver<WorkerEvent>) {
    let settings = json!({"sandbox":"off","tasks":{"runnerOrder":["agy"]}});
    std::fs::write(home.join("settings.json"), settings.to_string()).unwrap();
    let runtime = Runtime::new(RuntimeOptions {
        cwd: home.into(),
        paths: Some(Paths { home: home.into() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(native.stream_fn()),
        devices: Some(nodes),
        ..Default::default()
    })
    .unwrap();
    let (worker, events) = nypi_core::worker::spawn(runtime);
    (TaskPool::new(worker, 1, None), events)
}

/// Each submitted brief has the same destination, regardless of which laptop now holds that name.
fn brief() -> TaskBrief {
    TaskBrief {
        topic: "Check the folder".into(),
        place: Some(Focus { device: Some("studio".into()), folder: "/work".into() }),
        ..Default::default()
    }
}

async fn finished(events: &mut mpsc::UnboundedReceiver<WorkerEvent>) {
    tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(event) = events.recv().await {
            if matches!(event, WorkerEvent::Settled { .. }) {
                return;
            }
        }
        panic!("worker stopped before reporting");
    })
    .await
    .unwrap();
}

/// Only the hub saw the first quota refusal. Its restarted pool must recognize the same peer,
/// while a newly paired computer using that name is entitled to its own first prompt.
#[tokio::test]
async fn a_remote_refusal_survives_hub_restart_and_belongs_to_the_paired_machine() {
    let native = FauxProvider::new(vec![]);
    let old = Arc::new(Account { refused: true, prompts: Arc::default() });
    let fresh = Arc::new(Account { refused: false, prompts: Arc::default() });
    let first = tempfile::tempdir().unwrap();
    let nodes = Nodes::open(&Paths { home: first.path().into() });
    let old_link = attach(&nodes, old.clone(), "peer-a").await;
    let (worker, mut events) = pool(first.path(), nodes.clone(), &native);
    worker.start(brief(), PulseSource::module("test"), None).await.unwrap();
    finished(&mut events).await;
    assert_eq!(old.prompts.load(Ordering::SeqCst), 1);
    old_link.abort();
    drop(worker);

    // Reopen in an independent home to ensure no process-local account state can cross the restart.
    let again = tempfile::tempdir().unwrap();
    let journal = "run/harness-checks.jsonl";
    if first.path().join(journal).exists() {
        std::fs::create_dir_all(again.path().join("run")).unwrap();
        std::fs::copy(first.path().join(journal), again.path().join(journal)).unwrap();
    }
    let paths = Paths { home: again.path().into() };
    let nodes = Nodes::open(&paths);
    let link = attach(&nodes, old.clone(), "peer-a").await;
    let (worker, mut events) = pool(again.path(), nodes.clone(), &native);
    assert!(
        worker.start(brief(), PulseSource::module("test"), None).await.is_err(),
        "restarting the hub retried a remote account that was still in cooldown"
    );
    assert_eq!(old.prompts.load(Ordering::SeqCst), 1);
    assert!(
        !nypi_core::acp_worker::HarnessCheck::latest(&paths).unwrap().contains_key("agy"),
        "a remote account must not appear as the hub's own account"
    );

    link.abort();
    until("the former laptop to disconnect", || nodes.get("studio").is_none()).await;
    let replacement = attach(&nodes, fresh.clone(), "peer-b").await;
    worker.start(brief(), PulseSource::module("test"), None).await.unwrap();
    finished(&mut events).await;
    assert_eq!(fresh.prompts.load(Ordering::SeqCst), 1);
    assert!(native.requests().is_empty());
    assert!(
        nypi_core::acp_worker::HarnessCheck::for_peer(&paths.home, Some("studio"), Some("peer-b"), "agy").is_none()
    );
    let original =
        nypi_core::acp_worker::HarnessCheck::for_peer(&paths.home, Some("studio"), Some("peer-a"), "agy").unwrap();
    assert_eq!(original.unavailable, Some(nypi_node::proto::HarnessUnavailable::Quota));
    replacement.abort();
}

/// A settled task's next round still belongs to the machine which accepted the first round.
#[tokio::test]
async fn review_feedback_keeps_the_original_paired_machine() {
    let home = tempfile::tempdir().unwrap();
    let nodes = Nodes::open(&Paths { home: home.path().into() });
    let native = FauxProvider::new(vec![]);
    let original = Arc::new(Account { refused: false, prompts: Arc::default() });
    let other = Arc::new(Account { refused: false, prompts: Arc::default() });
    let first = attach(&nodes, original.clone(), "peer-a").await;
    let (pool, mut events) = pool(home.path(), nodes.clone(), &native);
    let started = pool.start(brief(), PulseSource::module("test"), None).await.unwrap();
    // As the Principal does, record the completed round before submitting review feedback.
    tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(event) = events.recv().await {
            if let WorkerEvent::Settled { outcome, .. } = event {
                pool.settled(&started.task, &outcome).unwrap();
                return;
            }
        }
        panic!("worker closed before the first report");
    })
    .await
    .unwrap();
    let second = attach(&nodes, other.clone(), "peer-b").await;
    let feedback =
        || pool.continue_task(&started.task.0, "Check the folder again", 2, PulseSource::module("test"), None);
    let accepted = feedback().await;
    if accepted.is_ok() {
        finished(&mut events).await;
    }
    assert_eq!(other.prompts.load(Ordering::SeqCst), 0, "the review reached a different paired machine");
    assert!(accepted.is_err(), "the feedback round must remain available for the original machine");
    // A newly submitted task may use the replacement and must not disturb the parked original.
    pool.start(brief(), PulseSource::module("test"), None).await.unwrap();
    finished(&mut events).await;
    assert_eq!(other.prompts.load(Ordering::SeqCst), 1);
    let returned = attach(&nodes, original.clone(), "peer-a").await;
    assert_eq!(feedback().await.unwrap().0, 1);
    finished(&mut events).await;
    assert_eq!(original.prompts.load(Ordering::SeqCst), 2);
    assert!(native.requests().is_empty());
    first.abort();
    second.abort();
    returned.abort();
}

/// An open session ends when that name is reassigned. The replacement may start fresh work.
#[tokio::test]
async fn an_open_session_ends_when_its_device_name_is_reassigned() {
    let home = tempfile::tempdir().unwrap();
    let nodes = Nodes::open(&Paths { home: home.path().into() });
    let first = Arc::new(Account { refused: false, prompts: Arc::default() });
    let other = Arc::new(Account { refused: false, prompts: Arc::default() });
    let old = attach(&nodes, first, "peer-a").await;
    // Retain the same handle the worker keeps in its connector across rounds.
    let handle = nypi_core::place::DeviceLookup::node(&*nodes, "studio").unwrap();
    let open = |id: &str| nypi_node::AcpOpenRequest {
        session_id: id.into(),
        agent: "agy".into(),
        cwd: "/work".into(),
        task: None,
        fabric_server_name: None,
        fabric_transport: None,
    };
    let mut session = handle.open_acp(open("original-session")).await.unwrap();
    assert_eq!(session.rx_lines.peer_key(), Some("peer-a"));
    let new = attach(&nodes, other.clone(), "peer-b").await;
    let ended = tokio::time::timeout(Duration::from_secs(5), session.rx_lines.recv()).await.unwrap();
    assert!(matches!(ended, Some(nypi_node::AcpIncoming::Closed { .. })));
    // Even if the name changes after admission, opening the next session cannot use the new link.
    assert!(handle.open_acp(open("next-round")).await.is_err());
    assert_eq!(other.prompts.load(Ordering::SeqCst), 0);
    old.abort();
    new.abort();
}
