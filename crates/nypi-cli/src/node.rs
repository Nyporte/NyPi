//! `nypi node run` (decisions D66, D93, D94): this machine as a node of its hub. It links to the
//! hub the machine joined (`instance.json`), directly when it can and through the entry's relay
//! otherwise (nypi-mesh/src/reach.rs), says what it offers, and carries out the calls it is sent
//! under this machine's own rules. It keeps no conversation and no model key. The link is taken
//! up again whenever it is lost.

use std::sync::Arc;

use nypi_core::config::Paths;
use nypi_mesh::instance::Instance;
use nypi_mesh::reach::{RETRY_DIRECT, Reach, Serving, serve_node};
use serde::{Deserialize, Serialize};

async fn stopped() {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = async {
            match terminate.as_mut() {
                Some(signal) => { signal.recv().await; }
                None => std::future::pending().await,
            }
        } => {}
    }
}

/// How the node is linked, as `run/node.json` keeps it for `nypi status`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NodeStatus {
    pub pid: u32,
    /// When the node started; empty in a file written before decision D126.
    pub started: String,
    pub connected: bool,
    /// Where the link goes: an address of the hub's, or the entry.
    pub address: String,
    /// `direct` or `relayed` (decision D94).
    pub path: String,
    pub since: String,
    /// Calls it is carrying out, written every few seconds: a machine with calls under way is
    /// not idle, and is not updated in the background (decision D98).
    #[serde(default)]
    pub running: usize,
}

impl nypi_core::process_status::ProcessRecord for NodeStatus {
    fn pid(&self) -> u32 {
        self.pid
    }
}

/// The node's status file (`ProcessStatus`, decision D126): written whole, so the supervisor
/// never reads half of one, takes the node for gone, and starts a second.
fn status_file(paths: &Paths) -> nypi_core::process_status::ProcessStatus<NodeStatus> {
    nypi_core::process_status::ProcessStatus::at(paths.node_status())
}

/// What the node says of itself, while its very process runs.
pub fn running(paths: &Paths) -> Option<NodeStatus> {
    status_file(paths).running()
}

/// The unattended updater must know whether it could read the node's current call count.
pub(super) fn try_running(paths: &Paths) -> std::io::Result<Option<NodeStatus>> {
    status_file(paths).try_running()
}

/// Serve this machine's node to its hub until stopped: directly when it can, else through the
/// entry, moving to a direct way when one works (decision D94).
pub async fn run(paths: &Paths) -> anyhow::Result<i32> {
    let Some(instance) = Instance::load(paths).filter(|instance| !instance.is_hub()) else {
        anyhow::bail!("this machine is not a node of a hub: nypi node up joins one");
    };
    let journal = paths.home.join("node");
    std::fs::create_dir_all(&journal)?;
    // The hub knows this machine by the name it was admitted under.
    let node = Arc::new(
        nypi_core::device::this_computer(paths, Some(&instance.name))?.with_journal(journal.join("journal.jsonl"))?,
    );
    // The hub may ask this machine to update (decision D98): it checks the release itself, against
    // its own release key, and starts again on it once it has answered.
    // Read as `this_computer` read them just now, which fails on a file that does not read.
    let settings = nypi_core::config::Settings::load(paths, &paths.home)?;
    node.set_relay(settings.relay.enabled);
    let updating = paths.clone();
    node.on_update(Arc::new(move |version| {
        let paths = updating.clone();
        Box::pin(async move { crate::update::update_for_hub(&paths, version).await })
    }));
    let offered: Vec<String> = node.declarations().into_iter().map(|tool| tool.name).collect();
    println!("Node {} ({}): offers {}.", instance.name, instance.trust.label(), offered.join(", "));
    let reach = Reach::local();
    // Changed in memory and written whole: never read back from the file and written over.
    let record = status_file(paths);
    let started = nypi_core::process_status::now_stamp();
    let told_away = std::sync::atomic::AtomicBool::new(false);
    // Once the new hub accepts this node at the committed epoch, it has been promoted.
    let reached = tokio_util::sync::CancellationToken::new();
    let receipts = async {
        if let Some(release) = instance.release.clone().filter(|r| r.target_epoch == instance.epoch) {
            tokio::select! {
                result = nypi_hub::daemon::serve_release(paths, release, &settings.hub.listen, settings.entry()) => {
                    if let Err(error) = result { eprintln!("handover confirmation: {error}"); }
                }
                _ = reached.cancelled() => {}
            }
        }
        std::future::pending::<()>().await
    };
    let said = |serving: &Serving, why: Option<&str>| {
        let status = NodeStatus {
            pid: std::process::id(),
            started: started.clone(),
            connected: serving.connected,
            address: serving.address.clone(),
            path: if serving.connected {
                (if serving.relayed { "relayed" } else { "direct" }).into()
            } else {
                String::new()
            },
            since: chrono::Utc::now().to_rfc3339(),
            running: 0,
        };
        let running = record.own().map_or(0, |old| old.running);
        let _ = record.write(&NodeStatus { running, ..status.clone() });
        match (serving.connected, why) {
            (true, _) => {
                reached.cancel();
                told_away.store(false, std::sync::atomic::Ordering::Relaxed);
                println!("Linked to the hub, {} ({}).", status.path, serving.address);
            }
            (false, Some(why)) if !told_away.swap(true, std::sync::atomic::Ordering::Relaxed) => {
                println!("The hub is not reachable ({why}); trying again until it is.")
            }
            _ => {}
        }
    };
    let counting = node.clone();
    let count_calls = async {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let running = counting.report().running.len();
            let _ = record.update(|status| status.running = running);
        }
    };
    tokio::select! {
        _ = serve_node(paths, node, &reach, RETRY_DIRECT, nypi_hub::mesh::reader(paths), said) => {}
        _ = count_calls => {}
        _ = receipts => {}
        _ = stopped() => {}
    }
    record.remove_own();
    Ok(0)
}
