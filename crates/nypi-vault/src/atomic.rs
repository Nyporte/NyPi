//! Whole-file writes a reader never sees half of (decision D126): the new content goes to a
//! temporary file beside the old one, named for this process and this write so two writers never
//! share one, is synced, and is renamed over it. A writer that reads the file and writes it back
//! (`update`) holds the file's write lock (`jsonl::write_lock`) throughout, so two changes made in
//! one process never start from the same version and lose one.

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
}
