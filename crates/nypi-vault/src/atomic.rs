//! Whole-file writes a reader never sees half of (decision D126): the new content goes to a
//! temporary file beside the old one, named for this process, this write, and a random token so
//! no two writers share one (a stale draft left by a crashed process whose pid came back is never
//! reused: the name is made again), is synced, and is renamed over it; then the folder is synced,
//! so the rename itself survives a power cut. A writer that reads the file and writes it back
//! (`update`) holds the file's write lock (`jsonl::write_lock`) throughout, so two changes made in
//! one process never start from the same version and lose one. A text whose every change keeps
//! the version it replaced, with the reason (the user's goals, the agent's self-prompt), is
//! changed through `replace_with_history` (decision D150).
//!
//! Drafts end in `.tmp`: the mesh's state walk skips such names, and its standby upkeep removes
//! ones an interrupted write left behind.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Writes of this process, numbering its temporary files.
static WRITES: AtomicU64 = AtomicU64::new(0);

/// How many draft names a write tries before giving up: each name is random, so a second try is
/// already a collision with a stale draft that happened to draw the same token.
const DRAFT_TRIES: usize = 16;

/// A temporary name beside `path` that no other write uses: hidden, with the process, the write's
/// number, and a random token in it. The pid and number alone repeat once a crashed process's pid
/// is given to a new one, whose first write would then meet the old draft.
fn draft_of(path: &Path) -> PathBuf {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    let token = &uuid::Uuid::new_v4().simple().to_string()[..12];
    path.with_file_name(format!(".{name}.{}-{n}-{token}.tmp", std::process::id()))
}

/// Write `bytes` as the whole of `path`, readable by others as a new file would be.
pub fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    write_with_mode(path, bytes, 0o644)
}

/// Write `bytes` as the whole of `path`, readable by the user alone, as are the folders it makes.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        crate::home::create_private_dir_all(dir)?;
    }
    write_with_mode(path, bytes, 0o600)
}

fn write_with_mode(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    write_through_drafts(path, bytes, mode, || draft_of(path))
}

/// `write_with_mode`, with the draft names given by `next_draft` (a test names colliding ones).
fn write_through_drafts(
    path: &Path,
    bytes: &[u8],
    mode: u32,
    mut next_draft: impl FnMut() -> PathBuf,
) -> std::io::Result<()> {
    let (draft, mut file) = create_draft(mode, &mut next_draft)?;
    let renamed = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&draft, path)
    })();
    if let Err(error) = renamed {
        // Only a draft that was never renamed is ours to take away.
        let _ = std::fs::remove_file(&draft);
        return Err(error);
    }
    // The rename is a change of the folder: until the folder is synced a power cut may bring back
    // the old file, or no file where none was. An error here is the write's: the new bytes are in
    // place, but not yet known to last.
    sync_dir(path)
}

/// A new draft file, made with `create_new` so a name already on disk (a stale draft) is never
/// written through, only passed over for the next.
fn create_draft(mode: u32, next_draft: &mut impl FnMut() -> PathBuf) -> std::io::Result<(PathBuf, std::fs::File)> {
    let mut last = None;
    for _ in 0..DRAFT_TRIES {
        let draft = next_draft();
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&draft) {
            Ok(file) => return Ok((draft, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no draft name was free")))
}

/// Sync the folder `path` is in, so its entry (made or replaced by a rename) is on disk.
fn sync_dir(path: &Path) -> std::io::Result<()> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(test)]
    tests::dir_synced(dir);
    Ok(())
}

/// Read `path` (None when there is none), let `change` decide its new content (None leaves it
/// as it is) and what to give back, and write it whole, all under the file's write lock.
pub fn update<T>(
    path: &Path,
    private: bool,
    change: impl FnOnce(Option<Vec<u8>>) -> std::io::Result<(Option<Vec<u8>>, T)>,
) -> std::io::Result<T> {
    let lock = crate::jsonl::write_lock(path);
    let _held = crate::jsonl::hold(&lock);
    let before = match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let (after, out) = change(before)?;
    if let Some(after) = after {
        if private { write_private(path, &after)? } else { write(path, &after)? }
    }
    Ok(out)
}

/// Change the text of `path`, keeping the version the change replaces in the folder `history`
/// (decision D150). `change` is given the text as it stands (empty when there is no file yet) and
/// gives back the new text, or None to leave the file as it is, with whatever its caller wants
/// back; an error of its own leaves the file as it is too. All of it is under the file's write
/// lock, as `update` is, so two changes made in one process never start from the same version.
///
/// The version before is written first, to a file of its own named for the moment
/// (`20261210T093000.123Z-1a2b3c.md`, so they sort by age; the suffix keeps two changes of one
/// millisecond apart) that begins with a comment saying when and why; then the new text, whole.
/// Both are the user's alone (0600, folders 0700). Gives back where the version before was kept,
/// when the text was changed.
///
/// A file that is there and cannot be read (no permission, not UTF-8) is an error, never an
/// empty text: writing over it would lose what it holds.
pub fn replace_with_history<T, E: From<std::io::Error>>(
    path: &Path,
    history: &Path,
    reason: &str,
    change: impl FnOnce(&str) -> Result<(Option<String>, T), E>,
) -> Result<(Option<PathBuf>, T), E> {
    let lock = crate::jsonl::write_lock(path);
    let _held = crate::jsonl::hold(&lock);
    let before = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let (after, out) = change(&before)?;
    let Some(after) = after else { return Ok((None, out)) };
    let now = chrono::Utc::now();
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..6];
    let kept = history.join(format!("{}-{suffix}.md", now.format("%Y%m%dT%H%M%S%.3fZ")));
    // The reason is inside a comment: it may not close it.
    let header = format!("<!-- replaced at {} | reason: {} -->\n", now.to_rfc3339(), reason.replace("-->", ""));
    write_private(&kept, format!("{header}{before}").as_bytes())?;
    write_private(path, after.as_bytes())?;
    Ok((Some(kept), out))
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// The folders this thread synced after a rename, in order.
        static SYNCED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub(super) fn dir_synced(dir: &Path) {
        SYNCED.with(|synced| synced.borrow_mut().push(dir.to_path_buf()));
    }

    fn synced() -> Vec<PathBuf> {
        SYNCED.with(|synced| synced.take())
    }

    /// Every write syncs the folder its file is in once the rename is done, so the new entry
    /// survives a power cut; a relative name syncs the current folder.
    #[test]
    fn a_write_syncs_its_folder_after_the_rename() {
        let dir = tempfile::tempdir().unwrap();
        synced();
        let path = dir.path().join("a/b/settings.json");
        write_private(&path, b"{}").unwrap();
        write(&path, b"{}").unwrap();
        assert_eq!(synced(), [path.parent().unwrap(), path.parent().unwrap()]);
        assert_eq!(sync_dir(Path::new("relative-name")).map(|()| synced()).unwrap(), [PathBuf::from(".")]);
    }

    /// A draft name already on disk (a crashed process's, whose pid came back) is passed over
    /// for a new one and left as it is; drafts are unique and end in `.tmp`.
    #[test]
    fn a_stale_draft_is_passed_over_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goals.md");
        let stale = dir.path().join(format!(".goals.md.{}-0.tmp", std::process::id()));
        std::fs::write(&stale, b"a crashed write").unwrap();
        let mut names = vec![dir.path().join(".goals.md.fresh.tmp"), stale.clone()];
        write_through_drafts(&path, b"new", 0o600, || names.pop().unwrap()).unwrap();
        assert!(names.is_empty(), "the stale name was tried, then the next");
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read(&stale).unwrap(), b"a crashed write", "the stale draft is left as it was");
        assert!(!dir.path().join(".goals.md.fresh.tmp").exists(), "the draft became the file");

        // Every name taken: the write fails and the file stands.
        let error = write_through_drafts(&path, b"newer", 0o600, || stale.clone()).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"new");

        let (one, two) = (draft_of(&path), draft_of(&path));
        assert_ne!(one, two);
        for draft in [one, two] {
            let name = draft.file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with(".goals.md.") && name.ends_with(".tmp"), "{name}");
        }
    }

    /// A rename that fails takes its draft away and leaves the file as it was.
    #[test]
    fn a_failed_rename_leaves_no_draft() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("folder");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("inside"), b"x").unwrap();
        assert!(write(&path, b"over a non-empty folder").is_err());
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left, ["folder"], "no draft stays");
    }

    #[test]
    fn writes_are_whole_and_leave_no_draft_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/settings.json");
        write(&path, b"{}").unwrap();
        write_private(&path, b"{\"x\":1}").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"x\":1}");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file stays");
    }

    /// Many read-modify-writes of one file from threads of one process lose none of them.
    #[test]
    fn updates_in_one_process_never_lose_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("count");
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        update(&path, false, |before| {
                            let n: u64 = before.map_or(0, |b| String::from_utf8_lossy(&b).parse().unwrap());
                            Ok((Some((n + 1).to_string().into_bytes()), ()))
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|thread| thread.join().unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "200");
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// Decision D150: a change keeps the version it replaced, named for the moment and headed by
    /// when and why; the text and its history are the user's alone; a change that declines or
    /// fails leaves both as they were.
    #[test]
    fn a_replaced_text_keeps_the_version_before_with_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        let (path, history) = (dir.path().join("lucia/self.md"), dir.path().join("lucia/history"));
        let io = |change: Option<&str>| Ok::<_, std::io::Error>((change.map(str::to_string), ()));

        let (first, ()) = replace_with_history(&path, &history, "the first lesson", |before| {
            assert_eq!(before, "", "no file yet reads as empty");
            io(Some("one\n"))
        })
        .unwrap();
        let (second, seen) = replace_with_history(&path, &history, "closes --> the comment", |before| {
            Ok::<_, std::io::Error>((Some(format!("{before}two\n")), before.to_string()))
        })
        .unwrap();
        assert_eq!(seen, "one\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        let (first, second) = (first.unwrap(), second.unwrap());
        let kept = std::fs::read_to_string(&first).unwrap();
        assert!(kept.starts_with("<!-- replaced at ") && kept.ends_with(" | reason: the first lesson -->\n"), "{kept}");
        let kept = std::fs::read_to_string(&second).unwrap();
        let (header, body) = kept.split_once('\n').unwrap();
        assert!(header.ends_with(" | reason: closes  the comment -->"), "{header}");
        assert_eq!(body, "one\n", "the version before, whole");

        // The names are what they always were: the moment in UTC and six hex digits, `.md`.
        let moment = |kept: &Path| {
            assert_eq!(kept.parent().unwrap(), history);
            let name = kept.file_name().unwrap().to_str().unwrap().to_string();
            let (moment, suffix) = name.strip_suffix(".md").unwrap().split_once('-').unwrap();
            assert!(suffix.len() == 6 && suffix.chars().all(|c| c.is_ascii_hexdigit()), "{name}");
            chrono::NaiveDateTime::parse_from_str(moment, "%Y%m%dT%H%M%S%.3fZ").unwrap()
        };
        assert!(moment(&first) <= moment(&second), "they sort by age");
        assert_eq!((mode(&path), mode(&first), mode(&history)), (0o600, 0o600, 0o700));

        // Declined, or failed: nothing is written and nothing is kept.
        let (none, ()) = replace_with_history(&path, &history, "nothing to add", |_| io(None)).unwrap();
        assert!(none.is_none());
        let failed: Result<(Option<PathBuf>, ()), std::io::Error> =
            replace_with_history(&path, &history, "too long", |_| Err(std::io::Error::other("too long")));
        assert!(failed.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        assert_eq!(std::fs::read_dir(&history).unwrap().count(), 2);
        let drafts = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(drafts, 2, "the file and its history, and no temporary file");
    }

    /// A file that is there and does not read is not taken for an empty one and written over.
    #[test]
    fn a_text_that_does_not_read_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let (path, history) = (dir.path().join("goals.md"), dir.path().join("goals-history"));
        std::fs::write(&path, [b'g', 0xff, 0xfe, b'\n']).unwrap();
        let result: Result<(Option<PathBuf>, ()), std::io::Error> =
            replace_with_history(&path, &history, "add", |_| Ok((Some("new\n".into()), ())));
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [b'g', 0xff, 0xfe, b'\n']);
        assert!(!history.exists());
    }

    /// Many changes of one text from threads of one process: none starts from a version another
    /// is replacing, so none is lost, and each keeps the version before it.
    #[test]
    fn replacements_in_one_process_never_lose_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let (path, history) = (dir.path().join("goals.md"), dir.path().join("goals-history"));
        let threads: Vec<_> = (0..8)
            .map(|thread| {
                let (path, history) = (path.clone(), history.clone());
                std::thread::spawn(move || {
                    for n in 0..10 {
                        replace_with_history(&path, &history, "a line more", |before| {
                            Ok::<_, std::io::Error>((Some(format!("{before}{thread}-{n}\n")), ()))
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|thread| thread.join().unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: std::collections::BTreeSet<&str> = text.lines().collect();
        assert_eq!((text.lines().count(), lines.len()), (80, 80), "every line once");
        assert_eq!(std::fs::read_dir(&history).unwrap().count(), 80);
    }
}
