//! Lucia's own vault of Markdown notes (decision D77): a folder in NyPi's home, apart from any
//! notes the owner keeps for themselves, with a fixed layout (an inbox, task workspaces,
//! playbooks, entity pages, an archive, attachments). NyPi's home is closed to every tool's
//! subprocess, so nothing a shell command does can damage it; the agent reads and writes it only
//! through the vault's own tools, in process, and every path they are given is checked here:
//! relative to the vault, one component at a time, with no `..`, no symlink on the way, and no
//! reach into the index's own files.

use std::path::{Component, Path, PathBuf};

/// The vault's folders, made when it is opened.
pub const INBOX: &str = "00-inbox";
pub const WORKSPACES: &str = "10-workspaces";
/// A goal's campaign: `10-projects/<slug>/plan.md` and the notes it links (decision D85).
pub const PROJECTS: &str = "10-projects";
pub const PLAYBOOKS: &str = "20-playbooks";
pub const ENTITIES: &str = "30-entities";
pub const ARCHIVE: &str = "90-archive";
pub const ATTACHMENTS: &str = "attachments";
pub const LAYOUT: [&str; 7] = [INBOX, WORKSPACES, PROJECTS, PLAYBOOKS, ENTITIES, ARCHIVE, ATTACHMENTS];

/// The largest note a tool writes or reads whole.
pub const MAX_NOTE_BYTES: usize = 256 * 1024;
/// The largest file copied in as an attachment.
pub const MAX_ATTACHMENT_BYTES: u64 = 32 * 1024 * 1024;

/// Why the vault would not do something. Each is a sentence the model can read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaultError {
    /// The path leaves the vault, names the index, or goes through a symlink.
    Refused(String),
    NotFound(String),
    Io(String),
}

impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VaultError::Refused(why) | VaultError::NotFound(why) | VaultError::Io(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for VaultError {}

/// The file name an attachment's path names, when it is one `attach` could have made:
/// `attachments/<name>`, relative, with nothing else on the way and no hidden or odd name.
fn attachment_name(relative: &str) -> Result<&str, VaultError> {
    let refused =
        || VaultError::Refused(format!("{relative} is not an attachment of the vault ({ATTACHMENTS}/<name>)"));
    let name = relative.strip_prefix(ATTACHMENTS).and_then(|rest| rest.strip_prefix('/')).ok_or_else(refused)?;
    let odd = name.is_empty()
        || name.starts_with('.')
        || name.contains(['/', '\\', '\0'])
        || name.chars().any(char::is_control);
    if odd { Err(refused()) } else { Ok(name) }
}

/// Whether an error says the file is not there, rather than that it could not be read.
fn absent(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory)
}

fn io(action: &str, path: &Path, error: std::io::Error) -> VaultError {
    VaultError::Io(format!("cannot {action} {}: {error}", path.display()))
}

/// How a write treats what is already in the note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMode {
    Replace,
    Append,
}

/// One entry of a folder listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Relative to the vault, `/`-separated.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

/// One Markdown note of the vault, as a listing shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteFile {
    /// Relative to the vault, `/`-separated.
    pub path: String,
    pub modified: Option<std::time::SystemTime>,
}

#[derive(Clone, Debug)]
pub struct Vault {
    /// The vault's folder, with symlinks resolved, so a path below it can be checked by prefix.
    root: PathBuf,
}

impl Vault {
    /// Open the vault at `root`, making the folder and its layout when they are missing.
    pub fn open(root: &Path) -> Result<Vault, VaultError> {
        for folder in LAYOUT {
            let path = root.join(folder);
            crate::home::create_private_dir_all(&path).map_err(|error| io("create", &path, error))?;
        }
        let root = std::fs::canonicalize(root).map_err(|error| io("open", root, error))?;
        Ok(Vault { root })
    }

    /// The vault at `root` as it stands, for a reader: nothing is made, and one that is not there
    /// is `NotFound` (looking at a home must not change it, decision D135).
    pub fn open_existing(root: &Path) -> Result<Vault, VaultError> {
        let resolved = match std::fs::canonicalize(root) {
            Ok(resolved) => resolved,
            // An existing link whose target disappeared is a failed read, not an uncreated vault.
            Err(error) if crate::home::missing_entry(root, &error) => {
                return Err(VaultError::NotFound("there is no vault yet".into()));
            }
            Err(error) => return Err(io("open", root, error)),
        };
        let metadata = std::fs::metadata(&resolved).map_err(|e| io("open", root, e))?;
        if !metadata.is_dir() {
            return Err(io("open", root, std::io::ErrorKind::NotADirectory.into()));
        }
        Ok(Vault { root: resolved })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `path` as the vault names it: relative, `/`-separated.
    pub fn relative(&self, path: &Path) -> String {
        let relative = path.strip_prefix(&self.root).unwrap_or(path);
        relative.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
    }

    /// The file or folder a vault path names, once it is known to stay inside the vault.
    /// `relative` is taken from the vault's root whether or not it begins with a slash; a path
    /// that spells out the vault's own folder is accepted too. Nothing on the way may be a
    /// symlink, since a link is how a path that looks inside would end up outside.
    pub fn resolve(&self, relative: &str) -> Result<PathBuf, VaultError> {
        let text = relative.trim();
        let given = Path::new(text);
        let inside = given.strip_prefix(&self.root).unwrap_or(given);
        let mut path = self.root.clone();
        for component in inside.components() {
            match component {
                Component::RootDir | Component::CurDir => continue,
                Component::ParentDir => {
                    return Err(VaultError::Refused(format!("{text} leaves the vault (`..` is not followed)")));
                }
                Component::Prefix(_) => {
                    return Err(VaultError::Refused(format!("{text} is not a path inside the vault")));
                }
                Component::Normal(name) => {
                    let name_text = name.to_string_lossy();
                    if name_text.to_ascii_lowercase().starts_with(".index") {
                        return Err(VaultError::Refused(format!(
                            "{name_text} is the vault's own index, which only the harness writes"
                        )));
                    }
                    path.push(name);
                    if let Ok(meta) = std::fs::symlink_metadata(&path)
                        && meta.file_type().is_symlink()
                    {
                        return Err(VaultError::Refused(format!(
                            "{} is a symlink; the vault follows none",
                            self.relative(&path)
                        )));
                    }
                }
            }
        }
        Ok(path)
    }

    /// Follow a historical workspace reference across its archive rename. A missing note in
    /// an active workspace stays missing. Every candidate goes through the usual path checks.
    pub fn stored_path(&self, path: &str) -> Result<String, VaultError> {
        let relative = self.relative(&self.resolve(path)?);
        let Some(suffix) = relative.strip_prefix("10-workspaces/") else {
            return Ok(relative);
        };
        let (workspace, rest) = suffix.split_once('/').unwrap_or((suffix, ""));
        if self
            .resolve(&format!("{WORKSPACES}/{workspace}"))?
            .try_exists()
            .map_err(|e| VaultError::Io(e.to_string()))?
        {
            return Ok(relative);
        }
        let mut found = None;
        let months = match self.list(ARCHIVE) {
            Err(VaultError::NotFound(_)) => return Ok(relative),
            other => other?,
        };
        for month in months.into_iter().filter(|e| e.is_dir) {
            let candidate = format!("{}/{workspace}", month.path);
            if self.resolve(&candidate)?.try_exists().map_err(|e| VaultError::Io(e.to_string()))? {
                if found.is_some() {
                    return Err(VaultError::Refused("ambiguous archived workspace".into()));
                }
                let path = if rest.is_empty() { candidate } else { format!("{candidate}/{rest}") };
                self.resolve(&path)?;
                found = Some(path);
            }
        }
        Ok(found.unwrap_or(relative))
    }

    /// A note's text.
    pub fn read(&self, relative: &str) -> Result<String, VaultError> {
        let path = self.resolve(relative)?;
        let meta = std::fs::metadata(&path).map_err(|error| match absent(&error) {
            true => VaultError::NotFound(format!("no note at {}", self.relative(&path))),
            false => io("read", &path, error),
        })?;
        if meta.is_dir() {
            return Err(VaultError::Refused(format!("{} is a folder; list it instead", self.relative(&path))));
        }
        // Opening a pipe would wait for a writer that never comes.
        if !meta.is_file() {
            return Err(VaultError::Refused(format!("{} is not a file", self.relative(&path))));
        }
        if meta.len() > MAX_NOTE_BYTES as u64 {
            return Err(VaultError::Refused(format!(
                "{} is {} bytes, too large to read whole (an attachment, not a note)",
                self.relative(&path),
                meta.len()
            )));
        }
        let bytes = std::fs::read(&path).map_err(|error| io("read", &path, error))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Write a note, making its folders. Returns the path written, relative to the vault.
    pub fn write(&self, relative: &str, content: &str, mode: WriteMode) -> Result<String, VaultError> {
        let path = self.resolve(relative)?;
        if path == self.root {
            return Err(VaultError::Refused("a note needs a name".into()));
        }
        if path.is_dir() {
            return Err(VaultError::Refused(format!("{} is a folder", self.relative(&path))));
        }
        if let Some(parent) = path.parent() {
            crate::home::create_private_dir_all(parent).map_err(|error| io("create", parent, error))?;
        }
        // Read, changed, and written whole through a draft of its own under the file's write
        // lock: a crash never leaves half a note, and two appends in one process keep both.
        let mut refused = None;
        let written = crate::atomic::update(&path, true, |before| {
            let text = match mode {
                WriteMode::Replace => content.to_string(),
                WriteMode::Append => {
                    let mut existing =
                        before.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default();
                    if !existing.is_empty() && !existing.ends_with('\n') {
                        existing.push('\n');
                    }
                    existing.push_str(content);
                    existing
                }
            };
            if text.len() > MAX_NOTE_BYTES {
                refused = Some(VaultError::Refused(format!(
                    "the note would be {} bytes; split it into notes under {} bytes each",
                    text.len(),
                    MAX_NOTE_BYTES
                )));
                return Ok((None, ()));
            }
            Ok((Some(text.into_bytes()), ()))
        });
        if let Some(refused) = refused {
            return Err(refused);
        }
        written.map_err(|error| io("write", &path, error))?;
        Ok(self.relative(&path))
    }

    /// What is in a folder of the vault (the root without a path), names in order.
    pub fn list(&self, relative: &str) -> Result<Vec<Entry>, VaultError> {
        let dir = self.resolve(relative)?;
        let entries = std::fs::read_dir(&dir).map_err(|error| match absent(&error) {
            true => VaultError::NotFound(format!("no folder at {}", self.relative(&dir))),
            false => io("list", &dir, error),
        })?;
        let mut listed: Vec<Entry> = entries
            .filter_map(Result::ok)
            .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
            .filter_map(|entry| {
                // A symlink someone put here by hand is not followed, and not shown.
                let meta = std::fs::symlink_metadata(entry.path()).ok()?;
                (!meta.file_type().is_symlink()).then(|| Entry {
                    path: self.relative(&entry.path()),
                    is_dir: meta.is_dir(),
                    size: meta.len(),
                })
            })
            .collect();
        listed.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(listed)
    }

    /// Copy `bytes` into the vault's attachments under `name` (its folders removed, so a name
    /// cannot place it elsewhere). An existing attachment of that name is kept and the new one
    /// numbered. Returns the path, relative to the vault.
    pub fn attach(&self, name: &str, bytes: &[u8]) -> Result<String, VaultError> {
        if bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
            return Err(VaultError::Refused(format!("{} bytes is too large to attach", bytes.len())));
        }
        let name = Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let name = name.trim_start_matches('.').to_string();
        if name.is_empty() {
            return Err(VaultError::Refused("an attachment needs a file name".into()));
        }
        let (stem, extension) = match name.rsplit_once('.') {
            Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), format!(".{extension}")),
            _ => (name.clone(), String::new()),
        };
        let mut candidate = format!("{ATTACHMENTS}/{name}");
        let mut number = 1;
        while self.resolve(&candidate)?.exists() {
            number += 1;
            candidate = format!("{ATTACHMENTS}/{stem}-{number}{extension}");
        }
        let path = self.resolve(&candidate)?;
        crate::atomic::write_private(&path, bytes).map_err(|error| io("write", &path, error))?;
        Ok(candidate)
    }

    /// An attachment's bytes, whole, when it is at most `max_bytes` (decision D141). Only a file
    /// directly in `attachments/` is read, as `attach` names it (`attachments/<name>`), whoever
    /// gives the path: a client of the board, a channel, or a model. Nothing else of the vault,
    /// no `..`, no absolute path, no symlink, nothing but a regular file.
    pub fn read_attachment(&self, relative: &str, max_bytes: u64) -> Result<Vec<u8>, VaultError> {
        use std::io::Read;
        let (mut file, size, path) = self.open_attachment(relative)?;
        if size > max_bytes {
            return Err(VaultError::Refused(format!(
                "{relative} is {size} bytes, more than the {max_bytes} it may be"
            )));
        }
        let mut bytes = Vec::with_capacity(size as usize);
        // Counted as it is read: the file may have grown since it was looked at.
        (&mut file).take(max_bytes + 1).read_to_end(&mut bytes).map_err(|error| io("read", &path, error))?;
        if bytes.len() as u64 > max_bytes {
            return Err(VaultError::Refused(format!("{relative} grew past the {max_bytes} bytes it may be")));
        }
        Ok(bytes)
    }

    /// The first `head` bytes of an attachment, and its whole size: enough to tell what it is
    /// without reading all of it. Confined as `read_attachment` is.
    pub fn attachment_head(&self, relative: &str, head: usize) -> Result<(Vec<u8>, u64), VaultError> {
        use std::io::Read;
        let (file, size, path) = self.open_attachment(relative)?;
        let mut bytes = Vec::with_capacity(head.min(size as usize));
        file.take(head as u64).read_to_end(&mut bytes).map_err(|error| io("read", &path, error))?;
        Ok((bytes, size))
    }

    /// An attachment opened for reading, with its size and where it is. The path is checked by
    /// its text before anything is opened, and the file opened without following a link, then
    /// looked at by the handle, so what is read is what was checked.
    fn open_attachment(&self, relative: &str) -> Result<(std::fs::File, u64, PathBuf), VaultError> {
        use std::os::unix::fs::OpenOptionsExt;
        let name = attachment_name(relative)?;
        let path = self.root.join(ATTACHMENTS).join(name);
        let missing = || VaultError::NotFound(format!("no attachment at {relative}"));
        // The folder itself must be the vault's own, not a link elsewhere.
        match std::fs::symlink_metadata(self.root.join(ATTACHMENTS)) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(VaultError::Refused(format!("{ATTACHMENTS}/ is not a folder of the vault"))),
            Err(error) if absent(&error) => return Err(missing()),
            Err(error) => return Err(io("open", &path, error)),
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|error| match error.raw_os_error() {
                Some(libc::ELOOP) => VaultError::Refused(format!("{relative} is a symlink; the vault follows none")),
                _ if absent(&error) => missing(),
                _ => io("open", &path, error),
            })?;
        let meta = file.metadata().map_err(|error| io("read", &path, error))?;
        if !meta.is_file() {
            return Err(VaultError::Refused(format!("{relative} is not a file")));
        }
        Ok((file, meta.len(), path))
    }

    /// Move a workspace (a folder under `10-workspaces`) into the archive, under the month
    /// `month` names (`YYYY-MM`). Returns where it went, relative to the vault.
    pub fn archive(&self, workspace: &str, month: &str) -> Result<String, VaultError> {
        let name = workspace.trim().trim_matches('/');
        let name = name.strip_prefix(&format!("{WORKSPACES}/")).unwrap_or(name);
        if name.is_empty() || name.contains('/') {
            return Err(VaultError::Refused(format!("{workspace} is not a workspace under {WORKSPACES}/")));
        }
        if month.len() != 7 || !month.chars().all(|c| c.is_ascii_digit() || c == '-') {
            return Err(VaultError::Refused(format!("{month} is not a month (YYYY-MM)")));
        }
        let from = self.resolve(&format!("{WORKSPACES}/{name}"))?;
        if !from.is_dir() {
            return Err(VaultError::NotFound(format!("no workspace {name} under {WORKSPACES}/")));
        }
        let target = format!("{ARCHIVE}/{month}/{name}");
        let to = self.resolve(&target)?;
        if to.exists() {
            return Err(VaultError::Refused(format!("{target} is already in the archive")));
        }
        if let Some(parent) = to.parent() {
            crate::home::create_private_dir_all(parent).map_err(|error| io("create", parent, error))?;
        }
        std::fs::rename(&from, &to).map_err(|error| io("archive", &from, error))?;
        Ok(target)
    }

    /// Every Markdown note in the vault, relative paths in order. Dot files, the index, and
    /// symlinks are passed over.
    pub fn notes(&self) -> Vec<String> {
        self.note_files("").into_iter().map(|note| note.path).collect()
    }

    /// Every Markdown note under `folder` (the whole vault when empty), with when it last changed,
    /// by path: the one listing of notes, whoever shows them. A folder that is not there has none.
    pub fn note_files(&self, folder: &str) -> Vec<NoteFile> {
        self.try_note_files(folder).unwrap_or_default()
    }

    /// A failed enumeration cannot prove a previously indexed note was removed.
    pub fn try_note_files(&self, folder: &str) -> Result<Vec<NoteFile>, VaultError> {
        let mut found = Vec::new();
        self.walk_notes(
            folder,
            |_, _| {},
            |path, meta| found.push(NoteFile { path: self.relative(path), modified: meta.modified().ok() }),
        )?;
        found.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(found)
    }

    /// The one walk of the vault's notes (`try_note_files` and the index's reconcile share it):
    /// every folder under `folder` is handed to `on_dir` with its metadata taken *before* it is
    /// read, so a change made while it is read moves its stamp past the one handed over; every
    /// regular `.md` file to `on_note` with the metadata the listing already took, so a caller
    /// never needs to stat a note again. Dot entries and symlinks are passed over, and any
    /// failure ends the walk: a partial listing proves nothing gone.
    pub(crate) fn walk_notes(
        &self,
        folder: &str,
        mut on_dir: impl FnMut(&Path, &std::fs::Metadata),
        mut on_note: impl FnMut(&Path, std::fs::Metadata),
    ) -> Result<(), VaultError> {
        let start = self.resolve(folder)?;
        let failed = |dir: &Path, error: std::io::Error| {
            // A named browse folder may never have been created. A failed traversal remains an error.
            if !folder.is_empty() && dir == start && crate::home::missing_entry(dir, &error) {
                VaultError::NotFound(format!("no folder at {}", self.relative(dir)))
            } else {
                io("list", dir, error)
            }
        };
        let first = std::fs::symlink_metadata(&start).map_err(|error| failed(&start, error))?;
        let mut pending = vec![(start.clone(), first)];
        while let Some((dir, meta)) = pending.pop() {
            on_dir(&dir, &meta);
            let entries = std::fs::read_dir(&dir).map_err(|error| failed(&dir, error))?;
            for entry in entries {
                let entry = entry.map_err(|e| io("list", &dir, e))?;
                if entry.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                let path = entry.path();
                let meta = std::fs::symlink_metadata(&path).map_err(|e| io("stat", &path, e))?;
                if meta.is_dir() {
                    pending.push((path, meta));
                } else if meta.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("md")) {
                    on_note(&path, meta);
                }
            }
        }
        Ok(())
    }
}

/// A folder name from free text: lowercase letters, digits, and single hyphens, at most 48
/// characters; other scripts are kept as they are (a Chinese title stays readable).
pub fn slug(text: &str) -> String {
    let mut slug = String::new();
    for c in text.trim().chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.chars().count() >= 48 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() { "note".to_string() } else { slug }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(&dir.path().join("vault")).unwrap();
        (dir, vault)
    }

    /// Appends to one note from many threads keep every line, and leave no draft beside it.
    #[test]
    fn concurrent_appends_to_a_note_lose_none() {
        let (_dir, vault) = vault();
        let vault = std::sync::Arc::new(vault);
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let vault = vault.clone();
                std::thread::spawn(move || {
                    for m in 0..10 {
                        vault.write("00-inbox/log.md", &format!("{n}-{m}"), WriteMode::Append).unwrap();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|thread| thread.join().unwrap());
        assert_eq!(vault.read("00-inbox/log.md").unwrap().lines().count(), 80);
        let left: Vec<_> = std::fs::read_dir(vault.root().join("00-inbox")).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "no draft left");
        // A note past the limit is refused and the note is kept as it was.
        let big = "x".repeat(MAX_NOTE_BYTES);
        assert!(matches!(vault.write("00-inbox/log.md", &big, WriteMode::Append), Err(VaultError::Refused(_))));
        assert_eq!(vault.read("00-inbox/log.md").unwrap().lines().count(), 80);
    }

    #[test]
    fn the_layout_is_made_and_notes_are_written_read_and_listed() {
        let (_dir, vault) = vault();
        for folder in LAYOUT {
            assert!(vault.root().join(folder).is_dir(), "{folder}");
        }
        let written = vault.write("30-entities/atlas.md", "# Atlas\n", WriteMode::Replace).unwrap();
        assert_eq!(written, "30-entities/atlas.md");
        vault.write("/30-entities/atlas.md", "More.", WriteMode::Append).unwrap();
        assert_eq!(vault.read("30-entities/atlas.md").unwrap(), "# Atlas\nMore.");
        // The vault's own folder spelled out is the same note.
        let spelled = vault.root().join("30-entities/atlas.md").display().to_string();
        assert_eq!(vault.read(&spelled).unwrap(), "# Atlas\nMore.");
        let listed = vault.list("30-entities").unwrap();
        assert_eq!(listed.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["30-entities/atlas.md"]);
        assert_eq!(vault.notes(), ["30-entities/atlas.md"]);
        assert!(matches!(vault.read("30-entities/none.md"), Err(VaultError::NotFound(_))));
    }

    #[test]
    fn no_path_leaves_the_vault_or_touches_its_index() {
        let (dir, vault) = vault();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        for path in [
            "../outside/secret.txt",
            "00-inbox/../../outside/secret.txt",
            ".index.jsonl",
            ".INDEX.jsonl",
            "a/.index.tmp",
        ] {
            assert!(matches!(vault.read(path), Err(VaultError::Refused(_))), "{path}");
            assert!(matches!(vault.write(path, "x", WriteMode::Replace), Err(VaultError::Refused(_))), "{path}");
        }
        // An absolute path elsewhere is read as a path inside the vault, where it does not exist.
        let elsewhere = outside.join("secret.txt").display().to_string();
        assert!(vault.read(&elsewhere).is_err());
        assert!(!vault.read(&elsewhere).is_ok_and(|text| text.contains("secret")));

        // A symlink inside the vault, to a file or a folder outside, is never followed.
        std::os::unix::fs::symlink(outside.join("secret.txt"), vault.root().join("00-inbox/door.md")).unwrap();
        std::os::unix::fs::symlink(&outside, vault.root().join("00-inbox/way-out")).unwrap();
        assert!(matches!(vault.read("00-inbox/door.md"), Err(VaultError::Refused(_))));
        assert!(matches!(
            vault.write("00-inbox/way-out/planted.md", "x", WriteMode::Replace),
            Err(VaultError::Refused(_))
        ));
        assert!(!outside.join("planted.md").exists());
        assert!(vault.list("00-inbox").unwrap().is_empty(), "links are not listed");
        assert!(vault.notes().is_empty(), "nor indexed");
    }

    /// An attachment is read back only from `attachments/` as `attach` names it (decision D141):
    /// no other folder of the vault, no `..`, no absolute path, no link, no folder, and nothing
    /// over the bound.
    #[test]
    fn an_attachment_is_read_back_only_from_its_own_folder() {
        let (dir, vault) = vault();
        let path = vault.attach("shot.png", b"\x89PNG-bytes").unwrap();
        assert_eq!(vault.read_attachment(&path, 1024).unwrap(), b"\x89PNG-bytes");
        assert_eq!(vault.attachment_head(&path, 4).unwrap(), (b"\x89PNG".to_vec(), 10));
        assert!(matches!(vault.read_attachment(&path, 4), Err(VaultError::Refused(_))), "over the bound");
        assert!(matches!(vault.read_attachment("attachments/none.png", 1024), Err(VaultError::NotFound(_))));

        vault.write("00-inbox/note.md", "private", WriteMode::Replace).unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        let absolute = vault.root().join(&path).display().to_string();
        for refused in [
            "00-inbox/note.md",
            "attachments/../00-inbox/note.md",
            "attachments/../../outside/secret.txt",
            "/attachments/shot.png",
            absolute.as_str(),
            "./attachments/shot.png",
            "attachments/",
            "attachments",
            "attachments/.hidden",
            "attachments/a/b.png",
            "attachments\\shot.png",
            "",
        ] {
            assert!(matches!(vault.read_attachment(refused, 1 << 20), Err(VaultError::Refused(_))), "{refused:?}");
            assert!(matches!(vault.attachment_head(refused, 8), Err(VaultError::Refused(_))), "{refused:?}");
        }

        // A link put into the folder by hand is not followed, nor is a folder read.
        std::os::unix::fs::symlink(outside.join("secret.txt"), vault.root().join("attachments/door.txt")).unwrap();
        assert!(matches!(vault.read_attachment("attachments/door.txt", 1 << 20), Err(VaultError::Refused(_))));
        std::fs::create_dir(vault.root().join("attachments/folder")).unwrap();
        assert!(matches!(vault.read_attachment("attachments/folder", 1 << 20), Err(VaultError::Refused(_))));
    }

    #[test]
    fn attachments_keep_their_names_apart_and_workspaces_move_to_the_archive() {
        let (_dir, vault) = vault();
        assert_eq!(vault.attach("../../shot.png", b"one").unwrap(), "attachments/shot.png");
        assert_eq!(vault.attach("shot.png", b"two").unwrap(), "attachments/shot-2.png");
        assert_eq!(std::fs::read(vault.root().join("attachments/shot.png")).unwrap(), b"one");

        vault.write("10-workspaces/261119-atlas/findings.md", "# Findings\n", WriteMode::Replace).unwrap();
        let archived = vault.archive("10-workspaces/261119-atlas", "2026-11").unwrap();
        assert_eq!(archived, "90-archive/2026-11/261119-atlas");
        assert!(vault.read("90-archive/2026-11/261119-atlas/findings.md").is_ok());
        assert!(matches!(vault.archive("261119-atlas", "2026-11"), Err(VaultError::NotFound(_))));
        assert!(matches!(vault.archive("../30-entities", "2026-11"), Err(VaultError::Refused(_))));
        assert_eq!(slug("Fix the Atlas deploy (v2)!"), "fix-the-atlas-deploy-v2");
        assert_eq!(slug("   "), "note");
    }

    /// A reader opens the vault as it stands: a home without one stays without one, and what is
    /// not there is told apart from what may not be read.
    #[test]
    fn an_existing_vault_is_opened_for_reading_and_never_made() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        assert!(matches!(Vault::open_existing(&root), Err(VaultError::NotFound(_))));
        assert!(!root.exists(), "looking made nothing");
        std::fs::create_dir(&root).unwrap();
        let vault = Vault::open_existing(&root).unwrap();
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0, "nor its layout");
        assert!(vault.note_files("10-workspaces").is_empty());
        std::fs::create_dir_all(root.join("10-workspaces/t/deep/er/still/more")).unwrap();
        std::fs::write(root.join("10-workspaces/t/deep/er/still/more/note.md"), "deep").unwrap();
        std::fs::write(root.join("10-workspaces/t/data.csv"), "1").unwrap();
        std::fs::write(root.join("top.md"), "top").unwrap();
        let notes = vault.note_files("10-workspaces");
        assert_eq!(
            notes.iter().map(|n| n.path.as_str()).collect::<Vec<_>>(),
            ["10-workspaces/t/deep/er/still/more/note.md"]
        );
        assert!(notes[0].modified.is_some());
        assert_eq!(vault.notes().len(), 2);
        assert!(vault.note_files("../elsewhere").is_empty());
        assert!(matches!(vault.read("top.md/below.md"), Err(VaultError::NotFound(_))));
        assert!(matches!(vault.read("10-workspaces"), Err(VaultError::Refused(_))));
        // A note that is there and cannot be read is a failure, not a missing note.
        use std::os::unix::fs::PermissionsExt;
        let lock = |mode| std::fs::set_permissions(root.join("10-workspaces/t"), PermissionsExt::from_mode(mode));
        lock(0o000).unwrap();
        let closed = vault.read("10-workspaces/t/deep/er/still/more/note.md");
        lock(0o700).unwrap();
        // Root reads whatever the mode says.
        assert!(matches!(closed, Err(VaultError::Io(_)) | Ok(_)), "{closed:?}");
    }

    /// Notes, attachments, the index, and the folders made for them are the user's alone.
    #[test]
    fn what_the_vault_writes_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, vault) = vault();
        vault.write("10-workspaces/new/note.md", "private", WriteMode::Replace).unwrap();
        vault.write("10-workspaces/new/note.md", "more", WriteMode::Append).unwrap();
        vault.attach("shot.png", b"one").unwrap();
        crate::index::VaultIndex::open(&vault).unwrap();
        let mode = |path: &str| std::fs::metadata(vault.root().join(path)).unwrap().permissions().mode() & 0o777;
        for file in ["10-workspaces/new/note.md", "attachments/shot.png", crate::index::INDEX_FILE] {
            assert_eq!(mode(file), 0o600, "{file}");
        }
        for folder in ["", "00-inbox", "10-workspaces/new"] {
            assert_eq!(mode(folder), 0o700, "{folder}");
        }
    }
}
