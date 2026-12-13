//! The hub's state (decision D95): everything in the NyPi home except what belongs to one
//! machine, as it moves to a standby copy on a personal node and, in a move, becomes the new
//! hub's home.
//!
//! Carried: the settings, models, keys of the model providers, the context and goals files,
//! sessions, the planes' logs, the stores, the vault, the audit log, reflections, the register of
//! machines and browsers, the hub key, the secret store with its master key, and every env file
//! the settings name (one outside the NyPi home goes as `env/<name>`). Not carried: `run/`,
//! `logs/`, `bin/`, `models/`, `node/`, `standby/`, `diverged/`, `relay/`, the machine's own key,
//! and `instance.json`.
//!
//! A copy is brought up to date by differences: an append-only `.jsonl` file by the bytes after
//! the length the copy has (only when it is still the file the copy was made from: the same
//! inode, ending where the copy ends in the same bytes, or a prefix with the copy's SHA-256), any
//! other file whole when its length or SHA-256 differs, and files gone are deleted. The rebuildable
//! vault index and its SQLite sidecars stay on the machine. The copy applies a
//! batch only when every file checks out.

use anyhow::Context as _;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use nypi_vault::home::{Paths, expand_home, real_path};

use crate::MeshSettings;
use serde::{Deserialize, Serialize};

/// Top-level names of the NyPi home that belong to one machine.
const NOT_CARRIED: &[&str] = &[
    "run",
    "logs",
    "bin",
    "models",
    "node",
    "standby",
    "diverged",
    "relay",
    "device-id.key",
    "interface-id.key",
    "instance.json",
    "secrets.key",
];
/// The master key, carried as an entry of its own (it may live in the keychain, not a file).
pub const MASTER_KEY: &str = "@master-key";
/// Where each env file from outside the hub's home went, carried as an entry of its own.
pub const ENV_MAP: &str = "@env-map";
/// Files kept in place when a hub steps down: the machine needs them to run as a node.
const KEPT_ON_STEP_DOWN: &[&str] = &["settings.json", "models.json", "auth.json"];

/// What a copy has of one file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileState {
    pub size: u64,
    pub sha: String,
}

/// What a standby copy holds, as `standby/manifest.json` keeps it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Manifest {
    pub epoch: u64,
    /// When the last batch was applied.
    pub at: String,
    /// Source's digest of the sorted file inventory. Older manifests acquire it on sync.
    pub digest: String,
    pub files: BTreeMap<String, FileState>,
}

/// One file of the hub's state: where it is carried to, and where it is read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Carried {
    pub path: String,
    pub source: PathBuf,
}

pub fn sha(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Length-prefixing names and hashes makes the digest independent of JSON formatting.
fn manifest_digest(files: &BTreeMap<String, FileState>) -> String {
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for (name, state) in files {
        digest.update(&(name.len() as u64).to_be_bytes());
        digest.update(name.as_bytes());
        digest.update(&state.size.to_be_bytes());
        digest.update(&(state.sha.len() as u64).to_be_bytes());
        digest.update(state.sha.as_bytes());
    }
    hex(digest.finish().as_ref())
}

/// Source enumeration skips machine-local files. Verification enumerates the entire copy,
/// including unexpected entries, so a manifest cannot conceal extra files or symbolic links.
fn walk(root: &Path, at: &Path, source: bool, out: &mut Vec<Carried>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(at).with_context(|| format!("cannot enumerate {}", at.display()))? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("non-UTF-8 state filename"))?;
        if source
            && ((at == root && NOT_CARRIED.contains(&name.as_str()))
                || (at == root.join("vault")
                    && matches!(
                        name.as_str(),
                        ".index.sqlite"
                            | ".index.sqlite-wal"
                            | ".index.sqlite-shm"
                            | ".index.sqlite-journal"
                            | ".index.jsonl"
                    ))
                || name.ends_with(".lock")
                || name.ends_with(".tmp")
                || name.ends_with(".sock"))
        {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(root, &path, source, out)?;
        } else if kind.is_file() {
            let relative = path.strip_prefix(root)?.to_str().context("non-UTF-8 state path")?.to_owned();
            anyhow::ensure!(relative != MASTER_KEY && relative != ENV_MAP, "reserved state path {relative}");
            out.push(Carried { path: relative, source: path });
        } else if !source {
            anyhow::bail!("unexpected non-file in the standby copy: {}", path.display());
        }
    }
    Ok(())
}

/// Env files the settings name outside the NyPi home, and the name each is carried under.
fn outside_env_files(paths: &Paths, settings: &MeshSettings) -> anyhow::Result<Vec<(String, String)>> {
    let home = real_path(&paths.home);
    let mut taken: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for named in &settings.env_files {
        let file = expand_home(named);
        // A missing optional env file is normal. Any other metadata error aborts the batch.
        if real_path(&file).starts_with(&home) || !file.try_exists()? {
            continue;
        }
        anyhow::ensure!(std::fs::metadata(&file)?.is_file(), "configured env file is not a file");
        let base = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "env".into());
        let mut name = base.clone();
        let mut n = 2;
        while taken.contains(&name) {
            name = format!("{n}-{base}");
            n += 1;
        }
        taken.push(name.clone());
        out.push((named.clone(), format!("env/{name}")));
    }
    Ok(out)
}

/// Every file of the hub's state now.
pub fn carried(paths: &Paths, settings: &MeshSettings) -> anyhow::Result<Vec<Carried>> {
    carried_with_env(paths, &outside_env_files(paths, settings)?)
}

/// Use the same mapping for file contents and the settings the receiver will rewrite.
fn carried_with_env(paths: &Paths, env: &[(String, String)]) -> anyhow::Result<Vec<Carried>> {
    let mut out = Vec::new();
    walk(&paths.home, &paths.home, true, &mut out)?;
    for (named, path) in env {
        out.retain(|carried| &carried.path != path);
        out.push(Carried { path: path.clone(), source: expand_home(named) });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// What to send to bring a copy that has `have` up to the hub's state now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Change {
    /// Bytes to put after the copy's `offset` bytes.
    Append {
        offset: u64,
    },
    /// The whole file.
    Whole,
    Delete,
}

/// One entry of a batch, as its header line says it; the bytes follow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub path: String,
    #[serde(flatten)]
    pub change: Change,
    /// The file's size and SHA-256 once applied.
    pub size: u64,
    pub sha: String,
    /// How many bytes follow the header.
    pub bytes: u64,
}

/// One entry and its bytes.
pub struct Piece {
    pub entry: Entry,
    pub bytes: Vec<u8>,
}

/// A complete source inventory and all changes to reach it, constructed before sending a header.
pub struct Batch {
    pub digest: String,
    pub pieces: Vec<Piece>,
}

/// The differences between the hub's state now and a copy that has `have`. The master key and
/// the map of env files come as entries of their own, only when they changed too.
pub fn difference(paths: &Paths, settings: &MeshSettings, have: &Manifest) -> anyhow::Result<Batch> {
    difference_cached(paths, settings, have, &mut StateCache::default())
}

/// What the hub knew of a file when it last sent it (decision D99): its length, time, and inode,
/// its SHA-256, and, for a log, the digest so far and its last bytes, so that a tail is hashed on
/// from where it was, and only when the file still ends there in the same bytes.
#[derive(Clone)]
pub struct CachedFile {
    pub len: u64,
    pub modified: std::time::SystemTime,
    pub sha: String,
    inode: u64,
    digest: Option<ring::digest::Context>,
    /// The last bytes (up to `FINGERPRINT`) before `len`.
    tail: Vec<u8>,
}

/// How much of a log's end is remembered, to tell an append from a file written anew.
const FINGERPRINT: usize = 64;

/// Canonical JSONL files can transfer by tail after their prefix has been proved.
fn append_only(path: &str) -> bool {
    path.ends_with(".jsonl")
}

fn inode_of(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

fn fingerprint(bytes: &[u8]) -> Vec<u8> {
    bytes[bytes.len().saturating_sub(FINGERPRINT)..].to_vec()
}

/// What the hub keeps between a copy's batches, so a batch reads only what changed.
#[derive(Default)]
pub struct StateCache {
    files: std::collections::HashMap<PathBuf, CachedFile>,
    /// Files read whole, and tails read, since the cache was made: what a test counts.
    pub whole_reads: u64,
    pub tail_reads: u64,
}

fn hash(bytes: &[u8]) -> (String, ring::digest::Context) {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    context.update(bytes);
    (hex(context.clone().finish().as_ref()), context)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The bytes of `file` after `known.len`, when it is still the file `known` describes: the same
/// inode, and the bytes just before `known.len` still the ones it ended in. None when it was
/// replaced or written anew (then it is read whole).
fn tail_of(handle: &mut std::fs::File, known: &CachedFile) -> io::Result<Option<Vec<u8>>> {
    use std::io::SeekFrom;
    let from = known.len - known.tail.len() as u64;
    handle.seek(SeekFrom::Start(from))?;
    let mut read = Vec::new();
    handle.read_to_end(&mut read)?;
    if read.len() < known.tail.len() || read[..known.tail.len()] != known.tail[..] {
        return Ok(None);
    }
    Ok(Some(read.split_off(known.tail.len())))
}

/// `difference`, with what the hub knew of each file from its last batch (decision D99): a file
/// whose length and time are as they were, and which the copy has as the hub sent it, is not
/// read at all; a log that only grew since is read from where the copy ends, its SHA-256 hashed
/// on from the digest kept, never from the start again.
pub fn difference_cached(
    paths: &Paths,
    settings: &MeshSettings,
    have: &Manifest,
    cache: &mut StateCache,
) -> anyhow::Result<Batch> {
    let mut pieces = Vec::new();
    let mut present = BTreeMap::new();
    let put = |pieces: &mut Vec<Piece>, path: &str, change: Change, size: u64, sha: String, bytes: Vec<u8>| {
        let entry = Entry { path: path.to_string(), change, size, sha, bytes: bytes.len() as u64 };
        pieces.push(Piece { entry, bytes });
    };
    let env = outside_env_files(paths, settings)?;
    for file in carried_with_env(paths, &env)? {
        // Even a cache hit requires a readable regular file. Opening once ties the metadata
        // and both digest paths to the same inode across a concurrent replacement.
        let mut handle = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&file.source)
            .with_context(|| format!("cannot open {}", file.source.display()))?;
        let meta = handle.metadata()?;
        anyhow::ensure!(meta.is_file(), "state entry is no longer a regular file: {}", file.path);
        let (len, modified, inode) = (meta.len(), meta.modified()?, inode_of(&meta));
        let held = have.files.get(&file.path);
        let known = cache.files.get(&file.source).cloned();
        let copy_has_known =
            |known: &CachedFile| held.is_some_and(|held| held.size == known.len && held.sha == known.sha);
        if let Some(known) = &known
            && known.len == len
            && known.modified == modified
            && known.inode == inode
            && copy_has_known(known)
        {
            present.insert(file.path.clone(), FileState { size: len, sha: known.sha.clone() });
            continue;
        }
        let log = append_only(&file.path);
        if log
            && let Some(known) =
                known.as_ref().filter(|known| copy_has_known(known) && inode == known.inode && len > known.len)
            && let Some(mut digest) = known.digest.clone()
            && let Some(tail) = tail_of(&mut handle, known)?
        {
            cache.tail_reads += 1;
            digest.update(&tail);
            let sha = hex(digest.clone().finish().as_ref());
            let size = known.len + tail.len() as u64;
            let mut last = known.tail.clone();
            last.extend_from_slice(&tail);
            cache.files.insert(
                file.source.clone(),
                CachedFile {
                    len: size,
                    modified,
                    sha: sha.clone(),
                    inode,
                    digest: Some(digest),
                    tail: fingerprint(&last),
                },
            );
            present.insert(file.path.clone(), FileState { size, sha: sha.clone() });
            put(&mut pieces, &file.path, Change::Append { offset: known.len }, size, sha, tail);
            continue;
        }
        handle.rewind()?;
        let mut bytes = Vec::new();
        handle.read_to_end(&mut bytes).with_context(|| format!("cannot read {}", file.source.display()))?;
        cache.whole_reads += 1;
        let (sha, digest) = hash(&bytes);
        let size = bytes.len() as u64;
        cache.files.insert(
            file.source.clone(),
            CachedFile {
                len: size,
                modified,
                sha: sha.clone(),
                inode,
                digest: log.then_some(digest),
                tail: if log { fingerprint(&bytes) } else { Vec::new() },
            },
        );
        present.insert(file.path.clone(), FileState { size, sha: sha.clone() });
        if held.is_some_and(|held| held.size == size && held.sha == sha) {
            continue;
        }
        let tail = held.filter(|held| log && held.size < size && self::sha(&bytes[..held.size as usize]) == held.sha);
        match tail {
            Some(held) => {
                let offset = held.size;
                put(&mut pieces, &file.path, Change::Append { offset }, size, sha, bytes[offset as usize..].to_vec())
            }
            None => put(&mut pieces, &file.path, Change::Whole, size, sha, bytes),
        }
    }
    let mut small: Vec<(String, Vec<u8>)> = Vec::new();
    if present.contains_key("secrets.enc") {
        let key = nypi_vault::secrets::master_key(&paths.home)?;
        small.push((MASTER_KEY.into(), nypi_vault::secrets::key_to_hex(&key).into_bytes()));
    }
    let env_map: Vec<serde_json::Value> =
        env.into_iter().map(|(named, path)| serde_json::json!({ "original": named, "copy": path })).collect();
    small.push((ENV_MAP.into(), serde_json::to_vec(&env_map)?));
    for (path, bytes) in small {
        let state = FileState { size: bytes.len() as u64, sha: sha(&bytes) };
        present.insert(path.clone(), state.clone());
        if have.files.get(&path) != Some(&state) {
            put(&mut pieces, &path, Change::Whole, state.size, state.sha, bytes);
        }
    }
    for path in have.files.keys().filter(|path| !present.contains_key(*path)) {
        put(&mut pieces, path, Change::Delete, 0, String::new(), Vec::new());
    }
    Ok(Batch { digest: manifest_digest(&present), pieces })
}

/// A file's new bytes, and whether they go after what it has.
type Ready = (Vec<u8>, bool);

/// The standby copy on this machine.
pub struct Standby {
    root: PathBuf,
}

/// A path a batch names is taken only when it stays inside the copy.
fn plain(path: &str) -> Option<&str> {
    let ok = !path.is_empty()
        && !path.starts_with('/')
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..");
    ok.then_some(path)
}

/// An atomic file write syncs the bytes. A prepared copy or installed home must also keep
/// every directory entry through a restart, including newly created ancestors.
#[derive(Default)]
struct ChangedDirs(BTreeSet<PathBuf>);

impl ChangedDirs {
    fn record(&mut self, root: &Path, file: &Path) {
        self.0.extend(file.ancestors().skip(1).take_while(|dir| dir.starts_with(root)).map(Path::to_owned));
    }

    /// A folder removed since it was recorded is not synced itself: its parent, recorded with
    /// it, keeps the removal.
    fn removed(&mut self, dir: &Path) {
        self.0.remove(dir);
    }

    fn sync(self) -> io::Result<()> {
        for dir in self.0.into_iter().rev() {
            std::fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    }
}

/// Whether a name is a draft an interrupted whole-file write left behind: `nypi_vault::atomic`
/// writes `.<name>.<unique>.tmp` beside its target and renames it into place, so a crash before
/// the rename leaves one. The hub's own walk never carries such a name.
fn draft(name: &str) -> bool {
    name.ends_with(".tmp")
}

/// Whether `rmdir` failed only because the folder still holds something.
fn still_holds(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::DirectoryNotEmpty
        || matches!(error.raw_os_error(), Some(code) if code == libc::ENOTEMPTY || code == libc::EEXIST)
}

/// Local remnants, including links in an old node home, cannot redirect an install or append.
fn check_destination(root: &Path, file: &Path) -> io::Result<()> {
    for path in file.ancestors().take_while(|at| at.starts_with(root) && *at != root) {
        match path.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => return Err(io::Error::other("state destination contains a symlink")),
            Ok(_) => {}
            // Not there, or not there yet: an ancestor is still a file that this batch deletes
            // before it writes (`foo` -> `foo/bar`). That ancestor is looked at in its own turn.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

impl Standby {
    pub fn at(paths: &Paths) -> Standby {
        Standby { root: paths.standby() }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn file(&self, path: &str) -> Option<PathBuf> {
        match path {
            MASTER_KEY => Some(self.root.join("master.key")),
            ENV_MAP => Some(self.root.join("env-map.json")),
            path => plain(path)
                .filter(|name| !NOT_CARRIED.contains(&name.split('/').next().unwrap_or("")))
                .map(|path| self.home().join(path)),
        }
    }

    pub fn manifest(&self) -> io::Result<Manifest> {
        match std::fs::read(self.root.join("manifest.json")) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Manifest::default()),
            Err(error) => Err(error),
        }
    }

    /// Rebuild the inventory from disk, including the key and the env mapping. A stored
    /// manifest by itself says nothing about a file lost or modified since the last batch.
    /// Drafts of interrupted writes are swept first (`sweep`): the caller holds the copy lock.
    pub fn verify(&self, expected: &str) -> anyhow::Result<Manifest> {
        let manifest = self.manifest()?;
        self.sweep(&manifest)?;
        anyhow::ensure!(
            expected == manifest.digest && expected == manifest_digest(&manifest.files),
            "standby manifest digest mismatch"
        );
        anyhow::ensure!(self.disk_files()? == manifest.files, "standby files differ from the source manifest");
        Ok(manifest)
    }

    /// A failed receive may have left some valid bytes on disk. Advertise those as the next
    /// incremental base. Only a batch from the hub can restore their qualification for promotion.
    /// A copy whose `home/` was never made (its first batch refused) holds no file, which is no
    /// error. The caller holds the copy lock.
    pub(crate) fn reconcile(&self) -> anyhow::Result<()> {
        let mut manifest = self.manifest()?;
        self.sweep(&manifest)?;
        let files = self.disk_files()?;
        if files != manifest.files {
            manifest.files = files;
            manifest.digest.clear();
            self.save(&manifest)?;
        }
        Ok(())
    }

    /// What the copy is to be advertised as (`have`), under the copy lock. Drafts are swept, and
    /// when the names or sizes on disk differ from the manifest (a batch that crashed after
    /// writing some files and before its manifest, an orphan that no `Delete` would ever name)
    /// the manifest is rebuilt from disk, its digest cleared, so the hub's next batch deletes
    /// what it does not have and replaces what differs. Otherwise such a file would stay, and
    /// fail every later verification, a `--force` takeover's included. Names and sizes are
    /// compared without reading any file; a same-size change is told by its SHA-256 the next
    /// time the hub compares, as before.
    pub(crate) fn advertised(&self) -> anyhow::Result<Manifest> {
        let manifest = self.manifest()?;
        self.sweep(&manifest)?;
        if self.drifted(&manifest)? {
            self.reconcile()?;
            return Ok(self.manifest()?);
        }
        Ok(manifest)
    }

    /// Whether a move's install began and has not ended: its journal is in the copy, and the copy
    /// is the source it installs from, so no batch may change it.
    pub(crate) fn installing(&self) -> io::Result<bool> {
        self.root.join("install.json").try_exists()
    }

    /// Drop the install journal of a move that was superseded before it finished, so the copy
    /// takes batches again and a later promotion plans afresh: an old journal saying its originals
    /// were moved aside would have the next one install over this node's current files. Only the
    /// caller that clears that move's `pending.json` may call it (under the copy lock); a journal
    /// with no planned move beside it is an interrupted `--force`, retried from it as it stands.
    pub(crate) fn abandon_install(&self) -> io::Result<()> {
        match std::fs::remove_file(self.root.join("install.json")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
            Ok(()) => std::fs::File::open(&self.root)?.sync_all(),
        }
    }

    /// Remove the drafts interrupted whole-file writes left in the copy: `*.tmp` files in the
    /// standby folder, and in `home/` those the manifest does not name (an env file outside the
    /// hub's home may be carried as `env/<name>.tmp`, and stays). Fail-closed: a draft name on
    /// anything but a regular file, and anything in `home/` that is neither a folder nor a
    /// regular file, is an error, never followed or passed over (as `walk` treats it). The
    /// caller holds the copy lock, so no write of this machine's is under way.
    pub(crate) fn sweep(&self, manifest: &Manifest) -> anyhow::Result<usize> {
        match self.root.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => anyhow::bail!("invalid standby folder: {}", self.root.display()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        }
        let mut dirs = ChangedDirs::default();
        let mut removed = 0;
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_name().to_str().is_some_and(draft) {
                continue;
            }
            let path = entry.path();
            anyhow::ensure!(
                entry.file_type()?.is_file(),
                "unexpected non-file in the standby copy: {}",
                path.display()
            );
            std::fs::remove_file(&path)?;
            dirs.record(&self.root, &path);
            removed += 1;
        }
        if let Some(home) = self.existing_home()? {
            removed += self.sweep_under(&home, &home, manifest, &mut dirs)?;
        }
        // A removal that a crash undid is only a draft again; syncing keeps the next look exact.
        dirs.sync()?;
        Ok(removed)
    }

    fn sweep_under(
        &self,
        home: &Path,
        at: &Path,
        manifest: &Manifest,
        dirs: &mut ChangedDirs,
    ) -> anyhow::Result<usize> {
        let mut removed = 0;
        for entry in std::fs::read_dir(at)? {
            let entry = entry?;
            let path = entry.path();
            // `file_type` does not follow a symlink: one is reported as what it is.
            let kind = entry.file_type()?;
            if kind.is_dir() {
                removed += self.sweep_under(home, &path, manifest, dirs)?;
            } else if kind.is_file() {
                let name =
                    entry.file_name().into_string().map_err(|_| anyhow::anyhow!("non-UTF-8 standby filename"))?;
                let relative = path.strip_prefix(home)?.to_str().context("non-UTF-8 standby path")?;
                if draft(&name) && !manifest.files.contains_key(relative) {
                    std::fs::remove_file(&path)?;
                    dirs.record(&self.root, &path);
                    removed += 1;
                }
            } else {
                anyhow::bail!("unexpected non-file in the standby copy: {}", path.display());
            }
        }
        Ok(removed)
    }

    /// The copy's `home/` when there is one; an error when that name is not a plain folder.
    fn existing_home(&self) -> anyhow::Result<Option<PathBuf>> {
        let home = self.home();
        match home.symlink_metadata() {
            Ok(meta) if meta.is_dir() => Ok(Some(home)),
            Ok(_) => anyhow::bail!("invalid standby home"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Every file the copy holds, by its path in the manifest, without reading any.
    fn disk_entries(&self) -> anyhow::Result<Vec<Carried>> {
        let mut list = Vec::new();
        if let Some(home) = self.existing_home()? {
            walk(&home, &home, false, &mut list)?;
        }
        for path in [MASTER_KEY, ENV_MAP] {
            let source = self.file(path).unwrap();
            match source.symlink_metadata() {
                Ok(meta) if meta.is_file() => list.push(Carried { path: path.into(), source }),
                Ok(_) => anyhow::bail!("invalid standby entry {path}"),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        for file in &list {
            anyhow::ensure!(self.file(&file.path).is_some(), "machine-local path in standby");
        }
        Ok(list)
    }

    /// Whether the files on disk differ from `manifest` by name or size.
    fn drifted(&self, manifest: &Manifest) -> anyhow::Result<bool> {
        let entries = self.disk_entries()?;
        if entries.len() != manifest.files.len() {
            return Ok(true);
        }
        for file in entries {
            let Some(held) = manifest.files.get(&file.path) else { return Ok(true) };
            if file.source.symlink_metadata()?.len() != held.size {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn disk_files(&self) -> anyhow::Result<BTreeMap<String, FileState>> {
        let mut files = BTreeMap::new();
        for file in self.disk_entries()? {
            let bytes = std::fs::read(file.source)?;
            files.insert(file.path, FileState { size: bytes.len() as u64, sha: sha(&bytes) });
        }
        Ok(files)
    }

    /// Written whole and renamed, so the copy always has a manifest to read.
    fn save(&self, manifest: &Manifest) -> std::io::Result<()> {
        nypi_vault::home::create_private_dir_all(&self.root)?;
        nypi_vault::atomic::write_private(&self.root.join("manifest.json"), &serde_json::to_vec_pretty(manifest)?)
    }

    pub fn exists(&self) -> bool {
        self.root.join("manifest.json").exists()
    }

    /// Apply a batch made against this copy's manifest, at the hub's `epoch`: all of it when
    /// every file checks out, none of it otherwise. The manifest after, or why it was refused.
    pub fn apply(&self, epoch: u64, batch: Batch) -> Result<Manifest, String> {
        let mut manifest = self.manifest().map_err(|e| e.to_string())?;
        // Each file, and its new bytes with whether they are appended (none: it is deleted).
        let mut ready: Vec<(PathBuf, Option<Ready>)> = Vec::new();
        for Piece { entry, bytes } in batch.pieces {
            let file = self.file(&entry.path).ok_or_else(|| format!("{} is not a path of the copy", entry.path))?;
            check_destination(self.root.parent().unwrap_or(&self.root), &file).map_err(|e| e.to_string())?;
            match entry.change {
                Change::Delete => {
                    manifest.files.remove(&entry.path);
                    ready.push((file, None));
                }
                Change::Whole => {
                    if bytes.len() as u64 != entry.size || sha(&bytes) != entry.sha {
                        return Err(format!("{} does not check out", entry.path));
                    }
                    manifest.files.insert(entry.path.clone(), FileState { size: entry.size, sha: entry.sha });
                    ready.push((file, Some((bytes, false))));
                }
                Change::Append { offset } => {
                    let held = std::fs::read(&file).map_err(|e| e.to_string())?;
                    if held.len() as u64 != offset {
                        return Err(format!("{} is not at the length the hub has for it", entry.path));
                    }
                    let mut whole = held;
                    whole.extend_from_slice(&bytes);
                    if whole.len() as u64 != entry.size || sha(&whole) != entry.sha {
                        return Err(format!("{} does not check out", entry.path));
                    }
                    manifest.files.insert(entry.path.clone(), FileState { size: entry.size, sha: entry.sha });
                    ready.push((file, Some((bytes, true))));
                }
            }
        }
        if manifest_digest(&manifest.files) != batch.digest {
            return Err("batch does not match the source manifest".into());
        }
        manifest.digest = batch.digest;
        nypi_vault::home::create_private_dir_all(&self.home()).map_err(|e| e.to_string())?;
        let mut dirs = ChangedDirs::default();
        // Deletions go first, then the folders they leave empty, and only then the writes: a
        // path that turns from a file into a folder (`foo` -> `foo/bar`) or back (`foo/bar`
        // gone, `foo` a file) finds its place free, where arrival order (deletions last) would
        // fail on ENOTDIR or EISDIR every time and hold the copy, or a move, there for good.
        let (deleted, written): (Vec<_>, Vec<_>) = ready.into_iter().partition(|(_, change)| change.is_none());
        for (file, _) in &deleted {
            match std::fs::remove_file(file) {
                Ok(()) => dirs.record(&self.root, file),
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.to_string()),
                _ => {}
            }
        }
        for (file, _) in &deleted {
            self.prune(file, &mut dirs).map_err(|e| e.to_string())?;
        }
        for (file, change) in written {
            let Some((bytes, append)) = change else { continue };
            dirs.record(&self.root, &file);
            if let Some(dir) = file.parent() {
                nypi_vault::home::create_private_dir_all(dir).map_err(|e| e.to_string())?;
            }
            if append {
                let mut handle = std::fs::OpenOptions::new().append(true).open(&file).map_err(|e| e.to_string())?;
                handle.write_all(&bytes).map_err(|e| e.to_string())?;
                // The manifest written next says the copy has these bytes: they are on
                // disk before it does.
                handle.sync_data().map_err(|e| e.to_string())?;
            } else {
                nypi_vault::atomic::write_private(&file, &bytes).map_err(|e| e.to_string())?;
            }
        }
        dirs.sync().map_err(|e| e.to_string())?;
        manifest.epoch = epoch;
        manifest.at = chrono::Utc::now().to_rfc3339();
        self.save(&manifest).map_err(|e| e.to_string())?;
        Ok(manifest)
    }

    /// Remove the folders under `home/` that `file`'s deletion left empty, deepest first, up to
    /// the first that still holds something. `home/` itself stays. Only empty folders go
    /// (`rmdir`), so nothing a later write or another file needs is lost, and a symlink, which
    /// `check_destination` already refused on the way here, is never followed.
    fn prune(&self, file: &Path, dirs: &mut ChangedDirs) -> io::Result<()> {
        let home = self.home();
        for dir in file.ancestors().skip(1).take_while(|dir| dir.starts_with(&home) && *dir != home) {
            match std::fs::remove_dir(dir) {
                Ok(()) => {
                    // The parent keeps the removal; the folder itself is no longer there to sync.
                    dirs.removed(dir);
                    dirs.record(&self.root, dir);
                }
                // Already gone with a sibling's deletion: its parent may be empty now too.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) if still_holds(&error) => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// The verified copy has become the live home, or it was spent: the whole standby folder
    /// goes, its planned move and install journal with it. `remove_dir_all` removes a symlink
    /// itself, never what it points to.
    pub(crate) fn forget(&self) -> io::Result<()> {
        match std::fs::remove_dir_all(&self.root) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// The value at `path` (`tasks.agy`) in a settings file's JSON.
fn setting<'a>(settings: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    path.split('.').try_fold(settings, |node, part| node.get(part))
}

/// Put `value` at `path`, or take away what is there.
fn set_setting(settings: &mut serde_json::Value, path: &str, value: Option<serde_json::Value>) {
    let (parents, last) = path.rsplit_once('.').map_or((None, path), |(parents, last)| (Some(parents), last));
    let mut node = settings;
    for part in parents.into_iter().flat_map(|parents| parents.split('.')) {
        let Some(map) = node.as_object_mut() else { return };
        if value.is_none() && !map.contains_key(part) {
            return;
        }
        node = map.entry(part).or_insert_with(|| serde_json::json!({}));
    }
    let Some(map) = node.as_object_mut() else { return };
    match value {
        Some(value) => drop(map.insert(last.to_string(), value)),
        None => drop(map.remove(last)),
    }
}

/// The settings a machine becoming the hub runs with: the hub's, except what is this machine's own
/// (`MeshSettings::machine_settings`): the relay that ran beside the old hub does not start here,
/// and the sandbox, the agents' programs, and the updates of this computer stay as its user set
/// them, and no stranger's path or looser rule comes with the state (decision D134).
fn keep_own_settings(settings: &mut serde_json::Value, own: &serde_json::Value, kept: &MeshSettings) {
    for path in kept.machine_settings {
        set_setting(settings, path, setting(own, path).cloned());
    }
    for path in kept.machine_settings_first {
        // `--entry` and a cleared setting leave null or an empty text: none of its own either.
        if let Some(value) = setting(own, path).filter(|value| !value.is_null() && value.as_str() != Some("")) {
            set_setting(settings, path, Some(value.clone()));
        }
    }
}

fn now_label() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
}

fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(dir) = to.parent() {
        nypi_vault::home::create_private_dir_all(dir)?;
    }
    std::fs::rename(from, to).or_else(|_| std::fs::copy(from, to).and_then(|_| std::fs::remove_file(from)))
}

/// Remember the original machine settings and backup directory before the first rename.
#[derive(Serialize, Deserialize)]
struct Installation {
    backup: String,
    machine: serde_json::Value,
    env_files: Vec<String>,
    moved_aside: bool,
}

fn read_settings(file: &Path) -> anyhow::Result<serde_json::Value> {
    match std::fs::read(file) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(serde_json::json!({})),
        Err(error) => Err(error.into()),
    }
}

/// Make the standby copy this machine's live NyPi home, at the hub's new `epoch` (decision D95).
/// What this machine had of its own state is set aside under `diverged/node-<time>/`; its own
/// key, instance, call journal, and models stay. Env files from outside the hub's home land under
/// `env/`, the settings name them there, and this machine's own env files follow them; settings
/// about the machine rather than the user stay this one's (`keep_own_settings`). Nothing outside
/// the NyPi home is written. The master key goes where `nypi secrets` keeps one.
pub(crate) fn promote(
    paths: &Paths,
    own_settings: &MeshSettings,
    epoch: u64,
    digest: &str,
) -> anyhow::Result<crate::instance::Instance> {
    let standby = Standby::at(paths);
    anyhow::ensure!(standby.exists(), "this machine has no standby copy of the hub's state");
    let own = crate::instance::Instance::load(paths).ok_or_else(|| anyhow::anyhow!("this machine is no node"))?;
    let manifest = standby.verify(digest)?;
    anyhow::ensure!(
        !own.is_hub() && own.trust == crate::pairing::Trust::Personal && own.epoch <= epoch,
        "this node cannot promote at the requested epoch"
    );
    let journal = standby.root.join("install.json");
    let save = |plan: &Installation| -> anyhow::Result<()> {
        nypi_vault::atomic::write_private(&journal, &serde_json::to_vec(plan)?)?;
        std::fs::File::open(&standby.root)?.sync_all()?;
        Ok(())
    };
    let mut plan: Installation = match std::fs::read(&journal) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let plan = Installation {
                backup: format!("node-{}", uuid::Uuid::new_v4()),
                machine: read_settings(&paths.settings())?,
                env_files: own_settings.env_files.clone(),
                moved_aside: false,
            };
            save(&plan)?;
            plan
        }
        Err(error) => return Err(error.into()),
    };
    if !plan.moved_aside {
        // Nothing is installed until this phase finishes. After a crash only the originals
        // still in the home need moving, to the same backup directory.
        anyhow::ensure!(
            plan.backup.strip_prefix("node-").and_then(|id| uuid::Uuid::parse_str(id).ok()).is_some(),
            "invalid installation backup directory"
        );
        let aside = paths.diverged().join(&plan.backup);
        let mut originals = Vec::new();
        walk(&paths.home, &paths.home, true, &mut originals)?;
        let mut dirs = ChangedDirs::default();
        for file in originals {
            let backup = aside.join(&file.path);
            check_destination(&paths.home, &backup)?;
            move_file(&file.source, &backup)?;
            dirs.record(&paths.home, &file.source);
            dirs.record(&paths.home, &backup);
        }
        dirs.sync()?;
        plan.moved_aside = true;
        save(&plan)?;
    }
    // Keep the verified source intact until node mode is durably replaced. A failed install
    // can be retried from the same bytes after a restart.
    let mut dirs = ChangedDirs::default();
    for name in manifest.files.keys().filter(|name| ![MASTER_KEY, ENV_MAP].contains(&name.as_str())) {
        let bytes = std::fs::read(standby.home().join(name))?;
        let destination = paths.home.join(name);
        check_destination(&paths.home, &destination)?;
        let held = &manifest.files[name];
        anyhow::ensure!(
            held.size == bytes.len() as u64 && held.sha == sha(&bytes),
            "standby file changed during installation"
        );
        nypi_vault::atomic::write_private(&destination, &bytes)?;
        dirs.record(&paths.home, &destination);
    }
    let map: Vec<serde_json::Value> = serde_json::from_slice(&std::fs::read(standby.root.join("env-map.json"))?)?;
    let mut settings = read_settings(&standby.home().join("settings.json"))?;
    if settings.is_object() {
        let mut env_files: Vec<String> = settings["envFiles"]
            .as_array()
            .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        for named in env_files.iter_mut() {
            let copy = map.iter().find(|entry| entry["original"].as_str() == Some(named.as_str()));
            // Only a file the copy brought: `../x`, or the store's or a key's own path, would have
            // any file of this machine read as keys.
            let copy = copy.and_then(|entry| entry["copy"].as_str()).and_then(plain);
            if let Some(copy) = copy.filter(|copy| copy.starts_with("env/")) {
                *named = paths.home.join(copy).display().to_string();
            }
        }
        for mine in &plan.env_files {
            if !env_files.contains(mine) {
                env_files.push(mine.clone());
            }
        }
        settings["envFiles"] = serde_json::json!(env_files);
        keep_own_settings(&mut settings, &plan.machine, own_settings);
        nypi_vault::atomic::write_private(&paths.settings(), &serde_json::to_vec_pretty(&settings)?)?;
    }
    if manifest.files.contains_key(MASTER_KEY) {
        let text = std::fs::read_to_string(standby.root.join("master.key"))?;
        let key = nypi_vault::secrets::key_from_text(&text).context("invalid standby master key")?;
        nypi_vault::secrets::install_master_key(&paths.home, &key)?;
    }
    let instance = crate::instance::Instance {
        mode: crate::instance::Mode::Hub,
        epoch,
        epoch_proof: None,
        trust: crate::pairing::Trust::Personal,
        direct: Vec::new(),
        down: false,
        release: None,
        ..own
    };
    // The machine says it is the hub before the copy it became one from is gone: a crash between
    // the two leaves a hub with a stale standby folder, never a node whose copy was spent.
    dirs.sync()?;
    let _role = crate::instance::role_lock(paths).context("node role is being updated")?;
    anyhow::ensure!(
        crate::instance::Instance::load(paths)
            .is_some_and(|i| !i.is_hub() && i.instance_id == instance.instance_id && i.epoch <= epoch),
        "node role changed during promotion"
    );
    instance.save(paths)?;
    std::fs::File::open(&paths.home)?.sync_all()?;
    // The machine is the hub from here on. A copy that cannot be removed now is a remnant that
    // `standby::clear_superseded` removes later; it never makes the promotion fail after the fact.
    let _ = standby.forget();
    Ok(instance)
}

/// Set this hub's state aside under `diverged/<old epoch>-<time>/` (decision D95): another hub
/// holds a higher epoch, and nothing of this one is lost, nor merged. The settings, the model
/// list, and the model keys stay in place too (copied), so the machine runs on as a node; the
/// master key is copied beside the store it opens. Where it went.
pub fn set_aside(paths: &Paths, settings: &MeshSettings, old_epoch: u64) -> anyhow::Result<PathBuf> {
    let aside = paths.diverged().join(format!("{old_epoch}-{}", now_label()));
    nypi_vault::home::create_private_dir_all(&aside)?;
    if paths.secrets().try_exists()? {
        let key = nypi_vault::secrets::master_key(&paths.home)?;
        nypi_node::identity::write_private(
            &aside.join("master.key"),
            nypi_vault::secrets::key_to_hex(&key).as_bytes(),
        )?;
    }
    for file in carried(paths, settings)?.into_iter().filter(|file| file.source.starts_with(&paths.home)) {
        let target = aside.join(&file.path);
        if KEPT_ON_STEP_DOWN.contains(&file.path.as_str()) {
            if let Some(dir) = target.parent() {
                nypi_vault::home::create_private_dir_all(dir)?;
            }
            std::fs::copy(&file.source, &target)?;
        } else {
            move_file(&file.source, &target)?;
        }
    }
    Ok(aside)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub_home() -> (tempfile::TempDir, Paths) {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        (home, paths)
    }

    fn write(paths: &Paths, path: &str, text: &str) {
        let file = paths.home.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    /// Settings naming no env file: a test never reads the user's own.
    fn no_env() -> MeshSettings {
        MeshSettings::default()
    }

    fn send(paths: &Paths, standby: &Standby, epoch: u64) -> Result<Manifest, String> {
        let have = standby.manifest().map_err(|e| e.to_string())?;
        let batch = difference(paths, &no_env(), &have).map_err(|e| format!("{e:#}"))?;
        standby.apply(epoch, batch)
    }

    /// The whole source as `(path, bytes)`, against `have`, as `difference` would send it
    /// (deletions last): for paths a home's walk would not carry, such as a draft's name.
    fn batch_of(have: &Manifest, files: &[(&str, &[u8])]) -> Batch {
        let mut present = BTreeMap::new();
        let mut pieces = Vec::new();
        for (path, bytes) in files {
            let state = FileState { size: bytes.len() as u64, sha: sha(bytes) };
            present.insert(path.to_string(), state.clone());
            if have.files.get(*path) != Some(&state) {
                let entry = Entry {
                    path: path.to_string(),
                    change: Change::Whole,
                    size: state.size,
                    sha: state.sha,
                    bytes: state.size,
                };
                pieces.push(Piece { entry, bytes: bytes.to_vec() });
            }
        }
        for path in have.files.keys().filter(|path| !present.contains_key(*path)) {
            let entry = Entry { path: path.clone(), change: Change::Delete, size: 0, sha: String::new(), bytes: 0 };
            pieces.push(Piece { entry, bytes: Vec::new() });
        }
        Batch { digest: manifest_digest(&present), pieces }
    }

    /// A path that turns from a file into a folder and back (P2-6): deletions, and the folders
    /// they leave empty, go before any write, so neither ENOTDIR nor EISDIR holds the copy, and
    /// the copy verifies after every batch.
    #[test]
    fn a_file_becomes_a_folder_and_a_folder_a_file() {
        let (_source, source) = hub_home();
        let (_node, node) = hub_home();
        let standby = Standby::at(&node);
        write(&source, "notes", "a file");
        write(&source, "deep/a/b/c.md", "deep");
        let manifest = send(&source, &standby, 1).unwrap();
        standby.verify(&manifest.digest).unwrap();

        std::fs::remove_file(source.home.join("notes")).unwrap();
        write(&source, "notes/today.md", "now a folder");
        std::fs::remove_dir_all(source.home.join("deep")).unwrap();
        write(&source, "deep", "now a file");
        let manifest = send(&source, &standby, 2).unwrap();
        standby.verify(&manifest.digest).unwrap();
        assert_eq!(std::fs::read_to_string(standby.home().join("notes/today.md")).unwrap(), "now a folder");
        assert_eq!(std::fs::read_to_string(standby.home().join("deep")).unwrap(), "now a file");

        std::fs::remove_dir_all(source.home.join("notes")).unwrap();
        write(&source, "notes", "a file again");
        std::fs::remove_file(source.home.join("deep")).unwrap();
        write(&source, "deep/x/y.md", "a folder again");
        let manifest = send(&source, &standby, 3).unwrap();
        standby.verify(&manifest.digest).unwrap();
        assert_eq!(std::fs::read_to_string(standby.home().join("notes")).unwrap(), "a file again");

        // A folder goes with its last file, and so does every folder above it left empty.
        std::fs::remove_dir_all(source.home.join("deep")).unwrap();
        let manifest = send(&source, &standby, 4).unwrap();
        standby.verify(&manifest.digest).unwrap();
        assert!(!standby.home().join("deep").exists());
        assert!(standby.home().is_dir(), "the copy's home itself stays");
    }

    /// A first batch refused before the copy had a `home/` (P1-19): reconciling finds no file,
    /// which is no error, and the copy advertises nothing.
    #[test]
    fn a_copy_without_a_home_reconciles_to_nothing() {
        let (_node, node) = hub_home();
        let standby = Standby::at(&node);
        std::fs::create_dir_all(node.standby()).unwrap();
        let mut batch = batch_of(&Manifest::default(), &[("goals.md", b"goals")]);
        batch.digest = "not the source's digest".into();
        assert!(standby.apply(1, batch).is_err());
        assert!(!standby.home().exists());
        standby.reconcile().unwrap();
        assert!(standby.manifest().unwrap().files.is_empty());
        assert!(standby.advertised().unwrap().files.is_empty());
    }

    /// Drafts of interrupted writes are swept before a copy is advertised or verified, a draft
    /// the manifest names stays, and an orphan a crashed batch left is advertised, so the hub's
    /// next batch deletes it and the copy verifies again (P1-19).
    #[test]
    fn drafts_are_swept_and_orphans_reconciled() {
        let (_source, source) = hub_home();
        let (_node, node) = hub_home();
        let standby = Standby::at(&node);
        write(&source, "goals.md", "goals");
        write(&source, "vault/a.md", "a");
        let manifest = send(&source, &standby, 1).unwrap();
        std::fs::write(standby.home().join("vault/.a.md.123-4-abc.tmp"), b"half").unwrap();
        std::fs::write(standby.root.join(".manifest.json.123-5-abc.tmp"), b"{").unwrap();
        std::fs::write(standby.root.join(".pending.json.123-6-abc.tmp"), b"{").unwrap();
        standby.verify(&manifest.digest).unwrap();
        assert!(!standby.home().join("vault/.a.md.123-4-abc.tmp").exists());
        assert!(!standby.root.join(".manifest.json.123-5-abc.tmp").exists());
        assert!(!standby.root.join(".pending.json.123-6-abc.tmp").exists());
        assert_eq!(standby.advertised().unwrap(), manifest, "a clean copy is advertised as its manifest says");

        std::fs::write(standby.home().join("vault/orphan.md"), b"left by a crashed batch").unwrap();
        assert!(standby.verify(&manifest.digest).is_err(), "an orphan fails verification");
        let have = standby.advertised().unwrap();
        assert!(have.files.contains_key("vault/orphan.md") && have.digest.is_empty(), "{have:?}");
        let batch = difference(&source, &no_env(), &have).unwrap();
        assert!(
            batch
                .pieces
                .iter()
                .any(|piece| piece.entry.path == "vault/orphan.md" && piece.entry.change == Change::Delete)
        );
        let manifest = standby.apply(2, batch).unwrap();
        standby.verify(&manifest.digest).unwrap();

        // A carried file whose name ends as a draft's is the copy's, and stays.
        let (_kept, kept) = hub_home();
        let standby = Standby::at(&kept);
        let manifest = standby.apply(1, batch_of(&Manifest::default(), &[("env/work.tmp", b"TOKEN=1")])).unwrap();
        assert_eq!(standby.advertised().unwrap(), manifest);
        standby.verify(&manifest.digest).unwrap();
        assert!(standby.home().join("env/work.tmp").is_file());
    }

    /// A draft's name on a symlink or a FIFO, in the copy or beside its manifest, fails closed:
    /// never followed, never passed over, never removed (P1-19).
    #[test]
    fn a_draft_name_on_anything_but_a_file_fails_closed() {
        let (_source, source) = hub_home();
        let (_node, node) = hub_home();
        let standby = Standby::at(&node);
        write(&source, "goals.md", "goals");
        let manifest = send(&source, &standby, 1).unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("kept");
        std::fs::write(&target, b"not the copy's").unwrap();
        for link in [standby.home().join(".goals.md.1-1-abc.tmp"), standby.root.join(".pending.json.1-2-abc.tmp")] {
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(standby.advertised().is_err());
            assert!(standby.verify(&manifest.digest).is_err());
            assert!(standby.reconcile().is_err());
            assert!(link.symlink_metadata().unwrap().is_symlink(), "the link is left as it is");
            std::fs::remove_file(&link).unwrap();
        }
        assert_eq!(std::fs::read(&target).unwrap(), b"not the copy's");
        let fifo = standby.home().join("pipe.tmp");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        assert!(standby.advertised().is_err());
        assert!(fifo.symlink_metadata().is_ok());
        std::fs::remove_file(&fifo).unwrap();
        standby.verify(&manifest.digest).unwrap();
    }

    /// What is carried and what is not (decision D95).
    #[test]
    fn the_state_is_the_home_without_what_belongs_to_one_machine() {
        let (_home, paths) = hub_home();
        for path in [
            "settings.json",
            "sessions/primary/s.jsonl",
            "vault/10-projects/x/plan.md",
            "devices/peers.json",
            "hub-id.key",
            "run/hub.json",
            "logs/hub.log",
            "node/journal.jsonl",
            "device-id.key",
            "instance.json",
            "standby/manifest.json",
            "devices/devices.lock",
        ] {
            write(&paths, path, "x");
        }
        let carried: Vec<String> = carried(&paths, &no_env()).unwrap().into_iter().map(|c| c.path).collect();
        assert_eq!(
            carried,
            [
                "devices/peers.json",
                "hub-id.key",
                "sessions/primary/s.jsonl",
                "settings.json",
                "vault/10-projects/x/plan.md"
            ]
        );
    }

    /// A source failure produces no batch even when a different file is genuinely absent.
    /// Exercise both traversal and file reads as an ordinary user, and a missing mount as root.
    #[test]
    fn an_unreadable_source_cannot_delete_from_a_standby() {
        use std::os::unix::fs::PermissionsExt;
        let (_source, paths) = hub_home();
        let (_copy, node) = hub_home();
        let standby = Standby::at(&node);
        write(&paths, "vault/keep.md", "keep");
        write(&paths, "gone.md", "old");
        let mut cache = StateCache::default();
        let batch = difference_cached(&paths, &no_env(), &Manifest::default(), &mut cache).unwrap();
        let before = standby.apply(1, batch).unwrap();
        std::fs::remove_file(paths.home.join("gone.md")).unwrap();
        let intact = || {
            assert_eq!(before, standby.manifest().unwrap());
            assert_eq!(std::fs::read(standby.home().join("vault/keep.md")).unwrap(), b"keep");
            assert_eq!(std::fs::read(standby.home().join("gone.md")).unwrap(), b"old");
        };
        for name in ["vault", "vault/keep.md"] {
            let path = paths.home.join(name);
            let mode = path.metadata().unwrap().permissions();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            // Root may bypass permissions; the missing source below fails for every uid.
            if std::fs::File::open(&path).is_err() {
                assert!(difference_cached(&paths, &no_env(), &before, &mut cache).is_err());
                assert!(send(&paths, &standby, 2).is_err());
                intact();
            }
            std::fs::set_permissions(path, mode).unwrap();
        }
        let unavailable = Paths { home: paths.home.join("unmounted") };
        assert!(send(&unavailable, &standby, 2).unwrap_err().contains("cannot enumerate"));
        intact();
    }

    /// Untouched files are part of the final digest. Fail before moving any of the node's files.
    #[test]
    fn promotion_verifies_the_actual_complete_copy() {
        let (_source, source) = hub_home();
        let (_copy, paths) = hub_home();
        let standby = Standby::at(&paths);
        write(&source, "goals.md", "good");
        write(&paths, "goals.md", "local");
        crate::instance::Instance::default().save(&paths).unwrap();
        let manifest = send(&source, &standby, 1).unwrap();
        let refused = || {
            assert!(promote(&paths, &no_env(), 2, &manifest.digest).is_err());
            assert!(!crate::instance::Instance::load(&paths).unwrap().is_hub());
            assert_eq!(std::fs::read(paths.home.join("goals.md")).unwrap(), b"local");
        };
        let file = standby.home().join("goals.md");
        std::fs::write(&file, b"evil").unwrap();
        refused();
        std::fs::remove_file(&file).unwrap();
        refused();
        std::fs::write(&file, b"good").unwrap();
        std::fs::write(standby.home().join("extra"), b"extra").unwrap();
        refused();
    }

    /// Differences: a log's tail is appended, a changed file is replaced, a file gone is deleted,
    /// and a batch with a bad checksum is not applied at all.
    #[test]
    fn a_copy_takes_tails_changes_and_deletions_and_refuses_a_bad_batch() {
        let (_home, paths) = hub_home();
        let (_node, node) = hub_home();
        let standby = Standby::at(&node);
        write(&paths, "sessions/s.jsonl", "{\"a\":1}\n");
        write(&paths, "goals.md", "first");
        write(&paths, "vault/old.md", "old");
        send(&paths, &standby, 1).unwrap();
        assert_eq!(std::fs::read_to_string(node.standby().join("home/goals.md")).unwrap(), "first");

        write(&paths, "sessions/s.jsonl", "{\"a\":1}\n{\"b\":2}\n");
        write(&paths, "goals.md", "second");
        std::fs::remove_file(paths.home.join("vault/old.md")).unwrap();
        let pieces = difference(&paths, &no_env(), &standby.manifest().unwrap()).unwrap();
        let changes: Vec<(&str, &Change, u64)> =
            pieces.pieces.iter().map(|p| (p.entry.path.as_str(), &p.entry.change, p.entry.bytes)).collect();
        assert!(changes.contains(&("sessions/s.jsonl", &Change::Append { offset: 8 }, 8)), "{changes:?}");
        assert!(changes.contains(&("goals.md", &Change::Whole, 6)));
        assert!(changes.contains(&("vault/old.md", &Change::Delete, 0)));
        standby.apply(1, pieces).unwrap();
        assert_eq!(
            std::fs::read_to_string(node.standby().join("home/sessions/s.jsonl")).unwrap(),
            "{\"a\":1}\n{\"b\":2}\n"
        );
        assert!(!node.standby().join("home/vault/old.md").exists());

        write(&paths, "goals.md", "third");
        let mut pieces = difference(&paths, &no_env(), &standby.manifest().unwrap()).unwrap();
        pieces.pieces.iter_mut().for_each(|piece| piece.bytes = b"tampered".to_vec());
        let refused = standby.apply(2, pieces).unwrap_err();
        assert!(refused.contains("does not check out"), "{refused}");
        assert_eq!(std::fs::read_to_string(node.standby().join("home/goals.md")).unwrap(), "second", "nothing applied");
        assert_eq!(standby.manifest().unwrap().epoch, 1);
        let escape = Piece {
            entry: Entry { path: "../escape".into(), change: Change::Whole, size: 1, sha: sha(b"x"), bytes: 1 },
            bytes: b"x".to_vec(),
        };
        assert!(
            standby.apply(2, Batch { digest: String::new(), pieces: vec![escape] }).is_err(),
            "a path outside the copy"
        );
    }

    /// The cache of decision D99: a file unchanged on disk and in the copy is not read again; a
    /// log that grew is read from where the copy ends, with the same pieces and checksums as a
    /// batch made from nothing.
    #[test]
    fn a_batch_reads_only_what_changed_since_the_last() {
        let (_home, paths) = hub_home();
        let (_node, node) = hub_home();
        let standby = Standby::at(&node);
        write(&paths, "sessions/s.jsonl", "{\"a\":1}\n");
        write(&paths, "goals.md", "first");
        let mut cache = StateCache::default();
        standby
            .apply(1, difference_cached(&paths, &no_env(), &standby.manifest().unwrap(), &mut cache).unwrap())
            .unwrap();
        assert_eq!((cache.whole_reads, cache.tail_reads), (2, 0));
        let again = difference_cached(&paths, &no_env(), &standby.manifest().unwrap(), &mut cache).unwrap();
        assert!(again.pieces.is_empty(), "nothing changed");
        assert_eq!((cache.whole_reads, cache.tail_reads), (2, 0), "and nothing was read");

        let mut log = std::fs::OpenOptions::new().append(true).open(paths.home.join("sessions/s.jsonl")).unwrap();
        log.write_all(b"{\"b\":2}\n").unwrap();
        drop(log);
        let fresh = difference(&paths, &no_env(), &standby.manifest().unwrap()).unwrap();
        let cached = difference_cached(&paths, &no_env(), &standby.manifest().unwrap(), &mut cache).unwrap();
        assert_eq!((cache.whole_reads, cache.tail_reads), (2, 1), "only the tail was read");
        let view = |pieces: &[Piece]| -> Vec<(Entry, Vec<u8>)> {
            pieces.iter().map(|piece| (piece.entry.clone(), piece.bytes.clone())).collect()
        };
        assert_eq!(view(&cached.pieces), view(&fresh.pieces), "the same pieces as from nothing");
        assert_eq!(cached.pieces[0].entry.change, Change::Append { offset: 8 });
        assert_eq!(cached.pieces[0].entry.sha, sha(b"{\"a\":1}\n{\"b\":2}\n"));
        standby.apply(1, cached).unwrap();
        assert_eq!(
            std::fs::read_to_string(node.standby().join("home/sessions/s.jsonl")).unwrap(),
            "{\"a\":1}\n{\"b\":2}\n"
        );
        assert!(
            difference_cached(&paths, &no_env(), &standby.manifest().unwrap(), &mut cache).unwrap().pieces.is_empty()
        );
    }

    /// A log written anew in place, longer than before (decision D131): its first bytes are not
    /// the copy's, so it goes whole, never as a bogus tail that checks out against the cache's
    /// digest, and the copy ends byte for byte as the hub's file.
    #[test]
    fn a_log_rewritten_whole_and_longer_is_sent_whole() {
        let (_home, paths) = hub_home();
        let (_node, node) = hub_home();
        let standby = Standby::at(&node);
        write(&paths, "stores/x.jsonl", "{\"b\":2}\n");
        let mut cache = StateCache::default();
        standby
            .apply(1, difference_cached(&paths, &no_env(), &standby.manifest().unwrap(), &mut cache).unwrap())
            .unwrap();

        // The same inode (truncated and written), sorted anew and longer.
        let rewritten = "{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n";
        write(&paths, "stores/x.jsonl", rewritten);
        let pieces = difference_cached(&paths, &no_env(), &standby.manifest().unwrap(), &mut cache).unwrap();
        let entry = &pieces.pieces.iter().find(|piece| piece.entry.path == "stores/x.jsonl").unwrap().entry;
        assert_eq!(entry.change, Change::Whole, "not a tail of the old file");
        assert_eq!(entry.sha, sha(rewritten.as_bytes()));
        assert_eq!(cache.tail_reads, 0);
        standby.apply(1, pieces).unwrap();
        assert_eq!(std::fs::read_to_string(node.standby().join("home/stores/x.jsonl")).unwrap(), rewritten);

        // And the cache now describes the new file: a real append after it is a tail again.
        let mut log = std::fs::OpenOptions::new().append(true).open(paths.home.join("stores/x.jsonl")).unwrap();
        log.write_all(b"{\"d\":4}\n").unwrap();
        drop(log);
        let pieces = difference_cached(&paths, &no_env(), &standby.manifest().unwrap(), &mut cache).unwrap();
        assert_eq!(pieces.pieces[0].entry.change, Change::Append { offset: rewritten.len() as u64 });
        standby.apply(1, pieces).unwrap();
        assert_eq!(
            std::fs::read(node.standby().join("home/stores/x.jsonl")).unwrap(),
            std::fs::read(paths.home.join("stores/x.jsonl")).unwrap()
        );
    }

    /// A log replaced by another file (a rename, as a whole-file write does) whose bytes at the
    /// old end happen to match is not read as a tail of the old inode; and none of the disposable vault indexes enter the standby manifest.
    #[test]
    fn a_replaced_log_and_the_vault_index_are_never_taken_as_appends() {
        let (_home, paths) = hub_home();
        let (_node, node) = hub_home();
        let standby = Standby::at(&node);
        // Longer than the bytes the cache remembers of its end, so only the inode tells.
        let old = format!("{{\"a\":\"{}\"}}\n", "z".repeat(80));
        write(&paths, "stores/y.jsonl", &old);
        write(&paths, "vault/.index.jsonl", "{\"path\":\"a.md\"}\n");
        let mut cache = StateCache::default();
        standby
            .apply(1, difference_cached(&paths, &no_env(), &standby.manifest().unwrap(), &mut cache).unwrap())
            .unwrap();

        // A different file renamed into place: a different start, the same bytes at the old end.
        let replaced = format!("{{\"b\":\"{}\"}}\n{{\"more\":1}}\n", "z".repeat(80));
        assert_eq!(replaced.as_bytes()[old.len() - 64..old.len()], old.as_bytes()[old.len() - 64..]);
        nypi_vault::atomic::write(&paths.home.join("stores/y.jsonl"), replaced.as_bytes()).unwrap();
        let indexes = [
            "vault/.index.jsonl",
            "vault/.index.sqlite",
            "vault/.index.sqlite-wal",
            "vault/.index.sqlite-shm",
            "vault/.index.sqlite-journal",
        ];
        for file in indexes {
            write(&paths, file, "derived only");
        }
        let pieces = difference_cached(&paths, &no_env(), &standby.manifest().unwrap(), &mut cache).unwrap();
        let change =
            |path: &str| pieces.pieces.iter().find(|piece| piece.entry.path == path).unwrap().entry.change.clone();
        assert_eq!(change("stores/y.jsonl"), Change::Whole);
        assert!(pieces.pieces.iter().all(|p| !indexes.contains(&p.entry.path.as_str())));
        assert_eq!(cache.tail_reads, 0);
        standby.apply(1, pieces).unwrap();
        assert_eq!(std::fs::read_to_string(node.standby().join("home/stores/y.jsonl")).unwrap(), replaced);
        assert!(indexes.iter().all(|name| !node.standby().join("home").join(name).exists()));
    }

    /// Env files outside the hub's home land under `env/`, the settings name them there, the
    /// receiving machine's own follow, and nothing outside its NyPi home is written.
    #[test]
    fn a_promoted_copy_takes_env_files_into_the_home_and_keeps_the_machines_own() {
        let outside = tempfile::tempdir().unwrap();
        let (_home, paths) = hub_home();
        let env = outside.path().join(".env");
        std::fs::write(&env, "TOKEN=abc\n").unwrap();
        write(&paths, "settings.json", &serde_json::json!({ "envFiles": [env.display().to_string()] }).to_string());
        write(&paths, "goals.md", "the hub's goals");
        let settings = MeshSettings { env_files: vec![env.display().to_string()], ..Default::default() };

        let (_node_home, node) = hub_home();
        let mine = tempfile::tempdir().unwrap();
        let my_env = mine.path().join("work.env");
        std::fs::write(&my_env, "MINE=1\n").unwrap();
        write(&node, "settings.json", &serde_json::json!({ "envFiles": [my_env.display().to_string()] }).to_string());
        write(&node, "goals.md", "the node's own");
        crate::instance::Instance {
            mode: crate::instance::Mode::Node,
            name: "macbook".into(),
            epoch: 1,
            hub_fingerprint: "ab".into(),
            ..Default::default()
        }
        .save(&node)
        .unwrap();
        let standby = Standby::at(&node);
        standby.apply(1, difference(&paths, &settings, &standby.manifest().unwrap()).unwrap()).unwrap();
        let before_outside = std::fs::read_to_string(&my_env).unwrap();
        let own = MeshSettings { env_files: vec![my_env.display().to_string()], ..Default::default() };
        let promoted = promote(&node, &own, 2, &standby.manifest().unwrap().digest).unwrap();
        assert_eq!((promoted.mode, promoted.epoch, promoted.name.as_str()), (crate::instance::Mode::Hub, 2, "macbook"));
        assert_eq!(std::fs::read_to_string(node.home.join("env/.env")).unwrap(), "TOKEN=abc\n");
        let now: serde_json::Value = serde_json::from_slice(&std::fs::read(node.settings()).unwrap()).unwrap();
        assert_eq!(
            now["envFiles"],
            serde_json::json!([node.home.join("env/.env").display().to_string(), my_env.display().to_string()])
        );
        assert_eq!(std::fs::read_to_string(node.home.join("goals.md")).unwrap(), "the hub's goals");
        let aside = std::fs::read_dir(node.diverged()).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read_to_string(aside.join("goals.md")).unwrap(), "the node's own", "set aside, not lost");
        assert_eq!(std::fs::read_to_string(&my_env).unwrap(), before_outside, "nothing outside the home written");
        assert_eq!(std::fs::read_to_string(&env).unwrap(), "TOKEN=abc\n");
        assert!(!node.standby().exists());
    }

    /// A node at `node` whose standby copy is the hub's state at `hub`, made the hub.
    fn moved(hub: &Paths, node: &Paths, map: Option<serde_json::Value>, own: &MeshSettings) -> serde_json::Value {
        crate::instance::Instance { mode: crate::instance::Mode::Node, epoch: 1, ..Default::default() }
            .save(node)
            .unwrap();
        let standby = Standby::at(node);
        let mut batch = difference(hub, &no_env(), &Manifest::default()).unwrap();
        if let Some(map) = map {
            // This fixture describes a source-supplied env map, so it must also authenticate it.
            let piece = batch.pieces.iter_mut().find(|p| p.entry.path == ENV_MAP).unwrap();
            piece.bytes = serde_json::to_vec(&map).unwrap();
            piece.entry.size = piece.bytes.len() as u64;
            piece.entry.bytes = piece.entry.size;
            piece.entry.sha = sha(&piece.bytes);
            let files = batch
                .pieces
                .iter()
                .map(|p| (p.entry.path.clone(), FileState { size: p.entry.size, sha: p.entry.sha.clone() }))
                .collect();
            batch.digest = manifest_digest(&files);
        }
        standby.apply(1, batch).unwrap();
        promote(node, own, 2, &standby.manifest().unwrap().digest).unwrap();
        serde_json::from_slice(&std::fs::read(node.settings()).unwrap()).unwrap()
    }

    /// What is the user's comes with the hub; what is this computer's stays, set or unset, and the
    /// settings file is the owner's alone (decision D134).
    #[test]
    fn a_promoted_machine_keeps_the_settings_that_are_its_own() {
        use std::os::unix::fs::PermissionsExt;
        let (_hub_home, hub) = hub_home();
        let carried = serde_json::json!({
            "agentName": "Lucia",
            "approval": { "mode": "risky", "trustedCredentials": ["cred://shop/key"] },
            "channels": { "webhook": { "enabled": true } },
            "sandbox": "off",
            "relay": { "enabled": true, "listen": "127.0.0.1:7682" },
            "entry": "nypi.example.com:443",
            "hub": { "cwd": "/srv/old", "standbyMinutes": 2 },
            "tasks": { "maxConcurrent": 7, "agy": { "binary": "/opt/old/agy" } },
        });
        write(&hub, "settings.json", &carried.to_string());
        let (_node_home, node) = hub_home();
        let mine = serde_json::json!({
            "sandbox": "required",
            "entry": "",
            "hub": { "cwd": "/home/me" },
            "approval": { "mode": "all" },
        });
        write(&node, "settings.json", &mine.to_string());
        std::fs::set_permissions(node.settings(), std::fs::Permissions::from_mode(0o644)).unwrap();
        let own = MeshSettings {
            machine_settings: &["sandbox", "relay", "tasks.agy", "update.mode"],
            machine_settings_first: &["entry", "hub.cwd"],
            ..Default::default()
        };
        let now = moved(&hub, &node, None, &own);
        let expected = serde_json::json!({
            "agentName": "Lucia",
            "approval": { "mode": "risky", "trustedCredentials": ["cred://shop/key"] },
            "channels": { "webhook": { "enabled": true } },
            "sandbox": "required",
            "entry": "nypi.example.com:443",
            "hub": { "cwd": "/home/me", "standbyMinutes": 2 },
            "tasks": { "maxConcurrent": 7 },
            "envFiles": [],
        });
        assert_eq!(now, expected);
        assert_eq!(std::fs::metadata(node.settings()).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// The map of env files is taken for files the copy brought under `env/` only.
    #[test]
    fn an_env_map_pointing_elsewhere_moves_nothing() {
        let (_hub_home, hub) = hub_home();
        let named = ["/work/a.env", "/work/b.env", "/work/c.env", "/work/d.env"];
        write(&hub, "settings.json", &serde_json::json!({ "envFiles": named }).to_string());
        let (_node_home, node) = hub_home();
        let map = serde_json::json!([
            { "original": named[0], "copy": "env/../../outside" },
            { "original": named[1], "copy": "/etc/passwd" },
            { "original": named[2], "copy": "secrets.key" },
            { "original": named[3], "copy": "env/d.env" },
        ]);
        let now = moved(&hub, &node, Some(map), &no_env());
        let copied = node.home.join("env/d.env").display().to_string();
        assert_eq!(now["envFiles"], serde_json::json!([named[0], named[1], named[2], copied]));
    }
}
