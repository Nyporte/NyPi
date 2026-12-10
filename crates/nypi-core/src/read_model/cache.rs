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
//! - The alerts among an audit file's records are taken out as its lines are read and kept beside
//!   them, so the inbox, which asks at every look, reads only what was appended and looks through
//!   no record twice (D147).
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
//! least recently used going first. Builds and parses run outside the locks, except the audit
//! records', which a second reader waits for rather than parse the same lines again.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use super::audit::{self, AlertNote, AuditScan, LoggedCall};

/// A mark every this many lines of an audit file.
const MARK_EVERY: usize = 256;
/// A file no reader asked for in this long is let go.
const IDLE: Duration = Duration::from_secs(2 * 3600);
/// Audit files kept at most, of each kind (records, marks, model calls): a quarter of a year.
const MOST_FILES: usize = 96;
/// Views kept at most, across every kind and home.
const MOST_VIEWS: usize = 64;
/// What the values read from whole files may weigh together, as their readers said.
const KEPT_BYTES: u64 = 48 * 1024 * 1024;
/// What a kept value weighs at least: its entry, however little it holds.
const LEAST_WEIGHT: u64 = 1024;
/// Records in a chunk before an append begins another.
const CHUNK: usize = 1024;
/// How often what is idle or gone is looked for among the files and views.
const SWEEP: Duration = Duration::from_secs(60);

/// What the read model keeps between reads. Cheap to make; share it behind an `Arc`.
#[derive(Default)]
pub struct ReadCache {
    records: Mutex<HashMap<PathBuf, KeptRecords>>,
    marks: Mutex<HashMap<PathBuf, Marks>>,
    calls: Mutex<HashMap<PathBuf, Appended<LoggedCall>>>,
    files: Mutex<KeptFiles>,
    views: Mutex<HashMap<ViewKey, ViewEntry>>,
    /// When `files` and `views` were last looked through for what is idle or gone.
    swept: Mutex<Option<Instant>>,
    counters: Counters,
}

/// What a cache has done and holds, for tests and for a look at what it costs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Bytes of audit files read for the kept records and the model calls: each append once.
    pub audit_bytes_read: u64,
    pub views_built: u64,
    pub views_shared: u64,
    /// Whole files parsed (`file`), and values of them shared instead.
    pub files_parsed: u64,
    pub files_shared: u64,
    /// Audit files whose records it holds, views, and values read from whole files, now.
    pub audit_files: usize,
    pub views: usize,
    pub files: usize,
    /// What those values weigh together.
    pub file_bytes: u64,
}

#[derive(Default)]
struct Counters {
    audit_bytes_read: AtomicU64,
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

/// One audit file read so far, as some kind of item made of its lines.
struct Appended<T> {
    /// Where the reading stopped, up to the last whole line.
    position: crate::jsonl::Position,
    /// The items, in the chunks they were read in: new lines add a chunk rather than copy what a
    /// reader still holds.
    chunks: Vec<Arc<Vec<T>>>,
    used: Instant,
}

impl<T> Appended<T> {
    fn new() -> Self {
        Appended { position: Default::default(), chunks: Vec::new(), used: Instant::now() }
    }

    /// Take in the items of the lines just appended. A log is read a few lines at a time, many
    /// times a minute: they join the chunk before them until it holds `CHUNK` (decision D135),
    /// unless a reader holds that chunk, whose items are then left where they are.
    fn take_in(&mut self, fresh: Vec<T>) {
        if fresh.is_empty() {
            return;
        }
        self.chunks.push(Arc::new(fresh));
        while let [.., before, last] = &mut self.chunks[..] {
            if before.len() + last.len() > CHUNK {
                break;
            }
            let (Some(joined), Some(tail)) = (Arc::get_mut(before), Arc::get_mut(last)) else { break };
            joined.append(tail);
            self.chunks.pop();
        }
    }
}

/// One audit file's records as far as it was read, each as a scan reads it, and the alerts among
/// them in the log's order.
struct KeptRecords {
    read: Appended<Value>,
    alerts: Vec<AlertNote>,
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
}

impl FileStamp {
    /// The file at `path` as it stands, or None while there is none.
    pub fn of(path: &Path) -> Option<FileStamp> {
        let meta = std::fs::metadata(path).ok()?;
        Some(FileStamp {
            length: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(unix)]
            file: (std::os::unix::fs::MetadataExt::dev(&meta), std::os::unix::fs::MetadataExt::ino(&meta)),
        })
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
        self.0.iter().all(|(path, was)| FileStamp::of(path) == *was)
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
        CacheStats {
            audit_bytes_read: count(&self.counters.audit_bytes_read),
            views_built: count(&self.counters.views_built),
            views_shared: count(&self.counters.views_shared),
            files_parsed: count(&self.counters.files_parsed),
            files_shared: count(&self.counters.files_shared),
            audit_files: lock(&self.records).len(),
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
    /// oldest file first. A file read before is read again only from where it was left.
    fn kept_records(&self, dir: &Path, days: usize, mut each: impl FnMut(&KeptRecords)) {
        let mut files = crate::audit_log::audit_files(dir, days);
        files.reverse();
        // Held while reading: a request that comes meanwhile waits for this read rather than
        // parsing the same lines again.
        let mut kept = lock(&self.records);
        evict(&mut kept, |file| file.read.used);
        for file in files {
            let entry =
                kept.entry(file.clone()).or_insert_with(|| KeptRecords { read: Appended::new(), alerts: Vec::new() });
            let appended = entry.read.position.advance(&file);
            if appended.as_ref().is_none_or(|appended| appended.restarted) {
                entry.read.chunks.clear();
                entry.alerts.clear();
            }
            if let Some(bytes) = appended.map(|appended| appended.lines).filter(|bytes| !bytes.is_empty()) {
                self.counters.audit_bytes_read.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                let fresh: Vec<Value> = bytes
                    .split(|byte| *byte == b'\n')
                    .filter(|line| !line.is_empty())
                    .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
                    .filter_map(audit::slim)
                    .collect();
                entry.alerts.extend(fresh.iter().filter_map(audit::alert_of));
                entry.read.take_in(fresh);
            }
            entry.read.used = Instant::now();
            each(entry);
        }
    }

    /// The audit records of the last `days` files, oldest file first, in the chunks they were read
    /// in, each kept only as far as a scan reads it (`audit::slim`).
    pub fn audit_records(&self, dir: &Path, days: usize) -> Vec<Arc<Vec<Value>>> {
        let mut out = Vec::new();
        self.kept_records(dir, days, |file| out.extend(file.read.chunks.iter().cloned()));
        out
    }

    /// The workers' model and tool calls since `since` (ms), and what the harness did around
    /// every plane's, from the kept records of the days back to it.
    pub fn audit_scan(&self, dir: &Path, now: i64, since: i64) -> AuditScan {
        let files = self.audit_records(dir, files_of_window(now, since));
        audit::scan(files.iter().flat_map(|file| file.iter()), since)
    }

    /// The alerts recorded since `since` (ms), oldest first, as the inbox shows them. They were
    /// taken out as their lines were read: a look that finds nothing appended reads nothing and
    /// looks through no record, and an alert appended since the last look is in this one.
    pub fn alerts(&self, dir: &Path, now: i64, since: i64) -> Vec<AlertNote> {
        let mut out = Vec::new();
        self.kept_records(dir, files_of_window(now, since), |file| {
            out.extend(file.alerts.iter().filter(|alert| alert.at >= since).cloned());
        });
        out
    }

    /// Every model call the audit files of the last `days` hold, oldest file first, read once for
    /// each append: the week's cost and every plane's spending are counted from these.
    pub fn logged_calls(&self, dir: &Path, days: usize) -> Vec<Arc<Vec<LoggedCall>>> {
        let mut files = crate::audit_log::audit_files(dir, days);
        files.reverse();
        let mut out = Vec::new();
        for file in files {
            let position = {
                let mut kept = lock(&self.calls);
                evict(&mut kept, |file| file.used);
                let entry = kept.entry(file.clone()).or_insert_with(Appended::new);
                entry.used = Instant::now();
                entry.position.clone()
            };
            // Read outside the lock: a past day's file is tens of megabytes, and the board's
            // snapshot should not wait for it behind another reader.
            let mut moved = position.clone();
            let fresh = moved.advance(&file).map(|appended| {
                let calls: Vec<LoggedCall> =
                    String::from_utf8_lossy(&appended.lines).lines().filter_map(audit::logged_call).collect();
                (appended.restarted, appended.lines.len() as u64, calls)
            });
            let mut kept = lock(&self.calls);
            let entry = kept.entry(file.clone()).or_insert_with(Appended::new);
            // Another reader took the same lines in meanwhile: theirs stand.
            if entry.position == position {
                entry.position = moved;
                match fresh {
                    None => entry.chunks.clear(),
                    Some((restarted, read, calls)) => {
                        if restarted {
                            entry.chunks.clear();
                        }
                        self.counters.audit_bytes_read.fetch_add(read, Ordering::Relaxed);
                        entry.take_in(calls);
                    }
                }
            }
            out.extend(entry.chunks.iter().cloned());
        }
        out
    }

    /// Where a window of `file` from `from` may begin, its marks brought up to date by scanning
    /// only what was appended.
    pub fn window_start(&self, file: &Path, from: &str) -> u64 {
        let mut all = lock(&self.marks);
        evict(&mut all, |marks| marks.used);
        let kept = all.entry(file.to_path_buf()).or_insert_with(Marks::new);
        match kept.position.advance(file) {
            None => *kept = Marks::new(),
            Some(appended) => {
                if appended.restarted {
                    let position = std::mem::take(&mut kept.position);
                    *kept = Marks::new();
                    kept.position = position;
                }
                kept.scan(&appended.lines);
            }
        }
        kept.used = Instant::now();
        kept.start(from)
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
    ) -> Vec<T> {
        let mut files = crate::audit_log::audit_files(dir, days);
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
            let start = self.window_start(&file, from);
            let Ok(mut handle) = std::fs::File::open(&file) else { continue };
            if handle.seek(SeekFrom::Start(start)).is_err() {
                continue;
            }
            let mut bytes = Vec::new();
            if handle.read_to_end(&mut bytes).is_err() {
                continue;
            }
            for line in String::from_utf8_lossy(&bytes).lines() {
                if audit::raw_ts(line).is_some_and(|ts| ts >= from)
                    && let Some(record) = keep(line)
                {
                    kept.push(record);
                }
            }
        }
        kept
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
        let now = Instant::now();
        self.sweep(now);
        let key: FileKey = (path.to_path_buf(), TypeId::of::<V>(), name.to_string());
        // Stamped before it is read: one that changes meanwhile shows changed at the next look.
        let Some(stamp) = FileStamp::of(path) else {
            lock(&self.files).remove(&key);
            return None;
        };
        if let Some(kept) = lock(&self.files).entries.get_mut(&key)
            && kept.stamp == stamp
            && let Ok(value) = kept.value.clone().downcast::<V>()
        {
            kept.used = now;
            self.counters.files_shared.fetch_add(1, Ordering::Relaxed);
            return Some(value);
        }
        self.counters.files_parsed.fetch_add(1, Ordering::Relaxed);
        let (value, weight) = parse(path)?;
        let value = Arc::new(value);
        let kept = KeptFile { stamp, value: value.clone(), weight: weight.max(LEAST_WEIGHT), used: now };
        lock(&self.files).keep(key, kept);
        Some(value)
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
                return Some(value.clone());
            }
        }
        let mut inputs = Inputs::default();
        let value = build(&mut inputs)?;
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
        Some(value)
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
        let kept = cache.load_window(dir.path(), 3, "2026-11-25T09:30:00+00:00", |line| {
            (audit::raw_is_pulse(line) || audit::raw_cause(line) == Some("p-1")).then(|| audit::parse(line)).flatten()
        });
        let times: Vec<&str> = kept.iter().filter_map(|r| r["ts"].as_str()).collect();
        assert_eq!(times, ["2026-11-25T10:00:00+00:00", "2026-11-25T10:00:01+00:00"]);
        assert_eq!(cache.load_window(dir.path(), 3, "", audit::parse).len(), 5, "an empty start reads every line");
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
        let kept = cache.load_window(dir.path(), 2, &second(900), audit::parse);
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
            cache.window_start(&file, &second(0));
        }
        let kept = cache.load_window(dir.path(), 2, &second(950), audit::parse);
        let numbers: Vec<u64> = kept.iter().filter_map(|r| r["payload"]["n"].as_u64()).collect();
        assert_eq!(numbers.first(), Some(&100), "the early line of a late time is in the window");
        assert_eq!(numbers.len(), 51);
        {
            let all = lock(&cache.marks);
            let marks = &all.get(&file).unwrap().marks;
            assert_eq!(marks.len(), 3);
            assert!(marks.windows(2).all(|pair| pair[0].0 <= pair[1].0), "the marks are in order: {marks:?}");
        }
        assert!(cache.window_start(&file, &second(995)) > 0);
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
        let first = cache.audit_records(dir.path(), 2);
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
            cache.audit_records(dir.path(), 2).iter().flat_map(|chunk| chunk.iter().cloned()).collect();
        assert_eq!(second.len(), 2, "the finished line is read once");
        assert_eq!(second[1]["payload"]["id"], "p-1");
        assert!(second[1]["payload"]["payload"]["text"].is_null(), "a pulse's text is not kept");
        let appended = cache.stats().audit_bytes_read - read;
        assert!(appended > 0 && appended < 200, "only the appended line was read again: {appended} bytes");
        cache.audit_records(dir.path(), 2);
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
        assert!(cache.alerts(dir.path(), now, day).is_empty(), "no log yet");

        std::fs::write(&file, format!("{}{}", timed(0, &at(0)), alert(1, 1, "The disk is nearly full"))).unwrap();
        let first = cache.alerts(dir.path(), now, day);
        assert_eq!(shown(&first), [note("s1:1", "The disk is nearly full")]);
        assert_eq!((first[0].at, first[0].level.as_str(), first[0].since.as_str()), (ms(1), "warning", at(1).as_str()));

        let read = cache.stats().audit_bytes_read;
        for _ in 0..3 {
            assert_eq!(cache.alerts(dir.path(), now, day), first, "nothing appended, no alert lost");
        }
        assert_eq!(cache.stats().audit_bytes_read, read, "nothing appended, nothing read");

        let mut handle = std::fs::OpenOptions::new().append(true).open(&file).unwrap();
        let appended = pulse(2, 2, "A task stalled");
        handle.write_all(appended.as_bytes()).unwrap();
        let second = cache.alerts(dir.path(), now, day);
        assert_eq!(shown(&second), [note("s1:1", "The disk is nearly full"), note("s1:2", "A task stalled")]);
        assert_eq!(second[1].level, "error");
        assert_eq!(cache.stats().audit_bytes_read - read, appended.len() as u64, "only the appended line was read");
        // The scans share the records the alerts were taken from: they read no byte again.
        assert_eq!(cache.audit_scan(dir.path(), now, day).alert_errors, 0, "a pulse is not an `alert` record");
        assert_eq!(cache.stats().audit_bytes_read - read, appended.len() as u64);

        assert_eq!(shown(&cache.alerts(dir.path(), now, ms(2))), [note("s1:2", "A task stalled")], "the window's own");
        assert!(cache.alerts(dir.path(), now, ms(3)).is_empty());

        // The next day's file is found as it appears, and the alerts come oldest first.
        let next = dir.path().join("2026-11-26.jsonl");
        std::fs::write(&next, alert(1, 20, "The relay is unreachable").replace("\"s1\"", "\"s2\"")).unwrap();
        assert_eq!(shown(&cache.alerts(dir.path(), now, day)).last(), Some(&note("s2:1", "The relay is unreachable")));
        assert_eq!(cache.alerts(dir.path(), now, day).len(), 3);

        let draft = dir.path().join("draft");
        std::fs::write(&draft, alert(7, 5, "Another log altogether")).unwrap();
        std::fs::rename(&draft, &file).unwrap();
        assert_eq!(
            shown(&cache.alerts(dir.path(), now, day)),
            [note("s1:7", "Another log altogether"), note("s2:1", "The relay is unreachable")]
        );
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_file(&next).unwrap();
        assert!(cache.alerts(dir.path(), now, day).is_empty(), "a log that is gone has no alerts");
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
        let chunk = one.audit_records(dir.path(), 1).remove(0);
        let held = Arc::downgrade(&chunk);
        drop(chunk);
        let two = ReadCache::new();
        assert_eq!(two.stats().audit_files, 0, "another cache holds nothing of the first's");
        two.audit_records(dir.path(), 1);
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
        assert!(cache.window_start(&file, &second(260)) > 0, "marked");
        let new: String = (0..900).map(|i| timed(i, &second(i))).collect();
        assert!(new.len() > old.len());
        let draft = dir.path().join("draft");
        std::fs::write(&draft, &new).unwrap();
        std::fs::rename(&draft, &file).unwrap();
        let kept = cache.load_window(dir.path(), 2, &second(260), audit::parse);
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
            let chunks = cache.audit_records(dir.path(), 1);
            if i == 10 {
                held = chunks;
            }
        }
        assert_eq!(held.iter().map(|chunk| chunk.len()).sum::<usize>(), 11, "what a reader held is as it was");
        drop(held);
        let chunks = cache.audit_records(dir.path(), 1);
        assert!(chunks.len() <= 4, "{} chunks", chunks.len());
        let ids: Vec<String> =
            chunks.iter().flat_map(|chunk| chunk.iter()).map(|r| r["payload"]["id"].as_str().unwrap().into()).collect();
        assert_eq!(ids, (0..1500).map(|i| format!("p-{i}")).collect::<Vec<_>>());
    }
}
