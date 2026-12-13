//! The daemon (decisions D64, D66, and D79): Lucia as one process that is always there, the hub.
//! It holds her one conversation (primary.rs), open for as long as it runs. Interfaces reach it
//! over a Unix socket in NyPi's run folder, speaking the RPC protocol (the shell, shell/) and saying where
//! their owner is (a folder, and the device it is on): what they ask for is done there. Every
//! interface sees every record of the conversation, and one that leaves does not stop its work.
//! The supervisor starts the daemon and starts it again when it stops or hangs; the heartbeat
//! file is how it tells.
//!
//! What every way of talking to Lucia needs is done here once, per thread, and not by each
//! interface (decision D67, part 2): a run that ends or waits for an approval with nobody there
//! goes to the user through the outbox (principle B6); a long run's result, a run that has gone
//! quiet, and an approval nobody answers go to the notification channels as well.
//!
//! There is one hub to a home (decision D153): whoever holds the hub's socket. Where no daemon
//! runs, a terminal that starts a conversation holds the same service for as long as it is open
//! (`Hosted`), and every other process reaches that one.
//!
//! Whoever can connect speaks as the user: they can give tasks and answer approvals. So the
//! agent's own tools must not. The tool sandbox denies connecting to sockets in the run folder,
//! the guard refuses `nypi send` and `nypi attach` in a command, and the daemon turns away any
//! peer that is a process it started itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use nypi_core::config::Paths;
use nypi_core::inspector::{Alert, AlertLevel, Inspector};
use nypi_core::ledger::{TaskId, process_alive};
use nypi_core::place::DeviceFolder;
use nypi_core::pulse::PulseBus;
use nypi_core::runtime::{Job, Runtime};
use nypi_node::accept::accepted;
use nypi_node::lines::Lines;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use nypi_hub_proto::{AmbientFocus, Command, Request, ToHub};

use crate::link::MAX_RECORD;
use crate::notify::{self, Notice, Notifier, Outlets, Progress, STALL_CHECK_INTERVAL, format_duration};
use crate::protocol::{Admin, AdminContext};
use crate::records::{FromHub, Hello, Outgoing, Response, RunEvent};

mod door;
mod entry;
mod handover;
mod heartbeat;
mod higher;
mod hosted;
mod network;
mod peer;
mod primary;
mod pump;
mod remote;
mod threads;

pub use handover::{Ended, Handover, Outcome};
pub use network::Network;
pub use remote::{LinkRecord, Via, links_up, serve_release};

pub use heartbeat::*;
pub use hosted::*;
pub(crate) use peer::*;
pub(crate) use primary::*;
pub use pump::*;
pub(crate) use threads::*;

/// How long a new connection may take to say where it is before it is taken to be at the hub's
/// own folder.
const ATTACH_WAIT: Duration = Duration::from_secs(3);

/// How long the channels get to close what they hold when the hub's service ends.
const CHANNELS_STOP: Duration = Duration::from_secs(2);

/// Set by the daemon; a hub inside a terminal's process keeps its stdout for the conversation.
static LOGGING: AtomicBool = AtomicBool::new(false);

/// Log from now on: called by the program that is the daemon (`nypi hub run`) before what it
/// starts ahead of `run` (the hosted board), so their lines are kept too (decision D132).
pub fn start_logging() {
    LOGGING.store(true, Ordering::Relaxed);
}

/// One timestamped line on stdout, which the supervisor sends to `logs/hub.log`. Never a
/// message's text: the session and the audit log hold those.
pub fn log(line: &str) {
    if LOGGING.load(Ordering::Relaxed) {
        println!("{} {line}", Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    }
}

async fn write_record(write: &mut (impl AsyncWrite + Unpin), record: &str) -> std::io::Result<()> {
    write.write_all(record.as_bytes()).await?;
    write.write_all(b"\n").await
}

/// One of the hub's own records, as the line it leaves as.
async fn write_own(write: &mut (impl AsyncWrite + Unpin), record: FromHub<RunEvent>) -> std::io::Result<()> {
    write_record(write, &Outgoing::from(record).line()).await
}

/// A refusal, said, and the connection then closed in order.
fn refused(reason: impl Into<String>) -> FromHub<RunEvent> {
    FromHub::HubRefused { reason: reason.into() }
}

/// What an interface said could not be read (a line longer than `MAX_RECORD`, or one that is not
/// text): it is told, and its connection ends here, since nothing after such a line is one.
async fn unreadable(write: &mut (impl AsyncWrite + Unpin), error: &std::io::Error) {
    if error.kind() == std::io::ErrorKind::InvalidData {
        log(&format!("an interface's connection was closed: it sent {error}"));
        // It may be writing still, and reading nothing until it is done.
        let said = write_own(write, refused(format!("this connection is closed: it sent {error}")));
        let _ = tokio::time::timeout(ATTACH_WAIT, said).await;
    }
}

/// One connection to the hub's socket, until it leaves. A process the hub started itself is
/// turned away. The first line may say where the interface is
/// (`{"type":"attach","cwd":...,"answers":...}`, nypi-hub-proto); without one its focus is the
/// hub's own folder. Or it is one of the hub's commands, typed on this machine (decision D153).
async fn client(
    primary: Arc<PrimaryStream>,
    stream: UnixStream,
    paths: Paths,
    admin: Admin,
    wechat: crate::channels::wechat::Binder,
) {
    let peer = peer_of(&stream);
    let from_a_tool = started_by_this_process(&stream).await;
    let (read, mut write) = stream.into_split();
    if from_a_tool {
        // A process the agent started is asking to speak as the user.
        let pid = peer.unwrap_or_default();
        let inspector = primary.thread().hub.inspector.clone();
        log(&format!("refused a connection from pid {pid}: started by this hub"));
        inspector.record("hub", json!({ "refusedPeer": pid }));
        let message = format!("A program Lucia started (pid {pid}) tried to send her messages as you; it was refused.");
        inspector.alert(Alert::new(AlertLevel::Warning, message));
        let _ = write_own(&mut write, refused("only the user talks to the hub, not its own tools")).await;
        return;
    }
    let mut lines = Lines::new(BufReader::new(read), MAX_RECORD);
    let first = match tokio::time::timeout(ATTACH_WAIT, lines.next_line()).await {
        Ok(Ok(Some(line))) => Some(line),
        Ok(Ok(None)) => return,
        Ok(Err(error)) => return unreadable(&mut write, &error).await,
        Err(_) => None,
    };
    // One of the hub's own commands typed on this machine, run here so the hub is the one process
    // that works on its stores while it runs (decisions D96, D153). This socket is the user's.
    let request = first.as_deref().and_then(|line| Request::read(line).ok());
    if let Some(Request { command: Command::WechatNotice { text }, .. }) = &request {
        // The supervisor shares the primary receipt without opening another iLink poll.
        let accepted = !text.trim().is_empty() && wechat.deliver(text).await;
        let _ = write_own(&mut write, FromHub::WechatDelivery { accepted }).await;
        return;
    }
    if let Some(Request { command: Command::WechatLogin, .. }) = request {
        // The request has passed the local child-process check. Only this socket sees the QR.
        // Closing it before confirmation cancels the login and preserves the existing account.
        let login = async {
            let _held = crate::channels::wechat::login_lock(&paths)?;
            let qr = crate::channels::wechat::Qr::request().await?;
            write_own(&mut write, FromHub::WechatQr { content: nypi_hub_proto::Hidden(qr.content.clone()) }).await?;
            let confirmed = qr.confirm().await?;
            wechat.replace(confirmed).await
        };
        let result = tokio::select! { result = login => result, _ = lines.next_line() => return };
        // Errors contain only local operations and fixed protocol diagnostics.
        let (output, code) = match result {
            Ok(()) => ("WeChat is bound. Send Lucia a message.".to_owned(), 0),
            Err(error) => (error.to_string(), 1),
        };
        let _ = write_own(&mut write, FromHub::AdminResult { output, code, confirm_display: false }).await;
        return;
    }
    if let Some(Request { command: Command::Admin { argv, input, cwd }, .. }) = request {
        let context = AdminContext { nodes: primary.nodes(), cwd, pool: primary.pool() };
        let answer = admin.answer(&paths, argv, input, context, true);
        let _ = write_admin_answer(&paths, answer, &mut lines, &mut write).await;
        return;
    }
    attach_from(primary, first, lines, write, None, None).await;
}

/// Send one result, then record only this result's notices when its receiver confirms display.
async fn write_admin_answer(
    paths: &Paths,
    answer: impl std::future::Future<Output = (String, i32)>,
    lines: &mut Lines<impl tokio::io::AsyncBufRead + Unpin>,
    write: &mut (impl AsyncWrite + Unpin),
) -> std::io::Result<()> {
    let ((output, code), notices) = crate::notify::awaiting_display(answer).await;
    let confirm_display = !notices.is_empty();
    write_own(write, FromHub::AdminResult { output, code, confirm_display }).await?;
    if confirm_display {
        // Older clients simply close. A stalled or disconnected client leaves the notices pending.
        let ack = tokio::time::timeout(Duration::from_secs(30), lines.next_line()).await;
        if let Ok(Ok(Some(line))) = ack
            && matches!(Request::read(&line), Ok(Request { command: Command::NoticesDisplayed, .. }))
        {
            let outbox = nypi_core::outbox::Outbox::new(paths.outbox());
            let result = outbox.mark_displayed(notices.iter().map(String::as_str), "nypi notices");
            let (output, code) = match result {
                Ok(()) => (String::new(), 0),
                Err(error) => (format!("Could not record displayed notices: {error}\n"), 1),
            };
            write_own(write, FromHub::AdminResult { output, code, confirm_display: false }).await?;
        }
    }
    Ok(())
}

/// An interface from its first line on (read already): where it says it is, then the
/// conversation. `own_device` is the device the interface is on, when it came over the network
/// (decision D80): a folder it names is a folder there, as far as that device has a node
/// connected. `stop` ends the link from outside (the device was unpaired).
async fn attach_from<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    primary: Arc<PrimaryStream>,
    first: Option<String>,
    lines: Lines<BufReader<R>>,
    mut write: W,
    own_device: Option<String>,
    stop: Option<CancellationToken>,
) {
    let attach = first.as_deref().and_then(|line| serde_json::from_str::<Value>(line).ok()).and_then(|line| {
        match ToHub::read(&line) {
            Some(attach @ ToHub::Attach { .. }) => Some(attach),
            _ => None,
        }
    });
    let (cwd, device, answers, role, follows) = match &attach {
        Some(ToHub::Attach { cwd, node, answers, role, follows }) => {
            (cwd.clone(), node.clone(), *answers, *role, *follows)
        }
        _ => (None, None, true, nypi_hub_proto::ClientRole::Interface, true),
    };
    // A folder an interface on another device names is on that device. Where that device has
    // no node, there is no such folder to work in, and the interface is at the hub's own.
    let (cwd, device) = match (device, own_device) {
        (Some(device), _) => (cwd, Some(device)),
        // Its own device, when it named a folder there and that device's node is connected.
        (None, Some(own)) if cwd.is_some() && primary.connected(&own) => (cwd, Some(own)),
        (None, Some(_)) => (None, None),
        (None, None) => (cwd, None),
    };
    // Interfaces come here: whoever says it is a node is in the wrong place, and is not given
    // the conversation.
    let focus = match role {
        nypi_hub_proto::ClientRole::Interface => primary.focus(cwd.as_deref(), device.as_deref()),
        nypi_hub_proto::ClientRole::Node => Err(anyhow::anyhow!("a node does not attach to the conversation")),
    };
    let focus = match focus {
        Ok(focus) => focus,
        Err(error) => {
            log(&format!("an interface could not be attached: {error:#}"));
            let _ = write_own(&mut write, refused(format!("{error:#}"))).await;
            return;
        }
    };
    let thread = primary.thread();
    // Subscribed before the greeting, so nothing emitted in between is missed; a connection that
    // only speaks (decision D122) reads nothing, and is not subscribed at all.
    let records = follows.then(|| thread.hub.lines.subscribe());
    // A connection that began with a command and no attach line: that command is its first.
    let carried = if attach.is_none() { first } else { None };
    let seat = Seat { answers, follows };
    converse(thread, records, lines, write, seat, carried, (primary, focus), stop).await;
}

/// What an interface said it is when it attached: whether somebody there can answer an approval,
/// and whether it reads the conversation (decision D122).
#[derive(Clone, Copy, Debug)]
pub(super) struct Seat {
    pub(super) answers: bool,
    pub(super) follows: bool,
}

/// One interface on the conversation, until it leaves: its lines go to the runtime as commands,
/// each marked with where the interface is, and every record of the conversation comes back.
/// An interface that does not follow (a speaker, decision D122)
/// gets only the answers to its own lines: no records, no approvals, and it is not counted as
/// somebody there to see what happens, so the notices nobody would see are still posted.
#[allow(clippy::too_many_arguments)]
async fn converse<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    thread: Arc<Thread>,
    mut records: Option<broadcast::Receiver<Arc<Outgoing>>>,
    mut lines: Lines<BufReader<R>>,
    mut write: W,
    seat: Seat,
    mut carried: Option<String>,
    place: (Arc<PrimaryStream>, AmbientFocus),
    stop: Option<CancellationToken>,
) {
    let stop = stop.unwrap_or_default();
    let hub = &thread.hub;
    let Seat { answers, follows } = seat;
    let follows = follows && records.is_some();
    let answers = answers && follows;
    let count = if follows { hub.clients.fetch_add(1, Ordering::SeqCst) + 1 } else { hub.attached() };
    if answers {
        hub.answering.fetch_add(1, Ordering::SeqCst);
    }
    let (primary, mut focus) = place;
    log(&format!("interface attached at {focus} ({count} there now)"));
    let waiting = if follows { hub.waiting_approvals() } else { Vec::new() };
    let mut hello = hub.hello();
    // The greeting names where this interface is, which is where its work is done.
    hello.focus = Some(focus.clone());
    hello.cwd = Some(focus.cwd.display().to_string());
    hello.device = focus.device.clone();
    hello.tasks = primary.tasks();
    let mut open = write_own(&mut write, FromHub::DaemonHello(hello)).await.is_ok();
    for question in waiting {
        open = open && write_own(&mut write, FromHub::ApprovalRequest(question)).await.is_ok();
    }
    // The offered ids belong to this connection, including when a personal node displays them.
    let mut missed = crate::notify::MissedNotices::default();
    while open {
        let line = match carried.take() {
            Some(line) => Ok(Some(line)),
            None => tokio::select! {
                _ = stop.cancelled() => break,
                line = lines.next_line() => line,
                record = next_record(&mut records) => {
                    open = match record {
                        Ok(record) => write_record(&mut write, &record.line()).await.is_ok(),
                        Err(broadcast::error::RecvError::Lagged(missed)) => {
                            write_own(&mut write, FromHub::DaemonLagged { missed }).await.is_ok()
                        }
                        Err(broadcast::error::RecvError::Closed) => false,
                    };
                    continue;
                }
            },
        };
        match line {
            Ok(Some(line)) => {
                thread.touch();
                // Read once, here (decision D155): a line about the connection, or a command.
                let line = serde_json::from_str::<Value>(&line)
                    .map_err(|error| Response::failed(None, "parse", format!("Failed to parse command: {error}")));
                // The owner moved: what this interface asks from now on is asked from there.
                if let Some(ToHub::Focus { device, cwd }) = line.as_ref().ok().and_then(ToHub::read) {
                    let answer = match primary.focus(Some(&cwd), device.as_deref()) {
                        Ok(moved) => {
                            focus = moved.clone();
                            FromHub::Focused { focus: moved }
                        }
                        Err(error) => refused(format!("{error:#}")),
                    };
                    open = write_own(&mut write, answer).await.is_ok();
                    continue;
                }
                match line.and_then(Request::from_value) {
                    Ok(Request { id, command }) => {
                        let offer = match &command {
                            Command::ReadMissedNotices if follows => missed.read(&primary.paths),
                            Command::NoticeDisplayed { notice } if follows => missed.displayed(&primary.paths, notice),
                            _ => {
                                open = thread.send(Request { id, command: command.from_focus(&focus) });
                                continue;
                            }
                        };
                        let record = match offer {
                            Ok(Some(notice)) => FromHub::MissedNotice(notice),
                            Ok(None) => continue,
                            Err(error) => FromHub::Response(Response::failed(id, command.kind(), error.to_string())),
                        };
                        open = write_own(&mut write, record).await.is_ok();
                    }
                    // Not a command: whoever sent it is told, as by the runtime before.
                    Err(refused) => open = write_own(&mut write, FromHub::Response(refused)).await.is_ok(),
                }
            }
            Ok(None) => open = false,
            Err(error) => {
                unreadable(&mut write, &error).await;
                open = false;
            }
        }
    }
    let count = if follows { hub.clients.fetch_sub(1, Ordering::SeqCst) - 1 } else { hub.attached() };
    if answers {
        hub.answering.fetch_sub(1, Ordering::SeqCst);
    }
    thread.touch();
    log(&format!("interface detached at {focus} ({count} there now)"));
}

/// The next record for an interface that follows the conversation; pends for one that does not.
async fn next_record(
    records: &mut Option<broadcast::Receiver<Arc<Outgoing>>>,
) -> Result<Arc<Outgoing>, broadcast::error::RecvError> {
    match records {
        Some(records) => records.recv().await,
        None => std::future::pending().await,
    }
}

/// Serve on `listener` until `shutdown`: `home` is the runtime of the hub's one conversation,
/// and Telegram is a channel of it when it is set up. The part of `run` that tests can drive.
pub async fn serve(
    home: Runtime,
    listener: UnixListener,
    shutdown: CancellationToken,
    telegram: Option<crate::channels::telegram::Setup>,
) {
    serve_with(home, listener, shutdown, telegram, None).await
}

/// The same, with the register of nodes at whose devices an interface's owner may be.
pub async fn serve_with(
    home: Runtime,
    listener: UnixListener,
    shutdown: CancellationToken,
    telegram: Option<crate::channels::telegram::Setup>,
    nodes: Option<Arc<crate::nodes::Nodes>>,
) {
    serve_all(home, listener, shutdown, telegram, nodes, None).await
}

/// The same, also taking machines' links on `peers` (decisions D80, D93), directly only.
pub async fn serve_all(
    home: Runtime,
    listener: UnixListener,
    shutdown: CancellationToken,
    telegram: Option<crate::channels::telegram::Setup>,
    nodes: Option<Arc<crate::nodes::Nodes>>,
    peers: Option<tokio::net::TcpListener>,
) {
    let _ = serve_hub(home, listener, shutdown, telegram, nodes, Network::direct_only(peers)).await;
}

/// The hub's service: the conversation on `listener`, and the machines and browsers `network`
/// brings, until it is stopped or handed over (decision D95).
pub async fn serve_hub(
    home: Runtime,
    listener: UnixListener,
    shutdown: CancellationToken,
    telegram: Option<crate::channels::telegram::Setup>,
    nodes: Option<Arc<crate::nodes::Nodes>>,
    network: Network,
) -> Ended {
    serve_parts(
        home,
        listener,
        shutdown,
        Parts {
            channels: true,
            telegram,
            nodes,
            network,
            rounds: true,
            opened: None,
            node_socket: None,
            node_serving: None,
        },
    )
    .await
}

/// What a hub serves besides its conversation.
pub(crate) struct Parts {
    /// Whether it runs the channels: the daemon's, which outlives a terminal.
    pub(crate) channels: bool,
    pub(crate) telegram: Option<crate::channels::telegram::Setup>,
    pub(crate) nodes: Option<Arc<crate::nodes::Nodes>>,
    pub(crate) network: Network,
    /// Whether it runs the scheduler's and the watchdog's rounds.
    pub(crate) rounds: bool,
    /// Told the conversation once it is open, or why it could not open.
    pub(crate) opened: Option<oneshot::Sender<Result<Arc<PrimaryStream>, String>>>,
    /// The nodes' socket the daemon bound beside the hub's (`run`): let go with it, in the same
    /// place, so neither is taken away from a successor.
    pub(crate) node_socket: Option<OwnSocket>,
    /// What takes the nodes' connections on `node_socket` (`Nodes::serve`): stopped, and its
    /// listener closed, before the hub's socket is let go, so no node links to a hub that has
    /// handed the home on.
    pub(crate) node_serving: Option<tokio::task::JoinHandle<()>>,
}

/// `serve_hub`, from its parts.
pub(crate) async fn serve_parts(
    home: Runtime,
    listener: UnixListener,
    shutdown: CancellationToken,
    parts: Parts,
) -> Ended {
    let Parts { channels, telegram, nodes, network, rounds, opened, node_socket, node_serving } = parts;
    // What says this hub is here, as this hub made it, and the board it hosts: the board stops
    // and the marks go (each only while it is still this hub's) before the socket is let go,
    // however the service ends, so no successor's socket or heartbeat is ever taken away and no
    // write reaches this hub's board once another hub can start.
    let marks = Marks {
        paths: home.paths.clone(),
        hub: OwnSocket::of(&listener),
        nodes: node_socket,
        serving_nodes: node_serving,
        channels,
    };
    let board = network.board.clone();
    // Every runtime of this hub sees a move under way the same (decision D95): the home runtime's
    // own flag, given to each runtime made after it (decision D156).
    let handover = Arc::new(Handover::of(home.handing_over()));
    let paths = home.paths.clone();
    let cwd = home.cwd.clone();
    // The channels (decision D81): Telegram when its bot is set up, the inbound webhook when
    // it is turned on. Made first, so every notifier of this hub offers its notices to them
    // (decision D128); they take what comes in once the conversation is open.
    let run_channels = channels;
    let mut channels = match run_channels {
        true => crate::channels::Channels::from_settings(&paths, &home.settings, telegram),
        false => crate::channels::Channels::default(),
    };
    let wechat = channels.with_wechat(&paths, &home.settings, run_channels);
    let outlets = Outlets::default();
    outlets.set(channels.clone());
    // What the scheduler and the watchdog need of the home runtime, taken before it becomes a thread.
    let (watchdog, inspector) = (home.settings.watchdog.clone(), home.inspector());
    let notifiers = [Notifier::of_hub(&home, &outlets), Notifier::of_hub(&home, &outlets)];
    let told = Arc::new(Notifier::of_hub(&home, &outlets));
    let local = home.place().clone();
    // A conversation that cannot open ends the service before anything of it runs (the
    // scheduler, the watchdog, the channels, accepting clients): a hub that took the socket and
    // beat with a Principal that never answers would hold the home and do nothing.
    let threads = match PrimaryStream::new(home, &outlets) {
        Ok(threads) => threads,
        Err(error) => {
            let why = format!("the conversation could not open: {error}");
            log(&format!("hub not started: {why}"));
            outlets.clear();
            // The failed hub's own claim goes before it is let go (with `listener`, as this
            // returns): the next start finds the home free.
            marks.release(board.as_deref()).await;
            if let Some(opened) = opened {
                let _ = opened.send(Err(why.clone()));
            }
            return Ended::Failed(why);
        }
    };
    // The board this process hosts speaks into the conversation from now on (decision D127).
    if let Some(board) = &network.board {
        board.attach(crate::board_host::Voice::new(&threads));
    }
    let paired_nodes = nodes.clone();
    let devices = nodes.clone().map(|nodes| nodes as Arc<dyn nypi_core::place::DeviceLookup>);
    if let Some(nodes) = nodes {
        threads.with_nodes(nodes);
    }
    // The scheduler and the watchdog are modules of the hub: what they find to do, the hub does
    // in its own threads (jobs.rs).
    let bus = threads.bus();
    let jobs = crate::jobs::Jobs::new(paths.clone(), threads.clone(), crate::jobs::real_runtimes())
        .with_outlets(&outlets)
        .with_handover(handover.flag.clone());
    let [for_watchdog, for_scheduler] = notifiers;
    let watching = rounds
        .then(|| {
            let jobs = jobs.clone();
            crate::watchdog::spawn(paths.clone(), watchdog, inspector.clone(), Some(for_watchdog), jobs)
        })
        .flatten();
    let scheduling = rounds
        .then(|| crate::scheduler::spawn(paths.clone(), inspector, Some(for_scheduler), bus, jobs.clone(), devices));
    if let Some(opened) = opened {
        let _ = opened.send(Ok(threads.clone()));
    }
    let home = threads.thread();
    let port = home.port();
    // The channels stop on `stopping`, which ends with this service however it ends: a handover
    // leaves `shutdown` as it is, and a channel left running would keep its port and its poll.
    let stopping = shutdown.child_token();
    let mut channel_tasks = channels.spawn(&port, &stopping);
    let live = Arc::new(remote::LivePeers::recorded(&paths));
    // Machines' links run beside the service, not inside it (a move's link outlives it): this
    // ends each one that is still open when the service does.
    let links_ended = CancellationToken::new();
    let _links_end = links_ended.clone().drop_guard();
    // Quiescing stops accepting calls, but the socket still excludes another hub until the
    // role change is durable or the move aborts.
    let claim = Arc::new(listener);
    let accepting = tokio::spawn({
        let listener = claim.clone();
        let (threads, paths, admin) = (threads.clone(), paths.clone(), network.admin.clone());
        async move {
            // Each interface's connection is held here, so it closes when the service stops
            // instead of keeping the conversation (and its runtime) alive.
            let mut clients = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    (stream, _) = accepted(|| listener.accept()) => {
                        clients.spawn(client(threads.clone(), stream, paths.clone(), admin.clone(), wechat.clone()));
                    }
                    Some(_) = clients.join_next(), if !clients.is_empty() => {}
                }
            }
        }
    });
    // Machines, each held to the trust it was admitted with, directly and through the entry;
    // browsers through the entry.
    let pairing = tokio::spawn(network::serve(network::Parts {
        paths: paths.clone(),
        primary: threads.clone(),
        live: live.clone(),
        handover: handover.clone(),
        nodes: paired_nodes,
        told: told.clone(),
        network,
        ended: links_ended.clone(),
    }));
    let beating = tokio::spawn({
        let (threads, home, paths) = (threads.clone(), home.clone(), paths.clone());
        let instance = nypi_mesh::instance::Instance::load(&paths);
        let instance_id = instance.as_ref().map(|i| i.instance_id.clone());
        let name =
            instance.map(|i| i.name).filter(|name| !name.is_empty()).unwrap_or_else(nypi_mesh::instance::machine_name);
        let started = Utc::now().to_rfc3339();
        async move {
            // Looked at more often than it beats, so a wake is answered within `BEAT_LOOK` of the
            // machine's awake time rather than at the next beat (decision D143): the timers stood
            // still while it slept, and the supervisor's may come first.
            let mut ticks = tokio::time::interval(BEAT_LOOK);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut awake = nypi_core::awake::AwakeClock::default();
            let mut last_beat: Option<Instant> = None;
            loop {
                ticks.tick().await;
                let jumped = awake.observe(Utc::now(), Instant::now()).is_some();
                if !beat_due(last_beat, jumped, Instant::now()) {
                    continue;
                }
                last_beat = Some(Instant::now());
                let (clients, busy, open) = threads.totals();
                let mut report = local.fleet_report();
                report.identity.name.clone_from(&name);
                let beat = Heartbeat {
                    instance_id: instance_id.clone(),
                    local: Some(report),
                    pid: std::process::id(),
                    started: started.clone(),
                    beat: Utc::now().to_rfc3339(),
                    clients,
                    busy,
                    cwd: cwd.clone(),
                    channels: home.hub.channel_names(),
                    threads: open,
                };
                if let Err(error) = write_heartbeat(&paths, &beat) {
                    log(&format!("heartbeat not written: {error}"));
                }
            }
        }
    });
    // A move pauses the rounds first, then stops everything.
    let mut paused = false;
    let mut rounds: Vec<_> = scheduling.into_iter().chain(watching).collect();
    let handed = loop {
        tokio::select! {
            _ = shutdown.cancelled() => break false,
            _ = handover.stop.cancelled() => break true,
            _ = handover.pause.cancelled(), if !paused => {
                paused = true;
                rounds.drain(..).for_each(|task| task.abort());
                log("handing over: the scheduler and the watchdog are paused, and no review starts");
            }
        }
    };
    // Abort first, then join: the listener and the last heartbeat writer must be gone before
    // this service releases the home to a restarting hub.
    let services = [accepting, beating, pairing].into_iter().chain(rounds).collect::<Vec<_>>();
    services.iter().for_each(tokio::task::JoinHandle::abort);
    for service in services {
        let _ = service.await;
    }
    stopping.cancel();
    let channels_ended = async {
        for task in &mut channel_tasks {
            let _ = task.await;
        }
    };
    if tokio::time::timeout(CHANNELS_STOP, channels_ended).await.is_err() {
        log("a channel did not stop in time; it is cut off");
        channel_tasks.iter().for_each(tokio::task::JoinHandle::abort);
    }
    // Its channels stop with it: nothing more is offered to them.
    outlets.clear();
    links_ended.cancel();
    if !handed {
        // Machines link again when the hub is back.
        live.close_all();
        // Cut off where it is, as a restart would: a task cut off here is resumed at the next
        // start. Halted rather than left to the drop of the last holder of the conversation,
        // which a link or a job still running could otherwise keep alive past the stop.
        threads.thread().halt();
        jobs.halt();
        marks.release(board.as_deref()).await;
        drop(claim);
        return Ended::Stopped;
    }
    // Cut off where it is, as a restart would: the hub that starts from this state resumes it.
    threads.thread().halt();
    jobs.halt();
    handover.work_has_ended();
    // A step-down heard during a move is the move's to settle (decision D132).
    if let Some(higher) = handover.take_step_down() {
        live.close_all();
        let outcome = handover::step_down(&paths, higher);
        handover.finish(outcome);
    }
    handover.outcome().await;
    marks.release(board.as_deref()).await;
    drop(claim);
    Ended::Handover(handover)
}

/// What says a hub is here, as this hub made it: its socket, the nodes' socket when the daemon
/// bound one (with what takes its connections), its heartbeat, and the Telegram pairing code
/// when it ran the channels.
struct Marks {
    paths: Paths,
    hub: OwnSocket,
    nodes: Option<OwnSocket>,
    serving_nodes: Option<tokio::task::JoinHandle<()>>,
    channels: bool,
}

impl Marks {
    /// Stop the board this hub hosts and the nodes' accept loop, then take away its own marks,
    /// while the hub's socket is still held: the caller lets the socket go only after this, so a
    /// successor's files at the same paths are never taken away. The beat writer has stopped (it
    /// is joined before), so no beat follows. Stopping a board is idempotent.
    async fn release(self, board: Option<&dyn crate::board_host::HostedBoard>) {
        if let Some(board) = board {
            board.stop();
        }
        // Joined, not only aborted: the nodes' listener is closed once this returns.
        if let Some(serving) = self.serving_nodes {
            serving.abort();
            let _ = serving.await;
        }
        if let Some(nodes) = &self.nodes {
            nodes.remove();
        }
        if self.channels {
            crate::channels::telegram::remove(&self.paths);
        }
        forget_own_heartbeat(&self.paths);
        self.hub.remove();
    }
}

/// Take the home's hub socket for this process (decision D153): an error when another hub has
/// it. Taken first, so nothing of a second hub (its board, its runtime) starts beside the one
/// there.
pub fn claim(paths: &Paths) -> anyhow::Result<UnixListener> {
    let listener = nypi_mesh::owner_socket::bind(&paths.hub_socket(), "hub")?;
    // Check authority while holding the socket: the retiring process owned it through commit.
    match nypi_mesh::instance::Instance::load_checked(paths) {
        Ok(instance) if instance.as_ref().is_none_or(|i| i.is_hub()) => Ok(listener),
        result => {
            std::fs::remove_file(paths.hub_socket())?;
            result?;
            anyhow::bail!("this machine is a node and cannot start a hub")
        }
    }
}

/// `nypi hub run`: run on `listener` (`claim`'s) until stopped. A task cut off by the stop is
/// resumed by the next start. `nodes` is the register of devices `runtime` was made with
/// (`RuntimeOptions::devices`), so that the conversation reaches the devices whose nodes connect
/// here. `board` is the board the program hosts in this process (decision D127), started before
/// `runtime` so it hears of it. `admin` is how the program runs the hub's commands for the user
/// (decision D128).
pub async fn run(
    listener: UnixListener,
    runtime: Runtime,
    nodes: Arc<crate::nodes::Nodes>,
    board: Option<Arc<dyn crate::board_host::HostedBoard>>,
    admin: Admin,
) -> anyhow::Result<i32> {
    let paths = runtime.paths.clone();
    LOGGING.store(true, Ordering::Relaxed);
    // Nodes that are processes of their own reach the hub on a socket of their own, which
    // carries the node's protocol only.
    nodes.started();
    let node_listener = nypi_mesh::owner_socket::bind(&paths.nodes_socket(), "hub for nodes")?;
    let node_socket = OwnSocket::of(&node_listener);
    let registering = tokio::spawn(nodes.clone().serve(node_listener));
    log(&format!(
        "hub started (pid {}), model {}, working in {}",
        std::process::id(),
        runtime.model().reference(),
        runtime.cwd.display()
    ));
    if !runtime.has_api_key() {
        log(&format!("no API key found for {}", runtime.model().reference()));
    }
    // Machines reach the hub directly on `hub.listen`, and through the entry's relay.
    // None: the local network only, and no connection to a relay is tried (decision D97).
    let network = Network::open(&runtime.settings.hub, runtime.settings.entry(), board.clone(), admin);
    let telegram = match runtime.settings.channels.telegram.enabled {
        true => crate::channels::telegram::setup(&paths, &runtime.settings),
        false => None,
    };
    let shutdown = CancellationToken::new();
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let parts = Parts {
        channels: true,
        telegram,
        nodes: Some(nodes.clone()),
        network,
        rounds: true,
        opened: None,
        node_socket: Some(node_socket),
        node_serving: Some(registering),
    };
    let serving = serve_parts(runtime, listener, shutdown.clone(), parts);
    tokio::pin!(serving);
    let ended = tokio::select! {
        ended = &mut serving => ended,
        _ = terminate.recv() => { shutdown.cancel(); serving.await }
        _ = tokio::signal::ctrl_c() => { shutdown.cancel(); serving.await }
    };
    // The service stopped the board and the nodes' socket and took away its own marks (sockets,
    // heartbeat, and Telegram's pairing code) before it let the hub's socket go: nothing here
    // takes away a file again, since by now a successor may hold the same paths.
    let code = match ended {
        Ended::Stopped => 0,
        // Nothing of the hub ran: what says one is here went with the service, and the start is
        // an error, so the supervisor sees a failed start rather than a hub that holds the home
        // and is dead.
        Ended::Failed(why) => {
            anyhow::bail!("the hub could not start: {why}");
        }
        // The supervisor runs this machine as what the handover made it.
        Ended::Handover(handover) => match handover.outcome().await {
            Outcome::Moved { epoch } => {
                log(&format!("handed over: another machine is the hub at epoch {epoch}"));
                0
            }
            Outcome::SteppedDown { epoch, .. } => {
                log(&format!("stepped down for the hub at epoch {epoch}"));
                0
            }
            // Started again by the supervisor, at the same epoch, resuming what was cut off.
            Outcome::Resume { reason } => {
                log(&format!("the move did not happen ({reason}); the hub starts again"));
                75
            }
        },
    };
    log("hub stopped");
    Ok(code)
}

/// The log the supervisor gives the daemon.
pub fn log_path(paths: &Paths) -> PathBuf {
    paths.home.join("logs").join("hub.log")
}

/// Where the daemon works: the folder named in settings, or the user's home.
pub fn working_dir(setting: Option<&str>) -> PathBuf {
    setting.map(nypi_core::config::expand_home).or_else(dirs::home_dir).unwrap_or_else(|| Path::new("/").to_path_buf())
}

#[cfg(test)]
mod handover_tests;
#[cfg(test)]
mod network_tests;

#[cfg(test)]
pub(crate) mod tests;
