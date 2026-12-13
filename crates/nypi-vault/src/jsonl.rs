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

/// `append_all` for a caller that holds the file's write lock; `synced` waits for the disk.
fn append_unlocked<T: serde::Serialize>(path: &Path, events: &[T], synced: bool) -> std::io::Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let mut line = Vec::new();
    for event in events {
        serde_json::to_writer(&mut line, event).map_err(std::io::Error::other)?;
        line.push(b'\n');
    }
    if let Some(dir) = path.parent() {
        crate::home::create_private_dir_all(dir)?;
    }
    // A new log is the user's alone: it holds what they said and what was done for them.
    let mut file = OpenOptions::new().create(true).read(true).append(true).mode(0o600).open(path)?;
    let length = file.metadata()?.len();
    if length > 0 {
        let mut last = [0u8; 1];
        file.seek(SeekFrom::Start(length - 1))?;
        file.read_exact(&mut last)?;
        if last[0] != b'\n' {
            line.insert(0, b'\n');
        }
    }
    let mut append = || -> io::Result<()> {
        file.write_all(&line)?;
        if synced {
            file.sync_data()?;
            if length == 0
                && let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty())
            {
                // The first committed entry also needs a durable directory entry.
                std::fs::File::open(dir)?.sync_all()?;
            }
        }
        Ok(())
    };
    if let Err(error) = append() {
        // A failed sync can still leave a whole line visible to a retry in this process.
        file.set_len(length)?;
        if synced {
            file.sync_data()?;
        }
        return Err(error);
    }
    Ok(())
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
        let lock = write_lock(&target);
        let _held = hold(&lock);
        let (events, out) = {
            let mut fold = self.fold();
            fold.refresh(&target)?;
            decide(&fold.state)
        };
        append_unlocked(&target, &events, true)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
