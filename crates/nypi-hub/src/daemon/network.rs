//! How other machines and browsers reach the hub (decisions D80, D93, D94), as the hub's service
//! runs it: the direct listeners (`hub.listen`), the direct addresses nodes are told and kept
//! current, the hub announced by mDNS (and one that says it has this hub's key at a higher epoch asked),
//! the registration at the entry's relay, and the browsers that ask to be admitted. The mesh
//! (`nypi-mesh`, decision D130) is how; this is the hub's wiring of it, all of it one task that
//! `serve_hub` stops by dropping.

use std::sync::Arc;
use std::time::Duration;

use nypi_core::config::{HubSettings, Paths};

use super::{Handover, PrimaryStream, entry, handover, higher, log, remote};
use crate::notify::Notifier;
use crate::protocol::Admin;

/// How other machines reach the hub (decision D94).
pub struct Network {
    /// The direct listeners (`hub.listen`).
    pub listeners: Vec<tokio::net::TcpListener>,
    /// The hub's direct addresses, as nodes are told them.
    pub directions: Arc<nypi_mesh::direct::Directions>,
    /// Where the hub announces itself by mDNS; None for nowhere.
    pub lan: Option<Arc<dyn nypi_mesh::mdns::Lan>>,
    /// The entry whose relay the hub registers with; None to stay off it.
    pub entry: Option<String>,
    /// Take the entry from `settings.json` as it changes, instead of `entry` (decision D97).
    pub follow_entry: bool,
    /// `hub.publicAddress`.
    pub public_address: Option<String>,
    /// `hub.portMapping`.
    pub port_mapping: bool,
    /// The board this hub hosts (decision D127): browsers that came through the entry are
    /// handed to it, and what the user says there reaches the conversation through it.
    pub board: Option<Arc<dyn crate::board_host::HostedBoard>>,
    /// How the hub runs its commands for the user's own socket and personal machines
    /// (decision D96), handed in by the program (decision D128).
    pub admin: Admin,
}

impl Network {
    /// Machines on `listener` only: no relay, no mDNS, and the list nodes are told stays empty.
    pub fn direct_only(listener: Option<tokio::net::TcpListener>) -> Network {
        Network {
            listeners: listener.into_iter().collect(),
            directions: nypi_mesh::direct::Directions::fixed(Vec::new(), Vec::new()),
            lan: None,
            entry: None,
            follow_entry: false,
            public_address: None,
            port_mapping: false,
            board: None,
            admin: Admin::default(),
        }
    }

    /// The network `hub` settings describe: its direct listeners (each one that opens), mDNS when
    /// `lanDiscovery` is on and the port opens, the direct addresses found as the hub runs, and
    /// the entry `settings.json` names as it changes, starting from `entry`.
    pub fn open(
        hub: &HubSettings,
        entry: Option<String>,
        board: Option<Arc<dyn crate::board_host::HostedBoard>>,
        admin: Admin,
    ) -> Network {
        let mut listeners = Vec::new();
        for address in &hub.listen {
            match listen(address) {
                Ok(listener) => {
                    log(&format!("taking machines directly on {address}"));
                    listeners.push(listener);
                }
                Err(error) => log(&format!("hub.listen {address} could not be opened ({error})")),
            }
        }
        let lan = match hub.lan_discovery {
            true => match nypi_mesh::mdns::Multicast::open() {
                Ok(lan) => Some(Arc::new(lan) as Arc<dyn nypi_mesh::mdns::Lan>),
                Err(error) => {
                    log(&format!(
                        "mDNS could not be opened ({error}); nodes on this network use the addresses they were told"
                    ));
                    None
                }
            },
            false => None,
        };
        Network {
            listeners,
            directions: Arc::new(nypi_mesh::direct::Directions::default()),
            lan,
            entry,
            follow_entry: true,
            public_address: hub.public_address.clone(),
            port_mapping: hub.port_mapping,
            board,
            admin,
        }
    }
}

/// What the machines' side of the hub is given.
pub(super) struct Parts {
    pub(super) paths: Paths,
    pub(super) primary: Arc<PrimaryStream>,
    pub(super) live: Arc<remote::LivePeers>,
    pub(super) handover: Arc<Handover>,
    /// The register of nodes; None: nowhere for a node to go, and nothing is served.
    pub(super) nodes: Option<Arc<crate::nodes::Nodes>>,
    pub(super) told: Arc<Notifier>,
    pub(super) network: Network,
    /// Cancelled when the hub's service ends: the links still open end with it (`Remote::ended`).
    pub(super) ended: tokio_util::sync::CancellationToken,
}

/// Take machines' links and browsers until dropped: everything it starts is dropped with it, so
/// a stopped or handed-over hub leaves no listener, announcement, or registration behind. The
/// links already taken are the hub's to close (`LivePeers`): a move's own link outlives this.
pub(super) async fn serve(parts: Parts) {
    let Parts { paths, primary, live, handover, nodes, told, network, ended } = parts;
    // Without a register of nodes there is nowhere for a node to go, and nothing is served.
    let Some(nodes) = nodes else { return std::future::pending().await };
    handover::ensure_own_peer(&paths);
    let made = remote::Remote::new(remote::Parts {
        paths: paths.clone(),
        primary: primary.clone(),
        nodes: nodes.clone(),
        live,
        directions: network.directions.clone(),
        handover,
        board: network.board.clone(),
        admin: network.admin.clone(),
        told: told.clone(),
        ended,
    });
    let remote = match made {
        Ok(remote) => remote,
        Err(error) => {
            log(&format!("the hub's key could not be read ({error}); machines are not taken"));
            return std::future::pending().await;
        }
    };
    let port = network.listeners.iter().find_map(|listener| listener.local_addr().ok()).map(|at| at.port());
    let held = Arc::new(NetworkHeld {
        directions: network.directions.clone(),
        port,
        public_address: network.public_address.clone(),
        port_mapping: network.port_mapping,
    });
    // Dropped with this task, which stops them all.
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(keep_directions(paths.clone(), held.clone(), nodes));
    tasks.spawn(tell_of_browsers(paths.clone(), primary, told));
    if let Some(lan) = network.lan.clone() {
        let fingerprint = nypi_node::identity::Identity::load_or_create(&paths.hub_key())
            .map(|key| key.fingerprint())
            .unwrap_or_default();
        let (paths, held) = (paths.clone(), held.clone());
        // Anyone on the network can say anything in a packet: what is heard is a claim, checked
        // by asking the hub it names. A claim that finds the queue full is let go; a real hub
        // says it again at the next question.
        let (claim, mut claims) = tokio::sync::mpsc::channel::<nypi_mesh::mdns::Heard>(4);
        let higher = remote.higher.clone();
        let (ours, paths_heard) = (fingerprint.clone(), paths.clone());
        let heard = move |hub: nypi_mesh::mdns::Heard| {
            if hub.fingerprint == ours && hub.epoch > higher::own_epoch(&paths_heard) {
                let _ = claim.try_send(hub);
            }
        };
        tasks.spawn(async move {
            while let Some(hub) = claims.recv().await {
                let ways = hub.addresses.iter().map(|at| nypi_mesh::pairing::Way::Direct(at.to_string()));
                higher.ask(ways.collect()).await;
            }
        });
        tasks.spawn(nypi_mesh::mdns::announce(lan, heard, move || {
            let epoch = nypi_mesh::instance::Instance::load(&paths).map_or(1, |instance| instance.epoch.max(1));
            let sockets: Vec<std::net::SocketAddr> =
                held.directions.local().iter().filter_map(|address| address.parse().ok()).collect();
            let port = held.port.or_else(|| sockets.first().map(|socket| socket.port()))?;
            let addresses = sockets.iter().filter(|socket| socket.port() == port).map(|socket| socket.ip()).collect();
            Some(nypi_mesh::mdns::Announcement { fingerprint: fingerprint.clone(), epoch, port, addresses })
        }));
    }
    tasks.spawn(entry::follow(remote.clone(), network.entry.clone(), network.follow_entry));
    remote::serve(network.listeners, remote).await;
}

/// What of `Network` the tasks share once the listeners are taken.
struct NetworkHeld {
    directions: Arc<nypi_mesh::direct::Directions>,
    port: Option<u16>,
    public_address: Option<String>,
    port_mapping: bool,
}

/// Keep the hub's direct addresses current: every ten seconds, so a change of network is seen
/// soon, with the router asked for a port every half hour when port mapping is on. Linked nodes
/// are told when the list changes.
async fn keep_directions(paths: Paths, network: Arc<NetworkHeld>, nodes: Arc<crate::nodes::Nodes>) {
    let mut asked: Option<tokio::time::Instant> = None;
    loop {
        if network.port_mapping
            && let Some(port) = network.port
            && asked.is_none_or(|at| at.elapsed() > Duration::from_secs(nypi_mesh::direct::MAPPING_SECONDS as u64 / 2))
        {
            asked = Some(tokio::time::Instant::now());
            let mapped = nypi_mesh::direct::map_port(port).await;
            if mapped.is_none() {
                log("the router gave no port (NAT-PMP and UPnP-IGD); nodes away reach the hub through the entry");
            }
            *network.directions.mapped.lock().unwrap() = mapped;
        }
        if network.directions.refresh(network.port, network.public_address.as_deref()) {
            let epoch = nypi_mesh::instance::Instance::load(&paths).map_or(1, |instance| instance.epoch.max(1));
            nodes.tell_paired(epoch, &network.directions.now(), nypi_mesh::epoch::prove_here(&paths, epoch));
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

/// How long a look at the devices folder waits for a change no writer of this process signals:
/// one another process made (the board run on its own, `nypi devices` without the hub).
const DEVICES_LOOK: Duration = Duration::from_secs(30);

/// Tell the user of browsers asking to be admitted, which the board records (decision D94):
/// the same places a machine's request goes, and never the conversation. The board in this
/// process records a request through `pairing`, whose write wakes this at once.
async fn tell_of_browsers(paths: Paths, primary: Arc<PrimaryStream>, notifier: Arc<Notifier>) {
    let devices = nypi_mesh::pairing::Devices::of(&paths);
    loop {
        let change = devices.next_change();
        let untold = nypi_mesh::pairing::blocking({
            let paths = paths.clone();
            move || nypi_mesh::pairing::untold(&paths)
        })
        .await;
        for request in untold {
            log(&format!("a browser asks to be admitted, from {}", request.from));
            primary.thread().hub.broadcast(remote::join_record(&request));
            remote::tell(&paths, &notifier, &request.question()).await;
        }
        nypi_mesh::pairing::Devices::wait(change, DEVICES_LOOK).await;
    }
}

/// A direct listener on `address`. An IPv6 one takes IPv6 only, so `0.0.0.0` and `[::]` on one
/// port can both be open.
pub(super) fn listen(address: &str) -> std::io::Result<tokio::net::TcpListener> {
    let at: std::net::SocketAddr = address.parse().map_err(std::io::Error::other)?;
    let socket = socket2::Socket::new(socket2::Domain::for_address(at), socket2::Type::STREAM, None)?;
    if at.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    socket.set_reuse_address(true)?;
    socket.bind(&at.into())?;
    socket.listen(128)?;
    socket.set_nonblocking(true)?;
    tokio::net::TcpListener::from_std(socket.into())
}
