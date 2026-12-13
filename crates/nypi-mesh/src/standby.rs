//! Standby copies and moves over a machine's link (decision D95). After the welcome on a
//! `standby` or `move` link, the node says what its copy has (`have`); the hub sends batches,
//! each a header line, then one line and its bytes per file, and the node answers `applied` with
//! its manifest, or `rejected`, after which the next link advertises the bytes still on disk. A
//! prepared move awaits the hub's durable release or an explicit abort, including across reconnects.
//!
//! The hub sends a batch every `hub.standbyMinutes`, or a minute after a decision of the
//! Principal when one came sooner. Over a relayed link a batch goes at most every 30 minutes, at
//! no more than half the relay's per-link rate, so standby copies never crowd the relay.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;

use nypi_vault::home::Paths;

use crate::MeshSettings;
use crate::instance::{Instance, Release};
use crate::pairing::{Purpose, Way};
use crate::state::{Batch, Entry, Manifest, Piece};

/// The longest message line: a manifest of many files.
const MAX_LINE: usize = 32 << 20;
/// The largest single file a batch carries.
const MAX_FILE: u64 = 1 << 30;
/// The most files one batch carries: a header's `count` is the hub's word, and a batch is held
/// in memory before it is applied, so neither its count nor its size is taken unchecked.
const MAX_PIECES: usize = 1_000_000;
/// The most bytes one batch carries, all its files together.
const MAX_BATCH: u64 = 4 << 30;
/// What is set aside for a file before any of it has come.
const CHUNK: u64 = 64 << 10;
/// Between two batches over a relayed link, at least.
pub const RELAYED_EVERY: Duration = Duration::from_secs(30 * 60);
/// A decision of the Principal brings a batch forward, but not sooner than this after the last.
pub const AFTER_A_DECISION: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Said {
    /// Node to hub: what its copy has; in a move, also this machine's own direct addresses.
    Have {
        manifest: Manifest,
        #[serde(default)]
        direct: Vec<String>,
    },
    /// Hub to node: `count` files follow.
    Batch {
        epoch: u64,
        count: usize,
        digest: String,
        #[serde(default)]
        release: Option<Release>,
    },
    Applied {
        manifest: Manifest,
    },
    /// The target checked every byte and durably recorded which release it awaits.
    Prepared {
        release: Release,
    },
    /// Recovery asks only about an existing move, never starts another.
    Confirm {
        release: Release,
    },
    Rejected {
        reason: String,
    },
    /// Hub to node, in a move: the old hub stepped down; this machine is the hub at `epoch`.
    Released {
        release: Release,
    },
    /// Hub to node, in a move: the move did not happen.
    Abandoned {
        reason: String,
    },
}

pub async fn say<W: AsyncWrite + Unpin>(write: &mut W, said: &Said) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(said).map_err(std::io::Error::other)?;
    line.push(b'\n');
    write.write_all(&line).await?;
    write.flush().await
}

pub async fn hear<R: AsyncBufRead + Unpin>(read: &mut R) -> std::io::Result<Said> {
    let line = nypi_node::lines::read_line(read, MAX_LINE)
        .await?
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the link closed"))?;
    serde_json::from_str(&line).map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// Send `pieces` as one batch at `epoch`, at no more than `rate` bytes a second (0: no limit).
pub async fn send_batch<W: AsyncWrite + Unpin>(
    write: &mut W,
    epoch: u64,
    release: Option<Release>,
    batch: Batch,
    rate: u64,
) -> std::io::Result<()> {
    let Batch { pieces, digest } = batch;
    say(write, &Said::Batch { epoch, count: pieces.len(), release, digest }).await?;
    let started = Instant::now();
    let mut sent = 0u64;
    for piece in pieces {
        let mut header = serde_json::to_vec(&piece.entry).map_err(std::io::Error::other)?;
        header.push(b'\n');
        write.write_all(&header).await?;
        for chunk in piece.bytes.chunks(64 * 1024) {
            write.write_all(chunk).await?;
            sent += chunk.len() as u64;
            if rate > 0 {
                let due = started + Duration::from_secs_f64(sent as f64 / rate as f64);
                tokio::time::sleep_until(due).await;
            }
        }
    }
    write.flush().await
}

/// Read the `count` files of a batch whose header was heard.
pub async fn read_batch<R: AsyncBufRead + Unpin>(read: &mut R, count: usize) -> std::io::Result<Vec<Piece>> {
    read_batch_within(read, count, MAX_PIECES, MAX_BATCH).await
}

/// `read_batch`, refusing a batch of more than `most_pieces` files or `most_bytes` bytes before
/// it holds them.
async fn read_batch_within<R: AsyncBufRead + Unpin>(
    read: &mut R,
    count: usize,
    most_pieces: usize,
    most_bytes: u64,
) -> std::io::Result<Vec<Piece>> {
    let invalid = |why: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, why.to_string());
    if count > most_pieces {
        return Err(invalid("a batch of more files than a copy takes"));
    }
    let mut pieces = Vec::with_capacity(count.min(1024));
    let mut total = 0u64;
    for _ in 0..count {
        let line = nypi_node::lines::read_line(read, 64 * 1024)
            .await?
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the batch ended early"))?;
        let entry: Entry = serde_json::from_str(&line).map_err(|error| invalid(&error.to_string()))?;
        if entry.bytes > MAX_FILE {
            return Err(invalid("a file larger than a copy takes"));
        }
        total = total.saturating_add(entry.bytes);
        if total > most_bytes {
            return Err(invalid("a batch larger than a copy takes"));
        }
        let mut bytes = Vec::new();
        read_file(read, entry.bytes, &mut bytes).await?;
        pieces.push(Piece { entry, bytes });
    }
    Ok(pieces)
}

/// Read a file of `size` bytes into `bytes`, which grows as they come: the size is only the
/// header's word, and a gigabyte is not set aside for one that nothing follows (decision D134).
async fn read_file<R: AsyncBufRead + Unpin>(read: &mut R, size: u64, bytes: &mut Vec<u8>) -> std::io::Result<()> {
    bytes.reserve(size.min(CHUNK) as usize);
    read.take(size).read_to_end(bytes).await?;
    if bytes.len() as u64 != size {
        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "the batch ended early"));
    }
    Ok(())
}

/// When the hub sends a node its next batch.
#[derive(Clone, Debug)]
pub struct Schedule {
    pub every: Duration,
    pub relayed: bool,
    pub last: Option<Instant>,
}

impl Schedule {
    pub fn new(minutes: f64, relayed: bool) -> Schedule {
        let every = Duration::from_secs_f64((minutes.max(0.0) * 60.0).max(0.1));
        Schedule { every, relayed, last: None }
    }

    /// Whether a batch is due at `now`; `decided` when the Principal decided since the last one.
    pub fn due(&self, now: Instant, decided: bool) -> bool {
        let Some(last) = self.last else { return true };
        let since = now.saturating_duration_since(last);
        if self.relayed {
            return since >= RELAYED_EVERY.max(self.every);
        }
        since >= self.every || (decided && since >= AFTER_A_DECISION)
    }

    /// When the next batch is due, as `due` judges; None when one is due now.
    pub fn next_due(&self, decided: bool) -> Option<Instant> {
        let last = self.last?;
        let wait = match (self.relayed, decided) {
            (true, _) => RELAYED_EVERY.max(self.every),
            (false, true) => self.every.min(AFTER_A_DECISION),
            (false, false) => self.every,
        };
        Some(last + wait)
    }
}

/// The rate a batch goes at: none on a direct link, half the relay's per-link rate on a relayed
/// one (`kbps` is the relay's, as it said when the hub registered).
pub fn rate(relayed: bool, kbps: u64) -> u64 {
    if relayed && kbps > 0 { kbps * 1000 / 8 / 2 } else { 0 }
}

/// On a personal node: keep this machine's standby copy as the hub sends it, until the link
/// ends.
pub async fn keep_copy(paths: &Paths, mut linked: crate::pairing::Linked) -> std::io::Result<()> {
    // Drafts swept and orphans reconciled before the copy is advertised, under the copy lock.
    let have = {
        let paths = paths.clone();
        tokio::task::spawn_blocking(move || {
            let _held = copy_lock(&paths)?;
            crate::state::Standby::at(&paths).advertised()
        })
        .await?
        .map_err(std::io::Error::other)?
    };
    say(&mut linked.write, &Said::Have { manifest: have, direct: Vec::new() }).await?;
    loop {
        let (epoch, count, digest) = match hear(&mut linked.read).await? {
            Said::Batch { epoch, count, digest, release: None } => (epoch, count, digest),
            Said::Rejected { reason } => return Err(std::io::Error::other(reason)),
            _ => return Err(std::io::Error::other("expected a standby batch")),
        };
        let pieces = read_batch(&mut linked.read, count).await?;
        let paths = paths.clone();
        let reply = tokio::task::spawn_blocking(move || {
            let _held = copy_lock(&paths)?;
            let standby = crate::state::Standby::at(&paths);
            // A planned move, or an install that began from this copy, holds it as it is.
            if Pending::load(&paths)?.is_some()
                || standby.installing()?
                || Instance::load(&paths).is_none_or(|i| i.is_hub())
            {
                anyhow::bail!("the copy is held for promotion");
            }
            Ok(match standby.apply(epoch, Batch { digest, pieces }) {
                Ok(manifest) => Said::Applied { manifest },
                Err(reason) => {
                    standby.reconcile()?;
                    Said::Rejected { reason }
                }
            })
        })
        .await?
        .map_err(std::io::Error::other)?;
        say(&mut linked.write, &reply).await?;
    }
}

/// The node service and the user's move command share one standby directory.
///
/// Lock order (P0-2): `run/standby.lock` (this) before `run/instance.lock` (`role_lock`), as
/// `state::promote` takes them. Nothing here takes the copy lock while holding the role lock,
/// and every holder keeps it only for local disk work (a batch's apply, one settle step, an
/// install), never across the network or a sleep, so recovery is never starved by a silent hub.
type CopyLock = std::sync::Arc<nypi_vault::round_lock::RoundLock>;

fn copy_lock(paths: &Paths) -> anyhow::Result<CopyLock> {
    nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run/standby.lock"))
        .map(std::sync::Arc::new)
        .ok_or_else(|| anyhow::anyhow!("another operation holds the standby copy"))
}

/// How long the user's move command waits for the copy lock. Since every holder keeps it only
/// for a short local step, a longer wait means a stuck process, and the command says so.
const LOCK_WAIT: Duration = Duration::from_secs(60);
/// How often it looks again: the holder may be another process (the node service).
const LOCK_POLL: Duration = Duration::from_millis(200);
/// How long one recorded route is given to answer a release query.
const ASK_WAIT: Duration = Duration::from_secs(20);

/// The copy lock for the user's move command, waiting out another holder's short step.
async fn copy_lock_waiting(paths: &Paths) -> anyhow::Result<CopyLock> {
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match copy_lock(paths) {
            Ok(held) => return Ok(held),
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => tokio::time::sleep(LOCK_POLL).await,
        }
    }
}

/// A verified final batch survives a broken link or a restarted target. Keep the route that
/// actually reached the retiring machine even after other nodes hear the new hub's addresses.
#[derive(Serialize, Deserialize)]
struct Pending {
    release: Release,
    hub: String,
    ways: Vec<Way>,
    confirmed: bool,
}

/// What one round of release queries heard of the retiring machine.
enum Heard {
    /// A pinned link at the retiring epoch or later answered the query.
    Answer(Said),
    /// A pinned link opened, but no answer came: a hub in the middle of deciding a move closes
    /// such a link without one. Something holding the hub key is there.
    Silent,
    /// No recorded route opened a pinned link.
    Unreachable,
}

impl Pending {
    fn load(paths: &Paths) -> anyhow::Result<Option<Self>> {
        match std::fs::read(paths.standby().join("pending.json")) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn save(&self, paths: &Paths) -> anyhow::Result<()> {
        nypi_vault::atomic::write_private(&paths.standby().join("pending.json"), &serde_json::to_vec(self)?)?;
        std::fs::File::open(paths.standby())?.sync_all()?;
        std::fs::File::open(&paths.home)?.sync_all()?;
        Ok(())
    }

    /// Forget the planned move; the copy stays, and takes batches again.
    fn remove(paths: &Paths) -> anyhow::Result<()> {
        match std::fs::remove_file(paths.standby().join("pending.json")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        std::fs::File::open(paths.standby())?.sync_all()?;
        Ok(())
    }

    /// Forget a planned move that can no longer make this node the hub, with the install journal
    /// its promotion may have begun (`Standby::abandon_install`). The journal goes first: a crash
    /// between the two leaves the superseded record, which the next caller clears again, never
    /// a journal with no move to tell it apart from an interrupted `--force`. The caller holds
    /// the copy lock.
    fn supersede(paths: &Paths) -> anyhow::Result<()> {
        crate::state::Standby::at(paths).abandon_install()?;
        Self::remove(paths)
    }

    /// Whether this release can still make `own` the hub: it names this personal node (its key,
    /// instance, and the hub it trusts) and an epoch the node has not passed. A node at exactly
    /// the target epoch still qualifies: the retiring hub may tell its nodes the new hub's epoch
    /// before it goes, and the release is what makes this machine that hub. Past it, or on
    /// another hub, some other machine holds the role and finishing would make two hubs.
    fn names_this_node(&self, paths: &Paths, own: &Instance) -> anyhow::Result<bool> {
        Ok(!own.is_hub()
            && own.trust == crate::pairing::Trust::Personal
            && own.hub_fingerprint == self.hub
            && own.epoch <= self.release.target_epoch
            && self.release.retiring_epoch.checked_add(1) == Some(self.release.target_epoch)
            && own.instance_id == self.release.target_instance
            && nypi_node::identity::Identity::load_or_create(&paths.device_key())?.fingerprint()
                == self.release.target_peer)
    }

    fn check(&self, paths: &Paths) -> anyhow::Result<()> {
        let own = Instance::load(paths).ok_or_else(|| anyhow::anyhow!("missing node instance"))?;
        anyhow::ensure!(self.names_this_node(paths, &own)?, "release does not name this personal node and epoch");
        Ok(())
    }

    /// Ask every recorded route once whether the retiring machine released this exact
    /// transaction, holding no lock: the network may take as long as `wait` per route, and
    /// recovery (`force`, another `take_over`) must never wait on it. Only a pinned reply counts.
    async fn ask(&self, paths: &Paths, wait: Duration) -> Heard {
        let mut heard = Heard::Unreachable;
        for way in &self.ways {
            let mut linked = false;
            let query = async {
                let ways = std::slice::from_ref(way);
                let mut link = crate::pairing::link(paths, &self.hub, ways, Purpose::Move, self.release.retiring_epoch)
                    .await
                    .ok()?;
                linked = true;
                say(&mut link.write, &Said::Confirm { release: self.release.clone() }).await.ok()?;
                hear(&mut link.read).await.ok()
            };
            if let Ok(Some(answer)) = tokio::time::timeout(wait, query).await {
                return Heard::Answer(answer);
            }
            if linked {
                heard = Heard::Silent;
            }
        }
        heard
    }
}

/// What a planned move or a standby copy that can no longer be used came to (`clear_superseded`).
#[derive(Debug, PartialEq, Eq)]
pub enum Superseded {
    /// Nothing to clear.
    Nothing,
    /// This machine is the hub: its standby folder (the copy, a planned move, an install
    /// journal) was what a promotion, or a crash just after its role change, left. It is gone.
    Copy,
    /// This node can no longer finish the move it recorded (another hub holds the role, its epoch
    /// passed the target, it trusts another hub): the record is gone; the copy stays and syncs.
    Pending,
    /// Another operation holds the standby copy; nothing was looked at. Try again later.
    Busy,
}

/// Clear what a finished or overtaken move left (P0-2): on a hub, the whole standby folder (a
/// crash between `instance.json` saying `hub` and the copy's removal leaves one, with its
/// `pending.json`); on a node, a `pending.json` that can no longer name this machine the hub.
/// The hub's startup may call it; the node service, `take_over`, and `force` do.
pub fn clear_superseded(paths: &Paths) -> anyhow::Result<Superseded> {
    let Ok(_held) = copy_lock(paths) else { return Ok(Superseded::Busy) };
    clear_superseded_held(paths)
}

/// `clear_superseded`, under the copy lock the caller holds. It reads `instance.json` without
/// the role lock: the file is written whole by a rename, the one role change that could race
/// with this (`promote`) needs the copy lock held here, and the others (an address or epoch
/// heard, a hub stepping down) leave a hub's standby folder as stale as before.
fn clear_superseded_held(paths: &Paths) -> anyhow::Result<Superseded> {
    let Some(own) = Instance::load_checked(paths)? else { return Ok(Superseded::Nothing) };
    if own.is_hub() {
        match paths.standby().symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Superseded::Nothing),
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        // The role record is durable before its source goes, as in `promote`.
        std::fs::File::open(&paths.home)?.sync_all()?;
        crate::state::Standby::at(paths).forget()?;
        std::fs::File::open(&paths.home)?.sync_all()?;
        return Ok(Superseded::Copy);
    }
    match Pending::load(paths)? {
        Some(pending) if !pending.names_this_node(paths, &own)? => {
            Pending::supersede(paths)?;
            Ok(Superseded::Pending)
        }
        _ => Ok(Superseded::Nothing),
    }
}

/// What one locked step of finishing a prepared move came to.
enum Settled {
    /// This machine is the hub.
    Promoted(Instance),
    /// The release is unanswered; the move's record as it stands on disk.
    Waiting(Pending),
    /// No move awaits here any more: it was superseded, or another process settled it.
    Cleared,
}

/// The local half of finishing a prepared move, under the copy lock `held` (moved into the
/// blocking task, so a cancelled caller cannot unlock the copy while its install still runs).
async fn settle(
    paths: &Paths,
    settings: &MeshSettings,
    release: &Release,
    reply: Option<Said>,
    held: CopyLock,
) -> anyhow::Result<Settled> {
    let (paths, settings, release) = (paths.clone(), settings.clone(), release.clone());
    tokio::task::spawn_blocking(move || {
        let _held = held;
        settle_held(&paths, &settings, &release, reply)
    })
    .await?
}

/// Read the record again (another process may have settled it since it was last read), take
/// `reply` for this exact transaction, and install once the release is confirmed.
fn settle_held(
    paths: &Paths,
    settings: &MeshSettings,
    release: &Release,
    reply: Option<Said>,
) -> anyhow::Result<Settled> {
    // A hub's leftover copy, or a record this node can no longer finish, goes first.
    if clear_superseded_held(paths)? == Superseded::Pending {
        return Ok(Settled::Cleared);
    }
    let own = Instance::load_checked(paths)?.ok_or_else(|| anyhow::anyhow!("missing node instance"))?;
    if own.is_hub() {
        return Ok(Settled::Promoted(own));
    }
    let Some(mut pending) = Pending::load(paths)? else { return Ok(Settled::Cleared) };
    anyhow::ensure!(pending.release == *release, "another planned move awaits its release here");
    // A confirmed release is the retiring machine's committed word: nothing heard later undoes it.
    if !pending.confirmed {
        match reply {
            Some(Said::Released { release }) if release == pending.release => {
                pending.confirmed = true;
                pending.save(paths)?;
            }
            Some(Said::Abandoned { reason }) => {
                Pending::remove(paths)?;
                anyhow::bail!("move abandoned: {reason}");
            }
            Some(_) => anyhow::bail!("unexpected answer to the release query"),
            None => {}
        }
    }
    if !pending.confirmed {
        return Ok(Settled::Waiting(pending));
    }
    crate::state::promote(paths, settings, pending.release.target_epoch, &pending.release.digest).map(Settled::Promoted)
}

/// Only a pinned reply for this exact transaction can resolve a prepared move. The user's
/// command waits for it, round after round, but holds the copy lock only for each local step:
/// the node service and `--force` can act between rounds.
async fn finish(
    paths: &Paths,
    settings: &MeshSettings,
    release: Release,
    mut reply: Option<Said>,
    held: Option<CopyLock>,
) -> anyhow::Result<Instance> {
    let mut held = held;
    loop {
        let lock = match held.take() {
            Some(lock) => lock,
            None => copy_lock_waiting(paths).await?,
        };
        let pending = match settle(paths, settings, &release, reply.take(), lock).await? {
            Settled::Promoted(own) => return Ok(own),
            Settled::Cleared => anyhow::bail!("the planned move can no longer finish here: no release awaits"),
            Settled::Waiting(pending) => pending,
        };
        match pending.ask(paths, ASK_WAIT).await {
            Heard::Answer(answer) => reply = Some(answer),
            Heard::Silent | Heard::Unreachable => tokio::time::sleep(Duration::from_secs(1)).await,
        }
    }
}

/// What the node service's look at a prepared move came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Resumed {
    /// No move is planned here: the copy may take batches.
    Clear,
    /// A planned move still awaits its release, or another process is settling it: no batch
    /// may change the copy meanwhile.
    Waiting,
    /// This machine is the hub now.
    Promoted,
}

/// A restarted node continues a prepared move before accepting another standby batch.
pub(crate) async fn resume_pending(paths: &Paths, settings: &MeshSettings) -> anyhow::Result<Resumed> {
    resume_pending_within(paths, settings, ASK_WAIT).await
}

/// One bounded round (P0-1): settle what disk alone decides, ask each recorded route once with
/// no lock held, and settle the answer. It never loops or sleeps; the service calls it again on
/// its own schedule. A copy lock held elsewhere means another process is settling the move, and
/// this round leaves it to that one.
async fn resume_pending_within(paths: &Paths, settings: &MeshSettings, wait: Duration) -> anyhow::Result<Resumed> {
    let Some(pending) = Pending::load(paths)? else { return Ok(Resumed::Clear) };
    let resumed = |settled: Settled| match settled {
        Settled::Promoted(_) => Resumed::Promoted,
        Settled::Cleared => Resumed::Clear,
        Settled::Waiting(_) => Resumed::Waiting,
    };
    let Ok(held) = copy_lock(paths) else { return Ok(Resumed::Waiting) };
    let pending = match settle(paths, settings, &pending.release, None, held).await? {
        Settled::Waiting(pending) => pending,
        settled => return Ok(resumed(settled)),
    };
    let Heard::Answer(answer) = pending.ask(paths, wait).await else { return Ok(Resumed::Waiting) };
    // The answer is asked for again next round when another process holds the copy now.
    let Ok(held) = copy_lock(paths) else { return Ok(Resumed::Waiting) };
    Ok(resumed(settle(paths, settings, &pending.release, Some(answer), held).await?))
}

/// Request the last difference. Only a verified copy acknowledged with Prepared may cause
/// the hub to retire. Once prepared, silence triggers a query rather than authorizing promotion.
/// The copy lock is held from the copy's advertisement until the move is recorded, so no
/// standby batch changes the copy the final batch is made against; from then on `finish` takes
/// it only for its local steps.
pub async fn take_over(
    paths: &Paths,
    settings: &MeshSettings,
    reach: &crate::reach::Reach,
    direct: Vec<String>,
) -> anyhow::Result<Instance> {
    let held = copy_lock_waiting(paths).await?;
    if let Some(pending) = Pending::load(paths)? {
        let own = Instance::load_checked(paths)?.ok_or_else(|| anyhow::anyhow!("missing node instance"))?;
        // A hub here is a promotion that finished (perhaps up to a crash before its copy went):
        // `finish` clears the remnant and reports it. A record this node can no longer finish is
        // cleared, and a new move begins.
        if own.is_hub() || pending.names_this_node(paths, &own)? {
            return finish(paths, settings, pending.release, None, Some(held)).await;
        }
        Pending::supersede(paths)?;
    }
    let instance = Instance::load(paths).ok_or_else(|| anyhow::anyhow!("missing node instance"))?;
    anyhow::ensure!(
        !instance.is_hub() && instance.trust == crate::pairing::Trust::Personal,
        "a move requires a personal node"
    );
    let mut linked = crate::reach::connect(paths, settings, Purpose::Move, reach).await?;
    let have = {
        let (paths, held) = (paths.clone(), held.clone());
        tokio::task::spawn_blocking(move || {
            let _held = held;
            crate::state::Standby::at(&paths).advertised()
        })
        .await??
    };
    say(&mut linked.write, &Said::Have { manifest: have, direct }).await?;
    let (epoch, count, digest, release) = match hear(&mut linked.read).await? {
        Said::Batch { epoch, count, digest, release: Some(release) } => (epoch, count, digest, release),
        Said::Abandoned { reason } => anyhow::bail!("move abandoned: {reason}"),
        _ => anyhow::bail!("the hub did not offer a verifiable final batch"),
    };
    let mut ways = vec![linked.way.clone()];
    for way in crate::instance::ways(&instance, settings) {
        if !ways.contains(&way) {
            ways.push(way);
        }
    }
    let pending = Pending { hub: instance.hub_fingerprint, ways, release, confirmed: false };
    pending.check(paths)?;
    anyhow::ensure!(
        pending.release.digest == digest && pending.release.retiring_epoch == epoch && linked.epoch == epoch,
        "release differs from the final batch"
    );
    let pieces = read_batch(&mut linked.read, count).await?;
    let applying = held.clone();
    let standby = crate::state::Standby::at(paths);
    let verified = tokio::task::spawn_blocking(move || {
        let _held = applying;
        let checked = standby
            .apply(epoch, Batch { pieces, digest: digest.clone() })
            .map_err(anyhow::Error::msg)
            .and_then(|_| standby.verify(&digest));
        if checked.is_err() {
            standby.reconcile()?;
        }
        checked
    })
    .await?;
    if let Err(error) = verified {
        say(&mut linked.write, &Said::Rejected { reason: error.to_string() }).await?;
        return Err(error);
    }
    pending.save(paths)?;
    // Recorded: from here the copy is held by `pending.json` itself (no batch is applied while
    // it exists), and the lock goes before the network is waited on.
    drop(held);
    let sent = say(&mut linked.write, &Said::Prepared { release: pending.release.clone() }).await;
    let answer = if sent.is_ok() {
        tokio::time::timeout(Duration::from_secs(30), hear(&mut linked.read)).await.ok().and_then(Result::ok)
    } else {
        None
    };
    drop(linked);
    finish(paths, settings, pending.release, answer, None).await
}

/// A receipt may leave the machine only after the node role and its matching commit record
/// are both durable. A sync failure after the rename leaves the machine retired.
pub fn confirm_durable(paths: &Paths, release: &Release) -> anyhow::Result<()> {
    std::fs::File::open(&paths.home)?.sync_all()?;
    anyhow::ensure!(
        Instance::load(paths).is_some_and(|instance| !instance.is_hub()
            && instance.epoch == release.target_epoch
            && instance.release.as_ref() == Some(release)),
        "this machine has no matching committed release"
    );
    Ok(())
}

/// When this machine last heard from its hub, as a node keeps it.
pub fn hub_seen(paths: &Paths) -> Option<chrono::DateTime<chrono::Utc>> {
    let text = std::fs::read_to_string(paths.home.join("run").join("hub-seen")).ok()?;
    chrono::DateTime::parse_from_rfc3339(text.trim()).ok().map(|at| at.with_timezone(&chrono::Utc))
}

pub fn saw_hub(paths: &Paths) {
    let _ = std::fs::create_dir_all(paths.home.join("run"));
    let _ = std::fs::write(paths.home.join("run").join("hub-seen"), chrono::Utc::now().to_rfc3339());
}

/// Why `nypi hub here --force` may not take over now, or None when it may: this machine is a
/// personal node with a standby copy, and its hub has not answered for `hub.forceAfterSeconds`.
///
/// A planned move changes what "answers" means (P0-1). A committed (confirmed) release needs no
/// network at all: the retiring hub stepped down for this machine, and `force` only finishes the
/// install. An unconfirmed one may or may not have been committed, and a retired machine answers
/// no probe, only its target's release query on the routes the move recorded: those are asked
/// too, and any pinned answer, or a pinned link that stays silent, refuses, since that machine
/// can still settle the move and a takeover now could make two hubs. Only when none of them
/// answers does genuine disaster recovery go ahead.
pub async fn force_refused(paths: &Paths, settings: &MeshSettings, reach: &crate::reach::Reach) -> Option<String> {
    force_refused_within(paths, settings, reach, ASK_WAIT).await
}

async fn force_refused_within(
    paths: &Paths,
    settings: &MeshSettings,
    reach: &crate::reach::Reach,
    wait: Duration,
) -> Option<String> {
    let Some(instance) = crate::instance::Instance::load(paths).filter(|instance| !instance.is_hub()) else {
        return Some("this machine is not a node of a hub".into());
    };
    if instance.trust != crate::pairing::Trust::Personal {
        return Some("this machine was admitted as exec-only: the hub's state never moves to it".into());
    }
    if !crate::state::Standby::at(paths).exists() {
        return Some("this machine has no standby copy of the hub's state".into());
    }
    // A record this node can no longer finish is superseded: `force` clears it and goes on.
    let pending = match Pending::load(paths) {
        Ok(Some(pending)) => match pending.names_this_node(paths, &instance) {
            Ok(true) => Some(pending),
            Ok(false) => None,
            Err(error) => return Some(format!("the planned move cannot be checked: {error:#}")),
        },
        Ok(None) => None,
        Err(error) => return Some(format!("the planned move's record does not read: {error:#}")),
    };
    if pending.as_ref().is_some_and(|pending| pending.confirmed) {
        return None;
    }
    let wait_seconds = settings.force_after_seconds as i64;
    if let Some(seen) = hub_seen(paths)
        && (chrono::Utc::now() - seen).num_seconds() < wait_seconds
    {
        return Some(format!(
            "the hub answered less than {wait_seconds} seconds ago: nypi hub here moves it without --force"
        ));
    }
    let answers = crate::reach::best_direct(paths, &instance, reach).await.is_some() || {
        match settings.entry.clone() {
            Some(entry) => {
                let way = crate::pairing::Way::Relayed(entry);
                let probe = crate::pairing::probe(paths, &way, Some(&instance.hub_fingerprint), instance.epoch);
                matches!(tokio::time::timeout(Duration::from_secs(5), probe).await, Ok(Ok(_)))
            }
            None => false,
        }
    };
    if answers {
        return Some("the hub answers: nypi hub here moves it without --force".into());
    }
    if let Some(pending) = pending
        && !matches!(pending.ask(paths, wait).await, Heard::Unreachable)
    {
        return Some(
            "the retiring hub answers about the planned move: nypi hub here finishes it without --force".into(),
        );
    }
    None
}

/// `nypi hub here --force`: make the standby copy the live home at the epoch after the one this
/// machine knows. Anything the old hub did after the copy is not here. `settings` are this
/// machine's own, whose env files follow the hub's. The command asks `force_refused` first.
///
/// With a planned move recorded (P0-1): a confirmed release is finished as it was committed, at
/// its own target epoch and digest, minting nothing. An unconfirmed one, whose routes
/// `force_refused` found silent, is taken over at the epoch after both the one known and the
/// retiring one, which is the release's own target unless a newer epoch was heard: should the
/// retiring hub have committed after all, its release and this takeover name the same hub at
/// the same epoch, and should it not have, it is below this one and steps down when it returns.
/// The copy is the final batch, verified against the release's digest when it was prepared,
/// and `promote` verifies it again.
pub fn force(paths: &Paths, settings: &MeshSettings) -> anyhow::Result<crate::instance::Instance> {
    let _held = copy_lock(paths)?;
    // A finished promotion's remnant, or a record this node can no longer finish, goes first.
    clear_superseded_held(paths)?;
    let own = crate::instance::Instance::load(paths);
    anyhow::ensure!(own.as_ref().is_none_or(|own| !own.is_hub()), "this machine is the hub already");
    let known = own.map_or(1, |instance| instance.epoch.max(1));
    let (epoch, digest) = match Pending::load(paths)? {
        Some(pending) if pending.confirmed => (Some(pending.release.target_epoch), pending.release.digest),
        Some(pending) => (known.max(pending.release.retiring_epoch).checked_add(1), pending.release.digest),
        None => (known.checked_add(1), crate::state::Standby::at(paths).manifest()?.digest),
    };
    crate::state::promote(paths, settings, epoch.ok_or_else(|| anyhow::anyhow!("epoch exhausted"))?, &digest)
}

/// How old this machine's standby copy is, for `nypi status`.
pub fn copy_age(paths: &Paths) -> Option<chrono::Duration> {
    let at = crate::state::Standby::at(paths).manifest().ok()?.at;
    chrono::DateTime::parse_from_rfc3339(&at).ok().map(|at| chrono::Utc::now() - at.with_timezone(&chrono::Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::instance::Mode;
    use crate::pairing::{Answer, Trust};
    use crate::state::{Manifest, Standby};
    use nypi_node::identity::Identity;

    /// A move from epoch 1 to 2, prepared on a node: the retiring hub's home (with its key), the
    /// node's home, whose verified copy is the final batch and whose `pending.json` names `ways`.
    struct Prepared {
        _homes: (tempfile::TempDir, tempfile::TempDir),
        hub: Paths,
        node: Paths,
        release: Release,
    }

    fn prepared(ways: Vec<Way>, confirmed: bool) -> Prepared {
        let (hub_home, node_home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let hub = Paths { home: hub_home.path().to_path_buf() };
        let node = Paths { home: node_home.path().to_path_buf() };
        let key = Identity::load_or_create(&hub.hub_key()).unwrap().fingerprint();
        std::fs::write(hub.home.join("goals.md"), "the hub's goals").unwrap();
        Instance {
            mode: Mode::Node,
            name: "laptop".into(),
            instance_id: "i-laptop".into(),
            epoch: 1,
            hub_fingerprint: key.clone(),
            trust: Trust::Personal,
            ..Default::default()
        }
        .save(&node)
        .unwrap();
        let standby = Standby::at(&node);
        let batch = crate::state::difference(&hub, &MeshSettings::default(), &Manifest::default()).unwrap();
        let manifest = standby.apply(1, batch).unwrap();
        let release = Release {
            id: crate::instance::new_id(),
            retiring_epoch: 1,
            target_epoch: 2,
            target_peer: Identity::load_or_create(&node.device_key()).unwrap().fingerprint(),
            target_instance: "i-laptop".into(),
            digest: manifest.digest,
        };
        Pending { release: release.clone(), hub: key, ways, confirmed }.save(&node).unwrap();
        Prepared { _homes: (hub_home, node_home), hub, node, release }
    }

    /// An address nothing listens on: a connection there is refused at once.
    async fn nobody() -> Way {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        drop(listener);
        Way::Direct(address)
    }

    /// The retiring machine on loopback, with the hub's key: it welcomes a move link at the
    /// retiring epoch and answers each release query with `reply`, or, with None, closes
    /// without a word, as a hub in the middle of a move does. How many queries it was asked.
    async fn retiring(hub: &Paths, reply: Option<Said>) -> (Way, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let acceptor = Identity::load_or_create(&hub.hub_key()).unwrap().acceptor().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let way = Way::Direct(listener.local_addr().unwrap().to_string());
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = asked.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let (acceptor, reply, counted) = (acceptor.clone(), reply.clone(), counted.clone());
                tokio::spawn(async move {
                    let Ok(stream) = acceptor.accept(tcp).await else { return };
                    let (read, mut write) = tokio::io::split(stream);
                    let mut read = tokio::io::BufReader::new(read);
                    let Ok(Some(_hello)) = nypi_node::lines::read_line(&mut read, 1 << 16).await else { return };
                    let welcome = Answer::Welcome {
                        name: String::new(),
                        trust: Trust::Personal,
                        epoch: 1,
                        direct: vec![],
                        proof: None,
                    };
                    let line = format!("{}\n", serde_json::to_string(&welcome).unwrap());
                    if write.write_all(line.as_bytes()).await.is_err() {
                        return;
                    }
                    let Ok(Said::Confirm { .. }) = hear(&mut read).await else { return };
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if let Some(reply) = reply {
                        let _ = say(&mut write, &reply).await;
                    }
                    let _ = write.shutdown().await;
                });
            }
        });
        (way, asked)
    }

    fn forcing() -> MeshSettings {
        MeshSettings { force_after_seconds: 0, ..Default::default() }
    }

    /// The node service's round asks a silent route without the copy lock (P0-1): while its
    /// query hangs on the network, `--force` takes the lock and recovers, and the round still
    /// ends after one bounded wait.
    #[tokio::test]
    async fn a_silent_retiring_hub_never_holds_the_copy() {
        // A route that takes the connection and never speaks.
        let hole = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let moving = prepared(vec![Way::Direct(hole.local_addr().unwrap().to_string())], false);
        let (accepted, taken) = tokio::sync::oneshot::channel();
        let holding = tokio::spawn(async move {
            let (tcp, _) = hole.accept().await.unwrap();
            let _ = accepted.send(());
            std::future::pending::<()>().await;
            drop(tcp);
        });
        let node = moving.node.clone();
        let resuming =
            tokio::spawn(async move { resume_pending_within(&node, &forcing(), Duration::from_secs(2)).await });
        taken.await.unwrap();
        let forced = force(&moving.node, &forcing()).unwrap();
        assert_eq!((forced.mode, forced.epoch), (Mode::Hub, moving.release.target_epoch));
        assert_eq!(std::fs::read_to_string(moving.node.home.join("goals.md")).unwrap(), "the hub's goals");
        assert!(!moving.node.standby().exists(), "the copy and its planned move are spent");
        assert_eq!(resuming.await.unwrap().unwrap(), Resumed::Waiting, "one bounded round, then the service's turn");
        holding.abort();
    }

    /// Disaster recovery with a move prepared but never confirmed (P0-1): when no route the move
    /// recorded answers, `--force` is allowed and takes over at the release's target epoch from
    /// the verified final batch, instead of refusing for good.
    #[tokio::test]
    async fn force_recovers_a_move_whose_retiring_hub_is_gone() {
        let moving = prepared(vec![nobody().await, nobody().await], false);
        let reach = crate::reach::Reach::on(None);
        assert_eq!(force_refused_within(&moving.node, &forcing(), &reach, Duration::from_secs(2)).await, None);
        let forced = force(&moving.node, &forcing()).unwrap();
        assert_eq!((forced.mode, forced.epoch), (Mode::Hub, 2));
        assert!(!moving.node.standby().exists());
        assert_eq!(std::fs::read_to_string(moving.node.home.join("goals.md")).unwrap(), "the hub's goals");
    }

    /// While the retiring machine answers on a route the move recorded, even by closing a pinned
    /// link without a word, `--force` is refused: it can still settle the move, and taking over
    /// could make two hubs. The node service settles what it answers: a release promotes, an
    /// abandon clears the record and the copy takes batches again.
    #[tokio::test]
    async fn a_retiring_hub_that_answers_settles_the_move_and_refuses_force() {
        let reach = crate::reach::Reach::on(None);
        let wait = Duration::from_secs(5);

        let moving = prepared(Vec::new(), false);
        let (silent, asked) = retiring(&moving.hub, None).await;
        let mut pending = Pending::load(&moving.node).unwrap().unwrap();
        pending.ways = vec![nobody().await, silent];
        pending.save(&moving.node).unwrap();
        let refused = force_refused_within(&moving.node, &forcing(), &reach, wait).await;
        assert!(refused.is_some_and(|why| why.contains("retiring hub answers")));
        assert_eq!(resume_pending_within(&moving.node, &forcing(), wait).await.unwrap(), Resumed::Waiting);
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 2, "asked over the pinned link each time");

        let release = Said::Released { release: moving.release.clone() };
        let (way, _) = retiring(&moving.hub, Some(release)).await;
        pending.ways = vec![way];
        pending.save(&moving.node).unwrap();
        assert!(force_refused_within(&moving.node, &forcing(), &reach, wait).await.is_some());
        assert!(!Instance::load(&moving.node).unwrap().is_hub(), "refusing changes nothing");
        assert_eq!(resume_pending_within(&moving.node, &forcing(), wait).await.unwrap(), Resumed::Promoted);
        let own = Instance::load(&moving.node).unwrap();
        assert_eq!((own.mode, own.epoch), (Mode::Hub, 2));
        assert!(!moving.node.standby().exists());

        let moving = prepared(Vec::new(), false);
        let (way, _) = retiring(&moving.hub, Some(Said::Abandoned { reason: "a test".into() })).await;
        let mut pending = Pending::load(&moving.node).unwrap().unwrap();
        pending.ways = vec![way];
        pending.save(&moving.node).unwrap();
        let abandoned = resume_pending_within(&moving.node, &forcing(), wait).await.unwrap_err();
        assert!(abandoned.to_string().contains("move abandoned"), "{abandoned}");
        assert!(Pending::load(&moving.node).unwrap().is_none());
        assert!(Standby::at(&moving.node).exists(), "the copy stays");
        assert_eq!(resume_pending_within(&moving.node, &forcing(), wait).await.unwrap(), Resumed::Clear);
    }

    /// A confirmed release needs no network (P0-1): the retiring hub committed it, so `--force`
    /// is allowed even right after the hub was last heard, and finishes the move at the
    /// release's own epoch, minting nothing.
    #[tokio::test]
    async fn a_confirmed_release_is_finished_by_force_without_asking() {
        let moving = prepared(vec![nobody().await], true);
        saw_hub(&moving.node);
        let patient = MeshSettings { force_after_seconds: 3600, ..Default::default() };
        let reach = crate::reach::Reach::on(None);
        assert_eq!(force_refused_within(&moving.node, &patient, &reach, Duration::from_secs(2)).await, None);
        let forced = force(&moving.node, &patient).unwrap();
        assert_eq!((forced.mode, forced.epoch), (Mode::Hub, 2));
        assert!(!moving.node.standby().exists());
    }

    /// What a finished or overtaken move leaves is cleared (P0-2): a hub's standby folder,
    /// as a crash between the role change and the copy's removal leaves it; a record of a move
    /// a node has passed. A node at exactly the target epoch keeps its record, and a held copy
    /// is not looked at.
    #[tokio::test]
    async fn what_a_finished_or_overtaken_move_leaves_is_cleared() {
        let moving = prepared(vec![nobody().await], true);
        let node = &moving.node;
        let mut own = Instance::load(node).unwrap();
        own.epoch = 2;
        own.save(node).unwrap();
        assert_eq!(clear_superseded(node).unwrap(), Superseded::Nothing, "the hub may announce the target's epoch");
        assert!(Pending::load(node).unwrap().is_some());

        let held = copy_lock(node).unwrap();
        assert_eq!(clear_superseded(node).unwrap(), Superseded::Busy);
        drop(held);

        own.epoch = 3;
        own.save(node).unwrap();
        assert_eq!(clear_superseded(node).unwrap(), Superseded::Pending);
        assert!(Pending::load(node).unwrap().is_none());
        assert!(Standby::at(node).exists(), "the copy stays, and syncs again");
        assert_eq!(resume_pending(node, &forcing()).await.unwrap(), Resumed::Clear);

        // A crash after `instance.json` said `hub` and before the copy went: the user's command
        // reports the hub it is, and the remnant goes.
        let moving = prepared(vec![nobody().await], true);
        let node = &moving.node;
        let mut own = Instance::load(node).unwrap();
        (own.mode, own.epoch) = (Mode::Hub, 2);
        own.save(node).unwrap();
        let reach = crate::reach::Reach::on(None);
        let done = take_over(node, &forcing(), &reach, Vec::new()).await.unwrap();
        assert_eq!((done.mode, done.epoch), (Mode::Hub, 2));
        assert!(!node.standby().exists());
        assert_eq!(clear_superseded(node).unwrap(), Superseded::Nothing);

        let moving = prepared(vec![nobody().await], false);
        let mut own = Instance::load(&moving.node).unwrap();
        own.mode = Mode::Hub;
        own.save(&moving.node).unwrap();
        assert_eq!(clear_superseded(&moving.node).unwrap(), Superseded::Copy);
        assert!(!moving.node.standby().exists());
    }

    /// A promotion that wrote its install journal, then crashed before the role change, and was
    /// overtaken (P0-2): clearing its planned move takes the journal too, by `clear_superseded`
    /// and by `take_over` alike, so the copy takes batches again and a later promotion plans
    /// afresh. A journal with no planned move beside it (an interrupted `--force`) stays.
    #[tokio::test]
    async fn an_overtaken_move_takes_its_install_journal_with_it() {
        let begun = |node: &Paths| {
            let journal = serde_json::json!({
                "backup": format!("node-{}", uuid::Uuid::new_v4()),
                "machine": {},
                "env_files": [],
                "moved_aside": true,
            });
            std::fs::write(node.standby().join("install.json"), journal.to_string()).unwrap();
            let mut own = Instance::load(node).unwrap();
            own.epoch = 3;
            own.save(node).unwrap();
        };

        let moving = prepared(vec![nobody().await], true);
        let node = &moving.node;
        begun(node);
        let standby = Standby::at(node);
        assert!(standby.installing().unwrap());
        assert_eq!(clear_superseded(node).unwrap(), Superseded::Pending);
        assert!(Pending::load(node).unwrap().is_none());
        assert!(!standby.installing().unwrap(), "the overtaken move's journal went with it");
        assert!(standby.exists(), "the copy stays");
        std::fs::write(moving.hub.home.join("goals.md"), "the hub's later goals").unwrap();
        let have = standby.advertised().unwrap();
        let batch = crate::state::difference(&moving.hub, &MeshSettings::default(), &have).unwrap();
        let applied = standby.apply(3, batch).expect("the copy takes batches again");
        standby.verify(&applied.digest).unwrap();
        assert_eq!(resume_pending(node, &forcing()).await.unwrap(), Resumed::Clear);

        // `take_over` clears the overtaken record and its journal before it begins a new move
        // (which fails here: no route to the hub is known).
        let moving = prepared(vec![nobody().await], true);
        let node = &moving.node;
        begun(node);
        let reach = crate::reach::Reach::on(None);
        assert!(take_over(node, &forcing(), &reach, Vec::new()).await.is_err());
        assert!(Pending::load(node).unwrap().is_none());
        assert!(!Standby::at(node).installing().unwrap());

        // An interrupted `--force` left a journal and no planned move: it is kept for the retry.
        let moving = prepared(vec![nobody().await], true);
        let node = &moving.node;
        begun(node);
        Pending::remove(node).unwrap();
        assert_eq!(clear_superseded(node).unwrap(), Superseded::Nothing);
        assert!(Standby::at(node).installing().unwrap());
    }

    /// A direct link: every `standbyMinutes`, or a minute after a decision; a relayed one: every
    /// 30 minutes whatever is decided, at half the relay's rate.
    #[test]
    fn batches_keep_to_their_interval_and_rate() {
        let start = Instant::now();
        let mut direct = Schedule::new(5.0, false);
        assert!(direct.due(start, false), "the first batch at once");
        direct.last = Some(start);
        assert!(!direct.due(start + Duration::from_secs(30), true), "not within a minute of the last");
        assert!(direct.due(start + Duration::from_secs(61), true), "a decision brings it forward");
        assert!(!direct.due(start + Duration::from_secs(61), false));
        assert!(direct.due(start + Duration::from_secs(300), false));
        let mut relayed = Schedule::new(5.0, true);
        relayed.last = Some(start);
        assert!(!relayed.due(start + Duration::from_secs(301), true), "not every five minutes through the relay");
        assert!(relayed.due(start + RELAYED_EVERY, false));
        assert_eq!(rate(true, 2048), 128_000, "half of 2048 kbit/s");
        assert_eq!(rate(false, 2048), 0);
    }

    /// A batch at a limited rate takes as long as its bytes need.
    #[tokio::test]
    async fn a_batch_keeps_to_its_rate() {
        let piece = Piece {
            entry: Entry {
                path: "a".into(),
                change: crate::state::Change::Whole,
                size: 20_000,
                sha: crate::state::sha(&[0u8; 20_000]),
                bytes: 20_000,
            },
            bytes: vec![0u8; 20_000],
        };
        let (mut write, read) = tokio::io::duplex(1 << 20);
        let started = Instant::now();
        send_batch(&mut write, 1, None, Batch { digest: String::new(), pieces: vec![piece] }, 40_000).await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(450), "{:?}", started.elapsed());
        let mut read = tokio::io::BufReader::new(read);
        let Said::Batch { count, .. } = hear(&mut read).await.unwrap() else { panic!("no batch") };
        let pieces = read_batch(&mut read, count).await.unwrap();
        assert_eq!(pieces[0].bytes.len(), 20_000);
    }

    fn piece(n: usize) -> Piece {
        let bytes = vec![7u8; n];
        let entry = Entry {
            path: format!("f{n}"),
            change: crate::state::Change::Whole,
            size: n as u64,
            sha: crate::state::sha(&bytes),
            bytes: n as u64,
        };
        Piece { entry, bytes }
    }

    /// A file that ends before the size its header gave is refused, and one as long as a copy takes
    /// costs nothing until its bytes come.
    #[tokio::test]
    async fn a_file_is_held_only_as_its_bytes_come() {
        let entry = Entry { bytes: MAX_FILE, ..piece(1).entry };
        let line = format!("{}\nonly this", serde_json::to_string(&entry).unwrap());
        let mut read = line.as_bytes();
        let refused = read_batch_within(&mut read, 1, 10, MAX_BATCH).await.err().expect("refused");
        assert_eq!(refused.kind(), std::io::ErrorKind::UnexpectedEof);

        let (mut write, mut read) = {
            let (write, read) = tokio::io::duplex(1 << 10);
            (write, tokio::io::BufReader::new(read))
        };
        write.write_all(b"the first of it").await.unwrap();
        let mut bytes = Vec::new();
        let waiting = read_file(&mut read, MAX_FILE, &mut bytes);
        assert!(tokio::time::timeout(Duration::from_millis(50), waiting).await.is_err());
        assert_eq!(bytes, b"the first of it");
        assert!(bytes.capacity() <= 2 * CHUNK as usize, "{} set aside", bytes.capacity());

        // A file of more than one chunk arrives whole, and the next one after it.
        let (mut write, read) = tokio::io::duplex(1 << 12);
        let sending = tokio::spawn(async move {
            send_batch(
                &mut write,
                1,
                None,
                Batch { digest: String::new(), pieces: vec![piece(3 * CHUNK as usize + 1), piece(5)] },
                0,
            )
            .await
            .unwrap();
        });
        let mut read = tokio::io::BufReader::new(read);
        let Said::Batch { count, .. } = hear(&mut read).await.unwrap() else { panic!("no batch") };
        let pieces = read_batch(&mut read, count).await.unwrap();
        sending.await.unwrap();
        assert_eq!(pieces.iter().map(|piece| piece.bytes.len()).collect::<Vec<_>>(), [3 * CHUNK as usize + 1, 5]);
        assert!(pieces.iter().all(|piece| crate::state::sha(&piece.bytes) == piece.entry.sha));
    }

    /// A header's count and a batch's size are the hub's word: a count past the limit is refused
    /// before anything is allocated for it, and a batch whose files together pass the limit is
    /// refused before the file that passes it is read (decision D131).
    #[tokio::test]
    async fn a_batch_past_its_limits_is_refused_before_it_is_held() {
        let (mut write, read) = tokio::io::duplex(1 << 20);
        let mut read = tokio::io::BufReader::new(read);
        let refused = read_batch(&mut read, usize::MAX).await.err().expect("refused");
        assert_eq!(refused.kind(), std::io::ErrorKind::InvalidData);
        assert!(refused.to_string().contains("more files"), "{refused}");

        send_batch(&mut write, 1, None, Batch { digest: String::new(), pieces: vec![piece(600), piece(600)] }, 0)
            .await
            .unwrap();
        let Said::Batch { count, .. } = hear(&mut read).await.unwrap() else { panic!("no batch") };
        let refused = read_batch_within(&mut read, count, 10, 1_000).await.err().expect("refused");
        assert!(refused.to_string().contains("larger than a copy takes"), "{refused}");

        let (mut write, read) = tokio::io::duplex(1 << 20);
        let mut read = tokio::io::BufReader::new(read);
        send_batch(&mut write, 1, None, Batch { digest: String::new(), pieces: vec![piece(600), piece(300)] }, 0)
            .await
            .unwrap();
        let Said::Batch { count, .. } = hear(&mut read).await.unwrap() else { panic!("no batch") };
        assert!(read_batch_within(&mut read, count, 1, 1_000).await.is_err(), "two files, one allowed");
    }
}
