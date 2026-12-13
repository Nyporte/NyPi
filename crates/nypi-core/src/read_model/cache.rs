//! `ReadCache`: what the read model keeps between reads (decision D121), owned by whoever reads,
//! never by the process. The board holds one, the hub's conversation holds one for chat's
//! lookups and the Principal, and a command or a test makes its own; dropping it lets go of
//! everything it kept. It replaces the process-wide caches of decisions D115 to D120 (the audit
//! files, their window marks, the model costs, the parsed sessions, and the board's shared
//! views), keeping what made them correct:
//!
//! - An audit file is read again only from where it was left, a line still being written waits,
//!   and a file that is not the one read before (shrunk, or replaced by another, even a longer
//!   one) is read whole again: its place is a `jsonl::Position`, the logs' own check (D115, D126).
//! - Each audit file is read once for everything kept of it (D157): as its lines are read, each
//!   is parsed once, and its record as far as a scan reads it, the alert it raised (D147), and the
//!   model call it logged are kept side by side, so the inbox, the cost index, and the scans read
//!   only what was appended and never the same bytes twice.
//! - A scan of the audit files is kept too, as its records come in (`audit::Scanner`, D157): a
//!   look takes in only the records appended to the newest file since the last, and cuts its
//!   window from what is kept. It starts again only when a file it took in is not the one it was
//!   (replaced, cut short, or gone), an older file grew, or the files of its window changed.
//! - A window seeks to its start by marks taken from the raw lines as they are read, a mark every
//!   `MARK_EVERY` lines counted across appends, each with the newest time before it, so lines
//!   written out of order are never skipped (D120).
//! - A view is kept only while every file it was read from stands as it did, each stamped before
//!   it was read, so one that changed while the view was built shows changed at the next look
//!   (D120); a view is never served to another home.
//! - What is read from one whole file (a session's steps, an activation's story) is kept for each
//!   state of that file, as small as its reader made it, within a budget of bytes (D135): the
//!   sessions were kept as whole messages, and a list of some hundred finished tasks parsed each
//!   again at every look, since they never fit together.
//! - A file's state is its length, its time, and which file it is (`FileStamp`): one written whole
//!   and renamed into place (`atomic::write`) within the clock's tick, at the same length, is
//!   another file (D135).
//!
//! Everything is bounded: what no reader asked for in `IDLE`, and what was read from files or homes
//! gone from disk, is let go, and each kind keeps at most a fixed number of entries or bytes, the
//! least recently used going first: the audit files' kept records, alerts, and calls weigh at most
//! `AUDIT_BYTES` together, by the bytes of the lines they were made of, the file read last kept
//! whatever it weighs. Builds and parses run outside the locks, except the audit records', which a
//! second reader waits for rather than parse the same lines again; what a reader then picks out of
//! them (a window's alerts, a scan's records) is picked out after the lock is let go, and a kept
//! scan is taken in under its own lock, not the one every scan shares.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use super::audit::{self, AlertNote, AuditScan, LoggedCall, Scanner};

/// A mark every this many lines of an audit file.
const MARK_EVERY: usize = 256;
/// A file no reader asked for in this long is let go.
const IDLE: Duration = Duration::from_secs(2 * 3600);
/// Audit files kept at most, of each kind (what is read of them, and their marks): a quarter of a
/// year.
const MOST_FILES: usize = 96;
/// Scans kept at most, one for each set of audit files a window reached.
const MOST_SCANS: usize = 8;
/// Views kept at most, across every kind and home.
const MOST_VIEWS: usize = 64;
/// What the values read from whole files may weigh together, as their readers said.
const KEPT_BYTES: u64 = 48 * 1024 * 1024;
/// What the audit files' kept records, alerts, and calls may weigh together, by the bytes of the
/// lines they were made of.
const AUDIT_BYTES: u64 = 64 * 1024 * 1024;
/// What a kept value weighs at least: its entry, however little it holds.
const LEAST_WEIGHT: u64 = 1024;
/// Records in a chunk before an append begins another.
const CHUNK: usize = 1024;
/// How often what is idle or gone is looked for among the files and views.
const SWEEP: Duration = Duration::from_secs(60);

/// What the read model keeps between reads. Cheap to make; share it behind an `Arc`.
#[derive(Default)]
pub struct ReadCache {
    audit: Mutex<HashMap<PathBuf, KeptAudit>>,
    /// The last generation given to what is kept of an audit file: each state of a file read is
    /// another, also when it is read again after it was let go, so a kept scan never takes one
    /// for another.
    generations: AtomicU64,
    /// The last use given out to a kept audit file or scan: the least recently used goes first
    /// by it, never by the clock, on which two uses close together can read the same instant.
    uses: AtomicU64,
    /// The scans kept, by the audit files they took in, with when each was last used: the map's
    /// lock is held only to find one; each is taken in under its own.
    scans: Mutex<HashMap<Vec<PathBuf>, ScanEntry>>,
    marks: Mutex<HashMap<PathBuf, Marks>>,
    files: Mutex<KeptFiles>,
    views: Mutex<HashMap<ViewKey, ViewEntry>>,
    /// When `files` and `views` were last looked through for what is idle or gone.
    swept: Mutex<Option<Instant>>,
    counters: Counters,
    /// A smaller budget for the audit files than `AUDIT_BYTES`, so a test reaches it; 0 is none.
    #[cfg(test)]
    audit_budget: AtomicU64,
    /// The most the audit files kept weighed as a file began to be read.
    #[cfg(test)]
    audit_peak: AtomicU64,
}

/// What a cache has done and holds, for tests and for a look at what it costs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Bytes of audit files read for what is kept of them: each append once.
    pub audit_bytes_read: u64,
    /// Audit records taken into a kept scan: each once, unless the scan had to start again.
    pub audit_records_scanned: u64,
    pub views_built: u64,
    pub views_shared: u64,
    /// Whole files parsed (`file`), and values of them shared instead.
    pub files_parsed: u64,
    pub files_shared: u64,
    /// Audit files whose records it holds, views, and values read from whole files, now.
    pub audit_files: usize,
    /// What the audit files' kept records, alerts, and calls weigh, by the bytes of the lines they
    /// were made of (at most `AUDIT_BYTES`, but for the file read last).
    pub audit_bytes: u64,
    pub views: usize,
    pub files: usize,
    /// What those values weigh together.
    pub file_bytes: u64,
}

#[derive(Default)]
struct Counters {
    audit_bytes_read: AtomicU64,
    audit_records_scanned: AtomicU64,
    views_built: AtomicU64,
    views_shared: AtomicU64,
    files_parsed: AtomicU64,
    files_shared: AtomicU64,
}

/// A lock taken as it is when a reader panicked holding it: what it guards is whole or absent,
/// never half written.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Items made of an audit file's lines, in the chunks they were read in: new lines add a chunk
/// rather than copy what a reader still holds.
struct Chunks<T>(Vec<Arc<Vec<T>>>);

impl<T> Default for Chunks<T> {
    fn default() -> Self {
        Chunks(Vec::new())
    }
}

impl<T> Chunks<T> {
    /// Take in the items of the lines just appended. A log is read a few lines at a time, many
    /// times a minute: they join the chunk before them until it holds `CHUNK` (decision D135),
    /// unless a reader holds that chunk, whose items are then left where they are.
    fn take_in(&mut self, fresh: Vec<T>) {
        if fresh.is_empty() {
            return;
        }
        self.0.push(Arc::new(fresh));
        while let [.., before, last] = &mut self.0[..] {
            if before.len() + last.len() > CHUNK {
                break;
            }
            let (Some(joined), Some(tail)) = (Arc::get_mut(before), Arc::get_mut(last)) else { break };
            joined.append(tail);
            self.0.pop();
        }
    }
}

/// One audit file as far as it was read (decision D157): each line parsed once, and what every
/// reader of the file wants kept from it side by side: the record as far as a scan reads it, the
/// alerts among them in the log's order, and the model calls the cost index counts.
struct KeptAudit {
    /// Where the reading stopped, up to the last whole line.
    position: crate::jsonl::Position,
    /// Counted up whenever what was kept is void (the file replaced, cut short, or gone): a kept
    /// scan that took in this file's records before starts again.
    generation: u64,
    records: Chunks<Value>,
    alerts: Chunks<AlertNote>,
    calls: Chunks<LoggedCall>,
    /// The bytes of the lines (each with its line break) that what is kept was made of.
    bytes: u64,
    /// When it was last used, for `IDLE`, and its use, for which goes first over the budget.
    used: Instant,
    last_use: u64,
}

impl KeptAudit {
    fn new(generation: u64) -> Self {
        KeptAudit {
            position: Default::default(),
            generation,
            records: Chunks::default(),
            alerts: Chunks::default(),
            calls: Chunks::default(),
            bytes: 0,
            used: Instant::now(),
            last_use: 0,
        }
    }

    /// What was kept is void: it is let go, and what is read next is the `generation` given.
    fn restart(&mut self, generation: u64) {
        if self.records.0.is_empty() && self.alerts.0.is_empty() && self.calls.0.is_empty() {
            return;
        }
        (self.records, self.alerts, self.calls) = (Chunks::default(), Chunks::default(), Chunks::default());
        self.bytes = 0;
        self.generation = generation;
    }
}

/// One audit file as a scan takes it in: its path, its generation, and its records.
type ScanInput = (PathBuf, u64, Vec<Arc<Vec<Value>>>);

/// A kept scan, with when it was last used (for `IDLE`) and its use (for which goes first).
type ScanEntry = (Instant, u64, Arc<Mutex<KeptScan>>);

/// A scan of some audit files kept as their records came in: which state of each file it took in
/// (its generation) and how many of its records.
struct KeptScan {
    taken: Vec<(u64, usize)>,
    scanner: Scanner,
}

/// How many audit files, one a day, a window from `since` to `now` (ms) may reach into: its whole
/// days, and the part of a day at either end.
fn files_of_window(now: i64, since: i64) -> usize {
    ((now - since).max(0) / 86_400_000) as usize + 2
}

/// Let go of files gone from disk, of those no reader asked for in `IDLE`, and past `MOST_FILES`,
/// of the least recently used.
fn evict<T>(files: &mut HashMap<PathBuf, T>, used: impl Fn(&T) -> Instant) {
    files.retain(|path, kept| path.exists() && used(kept).elapsed() < IDLE);
    while files.len() > MOST_FILES {
        let Some(oldest) = files.iter().min_by_key(|(_, kept)| used(kept)).map(|(path, _)| path.clone()) else {
            break;
        };
        files.remove(&oldest);
    }
}

/// Where a file's lines start, by time: at every `MARK_EVERY`th line, its offset and the newest
/// time of any line before it, taken from the raw text, up to `scanned` bytes, read as the log's
/// `Position` (so a file replaced by another, even a longer one, is marked again from its start,
/// never past what was there before). Several processes
/// append at once, so times step back now and then; the newest so far never does, which keeps
/// the marks sorted and a window from skipping a line.
struct Marks {
    position: nypi_vault::jsonl::Position,
    scanned: u64,
    lines: usize,
    newest: String,
    marks: Vec<(String, u64)>,
    used: Instant,
}

impl Marks {
    fn new() -> Self {
        Marks {
            position: Default::default(),
            scanned: 0,
            lines: 0,
            newest: String::new(),
            marks: Vec::new(),
            used: Instant::now(),
        }
    }

    /// Take in the whole lines of `bytes`, which start at `scanned`; what follows the last newline
    /// waits for the next look.
    fn scan(&mut self, bytes: &[u8]) {
        let whole = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
        let mut at = self.scanned;
        for line in bytes[..whole].split_inclusive(|byte| *byte == b'\n') {
            if self.lines > 0 && self.lines.is_multiple_of(MARK_EVERY) {
                self.marks.push((self.newest.clone(), at));
            }
            if let Some(ts) = std::str::from_utf8(line).ok().and_then(audit::raw_ts)
                && ts > self.newest.as_str()
            {
                self.newest = ts.to_string();
            }
            self.lines += 1;
            at += line.len() as u64;
        }
        self.scanned += whole as u64;
    }

    /// Where a window from `from` may begin: every line before it is older than `from`.
    fn start(&self, from: &str) -> u64 {
        let before = self.marks.partition_point(|(newest, _)| newest.as_str() < from);
        before.checked_sub(1).map_or(0, |mark| self.marks[mark].1)
    }
}

/// A file as it stood: its length, when it last changed, and which file it was. The device and
/// inode tell a file replaced by another of the same length within the clock's tick, which is how
/// `atomic::write` changes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    file: (u64, u64),
    // chmod can invalidate access without changing the contents or mtime.
    #[cfg(unix)]
    changed: (i64, i64),
}

impl FileStamp {
    /// The file at `path` as it stands, or None while there is none.
    pub fn of(path: &Path) -> Option<FileStamp> {
        Self::try_of(path).ok().flatten()
    }

    /// An absent journal has no stamp. Inaccessible metadata fails the read.
    pub(super) fn try_of(path: &Path) -> std::io::Result<Option<FileStamp>> {
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some(FileStamp {
            length: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            file: (std::os::unix::fs::MetadataExt::dev(&meta), std::os::unix::fs::MetadataExt::ino(&meta)),
            #[cfg(unix)]
            changed: (std::os::unix::fs::MetadataExt::ctime(&meta), std::os::unix::fs::MetadataExt::ctime_nsec(&meta)),
        }))
    }

    pub fn length(&self) -> u64 {
        self.length
    }

    pub fn modified(&self) -> SystemTime {
        self.modified
    }
}

/// The files a view was read from, each with its stamp from just before it was read.
#[derive(Default)]
pub struct Inputs(Vec<(PathBuf, Option<FileStamp>)>);

impl Inputs {
    /// `path` is about to be read (or looked for: a file not there yet is an input too).
    pub fn read(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        if !self.0.iter().any(|(known, _)| *known == path) {
            let stamp = FileStamp::of(&path);
            self.0.push((path, stamp));
        }
    }

    /// What was read before this view was begun, with the stamps of then: records another view
    /// needed too, read once for both.
    pub fn read_before(&mut self, earlier: &Inputs) {
        for (path, stamp) in &earlier.0 {
            self.0.retain(|(known, _)| known != path);
            self.0.push((path.clone(), *stamp));
        }
    }

    fn unchanged(&self) -> bool {
        self.0.iter().all(|(path, was)| FileStamp::try_of(path).is_ok_and(|stamp| stamp == *was))
    }
}

/// A view by the NyPi home it is of, its type, and its name.
type ViewKey = (PathBuf, TypeId, String);

struct ViewEntry {
    /// What else the view was made from that is no file (a limit, a model, a clock's tick).
    salt: String,
    inputs: Inputs,
    value: Arc<dyn Any + Send + Sync>,
    used: Instant,
}

/// A value read from a whole file, by the file, its type, and what else it was made from.
type FileKey = (PathBuf, TypeId, String);

struct KeptFile {
    stamp: FileStamp,
    value: Arc<dyn Any + Send + Sync>,
    weight: u64,
    used: Instant,
}

#[derive(Default)]
struct KeptFiles {
    entries: HashMap<FileKey, KeptFile>,
    weight: u64,
}

impl KeptFiles {
    fn remove(&mut self, key: &FileKey) {
        if let Some(gone) = self.entries.remove(key) {
            self.weight -= gone.weight;
        }
    }

    fn keep(&mut self, key: FileKey, kept: KeptFile) {
        self.remove(&key);
        self.weight += kept.weight;
        self.entries.insert(key, kept);
        if self.weight <= KEPT_BYTES {
            return;
        }
        // The least recently used go, and some room with them, so a full cache is not sorted again
        // at every value kept. The newest stays, whatever it weighs.
        let mut order: Vec<(Instant, FileKey)> =
            self.entries.iter().map(|(key, kept)| (kept.used, key.clone())).collect();
        order.sort_by_key(|(used, _)| *used);
        order.pop();
        for (_, key) in order {
            if self.weight <= KEPT_BYTES / 8 * 7 {
                break;
            }
            self.remove(&key);
        }
    }
}

impl ReadCache {
    pub fn new() -> Self {
        ReadCache::default()
    }

    pub fn stats(&self) -> CacheStats {
        let count = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let (files, file_bytes) = {
            let kept = lock(&self.files);
            (kept.entries.len(), kept.weight)
        };
        // One look under the lock, let go before anything else is locked.
        let (audit_files, audit_bytes) = {
            let kept = lock(&self.audit);
            (kept.len(), kept.values().map(|file| file.bytes).sum())
        };
        CacheStats {
            audit_bytes_read: count(&self.counters.audit_bytes_read),
            audit_records_scanned: count(&self.counters.audit_records_scanned),
            views_built: count(&self.counters.views_built),
            views_shared: count(&self.counters.views_shared),
            files_parsed: count(&self.counters.files_parsed),
            files_shared: count(&self.counters.files_shared),
            audit_files,
            audit_bytes,
            views: lock(&self.views).len(),
            files,
            file_bytes,
        }
    }

    /// Let go of the values and views idle for `IDLE` or read from what is gone, at most once in
    /// `SWEEP`: the audit files are looked through where they are read (`evict`).
    fn sweep(&self, now: Instant) {
        {
            let mut swept = lock(&self.swept);
            if swept.is_some_and(|at| now.saturating_duration_since(at) < SWEEP) {
                return;
            }
            *swept = Some(now);
        }
        let idle = |used: Instant| now.saturating_duration_since(used) >= IDLE;
        let mut files = lock(&self.files);
        let gone: Vec<FileKey> = files
            .entries
            .iter()
            .filter(|(key, kept)| idle(kept.used) || !key.0.exists())
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            files.remove(&key);
        }
        drop(files);
        lock(&self.views).retain(|key, view| !idle(view.used) && key.0.exists());
    }

    /// Bring what is kept of the last `days` audit files up to date, and hand each to `each`,
    /// oldest file first. A file read before is read again only from where it was left, and each
    /// line is parsed once, for everything kept of it.
    fn kept_audit(&self, dir: &Path, days: usize, mut each: impl FnMut(&Path, &KeptAudit)) -> std::io::Result<()> {
        let mut files = crate::audit_log::audit_files(dir, days)?;
        files.reverse();
        // Held while reading: a request that comes meanwhile waits for this read rather than
        // parsing the same lines again.
        let mut kept = lock(&self.audit);
        evict(&mut kept, |file| file.used);
        let generation = || self.generations.fetch_add(1, Ordering::Relaxed) + 1;
        for file in files {
            #[cfg(test)]
            self.audit_peak.fetch_max(kept.values().map(|file| file.bytes).sum(), Ordering::Relaxed);
            let entry = kept.entry(file.clone()).or_insert_with(|| KeptAudit::new(generation()));
            let appended = entry.position.advance(&file)?;
            if matches!(appended.change, crate::jsonl::FileChange::Removed | crate::jsonl::FileChange::Replaced) {
                entry.restart(generation());
            }
            let bytes = appended.lines;
            if !bytes.is_empty() {
                self.counters.audit_bytes_read.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                let (mut records, mut alerts, mut calls) = (Vec::new(), Vec::new(), Vec::new());
                for line in bytes.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
                    let Ok(record) = serde_json::from_slice::<Value>(line) else { continue };
                    let call = audit::logged_call(&record);
                    let mut kept_any = call.is_some();
                    calls.extend(call);
                    if let Some(slim) = audit::slim(record) {
                        alerts.extend(audit::alert_of(&slim));
                        records.push(slim);
                        kept_any = true;
                    }
                    // Weighed by the line it was made of, its break included: a line nothing was
                    // kept of weighs nothing.
                    if kept_any {
                        entry.bytes += line.len() as u64 + 1;
                    }
                }
                entry.records.take_in(records);
                entry.alerts.take_in(alerts);
                entry.calls.take_in(calls);
            }
            entry.used = Instant::now();
            entry.last_use = self.next_use();
            each(&file, entry);
            // Kept within the budget as each file comes in, not once a scan of many days is
            // over: what it handed on is its reader's, and what the cache holds stays bounded.
            self.audit_within_budget(&mut kept, &file);
        }
        Ok(())
    }

    /// Let the least recently used audit files go until what is kept weighs no more than the
    /// budget. `reading`, the file just taken in, stays whatever it weighs, so the newest day is
    /// never read whole again at every look.
    fn audit_within_budget(&self, kept: &mut HashMap<PathBuf, KeptAudit>, reading: &Path) {
        let budget = self.audit_budget();
        let mut weight: u64 = kept.values().map(|file| file.bytes).sum();
        while weight > budget {
            let Some(oldest) = kept
                .iter()
                .filter(|(path, _)| path.as_path() != reading)
                .min_by_key(|(_, file)| file.last_use)
                .map(|(path, _)| path.clone())
            else {
                break;
            };
            weight -= kept.remove(&oldest).map_or(0, |file| file.bytes);
        }
    }

    /// The next use of a kept audit file or scan, later than every one before.
    fn next_use(&self) -> u64 {
        self.uses.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// What the audit files' kept records, alerts, and calls may weigh together.
    fn audit_budget(&self) -> u64 {
        #[cfg(test)]
        if let budget @ 1.. = self.audit_budget.load(Ordering::Relaxed) {
            return budget;
        }
        AUDIT_BYTES
    }

    /// The audit records of the last `days` files, oldest file first, in the chunks they were read
    /// in, each kept only as far as a scan reads it (`audit::slim`).
    pub fn audit_records(&self, dir: &Path, days: usize) -> std::io::Result<Vec<Arc<Vec<Value>>>> {
        let mut out = Vec::new();
        self.kept_audit(dir, days, |_, file| out.extend(file.records.0.iter().cloned()))?;
        Ok(out)
    }

    /// The workers' model and tool calls since `since` (ms), and what the harness did around every
    /// plane's, from the kept records of the days back to it, through a scan kept for those files:
    /// only the records appended since the last look are taken in (decision D157).
    pub fn audit_scan(&self, dir: &Path, now: i64, since: i64) -> std::io::Result<AuditScan> {
        let mut files: Vec<ScanInput> = Vec::new();
        self.kept_audit(dir, files_of_window(now, since), |path, file| {
            files.push((path.to_path_buf(), file.generation, file.records.0.clone()));
        })?;
        let held = |chunks: &[Arc<Vec<Value>>]| chunks.iter().map(|chunk| chunk.len()).sum::<usize>();
        let key: Vec<PathBuf> = files.iter().map(|(path, _, _)| path.clone()).collect();
        // The map's lock only finds (or makes) the scan; the scan is taken in under its own, so a
        // look at another window does not wait for this one's records.
        let scan = {
            let mut scans = lock(&self.scans);
            scans.retain(|_, (used, _, _)| used.elapsed() < IDLE);
            let (now, last_use) = (Instant::now(), self.next_use());
            let entry = scans.entry(key).or_insert_with(|| {
                let scan = KeptScan { taken: Vec::new(), scanner: Scanner::default() };
                (now, last_use, Arc::new(Mutex::new(scan)))
            });
            (entry.0, entry.1) = (now, last_use);
            let scan = entry.2.clone();
            // This scan's use is the latest: another goes first.
            while scans.len() > MOST_SCANS {
                let Some(oldest) =
                    scans.iter().min_by_key(|(_, (_, last_use, _))| *last_use).map(|(key, _)| key.clone())
                else {
                    break;
                };
                scans.remove(&oldest);
            }
            scan
        };
        let mut held_scan = lock(&scan);
        let kept = &mut *held_scan;
        // It goes on from where it was only while every file is the one it took in and only the
        // newest grew: a record appended to an older file belongs before what came after it.
        let last = files.len().saturating_sub(1);
        let goes_on = kept.taken.len() == files.len()
            && kept.taken.iter().zip(&files).enumerate().all(|(n, ((generation, took), (_, now, chunks)))| {
                generation == now && (n == last || *took >= held(chunks))
            });
        if !goes_on {
            kept.scanner = Scanner::default();
            kept.taken = files.iter().map(|(_, generation, _)| (*generation, 0)).collect();
        }
        for ((_, _, chunks), (_, took)) in files.iter().zip(kept.taken.iter_mut()) {
            let fresh: Vec<&Value> = chunks.iter().flat_map(|chunk| chunk.iter()).skip(*took).collect();
            self.counters.audit_records_scanned.fetch_add(fresh.len() as u64, Ordering::Relaxed);
            *took += fresh.len();
            fresh.into_iter().for_each(|record| kept.scanner.take(record));
        }
        Ok(kept.scanner.since(since))
    }

    /// The alerts recorded since `since` (ms), oldest first, as the inbox shows them. They were
    /// taken out as their lines were read: a look that finds nothing appended reads nothing and
    /// looks through no record, and an alert appended since the last look is in this one.
    pub fn alerts(&self, dir: &Path, now: i64, since: i64) -> std::io::Result<Vec<AlertNote>> {
        let mut chunks = Vec::new();
        self.kept_audit(dir, files_of_window(now, since), |_, file| chunks.extend(file.alerts.0.iter().cloned()))?;
        // Picked out of the chunks the read handed over, with the cache's lock let go.
        Ok(chunks.iter().flat_map(|chunk| chunk.iter()).filter(|alert| alert.at >= since).cloned().collect())
    }

    /// Every model call the audit files of the last `days` hold, oldest file first, taken from
    /// each line as it was read for everything else: the week's cost and every plane's spending
    /// are counted from these.
    pub fn logged_calls(&self, dir: &Path, days: usize) -> std::io::Result<Vec<Arc<Vec<LoggedCall>>>> {
        let mut out = Vec::new();
        self.kept_audit(dir, days, |_, file| out.extend(file.calls.0.iter().cloned()))?;
        Ok(out)
    }

    /// Where a window of `file` from `from` may begin, its marks brought up to date by scanning
    /// only what was appended.
    pub fn window_start(&self, file: &Path, from: &str) -> std::io::Result<u64> {
        let mut all = lock(&self.marks);
        evict(&mut all, |marks| marks.used);
        let kept = all.entry(file.to_path_buf()).or_insert_with(Marks::new);
        let appended = kept.position.advance(file)?;
        if matches!(appended.change, crate::jsonl::FileChange::Removed | crate::jsonl::FileChange::Replaced) {
            let position = std::mem::take(&mut kept.position);
            *kept = Marks::new();
            kept.position = position;
        }
        kept.scan(&appended.lines);
        kept.used = Instant::now();
        Ok(kept.start(from))
    }

    /// The whole records of the last `days` audit files written at `from` or later (every line
    /// with `from` empty), oldest first, as `keep` makes them of each line: it sees the raw line
    /// and parses only those it wants. A day of the log is tens of megabytes; a reader that wants
    /// a task's or a trace's records no longer parses all of it.
    pub fn load_window<T>(
        &self,
        dir: &Path,
        days: usize,
        from: &str,
        mut keep: impl FnMut(&str) -> Option<T>,
    ) -> std::io::Result<Vec<T>> {
        let mut files = crate::audit_log::audit_files(dir, days)?;
        files.reverse();
        // Files are named by the local day, times written in UTC: a file named two days before
        // `from` holds nothing wanted, whatever the time zone.
        let first_day = chrono::DateTime::parse_from_rfc3339(from)
            .map(|at| (at - chrono::Duration::days(1)).format("%Y-%m-%d").to_string())
            .unwrap_or_default();
        let mut kept = Vec::new();
        for file in files {
            let day = file.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
            if day.len() == 10 && day < first_day.as_str() {
                continue;
            }
            let start = self.window_start(&file, from)?;
            let mut handle = match std::fs::File::open(&file) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            handle.seek(SeekFrom::Start(start))?;
            let mut bytes = Vec::new();
            handle.read_to_end(&mut bytes)?;
            // The window obeys the same newline commit boundary as its incremental marks.
            let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            for line in String::from_utf8_lossy(&bytes[..end]).lines() {
                if audit::raw_ts(line).is_some_and(|ts| ts >= from)
                    && let Some(record) = keep(line)
                {
                    kept.push(record);
                }
            }
        }
        Ok(kept)
    }

    /// What `parse` makes of the whole file at `path`, once for each state of the file and each
    /// `name` (what else it was made from), with what it weighs in memory, about. None when there
    /// is no such file, or it cannot be read as one; that is not kept.
    pub fn file<V: Send + Sync + 'static>(
        &self,
        path: &Path,
        name: &str,
        parse: impl FnOnce(&Path) -> Option<(V, u64)>,
    ) -> Option<Arc<V>> {
        self.try_file(path, name, |path| Ok(parse(path))).ok().flatten()
    }

    /// A required read can fail at the stamp or the contents. Only a successful parse is cached.
    pub fn try_file<V: Send + Sync + 'static>(
        &self,
        path: &Path,
        name: &str,
        parse: impl FnOnce(&Path) -> std::io::Result<Option<(V, u64)>>,
    ) -> std::io::Result<Option<Arc<V>>> {
        let now = Instant::now();
        self.sweep(now);
        let key: FileKey = (path.to_path_buf(), TypeId::of::<V>(), name.to_string());
        // Stamped before it is read: one that changes meanwhile shows changed at the next look.
        let Some(stamp) = FileStamp::try_of(path)? else {
            lock(&self.files).remove(&key);
            return Ok(None);
        };
        if let Some(kept) = lock(&self.files).entries.get_mut(&key)
            && kept.stamp == stamp
            && let Ok(value) = kept.value.clone().downcast::<V>()
        {
            kept.used = now;
            self.counters.files_shared.fetch_add(1, Ordering::Relaxed);
            return Ok(Some(value));
        }
        self.counters.files_parsed.fetch_add(1, Ordering::Relaxed);
        let Some((value, weight)) = parse(path)? else { return Ok(None) };
        let value = Arc::new(value);
        let kept = KeptFile { stamp, value: value.clone(), weight: weight.max(LEAST_WEIGHT), used: now };
        lock(&self.files).keep(key, kept);
        Ok(Some(value))
    }

    /// The view `name` of type `V` of the NyPi home `home`, as kept while its `salt` and its
    /// inputs are as they were; else built by `build` (which records what it reads, `Inputs`),
    /// kept, and returned. A build that gives nothing keeps nothing. Built outside the lock: a
    /// page's view of another subject does not wait for it.
    pub fn view<V: Clone + Send + Sync + 'static>(
        &self,
        home: &Path,
        name: &str,
        salt: &str,
        build: impl FnOnce(&mut Inputs) -> Option<V>,
    ) -> Option<V> {
        self.try_view(home, name, salt, |inputs| Ok::<_, std::convert::Infallible>(build(inputs))).unwrap()
    }

    /// A failed read never populates the cache or serves as a missing view.
    pub fn try_view<V: Clone + Send + Sync + 'static, E>(
        &self,
        home: &Path,
        name: &str,
        salt: &str,
        build: impl FnOnce(&mut Inputs) -> Result<Option<V>, E>,
    ) -> Result<Option<V>, E> {
        self.sweep(Instant::now());
        let key: ViewKey = (home.to_path_buf(), TypeId::of::<V>(), name.to_string());
        {
            let mut views = lock(&self.views);
            if let Some(entry) = views.get_mut(&key)
                && entry.salt == salt
                && entry.inputs.unchanged()
                && let Some(value) = entry.value.downcast_ref::<V>()
            {
                entry.used = Instant::now();
                self.counters.views_shared.fetch_add(1, Ordering::Relaxed);
                return Ok(Some(value.clone()));
            }
            // Release stale snapshots before advancing their copy-on-write log folds.
            views.remove(&key);
        }
        let mut inputs = Inputs::default();
        let Some(value) = build(&mut inputs)? else { return Ok(None) };
        self.counters.views_built.fetch_add(1, Ordering::Relaxed);
        let mut views = lock(&self.views);
        views.insert(
            key,
            ViewEntry { salt: salt.to_string(), inputs, value: Arc::new(value.clone()), used: Instant::now() },
        );
        while views.len() > MOST_VIEWS {
            let Some(oldest) = views.iter().min_by_key(|(_, entry)| entry.used).map(|(key, _)| key.clone()) else {
                break;
            };
            views.remove(&oldest);
        }
        Ok(Some(value))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::Write;

    use serde_json::json;

    use super::*;

    fn timed(i: usize, ts: &str) -> String {
        format!("{}\n", json!({ "payload": { "n": i }, "source": "agent", "ts": ts }))
    }

    fn second(i: usize) -> String {
        format!("2026-11-25T10:{:02}:{:02}+00:00", i / 60, i % 60)
    }

    /// Both the incremental scan and a raw window report a failed read after a warm cache.
    #[test]
    fn unreadable_audit_does_not_become_an_empty_window() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let path = dir.path().join("2026-11-25.jsonl");
        let window = || cache.load_window(dir.path(), 1, "", audit::parse);
        assert!(window().unwrap().is_empty());
        std::fs::write(&path, format!("{}{{", timed(1, &second(1)))).unwrap();
        assert_eq!(window().unwrap().len(), 1);
        cache.audit_records(dir.path(), 1).unwrap();
        let saved = dir.path().join("saved");
        std::fs::rename(&path, &saved).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(window().is_err());
        assert!(cache.audit_records(dir.path(), 1).is_err());
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(saved, path).unwrap();
        assert_eq!(window().unwrap().len(), 1);
    }

    /// A window's lines are told by their raw time and cause, and only those kept are parsed.
    #[test]
    fn a_window_reads_lines_by_their_raw_time_and_cause() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let line = |value: Value| serde_json::to_string(&value).unwrap();
        let early = line(
            json!({ "cause": "p-1", "payload": { "ts": "2026-11-25T23:00:00Z" }, "source": "agent", "ts": "2026-11-25T09:00:00+00:00" }),
        );
        let pulse = line(json!({ "payload": { "id": "p-1" }, "source": "pulse", "ts": "2026-11-25T10:00:00+00:00" }));
        let caused =
            line(json!({ "cause": "p-1", "payload": {}, "source": "agent", "ts": "2026-11-25T10:00:01+00:00" }));
        let other = line(
            json!({ "cause": "p-9", "payload": { "source": "pulse" }, "source": "agent", "ts": "2026-11-25T10:00:02+00:00" }),
        );
        std::fs::write(dir.path().join("2026-11-23.jsonl"), format!("{caused}\n")).unwrap();
        std::fs::write(dir.path().join("2026-11-25.jsonl"), format!("{early}\n{pulse}\n{caused}\n{other}\n")).unwrap();
        let kept = cache
            .load_window(dir.path(), 3, "2026-11-25T09:30:00+00:00", |line| {
                (audit::raw_is_pulse(line) || audit::raw_cause(line) == Some("p-1"))
                    .then(|| audit::parse(line))
                    .flatten()
            })
            .unwrap();
        let times: Vec<&str> = kept.iter().filter_map(|r| r["ts"].as_str()).collect();
        assert_eq!(times, ["2026-11-25T10:00:00+00:00", "2026-11-25T10:00:01+00:00"]);
        assert_eq!(
            cache.load_window(dir.path(), 3, "", audit::parse).unwrap().len(),
            5,
            "an empty start reads every line"
        );
    }

    /// A window begins near its start, by the marks taken from the file's raw lines, and still
    /// returns every line from its time on.
    #[test]
    fn a_window_begins_at_the_marks_near_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let file = dir.path().join("2026-11-25.jsonl");
        let text: String = (0..1000).map(|i| timed(i, &second(i))).collect();
        std::fs::write(&file, text).unwrap();
        let kept = cache.load_window(dir.path(), 2, &second(900), audit::parse).unwrap();
        assert_eq!(kept.len(), 100);
        assert_eq!(kept[0]["payload"]["n"], 900);
        assert!(lock(&cache.marks).get(&file).unwrap().marks.len() >= 3, "marks were taken as it was read");
    }

    /// A file scanned a line at a time is marked as sparsely as one scanned whole: lines are
    /// counted across appends, not from each append's start.
    #[test]
    fn marks_stay_sparse_when_lines_come_one_at_a_time() {
        let mut whole = Marks::new();
        let mut each = Marks::new();
        let mut text = String::new();
        for i in 0..1000 {
            let line = timed(i, &second(i));
            each.scan(line.as_bytes());
            text.push_str(&line);
        }
        whole.scan(text.as_bytes());
        assert_eq!(each.marks, whole.marks);
        assert_eq!(each.marks.len(), 3, "a mark every {MARK_EVERY} lines");
        assert_eq!((each.lines, each.scanned), (1000, text.len() as u64));
        // A half line waits, and is counted once it is whole.
        let next = timed(1000, &second(1000));
        let (head, tail) = next.split_at(10);
        each.scan(head.as_bytes());
        assert_eq!(each.lines, 1000);
        let mut rest = head.as_bytes().to_vec();
        rest.extend_from_slice(tail.as_bytes());
        each.scan(&rest);
        assert_eq!(each.lines, 1001);
    }

    /// Times that step back (several processes appending at once) keep the marks in order, and a
    /// window never begins after a line of its time, however early in the file that line sits.
    #[test]
    fn a_window_misses_no_line_written_out_of_order() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let file = dir.path().join("2026-11-25.jsonl");
        // Line 100 was stamped by a clock ahead of the others.
        let lines: Vec<String> = (0..1000).map(|i| timed(i, &if i == 100 { second(990) } else { second(i) })).collect();
        // Appended a few lines at a time, read between, as a polling board reads a busy log.
        let mut handle = std::fs::File::create(&file).unwrap();
        for chunk in lines.chunks(7) {
            handle.write_all(chunk.concat().as_bytes()).unwrap();
            cache.window_start(&file, &second(0)).unwrap();
        }
        let kept = cache.load_window(dir.path(), 2, &second(950), audit::parse).unwrap();
        let numbers: Vec<u64> = kept.iter().filter_map(|r| r["payload"]["n"].as_u64()).collect();
        assert_eq!(numbers.first(), Some(&100), "the early line of a late time is in the window");
        assert_eq!(numbers.len(), 51);
        {
            let all = lock(&cache.marks);
            let marks = &all.get(&file).unwrap().marks;
            assert_eq!(marks.len(), 3);
            assert!(marks.windows(2).all(|pair| pair[0].0 <= pair[1].0), "the marks are in order: {marks:?}");
        }
        assert!(cache.window_start(&file, &second(995)).unwrap() > 0);
    }

    /// A file read once is read again only from where it was left, a line still being written
    /// waits, and what no scan reads is not kept.
    #[test]
    fn only_what_was_appended_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let file = dir.path().join("2026-11-25.jsonl");
        let call = json!({ "ts": "2026-11-25T10:00:00Z", "source": "agent", "payload": { "type": "message_end",
            "message": { "role": "assistant", "content": [ { "type": "text", "text": "long reasoning" },
                { "type": "toolCall", "id": "w1", "name": "bash", "arguments": { "command": "ls" } } ],
                "usage": { "input": 5 }, "stopReason": "toolUse", "timestamp": 1 } } });
        let noise = json!({ "ts": "2026-11-25T10:00:01Z", "source": "agent", "payload": { "type": "message_update" } });
        std::fs::write(&file, format!("{call}\n{noise}\n{{\"ts\":")).unwrap();
        let first = cache.audit_records(dir.path(), 2).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].len(), 1, "the update is not kept, the half line waits");
        let kept = &first[0][0]["payload"]["message"];
        assert_eq!(
            kept["content"],
            json!([{ "type": "toolCall", "id": "w1", "name": "bash", "arguments": { "command": "ls" } }])
        );
        assert_eq!(kept["usage"]["input"], 5);
        let read = cache.stats().audit_bytes_read;
        let mut handle = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        writeln!(handle, "\"2026-11-25T10:00:02Z\",\"source\":\"pulse\",\"payload\":{{\"id\":\"p-1\",\"causation\":null,\"payload\":{{\"kind\":\"userMessage\",\"text\":\"secret words\"}}}}}}").unwrap();
        let second: Vec<Value> =
            cache.audit_records(dir.path(), 2).unwrap().iter().flat_map(|chunk| chunk.iter().cloned()).collect();
        assert_eq!(second.len(), 2, "the finished line is read once");
        assert_eq!(second[1]["payload"]["id"], "p-1");
        assert!(second[1]["payload"]["payload"]["text"].is_null(), "a pulse's text is not kept");
        let appended = cache.stats().audit_bytes_read - read;
        assert!(appended > 0 && appended < 200, "only the appended line was read again: {appended} bytes");
        cache.audit_records(dir.path(), 2).unwrap();
        assert_eq!(cache.stats().audit_bytes_read - read, appended, "nothing new, nothing read");
    }

    /// The alerts are taken from each audit line once, as it is read (decision D147): a look that
    /// finds nothing appended reads nothing and still gives every alert; one appended since, as its
    /// own record or as a pulse, is in the next look; a window leaves out what was recorded before
    /// it; and a file replaced by another gives up the alerts of the one it replaced.
    #[test]
    fn alerts_are_kept_as_read_and_follow_what_is_appended() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let file = dir.path().join("2026-11-25.jsonl");
        let at = |minute: u32| format!("2026-11-25T10:{minute:02}:00+00:00");
        let ms = |minute: u32| audit::ms_of(&at(minute)).unwrap();
        let alert = |seq: u32, minute: u32, message: &str| {
            let alert = json!({ "level": "warning", "message": message, "at": at(minute) });
            format!(
                "{}\n",
                json!({ "payload": alert, "seq": seq, "session": "s1", "source": "alert", "ts": at(minute) })
            )
        };
        let pulse = |seq: u32, minute: u32, message: &str| {
            let alert = json!({ "level": "error", "message": message, "at": at(minute) });
            let pulse = json!({ "id": format!("p-{seq}"), "causation": null, "source": { "module": "watchdog" },
                "payload": { "kind": "alert", "alert": alert } });
            format!(
                "{}\n",
                json!({ "payload": pulse, "seq": seq, "session": "s1", "source": "pulse", "ts": at(minute) })
            )
        };
        let shown = |alerts: &[AlertNote]| -> Vec<(String, String)> {
            alerts.iter().map(|alert| (alert.key.clone(), alert.message.clone())).collect()
        };
        let note = |key: &str, message: &str| (key.to_string(), message.to_string());
        let (now, day) = (ms(30), ms(30) - 86_400_000);
        assert!(cache.alerts(dir.path(), now, day).unwrap().is_empty(), "no log yet");

        std::fs::write(&file, format!("{}{}", timed(0, &at(0)), alert(1, 1, "The disk is nearly full"))).unwrap();
        let first = cache.alerts(dir.path(), now, day).unwrap();
        assert_eq!(shown(&first), [note("s1:1", "The disk is nearly full")]);
        assert_eq!((first[0].at, first[0].level.as_str(), first[0].since.as_str()), (ms(1), "warning", at(1).as_str()));

        let read = cache.stats().audit_bytes_read;
        for _ in 0..3 {
            assert_eq!(cache.alerts(dir.path(), now, day).unwrap(), first, "nothing appended, no alert lost");
        }
        assert_eq!(cache.stats().audit_bytes_read, read, "nothing appended, nothing read");

        let mut handle = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        let appended = pulse(2, 2, "A task stalled");
        handle.write_all(appended.as_bytes()).unwrap();
        let second = cache.alerts(dir.path(), now, day).unwrap();
        assert_eq!(shown(&second), [note("s1:1", "The disk is nearly full"), note("s1:2", "A task stalled")]);
        assert_eq!(second[1].level, "error");
        assert_eq!(cache.stats().audit_bytes_read - read, appended.len() as u64, "only the appended line was read");
        // The scans share the records the alerts were taken from: they read no byte again.
        assert_eq!(cache.audit_scan(dir.path(), now, day).unwrap().alert_errors, 0, "a pulse is not an `alert` record");
        assert_eq!(cache.stats().audit_bytes_read - read, appended.len() as u64);

        assert_eq!(
            shown(&cache.alerts(dir.path(), now, ms(2)).unwrap()),
            [note("s1:2", "A task stalled")],
            "the window's own"
        );
        assert!(cache.alerts(dir.path(), now, ms(3)).unwrap().is_empty());

        // The next day's file is found as it appears, and the alerts come oldest first.
        let next = dir.path().join("2026-11-26.jsonl");
        std::fs::write(&next, alert(1, 20, "The relay is unreachable").replace("\"s1\"", "\"s2\"")).unwrap();
        assert_eq!(
            shown(&cache.alerts(dir.path(), now, day).unwrap()).last(),
            Some(&note("s2:1", "The relay is unreachable"))
        );
        assert_eq!(cache.alerts(dir.path(), now, day).unwrap().len(), 3);

        let draft = dir.path().join("draft");
        std::fs::write(&draft, alert(7, 5, "Another log altogether")).unwrap();
        std::fs::rename(&draft, &file).unwrap();
        assert_eq!(
            shown(&cache.alerts(dir.path(), now, day).unwrap()),
            [note("s1:7", "Another log altogether"), note("s2:1", "The relay is unreachable")]
        );
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_file(&next).unwrap();
        assert!(cache.alerts(dir.path(), now, day).unwrap().is_empty(), "a log that is gone has no alerts");
    }

    /// Lines of every kind a scan, the inbox, and the cost index read, at second `s` of a day.
    struct Lines {
        day: &'static str,
    }

    impl Lines {
        fn at(&self, s: u32) -> String {
            format!("{}T10:{:02}:{:02}+00:00", self.day, s / 60, s % 60)
        }

        fn ms(&self, s: u32) -> i64 {
            audit::ms_of(&self.at(s)).unwrap()
        }

        fn line(&self, s: u32, source: &str, payload: Value) -> String {
            format!(
                "{}\n",
                json!({ "payload": payload, "seq": s, "session": "s1", "source": source, "ts": self.at(s) })
            )
        }

        fn call(&self, s: u32, id: &str) -> String {
            self.line(
                s,
                "agent",
                json!({ "type": "message_end", "message": { "role": "assistant",
                "content": [ { "type": "toolCall", "id": id, "name": "bash", "arguments": { "command": "ls" } } ],
                "usage": { "input": 5 }, "stopReason": "toolUse", "timestamp": 1 } }),
            )
        }

        fn result(&self, s: u32, id: &str, text: &str) -> String {
            self.line(
                s,
                "agent",
                json!({ "type": "message_end", "message": { "role": "toolResult", "toolCallId": id,
                "content": [ { "type": "text", "text": text } ], "isError": false } }),
            )
        }

        fn finished(&self, s: u32, id: &str, ms: u64) -> String {
            self.line(
                s,
                "pulse",
                json!({ "id": format!("p-{s}"), "causation": null,
                "payload": { "kind": "toolFinished", "callId": id, "durationMs": ms } }),
            )
        }

        /// Everything else a scan counts or keeps, and a chat call the cost index counts.
        fn others(&self, s: u32) -> String {
            [
                self.line(s, "approval", json!({ "stage": "guardian", "autoApproved": s.is_multiple_of(2) })),
                self.line(s, "fabric", json!({ "result": { "isError": s.is_multiple_of(3) } })),
                self.line(s, "alert", json!({ "level": "error", "message": format!("alert {s}"), "at": self.at(s) })),
                self.line(
                    s,
                    "harness",
                    json!({ "retry": { "type": "auto_retry_start", "attempt": 1, "maxAttempts": 3,
                    "delayMs": 10, "errorMessage": "busy" } }),
                ),
                self.line(
                    s,
                    "approval",
                    json!({ "request": { "callId": format!("q{s}"), "tool": "bash", "summary": "ls" } }),
                ),
                self.line(
                    s,
                    "approval",
                    json!({ "decision": { "callId": format!("q{s}"), "approved": true, "note": "" } }),
                ),
                self.line(
                    s,
                    "chat",
                    json!({ "type": "message_end", "message": { "role": "assistant", "content": [],
                    "usage": { "input": 3 }, "stopReason": "stop", "timestamp": 1 } }),
                ),
            ]
            .concat()
        }

        /// A tool call with its result and its pulse, and the others, at `s` and the seconds after.
        fn work(&self, s: u32, id: &str) -> String {
            [
                self.call(s, id),
                self.result(s + 1, id, &format!("out {id}")),
                self.finished(s + 2, id, 700),
                self.others(s + 3),
            ]
            .concat()
        }
    }

    /// What a scan holds, as text to compare: every call, tool, note, pulse, and count.
    fn told(scan: &AuditScan) -> String {
        let calls: Vec<_> = scan.calls.iter().map(|call| (call.at, call.usage.input_tokens)).collect();
        let tools: Vec<_> = scan
            .tools
            .iter()
            .map(|tool| (tool.at, tool.call_id.clone(), tool.duration_ms, tool.output.clone(), tool.ended))
            .collect();
        let notes: Vec<_> = scan
            .harness
            .iter()
            .map(|note| {
                let decided = match &note.note {
                    audit::Note::Approval { decided, .. } => decided.as_ref().map(|(at, yes, _)| (*at, *yes)),
                    _ => None,
                };
                (note.at, note.plane, decided)
            })
            .collect();
        let counts = (
            scan.guardian_auto_approved,
            scan.guardian_escalated,
            scan.fabric_calls,
            scan.fabric_errors,
            scan.alert_errors,
        );
        format!("{calls:?} {tools:?} {notes:?} {:?} {counts:?}", scan.pulses)
    }

    /// Decision D157: each audit byte is read once for every reader (the scans, the inbox, the
    /// cost index), a look at a log nothing was appended to reads no byte and takes in no record,
    /// and an append is read and taken into the kept scan alone, which still gives, for any
    /// window, what a scan from nothing gives.
    #[test]
    fn every_reader_shares_one_read_and_a_kept_scan_takes_in_only_what_was_appended() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let lines = Lines { day: "2026-11-25" };
        let file = dir.path().join("2026-11-25.jsonl");
        let first: String = (0..10).map(|n| lines.work(n * 10, &format!("w{n}"))).collect();
        std::fs::write(&file, &first).unwrap();
        let now = lines.ms(600);
        let windows = [lines.ms(0) - 86_400_000, lines.ms(35), lines.ms(81), now];
        let fresh = |since: i64| told(&ReadCache::new().audit_scan(dir.path(), now, since).unwrap());

        for since in windows {
            assert_eq!(told(&cache.audit_scan(dir.path(), now, since).unwrap()), fresh(since), "from {since}");
        }
        let calls: usize = cache.logged_calls(dir.path(), 2).unwrap().iter().map(|chunk| chunk.len()).sum();
        assert_eq!(calls, 20, "a worker's and chat's call of each piece of work, from the same read");
        assert_eq!(cache.alerts(dir.path(), now, windows[0]).unwrap().len(), 10);
        let records: usize = cache.audit_records(dir.path(), 2).unwrap().iter().map(|chunk| chunk.len()).sum();
        let stats = cache.stats();
        assert_eq!(stats.audit_bytes_read, first.len() as u64, "every byte read once, for every reader");
        assert_eq!(stats.audit_records_scanned, records as u64, "every record taken in once, for every window");

        for since in windows {
            cache.audit_scan(dir.path(), now, since).unwrap();
            cache.logged_calls(dir.path(), 2).unwrap();
            cache.alerts(dir.path(), now, since).unwrap();
        }
        assert_eq!(cache.stats(), stats, "nothing appended: nothing read, nothing taken in");

        // A result whose call is already taken in, and more work: only these are read and taken in.
        let appended = [lines.call(200, "late"), lines.result(201, "w9", "again"), lines.work(210, "w10")].concat();
        std::fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(appended.as_bytes()).unwrap();
        for since in windows {
            assert_eq!(
                told(&cache.audit_scan(dir.path(), now, since).unwrap()),
                fresh(since),
                "from {since}, after the append"
            );
        }
        let now_records: usize = cache.audit_records(dir.path(), 2).unwrap().iter().map(|chunk| chunk.len()).sum();
        let after = cache.stats();
        assert_eq!(after.audit_bytes_read - stats.audit_bytes_read, appended.len() as u64);
        assert_eq!(after.audit_records_scanned - stats.audit_records_scanned, (now_records - records) as u64);
        let late = cache.audit_scan(dir.path(), now, windows[0]).unwrap();
        assert_eq!(late.tools.iter().find(|tool| tool.call_id == "late").and_then(|tool| tool.duration_ms), None);
    }

    /// A kept scan starts again whenever what it took in is no longer what the files hold: a file
    /// replaced by another or cut short, an older file grown, the next day's file begun (the files
    /// of a window turn over), and a file gone. Each time it gives what a scan from nothing gives.
    #[test]
    fn a_kept_scan_starts_again_when_a_file_is_not_the_one_it_took_in() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let (one, two) = (Lines { day: "2026-11-25" }, Lines { day: "2026-11-26" });
        let (first, second) = (dir.path().join("2026-11-25.jsonl"), dir.path().join("2026-11-26.jsonl"));
        let now = two.ms(900);
        let since = one.ms(0) - 86_400_000;
        let same = |what: &str| {
            let kept = told(&cache.audit_scan(dir.path(), now, since).unwrap());
            assert_eq!(kept, told(&ReadCache::new().audit_scan(dir.path(), now, since).unwrap()), "{what}");
            kept
        };
        let taken = || cache.stats().audit_records_scanned;
        std::fs::write(&first, (0..4).map(|n| one.work(n * 10, &format!("a{n}"))).collect::<String>()).unwrap();
        let whole = same("read first");
        assert!(whole.contains("\"a3\""));

        // Replaced by another log, longer, of other calls.
        let draft = dir.path().join("draft");
        std::fs::write(&draft, (0..6).map(|n| one.work(n * 10, &format!("b{n}"))).collect::<String>()).unwrap();
        std::fs::rename(&draft, &first).unwrap();
        let before = taken();
        let replaced = same("replaced");
        assert!(replaced.contains("\"b5\"") && !replaced.contains("\"a0\""), "nothing of the old file: {replaced}");
        // Nine records a scan reads of each piece of work: chat's own call is its turn log's.
        assert_eq!(taken() - before, 6 * 9, "every record of the new file, once");

        // Cut short, then written again in place.
        std::fs::write(&first, one.work(0, "c0")).unwrap();
        let cut = same("cut short");
        assert!(cut.contains("\"c0\"") && !cut.contains("\"b0\""), "{cut}");

        // The next day's file begins: the window's files are others, read in their order.
        std::fs::write(&second, two.work(0, "d0")).unwrap();
        let both = same("a new day");
        assert!(both.find("\"c0\"") < both.find("\"d0\""), "oldest file first: {both}");
        let before = taken();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&second)
            .unwrap()
            .write_all(two.work(10, "d1").as_bytes())
            .unwrap();
        same("the newest file grew");
        assert_eq!(taken() - before, 9, "only what the newest file was appended");

        // A late writer appends to the older file: its records come before the newer file's.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&first)
            .unwrap()
            .write_all(one.work(500, "c1").as_bytes())
            .unwrap();
        let grown = same("an older file grew");
        assert!(grown.find("\"c1\"") < grown.find("\"d0\""), "{grown}");

        std::fs::remove_file(&second).unwrap();
        let gone = same("a file gone");
        assert!(!gone.contains("\"d0\""), "{gone}");
    }

    fn built(cache: &ReadCache, home: &Path, file: &Path, salt: &str, builds: &Cell<u32>) -> String {
        cache
            .view(home, "view", salt, |inputs| {
                builds.set(builds.get() + 1);
                inputs.read(file);
                Some(std::fs::read_to_string(file).unwrap_or_default())
            })
            .unwrap()
    }

    /// A view is shared while its files stand, built again when one changes (or first appears),
    /// and never served to another home under the same name.
    #[test]
    fn a_view_is_kept_per_home_and_per_state_of_its_files() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let cache = ReadCache::new();
        let builds = Cell::new(0);
        let file = one.path().join("turns.jsonl");
        assert_eq!(built(&cache, one.path(), &file, "", &builds), "");
        std::fs::write(&file, "a").unwrap();
        assert_eq!(built(&cache, one.path(), &file, "", &builds), "a", "a file that appeared is read");
        assert_eq!(built(&cache, one.path(), &file, "", &builds), "a");
        assert_eq!(builds.get(), 2, "an unchanged view is shared");
        std::fs::write(&file, "ab").unwrap();
        assert_eq!(built(&cache, one.path(), &file, "", &builds), "ab");
        assert_eq!(built(&cache, one.path(), &file, "other", &builds), "ab");
        assert_eq!(builds.get(), 4, "a new salt builds again");
        let theirs = two.path().join("turns.jsonl");
        std::fs::write(&theirs, "theirs").unwrap();
        assert_eq!(built(&cache, two.path(), &theirs, "other", &builds), "theirs", "another home's view is its own");
        assert_eq!(built(&cache, one.path(), &file, "other", &builds), "ab");
        assert_eq!(builds.get(), 5);
        let stats = cache.stats();
        assert_eq!((stats.views_built, stats.views_shared, stats.views), (5, 2, 2));
    }

    /// Past its bound, the least recently used view goes; a build that gives nothing keeps
    /// nothing; views of two types under one name are two views.
    #[test]
    fn views_are_bounded_and_failures_are_not_kept() {
        let home = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        for n in 0..MOST_VIEWS + 5 {
            cache.view(home.path(), &format!("v{n}"), "", |_| Some(n));
        }
        assert_eq!(cache.stats().views, MOST_VIEWS);
        assert_eq!(cache.view(home.path(), "v0", "", |_| None::<usize>), None, "the oldest went");
        assert_eq!(
            cache.view(home.path(), &format!("v{}", MOST_VIEWS + 4), "", |_| Some(0usize)),
            Some(MOST_VIEWS + 4)
        );
        assert_eq!(cache.view(home.path(), "v1", "", |_| Some("text".to_string())), Some("text".to_string()));
    }

    /// Two caches share nothing, and a cache dropped lets go of what it kept: no state of these
    /// reads outlives the cache that holds it.
    #[test]
    fn caches_are_their_owners_and_go_with_them() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("2026-11-25.jsonl");
        std::fs::write(
            &file,
            format!("{}\n", json!({ "payload": { "id": "p-1" }, "source": "pulse", "ts": "2026-11-25T10:00:00Z" })),
        )
        .unwrap();
        let one = ReadCache::new();
        let chunk = one.audit_records(dir.path(), 1).unwrap().remove(0);
        let held = Arc::downgrade(&chunk);
        drop(chunk);
        let two = ReadCache::new();
        assert_eq!(two.stats().audit_files, 0, "another cache holds nothing of the first's");
        two.audit_records(dir.path(), 1).unwrap();
        assert_eq!((one.stats().audit_files, two.stats().audit_files), (1, 1));
        assert!(held.upgrade().is_some(), "kept while its cache lives");
        drop(one);
        assert!(held.upgrade().is_none(), "let go with its cache");
    }

    /// A file replaced by another, here a longer one of shorter lines, is marked again from its
    /// start: no mark of the old file points into the new one.
    #[test]
    fn a_replaced_file_is_marked_again_from_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let file = dir.path().join("2026-11-25.jsonl");
        let pad = "x".repeat(120);
        let old: String = (0..300)
            .map(|i| format!("{}\n", json!({ "payload": { "n": i, "pad": pad }, "source": "agent", "ts": second(i) })))
            .collect();
        std::fs::write(&file, &old).unwrap();
        assert!(cache.window_start(&file, &second(260)).unwrap() > 0, "marked");
        let new: String = (0..900).map(|i| timed(i, &second(i))).collect();
        assert!(new.len() > old.len());
        let draft = dir.path().join("draft");
        std::fs::write(&draft, &new).unwrap();
        std::fs::rename(&draft, &file).unwrap();
        let kept = cache.load_window(dir.path(), 2, &second(260), audit::parse).unwrap();
        assert_eq!(kept.len(), 640, "every line of the window");
        assert_eq!(kept[0]["payload"]["n"], 260);
        assert_eq!(lock(&cache.marks).get(&file).unwrap().lines, 900);
    }

    /// A file written whole and renamed into place, at the same length and the same time, is
    /// another file: the view and the value read from it are made again (decision D135).
    #[test]
    fn a_replacement_of_the_same_length_and_time_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let file = dir.path().join("status.json");
        let at = SystemTime::now() - Duration::from_secs(60);
        let put = |text: &str| {
            let draft = dir.path().join("draft");
            std::fs::write(&draft, text).unwrap();
            std::fs::File::options().write(true).open(&draft).unwrap().set_modified(at).unwrap();
            std::fs::rename(&draft, &file).unwrap();
        };
        let view = || {
            let view = cache.view(dir.path(), "view", "", |inputs| {
                inputs.read(&file);
                std::fs::read_to_string(&file).ok()
            });
            let value = cache.file(&file, "", |path| Some((std::fs::read_to_string(path).ok()?, 1)));
            (view.unwrap(), value.unwrap().to_string())
        };
        put("one");
        let before = FileStamp::of(&file).unwrap();
        assert_eq!(view(), ("one".into(), "one".into()));
        put("two");
        let after = FileStamp::of(&file).unwrap();
        assert_eq!((before.length(), before.modified()), (after.length(), after.modified()));
        assert_eq!(view(), ("two".into(), "two".into()));
    }

    /// What is kept of whole files weighs no more than its budget, small values stay beside each
    /// other whatever their files weigh, and what is idle or gone is let go, views with it.
    #[test]
    fn kept_values_are_bounded_by_weight_and_let_go() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let files: Vec<PathBuf> = (0..200).map(|n| dir.path().join(format!("{n}.jsonl"))).collect();
        for file in &files {
            std::fs::write(file, "x").unwrap();
        }
        let small = |file: &Path| cache.file(file, "", |_| Some((true, 1)));
        for _ in 0..3 {
            files.iter().for_each(|file| assert_eq!(small(file).as_deref(), Some(&true)));
        }
        let stats = cache.stats();
        assert_eq!((stats.files_parsed, stats.files_shared, stats.files), (200, 400, 200), "each parsed once");
        // The same file read as something else is something else.
        assert_eq!(cache.file(&files[0], "", |_| Some((7u32, 1))).as_deref(), Some(&7));
        assert_eq!(cache.file(&files[0], "other", |_| Some((8u32, 1))).as_deref(), Some(&8));
        for file in files.iter().take(20) {
            cache.file(file, "", |_| Some(("big".to_string(), KEPT_BYTES / 8)));
            assert!(cache.stats().file_bytes <= KEPT_BYTES);
        }
        assert_eq!(
            cache.file(&files[19], "", |_| Some((String::new(), 1))).unwrap().as_str(),
            "big",
            "the newest stays"
        );
        // One over the whole budget is served, and is all that is kept.
        assert_eq!(cache.file(&files[3], "", |_| Some((1.5f64, KEPT_BYTES * 2))).as_deref(), Some(&1.5));
        assert_eq!(cache.stats().files, 1);

        cache.view(dir.path(), "view", "", |_| Some(1));
        small(&files[5]);
        std::fs::remove_file(&files[3]).unwrap();
        cache.sweep(Instant::now() + SWEEP);
        assert_eq!((cache.stats().files, cache.stats().views), (1, 1), "the value of a file gone went");
        cache.sweep(Instant::now() + IDLE + SWEEP);
        assert_eq!((cache.stats().files, cache.stats().views, cache.stats().file_bytes), (0, 0, 0), "and the idle");
        std::fs::remove_file(&files[5]).unwrap();
        assert!(small(&files[5]).is_none());
    }

    /// Lines appended one at a time do not leave a chunk each, every record stays in its order,
    /// and a chunk a reader holds is not touched.
    #[test]
    fn appends_join_the_chunk_before_them() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ReadCache::new();
        let file = dir.path().join("2026-11-25.jsonl");
        let mut handle = std::fs::File::create(&file).unwrap();
        let mut held = Vec::new();
        for i in 0..1500 {
            let record =
                json!({ "payload": { "id": format!("p-{i}") }, "source": "pulse", "ts": second(i) }).to_string();
            writeln!(handle, "{record}").unwrap();
            let chunks = cache.audit_records(dir.path(), 1).unwrap();
            if i == 10 {
                held = chunks;
            }
        }
        assert_eq!(held.iter().map(|chunk| chunk.len()).sum::<usize>(), 11, "what a reader held is as it was");
        drop(held);
        let chunks = cache.audit_records(dir.path(), 1).unwrap();
        assert!(chunks.len() <= 4, "{} chunks", chunks.len());
        let ids: Vec<String> =
            chunks.iter().flat_map(|chunk| chunk.iter()).map(|r| r["payload"]["id"].as_str().unwrap().into()).collect();
        assert_eq!(ids, (0..1500).map(|i| format!("p-{i}")).collect::<Vec<_>>());
    }

    /// What is kept of the audit files weighs what its lines weighed, the least recently used
    /// file goes once they weigh more than the budget (the one read last stays, whatever it
    /// weighs), and every reader gives after an eviction what it gave before, and what a cache
    /// that never evicted gives: a file let go is read again whole, under a new generation, so a
    /// kept scan starts again rather than mistake it for what it took in.
    #[test]
    fn the_audit_files_kept_stay_within_their_budget_and_read_the_same_after_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let days = ["2026-11-23", "2026-11-24", "2026-11-25"];
        let mut weights = Vec::new();
        for day in days {
            let lines = Lines { day };
            let text: String = (0..20).map(|n| lines.work(n * 10, &format!("{day}-w{n}"))).collect();
            std::fs::write(dir.path().join(format!("{day}.jsonl")), &text).unwrap();
            weights.push(text.len() as u64);
        }
        let last = Lines { day: days[2] };
        let (now, since) = (last.ms(600), last.ms(0) - 3 * 86_400_000);
        let everything = |cache: &ReadCache| {
            let records: Vec<Value> =
                cache.audit_records(dir.path(), 3).unwrap().iter().flat_map(|c| c.iter().cloned()).collect();
            let calls = cache.logged_calls(dir.path(), 3).unwrap().iter().map(|c| c.len()).sum::<usize>();
            let alerts: Vec<String> =
                cache.alerts(dir.path(), now, since).unwrap().iter().map(|a| a.key.clone()).collect();
            (records, calls, alerts, told(&cache.audit_scan(dir.path(), now, since).unwrap()))
        };
        let unbounded = ReadCache::new();
        let expected = everything(&unbounded);
        let whole = unbounded.stats();
        assert_eq!(whole.audit_files, 3);
        assert!(whole.audit_bytes > 0 && whole.audit_bytes <= weights.iter().sum::<u64>(), "{whole:?}");

        // Room for about two files: the least recently used goes, the one read last stays.
        let cache = ReadCache::new();
        cache.audit_budget.store(weights[1] + weights[2] + 1, Ordering::Relaxed);
        assert_eq!(everything(&cache), expected, "the same before any eviction");
        let stats = cache.stats();
        assert!(stats.audit_bytes <= weights[1] + weights[2] + 1, "within the budget: {stats:?}");
        assert!(stats.audit_files < 3, "one was let go: {stats:?}");
        for _ in 0..2 {
            assert_eq!(everything(&cache), expected, "the same after it was read again");
            assert!(cache.stats().audit_bytes <= weights[1] + weights[2] + 1);
        }
        // An append to the newest file is weighed as it is taken in, and the budget still holds.
        let before = unbounded.stats().audit_bytes;
        let appended = last.work(300, "late");
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(format!("{}.jsonl", days[2])))
            .unwrap()
            .write_all(appended.as_bytes())
            .unwrap();
        unbounded.audit_records(dir.path(), 3).unwrap();
        assert_eq!(unbounded.stats().audit_bytes, before + appended.len() as u64, "weighed by what was appended");
        assert_eq!(everything(&cache), everything(&ReadCache::new()), "and every reader takes it in");
        assert!(cache.stats().audit_bytes <= weights[1] + weights[2] + 1, "{:?}", cache.stats());

        // One look over many days stays within the budget as each file comes in, not only once
        // it is over: with room for the largest file alone, what is kept never weighed more.
        let one_at_a_time = ReadCache::new();
        // As the files are now: the newest has grown since `weights` was taken.
        let size = |day: &str| std::fs::metadata(dir.path().join(format!("{day}.jsonl"))).unwrap().len();
        let largest = days.iter().map(|day| size(day)).max().unwrap();
        one_at_a_time.audit_budget.store(largest, Ordering::Relaxed);
        let mut seen = Vec::new();
        one_at_a_time.kept_audit(dir.path(), 3, |path, _| seen.push(path.to_path_buf())).unwrap();
        assert_eq!(seen.len(), 3, "every day was read in the one look");
        let peak = one_at_a_time.audit_peak.load(Ordering::Relaxed);
        assert!(peak > 0 && peak <= largest, "never more than the budget: {peak} > {largest}");
        assert_eq!(one_at_a_time.stats().audit_files, 1, "{:?}", one_at_a_time.stats());
        assert_eq!(everything(&one_at_a_time), everything(&ReadCache::new()), "and reads the same");

        // A budget smaller than one file keeps only the file read last, whatever it weighs.
        let tiny = ReadCache::new();
        tiny.audit_budget.store(1, Ordering::Relaxed);
        let read = everything(&tiny);
        assert_eq!(read.0.len(), everything(&ReadCache::new()).0.len());
        assert_eq!(tiny.stats().audit_files, 1, "{:?}", tiny.stats());

        // A file replaced by a shorter one weighs only what it holds now.
        let cache = ReadCache::new();
        cache.audit_records(dir.path(), 3).unwrap();
        let one = last.work(0, "only");
        std::fs::write(dir.path().join(format!("{}.jsonl", days[2])), &one).unwrap();
        cache.audit_records(dir.path(), 3).unwrap();
        assert_eq!(cache.stats().audit_bytes, weights[0] + weights[1] + one.len() as u64);
    }

    /// A reader's snapshot of the journals' keys holds still while lines are appended beside it,
    /// on other threads too, and a new snapshot shares the old one's full chunks of lines rather
    /// than copying them; one of a replaced file is another generation.
    #[test]
    fn catalog_snapshots_hold_still_and_share_their_lines_while_appends_go_on() {
        let home = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths { home: home.path().to_path_buf() };
        std::fs::create_dir_all(paths.stores()).unwrap();
        let line = |n: usize| {
            format!(
                "{}\n",
                json!({ "id": format!("a-{n}"), "at": format!("2026-11-25T10:{:02}:{:02}+00:00", (n / 60) % 60, n % 60),
                    "state": "created", "kind": "userSignal", "topic": format!("topic {n}") })
            )
        };
        let append = |from: usize, to: usize| {
            let text: String = (from..to).map(line).collect();
            crate::jsonl::append_all(
                &paths.activations_index(),
                &text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect::<Vec<_>>(),
            )
            .unwrap();
        };
        append(0, 1200);
        let first = super::super::catalog::activations(&paths).unwrap();
        assert_eq!(first.lines.len(), 1200);
        // Four writers append while four readers take snapshots: each snapshot is whole (every
        // line it holds is where its keys say) and none is ever shorter than one taken before.
        std::thread::scope(|scope| {
            for n in 0..4 {
                let append = &append;
                scope.spawn(move || {
                    for part in 0..10 {
                        let from = 1200 + n * 100 + part * 10;
                        append(from, from + 10);
                    }
                });
            }
            for _ in 0..4 {
                let paths = &paths;
                scope.spawn(move || {
                    let mut seen = 0;
                    for _ in 0..50 {
                        let snapshot = super::super::catalog::activations(paths).unwrap();
                        assert!(snapshot.lines.len() >= seen);
                        seen = snapshot.lines.len();
                        for pos in (0..seen).step_by(97) {
                            assert!(snapshot.ids[&snapshot.lines[pos].id].contains(&pos));
                        }
                    }
                });
            }
        });
        let second = super::super::catalog::activations(&paths).unwrap();
        assert_eq!((first.lines.len(), second.lines.len()), (1200, 1600), "the first snapshot held still");
        assert_eq!(first.lines[1199].id, "a-1199");
        assert_eq!(second.ids.len(), 1600, "every line of every writer, once");
        assert!((0..1600).all(|n| second.ids[&format!("a-{n}")].len() == 1));
        assert_eq!(second.lines.from(1590).map(|l| l.id.as_str()).collect::<Vec<_>>().len(), 10);
        assert!(Arc::ptr_eq(&first.generation, &second.generation), "one file, one generation");
        assert!(
            Arc::ptr_eq(&first.lines.chunks()[0], &second.lines.chunks()[0]),
            "a full chunk of lines is shared, not copied"
        );
        assert_eq!(second.ids["a-42"], vec![42]);
        // A file replaced is read again whole, as another generation.
        std::fs::remove_file(paths.activations_index()).unwrap();
        append(0, 3);
        let third = super::super::catalog::activations(&paths).unwrap();
        assert_eq!(third.lines.len(), 3);
        assert!(!Arc::ptr_eq(&first.generation, &third.generation));
    }
}
