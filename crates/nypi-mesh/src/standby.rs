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
    let standby = crate::state::Standby::at(paths);
    say(&mut linked.write, &Said::Have { manifest: standby.manifest()?, direct: Vec::new() }).await?;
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
            if Pending::load(&paths)?.is_some() || Instance::load(&paths).is_none_or(|i| i.is_hub()) {
                anyhow::bail!("the copy is held for promotion");
            }
            let standby = crate::state::Standby::at(&paths);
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
type CopyLock = std::sync::Arc<nypi_vault::round_lock::RoundLock>;

fn copy_lock(paths: &Paths) -> anyhow::Result<CopyLock> {
    nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run/standby.lock"))
        .map(std::sync::Arc::new)
        .ok_or_else(|| anyhow::anyhow!("another operation holds the standby copy"))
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

    fn check(&self, paths: &Paths) -> anyhow::Result<()> {
        let own = Instance::load(paths).ok_or_else(|| anyhow::anyhow!("missing node instance"))?;
        anyhow::ensure!(
            !own.is_hub()
                && own.trust == crate::pairing::Trust::Personal
                && own.hub_fingerprint == self.hub
                && own.epoch <= self.release.target_epoch
                && self.release.retiring_epoch.checked_add(1) == Some(self.release.target_epoch)
                && own.instance_id == self.release.target_instance
                && nypi_node::identity::Identity::load_or_create(&paths.device_key())?.fingerprint()
                    == self.release.target_peer,
            "release does not name this personal node and epoch"
        );
        Ok(())
    }

    /// Only a pinned reply for this exact transaction can resolve a prepared move.
    async fn finish(
        mut self,
        paths: &Paths,
        settings: &MeshSettings,
        mut reply: Option<Said>,
        held: CopyLock,
    ) -> anyhow::Result<Instance> {
        // A crash after the final role rename can leave a spent copy beside the active home.
        if self.confirmed
            && let Some(own) = Instance::load_checked(paths)?.filter(|i| {
                i.is_hub()
                    && i.epoch == self.release.target_epoch
                    && i.instance_id == self.release.target_instance
                    && i.hub_fingerprint == self.hub
            })
        {
            std::fs::File::open(&paths.home)?.sync_all()?;
            crate::state::Standby::at(paths).forget();
            return Ok(own);
        }
        self.check(paths)?;
        while !self.confirmed {
            match reply.take() {
                Some(Said::Released { release }) if release == self.release => {
                    self.confirmed = true;
                    self.save(paths)?;
                    break;
                }
                Some(Said::Abandoned { reason }) => {
                    std::fs::remove_file(paths.standby().join("pending.json"))?;
                    anyhow::bail!("move abandoned: {reason}");
                }
                Some(_) => anyhow::bail!("unexpected answer to the release query"),
                None => {}
            }
            for way in &self.ways {
                let query = async {
                    let mut link = crate::pairing::link(
                        paths,
                        &self.hub,
                        std::slice::from_ref(way),
                        Purpose::Move,
                        self.release.retiring_epoch,
                    )
                    .await?;
                    say(&mut link.write, &Said::Confirm { release: self.release.clone() }).await?;
                    Ok::<_, anyhow::Error>(hear(&mut link.read).await?)
                };
                if let Ok(Ok(answer)) = tokio::time::timeout(Duration::from_secs(20), query).await {
                    reply = Some(answer);
                    break;
                }
            }
            if reply.is_none() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        let (paths, settings) = (paths.clone(), settings.clone());
        tokio::task::spawn_blocking(move || {
            // A cancelled caller cannot unlock the copy while its blocking install still runs.
            let _held = held;
            crate::state::promote(&paths, &settings, self.release.target_epoch, &self.release.digest)
        })
        .await?
    }
}

/// A restarted node continues a prepared move before accepting another standby batch.
pub(crate) async fn resume_pending(paths: &Paths, settings: &MeshSettings) -> anyhow::Result<()> {
    if Pending::load(paths)?.is_some() {
        let held = copy_lock(paths)?;
        if let Some(pending) = Pending::load(paths)? {
            pending.finish(paths, settings, None, held).await?;
        }
    }
    Ok(())
}

/// Request the last difference. Only a verified copy acknowledged with Prepared may cause
/// the hub to retire. Once prepared, silence triggers a query rather than authorizing promotion.
pub async fn take_over(
    paths: &Paths,
    settings: &MeshSettings,
    reach: &crate::reach::Reach,
    direct: Vec<String>,
) -> anyhow::Result<Instance> {
    let held = copy_lock(paths)?;
    if let Some(pending) = Pending::load(paths)? {
        return pending.finish(paths, settings, None, held).await;
    }
    let instance = Instance::load(paths).ok_or_else(|| anyhow::anyhow!("missing node instance"))?;
    anyhow::ensure!(
        !instance.is_hub() && instance.trust == crate::pairing::Trust::Personal,
        "a move requires a personal node"
    );
    let mut linked = crate::reach::connect(paths, settings, Purpose::Move, reach).await?;
    let standby = crate::state::Standby::at(paths);
    say(&mut linked.write, &Said::Have { manifest: standby.manifest()?, direct }).await?;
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
    let sent = say(&mut linked.write, &Said::Prepared { release: pending.release.clone() }).await;
    let answer = if sent.is_ok() {
        tokio::time::timeout(Duration::from_secs(30), hear(&mut linked.read)).await.ok().and_then(Result::ok)
    } else {
        None
    };
    drop(linked);
    pending.finish(paths, settings, answer, held).await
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
pub async fn force_refused(paths: &Paths, settings: &MeshSettings, reach: &crate::reach::Reach) -> Option<String> {
    let Some(instance) = crate::instance::Instance::load(paths).filter(|instance| !instance.is_hub()) else {
        return Some("this machine is not a node of a hub".into());
    };
    if instance.trust != crate::pairing::Trust::Personal {
        return Some("this machine was admitted as exec-only: the hub's state never moves to it".into());
    }
    if !crate::state::Standby::at(paths).exists() {
        return Some("this machine has no standby copy of the hub's state".into());
    }
    let wait = settings.force_after_seconds as i64;
    if let Some(seen) = hub_seen(paths)
        && (chrono::Utc::now() - seen).num_seconds() < wait
    {
        return Some(format!("the hub answered less than {wait} seconds ago: nypi hub here moves it without --force"));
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
    answers.then(|| "the hub answers: nypi hub here moves it without --force".into())
}

/// `nypi hub here --force`: make the standby copy the live home at the epoch after the one this
/// machine knows. Anything the old hub did after the copy is not here. `settings` are this
/// machine's own, whose env files follow the hub's.
pub fn force(paths: &Paths, settings: &MeshSettings) -> anyhow::Result<crate::instance::Instance> {
    let known = crate::instance::Instance::load(paths).map_or(1, |instance| instance.epoch.max(1));
    let _held = copy_lock(paths)?;
    anyhow::ensure!(Pending::load(paths)?.is_none(), "a planned handover awaits its committed release");
    let digest = crate::state::Standby::at(paths).manifest()?.digest;
    crate::state::promote(
        paths,
        settings,
        known.checked_add(1).ok_or_else(|| anyhow::anyhow!("epoch exhausted"))?,
        &digest,
    )
}

/// How old this machine's standby copy is, for `nypi status`.
pub fn copy_age(paths: &Paths) -> Option<chrono::Duration> {
    let at = crate::state::Standby::at(paths).manifest().ok()?.at;
    chrono::DateTime::parse_from_rfc3339(&at).ok().map(|at| chrono::Utc::now() - at.with_timezone(&chrono::Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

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
