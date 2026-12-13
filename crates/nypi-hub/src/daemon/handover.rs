//! Handing the hub over (decision D95). There is one hub at a time: its key moves with it, and
//! its epoch says which is the current one.
//!
//! A planned move (`nypi hub here` on a personal node, a `move` link): the hub stops taking new
//! work (the scheduler and the watchdog pause, and no Global Duty Review starts), lets the
//! Principal's activation finish for up to `hub.handoverWaitSeconds`, and stops what runs at its
//! next tool boundary, leaving it in the ledger as interrupted. It sends the last difference on
//! top of the target's standby copy at epoch N; when the target has applied it, the old hub
//! becomes a node at N+1, tells every linked node where the hub is now, stops its board, and
//! only then says `released`. The persisted node role and release form the commit. Before it an
//! abort resumes the old hub. After it the target can query the retired node over pinned TLS.
//!
//! Stepping down: a hub shown a higher epoch by its own key (`higher.rs`, decision D133) stops at
//! once, sets its state aside under `diverged/`, becomes a node at that epoch, and tells the user,
//! through the new hub when it next links, where its state went.

use super::*;
use nypi_mesh::pairing::{Peer, PeerKind, Peers, Trust};
use nypi_mesh::standby::{self, Said};

/// How the hub's work ended when it was handed over.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Another machine is the hub at `epoch`; this one is its node.
    Moved { epoch: u64 },
    /// The move did not happen: the hub starts again at its epoch.
    Resume { reason: String },
    /// Another hub holds `epoch`; this one's state is under `aside`.
    SteppedDown { epoch: u64, aside: PathBuf },
}

/// How the hub's service ended.
pub enum Ended {
    /// It was stopped.
    Stopped,
    /// It was handed over, or stepped down; `outcome` says how it turned out.
    Handover(Arc<Handover>),
    /// It never started: its conversation could not open (the Principal's accepted work does
    /// not read). Nothing ran, nothing was resumed, and the reason is the error's.
    Failed(String),
}

/// What the hub is doing about being handed over (decision D132). A move and a step-down both
/// write `instance.json`, and a step-down sets the state aside under `diverged/`: exactly one of
/// them may, so every change of mode is made under one lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Idle,
    /// A move is under way. `higher` is a step-down heard meanwhile: the move settles it at its
    /// next check, abandoning the move and stepping down, since a hub at a higher epoch exists
    /// and the move's target would be one more.
    Moving { higher: Option<u64> },
    /// Stepping down for the hub at this epoch, with no move under way: no move may begin, and
    /// the service's end steps down.
    SteppingDown(u64),
    /// The step-down was taken in hand (by the service's end, or by a move that met a higher
    /// epoch): once only, so the state is never set aside twice.
    SteppedDown,
    /// The move's target applied the last difference and this machine is becoming its node: a
    /// higher epoch heard from now on is the new hub's to hear, not this one's.
    Moved,
}

#[derive(Default)]
pub struct Handover {
    /// The scheduler and the watchdog stop.
    pub(crate) pause: CancellationToken,
    /// All work stops.
    pub(crate) stop: CancellationToken,
    /// Shared with every runtime of the hub: a run stopped while it is on stays running in the
    /// ledger, for the hub that takes over (decision D95).
    pub(crate) flag: nypi_core::runtime::HandingOver,
    mode: Mutex<Mode>,
    ended: tokio::sync::Notify,
    has_ended: AtomicBool,
    outcome: Mutex<Option<Outcome>>,
    done: tokio::sync::Notify,
}

impl Handover {
    /// The moves of a hub served on a runtime whose flag is `flag` (decision D156): the runtime
    /// was made with it, and every runtime the hub makes is given it.
    pub(crate) fn of(flag: nypi_core::runtime::HandingOver) -> Handover {
        Handover { flag, ..Default::default() }
    }

    /// A move begins; false when one is under way already, or the hub is stepping down.
    pub(crate) fn begin(&self) -> bool {
        let mut mode = self.mode.lock().unwrap();
        match *mode {
            Mode::Idle => {
                *mode = Mode::Moving { higher: None };
                true
            }
            _ => false,
        }
    }

    /// Another hub holds `epoch`: stop, and step down. During a move, the move steps down at its
    /// next check; once its target has applied the last difference, this is not the hub any more.
    /// It takes a proven epoch and no number (decision D133): stopping the hub and setting its
    /// state aside for a claim would let anyone who can make one do it.
    pub(crate) fn step_down(&self, proven: nypi_mesh::epoch::ProvenEpoch) {
        let epoch = proven.get();
        {
            let mut mode = self.mode.lock().unwrap();
            *mode = match *mode {
                Mode::Idle => Mode::SteppingDown(epoch),
                Mode::SteppingDown(held) => Mode::SteppingDown(held.max(epoch)),
                Mode::Moving { higher } => Mode::Moving { higher: Some(higher.unwrap_or(0).max(epoch)) },
                Mode::Moved | Mode::SteppedDown => {
                    return log(&format!("another hub holds epoch {epoch}; this one is handed over already"));
                }
            };
        }
        log(&format!("another hub holds epoch {epoch}: this one steps down"));
        self.stop.cancel();
    }

    /// The epoch to step down for, when the hub is stepping down with no move under way, taken
    /// once: the service's end is then what steps down. A move settles a step-down itself.
    pub(crate) fn take_step_down(&self) -> Option<u64> {
        let mut mode = self.mode.lock().unwrap();
        match *mode {
            Mode::SteppingDown(epoch) => {
                *mode = Mode::SteppedDown;
                Some(epoch)
            }
            _ => None,
        }
    }

    /// Whether the move may go on: Err with the epoch to step down for when a higher one was
    /// heard while it ran, which the move then steps down for (and nothing else does).
    fn may_go_on(&self) -> Result<(), u64> {
        let mut mode = self.mode.lock().unwrap();
        match *mode {
            Mode::Moving { higher: Some(epoch) } => {
                *mode = Mode::SteppedDown;
                Err(epoch)
            }
            _ => Ok(()),
        }
    }

    /// The move goes through, if no higher epoch was heard first; from now on none is acted on.
    fn commit(&self, persist: impl FnOnce() -> std::io::Result<()>) -> Result<std::io::Result<()>, u64> {
        let mut mode = self.mode.lock().unwrap();
        match *mode {
            Mode::Moving { higher: Some(epoch) } => {
                *mode = Mode::SteppedDown;
                Err(epoch)
            }
            Mode::Moving { higher: None } => {
                // A failed rename leaves the active hub responsible for higher epoch proofs.
                let saved = persist();
                if saved.is_ok() {
                    *mode = Mode::Moved;
                }
                Ok(saved)
            }
            _ => Ok(Err(std::io::Error::other("no handover in progress"))),
        }
    }

    pub(crate) fn mode(&self) -> Mode {
        *self.mode.lock().unwrap()
    }

    pub(crate) fn work_has_ended(&self) {
        self.has_ended.store(true, Ordering::SeqCst);
        self.ended.notify_waiters();
    }

    async fn work_ended(&self) {
        loop {
            let notified = self.ended.notified();
            if self.has_ended.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn finish(&self, outcome: Outcome) {
        *self.outcome.lock().unwrap() = Some(outcome);
        self.done.notify_waiters();
    }

    /// How the handover turned out, once it has.
    pub async fn outcome(&self) -> Outcome {
        loop {
            let notified = self.done.notified();
            if let Some(outcome) = self.outcome.lock().unwrap().clone() {
                return outcome;
            }
            notified.await;
        }
    }
}

/// This machine's own key in the register as a personal machine, so that it can link to the hub
/// as a node once another machine is the hub.
pub(crate) fn ensure_own_peer(paths: &Paths) {
    let Some(instance) = nypi_mesh::instance::Instance::load(paths) else { return };
    let Ok(key) = nypi_node::identity::Identity::load_or_create(&paths.device_key()) else { return };
    let peers = Peers::open(paths);
    if peers.get(&key.fingerprint()).is_some() {
        return;
    }
    let me = Peer {
        name: instance.name.clone(),
        trust: Trust::Personal,
        instance_id: instance.instance_id.clone(),
        kind: PeerKind::Machine,
        system: nypi_mesh::pairing::system(),
        ..Default::default()
    };
    if let Err(why) = peers.add(&key.fingerprint(), me) {
        log(&format!("the hub's own machine is not in the register: {why}"));
    }
}

/// The hub machine's own settings for a move, which goes on when they do not read (decision
/// D156): the log says why, and the move waits as long as the defaults say.
fn hub_settings(paths: &Paths) -> nypi_core::config::Settings {
    nypi_core::config::KeptSettings::home(paths).now(|why| log(&format!("warning: {why}")))
}

/// Whether the Principal is in an activation, as its process last wrote: a status left by a
/// process that is gone is no activation, since the activation went with it.
fn principal_active(paths: &Paths) -> bool {
    nypi_core::principal::saved_status(paths).is_some_and(|saved| saved.status.active.is_some())
}

/// Wait for the Principal's activation to end, for at most `wait`.
async fn principal_idle(paths: &Paths, wait: Duration) {
    let until = tokio::time::Instant::now() + wait;
    while tokio::time::Instant::now() < until {
        if !principal_active(paths) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    log("the Principal's activation did not end in time; it is cut off and taken up again by the new hub");
}

/// Stop every piece of work, as a restart would, and wait until it has stopped.
async fn stop_work(remote: &Arc<remote::Remote>) -> Result<(), String> {
    let handover = &remote.handover;
    handover.pause.cancel();
    // The Principal starts no review from here on (decision D145).
    handover.flag.begin();
    let settings = hub_settings(&remote.paths);
    principal_idle(&remote.paths, Duration::from_secs(settings.hub.handover_wait_seconds)).await;
    // The board stops before the work is quiesced and long before the last difference is
    // scanned: a setting, a prompt, or an answer written through it after that scan would be
    // left behind on this machine and lost to the new hub. It is stopped after the Principal's
    // grace, so a question asked meanwhile can still be answered on it; stopping is idempotent,
    // and a move that does not happen ends this hub with code 75, so the supervisor starts it
    // and its board again.
    stop_board(remote);
    handover.flag.set(true);
    let thread = remote.primary.thread();
    thread.send(Request::new(Some("handover".into()), Command::Abort));
    for _ in 0..100 {
        if !thread.busy() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    handover.stop.cancel();
    // Authority cannot be released while any of the old services still takes work.
    tokio::time::timeout(Duration::from_secs(30), handover.work_ended())
        .await
        .map_err(|_| "the hub did not finish stopping its work".to_string())?;
    Ok(())
}

/// The board stops with the hub: what it shows is the new hub's now. The board this hub hosts
/// (decision D127) is stopped in the process; a board of its own process, as before D127, by the
/// pid its file names.
fn stop_board(remote: &remote::Remote) {
    if let Some(board) = &remote.board {
        board.stop();
    }
    let paths = &remote.paths;
    let file = paths.home.join("run").join("board.json");
    let serving: Value =
        std::fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
    // A hosted board's file names a hub's process, never a board's own (decision D132).
    let hosted = serving["hosted"].as_bool().unwrap_or(false);
    if !hosted
        && let Some(board) = nypi_vault::process_status::Process::recorded(&file)
        && board.pid() != std::process::id()
    {
        // Only that very board is signalled, never a process that got its pid (decision D133).
        board.signal(libc::SIGTERM);
    }
}

/// A personal machine takes the hub's place (`move` link). Nothing on this side changes until
/// the target has said what its copy has: a link that never says it leaves the hub as it was,
/// working. Then the work stops, and nothing else changes until the target has applied the last
/// difference; then this hub becomes its node. `stop` is the link's own (the machine was
/// unpaired, or the hub stopped): until the target has applied the copy it ends the move, which
/// then did not happen. A higher epoch heard while the move runs wins: the move is abandoned and
/// this hub steps down (decision D132), checked once the work has ended and again before the
/// hub becomes the target's node.
///
/// A move that does not happen is told to the target (`Said::Abandoned`, once, written and
/// flushed within `SAY_WAIT`) before the handover is finished: finishing lets the service end
/// and the process exit, which could otherwise cut the link before the word is out and leave the
/// target waiting on a move nobody will make.
pub(super) async fn move_out<R, W>(
    remote: &Arc<remote::Remote>,
    peer: &Peer,
    fingerprint: &str,
    read: &mut BufReader<R>,
    write: &mut W,
    via: remote::Via,
    stop: &CancellationToken,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let Err(Unmoved { reason, outcome, tell }) = moving_out(remote, peer, fingerprint, read, write, via, stop).await
    else {
        return Ok(());
    };
    let refusal = Said::Abandoned { reason: reason.clone() };
    if tell && !matches!(tokio::time::timeout(SAY_WAIT, standby::say(write, &refusal)).await, Ok(Ok(()))) {
        log(&format!("{} was not told that the move did not happen", peer.name));
    }
    if let Some(outcome) = outcome {
        remote.handover.finish(outcome);
    }
    Err(reason)
}

/// How long the target is given to take the word that a move did not happen.
const SAY_WAIT: Duration = Duration::from_secs(10);

/// A move that did not happen: why, and how the handover ends, when it had begun (the hub
/// starts again, or it steps down). `move_out` finishes the handover with it only once the
/// target has been told.
struct Unmoved {
    reason: String,
    outcome: Option<Outcome>,
    /// Whether the target is still to be told: not when writing to it has failed already, since
    /// a second word on a broken link would only fail again.
    tell: bool,
}

impl From<String> for Unmoved {
    /// Refused before the handover began: nothing of the hub changed, so nothing is finished.
    fn from(reason: String) -> Unmoved {
        Unmoved { reason, outcome: None, tell: true }
    }
}

/// `move_out`, up to its end: a move that does not happen comes back as `Unmoved`, never told
/// and never finished here.
async fn moving_out<R, W>(
    remote: &Arc<remote::Remote>,
    peer: &Peer,
    fingerprint: &str,
    read: &mut BufReader<R>,
    write: &mut W,
    via: remote::Via,
    stop: &CancellationToken,
) -> Result<(), Unmoved>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let handover = remote.handover.clone();
    let paths = &remote.paths;
    // Heard before anything stops (decision D95): the old hub stops its work only for a move that
    // can go through, never for a link that went quiet or said something else.
    let heard = tokio::select! {
        heard = tokio::time::timeout(Duration::from_secs(30), standby::hear(read)) => heard,
        _ = stop.cancelled() => return Err(Unmoved::from("the link was closed".to_string())),
    };
    // A restarted active hub is authoritative evidence that the earlier attempt aborted.
    // During an in-flight decision silence leaves the target prepared for another query.
    if matches!(heard, Ok(Ok(Said::Confirm { .. }))) {
        if handover.mode() == Mode::Idle {
            // The answer to a confirmation, not a move of this hub's: nothing to finish, and
            // nothing more to say when the answer could not be written.
            standby::say(write, &Said::Abandoned { reason: "the hub did not commit this move".into() })
                .await
                .map_err(|e| Unmoved { reason: e.to_string(), outcome: None, tell: false })?;
        }
        return Ok(());
    }
    let Ok(Ok(Said::Have { manifest, direct })) = heard else {
        return Err(Unmoved::from("the machine did not say what its copy has".to_string()));
    };
    if !handover.begin() {
        return Err(Unmoved::from("a move of the hub is under way already, or it is stepping down".to_string()));
    }
    log(&format!("{} takes the hub's place; stopping work", peer.name));
    let failed = |reason: String| {
        handover.flag.set(false);
        // A higher epoch heard meanwhile is what the hub does instead of starting again.
        if let Err(higher) = handover.may_go_on() {
            log(&format!("the move to {} did not happen ({reason}); a higher epoch was heard", peer.name));
            return Unmoved { reason, outcome: Some(settle_step_down(remote, higher)), tell: true };
        }
        log(&format!("the move to {} did not happen ({reason}); the hub starts again", peer.name));
        Unmoved { outcome: Some(Outcome::Resume { reason: reason.clone() }), reason, tell: true }
    };
    stop_work(remote).await.map_err(&failed)?;
    if let Err(higher) = handover.may_go_on() {
        return Err(abandoned(remote, higher));
    }
    if stop.is_cancelled() {
        return Err(failed("the link was closed".into()));
    }
    // The hub registered itself at startup. The final scan only reads the quiesced state.
    let instance = nypi_mesh::instance::Instance::load(paths)
        .filter(|i| i.is_hub())
        .ok_or_else(|| failed("missing active hub instance".into()))?;
    let epoch = instance.epoch.max(1);
    let next = epoch.checked_add(1).ok_or_else(|| failed("hub epoch exhausted".into()))?;
    let settings = nypi_core::config::Settings::load(paths, &paths.home).map_err(|e| failed(e.to_string()))?;
    let settings = crate::mesh::settings(&settings);
    let batch = {
        let paths = paths.clone();
        tokio::task::spawn_blocking(move || nypi_mesh::state::difference(&paths, &settings, &manifest))
            .await
            .map_err(|e| failed(e.to_string()))?
            .map_err(|e| failed(format!("{e:#}")))?
    };
    let release = nypi_mesh::instance::Release {
        id: nypi_mesh::instance::new_id(),
        retiring_epoch: epoch,
        target_epoch: next,
        target_peer: fingerprint.to_owned(),
        target_instance: peer.instance_id.clone(),
        digest: batch.digest.clone(),
    };
    let rate = standby::rate(via == remote::Via::Relayed, remote.relay_kbps.load(Ordering::SeqCst));
    let sent = tokio::select! {
        sent = standby::send_batch(write, epoch, Some(release.clone()), batch, rate) => sent.map_err(|error| error.to_string()),
        _ = stop.cancelled() => Err("the link was closed".to_string()),
    };
    sent.map_err(&failed)?;
    let applied = tokio::select! {
        applied = tokio::time::timeout(APPLY_WAIT, standby::hear(read)) => applied,
        _ = stop.cancelled() => return Err(failed("the link was closed before the copy was applied".into())),
    };
    match applied {
        Ok(Ok(Said::Prepared { release: checked })) if checked == release => {}
        Ok(Ok(Said::Rejected { reason })) => {
            return Err(failed(format!("the copy did not check out: {reason}")));
        }
        _ => return Err(failed("the machine went away before it applied the copy".into())),
    }
    // The last check: from here on this machine becomes the target's node, and a higher epoch
    // heard later is the new hub's business.
    let node = nypi_mesh::instance::Instance {
        mode: nypi_mesh::instance::Mode::Node,
        release: Some(release.clone()),
        epoch: next,
        epoch_proof: None,
        trust: Trust::Personal,
        direct: direct.clone(),
        down: false,
        ..instance
    };
    match handover.commit(|| node.save(paths)) {
        Err(higher) => return Err(abandoned(remote, higher)),
        Ok(result) => result.map_err(|error| failed(error.to_string()))?,
    }
    // A rename that succeeded is final, even when syncing its directory fails. An epoch
    // announcement, like a release reply, must wait for the directory sync.
    let durable = standby::confirm_durable(paths, &release);
    if durable.is_ok() {
        remote.nodes.tell_paired(next, &direct, nypi_mesh::epoch::prove_here(paths, next));
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    remote.live.close_all();
    // The board was stopped with the work (`stop_work`), before the last difference.
    handover.flag.set(false);
    match durable {
        Ok(()) => {
            let _ = standby::say(write, &Said::Released { release }).await;
        }
        Err(error) => log(&format!("release awaits durable confirmation: {error}")),
    }
    log(&format!("{} is the hub now, at epoch {next}; this machine is its node", peer.name));
    handover.finish(Outcome::Moved { epoch: next });
    Ok(())
}

/// How long a move or a standby copy waits for the target to apply a batch.
const APPLY_WAIT: Duration = Duration::from_secs(600);

/// A move given up for a higher epoch heard while it ran: the target is told (by `move_out`),
/// so it keeps its home as it was, and this hub steps down.
fn abandoned(remote: &Arc<remote::Remote>, higher: u64) -> Unmoved {
    let reason = format!("another hub holds epoch {higher}");
    remote.handover.flag.set(false);
    Unmoved { reason, outcome: Some(settle_step_down(remote, higher)), tell: true }
}

/// Step down for `higher` once the work has ended, as the service's end does when no move is
/// under way: the one place a move that met a higher epoch does it. The outcome is the
/// handover's to finish with once the target has been told.
fn settle_step_down(remote: &Arc<remote::Remote>, higher: u64) -> Outcome {
    remote.live.close_all();
    step_down(&remote.paths, higher)
}

/// Keep a personal node's standby copy current (`standby` link) until the link ends.
pub(super) async fn serve_copy<R, W>(
    remote: &Arc<remote::Remote>,
    read: &mut BufReader<R>,
    write: &mut W,
    via: remote::Via,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let paths = &remote.paths;
    let Ok(Ok(Said::Have { mut manifest, .. })) =
        tokio::time::timeout(Duration::from_secs(30), standby::hear(read)).await
    else {
        return;
    };
    let relayed = via == remote::Via::Relayed;
    let settings = hub_settings(paths);
    let mut schedule = standby::Schedule::new(settings.hub.standby_minutes, relayed);
    // A decision of the Principal's is what changes the state worth copying soon: its
    // activations end on the conversation's records, so nothing is looked at on disk meanwhile.
    let mut records = remote.primary.thread().records();
    let mut decided = false;
    let mut cache = nypi_mesh::state::StateCache::default();
    loop {
        if remote.handover.stop.is_cancelled() {
            return;
        }
        let now = tokio::time::Instant::now();
        if schedule.due(now, decided) {
            decided = false;
            let epoch = nypi_mesh::instance::Instance::load(paths).map_or(1, |instance| instance.epoch.max(1));
            let settings = match nypi_core::config::Settings::load(paths, &paths.home) {
                Ok(settings) => crate::mesh::settings(&settings),
                Err(error) => {
                    let reason = format!("standby settings: {error}");
                    log(&reason);
                    let _ = standby::say(write, &Said::Rejected { reason }).await;
                    return;
                }
            };
            // What the hub knew of each file at the last batch goes in and comes back (D99).
            let pieces = {
                let (paths, have, mut held) = (paths.clone(), manifest.clone(), std::mem::take(&mut cache));
                let made = tokio::task::spawn_blocking(move || {
                    let pieces = nypi_mesh::state::difference_cached(&paths, &settings, &have, &mut held);
                    (pieces, held)
                });
                match made.await {
                    Ok((Ok(pieces), held)) => {
                        cache = held;
                        pieces
                    }
                    Ok((Err(error), _)) => {
                        let reason = format!("standby batch: {error:#}");
                        log(&reason);
                        let _ = standby::say(write, &Said::Rejected { reason }).await;
                        return;
                    }
                    Err(_) => return,
                }
            };
            let rate = standby::rate(relayed, remote.relay_kbps.load(Ordering::SeqCst));
            if standby::send_batch(write, epoch, None, pieces, rate).await.is_err() {
                return;
            }
            // A machine that never answers would hold this link, and its copy's place, for good.
            match tokio::time::timeout(APPLY_WAIT, standby::hear(read)).await {
                Ok(Ok(Said::Applied { manifest: now })) => manifest = now,
                // Reconnect to get the receiver's reconciled base, including partial writes.
                Ok(Ok(Said::Rejected { reason })) => {
                    log(&format!("standby batch rejected: {reason}"));
                    return;
                }
                _ => return,
            }
            schedule.last = Some(tokio::time::Instant::now());
        }
        let next = schedule.next_due(decided).unwrap_or_else(tokio::time::Instant::now);
        tokio::select! {
            _ = tokio::time::sleep_until(next) => {}
            heard = records.recv() => match heard {
                Ok(out) => decided |= matches!(out.record.body, crate::records::FromHub::ActivationFinished(_)),
                // Some went by unread: one of them may have been a decision.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => decided = true,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            },
            _ = remote.handover.stop.cancelled() => return,
        }
    }
}

/// After the work stopped for a step-down: set the state aside, become a node at the higher
/// epoch, and keep a note for the user, which goes through the new hub when this machine links.
pub(super) fn step_down(paths: &Paths, higher: u64) -> Outcome {
    let settings = crate::mesh::read(paths);
    let instance = nypi_mesh::instance::Instance::load(paths).unwrap_or_default();
    let aside = match nypi_mesh::state::set_aside(paths, &settings, instance.epoch) {
        Ok(aside) => aside,
        Err(error) => {
            log(&format!("the hub's state could not be set aside ({error:#}); it stays where it is"));
            paths.home.clone()
        }
    };
    let node = nypi_mesh::instance::Instance {
        mode: nypi_mesh::instance::Mode::Node,
        epoch: higher,
        epoch_proof: None,
        trust: Trust::Personal,
        direct: Vec::new(),
        down: false,
        ..instance.clone()
    };
    if let Err(error) = node.save(paths) {
        log(&format!("instance.json was not written: {error}"));
    }
    let note = format!(
        "{} was the hub at epoch {} and another machine holds the hub at epoch {higher}, so it stepped down and is a \
         node now. What it held is kept there under {}; nothing was merged.",
        instance.name,
        instance.epoch,
        aside.display()
    );
    let _ = std::fs::create_dir_all(paths.home.join("run"));
    let _ = std::fs::write(paths.pending_notice(), note);
    log(&format!("stepped down: a node at epoch {higher}; the state is under {}", aside.display()));
    Outcome::SteppedDown { epoch: higher, aside }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_mesh::epoch::{self, ProvenEpoch};

    fn proven(epoch: u64) -> ProvenEpoch {
        let key = nypi_node::identity::Identity::generate().unwrap();
        epoch::check(&key.fingerprint(), &epoch::prove(&key, epoch)).unwrap()
    }

    /// Decision D132: a move and a step-down never both act. A hub stepping down begins no move;
    /// a higher epoch heard during a move is the move's to settle (abandoned at its next check,
    /// and only once); one heard after the move went through is not acted on.
    #[test]
    fn a_move_and_a_step_down_never_both_act() {
        let handover = Handover::default();
        handover.step_down(proven(5));
        assert!(handover.stop.is_cancelled());
        assert!(!handover.begin(), "no move begins while the hub steps down");
        handover.step_down(proven(7));
        assert_eq!(handover.take_step_down(), Some(7), "the highest epoch heard");
        assert_eq!(handover.take_step_down(), None, "taken once");
        assert!(!handover.begin());

        let handover = Handover::default();
        assert!(handover.begin());
        assert!(!handover.begin(), "one move at a time");
        assert_eq!(handover.may_go_on(), Ok(()));
        handover.step_down(proven(9));
        assert_eq!(handover.take_step_down(), None, "the service's end leaves it to the move");
        assert!(
            matches!(handover.commit(|| panic!("higher epoch")), Err(9)),
            "the move is abandoned for the higher epoch"
        );
        assert_eq!(handover.mode(), Mode::SteppedDown);
        assert_eq!(handover.may_go_on(), Ok(()), "and settled once");
        assert_eq!(handover.take_step_down(), None);

        let handover = Handover::default();
        assert!(handover.begin());
        handover.step_down(proven(4));
        assert_eq!(handover.may_go_on(), Err(4), "checked once the work has ended");

        let handover = Handover::default();
        assert!(handover.begin());
        handover.commit(|| Ok(())).unwrap().unwrap();
        let stop = handover.stop.is_cancelled();
        handover.step_down(proven(12));
        assert_eq!(handover.mode(), Mode::Moved, "a moved hub is not the one to step down");
        assert_eq!(handover.stop.is_cancelled(), stop);
        assert_eq!(handover.take_step_down(), None);
    }

    /// The status is written wrapped (`SavedStatus`): an activation under way in a live process
    /// is waited for; none, or one whose process is gone, is not.
    #[test]
    fn the_principal_is_active_only_in_an_activation_of_a_live_process() {
        use nypi_core::principal::{ActivationView, PrincipalStatus, SavedStatus};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        assert!(!principal_active(&paths), "no status written");
        let view = ActivationView {
            id: "a-1".into(),
            priority: nypi_core::principal::Priority::P1,
            kind: "user".into(),
            topic: "push the branch".into(),
            steps: 2,
            created: "2026-11-30T00:00:00Z".into(),
        };
        let write = |pid: u32, active: Option<ActivationView>| {
            let saved =
                SavedStatus { pid, status: PrincipalStatus { active, ..Default::default() }, ..Default::default() };
            std::fs::create_dir_all(paths.principal_status().parent().unwrap()).unwrap();
            std::fs::write(paths.principal_status(), serde_json::to_string(&saved).unwrap()).unwrap();
        };
        write(std::process::id(), Some(view.clone()));
        assert!(principal_active(&paths), "an activation in this live process");
        write(std::process::id(), None);
        assert!(!principal_active(&paths));
        // A pid no process has: what it was doing went with it.
        write(i32::MAX as u32, Some(view));
        assert!(!principal_active(&paths));
    }
}
