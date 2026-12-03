//! How the file tools open and write the user's files (decision D133), for `read`, `write`,
//! `edit`, and `grep`. Reading takes regular files only and never waits: a device, a pipe, or a
//! socket is told by the handle that was opened, not by a look at the path before. Writing is
//! whole or not at all: a draft beside the file, then a rename, with the file's own permissions;
//! where a rename would lose something the file has (another name, its owner, its attributes) the
//! file is changed in place instead.

use std::fs::{File, Metadata, OpenOptions};
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Open without waiting for the other end of a pipe, and without taking a terminal.
const OPEN_FLAGS: i32 = libc::O_NONBLOCK | libc::O_NOCTTY;

/// Why a file that is not a regular one is not read or written.
fn not_regular(meta: &Metadata) -> Option<Error> {
    if meta.is_file() {
        return None;
    }
    let what = if meta.is_dir() { "it is a directory" } else { "it is not a regular file (a device, pipe, or socket)" };
    Some(Error::new(ErrorKind::InvalidInput, what))
}

/// Open the regular file at `path` for reading, with what it is.
pub(crate) fn open_regular(path: &Path) -> Result<(File, Metadata)> {
    let file = OpenOptions::new().read(true).custom_flags(OPEN_FLAGS).open(path)?;
    let meta = file.metadata()?;
    match not_regular(&meta) {
        Some(error) => Err(error),
        None => Ok((file, meta)),
    }
}

/// The rest of `file`, or None when it is more than `limit` bytes. Counted as it is read: a file
/// may grow meanwhile, and what `/proc` gives has no size at all.
pub(crate) fn read_up_to(file: &mut File, limit: usize) -> Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() <= limit).then_some(bytes))
}

/// Write `bytes` as the whole of `path` (its links already followed): a reader, and a crash, see
/// the old content or the new one. A new file gets the mode any new file gets, an existing one
/// keeps its own. True when the file was made.
pub(crate) fn write_whole(path: &Path, bytes: &[u8]) -> Result<bool> {
    // Looked at before it is opened, since opening some devices does something, and again by the
    // handle. Opened for writing even when a rename will replace it: a file the user made
    // read-only is refused, as any write to it would be.
    let existing = match std::fs::metadata(path) {
        Ok(meta) => {
            if let Some(error) = not_regular(&meta) {
                return Err(error);
            }
            let file = OpenOptions::new().write(true).custom_flags(OPEN_FLAGS).open(path)?;
            let meta = file.metadata()?;
            if let Some(error) = not_regular(&meta) {
                return Err(error);
            }
            Some((file, meta))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let folder = path.parent().unwrap_or(Path::new("/"));
    let draft = tempfile::Builder::new()
        .prefix(".nypi-draft-")
        .suffix(".tmp")
        // A new file's, less the user's umask.
        .permissions(std::fs::Permissions::from_mode(0o666))
        .tempfile_in(folder);
    let Some((file, meta)) = existing else {
        let mut draft = draft?;
        draft.write_all(bytes)?;
        draft.as_file().sync_all()?;
        draft.persist(path).map_err(|error| error.error)?;
        return Ok(true);
    };
    let mut draft = match draft {
        Ok(draft) => draft,
        // A folder that takes no new file may still hold one that can be written. Any other
        // reason (a full disk) leaves the file as it is.
        Err(error) if matches!(error.kind(), ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem) => {
            return write_in_place(file, bytes).map(|()| false);
        }
        Err(error) => return Err(error),
    };
    if meta.nlink() > 1 || !takes_the_place_of(draft.as_file(), &file, &meta) {
        drop(draft);
        return write_in_place(file, bytes).map(|()| false);
    }
    // A full disk stops here, with the file as it was.
    draft.write_all(bytes)?;
    draft.as_file().sync_all()?;
    match draft.persist(path) {
        Ok(_) => Ok(false),
        // A name that cannot be renamed over (a file mounted on its own) can still be written.
        Err(_) => write_in_place(file, bytes).map(|()| false),
    }
}

/// Over the content the file has, then cut to length: never an empty file in between.
fn write_in_place(mut file: File, bytes: &[u8]) -> Result<()> {
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.sync_all()
}

/// Give `draft` the owner, permissions, and attributes of `file`; false when it cannot
/// have them all.
fn takes_the_place_of(draft: &File, file: &File, meta: &Metadata) -> bool {
    let Ok(own) = draft.metadata() else { return false };
    if (own.uid(), own.gid()) != (meta.uid(), meta.gid())
        && std::os::unix::fs::fchown(draft, Some(meta.uid()), Some(meta.gid())).is_err()
    {
        return false;
    }
    // Not the set-id bits: a write takes them away, and new content must not get them back.
    let mode = std::fs::Permissions::from_mode(meta.mode() & 0o1777);
    draft.set_permissions(mode).is_ok() && copy_attributes(file, draft)
}

/// The extended attributes and the access list (Finder tags, ACLs).
#[cfg(target_os = "macos")]
fn copy_attributes(from: &File, to: &File) -> bool {
    // SAFETY: both descriptors are open for the call, and a null state asks for none to be kept.
    let copied = unsafe {
        libc::fcopyfile(
            from.as_raw_fd(),
            to.as_raw_fd(),
            std::ptr::null_mut(),
            libc::COPYFILE_XATTR | libc::COPYFILE_ACL,
        )
    };
    copied == 0
}

/// A file with attributes of its own (user attributes, an ACL) is written in place, which keeps
/// them; a security label is the system's to give, as for any file it makes.
#[cfg(not(target_os = "macos"))]
fn copy_attributes(from: &File, _to: &File) -> bool {
    let mut names = vec![0u8; 64 << 10];
    // SAFETY: the buffer is as long as it is said to be, and the descriptor is open for the call.
    let read = unsafe { libc::flistxattr(from.as_raw_fd(), names.as_mut_ptr().cast(), names.len()) };
    match usize::try_from(read) {
        Ok(read) => names[..read]
            .split(|byte| *byte == 0)
            .all(|name| name.is_empty() || name.starts_with(b"security.") || name.starts_with(b"trusted.")),
        // A file system without attributes has none to lose.
        Err(_) => Error::last_os_error().raw_os_error() == Some(libc::EOPNOTSUPP),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn fifo(path: &Path) {
        let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: a NUL-terminated path that lives for the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    }

    #[test]
    fn only_regular_files_are_opened_and_never_waited_on() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        fifo(&pipe);
        for special in [pipe.as_path(), Path::new("/dev/zero"), Path::new("/dev/null")] {
            let error = open_regular(special).unwrap_err().to_string();
            assert!(error.contains("not a regular file"), "{}: {error}", special.display());
            let error = write_whole(special, b"x").unwrap_err().to_string();
            assert!(error.contains("not a regular file"), "{}: {error}", special.display());
        }
        assert!(open_regular(dir.path()).unwrap_err().to_string().contains("directory"));
    }

    #[test]
    fn reading_stops_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "12345").unwrap();
        assert_eq!(read_up_to(&mut open_regular(&path).unwrap().0, 5).unwrap().unwrap(), b"12345");
        assert!(read_up_to(&mut open_regular(&path).unwrap().0, 4).unwrap().is_none());
    }

    #[test]
    fn a_write_keeps_the_files_mode_and_replaces_it_whole() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("run.sh");
        assert!(write_whole(&script, b"#!/bin/sh\n").unwrap(), "made");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).unwrap();
        // A reader that opened the old content keeps all of it: it was replaced, not cut short.
        let mut reading = File::open(&script).unwrap();
        assert!(!write_whole(&script, b"echo 2\n").unwrap());
        let mut old = String::new();
        reading.read_to_string(&mut old).unwrap();
        assert_eq!(old, "#!/bin/sh\n");
        assert_eq!((std::fs::read(&script).unwrap(), mode(&script)), (b"echo 2\n".to_vec(), 0o750));
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(names.len(), 1, "no draft stays");
    }

    #[test]
    fn what_a_rename_would_lose_is_written_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("one"), dir.path().join("two"));
        std::fs::write(&one, "a longer text than the next").unwrap();
        std::fs::hard_link(&one, &two).unwrap();
        write_whole(&one, b"short").unwrap();
        assert_eq!(std::fs::read(&two).unwrap(), b"short", "both names still name one file");

        // A folder that takes no new file, with a file that can be written.
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("f"), "old").unwrap();
        // SAFETY: takes nothing and cannot fail.
        let root = unsafe { libc::geteuid() } == 0;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        write_whole(&locked.join("f"), b"new").unwrap();
        assert!(root || write_whole(&locked.join("g"), b"new").is_err());
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(std::fs::read(locked.join("f")).unwrap(), b"new");

        // A file the user made read-only stays as it is.
        std::fs::set_permissions(&one, std::fs::Permissions::from_mode(0o444)).unwrap();
        assert!(root || write_whole(&one, b"no").is_err());
        assert!(root || std::fs::read(&one).unwrap() == b"short");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_write_keeps_the_files_attributes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tagged");
        std::fs::write(&path, "old").unwrap();
        let tag = |args: &[&str]| std::process::Command::new("/usr/bin/xattr").args(args).arg(&path).output().unwrap();
        assert!(tag(&["-w", "dev.nypi.test", "kept"]).status.success());
        write_whole(&path, b"new").unwrap();
        assert_eq!(tag(&["-p", "dev.nypi.test"]).stdout, b"kept\n");
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }
}
