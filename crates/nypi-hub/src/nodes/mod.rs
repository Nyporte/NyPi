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
//!
//! The register is `mod.rs`: what is known of each device, which link each is on, and how a
//! runtime finds one (`DeviceLookup`). `link.rs` is one node's link, from its hello to its end;
//! `routing.rs` is what goes to a device over whichever link it is on when it goes (calls,
//! cancels, questions, updates, and a device by its name); `acp.rs` is the ACP sessions and
//! their Fabric requests (decisions D110, D111).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nypi_core::config::Paths;
use nypi_node::NodeLink;
use nypi_node::proto::{EpochProof, FromNode, PlaceContext, Report, ToNode};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::daemon::log;

mod acp;
mod link;
mod routing;

pub use link::dial;

use acp::AcpSessions;
use routing::{ByName, Pending};

/// Calls under way, by id (new for every call, so unique across devices).
type Calls = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<FromNode>>>>;

/// One device in the register.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Known {
    /// Authenticated by the hub separately from the device's report. Older registers have no key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_key: Option<String>,
    /// What its node last said about itself.
    pub report: Report,
    pub connected: bool,
    /// Connected since then, or last seen then.
    #[serde(default)]
    pub heartbeat: Option<String>,
    pub since: String,
}

/// A node the hub reaches over a link.
pub struct RemoteNode {
    /// An authenticated machine keeps this fingerprint across reconnects.
    peer_key: Option<String>,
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

impl RemoteNode {
    fn name(&self) -> String {
        self.report.lock().unwrap().identity.name.clone()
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
                peer_key: known.peer_key,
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
        if let Some(host) = self.get(device) {
            return Ok(Arc::new(ByName { nodes, name: device.to_string(), peer_key: host.peer_key.clone() }));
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
        let host = self.get(name)?;
        let node = Arc::new(ByName { nodes: self.clone(), name: name.to_string(), peer_key: host.peer_key.clone() });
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
        match written {
            // The board of this process shows the devices on its home screen (decision D157).
            Ok(()) => nypi_core::board_link::committed(
                &self.paths.devices(),
                nypi_core::board_link::CommittedLog::Devices,
                Vec::new(),
            ),
            Err(error) => log(&format!("the register of devices was not written: {error}")),
        }
    }

    fn note(&self, node: &Arc<RemoteNode>, connected: bool) {
        let report = node.report();
        let name = report.identity.name.clone();
        // A displaced link must never overwrite the replacement's state, even between lock acquisitions.
        let links = self.connected.lock().unwrap();
        let current = links.get(&name);
        if (connected && !current.is_some_and(|live| Arc::ptr_eq(node, live))) || (!connected && current.is_some()) {
            return;
        }
        let since = chrono::Utc::now().to_rfc3339();
        let mut known = self.known.lock().unwrap();
        let heartbeat =
            if connected { Some(since.clone()) } else { known.get(&name).and_then(|k| k.heartbeat.clone()) };
        let since = known
            .get(&name)
            .filter(|k| connected && k.connected && k.peer_key == node.peer_key)
            .map(|k| k.since.clone())
            .unwrap_or(since);
        known.insert(name, Known { peer_key: node.peer_key.clone(), report, connected, since, heartbeat });
        drop(known);
        drop(links);
        self.save();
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
    /// (decision D94), with the hub key's proof of the epoch (decision D133).
    pub fn tell_paired(&self, epoch: u64, direct: &[String], proof: Option<EpochProof>) {
        for node in self.connected.lock().unwrap().values().filter(|node| node.paired) {
            let _ = node.to_node.send(ToNode::Hub { epoch, direct: direct.to_vec(), proof: proof.clone() });
        }
    }
}

#[cfg(test)]
mod tests;
