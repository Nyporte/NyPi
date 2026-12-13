//! Machines' links to the hub (decisions D80, D93, D94): the one place where what a link may do
//! is decided. A link is TLS 1.3 with the hub's own key, which the machine pinned when it
//! joined, and the machine's key, which the hub looks up in its register. It comes straight over
//! TCP to `hub.listen` (direct), or inside a WebSocket the relay passes on unread (relayed); the
//! handshake and everything after it are the same either way. What the link may carry is
//! decided by the trust that key was admitted with and the purpose its first line names, and by
//! nothing else the machine says: `node` goes to the register of nodes and speaks the node
//! protocol only, for any admitted machine; `talk` goes to the conversation, for a `personal`
//! machine only; `join` is a key the hub does not know asking to be admitted, which waits for the
//! user's answer (or shows an invite code) and never reaches the conversation or the Principal;
//! `probe` is answered with the hub's epoch, for anyone who completed the handshake, and nothing
//! else; `standby` (the hub's state, kept current), `move` (`nypi hub here`), and `notice` (a
//! line for the user's outbox) are for a `personal` machine only (decision D95). A `talk` link
//! whose first line is an admin command runs one of the hub's own commands for a personal
//! machine, when the allowlist in `protocol.rs` names it, and never reaches the conversation
//! (decision D96). A hello that
//! names an epoch above the hub's own is a claim that another hub took its place. It is looked at
//! only when an admitted machine makes it, and the hub steps down only once its own key shows it
//! (`higher.rs`, decision D133).

use super::*;
use nypi_mesh::pairing::{self, Answer, Hello, JoinAnswer, Peer, PeerKind, Peers, Purpose, Trust};
use nypi_node::identity::{Identity, peer_fingerprint};
use std::collections::HashMap;

/// How long the register of paired devices, or a join waiting for its answer, may go unlooked
/// at: a change this process makes (`nypi devices remove`, which the hub runs, a machine leaving)
/// wakes the look at once; this is for a hand's edit and for a request's expiry.
const REGISTER_CHECK: Duration = Duration::from_secs(60);

/// How a link reached the hub (decision D94).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    /// Straight to `hub.listen`.
    Direct,
    /// Through the relay at the entry.
    Relayed,
}

/// One link up now, as `run/links.json` keeps it for `nypi status` and `nypi devices`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkRecord {
    pub key: String,
    pub name: String,
    pub purpose: Purpose,
    pub path: Via,
    /// Where it came from: the machine's address, as the hub or the relay saw it.
    pub address: String,
    pub since: String,
}

/// The links up now, from `run/links.json`.
pub fn links_up(paths: &Paths) -> Vec<LinkRecord> {
    std::fs::read_to_string(paths.links()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

/// The links of paired devices that are up, by the key on them (decision D83): what unpairing
/// a device closes at once, instead of when it next connects.
#[derive(Default)]
pub(crate) struct LivePeers {
    links: Mutex<HashMap<String, Vec<(u64, CancellationToken)>>>,
    next: std::sync::atomic::AtomicU64,
    /// Each link's record, by its number, and the file they are written to.
    records: Mutex<std::collections::BTreeMap<u64, LinkRecord>>,
    file: Option<PathBuf>,
}

impl LivePeers {
    /// Links that are written to `run/links.json` as they come and go.
    pub(crate) fn recorded(paths: &Paths) -> Self {
        let live = LivePeers { file: Some(paths.links()), ..Default::default() };
        live.write();
        live
    }

    /// A link of the key `fingerprint` is up; it ends when the token is cancelled. The number
    /// names it to `forget`.
    fn register(&self, fingerprint: &str, record: Option<LinkRecord>) -> (u64, CancellationToken) {
        let (id, token) = (self.next.fetch_add(1, Ordering::SeqCst), CancellationToken::new());
        self.links.lock().unwrap().entry(fingerprint.to_string()).or_default().push((id, token.clone()));
        if let Some(record) = record {
            self.records.lock().unwrap().insert(id, record);
            self.write();
        }
        (id, token)
    }

    fn forget(&self, fingerprint: &str, id: u64) {
        let mut links = self.links.lock().unwrap();
        if let Some(tokens) = links.get_mut(fingerprint) {
            tokens.retain(|(held, _)| *held != id);
            if tokens.is_empty() {
                links.remove(fingerprint);
            }
        }
        drop(links);
        if self.records.lock().unwrap().remove(&id).is_some() {
            self.write();
        }
    }

    /// Write `run/links.json` whole, under the records' lock: two links that change at once
    /// would otherwise race, and the older list could land last; a reader never sees half a file.
    fn write(&self) {
        let Some(file) = &self.file else { return };
        let records = self.records.lock().unwrap();
        let list: Vec<&LinkRecord> = records.values().collect();
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_vec_pretty(&list) {
            let _ = nypi_vault::atomic::write(file, &text);
        }
    }

    /// Close every machine's node and talk links: this hub was handed over (decision D95), and
    /// they link again to the hub that took its place.
    pub(crate) fn close_all(&self) {
        for (_, tokens) in self.links.lock().unwrap().drain() {
            tokens.into_iter().for_each(|(_, token)| token.cancel());
        }
    }

    /// Close every link whose key `peers` no longer holds. Returns how many were closed.
    pub(crate) fn close_unpaired(&self, peers: &Peers) -> usize {
        let paired = peers.list();
        let mut links = self.links.lock().unwrap();
        let gone: Vec<String> = links.keys().filter(|key| !paired.contains_key(*key)).cloned().collect();
        let mut closed = 0;
        for key in gone {
            for (_, token) in links.remove(&key).unwrap_or_default() {
                token.cancel();
                closed += 1;
            }
        }
        if closed > 0 {
            log(&format!("closed {closed} link(s) of devices no longer paired"));
        }
        closed
    }
}

/// What every machine's link is handled with.
pub(crate) struct Remote {
    pub(crate) paths: Paths,
    pub(crate) primary: Arc<PrimaryStream>,
    pub(crate) nodes: Arc<crate::nodes::Nodes>,
    pub(crate) live: Arc<LivePeers>,
    /// The hub's direct addresses, for welcomes.
    pub(crate) directions: Arc<nypi_mesh::direct::Directions>,
    /// A move or a step-down under way (decision D95).
    pub(crate) handover: Arc<super::Handover>,
    /// Claims that another hub holds a higher epoch, and what shows them (decision D133).
    pub(crate) higher: Arc<super::higher::Higher>,
    /// The relay's per-link rate, as it said when the hub registered; half of it is what a
    /// standby copy may take over a relayed link.
    pub(crate) relay_kbps: std::sync::atomic::AtomicU64,
    acceptor: tokio_rustls::TlsAcceptor,
    /// Who has not said who they are yet, however they came (decision D134).
    door: Arc<super::door::Door>,
    /// The board this hub hosts (decision D127): the entry's browsers go to it, and a move stops it.
    pub(crate) board: Option<Arc<dyn crate::board_host::HostedBoard>>,
    /// How the hub runs its commands for a personal machine (decision D96).
    pub(crate) admin: Admin,
    /// The hub's channels: where a join request and a machine's notice are told.
    pub(crate) told: Arc<Notifier>,
    /// Cancelled when the hub's service ends, however it ends: every link still being taken
    /// ends with it, so none keeps the conversation alive (decision D132). A move's own link is
    /// the one exception: it outlives the service to say `released`.
    pub(crate) ended: CancellationToken,
}

/// What a `Remote` is made of.
pub(crate) struct Parts {
    pub(crate) paths: Paths,
    pub(crate) primary: Arc<PrimaryStream>,
    pub(crate) nodes: Arc<crate::nodes::Nodes>,
    pub(crate) live: Arc<LivePeers>,
    pub(crate) directions: Arc<nypi_mesh::direct::Directions>,
    pub(crate) handover: Arc<super::Handover>,
    pub(crate) board: Option<Arc<dyn crate::board_host::HostedBoard>>,
    pub(crate) admin: Admin,
    pub(crate) told: Arc<Notifier>,
    pub(crate) ended: CancellationToken,
}

impl Remote {
    pub(crate) fn new(parts: Parts) -> std::io::Result<Arc<Remote>> {
        let Parts { paths, primary, nodes, live, directions, handover, board, admin, told, ended } = parts;
        let key = Identity::load_or_create(&paths.hub_key())?;
        let acceptor = key.acceptor()?;
        let higher = Arc::new(super::higher::Higher::new(&paths, key.fingerprint(), handover.clone()));
        let relay_kbps = std::sync::atomic::AtomicU64::new(0);
        Ok(Arc::new(Remote {
            paths,
            primary,
            nodes,
            live,
            directions,
            handover,
            higher,
            relay_kbps,
            acceptor,
            door: Arc::default(),
            board,
            admin,
            told,
            ended,
        }))
    }

    /// Take one machine's connection, from `from`, that came `via`: its handshake, then `peer`.
    /// It ends when the hub's service does (`ended`), unless it has become the link a move
    /// is made over.
    pub(crate) async fn take<S>(self: &Arc<Self>, stream: S, from: String, via: Via)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let moving = AtomicBool::new(false);
        let ended = async {
            self.ended.cancelled().await;
            if moving.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
        };
        let place = match self.door.enter(&from) {
            Ok(place) => place,
            Err(why) => return log(&format!("a link from {from} was not taken: {why}")),
        };
        let taken = async {
            let handshake = tokio::time::timeout(FIRST_WAIT, self.acceptor.accept(stream)).await;
            let stream = match handshake {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => {
                    return log(&format!("a link from {from} was not taken: its handshake failed ({error})"));
                }
                Err(_) => return log(&format!("a link from {from} was not taken: its handshake took too long")),
            };
            if let Err(why) = peer(stream, from.clone(), via, self, &moving, place).await {
                log(&format!("a link from {from} was not taken: {why}"));
            }
        };
        tokio::select! {
            _ = taken => {}
            _ = ended => {}
        }
    }
}

/// On its former listeners, a retired machine answers only its committed target, and only a
/// query matching the entire release. It cannot welcome a node, serve a board or start work.
pub(super) struct Retired {
    pub(super) paths: Paths,
    pub(super) release: nypi_mesh::instance::Release,
    acceptor: tokio_rustls::TlsAcceptor,
    door: Arc<super::door::Door>,
}

impl Retired {
    pub(super) async fn take<S: AsyncRead + AsyncWrite + Unpin>(&self, stream: S, from: &str) {
        use nypi_mesh::standby::{self, Said};
        let Ok(_place) = self.door.enter(from) else { return };
        let query = async {
            let stream = self.acceptor.accept(stream).await?;
            anyhow::ensure!(
                peer_fingerprint(&stream).as_ref() == Some(&self.release.target_peer),
                "wrong release peer"
            );
            let (read, mut write) = tokio::io::split(stream);
            let mut read = BufReader::new(read);
            let hello = nypi_node::lines::read_line(&mut read, HELLO_BYTES).await?.unwrap_or_default();
            let hello: Hello = serde_json::from_str(&hello)?;
            anyhow::ensure!(
                hello.purpose == Purpose::Move
                    && hello.epoch == self.release.retiring_epoch
                    && hello.instance_id == self.release.target_instance,
                "not a release query"
            );
            let reply = Answer::Welcome {
                name: String::new(),
                trust: Trust::Personal,
                epoch: self.release.retiring_epoch,
                direct: Vec::new(),
                proof: None,
            };
            write_record(&mut write, &serde_json::to_string(&reply)?).await?;
            let Said::Confirm { release } = standby::hear(&mut read).await? else {
                anyhow::bail!("expected confirmation query")
            };
            anyhow::ensure!(release == self.release, "different handover");
            standby::confirm_durable(&self.paths, &release)?;
            standby::say(&mut write, &Said::Released { release }).await?;
            write.shutdown().await?;
            Ok::<_, anyhow::Error>(())
        };
        let _ = tokio::time::timeout(FIRST_WAIT, query).await;
    }
}

/// The supervisor runs the retired hub as a node after the role change, including after a
/// restart. Reuse its former addresses and relay registration at the *retiring* epoch so the
/// target can recover through the very route it used for the move.
pub async fn serve_release(
    paths: &Paths,
    release: nypi_mesh::instance::Release,
    listen: &[String],
    entry: Option<String>,
) -> anyhow::Result<()> {
    nypi_mesh::standby::confirm_durable(paths, &release)?;
    let acceptor = Identity::load_or_create(&paths.hub_key())?.acceptor()?;
    let node = Arc::new(Retired { paths: paths.clone(), release, acceptor, door: Arc::default() });
    let mut tasks = tokio::task::JoinSet::new();
    for address in listen {
        let address = address.clone();
        let node = node.clone();
        tasks.spawn(async move {
            // The old process may still be closing its listeners immediately after the rename.
            let listener = loop {
                match super::network::listen(&address) {
                    Ok(listener) => break listener,
                    Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                }
            };
            let mut links = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    (stream, from) = accepted(|| listener.accept()), if links.len() < super::door::IN_ALL => {
                        let node = node.clone();
                        links.spawn(async move { node.take(stream, &from.to_string()).await });
                    }
                    _ = links.join_next(), if !links.is_empty() => {}
                }
            }
        });
    }
    tasks.spawn(super::entry::serve_retired(entry, node));
    while tasks.join_next().await.is_some() {}
    Ok(())
}

fn register_stamp(paths: &Paths) -> Option<std::time::SystemTime> {
    std::fs::metadata(paths.peers()).and_then(|meta| meta.modified()).ok()
}

/// How long a new link may take over its handshake and its first line.
const FIRST_WAIT: Duration = Duration::from_secs(10);
/// The longest first line: a hello with a token.
const HELLO_BYTES: usize = 1 << 12;
/// The longest notice a personal machine leaves for the user.
const NOTICE_BYTES: usize = 1 << 16;

/// Take machines' links on the direct `listeners` until dropped, and close the links of a
/// machine removed from the register.
pub(super) async fn serve(listeners: Vec<tokio::net::TcpListener>, remote: Arc<Remote>) {
    // Dropped with this future: when the hub's service ends, no listener takes another link.
    let mut accepting = tokio::task::JoinSet::new();
    for listener in listeners {
        let remote = remote.clone();
        accepting.spawn(async move {
            loop {
                let (stream, from) = accepted(|| listener.accept()).await;
                stream.set_nodelay(true).ok();
                let remote = remote.clone();
                tokio::spawn(async move { remote.take(stream, from.to_string(), Via::Direct).await });
            }
        });
    }
    // A removal in this process (`nypi devices remove` runs in the hub) wakes the look at once,
    // and a register edited by hand is noticed at the next slow look.
    let devices = pairing::Devices::of(&remote.paths);
    let mut stamp = register_stamp(&remote.paths);
    loop {
        let change = devices.next_change();
        let now = register_stamp(&remote.paths);
        if now != stamp {
            stamp = now;
            let paths = remote.paths.clone();
            let peers = pairing::blocking(move || Peers::open(&paths)).await;
            remote.live.close_unpaired(&peers);
        }
        pairing::Devices::wait(change, REGISTER_CHECK).await;
    }
}

async fn peer<S>(
    stream: tokio_rustls::server::TlsStream<S>,
    from: String,
    via: Via,
    remote: &Arc<Remote>,
    moving: &AtomicBool,
    place: super::door::Place,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (paths, primary, nodes, live) = (&remote.paths, &remote.primary, &remote.nodes, &remote.live);
    let fingerprint = peer_fingerprint(&stream).ok_or("it showed no key")?;
    let join_value = nypi_node::identity::join_value_server(&stream);
    let (read, mut write) = tokio::io::split(stream);
    let mut read = BufReader::new(read);
    let first = tokio::time::timeout(FIRST_WAIT, nypi_node::lines::read_line(&mut read, HELLO_BYTES)).await;
    let Ok(Ok(Some(line))) = first else { return Err("it said nothing".to_string()) };
    let hello: Hello = serde_json::from_str(&line).map_err(|_| "its first line was not a hello".to_string())?;

    let instance = nypi_mesh::instance::Instance::load(paths).unwrap_or_default();
    let epoch = instance.epoch.max(1);
    let peers = {
        let paths = paths.clone();
        pairing::blocking(move || Peers::open(&paths)).await
    };
    let known = peers.get(&fingerprint).filter(|peer| peer.kind == PeerKind::Machine);
    // What a machine says of epochs is read only now that its key is known to be an admitted
    // one, and moves the hub only with the hub key's own proof (decision D133).
    if known.is_some() {
        let shown = hello.proof.as_ref().is_some_and(|proof| remote.higher.shown(proof));
        if shown || (hello.epoch > epoch && hello.purpose != Purpose::Probe) {
            let reason = match shown {
                true => format!("this hub was replaced by one at epoch {}", hello.epoch),
                false => format!(
                    "this machine knows a hub at epoch {}, above this one's {epoch}, and has no proof of it",
                    hello.epoch
                ),
            };
            let refused = Answer::Refused { reason: reason.clone() };
            let _ = write_record(&mut write, &serde_json::to_string(&refused).unwrap_or_default()).await;
            let _ = tokio::io::AsyncWriteExt::shutdown(&mut write).await;
            if !shown {
                // A hub before D133 gave it no proof: that hub is asked itself, where this one
                // would meet it.
                remote.higher.ask_at_entry().await;
            }
            return Err(reason);
        }
    }
    let outcome: Result<Peer, String> = match (hello.purpose, known) {
        // The epoch is no secret (mDNS says it too), and nothing is registered.
        (Purpose::Probe, _) => {
            let answer = serde_json::to_string(&Answer::Hub { epoch }).unwrap_or_default();
            let _ = write_record(&mut write, &answer).await;
            let _ = tokio::io::AsyncWriteExt::shutdown(&mut write).await;
            return Ok(());
        }
        (Purpose::Leave, Some(peer)) => {
            let key = fingerprint.clone();
            let peers = pairing::blocking(move || {
                let _ = peers.remove_key(&key);
                peers
            })
            .await;
            live.close_unpaired(&peers);
            log(&format!("{} left", peer.name));
            let left = Answer::Refused { reason: "this machine left the hub".into() };
            let _ = write_record(&mut write, &serde_json::to_string(&left).unwrap_or_default()).await;
            let _ = tokio::io::AsyncWriteExt::shutdown(&mut write).await;
            return Ok(());
        }
        (Purpose::Talk, Some(peer)) if peer.trust != Trust::Personal => Err(format!(
            "{} was admitted as exec-only: it carries out calls, and cannot talk to the hub (talk to it from a \
             personal machine or on the board)",
            peer.name
        )),
        (Purpose::Standby | Purpose::Move | Purpose::Notice, Some(peer)) if peer.trust != Trust::Personal => Err(
            format!("{} was admitted as exec-only: the hub's state is never sent to it, nor moved there", peer.name),
        ),
        (Purpose::Move, Some(mut peer)) => {
            if hello.instance_id.is_empty() || (!peer.instance_id.is_empty() && peer.instance_id != hello.instance_id) {
                Err("this move requires the registered machine instance".into())
            } else {
                peer.instance_id = hello.instance_id.clone();
                Ok(peer)
            }
        }
        (_, Some(peer)) => Ok(peer),
        (Purpose::Join, None) => {
            let code =
                join_value.map(|value| nypi_node::identity::confirmation_code(&hub_key(paths), &fingerprint, &value));
            match code {
                Some(code) => admit(remote, &fingerprint, &hello, &from, &code, &mut read, &mut write).await,
                None => Err("no session value to make a code from".into()),
            }
        }
        (_, None) => Err("this machine is not admitted to this hub (nypi node up asks to join)".to_string()),
    };
    let peer = match outcome {
        Ok(peer) => peer,
        Err(reason) => {
            let refused = serde_json::to_string(&Answer::Refused { reason: reason.clone() }).unwrap_or_default();
            let _ = write_record(&mut write, &refused).await;
            // Said, then closed in order, so the machine reads the reason and not a broken link.
            let _ = tokio::io::AsyncWriteExt::shutdown(&mut write).await;
            return Err(reason);
        }
    };
    // An admitted machine's link takes no room from those still to say who they are.
    drop(place);
    // Registered before the welcome, so a removal from now on reaches this link.
    let record = LinkRecord {
        key: fingerprint.clone(),
        name: peer.name.clone(),
        purpose: hello.purpose,
        path: via,
        address: from.clone(),
        since: Utc::now().to_rfc3339(),
    };
    let (link, stop) = live.register(&fingerprint, Some(record));
    let welcome = Answer::Welcome {
        name: peer.name.clone(),
        trust: peer.trust,
        epoch,
        direct: remote.directions.now(),
        proof: nypi_mesh::epoch::prove_here(paths, epoch),
    };
    write_record(&mut write, &serde_json::to_string(&welcome).unwrap_or_default())
        .await
        .map_err(|error| error.to_string())?;
    let path = match via {
        Via::Direct => "directly",
        Via::Relayed => "through the relay",
    };
    log(&format!("{} ({}) linked {path} for {:?}", peer.name, peer.trust.label(), hello.purpose));
    match hello.purpose {
        // The node protocol, under the name it was admitted as: a node cannot say it is another
        // machine, and nothing it sends is read as a command.
        Purpose::Node => nodes.link_until(read, write, Some(&peer.name), Some(&fingerprint), stop.clone()).await,
        // Only a personal machine gets here (checked above): it talks as the user.
        Purpose::Talk => {
            let mut lines = Lines::new(read, MAX_RECORD);
            let first = match tokio::time::timeout(ATTACH_WAIT, lines.next_line()).await {
                Ok(Ok(Some(line))) => Some(line),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => {
                    unreadable(&mut write, &error).await;
                    None
                }
                Err(_) => Some(String::new()),
            };
            match first.as_deref().and_then(|line| Request::read(line).ok()).map(|request| request.command) {
                // One of the hub's own commands (decision D96): a personal machine only, and only
                // what the allowlist names; it never reaches the conversation.
                // A folder it names is on that machine, and nothing here.
                Some(Command::Admin { argv, input, cwd: _ }) => {
                    log(&format!("{} asks for nypi {}", peer.name, argv.first().cloned().unwrap_or_default()));
                    let context = AdminContext { nodes: Some(nodes.clone()), cwd: None, pool: primary.pool() };
                    let personal = peer.trust == Trust::Personal;
                    let answer = remote.admin.answer(paths, argv, input, context, personal);
                    tokio::select! {
                        _ = super::write_admin_answer(paths, answer, &mut lines, &mut write) => {}
                        _ = stop.cancelled() => {}
                    }
                    let _ = tokio::io::AsyncWriteExt::shutdown(&mut write).await;
                }
                _ if first.is_none() => {}
                _ => {
                    let first = first.filter(|line| !line.is_empty());
                    attach_from(primary.clone(), first, lines, write, Some(peer.name.clone()), Some(stop.clone())).await
                }
            }
        }
        // Only a personal machine gets here for these three (checked above).
        Purpose::Standby => {
            tokio::select! {
                _ = super::handover::serve_copy(remote, &mut read, &mut write, via) => {}
                _ = stop.cancelled() => {}
            }
        }
        Purpose::Move => {
            moving.store(true, Ordering::SeqCst);
            let moved = super::handover::move_out(remote, &peer, &fingerprint, &mut read, &mut write, via, &stop).await;
            if let Err(why) = moved {
                let refusal = nypi_mesh::standby::Said::Abandoned { reason: why.clone() };
                let _ = tokio::time::timeout(FIRST_WAIT, nypi_mesh::standby::say(&mut write, &refusal)).await;
                log(&format!("the move to {} did not happen: {why}", peer.name));
            }
        }
        Purpose::Notice => {
            let line = tokio::time::timeout(FIRST_WAIT, nypi_node::lines::read_line(&mut read, NOTICE_BYTES)).await;
            if let Ok(Ok(Some(line))) = line {
                let text: Value = serde_json::from_str(&line).unwrap_or_default();
                if let Some(text) = text["text"].as_str() {
                    tell(paths, &remote.told, &format!("From {}: {text}", peer.name)).await;
                }
            }
        }
        // A join of a key already admitted: the welcome was its answer.
        Purpose::Join | Purpose::Leave | Purpose::Probe => {}
    }
    live.forget(&fingerprint, link);
    Ok(())
}

fn hub_key(paths: &Paths) -> String {
    Identity::load_or_create(&paths.hub_key()).map(|key| key.fingerprint()).unwrap_or_default()
}

/// A join request as the record interfaces show (`join_request`).
pub(super) fn join_record(request: &pairing::JoinRequest) -> FromHub<RunEvent> {
    FromHub::JoinRequest(crate::records::JoinAsked {
        id: request.id.clone(),
        kind: match request.kind {
            PeerKind::Machine => "machine".into(),
            PeerKind::Browser => "browser".into(),
        },
        name: request.name.clone(),
        system: request.system.clone(),
        from: request.from.clone(),
        code: request.code.clone(),
        expires: request.expires.clone(),
        text: request.question(),
    })
}

/// A key the hub does not know asks to join (decision D93). An invite code admits it at once;
/// otherwise a request is recorded (within its limits), the user is asked wherever approvals go,
/// and this waits for their answer while the link stays open. Nothing here reaches the
/// conversation or wakes the Principal: a request is a notice.
#[allow(clippy::too_many_arguments)]
async fn admit<R, W>(
    remote: &Remote,
    fingerprint: &str,
    hello: &Hello,
    from: &str,
    code: &str,
    read: &mut BufReader<R>,
    write: &mut W,
) -> Result<Peer, String>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let name = nypi_mesh::instance::plain_name(&hello.name);
    let name = if name.is_empty() { "machine".to_string() } else { name };
    let peer = |name: String, trust: Trust| Peer {
        name,
        trust,
        instance_id: hello.instance_id.clone(),
        kind: PeerKind::Machine,
        system: hello.system.chars().take(120).collect(),
        ..Default::default()
    };
    let (paths, primary) = (&remote.paths, &remote.primary);
    if let Some(token) = hello.token.clone() {
        let (paths, key, invited) = (paths.clone(), fingerprint.to_string(), peer);
        let hello_peer = invited(String::new(), Trust::Personal);
        return pairing::blocking(move || match pairing::redeem(&paths, &token) {
            Some((name, trust)) => Peers::open(&paths).add(&key, Peer { name, trust, ..hello_peer }),
            None => Err("this invite code is unknown, used, or expired".to_string()),
        })
        .await;
    }
    let new = pairing::NewRequest {
        kind: PeerKind::Machine,
        name: name.clone(),
        system: hello.system.chars().take(120).collect(),
        from: from.to_string(),
        code: code.to_string(),
        key: fingerprint.to_string(),
        instance_id: hello.instance_id.clone(),
    };
    let request = {
        let paths = paths.clone();
        pairing::blocking(move || pairing::open_request(&paths, new)).await
    };
    let request = match request {
        Ok(request) => request,
        Err(refusal) => {
            if refusal.tell_user {
                let text = "Join requests are being refused until tomorrow: more came today than NyPi takes. If you \
                            did not ask for them, someone else is trying the entry.";
                tell(paths, &remote.told, text).await;
            }
            return Err(refusal.reason);
        }
    };
    log(&format!("join request from {from}: {name}"));
    primary.thread().hub.broadcast(join_record(&request));
    tell(paths, &remote.told, &request.question()).await;
    let waiting = Answer::Waiting { expires: request.expires.clone() };
    write_record(write, &serde_json::to_string(&waiting).unwrap_or_default()).await.map_err(|e| e.to_string())?;
    let devices = pairing::Devices::of(paths);
    let forget = |paths: &Paths, id: &str| {
        let (paths, id) = (paths.clone(), id.to_string());
        pairing::blocking(move || pairing::forget_request(&paths, &id))
    };
    let answer = loop {
        let change = devices.next_change();
        // Read from the file each time: the answer, and the expiry, are what it says now.
        match pairing::request(paths, &request.id) {
            Some(now) if now.answer.is_some() => break now.answer,
            Some(now) if expired(&now.expires) => break None,
            Some(_) => {}
            None => break None,
        }
        tokio::select! {
            // Every answer is given in this process (the board, the conversation's `/admit`,
            // `nypi devices admit`, which the hub runs, decision D153) and wakes this at once;
            // the slow look is for the request's expiry.
            _ = pairing::Devices::wait(change, REGISTER_CHECK) => {}
            // The machine gave up (Ctrl-C), or says what a waiting machine never says: nothing
            // more to wait for.
            why = went_away(read) => {
                forget(paths, &request.id).await;
                return Err(why.into());
            }
        }
    };
    forget(paths, &request.id).await;
    primary.thread().hub.broadcast(FromHub::JoinResolved { id: request.id.clone() });
    match answer {
        Some(JoinAnswer::Admit { trust }) => {
            let (paths, key, admitted) = (paths.clone(), fingerprint.to_string(), peer(name, trust));
            let admitted = pairing::blocking(move || Peers::open(&paths).add(&key, admitted)).await?;
            log(&format!("{} admitted as {}", admitted.name, trust.label()));
            Ok(admitted)
        }
        Some(JoinAnswer::Refuse) => Err("the user refused this machine".into()),
        None => Err(format!("nobody answered within {} minutes", pairing::REQUEST_MINUTES)),
    }
}

/// The most a machine waiting for the user's answer may send before it is turned away: it has
/// nothing to say until it is answered, so anything is a stray byte at most.
const WAITING_BYTES: usize = 4096;

/// Whether a machine waiting to be admitted went away: it ends with the link (closed or broken),
/// or once it has sent more than `WAITING_BYTES`. The link is not yet admitted, so what comes is
/// read into a small buffer and dropped, never kept: a line with no end must not grow the hub's
/// memory. Each read is cancel-safe, so the wait for the answer may drop this at any point.
async fn went_away<R: AsyncRead + Unpin>(read: &mut R) -> &'static str {
    let mut scratch = [0u8; 512];
    let mut heard = 0usize;
    loop {
        match tokio::io::AsyncReadExt::read(read, &mut scratch).await {
            Ok(0) | Err(_) => return "the machine went away before an answer",
            Ok(count) => {
                heard += count;
                if heard > WAITING_BYTES {
                    return "the machine kept sending while it waited for an answer";
                }
            }
        }
    }
}

fn expired(expires: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(expires).map_or(true, |expires| chrono::Utc::now() > expires)
}

/// Tell the user through the outbox, and the channels the hub runs.
pub(super) async fn tell(paths: &Paths, told: &Notifier, text: &str) {
    let notice = crate::notify::Notice {
        source: "devices",
        level: nypi_core::inspector::AlertLevel::Warning,
        text,
        task: None,
        shown_in: None,
    };
    crate::notify::post(paths, Some(told), notice).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decision D132: a machine waiting to be admitted that streams bytes with no line's end is
    /// turned away once it has sent a little, and what it sends is never kept: the probe stops
    /// reading at once, so the sender stalls on a full pipe instead of filling the hub's memory.
    #[tokio::test]
    async fn a_waiting_machine_that_streams_without_end_is_turned_away_and_nothing_is_kept() {
        let (hub, mut machine) = tokio::io::duplex(1024);
        let streaming = tokio::spawn(async move {
            let chunk = vec![b'x'; 64 * 1024];
            let mut sent = 0usize;
            // Eight megabytes and no newline, unless the hub stops reading.
            while sent < 8 << 20 {
                if tokio::io::AsyncWriteExt::write_all(&mut machine, &chunk).await.is_err() {
                    break;
                }
                sent += chunk.len();
            }
            sent
        });
        let mut read = BufReader::new(hub);
        let why = tokio::time::timeout(Duration::from_secs(5), went_away(&mut read)).await.expect("not hung");
        assert!(why.contains("kept sending"), "{why}");
        // The hub read only what fits its bound (and the pipe's buffers); the rest never left.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!streaming.is_finished(), "the stream was not drained into memory");
        drop(read);
        assert!(streaming.await.unwrap() < 8 << 20, "the sender stopped with the link");
    }

    /// The machine giving up (its link closed) is seen at once; a few stray bytes before do not
    /// count against it.
    #[tokio::test]
    async fn a_waiting_machine_that_closes_its_link_went_away() {
        let (hub, mut machine) = tokio::io::duplex(1024);
        tokio::io::AsyncWriteExt::write_all(&mut machine, b"\n\n").await.unwrap();
        drop(machine);
        let mut read = BufReader::new(hub);
        let why = tokio::time::timeout(Duration::from_secs(5), went_away(&mut read)).await.expect("not hung");
        assert!(why.contains("went away"), "{why}");
    }

    /// `run/links.json` is written whole under one lock: links registered and forgotten from
    /// many threads at once always leave a file that reads, and that says what is up at the end.
    #[test]
    fn the_links_file_is_written_whole_whatever_changes_at_once() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let live = Arc::new(LivePeers::recorded(&paths));
        let record = |n: usize| LinkRecord {
            key: format!("k{n}"),
            name: format!("machine-{n}"),
            purpose: Purpose::Node,
            path: Via::Direct,
            address: "192.0.2.1:1".into(),
            since: "2026-12-01T00:00:00Z".into(),
        };
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let live = live.clone();
                std::thread::spawn(move || {
                    for round in 0..20 {
                        let (id, _) = live.register(&format!("k{n}"), Some(record(n)));
                        if round < 19 {
                            live.forget(&format!("k{n}"), id);
                        }
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let up = links_up(&paths);
        assert_eq!(up.len(), 8, "each machine's last link is up: {up:?}");
    }
}
