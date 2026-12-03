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
//! other file whole when its length or SHA-256 differs, and files gone are deleted. The vault's
//! index (`vault/.index.jsonl`) is rewritten whole, so it always goes whole. The copy applies a
//! batch only when every file checks out.

use std::collections::BTreeMap;
use std::io::Write;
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

fn walk(root: &Path, at: &Path, out: &mut Vec<Carried>) {
    let Ok(entries) = std::fs::read_dir(at) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        if at == root && NOT_CARRIED.contains(&name.as_str()) {
            continue;
        }
        // Locks and half-written files are the moment's, not the state's.
        if name.ends_with(".lock") || name.ends_with(".tmp") || name.ends_with(".sock") {
            continue;
        }
        if kind.is_dir() {
            walk(root, &path, out);
        } else if kind.is_file() {
            out.push(Carried { path: relative, source: path });
        }
    }
}

/// Env files the settings name outside the NyPi home, and the name each is carried under.
pub fn outside_env_files(paths: &Paths, settings: &MeshSettings) -> Vec<(String, String)> {
    let home = real_path(&paths.home);
    let mut taken: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for named in &settings.env_files {
        let file = expand_home(named);
        if real_path(&file).starts_with(&home) || !file.is_file() {
            continue;
        }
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
    out
}

/// Every file of the hub's state now.
pub fn carried(paths: &Paths, settings: &MeshSettings) -> Vec<Carried> {
    let mut out = Vec::new();
    walk(&paths.home, &paths.home, &mut out);
    for (named, path) in outside_env_files(paths, settings) {
        out.retain(|carried| carried.path != path);
        out.push(Carried { path, source: expand_home(&named) });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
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

/// The differences between the hub's state now and a copy that has `have`. The master key and
/// the map of env files come as entries of their own, only when they changed too.
pub fn difference(paths: &Paths, settings: &MeshSettings, have: &Manifest) -> Vec<Piece> {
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

/// Whether a `.jsonl` file of the state only ever grows by appends. The vault's index is a log in
/// form only: `VaultIndex::save` writes it whole, in sorted order, so a longer one is not an
/// append to the shorter.
fn append_only(path: &str) -> bool {
    path.ends_with(".jsonl") && path.rsplit('/').next() != Some(nypi_vault::index::INDEX_FILE)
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
fn tail_of(file: &Path, known: &CachedFile) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut handle = std::fs::File::open(file).ok()?;
    let meta = handle.metadata().ok()?;
    if inode_of(&meta) != known.inode || meta.len() < known.len {
        return None;
    }
    let from = known.len - known.tail.len() as u64;
    handle.seek(SeekFrom::Start(from)).ok()?;
    let mut read = Vec::new();
    handle.read_to_end(&mut read).ok()?;
    if read.len() < known.tail.len() || read[..known.tail.len()] != known.tail[..] {
        return None;
    }
    Some(read.split_off(known.tail.len()))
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
) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut present: std::collections::HashSet<String> = std::collections::HashSet::new();
    let put = |pieces: &mut Vec<Piece>, path: &str, change: Change, size: u64, sha: String, bytes: Vec<u8>| {
        let entry = Entry { path: path.to_string(), change, size, sha, bytes: bytes.len() as u64 };
        pieces.push(Piece { entry, bytes });
    };
    for file in carried(paths, settings) {
        let Ok(meta) = std::fs::metadata(&file.source) else { continue };
        present.insert(file.path.clone());
        let (len, modified, inode) = (meta.len(), meta.modified().unwrap_or(std::time::UNIX_EPOCH), inode_of(&meta));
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
            continue;
        }
        let log = append_only(&file.path);
        if log
            && let Some(known) = known.as_ref().filter(|known| copy_has_known(known) && len > known.len)
            && let Some(mut digest) = known.digest.clone()
            && let Some(tail) = tail_of(&file.source, known)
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
            put(&mut pieces, &file.path, Change::Append { offset: known.len }, size, sha, tail);
            continue;
        }
        let Ok(bytes) = std::fs::read(&file.source) else { continue };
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
    if paths.secrets().exists() {
        match nypi_vault::secrets::master_key(&paths.home) {
            Ok(key) => small.push((MASTER_KEY.into(), nypi_vault::secrets::key_to_hex(&key).into_bytes())),
            // It cannot be read now (a locked keychain): the copy keeps the one it has.
            Err(_) => drop(present.insert(MASTER_KEY.into())),
        }
    }
    let env_map: Vec<serde_json::Value> = outside_env_files(paths, settings)
        .into_iter()
        .map(|(named, path)| serde_json::json!({ "original": named, "copy": path }))
        .collect();
    small.push((ENV_MAP.into(), serde_json::to_vec(&env_map).unwrap_or_default()));
    for (path, bytes) in small {
        present.insert(path.clone());
        let state = FileState { size: bytes.len() as u64, sha: sha(&bytes) };
        if have.files.get(&path) != Some(&state) {
            put(&mut pieces, &path, Change::Whole, state.size, state.sha, bytes);
        }
    }
    for path in have.files.keys().filter(|path| !present.contains(*path)) {
        put(&mut pieces, path, Change::Delete, 0, String::new(), Vec::new());
    }
    pieces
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
            path => plain(path).map(|path| self.home().join(path)),
        }
    }

    pub fn manifest(&self) -> Manifest {
        std::fs::read_to_string(self.root.join("manifest.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Written whole and renamed, so the copy always has a manifest to read.
    fn save(&self, manifest: &Manifest) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        nypi_vault::atomic::write_private(&self.root.join("manifest.json"), &serde_json::to_vec_pretty(manifest)?)
    }

    pub fn exists(&self) -> bool {
        self.root.join("manifest.json").exists()
    }

    /// Apply a batch made against this copy's manifest, at the hub's `epoch`: all of it when
    /// every file checks out, none of it otherwise. The manifest after, or why it was refused.
    pub fn apply(&self, epoch: u64, pieces: Vec<Piece>) -> Result<Manifest, String> {
        let mut manifest = self.manifest();
        // Each file, and its new bytes with whether they are appended (none: it is deleted).
        let mut ready: Vec<(PathBuf, Option<Ready>)> = Vec::new();
        for Piece { entry, bytes } in pieces {
            let file = self.file(&entry.path).ok_or_else(|| format!("{} is not a path of the copy", entry.path))?;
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
                    let held = std::fs::read(&file).unwrap_or_default();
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
        for (file, change) in ready {
            match change {
                None => {
                    let _ = std::fs::remove_file(&file);
                }
                Some((bytes, append)) => {
                    if let Some(dir) = file.parent() {
                        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                    }
                    if append {
                        let mut handle =
                            std::fs::OpenOptions::new().append(true).open(&file).map_err(|e| e.to_string())?;
                        handle.write_all(&bytes).map_err(|e| e.to_string())?;
                        // The manifest written next says the copy has these bytes: they are on
                        // disk before it does.
                        handle.sync_data().map_err(|e| e.to_string())?;
                    } else {
                        nypi_vault::atomic::write_private(&file, &bytes).map_err(|e| e.to_string())?;
                    }
                }
            }
        }
        manifest.epoch = epoch;
        manifest.at = chrono::Utc::now().to_rfc3339();
        self.save(&manifest).map_err(|e| e.to_string())?;
        Ok(manifest)
    }

    /// Forget the copy: the hub found it does not check out, and sends it whole next time.
    pub fn forget(&self) {
        let _ = std::fs::remove_dir_all(&self.root);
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
        std::fs::create_dir_all(dir)?;
    }
    std::fs::rename(from, to).or_else(|_| std::fs::copy(from, to).and_then(|_| std::fs::remove_file(from)))
}

/// Make the standby copy this machine's live NyPi home, at the hub's new `epoch` (decision D95).
/// What this machine had of its own state is set aside under `diverged/node-<time>/`; its own
/// key, instance, call journal, and models stay. Env files from outside the hub's home land under
/// `env/`, the settings name them there, and this machine's own env files follow them; settings
/// about the machine rather than the user stay this one's (`keep_own_settings`). Nothing outside
/// the NyPi home is written. The master key goes where `nypi secrets` keeps one.
pub fn promote(paths: &Paths, own_settings: &MeshSettings, epoch: u64) -> anyhow::Result<crate::instance::Instance> {
    let standby = Standby::at(paths);
    anyhow::ensure!(standby.exists(), "this machine has no standby copy of the hub's state");
    let own = crate::instance::Instance::load(paths).ok_or_else(|| anyhow::anyhow!("this machine is no node"))?;
    let read_settings = || -> Option<serde_json::Value> {
        std::fs::read(paths.settings()).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())
    };
    // Read before the home's files are moved aside.
    let machine = read_settings().unwrap_or_default();
    let aside = paths.diverged().join(format!("node-{}", now_label()));
    for file in carried(paths, own_settings).into_iter().filter(|file| file.source.starts_with(&paths.home)) {
        move_file(&file.source, &aside.join(&file.path))?;
    }
    let copied = {
        let mut list = Vec::new();
        walk(&standby.home(), &standby.home(), &mut list);
        list
    };
    for file in copied {
        move_file(&file.source, &paths.home.join(&file.path))?;
    }
    let map: Vec<serde_json::Value> = std::fs::read_to_string(standby.root.join("env-map.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut settings = read_settings().unwrap_or_else(|| serde_json::json!({}));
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
        for mine in &own_settings.env_files {
            if !env_files.contains(mine) {
                env_files.push(mine.clone());
            }
        }
        settings["envFiles"] = serde_json::json!(env_files);
        keep_own_settings(&mut settings, &machine, own_settings);
        nypi_vault::atomic::write_private(&paths.settings(), &serde_json::to_vec_pretty(&settings)?)?;
    }
    if let Some(key) = std::fs::read_to_string(standby.root.join("master.key"))
        .ok()
        .and_then(|text| nypi_vault::secrets::key_from_text(&text))
    {
        nypi_vault::secrets::install_master_key(&paths.home, &key)?;
    }
    let instance = crate::instance::Instance {
        mode: crate::instance::Mode::Hub,
        epoch,
        epoch_proof: None,
        trust: crate::pairing::Trust::Personal,
        direct: Vec::new(),
        down: false,
        ..own
    };
    // The machine says it is the hub before the copy it became one from is gone: a crash between
    // the two leaves a hub with a stale standby folder, never a node whose copy was spent.
    instance.save(paths)?;
    standby.forget();
    Ok(instance)
}

/// Set this hub's state aside under `diverged/<old epoch>-<time>/` (decision D95): another hub
/// holds a higher epoch, and nothing of this one is lost, nor merged. The settings, the model
/// list, and the model keys stay in place too (copied), so the machine runs on as a node; the
/// master key is copied beside the store it opens. Where it went.
pub fn set_aside(paths: &Paths, settings: &MeshSettings, old_epoch: u64) -> anyhow::Result<PathBuf> {
    let aside = paths.diverged().join(format!("{old_epoch}-{}", now_label()));
    std::fs::create_dir_all(&aside)?;
    if paths.secrets().exists()
        && let Ok(key) = nypi_vault::secrets::master_key(&paths.home)
    {
        nypi_node::identity::write_private(
            &aside.join("master.key"),
            nypi_vault::secrets::key_to_hex(&key).as_bytes(),
        )?;
    }
    for file in carried(paths, settings).into_iter().filter(|file| file.source.starts_with(&paths.home)) {
        let target = aside.join(&file.path);
        if KEPT_ON_STEP_DOWN.contains(&file.path.as_str()) {
            if let Some(dir) = target.parent() {
                std::fs::create_dir_all(dir)?;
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
        standby.apply(epoch, difference(paths, &no_env(), &standby.manifest()))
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
        let carried: Vec<String> = carried(&paths, &no_env()).into_iter().map(|c| c.path).collect();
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
        let pieces = difference(&paths, &no_env(), &standby.manifest());
        let changes: Vec<(&str, &Change, u64)> =
            pieces.iter().map(|p| (p.entry.path.as_str(), &p.entry.change, p.entry.bytes)).collect();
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
        let mut pieces = difference(&paths, &no_env(), &standby.manifest());
        pieces.iter_mut().for_each(|piece| piece.bytes = b"tampered".to_vec());
        let refused = standby.apply(2, pieces).unwrap_err();
        assert!(refused.contains("does not check out"), "{refused}");
        assert_eq!(std::fs::read_to_string(node.standby().join("home/goals.md")).unwrap(), "second", "nothing applied");
        assert_eq!(standby.manifest().epoch, 1);
        let escape = Piece {
            entry: Entry { path: "../escape".into(), change: Change::Whole, size: 1, sha: sha(b"x"), bytes: 1 },
            bytes: b"x".to_vec(),
        };
        assert!(standby.apply(2, vec![escape]).is_err(), "a path outside the copy");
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
        standby.apply(1, difference_cached(&paths, &no_env(), &standby.manifest(), &mut cache)).unwrap();
        assert_eq!((cache.whole_reads, cache.tail_reads), (2, 0));
        let again = difference_cached(&paths, &no_env(), &standby.manifest(), &mut cache);
        assert!(again.is_empty(), "nothing changed");
        assert_eq!((cache.whole_reads, cache.tail_reads), (2, 0), "and nothing was read");

        let mut log = std::fs::OpenOptions::new().append(true).open(paths.home.join("sessions/s.jsonl")).unwrap();
        log.write_all(b"{\"b\":2}\n").unwrap();
        drop(log);
        let fresh = difference(&paths, &no_env(), &standby.manifest());
        let cached = difference_cached(&paths, &no_env(), &standby.manifest(), &mut cache);
        assert_eq!((cache.whole_reads, cache.tail_reads), (2, 1), "only the tail was read");
        let view = |pieces: &[Piece]| -> Vec<(Entry, Vec<u8>)> {
            pieces.iter().map(|piece| (piece.entry.clone(), piece.bytes.clone())).collect()
        };
        assert_eq!(view(&cached), view(&fresh), "the same pieces as from nothing");
        assert_eq!(cached[0].entry.change, Change::Append { offset: 8 });
        assert_eq!(cached[0].entry.sha, sha(b"{\"a\":1}\n{\"b\":2}\n"));
        standby.apply(1, cached).unwrap();
        assert_eq!(
            std::fs::read_to_string(node.standby().join("home/sessions/s.jsonl")).unwrap(),
            "{\"a\":1}\n{\"b\":2}\n"
        );
        assert!(difference_cached(&paths, &no_env(), &standby.manifest(), &mut cache).is_empty());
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
        standby.apply(1, difference_cached(&paths, &no_env(), &standby.manifest(), &mut cache)).unwrap();

        // The same inode (truncated and written), sorted anew and longer.
        let rewritten = "{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n";
        write(&paths, "stores/x.jsonl", rewritten);
        let pieces = difference_cached(&paths, &no_env(), &standby.manifest(), &mut cache);
        let entry = &pieces.iter().find(|piece| piece.entry.path == "stores/x.jsonl").unwrap().entry;
        assert_eq!(entry.change, Change::Whole, "not a tail of the old file");
        assert_eq!(entry.sha, sha(rewritten.as_bytes()));
        assert_eq!(cache.tail_reads, 0);
        standby.apply(1, pieces).unwrap();
        assert_eq!(std::fs::read_to_string(node.standby().join("home/stores/x.jsonl")).unwrap(), rewritten);

        // And the cache now describes the new file: a real append after it is a tail again.
        let mut log = std::fs::OpenOptions::new().append(true).open(paths.home.join("stores/x.jsonl")).unwrap();
        log.write_all(b"{\"d\":4}\n").unwrap();
        drop(log);
        let pieces = difference_cached(&paths, &no_env(), &standby.manifest(), &mut cache);
        assert_eq!(pieces[0].entry.change, Change::Append { offset: rewritten.len() as u64 });
        standby.apply(1, pieces).unwrap();
        assert_eq!(
            std::fs::read(node.standby().join("home/stores/x.jsonl")).unwrap(),
            std::fs::read(paths.home.join("stores/x.jsonl")).unwrap()
        );
    }

    /// A log replaced by another file (a rename, as a whole-file write does) whose bytes at the
    /// old end happen to match is not read as a tail of the old inode; and the vault's index,
    /// rewritten whole by its saver, always goes whole even when it grew from the same start.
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
        standby.apply(1, difference_cached(&paths, &no_env(), &standby.manifest(), &mut cache)).unwrap();

        // A different file renamed into place: a different start, the same bytes at the old end.
        let replaced = format!("{{\"b\":\"{}\"}}\n{{\"more\":1}}\n", "z".repeat(80));
        assert_eq!(replaced.as_bytes()[old.len() - 64..old.len()], old.as_bytes()[old.len() - 64..]);
        nypi_vault::atomic::write(&paths.home.join("stores/y.jsonl"), replaced.as_bytes()).unwrap();
        let index = "{\"path\":\"a.md\"}\n{\"path\":\"b.md\"}\n";
        nypi_vault::atomic::write(&paths.home.join("vault/.index.jsonl"), index.as_bytes()).unwrap();
        let pieces = difference_cached(&paths, &no_env(), &standby.manifest(), &mut cache);
        let change = |path: &str| pieces.iter().find(|piece| piece.entry.path == path).unwrap().entry.change.clone();
        assert_eq!(change("stores/y.jsonl"), Change::Whole);
        assert_eq!(change("vault/.index.jsonl"), Change::Whole, "the index is never appended to");
        assert_eq!(cache.tail_reads, 0);
        standby.apply(1, pieces).unwrap();
        assert_eq!(std::fs::read_to_string(node.standby().join("home/stores/y.jsonl")).unwrap(), replaced);
        assert_eq!(std::fs::read_to_string(node.standby().join("home/vault/.index.jsonl")).unwrap(), index);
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
        standby.apply(1, difference(&paths, &settings, &standby.manifest())).unwrap();
        let before_outside = std::fs::read_to_string(&my_env).unwrap();
        let own = MeshSettings { env_files: vec![my_env.display().to_string()], ..Default::default() };
        let promoted = promote(&node, &own, 2).unwrap();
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
        send(hub, &standby, 1).unwrap();
        if let Some(map) = map {
            std::fs::write(node.standby().join("env-map.json"), map.to_string()).unwrap();
        }
        promote(node, own, 2).unwrap();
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
