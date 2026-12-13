//! A node on a link (docs/devices.md section 7): the node says who it is and what it offers,
//! then takes the hub's calls, carries them out side by side, and says what became of each.
//! One message is one line of JSON, in both directions, no longer than `MAX_LINE`. The link is
//! any pair of byte streams: the hub's local socket, or a paired machine's link, directly or
//! through the relay. A device may move to a new link at any time (a relay link replaced by a
//! direct one), so everything but a pong (an answer about the link itself) is said on whichever
//! link is up when it is said: a call's messages, an ACP session's, and the answers to `update`
//! and `read_place_context`.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use nypi_node_proto::{FromNode, ToNode};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::Node;
use crate::lines::read_line;

/// How long calls go on after their link drops, for the hub to come back on another one (an
/// SSH tunnel that flapped, a laptop lid shut for a moment). Their results wait in the journal.
pub const LEASE: Duration = Duration::from_secs(120);
/// The longest line either end takes: a call's result with an image fits, a runaway does not.
pub const MAX_LINE: usize = 32 << 20;

/// A slow socket consumes bounded memory even when successive ACP sessions overflow and end.
/// Losing this link leaves durable results and unacknowledged ACP frames available on the next.
#[derive(Clone)]
pub(crate) struct Output {
    frames: mpsc::Sender<(Vec<u8>, tokio::sync::OwnedSemaphorePermit)>,
    bytes: Arc<tokio::sync::Semaphore>,
    stopped: tokio_util::sync::CancellationToken,
}

impl Output {
    fn send(&self, frame: FromNode) -> Result<(), ()> {
        if self.stopped.is_cancelled() {
            return Err(());
        }
        let Some(line) = crate::frame::line(frame) else { return Err(()) };
        let sent = self
            .bytes
            .clone()
            .try_acquire_many_owned(line.capacity().try_into().unwrap_or(u32::MAX))
            .ok()
            .and_then(|permit| self.frames.try_send((line, permit)).ok());
        if sent.is_none() {
            self.stopped.cancel();
        }
        sent.ok_or(())
    }
}

/// Serve `node` over the link until the hub closes it. Calls still running then go on for
/// `LEASE`; if no other link has come up by then, they are withdrawn.
pub async fn serve<R, W>(node: Arc<Node>, read: R, write: W) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    serve_with_lease(node, read, write, LEASE).await
}

/// `serve`, with calls given `lease` to outlive the link.
pub async fn serve_with_lease<R, W>(node: Arc<Node>, read: R, mut write: W, lease: Duration) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (frames, mut outgoing) = mpsc::channel(2048);
    let stopped = tokio_util::sync::CancellationToken::new();
    let events = Output { frames, bytes: Arc::new(tokio::sync::Semaphore::new(64 << 20)), stopped: stopped.clone() };
    let hello = FromNode::Hello { report: crate::NodeLink::fleet_report(node.as_ref()) };
    // Numbered and made current under one lock: two links starting at once can never leave the
    // older one current with the newer number, which would send everything into the old link
    // and let its end take the newer one away.
    let (generation, owed) = {
        let mut current = node.current.lock().unwrap();
        let generation = node.links.fetch_add(1, Ordering::SeqCst) + 1;
        // Taken and published under the same lock used to number outgoing frames: a frame said
        // from here on goes out live, after these, and none is in both. A new response cannot
        // overtake one that completed while the link was down.
        let mut owed = node.replay.lock().unwrap().owed();
        // Reconcile idle sessions too: a hub that cancelled while offline answers with close.
        if generation > 1 {
            for (id, session) in node.acp_sessions.lock().unwrap().iter() {
                if let crate::ActiveAcp::Running { mcp_server, .. } = session {
                    owed.push(FromNode::AcpOpened { id: id.clone(), mcp_server: mcp_server.clone() });
                }
            }
        }
        *current = Some(events.clone());
        (generation, owed)
    };
    // Publish the link before taking the journal snapshot. A call finishing during reconnect
    // is then in the snapshot or can send its result through this link; a duplicate has the same id.
    let journal = node.unacknowledged();
    // One writer, so two calls' messages never interleave within a line.
    let writer_stop = stopped.clone();
    let writing = tokio::spawn(async move {
        // What is owed (durable results, then unacknowledged ACP frames and idle sessions) is
        // written straight to the link before the live queue: never through that queue, whose
        // bounds are for what is said while the link is up, so however much was owed the link
        // never stops itself on taking it up.
        let _stop = writer_stop.drop_guard();
        for frame in std::iter::once(hello).chain(journal).chain(owed) {
            if let Some(line) = crate::frame::line(frame)
                && write.write_all(&line).await.is_err()
            {
                return;
            }
        }
        while let Some((line, _permit)) = outgoing.recv().await {
            if write.write_all(&line).await.is_err() {
                break;
            }
        }
    });
    // Whatever way serving ends (the link closed, or this future dropped by whoever awaited it),
    // the link stops being current, its writer stops, and the calls' lease starts.
    let _end = LinkEnd { node: node.clone(), generation, writing, stopped: stopped.clone(), lease };
    // Use the hub's existing heartbeat. Sampling never interrupts an in-progress frame read.
    let mut last_report = tokio::time::Instant::now();
    let mut reader = BufReader::new(read);
    loop {
        let next = tokio::select! {
            biased;
            _ = stopped.cancelled() => break Ok(()),
            next = read_line(&mut reader, MAX_LINE) => next,
        };
        let line = match next {
            Ok(Some(line)) => line,
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        };
        // A line this node does not understand is a newer hub's; the rest still is.
        let Ok(message) = serde_json::from_str::<ToNode>(&line) else { continue };
        if matches!(
            message,
            ToNode::AcpOpen { .. } | ToNode::AcpSend { .. } | ToNode::AcpClose { .. } | ToNode::AcpResume { .. }
        ) && node.links.load(Ordering::SeqCst) != generation
        {
            break Ok(());
        }
        match message {
            ToNode::Call(call) => {
                // A call's messages go to whichever link is up when they are said.
                let (relay, mut said) = mpsc::unbounded_channel::<FromNode>();
                let to_link = node.clone();
                tokio::spawn(async move {
                    while let Some(event) = said.recv().await {
                        if let Some(link) = to_link.current.lock().unwrap().as_ref() {
                            let _ = link.send(event);
                        }
                    }
                });
                let node = node.clone();
                tokio::spawn(async move { node.call(call, relay).await });
            }
            ToNode::Cancel { id } => node.cancel(&id),
            ToNode::Ack { id } => node.ack(&id)?,
            // A pong is about this link, so it goes back on this one.
            ToNode::Ping => {
                let _ = events.send(FromNode::Pong);
                if last_report.elapsed() >= Duration::from_secs(15) {
                    last_report = tokio::time::Instant::now();
                    let _ = events.send(FromNode::Hello { report: crate::NodeLink::fleet_report(node.as_ref()) });
                }
            }
            ToNode::Hub { epoch, direct, proof } => node.hub_said(epoch, direct, proof),
            // Answers go to whichever link is up when they are ready, as a call's messages do:
            // the hub keeps the question on its register, so a link that replaced this one
            // (relay to direct) still finds who asked.
            ToNode::Update { id, version } => {
                let node = node.clone();
                tokio::spawn(async move {
                    let (ok, message) = match node.update(version).await {
                        Ok(message) => (true, message),
                        Err(message) => (false, message),
                    };
                    tell(&node, FromNode::Updated { id, ok, message });
                });
            }
            ToNode::AcpOpen { replay, id, agent, cwd, task, fabric_server_name, fabric_transport } => {
                let request = crate::AcpOpenRequest {
                    session_id: id.clone(),
                    agent,
                    cwd,
                    task,
                    fabric_server_name,
                    fabric_transport,
                };
                tokio::spawn(carry_acp(node.clone(), request, replay));
            }
            ToNode::AcpSend { id, sequence, line } => {
                let mut sessions = node.acp_sessions.lock().unwrap();
                if let Some(crate::ActiveAcp::Running { received, tx_lines, .. }) = sessions.get_mut(&id)
                    && (sequence == 0 || received.checked_add(1) == Some(sequence))
                    && tx_lines.send(line).is_ok()
                {
                    *received = sequence;
                } else {
                    if let Some(session) = sessions.get(&id) {
                        session.stop().cancel();
                    }
                    let _ = events.send(FromNode::AcpClosed {
                        id,
                        reason: Some("ACP stdin delivery uncertain".into()),
                        stderr_tail: None,
                    });
                }
            }
            ToNode::AcpAck { id, sequence } => node.replay.lock().unwrap().ack(&id, sequence),
            ToNode::AcpResume { id, sent } => {
                // Never resend stdin. If a write vanished with the old link, its effects are uncertain.
                let sessions = node.acp_sessions.lock().unwrap();
                match sessions.get(&id) {
                    Some(crate::ActiveAcp::Running { received, mcp_server, .. }) if *received == sent => {
                        let _ = events.send(FromNode::AcpOpened { id, mcp_server: mcp_server.clone() });
                    }
                    Some(crate::ActiveAcp::Opening { .. }) if sent == 0 => {}
                    other => {
                        if let Some(session) = other {
                            session.stop().cancel();
                        }
                        let _ = events.send(FromNode::AcpClosed {
                            id,
                            reason: Some("session or stdin delivery lost during disconnect".into()),
                            stderr_tail: None,
                        });
                    }
                }
            }
            ToNode::AcpClose { id } => {
                let sessions = node.acp_sessions.lock().unwrap();
                if let Some(session) = sessions.get(&id) {
                    session.stop().cancel();
                }
                node.replay.lock().unwrap().forget(&id);
            }
            ToNode::FabricResponse { session_id, req_id, result, error } => {
                if let Some(crate::ActiveAcp::Running { tx_fabric, .. }) =
                    node.acp_sessions.lock().unwrap().get(&session_id)
                {
                    let _ = tx_fabric.send((req_id, result, error));
                }
            }
            ToNode::ReadPlaceContext { id, folder } => {
                // Reading files may take a moment; the link goes on meanwhile.
                let node = node.clone();
                tokio::task::spawn_blocking(move || {
                    let context = node.place_context(&folder);
                    tell(&node, FromNode::PlaceContext { id, context });
                });
            }
        }
    }
}

/// The end of one link's serving, done when it is dropped.
struct LinkEnd {
    node: Arc<Node>,
    generation: u64,
    writing: tokio::task::JoinHandle<()>,
    /// The link's `Output::stopped`: cancelled as this drops, so what waits on the link
    /// (`FabricInFlight`) hears at once, not when the aborted writer is next polled.
    stopped: tokio_util::sync::CancellationToken,
    lease: Duration,
}

impl Drop for LinkEnd {
    fn drop(&mut self) {
        {
            let mut current = self.node.current.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.node.links.load(Ordering::SeqCst) == self.generation {
                *current = None;
            }
        }
        self.stopped.cancel();
        self.writing.abort();
        // Calls go on for the lease; withdrawn after it unless another link took this one's
        // place. With no runtime left to wait on, nothing can collect them: withdrawn now.
        let (waiting, generation, lease) = (self.node.clone(), self.generation, self.lease);
        let expire = move || {
            // Publishing a new link and expiring the previous lease must have one winner.
            let current = waiting.current.lock().unwrap();
            if current.is_none() && waiting.links.load(Ordering::SeqCst) == generation {
                waiting.cancel_all();
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    tokio::time::sleep(lease).await;
                    expire();
                });
            }
            Err(_) => expire(),
        }
    }
}

/// Numbers each opening of an ACP session, so a session opened again under the same id is told
/// from the one it replaces.
static ACP_OPENINGS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Take session `id` off the node's list when the entry is still this opening's (`serial`); a
/// later opening under the same id keeps its own. True when it was this opening's.
fn forget_acp(node: &Node, id: &str, serial: u64) -> bool {
    let mut sessions = node.acp_sessions.lock().unwrap();
    if sessions.get(id).is_some_and(|session| session.serial() == serial) {
        sessions.remove(id);
        return true;
    }
    false
}

/// Say `event` on whichever link is up.
fn tell(node: &Node, event: FromNode) {
    if let Some(link) = node.current.lock().unwrap().as_ref() {
        let _ = link.send(event);
    }
}

/// Frames owed by this node across all sessions, until the hub acknowledges each. Both bounds
/// include disconnected sessions, and count each frame as the line a link carries (its JSON
/// escaping included), so what is owed is never more than a link is built to take up.
///
/// One session may use all of it while it is alone. When a frame does not fit, the session that
/// holds the most of what is full gives way: when that is the session saying the frame, the frame
/// is refused (and that session closed); otherwise that session is let go with all it held, and
/// the frame is tried again. A session holding no more than another's is never let go for it, so
/// a noisy session cannot close a quiet one.
#[derive(Default)]
pub(crate) struct Replay {
    sequence: u64,
    bytes: usize,
    frames: std::collections::BTreeMap<u64, (usize, FromNode)>,
    /// What each session holds of `frames`: how many, and their bytes.
    held: std::collections::HashMap<String, Held>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Held {
    frames: usize,
    bytes: usize,
}

/// What became of a frame given to `Replay::push`.
#[derive(Debug, PartialEq)]
pub(crate) struct Pushed {
    /// The frame, numbered and kept; None when it was refused.
    frame: Option<FromNode>,
    /// The sessions let go to make room for it: each is to be closed.
    evicted: Vec<String>,
}

impl Replay {
    const ENTRIES: usize = 1024;
    /// One frame of the longest harness line, every byte of it escaped, fits when nothing else is
    /// owed (`harness::HARNESS_LINE`).
    const BYTES: usize = MAX_LINE;

    /// Keep `line` of session `id` until it is acknowledged, making room as the type says.
    fn push(&mut self, id: &str, line: String) -> Pushed {
        let refused = Pushed { frame: None, evicted: Vec::new() };
        let Some(sequence) = self.sequence.checked_add(1) else { return refused };
        let Some(size) = wire_size(id, &line, sequence).filter(|size| *size <= MAX_LINE) else {
            return refused;
        };
        let Some(evicted) = self.room_for(id, size) else { return refused };
        for session in &evicted {
            self.forget(session);
        }
        self.sequence = sequence;
        let frame = FromNode::AcpDelivery { id: id.into(), line, sequence };
        self.bytes += size;
        let held = self.held.entry(id.to_string()).or_default();
        held.frames += 1;
        held.bytes += size;
        self.frames.insert(sequence, (size, frame.clone()));
        Pushed { frame: Some(frame), evicted }
    }

    /// The sessions to let go so that one more frame of `size` bytes of session `id` fits, or None
    /// when it cannot fit: worked out whole before anything is let go, so a refusal costs nobody.
    /// Only a session holding more than `id` will once this frame is kept goes, heaviest first in
    /// what is full; a session alone over a cap is refused outright.
    fn room_for(&self, id: &str, size: usize) -> Option<Vec<String>> {
        let own = self.held.get(id).copied().unwrap_or_default();
        let after = Held { frames: own.frames + 1, bytes: own.bytes + size };
        if after.frames > Self::ENTRIES || after.bytes > Self::BYTES {
            return None;
        }
        let mut siblings: Vec<(&str, Held)> =
            self.held.iter().filter(|(session, _)| session.as_str() != id).map(|(s, h)| (s.as_str(), *h)).collect();
        let (mut frames, mut bytes) = (self.frames.len(), self.bytes);
        let mut evicted = Vec::new();
        loop {
            let entries_full = frames + 1 > Self::ENTRIES;
            let bytes_full = bytes + size > Self::BYTES;
            if !entries_full && !bytes_full {
                return Some(evicted);
            }
            let weight = |held: &Held| if entries_full { held.frames } else { held.bytes };
            let (at, _) = siblings.iter().enumerate().max_by_key(|(_, (session, held))| (weight(held), *session))?;
            let (session, held) = siblings.swap_remove(at);
            if weight(&held) <= weight(&after) {
                return None;
            }
            frames -= held.frames;
            bytes -= held.bytes;
            evicted.push(session.to_string());
        }
    }

    fn ack(&mut self, id: &str, sequence: u64) {
        if self.frames.get(&sequence).is_some_and(|(_, frame)| frame.acp_id() == Some(id))
            && let Some((size, _)) = self.frames.remove(&sequence)
        {
            self.bytes -= size;
            if let Some(held) = self.held.get_mut(id) {
                held.frames -= 1;
                held.bytes -= size;
                if held.frames == 0 {
                    self.held.remove(id);
                }
            }
        }
    }

    fn forget(&mut self, id: &str) {
        if self.held.remove(id).is_none() {
            return;
        }
        self.frames.retain(|_, (size, frame)| {
            if frame.acp_id() == Some(id) {
                self.bytes -= *size;
                false
            } else {
                true
            }
        });
    }

    /// Every frame owed, in the order it was said.
    fn owed(&self) -> Vec<FromNode> {
        self.frames.values().map(|(_, frame)| frame.clone()).collect()
    }

    pub(crate) fn clear(&mut self) {
        self.frames.clear();
        self.held.clear();
        self.bytes = 0;
    }
}

/// The length of the line a link carries for this frame, its newline included, counted without
/// writing it: the frame's JSON without the line, then the line's own JSON in its place.
fn wire_size(id: &str, line: &str, sequence: u64) -> Option<usize> {
    let empty = FromNode::AcpDelivery { id: id.into(), line: String::new(), sequence };
    // The empty line is `""` in the frame: two bytes the line's own JSON stands in for.
    Some(json_len(&empty)? - 2 + json_len(line)? + 1)
}

/// The length of `value` as JSON, counted without writing it anywhere.
fn json_len<T: serde::Serialize + ?Sized>(value: &T) -> Option<usize> {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).ok()?;
    Some(count.0)
}

/// Why a session's harness was closed when the node could keep no more of what it owed.
const REPLAY_FULL: &str = "ACP replay capacity exceeded";

/// Harness notifications and answers are ordered together so reconnect preserves the transcript.
/// False when the line could not be kept: its session is the one to close. A session let go to
/// make room is closed here, and said to be.
fn say_line(node: &Node, id: &str, serial: u64, line: String) -> bool {
    let link = node.current.lock().unwrap();
    let mut sessions = node.acp_sessions.lock().unwrap();
    // A queued stdout line from a cancelled or replaced harness cannot refill its cleared outbox.
    if sessions.get(id).is_none_or(|session| session.serial() != serial || session.stop().is_cancelled()) {
        return true;
    }
    let Pushed { frame, evicted } = node.replay.lock().unwrap().push(id, line);
    for evicted in evicted {
        // Taken off the list first: its own task, seeing it stopped, then says nothing more.
        if let Some(session) = sessions.remove(&evicted) {
            session.stop().cancel();
        }
        if let Some(link) = link.as_ref() {
            let _ = link.send(FromNode::AcpClosed { id: evicted, reason: Some(REPLAY_FULL.into()), stderr_tail: None });
        }
    }
    let Some(frame) = frame else { return false };
    if let Some(link) = link.as_ref() {
        let _ = link.send(frame);
    }
    true
}

/// Start an ACP session's harness on this device and carry it until it ends or is closed: its
/// lines and its Fabric requests go to the hub on whichever link is up.
async fn carry_acp(node: Arc<Node>, request: crate::AcpOpenRequest, replay: bool) {
    let id = request.session_id.clone();
    let Some(host) = node.harness_host() else {
        let reason = format!("{} hosts no coding harnesses", node.name());
        return tell(&node, FromNode::AcpOpenFailed { id, reason });
    };
    // Known before its harness starts: a close that comes while it starts stops it.
    let stop = tokio_util::sync::CancellationToken::new();
    let serial = ACP_OPENINGS.fetch_add(1, Ordering::SeqCst) + 1;
    let replaced = {
        let mut sessions = node.acp_sessions.lock().unwrap();
        if node.is_updating() {
            drop(sessions);
            return tell(&node, FromNode::AcpOpenFailed { id, reason: crate::UPDATING.into() });
        }
        sessions.insert(id.clone(), crate::ActiveAcp::Opening { serial, stop: stop.clone() })
    };
    // The hub opened this id again: the harness of the earlier opening is stopped, never left
    // running unreachable beside the new one.
    if let Some(replaced) = replaced {
        replaced.stop().cancel();
        node.replay.lock().unwrap().forget(&id);
    }
    // Said only when the entry was still this opening's: one replaced by a later opening of
    // the same id ends quietly, so the hub does not take the new session for closed.
    let closed = |node: &Node| {
        if forget_acp(node, &id, serial) {
            tell(
                node,
                FromNode::AcpClosed {
                    id: id.clone(),
                    reason: Some("the session was closed".into()),
                    stderr_tail: None,
                },
            );
        }
    };
    let opened = tokio::select! {
        biased;
        _ = stop.cancelled() => None,
        opened = crate::harness::host_session(&host, request) => Some(opened),
    };
    let mut session = match opened {
        None => return closed(&node),
        Some(Err(reason)) => {
            if forget_acp(&node, &id, serial) {
                tell(&node, FromNode::AcpOpenFailed { id, reason });
            }
            return;
        }
        Some(Ok(session)) => session,
    };
    // The hub's answers to this session's Fabric requests come through here, so each is matched
    // to the request it ends before it reaches the harness's endpoint (`FabricInFlight`).
    let (answers_in, mut answers) = mpsc::unbounded_channel::<crate::FabricReply>();
    let mut fabric = FabricInFlight::default();
    {
        let mut sessions = node.acp_sessions.lock().unwrap();
        if stop.is_cancelled() || sessions.get(&id).is_none_or(|session| session.serial() != serial) {
            drop(sessions);
            // Closed as it started: the harness it started is stopped at once.
            drop(session);
            return closed(&node);
        }
        sessions.insert(
            id.clone(),
            crate::ActiveAcp::Running {
                serial,
                received: 0,
                mcp_server: session.mcp_server.clone(),
                tx_lines: session.tx_lines.clone(),
                tx_fabric: answers_in,
                stop: stop.clone(),
            },
        );
    }
    tell(&node, FromNode::AcpOpened { id: id.clone(), mcp_server: session.mcp_server.clone() });
    loop {
        tokio::select! {
            line = session.rx_lines.recv() => match line {
                Some(crate::AcpIncoming::Line(line)) => {
                    if !replay {
                        tell(&node, FromNode::AcpRecv { id:id.clone(),line });
                    } else if !say_line(&node, &id, serial, line) {
                        if forget_acp(&node, &id, serial) {
                            node.replay.lock().unwrap().forget(&id);
                            tell(&node, FromNode::AcpClosed { id: id.clone(), reason: Some(REPLAY_FULL.into()), stderr_tail: None });
                        }
                        break;
                    }
                }
                Some(crate::AcpIncoming::Closed { reason, stderr_tail }) => {
                    if forget_acp(&node, &id, serial) {
                        tell(&node, FromNode::AcpClosed { id: id.clone(), reason, stderr_tail });
                    }
                    break;
                }
                None => {
                    if forget_acp(&node, &id, serial) {
                        let reason = Some("the harness ended".into());
                        tell(&node, FromNode::AcpClosed { id: id.clone(), reason, stderr_tail: None });
                    }
                    break;
                }
            },
            Some(request) = session.rx_fabric.recv() => {
                let req_id = request.req_id.clone();
                let frame = FromNode::FabricRequest {
                    session_id: id.clone(),
                    req_id: request.req_id,
                    method: request.method,
                    params: request.params,
                };
                // Bound to the link it goes out on. With none up, or one that refuses it, it
                // never left, and the harness hears so at once rather than wait out
                // `FABRIC_CALL_TIMEOUT` for an answer nobody will send.
                let link = node.current.lock().unwrap().clone();
                match link {
                    Some(link) if link.send(frame).is_ok() => fabric.sent(req_id, &link),
                    _ => {
                        let _ = session.tx_fabric.send((req_id, None, Some(crate::fabric_mcp::not_sent())));
                    }
                }
            }
            Some(answer) = answers.recv() => {
                fabric.answered(&answer.0);
                let _ = session.tx_fabric.send(answer);
            }
            lost = fabric.next_lost() => fabric.settle_lost(lost, &mut answers, &session.tx_fabric),
            _ = stop.cancelled() => {
                closed(&node);
                break;
            }
        }
    }
    forget_acp(&node, &id, serial);
    drop(session);
}

/// One session's Fabric requests the hub has not answered, each bound to the link it went out on
/// (`Output::stopped`). When that link ends first the request's outcome is unknown: it is
/// answered so (`fabric_mcp::outcome_unknown`) as soon as the link is gone, never sent again,
/// and a late answer is dropped by the endpoint. A watch is ended when its answer comes, and
/// all of them with the session, so none outlives what it waits for.
#[derive(Default)]
struct FabricInFlight {
    /// Waiting requests, with the watch on their link.
    waiting: std::collections::HashMap<String, tokio::task::AbortHandle>,
    /// Each yields its request's id when the link it went out on ends.
    lost: tokio::task::JoinSet<String>,
}

impl FabricInFlight {
    fn sent(&mut self, req_id: String, link: &Output) {
        let (stopped, id) = (link.stopped.clone(), req_id.clone());
        let watch = self.lost.spawn(async move {
            stopped.cancelled().await;
            id
        });
        self.waiting.insert(req_id, watch);
    }

    fn answered(&mut self, req_id: &str) {
        if let Some(watch) = self.waiting.remove(req_id) {
            watch.abort();
        }
    }

    /// The next request still waiting whose link ended. Never ready while none waits.
    async fn next_lost(&mut self) -> String {
        loop {
            match self.lost.join_next().await {
                Some(Ok(req_id)) if self.waiting.remove(&req_id).is_some() => return req_id,
                // Answered (its watch aborted) or already said lost.
                Some(_) => continue,
                None => std::future::pending().await,
            }
        }
    }

    /// Answer the harness for `lost` (from `next_lost`) and every other request whose link ended.
    /// An answer read before the link ended is queued already: it is delivered first, and only
    /// what is still unanswered is said to be uncertain, `lost` included unless its own answer
    /// was among those queued (each request is answered once).
    fn settle_lost(
        &mut self,
        lost: String,
        answers: &mut mpsc::UnboundedReceiver<crate::FabricReply>,
        harness: &mpsc::UnboundedSender<crate::FabricReply>,
    ) {
        let mut lost = Some(lost);
        while let Ok(answer) = answers.try_recv() {
            if lost.as_ref() == Some(&answer.0) {
                lost = None;
            }
            self.answered(&answer.0);
            let _ = harness.send(answer);
        }
        for req_id in lost.into_iter().chain(self.take_lost()) {
            let _ = harness.send((req_id, None, Some(crate::fabric_mcp::outcome_unknown())));
        }
    }

    /// Every other request still waiting whose link has ended too (they share it, usually).
    fn take_lost(&mut self) -> Vec<String> {
        let mut lost = Vec::new();
        while let Some(joined) = self.lost.try_join_next() {
            if let Ok(req_id) = joined
                && self.waiting.remove(&req_id).is_some()
            {
                lost.push(req_id);
            }
        }
        lost
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use nypi_node_proto::{Call, CallResult, ToolDeclaration};
    use serde_json::{Value, json};

    use tokio::io::{AsyncBufReadExt, AsyncReadExt};

    use super::*;
    use crate::{CallContext, NodeTool};

    struct Wait;

    #[async_trait]
    impl NodeTool for Wait {
        fn declaration(&self) -> ToolDeclaration {
            ToolDeclaration {
                name: "wait".into(),
                description: String::new(),
                parameters: json!({}),
                sequential: false,
            }
        }

        async fn run(&self, arguments: Value, call: CallContext) -> CallResult {
            if arguments["forever"] == true {
                call.cancel.cancelled().await;
                return CallResult::error("withdrawn");
            }
            CallResult::text(format!("done in {}", call.folder))
        }
    }

    #[tokio::test]
    async fn a_node_on_a_link_says_hello_runs_calls_side_by_side_and_lets_go_when_the_hub_does() {
        let mut node = Node::this_computer().named("laptop");
        node.register(Arc::new(Wait));
        let node = Arc::new(node);
        let (hub, device) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(device);
        let serving = tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_millis(100)));
        let (from_node, mut to_node) = tokio::io::split(hub);
        let mut heard = BufReader::new(from_node).lines();
        async fn say(to_node: &mut (impl AsyncWrite + Unpin), message: ToNode) {
            to_node.write_all(format!("{}\n", serde_json::to_string(&message).unwrap()).as_bytes()).await.unwrap();
        }
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            serde_json::from_str::<FromNode>(&heard.next_line().await.unwrap().unwrap()).unwrap()
        }

        let FromNode::Hello { report } = next(&mut heard).await else { panic!("a node says who it is first") };
        assert_eq!((report.identity.name.as_str(), report.tools[0].name.as_str()), ("laptop", "wait"));

        // A call that waits does not hold up the next one.
        let call = |id: &str, arguments: Value| {
            ToNode::Call(Call {
                quiet: false,
                id: id.into(),
                task: None,
                tool: "wait".into(),
                arguments,
                folder: "/site".into(),
            })
        };
        say(&mut to_node, call("c-1", json!({ "forever": true }))).await;
        assert_eq!(next(&mut heard).await, FromNode::Started { id: "c-1".into() });
        say(&mut to_node, ToNode::Ping).await;
        assert_eq!(next(&mut heard).await, FromNode::Pong);
        say(&mut to_node, call("c-2", json!({}))).await;
        assert_eq!(next(&mut heard).await, FromNode::Started { id: "c-2".into() });
        let finished = FromNode::Finished { id: "c-2".into(), result: CallResult::text("done in /site") };
        assert_eq!(next(&mut heard).await, finished);
        to_node.write_all(b"{\"type\":\"something new\"}\n").await.unwrap();

        say(&mut to_node, ToNode::Cancel { id: "c-1".into() }).await;
        let withdrawn = FromNode::Finished { id: "c-1".into(), result: CallResult::error("withdrawn") };
        assert_eq!(next(&mut heard).await, withdrawn);

        // The hub goes away with a call under way: after the lease the call is withdrawn, and
        // the node is free.
        say(&mut to_node, call("c-3", json!({ "forever": true }))).await;
        assert_eq!(next(&mut heard).await, FromNode::Started { id: "c-3".into() });
        drop(to_node);
        drop(heard);
        serving.await.unwrap().unwrap();
        for _ in 0..100 {
            if node.report().running.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(node.report().running.is_empty());
    }

    /// The link drops while a call runs: the call goes on, and its result is handed over on the
    /// next link, until the hub acknowledges it. Asked again under the same id, the node answers
    /// with that result rather than running the call twice.
    #[tokio::test]
    async fn a_call_outlives_a_dropped_link_and_its_result_is_handed_over_on_the_next() {
        struct Slow;
        #[async_trait]
        impl NodeTool for Slow {
            fn declaration(&self) -> ToolDeclaration {
                ToolDeclaration {
                    name: "build".into(),
                    description: String::new(),
                    parameters: json!({}),
                    sequential: false,
                }
            }
            async fn run(&self, _arguments: Value, _call: CallContext) -> CallResult {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                CallResult::text("built")
            }
        }
        let mut node = Node::this_computer().named("laptop");
        node.register(Arc::new(Slow));
        let node = Arc::new(node);
        async fn link(
            node: &Arc<Node>,
        ) -> (
            tokio::io::WriteHalf<tokio::io::DuplexStream>,
            tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        ) {
            let (hub, device) = tokio::io::duplex(1 << 16);
            let (read, write) = tokio::io::split(device);
            tokio::spawn(serve_with_lease(node.clone(), read, write, std::time::Duration::from_secs(10)));
            let (from_node, to_node) = tokio::io::split(hub);
            (to_node, BufReader::new(from_node).lines())
        }
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            serde_json::from_str::<FromNode>(&heard.next_line().await.unwrap().unwrap()).unwrap()
        }
        async fn say(to_node: &mut (impl AsyncWrite + Unpin), message: ToNode) {
            to_node.write_all(format!("{}\n", serde_json::to_string(&message).unwrap()).as_bytes()).await.unwrap();
        }
        let call = ToNode::Call(Call {
            quiet: false,
            id: "c-1".into(),
            task: None,
            tool: "build".into(),
            arguments: json!({}),
            folder: "/site".into(),
        });

        let (mut to_node, mut heard) = link(&node).await;
        assert!(matches!(next(&mut heard).await, FromNode::Hello { .. }));
        say(&mut to_node, call.clone()).await;
        assert_eq!(next(&mut heard).await, FromNode::Started { id: "c-1".into() });
        drop(to_node);
        drop(heard);
        // The call ends while no link is up.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let finished = FromNode::Finished { id: "c-1".into(), result: CallResult::text("built") };

        let (mut to_node, mut heard) = link(&node).await;
        assert!(matches!(next(&mut heard).await, FromNode::Hello { .. }));
        assert_eq!(next(&mut heard).await, finished, "handed over on the new link");
        say(&mut to_node, call).await;
        assert_eq!(next(&mut heard).await, finished, "asked again, the answer and not a second run");
        say(&mut to_node, ToNode::Ack { id: "c-1".into() }).await;
        say(&mut to_node, ToNode::Ping).await;
        assert_eq!(next(&mut heard).await, FromNode::Pong);
        assert!(node.unacknowledged().is_empty(), "acknowledged, it is let go");
    }

    /// The device moves to a new link while it answers a question asked on the old one (a relay
    /// link replaced by a direct one): the answer goes out on the new link, where the hub still
    /// waits for it, not into the old one's dead channel.
    #[tokio::test]
    async fn an_answer_to_a_question_asked_on_an_old_link_goes_out_on_the_new_one() {
        let node = Arc::new(Node::this_computer().named("laptop"));
        let release = Arc::new(tokio::sync::Notify::new());
        let gate = release.clone();
        node.on_update(Arc::new(move |version| {
            let gate = gate.clone();
            Box::pin(async move {
                gate.notified().await;
                Ok(format!("{} in place", version.unwrap_or_default()))
            })
        }));
        let link = |node: &Arc<Node>| {
            let (hub, device) = tokio::io::duplex(1 << 16);
            let (read, write) = tokio::io::split(device);
            tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_secs(10)));
            let (from_node, to_node) = tokio::io::split(hub);
            (to_node, BufReader::new(from_node).lines())
        };
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            let line = tokio::time::timeout(Duration::from_secs(5), heard.next_line()).await.unwrap();
            serde_json::from_str::<FromNode>(&line.unwrap().unwrap()).unwrap()
        }
        let say = |message: ToNode| format!("{}\n", serde_json::to_string(&message).unwrap());

        let (mut old_to, mut old_heard) = link(&node);
        assert!(matches!(next(&mut old_heard).await, FromNode::Hello { .. }));
        let update = ToNode::Update { id: "u-1".into(), version: Some("v0.9.0".into()) };
        old_to.write_all(say(update).as_bytes()).await.unwrap();
        // The old link is still open, only no longer the one in use.
        let (_new_to, mut new_heard) = link(&node);
        assert!(matches!(next(&mut new_heard).await, FromNode::Hello { .. }));
        release.notify_one();
        let answer = FromNode::Updated { id: "u-1".into(), ok: true, message: "v0.9.0 in place".into() };
        assert_eq!(next(&mut new_heard).await, answer, "the answer goes out on the new link");
        old_to.write_all(say(ToNode::Ping).as_bytes()).await.unwrap();
        assert_eq!(next(&mut old_heard).await, FromNode::Pong, "and not on the old one, which only pongs");
    }

    /// A harness played in memory: it answers each line with `echo: <line>`, and says when it was
    /// stopped.
    struct EchoHost {
        killed: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl crate::HarnessHost for EchoHost {
        fn declarations(&self) -> Vec<nypi_node_proto::HarnessDeclaration> {
            vec![nypi_node_proto::HarnessDeclaration {
                profile: None,
                name: "echo".into(),
                protocol: "acp".into(),
                available: true,
                mcp_transport: Some(nypi_node_proto::FabricTransport::Http),
            }]
        }

        async fn spawn(&self, agent: &str, cwd: &str, _task: Option<&str>) -> Result<crate::HarnessProcess, String> {
            if agent != "echo" {
                return Err(format!("no harness named {agent} here"));
            }
            let (ours, theirs) = tokio::io::duplex(1 << 16);
            let (their_read, mut their_write) = tokio::io::split(theirs);
            let cwd = cwd.to_string();
            tokio::spawn(async move {
                let mut lines = BufReader::new(their_read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let _ = their_write.write_all(format!("echo: {line} in {cwd}\n").as_bytes()).await;
                }
            });
            let (reader, writer) = tokio::io::split(ours);
            let killed = self.killed.clone();
            Ok(crate::HarnessProcess {
                reader: Box::new(reader),
                writer: Box::new(writer),
                stderr: None,
                killer: Some(Box::new(move || {
                    killed.fetch_add(1, Ordering::SeqCst);
                })),
            })
        }
    }

    #[tokio::test]
    async fn a_link_carries_an_acp_session_and_its_fabric_requests_and_stops_the_harness() {
        let killed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let node = Node::this_computer().named("vps").with_harnesses(Arc::new(EchoHost { killed: killed.clone() }));
        let node = Arc::new(node);
        let (hub, device) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(device);
        tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_millis(100)));
        let (from_node, mut to_node) = tokio::io::split(hub);
        let mut heard = BufReader::new(from_node).lines();
        async fn say(to_node: &mut (impl AsyncWrite + Unpin), message: ToNode) {
            to_node.write_all(format!("{}\n", serde_json::to_string(&message).unwrap()).as_bytes()).await.unwrap();
        }
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            serde_json::from_str::<FromNode>(&heard.next_line().await.unwrap().unwrap()).unwrap()
        }
        let FromNode::Hello { report } = next(&mut heard).await else { panic!("hello first") };
        assert_eq!(report.harnesses[0].name, "echo", "the node says what it hosts");

        let open = |id: &str, agent: &str| ToNode::AcpOpen {
            replay: true,
            id: id.into(),
            agent: agent.into(),
            cwd: "/srv/app".into(),
            task: None,
            fabric_server_name: Some("nypi_0a1b2c3d".into()),
            fabric_transport: Some(nypi_node_proto::FabricTransport::Http),
        };
        say(&mut to_node, open("a-0", "missing")).await;
        assert!(
            matches!(next(&mut heard).await, FromNode::AcpOpenFailed { reason, .. } if reason.contains("no harness named missing"))
        );
        say(&mut to_node, open("a-1", "echo")).await;
        let FromNode::AcpOpened { id, mcp_server: Some(server) } = next(&mut heard).await else { panic!("opened") };
        let server = server.to_value();
        assert_eq!((id.as_str(), server["name"].as_str()), ("a-1", Some("nypi_0a1b2c3d")));
        say(&mut to_node, ToNode::AcpSend { sequence: 1, id: "a-1".into(), line: "{\"jsonrpc\":\"2.0\"}".into() })
            .await;
        assert_eq!(
            next(&mut heard).await,
            FromNode::AcpDelivery {
                id: "a-1".into(),
                sequence: 1,
                line: "echo: {\"jsonrpc\":\"2.0\"} in /srv/app".into()
            }
        );

        // The harness calls the endpoint on the device's loopback; the request reaches the hub,
        // and the hub's answer reaches the harness.
        let url = server["url"].as_str().unwrap().to_string();
        let bearer = server["headers"][0]["value"].as_str().unwrap().to_string();
        let calling = tokio::spawn(async move {
            let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let body = r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#;
            let head = format!(
                "POST /mcp HTTP/1.1\r\nAuthorization: {bearer}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            answer
        });
        let FromNode::FabricRequest { session_id, req_id, method, .. } = next(&mut heard).await else {
            panic!("a request")
        };
        assert_eq!((session_id.as_str(), method.as_str()), ("a-1", "tools/list"));
        let tools = json!({ "tools": [{ "name": "nypi_read" }] });
        say(&mut to_node, ToNode::FabricResponse { session_id, req_id, result: Some(tools), error: None }).await;
        assert!(calling.await.unwrap().contains("nypi_read"));

        say(&mut to_node, ToNode::AcpClose { id: "a-1".into() }).await;
        assert!(matches!(next(&mut heard).await, FromNode::AcpClosed { id, .. } if id == "a-1"));
        for _ in 0..100 {
            if killed.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(killed.load(Ordering::SeqCst), 1, "closed, the harness was stopped");

        // A session whose hub went away is stopped once the lease runs out.
        say(&mut to_node, open("a-2", "echo")).await;
        assert!(matches!(next(&mut heard).await, FromNode::AcpOpened { .. }));
        drop(to_node);
        drop(heard);
        for _ in 0..200 {
            if killed.load(Ordering::SeqCst) == 2 && node.acp_sessions.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(killed.load(Ordering::SeqCst), 2);
        assert!(node.acp_sessions.lock().unwrap().is_empty());
    }

    /// A Fabric call to the endpoint at `server`, as a harness makes it: the whole HTTP answer.
    fn fabric_call(server: &Value, id: u32) -> tokio::task::JoinHandle<String> {
        let url = server["url"].as_str().unwrap().to_string();
        let bearer = server["headers"][0]["value"].as_str().unwrap().to_string();
        tokio::spawn(async move {
            let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            let body =
                format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"nypi_write"}}}}"#);
            let head = format!(
                "POST /mcp HTTP/1.1\r\nAuthorization: {bearer}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            answer
        })
    }

    /// P1-16: a Fabric call is bound to the link it went out on. When that link drops before the
    /// hub answers, the harness hears within seconds that the outcome is unknown (the request is
    /// never sent again); with no link up at all, it hears at once that nothing was sent. A late
    /// answer on the next link is dropped, and the session's next call is answered as usual.
    #[tokio::test]
    async fn a_fabric_call_never_waits_on_a_link_that_is_gone() {
        let killed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let node = Node::this_computer().named("vps").with_harnesses(Arc::new(EchoHost { killed: killed.clone() }));
        let node = Arc::new(node);
        let link = |node: &Arc<Node>| {
            let (hub, device) = tokio::io::duplex(1 << 16);
            let (read, write) = tokio::io::split(device);
            tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_secs(60)));
            let (from_node, to_node) = tokio::io::split(hub);
            (to_node, BufReader::new(from_node).lines())
        };
        async fn say(to_node: &mut (impl AsyncWrite + Unpin), message: ToNode) {
            to_node.write_all(format!("{}\n", serde_json::to_string(&message).unwrap()).as_bytes()).await.unwrap();
        }
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            let line = tokio::time::timeout(Duration::from_secs(5), heard.next_line()).await.unwrap();
            serde_json::from_str::<FromNode>(&line.unwrap().unwrap()).unwrap()
        }
        let (mut to_node, mut heard) = link(&node);
        assert!(matches!(next(&mut heard).await, FromNode::Hello { .. }));
        let open = ToNode::AcpOpen {
            replay: true,
            id: "a-1".into(),
            agent: "echo".into(),
            cwd: "/srv/app".into(),
            task: None,
            fabric_server_name: Some("nypi_0a1b2c3d".into()),
            fabric_transport: Some(nypi_node_proto::FabricTransport::Http),
        };
        say(&mut to_node, open).await;
        let FromNode::AcpOpened { mcp_server: Some(server), .. } = next(&mut heard).await else { panic!("opened") };
        let server = server.to_value();

        // In flight when its link drops: answered as uncertain, within seconds.
        let calling = fabric_call(&server, 1);
        let FromNode::FabricRequest { req_id: lost, .. } = next(&mut heard).await else { panic!("a request") };
        let started = tokio::time::Instant::now();
        drop(to_node);
        drop(heard);
        let answer = tokio::time::timeout(Duration::from_secs(10), calling).await.expect("not 30 minutes").unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(answer.contains("whether the request ran is unknown"), "{answer}");

        // No link up: nothing was sent, said at once.
        until_unlinked(&node).await;
        let answer = tokio::time::timeout(Duration::from_secs(5), fabric_call(&server, 2)).await.unwrap().unwrap();
        assert!(answer.contains("the request was not sent"), "{answer}");

        // Back on a new link: the late answer is dropped, and a new call goes through.
        let (mut to_node, mut heard) = link(&node);
        assert!(matches!(next(&mut heard).await, FromNode::Hello { .. }));
        let late = ToNode::FabricResponse {
            session_id: "a-1".into(),
            req_id: lost,
            result: Some(json!({ "content": [] })),
            error: None,
        };
        say(&mut to_node, late).await;
        let calling = fabric_call(&server, 3);
        let req_id = loop {
            match next(&mut heard).await {
                FromNode::FabricRequest { req_id, .. } => break req_id,
                _ => continue,
            }
        };
        let result = json!({ "content": [{ "type": "text", "text": "written" }] });
        say(
            &mut to_node,
            ToNode::FabricResponse { session_id: "a-1".into(), req_id, result: Some(result), error: None },
        )
        .await;
        let answer = tokio::time::timeout(Duration::from_secs(5), calling).await.unwrap().unwrap();
        assert!(answer.contains("\"written\""), "{answer}");
        assert_eq!(killed.load(Ordering::SeqCst), 0, "the session lived through it all");
    }

    /// P1-16: a request whose answer was queued as its link ended is answered once, with that
    /// answer, never also as uncertain; a request on the same link with no answer is said
    /// uncertain once.
    #[tokio::test]
    async fn a_fabric_answer_queued_as_the_link_ends_is_the_only_answer() {
        fn link() -> Output {
            let (frames, _) = mpsc::channel(1);
            let bytes = Arc::new(tokio::sync::Semaphore::new(1));
            Output { frames, bytes, stopped: tokio_util::sync::CancellationToken::new() }
        }
        fn answer(req_id: &str) -> crate::FabricReply {
            (req_id.to_string(), Some(json!({ "content": [] })), None)
        }
        async fn settle(sent: &[&str], queued: &[&str]) -> Vec<crate::FabricReply> {
            let (link, mut fabric) = (link(), FabricInFlight::default());
            let (answers_in, mut answers) = mpsc::unbounded_channel();
            let (harness, mut heard) = mpsc::unbounded_channel();
            for req_id in sent {
                fabric.sent(req_id.to_string(), &link);
            }
            for req_id in queued {
                answers_in.send(answer(req_id)).unwrap();
            }
            link.stopped.cancel();
            let lost = tokio::time::timeout(Duration::from_secs(5), fabric.next_lost()).await.unwrap();
            fabric.settle_lost(lost, &mut answers, &harness);
            drop(harness);
            let mut said = Vec::new();
            while let Some(reply) = heard.recv().await {
                said.push(reply);
            }
            said
        }

        // The exact race: the lost request's own answer is in the queue.
        let said = settle(&["r1"], &["r1"]).await;
        assert_eq!(said, [answer("r1")], "answered once, with its answer");

        let mut said = settle(&["r1", "r2"], &["r1"]).await;
        said.sort_by(|a, b| a.0.cmp(&b.0));
        let unknown = ("r2".to_string(), None, Some(crate::fabric_mcp::outcome_unknown()));
        assert_eq!(said, [answer("r1"), unknown], "each answered once");
    }

    /// P1-16: a link's end is heard by what waits on it as the link is dropped, without the
    /// aborted writer being polled again.
    #[test]
    fn a_link_end_cancels_its_link_at_once() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let node = Arc::new(Node::this_computer().named("vps"));
        let stopped = tokio_util::sync::CancellationToken::new();
        let end = runtime.block_on(async {
            let writing = tokio::spawn(std::future::pending::<()>());
            LinkEnd { node: node.clone(), generation: 0, writing, stopped: stopped.clone(), lease: LEASE }
        });
        let _entered = runtime.enter();
        drop(end);
        assert!(stopped.is_cancelled(), "cancelled in the drop itself");
    }

    /// Until no link of `node` is current.
    async fn until_unlinked(node: &Arc<Node>) {
        for _ in 0..500 {
            if node.current.lock().unwrap().is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the link never ended");
    }

    /// The line a link carries for `frame`, as long as it is.
    fn on_the_wire(frame: &FromNode) -> usize {
        serde_json::to_vec(frame).unwrap().len() + 1
    }

    /// What is owed is counted as the lines a link carries, escaping included; acks release
    /// exactly one entry of the right session, and every count goes back to nothing.
    #[test]
    fn owed_output_is_counted_as_it_is_sent_and_released_exactly() {
        let mut replay = Replay::default();
        let escaped = "\u{1}".repeat(1000);
        let Pushed { frame: Some(frame), evicted } = replay.push("s", escaped.clone()) else { panic!("kept") };
        assert!(evicted.is_empty());
        assert_eq!(replay.bytes, on_the_wire(&frame));
        assert!(replay.bytes > 6 * escaped.len(), "six bytes a character as JSON: {}", replay.bytes);
        let plain = replay.push("t", "ok".into()).frame.unwrap();
        assert_eq!(replay.bytes, on_the_wire(&frame) + on_the_wire(&plain));
        assert_eq!(replay.held["t"], Held { frames: 1, bytes: on_the_wire(&plain) });
        replay.ack("t", 1);
        assert_eq!(replay.frames.len(), 2, "an ack names its own session's frame");
        replay.ack("s", 1);
        replay.ack("s", 1);
        assert_eq!((replay.bytes, replay.held.len()), (on_the_wire(&plain), 1));
        replay.forget("t");
        assert_eq!((replay.bytes, replay.frames.len(), replay.held.len()), (0, 0, 0));
        // Longer than any link carries: never kept, nobody let go.
        assert_eq!(replay.push("s", "\u{1}".repeat(MAX_LINE / 5)), Pushed { frame: None, evicted: vec![] });
        assert_eq!(replay.bytes, 0);
    }

    /// A session alone may fill the store; then it is refused, never another. A quieter session
    /// that needs room lets go of the one holding the most, and only of it.
    #[test]
    fn a_noisy_session_never_closes_a_quiet_one() {
        let mut replay = Replay::default();
        for _ in 0..Replay::ENTRIES {
            assert!(replay.push("noisy", String::new()).frame.is_some());
        }
        assert_eq!(replay.push("noisy", String::new()), Pushed { frame: None, evicted: vec![] }, "it gives way");
        let Pushed { frame, evicted } = replay.push("quiet", "hello".into());
        assert!(frame.is_some());
        assert_eq!(evicted, ["noisy"]);
        assert_eq!((replay.frames.len(), replay.held.len()), (1, 1));

        // By bytes too, among several: the heaviest goes, the lighter stay.
        let mut replay = Replay::default();
        let big = "x".repeat(MAX_LINE / 4);
        assert!(replay.push("quiet", "q".into()).frame.is_some());
        assert!(replay.push("loud", big.clone()).frame.is_some());
        assert!(replay.push("louder", big.clone()).frame.is_some());
        assert!(replay.push("louder", big.clone()).frame.is_some());
        let louder = replay.held["louder"];
        let Pushed { frame, evicted } = replay.push("loud", big.clone());
        assert_eq!((frame.is_some(), evicted.as_slice()), (true, &["louder".to_string()][..]));
        assert_eq!(replay.held.get("louder"), None);
        assert!(replay.held.contains_key("quiet"), "the quiet session keeps what it is owed");
        assert!(replay.bytes <= Replay::BYTES && louder.bytes > replay.held["quiet"].bytes);
        // The heaviest saying one more is refused; it lets nobody go.
        assert!(replay.push("loud", big.clone()).frame.is_some());
        assert_eq!(replay.push("loud", big.clone()), Pushed { frame: None, evicted: vec![] });
        assert!(replay.held.contains_key("quiet"));
        let total: usize = replay.held.values().map(|held| held.bytes).sum();
        assert_eq!(total, replay.bytes);
    }

    /// Fairness is judged by what the saying session will hold once its frame is kept: a session
    /// holding nothing that says one frame the size of the store does not close a quiet one.
    #[test]
    fn a_burst_from_an_empty_session_never_closes_a_quiet_one() {
        let mut replay = Replay::default();
        assert!(replay.push("quiet", "q".repeat(100)).frame.is_some());
        let whole = "x".repeat(MAX_LINE - wire_size("burst", "", 2).unwrap());
        assert_eq!(wire_size("burst", &whole, 2), Some(MAX_LINE));
        assert_eq!(replay.push("burst", whole.clone()), Pushed { frame: None, evicted: vec![] });
        assert_eq!(replay.held.keys().collect::<Vec<_>>(), ["quiet"]);
        // Once the quiet session's frame is acknowledged, the store is the burst's to fill.
        replay.ack("quiet", 1);
        assert!(replay.push("burst", whole).frame.is_some());
        assert_eq!(replay.bytes, MAX_LINE);
    }

    /// A refused frame lets nobody go: neither when it cannot fit even alone, nor when letting go
    /// of every session heavier than its sayer would still leave too little room.
    #[test]
    fn a_frame_that_cannot_fit_closes_nobody() {
        let mib = |n: usize| "x".repeat(n << 20);
        let mut replay = Replay::default();
        assert!(replay.push("quiet", mib(11)).frame.is_some());
        assert!(replay.push("noisy", mib(10)).frame.is_some());
        assert_eq!(replay.push("noisy", mib(25)), Pushed { frame: None, evicted: vec![] });
        assert_eq!((replay.held.len(), replay.frames.len()), (2, 2));

        // Both caps full: `many` holds more entries than `noisy` will and may go, but that leaves
        // too few bytes, and every session holding bytes is lighter than `noisy` will be. The
        // frame is refused and `many` is kept.
        let mut replay = Replay::default();
        for (session, size) in [("noisy", 15), ("a", 9), ("b", 7)] {
            assert!(replay.push(session, mib(size)).frame.is_some(), "{session}");
        }
        while replay.frames.len() < Replay::ENTRIES {
            assert!(replay.push("many", String::new()).frame.is_some());
        }
        let before = (replay.bytes, replay.frames.len(), replay.held.clone());
        assert_eq!(replay.push("noisy", mib(4)), Pushed { frame: None, evicted: vec![] });
        assert_eq!((replay.bytes, replay.frames.len(), replay.held.clone()), before);
        // A frame that fits once `many` is gone lets go of `many` alone.
        let Pushed { frame, evicted } = replay.push("noisy", "x".repeat(1 << 19));
        assert_eq!((frame.is_some(), evicted.as_slice()), (true, &["many".to_string()][..]));
        assert_eq!(replay.held.len(), 3);
    }

    /// The node closes the session let go to make room, and only it: the quiet one goes on.
    #[test]
    fn the_session_let_go_for_room_is_stopped_and_the_quiet_one_kept() {
        let node = Node::this_computer();
        let (noisy, quiet) = (tokio_util::sync::CancellationToken::new(), tokio_util::sync::CancellationToken::new());
        {
            let mut sessions = node.acp_sessions.lock().unwrap();
            sessions.insert("noisy".into(), crate::ActiveAcp::Opening { serial: 1, stop: noisy.clone() });
            sessions.insert("quiet".into(), crate::ActiveAcp::Opening { serial: 2, stop: quiet.clone() });
        }
        assert!(say_line(&node, "quiet", 2, "first".into()));
        let mut said = 0;
        while say_line(&node, "noisy", 1, "x".repeat(64 << 10)) {
            said += 1;
            assert!(said <= Replay::ENTRIES, "a session alone is still bounded");
        }
        assert!(!noisy.is_cancelled(), "refused: its own task closes it");
        // As long as one of the noisy session's: there is no room for it until room is made.
        assert!(say_line(&node, "quiet", 2, "y".repeat(64 << 10)));
        assert!(noisy.is_cancelled() && !quiet.is_cancelled());
        assert!(!node.acp_sessions.lock().unwrap().contains_key("noisy"));
        let replay = node.replay.lock().unwrap();
        assert_eq!(replay.held.keys().collect::<Vec<_>>(), ["quiet"]);
        assert_eq!(replay.held["quiet"].frames, 2);
    }

    /// A terminal reply and permission request produced offline are delivered in order on reconnect.
    #[tokio::test]
    async fn reconnect_replays_offline_frames_until_the_hub_acknowledges_them() {
        let node = Arc::new(Node::this_computer());
        let reply = r#"{"id":7,"result":{"stopReason":"end_turn"}}"#;
        let ask = r#"{"id":"q","method":"session/request_permission"}"#;
        let stop = tokio_util::sync::CancellationToken::new();
        node.acp_sessions
            .lock()
            .unwrap()
            .insert("s".into(), crate::ActiveAcp::Opening { serial: 1, stop: stop.clone() });
        assert!(say_line(&node, "s", 1, ask.into()));
        assert!(say_line(&node, "s", 1, reply.into()));
        let (hub, device) = tokio::io::duplex(65536);
        let (read, write) = tokio::io::split(device);
        let serving = tokio::spawn(serve(node.clone(), read, write));
        let (read, mut write) = tokio::io::split(hub);
        let mut read = BufReader::new(read);
        let _hello = read_line(&mut read, MAX_LINE).await.unwrap();
        for (sequence, expected) in [(1, ask), (2, reply)] {
            let line = read_line(&mut read, MAX_LINE).await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_str::<FromNode>(&line).unwrap(),
                FromNode::AcpDelivery { id: "s".into(), sequence, line: expected.into() }
            );
            let ack = serde_json::to_string(&ToNode::AcpAck { id: "s".into(), sequence }).unwrap();
            write.write_all(format!("{ack}\n").as_bytes()).await.unwrap();
        }
        write.shutdown().await.unwrap();
        serving.await.unwrap().unwrap();
        stop.cancel();
        assert!(say_line(&node, "s", 1, reply.into()));
        assert_eq!(node.replay.lock().unwrap().bytes, 0);
    }

    /// Frames owed while the link was down, every byte of them escaped and as many as the store
    /// takes, are all handed over on the next link, which goes on working: taking up what is
    /// owed never stops the link it is taken up on.
    #[tokio::test]
    async fn reconnect_hands_over_a_full_store_of_escaped_frames() {
        let node = Arc::new(Node::this_computer());
        let stop = tokio_util::sync::CancellationToken::new();
        node.acp_sessions.lock().unwrap().insert("s".into(), crate::ActiveAcp::Opening { serial: 1, stop });
        // Each line grows sixfold as JSON: a megabyte said is six on the link.
        let line = "\u{1}".repeat(1 << 20);
        let mut kept = Vec::new();
        while say_line(&node, "s", 1, line.clone()) {
            kept.push("s");
        }
        let owed = node.replay.lock().unwrap().bytes;
        assert!(kept.len() >= 4 && owed <= Replay::BYTES && owed > Replay::BYTES - (7 << 20), "{owed}");
        let (hub, device) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(device);
        let serving = tokio::spawn(serve(node.clone(), read, write));
        let (read, mut write) = tokio::io::split(hub);
        let mut read = BufReader::new(read);
        let _hello = read_line(&mut read, MAX_LINE).await.unwrap();
        let mut carried = 0;
        for (sequence, id) in (1..).zip(&kept) {
            let said = read_line(&mut read, MAX_LINE).await.unwrap().unwrap();
            carried += said.len() + 1;
            let FromNode::AcpDelivery { id: from, sequence: at, line: delivered } =
                serde_json::from_str(&said).unwrap()
            else {
                panic!("a delivery")
            };
            assert_eq!((from.as_str(), at, delivered.len()), (*id, sequence, line.len()));
            let ack = serde_json::to_string(&ToNode::AcpAck { id: from, sequence }).unwrap();
            write.write_all(format!("{ack}\n").as_bytes()).await.unwrap();
        }
        assert_eq!(carried, owed, "counted as carried");
        let ping = serde_json::to_string(&ToNode::Ping).unwrap();
        write.write_all(format!("{ping}\n").as_bytes()).await.unwrap();
        let pong = read_line(&mut read, MAX_LINE).await.unwrap().unwrap();
        assert_eq!(serde_json::from_str::<FromNode>(&pong).unwrap(), FromNode::Pong, "the link is still up");
        assert_eq!(node.replay.lock().unwrap().bytes, 0);
        write.shutdown().await.unwrap();
        serving.await.unwrap().unwrap();
    }

    /// The hub opens a session id that is already open: the earlier harness is stopped, the new
    /// one carries the id, and the earlier one's end says nothing that would close the new one.
    #[tokio::test]
    async fn a_session_opened_again_under_its_id_stops_the_earlier_harness() {
        let killed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let node = Node::this_computer().named("vps").with_harnesses(Arc::new(EchoHost { killed: killed.clone() }));
        let node = Arc::new(node);
        let (hub, device) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(device);
        tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_secs(10)));
        let (from_node, mut to_node) = tokio::io::split(hub);
        let mut heard = BufReader::new(from_node).lines();
        let say = |message: ToNode| format!("{}\n", serde_json::to_string(&message).unwrap());
        async fn next(heard: &mut tokio::io::Lines<impl tokio::io::AsyncBufRead + Unpin>) -> FromNode {
            let line = tokio::time::timeout(Duration::from_secs(5), heard.next_line()).await.unwrap();
            serde_json::from_str::<FromNode>(&line.unwrap().unwrap()).unwrap()
        }
        assert!(matches!(next(&mut heard).await, FromNode::Hello { .. }));
        let open = || ToNode::AcpOpen {
            replay: true,
            id: "a-1".into(),
            agent: "echo".into(),
            cwd: "/srv/app".into(),
            task: None,
            fabric_server_name: None,
            fabric_transport: None,
        };
        to_node.write_all(say(open()).as_bytes()).await.unwrap();
        assert!(matches!(next(&mut heard).await, FromNode::AcpOpened { .. }));
        to_node.write_all(say(open()).as_bytes()).await.unwrap();
        assert!(matches!(next(&mut heard).await, FromNode::AcpOpened { .. }), "no close of the earlier one");
        for _ in 0..100 {
            if killed.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(killed.load(Ordering::SeqCst), 1, "the earlier harness was stopped");
        // The id still reaches the new harness.
        to_node
            .write_all(say(ToNode::AcpSend { sequence: 1, id: "a-1".into(), line: "hi".into() }).as_bytes())
            .await
            .unwrap();
        assert_eq!(
            next(&mut heard).await,
            FromNode::AcpDelivery { id: "a-1".into(), sequence: 1, line: "echo: hi in /srv/app".into() }
        );
        assert_eq!(node.acp_sessions.lock().unwrap().len(), 1);
    }

    /// Links that start at the same moment leave the newest one current, whatever order their
    /// steps interleave in; and a link whose serving is dropped (not ended) is no longer current.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_newest_link_is_current_and_a_dropped_serve_lets_go() {
        let node = Arc::new(Node::this_computer().named("laptop"));
        let mut kept = Vec::new();
        let mut serving = Vec::new();
        for _ in 0..16 {
            let (hub, device) = tokio::io::duplex(1 << 16);
            let (read, write) = tokio::io::split(device);
            serving.push(tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_secs(10))));
            kept.push(hub);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        // The current link is the one with the last number: a pong-less `tell` reaches only it.
        tell(&node, FromNode::Pong);
        let mut reached = 0;
        for hub in &mut kept {
            let mut lines = BufReader::new(hub).lines();
            while let Ok(Ok(Some(line))) = tokio::time::timeout(Duration::from_millis(50), lines.next_line()).await {
                if line.contains("pong") {
                    reached += 1;
                }
            }
        }
        assert_eq!(reached, 1, "exactly one link is current");
        for task in serving {
            task.abort();
            let _ = task.await;
        }
        assert!(node.current.lock().unwrap().is_none(), "a dropped serve is no longer current");
    }

    /// A harness that takes a while to start: its process exists before it is handed back.
    struct SlowHost {
        killed: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl crate::HarnessHost for SlowHost {
        fn declarations(&self) -> Vec<nypi_node_proto::HarnessDeclaration> {
            Vec::new()
        }

        async fn spawn(&self, _agent: &str, _cwd: &str, _task: Option<&str>) -> Result<crate::HarnessProcess, String> {
            let (ours, _theirs) = tokio::io::duplex(1 << 10);
            let (reader, writer) = tokio::io::split(ours);
            let killed = self.killed.clone();
            let process = crate::HarnessProcess {
                reader: Box::new(reader),
                writer: Box::new(writer),
                stderr: None,
                killer: Some(Box::new(move || {
                    killed.fetch_add(1, Ordering::SeqCst);
                })),
            };
            tokio::time::sleep(Duration::from_millis(300)).await;
            Ok(process)
        }
    }

    /// A close that comes while the harness is still starting stops it: nothing is left running.
    #[tokio::test]
    async fn a_session_closed_while_it_starts_leaves_nothing_running() {
        let killed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let node =
            Arc::new(Node::this_computer().named("vps").with_harnesses(Arc::new(SlowHost { killed: killed.clone() })));
        let (hub, device) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(device);
        tokio::spawn(serve_with_lease(node.clone(), read, write, Duration::from_secs(10)));
        let (from_node, mut to_node) = tokio::io::split(hub);
        let mut heard = BufReader::new(from_node).lines();
        let say = |message: ToNode| format!("{}\n", serde_json::to_string(&message).unwrap());
        assert!(heard.next_line().await.unwrap().unwrap().contains("hello"));
        let open = ToNode::AcpOpen {
            replay: true,
            id: "a-1".into(),
            agent: "slow".into(),
            cwd: "/srv/app".into(),
            task: None,
            fabric_server_name: None,
            fabric_transport: None,
        };
        to_node.write_all(say(open).as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(node.acp_sessions.lock().unwrap().contains_key("a-1"), "known while it starts");
        to_node.write_all(say(ToNode::AcpClose { id: "a-1".into() }).as_bytes()).await.unwrap();
        let closed: FromNode = serde_json::from_str(&heard.next_line().await.unwrap().unwrap()).unwrap();
        assert!(matches!(closed, FromNode::AcpClosed { id, .. } if id == "a-1"), "the hub is told it is closed");
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(killed.load(Ordering::SeqCst), 1, "the harness it started was stopped");
        assert!(node.acp_sessions.lock().unwrap().is_empty());
    }
}
