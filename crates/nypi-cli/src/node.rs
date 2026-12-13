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
    // Once this node is linked at (or past) the epoch its release named, the new hub has been
    // promoted and the release is served no more (`forgetting` says so, never a bare link: a link
    // at a lower epoch is not the new hub's).
    let reached = tokio_util::sync::CancellationToken::new();
    // Told at every link to the hub, so the release can be forgotten once one reached the new
    // hub at the epoch it named (a permit waits for a link made before it is looked at).
    let linked = tokio::sync::Notify::new();
    let forgetting = async {
        if instance.release.is_none() {
            return std::future::pending::<()>().await;
        }
        loop {
            linked.notified().await;
            loop {
                let forgot = forget_release(paths);
                if forgot.as_ref().is_ok_and(Forget::reached) {
                    reached.cancel();
                }
                match forgot {
                    Ok(Forget::Cleared) => println!("The move of the hub is complete; its release is no longer kept."),
                    Ok(Forget::Nothing) => {}
                    // Linked, but not yet to the hub the release named: the next link is looked at.
                    Ok(Forget::NotYet) => break,
                    // Another writer of instance.json holds its lock for a moment.
                    Ok(Forget::Busy) => {
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        continue;
                    }
                    // Reached, but not written down: tried again at the next link.
                    Ok(Forget::Unrecorded(error)) | Err(error) => {
                        eprintln!("the finished move could not be recorded: {error}");
                        break;
                    }
                }
                return std::future::pending::<()>().await;
            }
        }
    };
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
                linked.notify_one();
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
        _ = forgetting => {}
        _ = stopped() => {}
    }
    record.remove_own();
    Ok(0)
}

/// What `forget_release` did.
#[derive(Debug)]
enum Forget {
    /// The release was taken off `instance.json`, everything else in it left as it was.
    Cleared,
    /// There is no release to forget (none is kept, or this machine is a hub again).
    Nothing,
    /// The epoch known now is below the one the release named: the new hub is not reached yet.
    NotYet,
    /// Another writer of `instance.json` holds its lock: try again in a moment.
    Busy,
    /// The epoch the release named is reached, but the file without it could not be written.
    Unrecorded(std::io::Error),
}

impl Forget {
    /// Whether the node is past the move: linked at (or past) the release's epoch, or keeping no
    /// release at all, so the release is served no more.
    fn reached(&self) -> bool {
        match self {
            Forget::Cleared | Forget::Nothing | Forget::Unrecorded(_) => true,
            Forget::NotYet | Forget::Busy => false,
        }
    }
}

/// P2-10: a retired hub serving as a node keeps its move's `release` only until it has linked
/// to the new hub at (or past) the epoch the release named, which `serve_node` records before it
/// says it is linked. Forgotten on disk then, so a restart while the new hub is away does not
/// serve the release again (binding the old hub's port, asking the relay). Read and written
/// under `run/instance.lock`, as every writer of the file does, so no other change is lost.
fn forget_release(paths: &Paths) -> std::io::Result<Forget> {
    let Some(_role) = nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run/instance.lock")) else {
        return Ok(Forget::Busy);
    };
    let Some(mut instance) = Instance::load_checked(paths)? else { return Ok(Forget::Nothing) };
    let Some(release) = instance.release.as_ref().filter(|_| !instance.is_hub()) else {
        return Ok(Forget::Nothing);
    };
    if instance.epoch < release.target_epoch {
        return Ok(Forget::NotYet);
    }
    instance.release = None;
    Ok(match instance.save(paths) {
        Ok(()) => Forget::Cleared,
        Err(error) => Forget::Unrecorded(error),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_mesh::instance::{Mode, Release};

    fn retired(paths: &Paths, epoch: u64, target_epoch: u64) -> Instance {
        let instance = Instance {
            mode: Mode::Node,
            release: Some(Release {
                id: "r-1".into(),
                retiring_epoch: target_epoch - 1,
                target_epoch,
                target_peer: "peer".into(),
                target_instance: "i-target".into(),
                digest: "digest".into(),
            }),
            name: "mini".into(),
            instance_id: "i-mini".into(),
            epoch,
            hub_fingerprint: "hub".into(),
            direct: vec!["192.0.2.1:7443".into()],
            ..Default::default()
        };
        instance.save(paths).unwrap();
        instance
    }

    /// P2-10: linked to the new hub at the epoch its release named, a retired hub forgets the
    /// release on disk and keeps everything else; linked at a lower epoch, or while another
    /// writer holds the role lock, it keeps it for the next try; a hub, or a node with no release,
    /// is left alone. Only a link at (or past) the release's epoch counts as reaching the new hub.
    #[test]
    fn a_retired_hub_forgets_its_release_once_it_reached_the_new_hub() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        assert!(matches!(forget_release(&paths).unwrap(), Forget::Nothing), "no instance at all");

        let before = retired(&paths, 2, 3);
        let forgot = forget_release(&paths).unwrap();
        assert!(matches!(forgot, Forget::NotYet) && !forgot.reached(), "a lower epoch is not the new hub");
        assert_eq!(Instance::load(&paths).unwrap(), before, "kept below the release's epoch");

        let before = retired(&paths, 3, 3);
        let held = nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run/instance.lock")).unwrap();
        let forgot = forget_release(&paths).unwrap();
        assert!(matches!(forgot, Forget::Busy) && !forgot.reached());
        assert_eq!(Instance::load(&paths).unwrap(), before, "nothing written while the lock is held");
        drop(held);
        let forgot = forget_release(&paths).unwrap();
        assert!(matches!(forgot, Forget::Cleared) && forgot.reached());
        assert_eq!(Instance::load(&paths).unwrap(), Instance { release: None, ..before }, "only the release went");
        assert!(matches!(forget_release(&paths).unwrap(), Forget::Nothing), "once");

        let past = retired(&paths, 5, 3);
        assert!(matches!(forget_release(&paths).unwrap(), Forget::Cleared), "past the release's epoch too");
        assert_eq!(Instance::load(&paths).unwrap(), Instance { release: None, ..past });

        let hub = Instance { mode: Mode::Hub, ..retired(&paths, 3, 3) };
        hub.save(&paths).unwrap();
        assert!(matches!(forget_release(&paths).unwrap(), Forget::Nothing));
        assert_eq!(Instance::load(&paths).unwrap(), hub, "a hub's file is not touched");
    }

    /// P2-10: a node linked at the release's epoch has reached the new hub even when the file
    /// without the release cannot be written: the release is served no more, and kept on disk
    /// for the next link to try again.
    #[test]
    fn a_reached_epoch_counts_though_the_file_cannot_be_written() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let before = retired(&paths, 3, 3);
        drop(nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run/instance.lock")).unwrap());
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        // Where permissions do not hold (a superuser), there is nothing to see.
        let unwritable = std::fs::write(home.path().join("probe"), "").is_err();
        let forgot = forget_release(&paths).unwrap();
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        if unwritable {
            assert!(matches!(forgot, Forget::Unrecorded(_)), "{forgot:?}");
            assert!(forgot.reached(), "the epoch was reached all the same");
            assert_eq!(Instance::load(&paths).unwrap(), before, "kept for the next try");
        }
    }
}
