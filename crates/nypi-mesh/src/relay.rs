//! The relay (`nypi relay run`, decision D94): a plain HTTP/1.1 and WebSocket server behind the
//! entry. Cloudflare (its proxy or a Tunnel) or a reverse proxy serves the entry's certificate
//! and passes requests here, so the machine it runs on needs no public port of its own and its
//! address can stay hidden. Three paths:
//!
//! - `GET /_nypi/hub`: the hub's control connection. The relay sends a random challenge; the hub
//!   signs it, with its epoch and instance id, with the hub key. The relay takes only the key
//!   `relay.hubKey` names (or, without one, the first to register), and tells the hub the address
//!   it sees it come from.
//! - `GET /_nypi/link`: a machine's link. The relay asks the hub, over the control connection, to
//!   open a WebSocket of its own to `/_nypi/data/<id>` with a one-time token, and passes binary
//!   frames between the two. What the frames carry is TLS between the machine's key and the
//!   hub's: the relay cannot read it, and does not look.
//! - Any other path: a browser, for the board. The relay asks the hub for a data WebSocket of
//!   kind `board` and passes the request and the streamed answer (server-sent events included,
//!   unbuffered) to the hub, which hands them in process to the board it hosts
//!   (`HostedBoard::serve_public`, decision D127).
//!
//! The relay keeps one small file (`relay/state.json`, written whole): the hub key it takes, the
//! epoch, and the instance registered at that epoch. Nothing in it is secret. Its limits:
//! connections per address per minute (registrations of a hub and machines' links and browsers
//! alike), registrations being proven at once, connections waiting for the hub, the size of a
//! request it holds, and `maxKbpsPerLink`. With no hub registered it refuses links and answers
//! browsers 503.
//!
//! Nothing here waits on a peer for ever (decision D134): connections whose request has not come
//! are few and timed; on a joined pair the relay pings both ends itself, so a quiet link stays up
//! (through a proxy that drops idle ones too) while an end that answers nothing is given up after
//! `QUIET`; and when one end is done, the other has `DRAIN` to finish what it was saying.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use nypi_vault::home::Paths;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::epoch::EpochProof;
use crate::ws::{self, Head, Message};

pub const HUB_PATH: &str = "/_nypi/hub";
pub const DATA_PATH: &str = "/_nypi/data/";
pub const TOKEN_HEADER: &str = "X-NyPi-Token";
/// The browser's address, as the relay saw it, on a request passed to the board.
pub const CLIENT_HEADER: &str = "X-NyPi-Client";
/// How long a connection waits for the hub's data connection.
const DATA_WAIT: Duration = Duration::from_secs(10);
/// How long a request's head may take to arrive.
const HEAD_WAIT: Duration = Duration::from_secs(15);
/// Control connections proving the hub key at once. A hub registers rarely; anyone can open the
/// path, and each holds a challenge for up to ten seconds, so a crowd of them is refused.
const REGISTERING_AT_ONCE: usize = 4;
/// The largest request body passed to the board.
const MAX_BODY: usize = 1 << 20;
/// Both ends of the control connection say something this often; one silent for three times as
/// long is gone.
const PING_EVERY: Duration = Duration::from_secs(25);
/// How long an end of a joined pair may say nothing, or take nothing, though pinged all the while.
const QUIET: Duration = Duration::from_secs(3 * 25);
/// How long one end has to finish what it was saying once the other is done.
const DRAIN: Duration = Duration::from_secs(30);
/// Connections whose request head has not come yet, at once: they cost their sender nothing and
/// the relay a descriptor each, and no address is known to count them by before the head is read.
const HEADS_AT_ONCE: usize = 128;
/// Messages to the hub waiting on its control connection. A hub that takes none is not asked more.
const CONTROL_QUEUE: usize = 256;

type Socket = (ws::Reader<BufReader<OwnedReadHalf>>, ws::Writer<OwnedWriteHalf>);

/// What the relay keeps across restarts (decision D94; the epoch rules are decision D95's).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    pub hub_key: Option<String>,
    pub epoch: u64,
    pub instance_id: String,
    /// The hub key's proof of `epoch` (decision D133), shown to a hub refused for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof: Option<EpochProof>,
}

/// The control connection's messages, as JSON in text frames.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Control {
    /// Relay to hub, first: sign this.
    Challenge { nonce: String },
    /// Hub to relay: the hub key's public half, and its signature of `registration`.
    /// `proof` is the key's proof of the epoch, for the relay to show a hub it refuses later.
    Register {
        public_key: String,
        epoch: u64,
        instance_id: String,
        signature: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<EpochProof>,
    },
    /// Relay to hub: taken; `seen` is the address the hub came from, and `max_kbps_per_link` the
    /// rate one link may take here (a standby copy takes at most half of it).
    Registered {
        seen: String,
        #[serde(default)]
        max_kbps_per_link: u64,
    },
    /// Relay to hub: not taken; `epoch` when another hub holds a higher one (decision D95), with
    /// that hub's proof of it when it gave one. The relay's word alone moves no hub (decision D133).
    Refused {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<EpochProof>,
    },
    /// Relay to hub: open `/_nypi/data/<id>` with `token`, for a `link` or a `board` request
    /// from `from`.
    Open { id: String, token: String, kind: String, from: String },
}

/// What the hub signs: the relay's challenge, its epoch, and its instance id.
pub fn registration(nonce: &str, epoch: u64, instance_id: &str) -> Vec<u8> {
    format!("nypi relay registration\n{nonce}\n{epoch}\n{instance_id}").into_bytes()
}

struct Waiting {
    token: String,
    socket: oneshot::Sender<Socket>,
}

struct HubLink {
    number: u64,
    say: mpsc::Sender<Message>,
    gone: CancellationToken,
}

/// What the relay is told of its settings (`relay` in `settings.json`, which the runtime's
/// settings read; `nypi_hub::mesh::relay` hands them over).
#[derive(Clone, Debug, PartialEq)]
pub struct RelayConfig {
    pub listen: String,
    /// The fingerprint of the only hub key the relay takes. None: the first hub to register
    /// claims the relay.
    pub hub_key: Option<String>,
    /// The most one relayed link may carry, in kilobits per second each way; 0 for no limit.
    pub max_kbps_per_link: u64,
    /// Take the client's address from what the proxy in front says. It is believed only from a
    /// connection on loopback, where that proxy is (decision D99).
    pub trust_proxy: bool,
    /// The one header the proxy sets the client's address in. None: the first of
    /// `CF-Connecting-IP`, `X-Real-IP`, and the last address of `X-Forwarded-For`.
    pub trusted_header: Option<String>,
    /// New connections one address may open in a minute.
    pub per_ip_per_minute: u32,
    /// Connections waiting for the hub to answer them, at most.
    pub max_waiting: usize,
}

/// A running relay.
pub struct Relay {
    settings: RelayConfig,
    state_file: PathBuf,
    state: Mutex<State>,
    hub: Mutex<Option<HubLink>>,
    waiting: Mutex<HashMap<String, Waiting>>,
    per_address: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    registering: Arc<tokio::sync::Semaphore>,
    heads: Arc<tokio::sync::Semaphore>,
    next: AtomicU64,
    /// Data connections the hub opened, for tests and the log: how much went through here.
    pub carried: AtomicU64,
    /// Machines' links joined to the hub now.
    links_open: AtomicU64,
}

/// Counts one open link, until it is dropped, however the link ended.
struct OpenLink<'a>(&'a AtomicU64);

impl<'a> OpenLink<'a> {
    fn count(open: &'a AtomicU64) -> OpenLink<'a> {
        open.fetch_add(1, Ordering::SeqCst);
        OpenLink(open)
    }
}

impl Drop for OpenLink<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Random bytes as hex, for a challenge, a waiting connection's id, and its one-time token. The
/// system's random source failing is not survivable here: zeros would be a token anyone knows.
fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut buffer)
        .expect("the system's random source failed");
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn log(text: &str) {
    eprintln!("[{}] relay: {text}", chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
}

impl Relay {
    pub fn new(paths: &Paths, settings: RelayConfig) -> Arc<Relay> {
        let state_file = paths.relay_state();
        let state: State = std::fs::read_to_string(&state_file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Arc::new(Relay {
            settings,
            state_file,
            state: Mutex::new(state),
            hub: Mutex::default(),
            waiting: Mutex::default(),
            per_address: Mutex::default(),
            registering: Arc::new(tokio::sync::Semaphore::new(REGISTERING_AT_ONCE)),
            heads: Arc::new(tokio::sync::Semaphore::new(HEADS_AT_ONCE)),
            next: AtomicU64::new(1),
            carried: AtomicU64::new(0),
            links_open: AtomicU64::new(0),
        })
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    /// How many machines' links are joined to the hub now.
    pub fn links_open(&self) -> u64 {
        self.links_open.load(Ordering::SeqCst)
    }

    pub fn has_hub(&self) -> bool {
        self.hub.lock().unwrap().is_some()
    }

    /// Written whole and renamed: a relay stopped mid-write still finds the epoch it held, never
    /// an empty file that would let a lower epoch in.
    fn save(&self, state: &State) {
        if let Some(dir) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_vec_pretty(state)
            && let Err(error) = nypi_vault::atomic::write(&self.state_file, &text)
        {
            log(&format!("the relay's state was not saved: {error}"));
        }
    }

    /// The client's address: what Cloudflare or the proxy says when they are trusted, else the
    /// connection's.
    /// Decision D99: the headers are believed only when the connection comes from loopback, where
    /// Nginx, Caddy, or `cloudflared` runs; from anywhere else a client could write them itself.
    /// A list's last address is the one the proxy added, so one a client put first is never
    /// taken.
    pub(crate) fn client(&self, head: &Head, peer: SocketAddr) -> IpAddr {
        if !self.settings.trust_proxy || !peer.ip().is_loopback() {
            return peer.ip();
        }
        let last = |value: &str| value.rsplit(',').find_map(|address| address.trim().parse::<IpAddr>().ok());
        let said = match self.settings.trusted_header.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
            Some(name) => head.get(name).and_then(last),
            None => head
                .get("cf-connecting-ip")
                .and_then(last)
                .or_else(|| head.get("x-real-ip").and_then(last))
                .or_else(|| head.get("x-forwarded-for").and_then(last)),
        };
        said.unwrap_or(peer.ip())
    }

    /// One more connection from `address`, within the limit per minute.
    fn within_rate(&self, address: IpAddr) -> bool {
        let now = Instant::now();
        let mut table = self.per_address.lock().unwrap();
        if table.len() > 10_000 {
            table.retain(|_, times| {
                times.back().is_some_and(|last| now.duration_since(*last) < Duration::from_secs(60))
            });
        }
        let times = table.entry(address).or_default();
        while times.front().is_some_and(|first| now.duration_since(*first) >= Duration::from_secs(60)) {
            times.pop_front();
        }
        if times.len() >= self.settings.per_ip_per_minute as usize {
            return false;
        }
        times.push_back(now);
        true
    }

    /// The connection waiting under `id`, when the request `head` carries its one-time token.
    fn claim(&self, id: &str, head: &Head) -> Option<Waiting> {
        let mut table = self.waiting.lock().unwrap();
        let token = head.get(TOKEN_HEADER).unwrap_or_default();
        table.get(id).is_some_and(|waiting| same(token, &waiting.token)).then(|| table.remove(id))?
    }

    fn bytes_per_second(&self) -> u64 {
        self.settings.max_kbps_per_link * 1000 / 8
    }

    /// Ask the hub for a data connection of `kind` for a client at `from`; the socket, or None.
    async fn data_connection(&self, kind: &str, from: IpAddr) -> Option<Socket> {
        let say = self.hub.lock().unwrap().as_ref().map(|hub| hub.say.clone())?;
        let (id, token) = (random_hex(12), random_hex(24));
        let (socket, arrives) = oneshot::channel();
        {
            let mut waiting = self.waiting.lock().unwrap();
            if waiting.len() >= self.settings.max_waiting {
                return None;
            }
            waiting.insert(id.clone(), Waiting { token: token.clone(), socket });
        }
        let open = Control::Open { id: id.clone(), token, kind: kind.to_string(), from: from.to_string() };
        let socket = match say.try_send(Message::Text(serde_json::to_string(&open).unwrap_or_default())) {
            Ok(()) => tokio::time::timeout(DATA_WAIT, arrives).await.ok().and_then(Result::ok),
            Err(_) => None,
        };
        self.waiting.lock().unwrap().remove(&id);
        if socket.is_some() {
            self.carried.fetch_add(1, Ordering::SeqCst);
        }
        socket
    }
}

/// What a running relay says of itself (`run/relay.json`, decision D126).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayStatus {
    pub pid: u32,
    pub started: String,
    pub listen: String,
}

impl nypi_vault::process_status::ProcessRecord for RelayStatus {
    fn pid(&self) -> u32 {
        self.pid
    }
}

fn status_file(paths: &Paths) -> nypi_vault::process_status::ProcessStatus<RelayStatus> {
    nypi_vault::process_status::ProcessStatus::at(paths.home.join("run").join("relay.json"))
}

/// The bare pid a relay of before decision D126 wrote: what an upgraded supervisor still has to
/// stop once.
fn legacy_pid_file(paths: &Paths) -> PathBuf {
    paths.home.join("run").join("relay.pid")
}

/// The running relay's process, if one runs.
pub fn running(paths: &Paths) -> Option<u32> {
    if let Some(status) = status_file(paths).running() {
        return Some(status.pid);
    }
    let pid: u32 = std::fs::read_to_string(legacy_pid_file(paths)).ok()?.trim().parse().ok()?;
    nypi_vault::process_status::process_alive(pid).then_some(pid)
}

/// `nypi relay run`: the relay in the foreground, with this machine's settings.
pub async fn run(paths: &Paths, settings: RelayConfig) -> anyhow::Result<i32> {
    let listener =
        tokio::net::TcpListener::bind(&settings.listen).await.map_err(|error| bind_error(&settings.listen, error))?;
    let status = status_file(paths);
    status.write(&RelayStatus {
        pid: std::process::id(),
        started: nypi_vault::process_status::now_stamp(),
        listen: settings.listen.clone(),
    })?;
    let relay = Relay::new(paths, settings.clone());
    match settings.hub_key.as_deref().or(relay.state().hub_key.as_deref()) {
        Some(key) => log(&format!("listening on {}, for the hub key {key}", settings.listen)),
        None => log(&format!("listening on {}; the first hub to register claims this relay", settings.listen)),
    }
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        _ = serve(listener, relay) => {}
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    log("stopped");
    status.remove_own();
    Ok(0)
}

/// What to say when the relay's address cannot be opened.
pub fn bind_error(listen: &str, error: std::io::Error) -> anyhow::Error {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        anyhow::anyhow!(
            "{listen} could not be opened: a port below 1024 needs `sudo setcap cap_net_bind_service=+ep ~/.nypi/bin/nypi` on Linux; the relay is meant to listen on 127.0.0.1:7682 behind Cloudflare Tunnel or a reverse proxy"
        )
    } else {
        anyhow::anyhow!("{listen} could not be opened: {error}")
    }
}

/// Take connections on `listener` until dropped.
pub async fn serve(listener: tokio::net::TcpListener, relay: Arc<Relay>) {
    loop {
        let (stream, peer) = nypi_node::accept::accepted(|| listener.accept()).await;
        let Ok(head) = relay.heads.clone().try_acquire_owned() else { continue };
        stream.set_nodelay(true).ok();
        let relay = relay.clone();
        tokio::spawn(async move { connection(relay, stream, peer, head).await });
    }
}

async fn answer(write: &mut OwnedWriteHalf, status: u16, reason: &str, text: &str) {
    let _ = write.write_all(&ws::plain_response(status, reason, text)).await;
    let _ = write.shutdown().await;
}

async fn connection(
    relay: Arc<Relay>,
    stream: TcpStream,
    peer: SocketAddr,
    arriving: tokio::sync::OwnedSemaphorePermit,
) {
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let Ok(Ok(Some(head))) = tokio::time::timeout(HEAD_WAIT, ws::read_head(&mut read, true)).await else {
        return answer(&mut write, 400, "Bad Request", "").await;
    };
    drop(arriving);
    let client = relay.client(&head, peer);
    let path = head.path.split('?').next().unwrap_or_default().to_string();
    if path == HUB_PATH && head.is_upgrade() {
        if !relay.within_rate(client) {
            return answer(&mut write, 429, "Too Many Requests", "").await;
        }
        let Ok(proving) = relay.registering.clone().try_acquire_owned() else {
            return answer(&mut write, 503, "Service Unavailable", "").await;
        };
        return control(relay, head, read, write, client, proving).await;
    }
    if let Some(id) = path.strip_prefix(DATA_PATH)
        && head.is_upgrade()
    {
        // The hub's own data connections are not counted: each was asked for by a client that was,
        // and they all come from the hub's one address, often the one its browsers come from too.
        // Whoever names no waiting connection, or not its token, is guessing, and is.
        return match relay.claim(id, &head) {
            Some(waiting) => data(waiting, head, read, write).await,
            None if relay.within_rate(client) => answer(&mut write, 404, "Not Found", "").await,
            None => answer(&mut write, 429, "Too Many Requests", "").await,
        };
    }
    if !relay.within_rate(client) {
        return answer(&mut write, 429, "Too Many Requests", "Too many connections from this address; try later.\n")
            .await;
    }
    if path == crate::pairing::LINK_PATH && head.is_upgrade() {
        return link(relay, head, read, write, client).await;
    }
    if path.starts_with("/_nypi/") {
        return answer(&mut write, 404, "Not Found", "").await;
    }
    board(relay, head, read, write, client).await;
}

/// The hub's control connection.
async fn control(
    relay: Arc<Relay>,
    head: Head,
    read: BufReader<OwnedReadHalf>,
    mut write: OwnedWriteHalf,
    seen: IpAddr,
    proving: tokio::sync::OwnedSemaphorePermit,
) {
    if write.write_all(&ws::upgrade_response(&head)).await.is_err() {
        return;
    }
    let (mut reader, mut writer) = (ws::Reader::new(read), ws::Writer::new(write, false));
    let nonce = random_hex(32);
    let challenge = serde_json::to_string(&Control::Challenge { nonce: nonce.clone() }).unwrap_or_default();
    if writer.send(&Message::Text(challenge)).await.is_err() {
        return;
    }
    let said = tokio::time::timeout(Duration::from_secs(10), reader.next()).await;
    let Ok(Ok(Some(Message::Text(text)))) = said else { return };
    let decision = match serde_json::from_str::<Control>(&text) {
        Ok(Control::Register { public_key, epoch, instance_id, signature, proof }) => {
            accept(&relay, &nonce, &public_key, epoch, &instance_id, &signature, proof)
        }
        _ => Err(("the first message was not a registration".to_string(), None)),
    };
    drop(proving);
    if let Err((reason, epoch)) = decision {
        log(&format!("refused a hub from {seen}: {reason}"));
        let proof = epoch.and_then(|epoch| relay.state().proof.filter(|proof| proof.epoch == epoch));
        let refused = serde_json::to_string(&Control::Refused { reason, epoch, proof }).unwrap_or_default();
        let _ = writer.send(&Message::Text(refused)).await;
        let _ = writer.send(&Message::Close).await;
        return;
    }
    let max_kbps_per_link = relay.settings.max_kbps_per_link;
    let registered =
        serde_json::to_string(&Control::Registered { seen: seen.to_string(), max_kbps_per_link }).unwrap_or_default();
    if writer.send(&Message::Text(registered)).await.is_err() {
        return;
    }
    let (say, mut said) = mpsc::channel::<Message>(CONTROL_QUEUE);
    let gone = CancellationToken::new();
    let number = relay.next.fetch_add(1, Ordering::SeqCst);
    // A new registration takes the place of the one before: that hub is gone, or moved.
    if let Some(earlier) = relay.hub.lock().unwrap().replace(HubLink { number, say: say.clone(), gone: gone.clone() }) {
        earlier.gone.cancel();
    }
    log(&format!("a hub registered from {seen}"));
    let mut writing = tokio::spawn({
        let gone = gone.clone();
        async move {
            let mut pings = tokio::time::interval(PING_EVERY);
            loop {
                let message = tokio::select! {
                    Some(message) = said.recv() => message,
                    _ = pings.tick() => Message::Ping(Vec::new()),
                    _ = gone.cancelled() => Message::Close,
                };
                let closing = message == Message::Close;
                if !within(QUIET, writer.send(&message)).await || closing {
                    break;
                }
            }
            writer.shutdown().await;
        }
    });
    loop {
        let heard = tokio::select! {
            heard = tokio::time::timeout(PING_EVERY * 3, reader.next()) => heard,
            _ = gone.cancelled() => break,
        };
        match heard {
            Ok(Ok(Some(Message::Ping(bytes)))) => {
                // One that does not fit is left out: what waits says as much.
                let _ = say.try_send(Message::Pong(bytes));
            }
            Ok(Ok(Some(Message::Close) | None)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(Some(_))) => {}
        }
    }
    gone.cancel();
    if tokio::time::timeout(Duration::from_secs(5), &mut writing).await.is_err() {
        writing.abort();
    }
    let mut hub = relay.hub.lock().unwrap();
    if hub.as_ref().is_some_and(|hub| hub.number == number) {
        *hub = None;
        log("the hub's control connection closed");
    }
}

/// Whether a registration is taken (decisions D94, D95): the signature is the hub key's, the
/// key is the one this relay takes, and the epoch is above the one it holds, or the same from
/// the instance registered at it. Exactly one hub: one at a lower epoch is refused, and told the
/// epoch that holds the entry.
fn accept(
    relay: &Relay,
    nonce: &str,
    public_key: &str,
    epoch: u64,
    instance_id: &str,
    signature: &str,
    proof: Option<EpochProof>,
) -> Result<(), (String, Option<u64>)> {
    let decode = |text: &str| base64::engine::general_purpose::STANDARD.decode(text).ok();
    let (Some(public_key), Some(signature)) = (decode(public_key), decode(signature)) else {
        return Err(("the registration did not decode".into(), None));
    };
    let fingerprint = nypi_node::identity::key_fingerprint(&public_key);
    let message = registration(nonce, epoch, instance_id);
    if !nypi_node::identity::verify(&fingerprint, &public_key, &message, &signature) {
        return Err(("the signature is not the key's".into(), None));
    }
    let mut state = relay.state.lock().unwrap();
    let pinned = relay.settings.hub_key.clone().or_else(|| state.hub_key.clone());
    match pinned {
        Some(pinned) if !same(&pinned.to_ascii_lowercase(), &fingerprint) => {
            return Err((format!("this relay takes the hub key {pinned} only"), None));
        }
        Some(_) => {}
        None => log(&format!("claimed by the hub key {fingerprint}: compare it with what `nypi hub up` showed")),
    }
    let held = state.epoch;
    let other_instance = !state.instance_id.is_empty() && state.instance_id != instance_id;
    if epoch < held || (epoch == held && other_instance) {
        return Err((format!("a hub at epoch {held} holds this entry"), Some(held)));
    }
    let proof =
        proof.filter(|proof| crate::epoch::check(&fingerprint, proof).is_some_and(|proven| proven.get() == epoch));
    let next = State { hub_key: Some(fingerprint), epoch, instance_id: instance_id.to_string(), proof };
    if next != *state {
        relay.save(&next);
        *state = next;
    }
    Ok(())
}

/// The hub's data connection, for the connection that waited for it.
async fn data(waiting: Waiting, head: Head, read: BufReader<OwnedReadHalf>, mut write: OwnedWriteHalf) {
    if write.write_all(&ws::upgrade_response(&head)).await.is_err() {
        return;
    }
    let _ = waiting.socket.send((ws::Reader::new(read), ws::Writer::new(write, false)));
}

/// Whether `sending` was done within `limit`: a peer that takes nothing is as gone as one that
/// closed.
async fn within(limit: Duration, sending: impl Future<Output = std::io::Result<()>>) -> bool {
    matches!(tokio::time::timeout(limit, sending).await, Ok(Ok(())))
}

/// At most `rate` bytes a second through one direction of one link; 0 for no limit.
struct Pace {
    rate: u64,
    free_at: Instant,
}

impl Pace {
    fn new(rate: u64) -> Pace {
        Pace { rate, free_at: Instant::now() }
    }

    async fn carry(&mut self, bytes: usize) {
        if self.rate == 0 {
            return;
        }
        let now = Instant::now();
        let start = self.free_at.max(now);
        self.free_at = start + Duration::from_secs_f64(bytes as f64 / self.rate as f64);
        // A quarter second of bytes may go at once; past that, wait.
        if self.free_at > now + Duration::from_millis(250) {
            tokio::time::sleep_until(self.free_at - Duration::from_millis(250)).await;
        }
    }
}

/// A writer that its own direction, the pongs, and the relay's pings share, one frame at a time.
type Shared<W> = tokio::sync::Mutex<ws::Writer<W>>;

/// How a joined pair is kept and given up.
#[derive(Clone, Copy)]
struct Waits {
    ping: Duration,
    quiet: Duration,
    drain: Duration,
}

const WAITS: Waits = Waits { ping: PING_EVERY, quiet: QUIET, drain: DRAIN };

/// Send a ping or a pong unless the writer is busy: it is then sending something already, which
/// says as much, and waiting for it here would make one direction wait on the other.
async fn say_if_free<W: tokio::io::AsyncWrite + Unpin>(to: &Shared<W>, message: Message, quiet: Duration) {
    if let Ok(mut to) = to.try_lock() {
        let _ = within(quiet, to.send(&message)).await;
    }
}

/// Pass binary frames from one WebSocket to the other until either is done: a close, an end, an
/// end that went quiet, or a text frame, which no link of NyPi's has. Pings are answered here and
/// pongs end here: each is about one of the two connections, and the relay's own ends must not
/// depend on how quickly the far one answers. Every frame counts toward the rate.
async fn pass<R, B, W>(from: &mut ws::Reader<R>, back: &Shared<B>, to: &Shared<W>, mut pace: Pace, quiet: Duration)
where
    R: tokio::io::AsyncRead + Unpin,
    B: tokio::io::AsyncWrite + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    while let Ok(Ok(Some(message))) = tokio::time::timeout(quiet, from.next()).await {
        match message {
            Message::Binary(bytes) => {
                pace.carry(bytes.len()).await;
                if !within(quiet, async { to.lock().await.send(&Message::Binary(bytes)).await }).await {
                    break;
                }
            }
            Message::Ping(bytes) => {
                pace.carry(CONTROL_FRAME).await;
                say_if_free(back, Message::Pong(bytes), quiet).await;
            }
            Message::Pong(_) => pace.carry(CONTROL_FRAME).await,
            Message::Text(_) | Message::Close => break,
        }
    }
    let closing = async {
        let mut to = to.lock().await;
        let _ = to.send(&Message::Close).await;
        to.shutdown().await;
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), closing).await;
}

/// What a ping or pong counts as: about the most one is on the wire.
const CONTROL_FRAME: usize = 128;

/// Join two WebSockets until both are done, or one is and the other had its time to finish.
async fn join<R1, W1, R2, W2>(
    (mut near_reader, near_writer): (ws::Reader<R1>, ws::Writer<W1>),
    (mut far_reader, far_writer): (ws::Reader<R2>, ws::Writer<W2>),
    rate: u64,
    waits: Waits,
) where
    R1: tokio::io::AsyncRead + Unpin,
    W1: tokio::io::AsyncWrite + Unpin,
    R2: tokio::io::AsyncRead + Unpin,
    W2: tokio::io::AsyncWrite + Unpin,
{
    let (near, far) = (Shared::new(near_writer), Shared::new(far_writer));
    let pinging = async {
        loop {
            tokio::time::sleep(waits.ping).await;
            say_if_free(&near, Message::Ping(Vec::new()), waits.quiet).await;
            say_if_free(&far, Message::Ping(Vec::new()), waits.quiet).await;
        }
    };
    let passing = async {
        let out = pass(&mut near_reader, &near, &far, Pace::new(rate), waits.quiet);
        let back = pass(&mut far_reader, &far, &near, Pace::new(rate), waits.quiet);
        tokio::pin!(out, back);
        tokio::select! {
            _ = &mut out => drop(tokio::time::timeout(waits.drain, back).await),
            _ = &mut back => drop(tokio::time::timeout(waits.drain, out).await),
        }
    };
    tokio::select! {
        _ = passing => {}
        _ = pinging => {}
    }
}

/// A machine's link: joined to a data connection of the hub's, frames passed both ways, unread.
async fn link(relay: Arc<Relay>, head: Head, read: BufReader<OwnedReadHalf>, mut write: OwnedWriteHalf, from: IpAddr) {
    if !relay.has_hub() {
        return answer(&mut write, 503, "Service Unavailable", "No hub is registered at this entry.\n").await;
    }
    let Some(hub) = relay.data_connection("link", from).await else {
        return answer(&mut write, 503, "Service Unavailable", "The hub did not answer.\n").await;
    };
    if write.write_all(&ws::upgrade_response(&head)).await.is_err() {
        return;
    }
    let _open = OpenLink::count(&relay.links_open);
    let machine = (ws::Reader::new(read), ws::Writer::new(write, false));
    join(machine, hub, relay.bytes_per_second(), WAITS).await;
}

/// Send `bytes` as binary frames of at most `ws::PIECE` each. The hub reads a board connection
/// as a byte stream, so pieces lose nothing; one frame would not do, since a request head and a
/// body of `MAX_BODY` together pass `ws::MAX_MESSAGE`, which the hub's reader refuses.
async fn send_in_pieces<W: tokio::io::AsyncWrite + Unpin>(to: &mut ws::Writer<W>, bytes: &[u8]) -> std::io::Result<()> {
    for piece in bytes.chunks(ws::PIECE) {
        to.send(&Message::Binary(piece.to_vec())).await?;
    }
    Ok(())
}

const NO_HUB: &str = "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\"><title>NyPi</title><body style=\"font:16px system-ui;margin:3em auto;max-width:32em;padding:0 1em\"><h1>The hub is not here</h1><p>No NyPi hub is registered at this entry right now. If it is yours, start it with <code>nypi hub up</code>.</p>";

/// A browser's request for the board: passed to the hub with the browser's address, the answer
/// passed back as it comes. One request per connection.
async fn board(
    relay: Arc<Relay>,
    head: Head,
    mut read: BufReader<OwnedReadHalf>,
    mut write: OwnedWriteHalf,
    from: IpAddr,
) {
    if !relay.has_hub() {
        let page = format!(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{NO_HUB}",
            NO_HUB.len()
        );
        let _ = write.write_all(page.as_bytes()).await;
        let _ = write.shutdown().await;
        return;
    }
    if head.get("transfer-encoding").is_some() {
        return answer(&mut write, 411, "Length Required", "").await;
    }
    let length: usize = head.get("content-length").and_then(|n| n.parse().ok()).unwrap_or(0);
    if length > MAX_BODY {
        return answer(&mut write, 413, "Payload Too Large", "").await;
    }
    let mut body = vec![0u8; length];
    if tokio::time::timeout(HEAD_WAIT, read.read_exact(&mut body)).await.map_or(true, |read| read.is_err()) {
        return;
    }
    let Some((mut hub_reader, mut hub_writer)) = relay.data_connection("board", from).await else {
        return answer(&mut write, 503, "Service Unavailable", "The hub did not answer.\n").await;
    };
    let address = from.to_string();
    let mut request = head.request_bytes(
        &["connection", "keep-alive", "upgrade", "proxy-connection", CLIENT_HEADER],
        &[("Connection", "close"), (CLIENT_HEADER, &address)],
    );
    request.extend_from_slice(&body);
    if send_in_pieces(&mut hub_writer, &request).await.is_err() {
        return;
    }
    let mut pace = Pace::new(relay.bytes_per_second());
    let hub_writer = Shared::new(hub_writer);
    // A future of its own: a message of the hub's half read when the browser says something more
    // must not be dropped for it.
    let answering = async {
        while let Ok(Ok(Some(message))) = tokio::time::timeout(QUIET, hub_reader.next()).await {
            match message {
                Message::Binary(bytes) => {
                    pace.carry(bytes.len()).await;
                    if !within(QUIET, write.write_all(&bytes)).await {
                        break;
                    }
                }
                Message::Ping(bytes) => say_if_free(&hub_writer, Message::Pong(bytes), QUIET).await,
                Message::Text(_) | Message::Pong(_) => {}
                Message::Close => break,
            }
        }
    };
    // The browser went away (a closed tab ends its event stream).
    let left = async {
        let mut ignored = [0u8; 512];
        while matches!(read.read(&mut ignored).await, Ok(heard) if heard > 0) {}
    };
    // An event stream may have nothing to say for long: the hub's end answers instead.
    let pinging = async {
        loop {
            tokio::time::sleep(PING_EVERY).await;
            say_if_free(&hub_writer, Message::Ping(Vec::new()), QUIET).await;
        }
    };
    tokio::select! {
        _ = answering => {}
        _ = left => {}
        _ = pinging => {}
    }
    let closing = async {
        let mut hub_writer = hub_writer.into_inner();
        let _ = hub_writer.send(&Message::Close).await;
        hub_writer.shutdown().await;
        let _ = write.shutdown().await;
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), closing).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A relay behind a proxy on this machine, as `nypi relay up` sets one up.
    fn config() -> RelayConfig {
        RelayConfig {
            listen: "127.0.0.1:0".into(),
            hub_key: None,
            max_kbps_per_link: 2048,
            trust_proxy: true,
            trusted_header: None,
            per_ip_per_minute: 120,
            max_waiting: 64,
        }
    }

    fn relay(settings: RelayConfig) -> (tempfile::TempDir, Arc<Relay>) {
        let home = tempfile::tempdir().unwrap();
        let relay = Relay::new(&Paths { home: home.path().to_path_buf() }, settings);
        (home, relay)
    }

    fn head(headers: &[(&str, &str)]) -> Head {
        Head {
            method: "GET".into(),
            path: "/".into(),
            status: 0,
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        }
    }

    /// Decision D99: a forwarded address is believed only from the proxy on loopback, a list's last
    /// entry is the proxy's own, and a named header is the only one read.
    #[test]
    fn the_clients_address_is_taken_only_from_the_proxy() {
        let (_home, trusting) = relay(config());
        let local: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let public: SocketAddr = "203.0.113.50:50000".parse().unwrap();
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let cloudflare = head(&[("CF-Connecting-IP", "198.51.100.7")]);
        assert_eq!(trusting.client(&cloudflare, local), ip("198.51.100.7"));
        assert_eq!(trusting.client(&cloudflare, public), ip("203.0.113.50"), "not believed from the internet");
        let hops = head(&[("X-Forwarded-For", "1.2.3.4, 198.51.100.8")]);
        assert_eq!(trusting.client(&hops, local), ip("198.51.100.8"), "the proxy's entry, not the client's");
        assert_eq!(trusting.client(&head(&[("X-Real-IP", "198.51.100.9")]), local), ip("198.51.100.9"));
        assert_eq!(trusting.client(&head(&[("X-Forwarded-For", "nonsense")]), local), ip("127.0.0.1"));
        let ipv6: SocketAddr = "[::1]:50000".parse().unwrap();
        assert_eq!(trusting.client(&cloudflare, ipv6), ip("198.51.100.7"), "loopback over IPv6 too");

        let named = RelayConfig { trusted_header: Some("x-real-ip".into()), ..config() };
        let (_home, named) = relay(named);
        let spoofed = head(&[("CF-Connecting-IP", "6.6.6.6"), ("X-Real-IP", "198.51.100.10")]);
        assert_eq!(named.client(&spoofed, local), ip("198.51.100.10"), "only the named header");
        assert_eq!(named.client(&head(&[("CF-Connecting-IP", "6.6.6.6")]), local), ip("127.0.0.1"));

        let (_home, plain) = relay(RelayConfig { trust_proxy: false, ..config() });
        assert_eq!(plain.client(&cloudflare, local), ip("127.0.0.1"));
    }

    /// A request with a body of `MAX_BODY` and its head is larger than one message the hub's
    /// reader takes; in pieces, every frame is within it and the hub's stream reads it whole.
    #[tokio::test]
    async fn a_request_as_large_as_the_relay_takes_reaches_the_hub_whole() {
        use tokio::io::AsyncReadExt;
        let mut request = head(&[("Content-Length", &MAX_BODY.to_string())]).request_bytes(&[], &[]);
        request.extend((0..MAX_BODY).map(|n| (n % 251) as u8));
        assert!(request.len() > ws::MAX_MESSAGE, "one frame would be refused");
        let (relay_side, hub_side) = tokio::io::duplex(1 << 16);
        let (hub_read, hub_write) = tokio::io::split(hub_side);
        let (_unused, relay_write) = tokio::io::split(relay_side);
        let mut hub_stream = ws::into_stream(ws::Reader::new(hub_read), ws::Writer::new(hub_write, false));
        let sent = request.clone();
        let sending = tokio::spawn(async move {
            let mut writer = ws::Writer::new(relay_write, true);
            send_in_pieces(&mut writer, &sent).await.unwrap();
            writer.send(&Message::Close).await.unwrap();
        });
        let mut got = Vec::new();
        hub_stream.read_to_end(&mut got).await.unwrap();
        sending.await.unwrap();
        assert_eq!(got.len(), request.len());
        assert!(got == request, "the request arrives byte for byte");
    }

    /// The hub's path counts toward the per-address limit, and only a few registrations are
    /// proven at once: a crowd opening `/_nypi/hub` is refused, never held (decision D131).
    #[tokio::test]
    async fn the_hubs_path_is_limited_per_address_and_at_once() {
        use tokio::io::AsyncWriteExt;
        async fn ask(at: SocketAddr) -> u16 {
            let mut stream = TcpStream::connect(at).await.unwrap();
            let request = format!(
                "GET {HUB_PATH} HTTP/1.1\r\nHost: relay.example.com\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut read = BufReader::new(stream);
            ws::read_head(&mut read, false).await.unwrap().unwrap().status
        }
        let start = |settings: RelayConfig| async move {
            let (home, relay) = relay(settings);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            tokio::spawn(serve(listener, relay.clone()));
            (home, relay, at)
        };

        let (_home, _relay, at) = start(RelayConfig { per_ip_per_minute: 2, ..config() }).await;
        assert_eq!(ask(at).await, 101);
        assert_eq!(ask(at).await, 101);
        assert_eq!(ask(at).await, 429, "the third in a minute from one address");

        let (_home, relay, at) = start(config()).await;
        let held = relay.registering.clone().try_acquire_many_owned(REGISTERING_AT_ONCE as u32).unwrap();
        assert_eq!(ask(at).await, 503, "every registration slot is taken");
        drop(held);
        assert_eq!(ask(at).await, 101);
    }

    async fn started(settings: RelayConfig) -> (tempfile::TempDir, Arc<Relay>, SocketAddr) {
        let (home, relay) = relay(settings);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, relay.clone()));
        (home, relay, at)
    }

    async fn ask_path(at: SocketAddr, path: &str, token: &str) -> u16 {
        let mut stream = TcpStream::connect(at).await.unwrap();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: relay.example.com\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n{TOKEN_HEADER}: {token}\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        ws::read_head(&mut BufReader::new(stream), false).await.unwrap().unwrap().status
    }

    /// Guesses at a data connection count toward the address's limit; the hub's own, with the
    /// token it was given, always come through (decision D134).
    #[tokio::test]
    async fn guessed_data_connections_are_limited_and_the_hubs_own_are_not() {
        let (_home, relay, at) = started(RelayConfig { per_ip_per_minute: 2, ..config() }).await;
        let (socket, arrives) = oneshot::channel();
        relay.waiting.lock().unwrap().insert("w".into(), Waiting { token: "right".into(), socket });
        let path = format!("{DATA_PATH}w");
        assert_eq!(ask_path(at, &path, "wrong").await, 404);
        assert_eq!(ask_path(at, &path, "wrong").await, 404);
        assert_eq!(ask_path(at, &path, "wrong").await, 429, "the third guess in a minute");
        assert_eq!(ask_path(at, &path, "right").await, 101, "the hub, from the same address");
        assert!(arrives.await.is_ok());
    }

    /// Connections that send no request are held only so many at once, and the place of one that
    /// went is free again.
    #[tokio::test]
    async fn connections_without_a_request_are_few() {
        let (_home, relay, at) = started(config()).await;
        let held = relay.heads.clone().try_acquire_many_owned(HEADS_AT_ONCE as u32 - 1).unwrap();
        let silent = TcpStream::connect(at).await.unwrap();
        while relay.heads.available_permits() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut turned_away = TcpStream::connect(at).await.unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(5), turned_away.read(&mut [0u8; 8])).await.unwrap();
        assert!(matches!(ended, Ok(0) | Err(_)), "closed at once, with no task or wait of its own");
        drop(silent);
        while relay.heads.available_permits() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(ask_path(at, "/_nypi/nothing", "").await, 404);
        drop(held);
    }

    type Near = (
        ws::Reader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        ws::Writer<tokio::io::WriteHalf<tokio::io::DuplexStream>>,
    );

    /// The two ends of one connection, each as a WebSocket.
    fn pair() -> (Near, Near) {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let socket = |stream| {
            let (read, write) = tokio::io::split(stream);
            (ws::Reader::new(read), ws::Writer::new(write, false))
        };
        (socket(ours), socket(theirs))
    }

    const SHORT: Waits =
        Waits { ping: Duration::from_millis(40), quiet: Duration::from_millis(250), drain: Duration::from_millis(400) };

    /// A link nobody says anything on stays up, since both ends answer the relay's pings; once one
    /// end answers nothing more (its machine is gone, its connection still open), the link ends.
    #[tokio::test]
    async fn a_quiet_link_stays_and_a_half_open_one_ends() {
        use tokio::io::AsyncReadExt;
        let ((machine, at_machine), (hub, at_hub)) = (pair(), pair());
        let joined = tokio::spawn(join(at_machine, at_hub, 0, SHORT));
        let mut machine = ws::into_stream(machine.0, machine.1);
        let mut hub = ws::into_stream(hub.0, hub.1);
        tokio::time::sleep(SHORT.quiet * 3).await;
        assert!(!joined.is_finished(), "a quiet link is a healthy one");
        machine.write_all(b"still here").await.unwrap();
        let mut heard = [0u8; 10];
        hub.read_exact(&mut heard).await.unwrap();
        assert_eq!(&heard, b"still here");
        drop((machine, hub));
        tokio::time::timeout(Duration::from_secs(5), joined).await.expect("ended with its ends").unwrap();

        let ((machine, at_machine), (hub, at_hub)) = (pair(), pair());
        let joined = tokio::spawn(join(at_machine, at_hub, 0, SHORT));
        let _hub = ws::into_stream(hub.0, hub.1);
        // Held open, never read or written.
        let _half_open = machine;
        tokio::time::timeout(Duration::from_secs(5), joined).await.expect("the half-open end is given up").unwrap();
    }

    /// When one end is done, what the other was still saying arrives, for a while and no longer.
    #[tokio::test]
    async fn the_other_end_finishes_after_a_close_within_its_time() {
        let ((mut machine, at_machine), (mut hub, at_hub)) = (pair(), pair());
        let joined = tokio::spawn(join(at_machine, at_hub, 0, SHORT));
        machine.1.send(&Message::Close).await.unwrap();
        assert_eq!(hub.0.next().await.unwrap(), Some(Message::Close));
        hub.1.send(&Message::Binary(b"the last of it".to_vec())).await.unwrap();
        loop {
            match machine.0.next().await.unwrap() {
                Some(Message::Ping(_)) => {}
                said => break assert_eq!(said, Some(Message::Binary(b"the last of it".to_vec()))),
            }
        }
        // The hub's end keeps talking and never closes: it is cut off all the same.
        let talking = tokio::spawn(async move {
            while hub.1.send(&Message::Pong(Vec::new())).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        tokio::time::timeout(Duration::from_secs(5), joined).await.expect("bounded").unwrap();
        talking.await.unwrap();
    }

    /// A text frame is no link's: it would go past the rate, so it ends the link unpassed.
    #[tokio::test]
    async fn a_text_frame_ends_a_link() {
        let ((mut machine, at_machine), (mut hub, at_hub)) = (pair(), pair());
        let joined = tokio::spawn(join(at_machine, at_hub, 0, SHORT));
        machine.1.send(&Message::Text("x".repeat(1000))).await.unwrap();
        assert_eq!(hub.0.next().await.unwrap(), Some(Message::Close), "nothing of it reaches the hub");
        tokio::time::timeout(Duration::from_secs(5), joined).await.unwrap().unwrap();
    }

    /// Pings count toward the rate as data does: a flood of them waits.
    #[tokio::test]
    async fn control_frames_are_paced() {
        let ((mut machine, at_machine), (hub, at_hub)) = (pair(), pair());
        let waits = Waits { ping: Duration::from_secs(60), quiet: Duration::from_secs(60), drain: SHORT.drain };
        let joined = tokio::spawn(join(at_machine, at_hub, 10 * CONTROL_FRAME as u64, waits));
        let started = Instant::now();
        for _ in 0..8 {
            machine.1.send(&Message::Ping(Vec::new())).await.unwrap();
        }
        for _ in 0..8 {
            assert_eq!(machine.0.next().await.unwrap(), Some(Message::Pong(Vec::new())));
        }
        assert!(started.elapsed() >= Duration::from_millis(500), "{:?}", started.elapsed());
        drop((machine, hub));
        tokio::time::timeout(Duration::from_secs(5), joined).await.unwrap().unwrap();
    }

    /// An open link is counted until it ends, whatever way that is.
    #[test]
    fn open_links_are_counted_until_they_end() {
        let open = AtomicU64::new(0);
        let held = OpenLink::count(&open);
        assert_eq!(open.load(Ordering::SeqCst), 1);
        drop(held);
        assert_eq!(open.load(Ordering::SeqCst), 0);
    }

    /// The state is written whole, and read back as written.
    #[test]
    fn the_relays_state_is_written_whole() {
        let (home, relay) = relay(config());
        let state = State { hub_key: Some("ab".into()), epoch: 7, instance_id: "i".into(), proof: None };
        relay.save(&state);
        let again = Relay::new(&Paths { home: home.path().to_path_buf() }, config());
        assert_eq!(again.state(), state);
        let leftovers: Vec<_> = std::fs::read_dir(home.path().join("relay"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name != "state.json")
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
