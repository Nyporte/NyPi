//! Whole-file writes a reader never sees half of (decision D126): the new content goes to a
//! temporary file beside the old one, named for this process and this write so two writers never
//! share one, is synced, and is renamed over it. A writer that reads the file and writes it back
//! (`update`) holds the file's write lock (`jsonl::write_lock`) throughout, so two changes made in
//! one process never start from the same version and lose one. A text whose every change keeps
//! the version it replaced, with the reason (the user's goals, the agent's self-prompt), is
//! changed through `replace_with_history` (decision D150).

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Writes of this process, numbering its temporary files.
static WRITES: AtomicU64 = AtomicU64::new(0);

/// A temporary name beside `path` that no other write uses: hidden, with the process and the
/// write's number in it.
fn draft_of(path: &Path) -> PathBuf {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".{name}.{}-{n}.tmp", std::process::id()))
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
    let draft = draft_of(path);
    let written = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&draft)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&draft, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&draft);
    }
    written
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
