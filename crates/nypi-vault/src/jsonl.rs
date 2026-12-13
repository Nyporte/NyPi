//! Append-only JSONL logs (ledger, schedules, memory, portrait, outbox, chat's turns, the
//! Principal's activations and decisions, the review passes, assets): one event per line, synced
//! before returning, and a fresh line when a crash left the last one partial, so one torn write
//! never swallows the next event. The audit log, written many times a second and read to explain
//! what happened, never to take work up again, is appended the same way without the sync
//! (`append_unsynced`, decision D150).
//!
//! Writes to one log are serialized within the process by a lock per file (`write_lock`), held
//! by whoever appends, whatever store instance they came through (decision D126): a store is made
//! anew where it is used, so a lock of its own excluded nothing. A change that depends on what the
//! log holds (the next sequence number, an upsert that must see the record it changes) reads and
//! appends under that lock (`Folded::append_with`). The locks go with their last holder (D124).
//!
//! Across processes (the hub, a terminal, a command) an append also holds an exclusive advisory
//! lock on the log file itself (`flock`, through `std::fs::File::lock`), taken on the very inode
//! the path names when the lock is granted: a file replaced between the open and the lock is let
//! go and the path opened again. Under that lock a failed write or sync is undone by cutting the
//! file back to its length before, which can then never cut off a line another process committed
//! meanwhile. The order is always `WRITE_LOCKS`, then the file's lock, then a fold's lock, so no
//! two writers wait on each other in a circle. A disconnected link at the log or along its path is
//! an error for every writer, never a new empty log (decision D198).
//!
//! A log's meaning is the fold of its events, and the hub asks for that many times a minute
//! (decision D67, part 6). `Folded` keeps the fold in memory and, on each read, takes in only
//! what was appended to the file since the last one. It follows the file, not this process's
//! own writes, so it stays right when another process appends too (a terminal with a session of
//! its own), and it starts over when the file is not the one it was reading
//! (`Position`, which the read model's caches use too). How a line folds is the
//! state type's own (`LogFold`), so two handles on one log can never fold it two ways.
//!
//! A fold outlives the handles on it, since stores are made anew where they are used and the
//! next one should not read the log from the start again; but a process keeps no fold for good
//! (decision D124). One nobody holds is let go when its log's folder is gone (a home that was
//! removed, a test's temporary one), and beyond `IDLE_FOLDS` of them the least recently used go.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::shared::SharedByKey;

/// A state a log folds to: each line appended is taken in, with its place in the log. Unreadable
/// lines (a crash mid-write) are skipped by the state, never an error.
pub trait LogFold: Default + Send + 'static {
    fn apply(&mut self, line: &str, order: u64);
}

/// Every line of a log that reads as a `T`, oldest first, as a snapshot its readers share: the
/// list is copied only when a line arrives while someone still holds the last snapshot. For the
/// logs whose meaning is their lines (chat's turns, the Principal's decisions and activations,
/// the review passes), read many times a minute by the board and the planes.
pub struct Records<T>(Arc<Vec<T>>);

impl<T> Default for Records<T> {
    fn default() -> Self {
        Records(Arc::new(Vec::new()))
    }
}

impl<T: serde::de::DeserializeOwned + Clone + Send + Sync + 'static> LogFold for Records<T> {
    fn apply(&mut self, line: &str, _: u64) {
        if let Ok(record) = serde_json::from_str(line) {
            Arc::make_mut(&mut self.0).push(record);
        }
    }
}

impl<T> Records<T> {
    pub fn snapshot(&self) -> Arc<Vec<T>> {
        self.0.clone()
    }

    pub fn as_slice(&self) -> &[T] {
        &self.0
    }
}

/// The records of the log at `path` as they stand now: only what was appended since the last
/// read of this process is parsed.
pub fn records<T: serde::de::DeserializeOwned + Clone + Send + Sync + 'static>(path: &Path) -> io::Result<Arc<Vec<T>>> {
    Folded::<Records<T>>::shared(path).read(Records::snapshot)
}

/// The same file named another way (a symlinked folder, `..`, a relative path) is one key: the
/// home's one canonical form (`home::real_path`), which keeps a not-yet-created tail as spelled
/// on top of the deepest existing folder, so a path is the same key before and after its folder
/// is first created.
pub fn canonical(path: &Path) -> PathBuf {
    crate::home::real_path(path)
}

/// The write locks of the files this process writes, while anyone holds one.
static WRITE_LOCKS: SharedByKey<PathBuf, Mutex<()>> = SharedByKey::new();

/// The lock every writer of `path` in this process takes: the same for every store instance and
/// every spelling of the path. Hold it with `hold`.
pub fn write_lock(path: &Path) -> Arc<Mutex<()>> {
    WRITE_LOCKS.get_or_insert_with(canonical(path), || Mutex::new(()))
}

/// Take a write lock; a writer that panicked left the file whole or with a torn last line, which
/// the next append closes.
pub fn hold(lock: &Mutex<()>) -> MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn append(path: &Path, event: &impl serde::Serialize) -> std::io::Result<()> {
    append_all(path, std::slice::from_ref(event))
}

/// Several events as one write and one sync: a sync on this Mac costs milliseconds, and events
/// written together (a task's start, a turn's recalls) need not pay it for each line.
pub fn append_all<T: serde::Serialize>(path: &Path, events: &[T]) -> std::io::Result<()> {
    let lock = write_lock(path);
    let _held = hold(&lock);
    append_unlocked(path, events, true)
}

/// One event appended and left to the kernel to write out (decision D150): for the audit log,
/// where a sync for every line would cost more than the line is worth. All else is `append`'s:
/// the file's write lock, a log that is the user's alone, the whole line in one write, and a
/// fresh line after a torn one. A process that dies loses nothing of it; a power cut may lose
/// the last lines, so nothing that work is taken up from is written this way.
pub fn append_unsynced(path: &Path, event: &impl serde::Serialize) -> std::io::Result<()> {
    let lock = write_lock(path);
    let _held = hold(&lock);
    append_unlocked(path, std::slice::from_ref(event), false)
}

/// `append_all` for a caller that holds the file's write lock; `synced` waits for the disk. It
/// takes the file's cross-process lock itself (the second lock of the order).
fn append_unlocked<T: serde::Serialize>(path: &Path, events: &[T], synced: bool) -> std::io::Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let lines = encode(events)?;
    let Some(mut log) = LogHold::take(path, true)? else {
        // `take` creates a missing log; None here means it was gone again on every try.
        return Err(io::Error::new(io::ErrorKind::NotFound, "the log vanished while it was being opened"));
    };
    log.append(path, lines, synced)
}

/// Every event as its JSON line, before any file is touched: an event that does not serialize
/// writes nothing.
fn encode<T: serde::Serialize>(events: &[T]) -> io::Result<Vec<u8>> {
    let mut lines = Vec::new();
    for event in events {
        serde_json::to_writer(&mut lines, event).map_err(std::io::Error::other)?;
        lines.push(b'\n');
    }
    Ok(lines)
}

/// How often a log replaced or removed between its open and its lock is opened again before the
/// append gives up: each retry means another writer changed the path in that instant.
const LOCK_TRIES: usize = 64;

/// One log held for appending across processes: the open file, under an exclusive advisory
/// lock, known to still be the file its path names. The lock goes when this is dropped.
struct LogHold {
    file: std::fs::File,
    /// This hold created the file (it was genuinely missing), so a writer that ends up appending
    /// nothing may take it away again.
    created: bool,
}

impl LogHold {
    /// Open the log at `path` for appending and lock it. A missing log is created (0600, its
    /// folders 0700) only when `create` and only beneath a reachable folder (D198): a broken link
    /// at the log or at any folder above it is an error, and nothing is made at its target. None
    /// when the log is missing and `create` is false.
    fn take(path: &Path, create: bool) -> io::Result<Option<LogHold>> {
        for _ in 0..LOCK_TRIES {
            let (file, created) = match open_existing(path)? {
                Some(file) => (file, false),
                None if !create => return Ok(None),
                None => match create_new(path)? {
                    Some(file) => (file, true),
                    // Another writer made it first: open theirs.
                    None => continue,
                },
            };
            #[cfg(test)]
            tests::after_open(path);
            // Blocks while another process (or another open file of this one) appends.
            file.lock()?;
            let hold = LogHold { file, created };
            // The lock is on the inode opened. A writer that renamed a new file over the path or
            // removed it before the lock was granted left this one orphaned: appending to it would
            // lose the lines, and cutting it back would guard nothing. Drop it and look again.
            let ours = hold.file.metadata()?;
            match std::fs::metadata(path) {
                Ok(live) if (live.dev(), live.ino()) == (ours.dev(), ours.ino()) => return Ok(Some(hold)),
                Ok(_) => continue,
                Err(error) if crate::home::missing_entry(path, &error) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other("the log was replaced on every attempt to lock it"))
    }

    /// Append `lines` after whatever the file holds now, closing a torn last line first. Called
    /// with the file's lock held, so its length cannot change between the look and the write.
    fn append(&mut self, path: &Path, mut lines: Vec<u8>, synced: bool) -> io::Result<()> {
        let length = self.file.metadata()?.len();
        if length > 0 {
            let mut last = [0u8; 1];
            self.file.seek(SeekFrom::Start(length - 1))?;
            self.file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                lines.insert(0, b'\n');
            }
        }
        let first = length == 0;
        commit(&mut self.file, &lines, length, synced, || match path.parent() {
            // The first committed entry also needs a durable directory entry.
            Some(dir) if first && !dir.as_os_str().is_empty() => std::fs::File::open(dir)?.sync_all(),
            _ => Ok(()),
        })?;
        #[cfg(test)]
        tests::committed();
        Ok(())
    }

    /// A log this hold created and nobody appended to goes again, so a decision to append
    /// nothing leaves the path as it found it. Still under the lock: a writer waiting on this
    /// inode finds the path gone when it gets the lock, and creates the log anew.
    fn discard_if_created(self, path: &Path) {
        if self.created && self.file.metadata().is_ok_and(|meta| meta.len() == 0) {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for LogHold {
    fn drop(&mut self) {
        // Unlocked explicitly rather than by closing: a child forked meanwhile by another thread
        // holds a copy of the descriptor until it execs, and closing ours alone would leave the
        // lock held by that copy.
        let _ = self.file.unlock();
    }
}

/// The log at `path`, opened to read its last byte and to append; None when it is genuinely
/// missing beneath a reachable folder (`home::missing_entry`).
fn open_existing(path: &Path) -> io::Result<Option<std::fs::File>> {
    match OpenOptions::new().read(true).append(true).open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if crate::home::missing_entry(path, &error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Make the log at `path`, which was found missing; None when another writer made it first.
/// `create_new` never follows a link at `path`, so a link that broke since the look is refused
/// here too, rather than writing through it.
fn create_new(path: &Path) -> io::Result<Option<std::fs::File>> {
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        // A broken link among the folders fails here (it exists, and is no folder).
        crate::home::create_private_dir_all(dir)?;
    }
    // A new log is the user's alone: it holds what they said and what was done for them.
    match OpenOptions::new().read(true).append(true).create_new(true).mode(0o600).open(path) {
        Ok(file) => Ok(Some(file)),
        // Made meanwhile by another writer, or a link that broke since the look, which
        // `open_existing` refuses on the next try.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(error) => Err(error),
    }
}

/// What an append does to the file it holds: a trait so a test can make a write, a sync, or the
/// rollback itself fail.
trait Sink {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn sync(&mut self) -> io::Result<()>;
    fn cut_to(&mut self, length: u64) -> io::Result<()>;
}

impl Sink for std::fs::File {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.write_all(bytes)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.sync_data()
    }

    fn cut_to(&mut self, length: u64) -> io::Result<()> {
        self.set_len(length)
    }
}

/// Write `lines` after the `length` bytes the file had, synced when `synced` (then `sync_dir`
/// too). On failure the file is cut back to `length`, which is safe only because the caller holds
/// the file's cross-process lock: nothing another writer committed can lie after `length`. A
/// rollback that fails too leaves at worst a torn tail, which the next append closes with a fresh
/// line; the error given back is always the one that made the append fail.
fn commit(
    sink: &mut impl Sink,
    lines: &[u8],
    length: u64,
    synced: bool,
    sync_dir: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let written = sink.put(lines).and_then(|()| if synced { sink.sync().and_then(|()| sync_dir()) } else { Ok(()) });
    let Err(error) = written else { return Ok(()) };
    // A failed sync can still leave a whole line visible to a retry in this process.
    let _rolled_back = sink.cut_to(length).and_then(|()| if synced { sink.sync() } else { Ok(()) });
    Err(error)
}

/// How much of the end of what was read is remembered, to tell an append from another file.
const FINGERPRINT: usize = 64;

/// Where a reader of an append-only file stopped: the bytes taken in (always the end of a whole
/// line), the file's inode, and the last bytes taken in. A file that is not the one read
/// (replaced by a restored copy, even a longer one, or truncated) is told apart from one that
/// was appended to, and the reader starts over.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Position {
    offset: u64,
    file: Option<(u64, u64)>,
    tail: Vec<u8>,
}

/// How the path relates to the last successful read. An I/O error is returned separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    /// There is no file at the initial position.
    Missing,
    /// The file previously followed is gone.
    Removed,
    /// The same file, or the first time it was opened.
    Present,
    /// A different inode or a changed prefix invalidated the previous fold.
    Replaced,
}

/// What was appended since a position, including the state of its trailing line.
#[derive(Debug)]
pub struct Appended {
    pub change: FileChange,
    /// Whole lines, each ending in a newline; a line still being written waits for the next look.
    pub lines: Vec<u8>,
    /// More bytes follow the last newline and remain unconsumed.
    pub partial_tail: bool,
}

impl Position {
    /// Bytes taken in.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Whether `file` still begins with what was taken in: the same file, at least as long, and
    /// ending, where the reading stopped, in the same bytes.
    fn continues(&self, file: &mut std::fs::File, identity: (u64, u64), length: u64) -> io::Result<bool> {
        if self.offset == 0 {
            return Ok(self.file.is_none_or(|file| file == identity));
        }
        if Some(identity) != self.file || length < self.offset {
            return Ok(false);
        }
        let mut seen = vec![0u8; self.tail.len()];
        let from = self.offset - self.tail.len() as u64;
        file.seek(SeekFrom::Start(from))?;
        file.read_exact(&mut seen)?;
        Ok(seen == self.tail)
    }

    /// Read what was appended to `path` since, and move past its whole lines. When no
    /// file has been written yet, or the previously read one was removed, return that state.
    pub fn advance(&mut self, path: &Path) -> io::Result<Appended> {
        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if crate::home::missing_entry(path, &error) => {
                let change = if self.file.is_none() { FileChange::Missing } else { FileChange::Removed };
                *self = Self::default();
                return Ok(Appended { change, lines: Vec::new(), partial_tail: false });
            }
            Err(error) => return Err(error),
        };
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "expected a regular JSONL file"));
        }
        let length = meta.len();
        let identity = (meta.dev(), meta.ino());
        let restarted = !self.continues(&mut file, identity, length)?;
        let offset = if restarted { 0 } else { self.offset };
        let mut lines = Vec::new();
        if length > offset {
            file.seek(SeekFrom::Start(offset))?;
            file.take(length - offset).read_to_end(&mut lines)?;
            if lines.len() as u64 != length - offset {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "log changed during read"));
            }
        }
        // Commit the cursor only after all reads succeeded, even for a replacement file.
        let complete = lines.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
        let partial_tail = complete != lines.len();
        lines.truncate(complete);
        if restarted {
            self.tail.clear();
        }
        self.file = Some(identity);
        self.offset = offset + complete as u64;
        self.tail.extend_from_slice(&lines[complete.saturating_sub(FINGERPRINT)..]);
        self.tail.drain(..self.tail.len().saturating_sub(FINGERPRINT));
        let change = if restarted { FileChange::Replaced } else { FileChange::Present };
        Ok(Appended { change, lines, partial_tail })
    }
}

/// A log folded into a state `S`, kept in step with its file.
struct Fold<S> {
    state: S,
    position: Position,
    /// Lines taken in, the order an event has in the log.
    lines: u64,
}

impl<S: LogFold> Fold<S> {
    fn new() -> Self {
        Fold { state: S::default(), position: Position::default(), lines: 0 }
    }

    fn refresh(&mut self, path: &Path) -> io::Result<()> {
        let appended = self.position.advance(path)?;
        if matches!(appended.change, FileChange::Removed | FileChange::Replaced) {
            let position = std::mem::take(&mut self.position);
            *self = Fold::new();
            self.position = position;
        }
        // Lines are cut at newlines before decoding, so bytes torn inside a character spoil
        // only their own line.
        for line in appended.lines.split(|byte| *byte == b'\n').filter(|line| !line.is_empty()) {
            self.state.apply(&String::from_utf8_lossy(line), self.lines);
            self.lines += 1;
        }
        Ok(())
    }
}

/// Folds nobody holds that a process keeps for the next reader of their logs, at most.
const IDLE_FOLDS: usize = 64;

/// Every fold of this process, by the state it folds to and the file it follows, with when it
/// was last asked for.
#[derive(Default)]
struct Folds {
    entries: HashMap<(TypeId, PathBuf), (Arc<dyn Any + Send + Sync>, u64)>,
    clock: u64,
}

static FOLDS: Mutex<Option<Folds>> = Mutex::new(None);

impl Folds {
    /// Let go of the folds nobody holds whose log's folder is gone, then of the least recently
    /// used beyond `IDLE_FOLDS`. A fold someone holds is kept whatever happened to its file.
    fn reclaim(&mut self) {
        let idle = |fold: &Arc<dyn Any + Send + Sync>| Arc::strong_count(fold) == 1;
        self.entries.retain(|(_, path), (fold, _)| !idle(fold) || path.parent().is_some_and(Path::exists));
        let mut unheld: Vec<(u64, (TypeId, PathBuf))> = self
            .entries
            .iter()
            .filter(|(_, (fold, _))| idle(fold))
            .map(|(key, (_, used))| (*used, key.clone()))
            .collect();
        if unheld.len() > IDLE_FOLDS {
            unheld.sort();
            for (_, key) in unheld.into_iter().rev().skip(IDLE_FOLDS) {
                self.entries.remove(&key);
            }
        }
    }
}

/// A handle on the fold of one log. Every handle of the same state type on the same file in this
/// process shares one fold, so a store made anew at each call site still reads only what is new.
pub struct Folded<S> {
    path: PathBuf,
    fold: Arc<Mutex<Fold<S>>>,
}

impl<S: LogFold> Folded<S> {
    pub fn shared(path: &Path) -> Self {
        // Use the resolved path for sharing, but open the path the caller named on every read.
        // Keeping only its old target hides a disconnection or a later remount.
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        let key = (TypeId::of::<S>(), canonical(&path));
        let mut table = FOLDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let folds = table.get_or_insert_with(Folds::default);
        folds.clock += 1;
        let clock = folds.clock;
        let made = !folds.entries.contains_key(&key);
        let (entry, used) = folds
            .entries
            .entry(key)
            .or_insert_with(|| (Arc::new(Mutex::new(Fold::<S>::new())) as Arc<dyn Any + Send + Sync>, clock));
        *used = clock;
        let fold = entry.clone().downcast::<Mutex<Fold<S>>>().expect("the key holds its state type");
        // Only a new fold grows the table, so only then is what it no longer needs let go.
        if made {
            folds.reclaim();
        }
        Folded { path, fold }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn fold(&self) -> MutexGuard<'_, Fold<S>> {
        self.fold.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Bring the state up to date with the file, then look at it. `look` must not come back to
    /// this log.
    pub fn read<R>(&self, look: impl FnOnce(&S) -> R) -> io::Result<R> {
        let mut fold = self.fold();
        fold.refresh(&self.path)?;
        Ok(look(&fold.state))
    }

    /// For optional background context that can use its last complete snapshot on I/O failure.
    pub fn last_good<R>(&self, look: impl FnOnce(&S) -> R) -> R {
        let mut fold = self.fold();
        let _ = fold.refresh(&self.path);
        look(&fold.state)
    }

    /// Decide what to append from the state as it is, and append it, with the log's write lock
    /// held throughout, so no writer of this process appends in between (decision D126).
    /// `decide` returns the events and what the caller gets back; it must not come back to this
    /// log.
    pub fn append_with<E: serde::Serialize, R>(&self, decide: impl FnOnce(&S) -> (Vec<E>, R)) -> std::io::Result<R> {
        // Choose one reachable destination for the entire decision and append, even if the
        // visible link is changed concurrently. Only a genuinely absent journal can start empty.
        let target = match std::fs::canonicalize(&self.path) {
            Ok(target) => target,
            Err(error) if crate::home::missing_entry(&self.path, &error) => canonical(&self.path),
            Err(error) => return Err(error),
        };
        // The order of every writer: this process's lock, the file's cross-process lock, then the
        // fold. The fold is brought up to date under the file's lock, so the decision sees every
        // line any process committed, and no process appends between it and the append below.
        let lock = write_lock(&target);
        let _held = hold(&lock);
        // A missing log is created here, before the decision, so there is an inode to lock; it
        // goes again below when nothing is appended.
        let Some(mut log) = LogHold::take(&target, true)? else {
            return Err(io::Error::new(io::ErrorKind::NotFound, "the log vanished while it was being opened"));
        };
        let decided = {
            let mut fold = self.fold();
            fold.refresh(&target).map(|()| decide(&fold.state))
        };
        let lines = match decided {
            Ok((events, out)) if events.is_empty() => {
                log.discard_if_created(&target);
                return Ok(out);
            }
            Ok((events, out)) => encode(&events).map(|lines| (lines, out)),
            Err(error) => Err(error),
        };
        let (lines, out) = match lines {
            Ok(ready) => ready,
            Err(error) => {
                log.discard_if_created(&target);
                return Err(error);
            }
        };
        log.append(&target, lines, true)?;
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// What a test wants done to a log's path right after it is opened and before it is locked,
    /// by the path the writer named: the moment a rival writer could replace or remove it.
    type AfterOpen = Box<dyn FnOnce() + Send>;
    static AFTER_OPEN: Mutex<Option<HashMap<PathBuf, AfterOpen>>> = Mutex::new(None);

    pub(super) fn after_open(path: &Path) {
        let hook = AFTER_OPEN.lock().unwrap().as_mut().and_then(|hooks| hooks.remove(path));
        if let Some(hook) = hook {
            hook();
        }
    }

    fn on_open(path: &Path, hook: impl FnOnce() + Send + 'static) {
        AFTER_OPEN.lock().unwrap().get_or_insert_with(HashMap::new).insert(path.to_path_buf(), Box::new(hook));
    }

    thread_local! {
        /// Appends this thread committed: one per write-and-sync, whatever it held.
        static COMMITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn committed() {
        COMMITS.with(|commits| commits.set(commits.get() + 1));
    }

    /// Appends committed by this thread so far (one per `append_all`, however many lines).
    pub(crate) fn commits() -> usize {
        COMMITS.with(std::cell::Cell::get)
    }

    /// The lines of a log, with the place each had.
    #[derive(Default)]
    struct Lines(Vec<(u64, String)>);

    impl LogFold for Lines {
        fn apply(&mut self, line: &str, order: u64) {
            self.0.push((order, line.to_string()));
        }
    }

    /// A count of lines taken in, by every fold of this type.
    #[derive(Default)]
    struct Counted(usize);

    static TAKEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    impl LogFold for Counted {
        fn apply(&mut self, _: &str, _: u64) {
            TAKEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.0 += 1;
        }
    }

    /// Whether this process keeps a fold of `S` for the log at `path`.
    fn kept<S: 'static>(path: &Path) -> bool {
        let table = FOLDS.lock().unwrap();
        table.as_ref().is_some_and(|folds| folds.entries.contains_key(&(TypeId::of::<S>(), canonical(path))))
    }

    /// A fold outlives its handles, so the next store reads only what is new; it is let go
    /// once its log's folder is gone, or when too many nobody holds pile up (decision D124).
    #[test]
    fn a_fold_outlives_its_handles_but_not_its_home() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        write(&path, b"one\ntwo\n");
        let read = |folded: &Folded<Counted>| folded.read(|state| state.0).unwrap();
        assert_eq!(read(&Folded::shared(&path)), 2);
        assert_eq!(read(&Folded::shared(&path)), 2, "a new handle after the last one went");
        assert_eq!(TAKEN.load(std::sync::atomic::Ordering::SeqCst), 2, "nothing was read twice");
        // Another spelling of the same file is the same fold (decision D126).
        let roundabout = dir.path().join("sub/../log.jsonl");
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        assert_eq!(read(&Folded::shared(&roundabout)), 2);
        assert_eq!(TAKEN.load(std::sync::atomic::Ordering::SeqCst), 2, "one fold for both spellings");

        // A home removed takes its idle folds with it; one still held stays.
        let gone = tempfile::tempdir().unwrap();
        let (idle, held_path) = (gone.path().join("idle.jsonl"), gone.path().join("held.jsonl"));
        drop(Folded::<Lines>::shared(&idle));
        let idle_key = canonical(&idle);
        let held = Folded::<Lines>::shared(&held_path);
        drop(gone);
        drop(Folded::<Lines>::shared(&dir.path().join("another.jsonl")));
        assert!(!kept::<Lines>(&idle_key), "its folder is gone and nobody holds it");
        assert!(kept::<Lines>(held.path()), "held, whatever happened to its file");
        drop(held);

        // Too many idle folds: the least recently used go first.
        let first = dir.path().join("first.jsonl");
        drop(Folded::<Lines>::shared(&first));
        for n in 0..IDLE_FOLDS + 8 {
            drop(Folded::<Lines>::shared(&dir.path().join(format!("f{n}.jsonl"))));
        }
        assert!(!kept::<Lines>(&first), "the oldest idle fold went");
    }

    fn lines(folded: &Folded<Lines>) -> Vec<(u64, String)> {
        folded.read(|state| state.0.clone()).unwrap()
    }

    fn write(path: &Path, bytes: &[u8]) {
        let mut file = OpenOptions::new().create(true).append(true).open(path).unwrap();
        file.write_all(bytes).unwrap();
    }

    #[test]
    fn a_fold_takes_in_only_what_was_appended_and_starts_over_for_another_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        let folded = Folded::<Lines>::shared(&path);
        assert!(lines(&folded).is_empty(), "no file is an empty log");

        write(&path, b"one\ntwo\n");
        assert_eq!(lines(&folded), [(0, "one".to_string()), (1, "two".to_string())]);
        // Another handle on the same path is the same fold: nothing is taken in twice.
        let again = Folded::<Lines>::shared(&path);
        assert_eq!(lines(&again).len(), 2);

        // A line that is still being written waits for its end.
        write(&path, b"thr");
        assert_eq!(lines(&folded).len(), 2);
        write(&path, b"ee\nfour\n");
        let all = lines(&folded);
        assert_eq!(all.len(), 4);
        assert_eq!(all[2], (2, "three".to_string()));

        // The file was replaced by another (a restored copy, even a longer one): start over.
        std::fs::write(&path, "uno\ndos\ntres\ncuatro\ncinco\n").unwrap();
        let replaced = lines(&folded);
        assert_eq!(replaced.len(), 5);
        assert_eq!(replaced[0], (0, "uno".to_string()));
        // Gone altogether: an empty log again.
        std::fs::remove_file(&path).unwrap();
        assert!(lines(&folded).is_empty());
    }

    /// A write torn inside a multibyte character costs only its own line (decision D126: the
    /// hot logs used to read the whole file as UTF-8 and lose all of it).
    #[test]
    fn a_line_torn_inside_a_character_spoils_only_itself() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        write(&path, "{\"a\":\"汉字\"}\n".as_bytes());
        write(&path, &"{\"b\":\"汉字\"}\n".as_bytes()[..8]);
        append(&path, &serde_json::json!({ "c": "日本" })).unwrap();
        let folded = Folded::<Lines>::shared(&path);
        let all = lines(&folded);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].1, "{\"a\":\"汉字\"}");
        assert!(serde_json::from_str::<serde_json::Value>(&all[1].1).is_err(), "the torn line does not parse");
        assert_eq!(all[2].1, "{\"c\":\"日本\"}");
    }

    /// Writers through different handles of one process never interleave a read-and-append:
    /// each sees what the one before it appended (decision D126).
    #[test]
    fn appends_decided_from_the_log_are_serialized_across_handles() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seq.jsonl");
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        // A handle made anew each time, as a store is where it is used.
                        let folded = Folded::<Lines>::shared(&path);
                        folded.append_with(|state| (vec![state.0.len()], ())).unwrap();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|thread| thread.join().unwrap());
        let all = lines(&Folded::<Lines>::shared(&path));
        let numbers: Vec<usize> = all.iter().map(|(_, line)| line.parse().unwrap()).collect();
        assert_eq!(numbers, (0..200).collect::<Vec<_>>(), "no two writers decided from the same state");
    }

    /// A disconnected volume must not erase a cursor or authorize creating a replacement journal.
    #[test]
    fn disconnected_journal_links_preserve_the_cursor_until_storage_returns() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let volume = dir.path().join("mounted");
        let parked = dir.path().join("disconnected");
        std::fs::create_dir(&volume).unwrap();
        let link = dir.path().join("records");
        symlink(&volume, &link).unwrap();
        let journal = link.join("log");
        let target = volume.join("log");
        let mut position = Position::default();
        assert_eq!(position.advance(&journal).unwrap().change, FileChange::Missing);
        write(&target, b"one\n");
        let fold = Folded::<Lines>::shared(&journal);
        assert_eq!(position.advance(&journal).unwrap().lines, b"one\n");
        assert_eq!(lines(&fold).len(), 1);
        let before = position.clone();
        std::fs::rename(&volume, &parked).unwrap();
        assert!(position.advance(&journal).is_err());
        assert_eq!(position, before);
        assert!(fold.read(|_| ()).is_err());
        std::fs::rename(&parked, &volume).unwrap();

        // Break only the journal link. A conditional append must leave its target absent.
        let saved = volume.join("saved");
        std::fs::rename(&target, &saved).unwrap();
        symlink(&parked, &target).unwrap();
        assert!(fold.append_with::<u8, ()>(|_| panic!("disconnected journal")).is_err());
        assert!(!parked.exists());
        std::fs::remove_file(&target).unwrap();
        std::fs::rename(&saved, &target).unwrap();
        write(&target, b"two\n");
        assert_eq!(position.advance(&journal).unwrap().lines, b"two\n");
        assert_eq!(lines(&fold), [(0, "one".into()), (1, "two".into())]);
    }

    /// Losing access after a successful read preserves the cursor and fold. A writer whose
    /// decision depends on that fold cannot act on the old snapshot.
    #[test]
    fn unreadable_is_an_error_and_partial_bytes_do_not_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let backup = dir.path().join("saved");
        let mut position = Position::default();
        assert_eq!(position.advance(&path).unwrap().change, FileChange::Missing);
        let fold = Folded::<Lines>::shared(&path);
        write(&path, b"one\ntw");
        let appended = position.advance(&path).unwrap();
        assert!(appended.partial_tail);
        assert_eq!(lines(&fold), [(0, "one".to_owned())]);
        let before = position.clone();
        // A privileged test process may bypass mode bits. The directory case below always fails.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if let Err(error) = std::fs::File::open(&path) {
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(position.advance(&path).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(position, before);
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(&path, &backup).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(position.advance(&path).is_err());
        assert_eq!(position, before);
        assert!(fold.read(|_| ()).is_err());
        assert!(fold.append_with::<u8, ()>(|_| panic!("cannot decide from an unread log")).is_err());
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(backup, &path).unwrap();
        write(&path, b"o\n");
        assert_eq!(position.advance(&path).unwrap().lines, b"two\n");
        assert_eq!(lines(&fold), [(0, "one".to_owned()), (1, "two".to_owned())]);
    }

    /// A position knows its file by its inode and by the last bytes it took in, so what was
    /// appended is told from a file put in its place, even a longer one.
    #[test]
    fn a_position_tells_an_append_from_a_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        write(&path, b"a\nb\n");
        let mut position = Position::default();
        let first = position.advance(&path).unwrap();
        assert_eq!(first.change, FileChange::Present);
        assert_eq!((first.lines.as_slice(), position.offset()), (&b"a\nb\n"[..], 4));
        write(&path, b"c\nd");
        assert_eq!(position.advance(&path).unwrap().lines, b"c\n", "a line being written waits");
        std::fs::write(&path, b"x\ny\nz\nw\n").unwrap();
        let replaced = position.advance(&path).unwrap();
        assert_eq!(replaced.change, FileChange::Replaced, "same length or longer, but another file");
        assert_eq!(replaced.lines, b"x\ny\nz\nw\n");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(position.advance(&path).unwrap().change, FileChange::Removed);
        assert_eq!(position.offset(), 0);
    }

    #[test]
    fn canonical_matches_before_and_after_nested_parent_creation() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("alias");
        let real = dir.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let before = canonical(&link.join("nested/stores/decisions.jsonl"));
        std::fs::create_dir_all(real.join("nested/stores")).unwrap();
        let after = canonical(&link.join("nested/stores/decisions.jsonl"));
        assert_eq!(before, after);
        assert_eq!(before, canonical(&real.join("nested/stores/decisions.jsonl")));
    }

    /// A new log, and the folders made for it, are the user's alone.
    #[test]
    fn a_new_log_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stores/log.jsonl");
        append(&path, &"one").unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o600, 0o700));
    }

    /// Decision D150: a line appended without the sync is a line like any other. The log and
    /// its folder are the user's alone, a line torn by a crash is closed before the next, and
    /// writers of one file, synced or not, through whatever spelling of its path, never mix
    /// their lines.
    #[test]
    fn an_unsynced_append_keeps_every_rule_but_the_sync() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit/2026-12-10.jsonl");
        append_unsynced(&path, &serde_json::json!({ "n": 0 })).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o600, 0o700));

        // A crash mid-line, inside a multibyte character.
        write(&path, b"{\"n\":\"\xe6\x8a");
        append_unsynced(&path, &serde_json::json!({ "n": 1 })).unwrap();
        let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
        let whole: Vec<serde_json::Value> = text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        assert_eq!(whole, [serde_json::json!({ "n": 0 }), serde_json::json!({ "n": 1 })], "{text}");
        assert_eq!(text.lines().count(), 3, "the torn line stands alone: {text}");

        // Eight writers at once, half of them synced, half spelling the folder another way.
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        let spelled = dir.path().join("sub/../audit/2026-12-10.jsonl");
        let long = "长".repeat(3000);
        let writers: Vec<_> = (0..8)
            .map(|writer| {
                let path = if writer % 2 == 0 { path.clone() } else { spelled.clone() };
                let long = long.clone();
                std::thread::spawn(move || {
                    for n in 0..40 {
                        let event = serde_json::json!({ "writer": writer, "n": n, "text": long });
                        if writer < 4 { append_unsynced(&path, &event) } else { append(&path, &event) }.unwrap();
                    }
                })
            })
            .collect();
        writers.into_iter().for_each(|writer| writer.join().unwrap());
        let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
        let whole: Vec<serde_json::Value> = text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        assert_eq!((text.lines().count(), whole.len()), (3 + 320, 2 + 320), "only the torn line does not read");
        for writer in 0..8 {
            let own: Vec<u64> =
                whole.iter().filter(|line| line["writer"] == writer).map(|line| line["n"].as_u64().unwrap()).collect();
            assert_eq!(own, (0..40).collect::<Vec<u64>>(), "writer {writer}'s lines, whole and in its order");
        }
        assert!(!WRITE_LOCKS.holds(&canonical(&path)), "the file's lock went with its last writer");
    }

    /// A sink whose write, sync, and rollback each fail on demand, as a full disk or a failing
    /// device would make them.
    #[derive(Default)]
    struct Failing {
        bytes: Vec<u8>,
        write_fails: bool,
        sync_fails: bool,
        cut_fails: bool,
    }

    impl Sink for Failing {
        fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
            if self.write_fails {
                // Half of it lands before the error, as a short write does.
                self.bytes.extend_from_slice(&bytes[..bytes.len() / 2]);
                return Err(io::Error::new(io::ErrorKind::StorageFull, "no space left"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(())
        }

        fn sync(&mut self) -> io::Result<()> {
            if self.sync_fails { Err(io::Error::new(io::ErrorKind::TimedOut, "sync failed")) } else { Ok(()) }
        }

        fn cut_to(&mut self, length: u64) -> io::Result<()> {
            if self.cut_fails {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "cannot truncate"));
            }
            self.bytes.truncate(length as usize);
            Ok(())
        }
    }

    /// A failed append is cut back to the length before it, and when the rollback (or its sync)
    /// fails too, the caller still learns what made the append fail (decision D198's journals
    /// rely on that error to retry).
    #[test]
    fn a_failed_append_rolls_back_and_keeps_its_own_error() {
        let before = b"{\"a\":1}\n".to_vec();
        let length = before.len() as u64;
        let no_dir = || Ok(());

        let mut sink = Failing { bytes: before.clone(), write_fails: true, ..Default::default() };
        let error = commit(&mut sink, b"{\"b\":2}\n", length, true, no_dir).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(sink.bytes, before, "the half-written line is cut off");

        let mut sink = Failing { bytes: before.clone(), sync_fails: true, ..Default::default() };
        let error = commit(&mut sink, b"{\"b\":2}\n", length, true, no_dir).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "the sync's error, not the rollback's sync");
        assert_eq!(sink.bytes, before);

        let mut sink = Failing { bytes: before.clone(), write_fails: true, cut_fails: true, ..Default::default() };
        let error = commit(&mut sink, b"{\"b\":2}\n", length, true, no_dir).unwrap_err();
        assert_eq!((error.kind(), error.to_string().as_str()), (io::ErrorKind::StorageFull, "no space left"));

        let mut sink = Failing { bytes: before.clone(), ..Default::default() };
        let dir_failed = || Err(io::Error::new(io::ErrorKind::Interrupted, "directory sync failed"));
        let error = commit(&mut sink, b"{\"b\":2}\n", length, true, dir_failed).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert_eq!(sink.bytes, before, "a line whose directory entry may not last is taken back");

        // Unsynced appends never sync, and keep the same rollback.
        let mut sink = Failing { bytes: before.clone(), sync_fails: true, ..Default::default() };
        commit(&mut sink, b"{\"b\":2}\n", length, false, || panic!("no directory sync unsynced")).unwrap();
        assert_eq!(sink.bytes.len(), before.len() + 8);
    }

    /// Another process's lock on the log (here another open file of it, which `flock` treats the
    /// same way) holds an append back until it is let go: nothing is cut or interleaved under it.
    #[test]
    fn an_append_waits_for_the_lock_another_writer_holds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        append(&path, &"first").unwrap();
        let rival = std::fs::OpenOptions::new().read(true).append(true).open(&path).unwrap();
        rival.lock().unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        let writer = {
            let path = path.clone();
            std::thread::spawn(move || done.send(append(&path, &"second")).unwrap())
        };
        assert!(
            finished.recv_timeout(std::time::Duration::from_millis(200)).is_err(),
            "the append went ahead under another writer's lock"
        );
        (&rival).write_all(b"\"rival\"\n").unwrap();
        rival.unlock().unwrap();
        finished.recv_timeout(std::time::Duration::from_secs(10)).unwrap().unwrap();
        writer.join().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "\"first\"\n\"rival\"\n\"second\"\n");
    }

    /// A log replaced (renamed over, as a rewrite does) between the open and the lock is not
    /// appended to: the line goes to the file the path names when the lock is granted.
    #[test]
    fn a_log_replaced_before_the_lock_is_opened_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        append(&path, &"old").unwrap();
        let orphan = std::fs::File::open(&path).unwrap();
        let replacement = dir.path().join("replacement");
        std::fs::write(&replacement, "\"new\"\n").unwrap();
        let (from, to) = (replacement.clone(), path.clone());
        on_open(&path, move || std::fs::rename(from, to).unwrap());
        append(&path, &"after").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "\"new\"\n\"after\"\n");
        let mut old = String::new();
        (&orphan).read_to_string(&mut old).unwrap();
        assert_eq!(old, "\"old\"\n", "nothing went to the file that was replaced");

        // Removed instead: the log is made again, and the line is in it.
        let gone = path.clone();
        on_open(&path, move || std::fs::remove_file(gone).unwrap());
        append(&path, &"again").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "\"again\"\n");
    }

    /// Decision D198 for direct appends: a broken link at the log, or at a folder above it, is
    /// an error, and nothing is made where it points.
    #[test]
    fn a_direct_append_never_writes_through_a_broken_link() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere.jsonl");
        let journal = dir.path().join("log.jsonl");
        symlink(&target, &journal).unwrap();
        assert!(append(&journal, &"x").is_err());
        assert!(append_unsynced(&journal, &"x").is_err());
        assert!(append_all(&journal, &["x", "y"]).is_err());
        assert!(!target.exists(), "the link's target was made");

        let folder = dir.path().join("unmounted");
        let link = dir.path().join("records");
        symlink(&folder, &link).unwrap();
        assert!(append(&link.join("nested/log.jsonl"), &"x").is_err());
        assert!(append(&link.join("log.jsonl"), &"x").is_err());
        assert!(!folder.exists(), "the link's folder was made");

        // Once the target is there, the link is followed as before.
        std::fs::write(&target, "").unwrap();
        append(&journal, &"x").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "\"x\"\n");
    }

    /// A decision to append nothing leaves no log behind where there was none; one that appends
    /// is one commit, however many lines.
    #[test]
    fn a_decision_to_append_nothing_leaves_no_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.jsonl");
        let folded = Folded::<Lines>::shared(&path);
        folded.append_with::<u8, ()>(|_| (Vec::new(), ())).unwrap();
        assert!(!path.exists());
        let before = commits();
        folded.append_with(|_| (vec![1, 2, 3], ())).unwrap();
        assert_eq!(commits() - before, 1);
        assert_eq!(lines(&folded).len(), 3);
        folded.append_with::<u8, ()>(|_| (Vec::new(), ())).unwrap();
        assert_eq!(lines(&folded).len(), 3, "an existing log is left as it is");
    }

    /// The writer the cross-process test starts in another process: it appends the next number
    /// of the log `NYPI_JSONL_CHILD` names, as many times as `NYPI_JSONL_COUNT` says. Run alone
    /// (the variable unset) it does nothing.
    #[test]
    fn cross_process_writer() {
        let Some(path) = std::env::var_os("NYPI_JSONL_CHILD") else { return };
        let count: usize = std::env::var("NYPI_JSONL_COUNT").unwrap().parse().unwrap();
        for _ in 0..count {
            Folded::<Lines>::shared(Path::new(&path)).append_with(|state| (vec![state.0.len()], ())).unwrap();
        }
    }

    /// Processes that decide what to append from the log never decide from the same state: each
    /// holds the file's lock from its read to its append, which `WRITE_LOCKS` alone, being one
    /// process's, never did.
    #[test]
    fn appends_decided_from_the_log_are_serialized_across_processes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seq.jsonl");
        let children: Vec<_> = (0..3)
            .map(|_| {
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["jsonl::tests::cross_process_writer", "--exact", "--test-threads=1", "--quiet"])
                    .env("NYPI_JSONL_CHILD", &path)
                    .env("NYPI_JSONL_COUNT", "40")
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for _ in 0..40 {
            Folded::<Lines>::shared(&path).append_with(|state| (vec![state.0.len()], ())).unwrap();
        }
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        let numbers: Vec<usize> =
            lines(&Folded::<Lines>::shared(&path)).iter().map(|(_, l)| l.parse().unwrap()).collect();
        assert_eq!(numbers, (0..160).collect::<Vec<_>>(), "no two processes decided from the same state");
    }
}
