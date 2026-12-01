//! The secret store (decision D77): passwords, API keys, and tokens Lucia is trusted to use but
//! never to see. Each is named by an opaque handle, `cred://<scope>/<name>`, which is all that
//! ever appears in a prompt, a note, the asset registry, or a tool call. The values live in one
//! file, `secrets.enc`, sealed entry by entry with ChaCha20-Poly1305 under a master key that is
//! kept apart from it (the login keychain on a Mac, an owner-only file elsewhere). A tool that
//! needs a secret asks the harness to use it (`http_request`'s `auth`), under the Inspector's
//! approval, and whatever comes back is scrubbed of every secret's value before the model, the
//! session, or the audit log sees it (`SecretScrubber`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

/// How every handle begins.
pub const SCHEME: &str = "cred://";
/// A value shorter than this is not searched for in output: it would match by chance.
const MIN_SCRUBBED: usize = 6;
const KEYCHAIN_SERVICE: &str = "sh.nypi.secrets";
const KEYCHAIN_ACCOUNT: &str = "master";

/// The name of one secret: a scope (a service, a host) and a name within it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Handle {
    pub scope: String,
    pub name: String,
}

impl Handle {
    /// Read `cred://scope/name`, or `scope/name` as the owner types it.
    pub fn parse(text: &str) -> Result<Handle, String> {
        let text = text.trim();
        let rest = text.strip_prefix(SCHEME).unwrap_or(text);
        let allowed = |part: &str| {
            !part.is_empty()
                && part.len() <= 64
                && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        };
        match rest.split_once('/') {
            Some((scope, name)) if allowed(scope) && allowed(name) => {
                Ok(Handle { scope: scope.to_string(), name: name.to_string() })
            }
            _ => Err(format!(
                "{text} is not a secret handle: write cred://<scope>/<name>, each of letters, digits, `.`, `_`, `-`"
            )),
        }
    }
}

impl std::fmt::Display for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{SCHEME}{}/{}", self.scope, self.name)
    }
}

/// A secret's value. It has no `Display`, and `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    /// The value, for the one place that hands it to the outside (a request's header).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

#[derive(Serialize, Deserialize)]
struct Sealed {
    /// Base64 of the 96-bit nonce, new for every write.
    nonce: String,
    /// Base64 of the ciphertext and its tag.
    sealed: String,
    updated: String,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    entries: BTreeMap<String, Sealed>,
}

impl Default for File {
    fn default() -> Self {
        File { version: 1, entries: BTreeMap::new() }
    }
}

pub struct SecretStore {
    path: PathBuf,
    key: [u8; 32],
}

impl std::fmt::Debug for SecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretStore").field("path", &self.path).field("key", &"<redacted>").finish()
    }
}

impl SecretStore {
    /// The store in `path`, sealed with `key`: for tests, and for whoever provisions the key
    /// itself. Nothing is read until a secret is asked for.
    pub fn with_master_key(path: PathBuf, key: [u8; 32]) -> SecretStore {
        SecretStore { path, key }
    }

    /// The store of the NyPi home `home`, with its master key found or made (`master_key`).
    pub fn open(home: &Path) -> anyhow::Result<SecretStore> {
        Ok(SecretStore { path: home.join("secrets.enc"), key: master_key(home)? })
    }

    fn cipher(&self) -> anyhow::Result<LessSafeKey> {
        let key =
            UnboundKey::new(&CHACHA20_POLY1305, &self.key).map_err(|_| anyhow!("the master key is not usable"))?;
        Ok(LessSafeKey::new(key))
    }

    fn load(&self) -> anyhow::Result<File> {
        match std::fs::read(&self.path) {
            Ok(bytes) => self.parse(&bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(File::default()),
            Err(error) => Err(error).with_context(|| format!("cannot read {}", self.path.display())),
        }
    }

    fn parse(&self, bytes: &[u8]) -> anyhow::Result<File> {
        serde_json::from_slice(bytes)
            .with_context(|| format!("{} is not a secret store this version reads", self.path.display()))
    }

    /// Read the store, change it, and write it whole (owner-only, through a draft of its own and
    /// a rename), under the file's write lock, so two changes in one process never start from
    /// the same version and lose one. `change` says whether it changed anything.
    fn change<T>(&self, change: impl FnOnce(&mut File) -> (bool, T)) -> anyhow::Result<T> {
        let mut failed = None;
        let out = crate::atomic::update(&self.path, true, |before| {
            let mut file = match before {
                None => File::default(),
                Some(bytes) => match self.parse(&bytes) {
                    Ok(file) => file,
                    Err(error) => {
                        failed = Some(error);
                        return Err(std::io::Error::other("unreadable store"));
                    }
                },
            };
            let (changed, out) = change(&mut file);
            if !changed {
                return Ok((None, Some(out)));
            }
            let bytes = serde_json::to_vec_pretty(&file).map_err(std::io::Error::other)?;
            Ok((Some(bytes), Some(out)))
        });
        match (out, failed) {
            (_, Some(error)) => Err(error),
            (Ok(out), None) => Ok(out.expect("given back whenever the change ran")),
            (Err(error), None) => Err(error).with_context(|| format!("cannot write {}", self.path.display())),
        }
    }

    /// Keep `value` under `handle`, replacing what was there.
    pub fn set(&self, handle: &Handle, value: &str) -> anyhow::Result<()> {
        if value.is_empty() {
            bail!("an empty secret is no secret");
        }
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).map_err(|_| anyhow!("the system gave no random bytes"))?;
        let mut sealed = value.as_bytes().to_vec();
        // The handle is bound into the seal, so an entry moved under another name does not open.
        self.cipher()?
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(handle.to_string().into_bytes()),
                &mut sealed,
            )
            .map_err(|_| anyhow!("the secret could not be sealed"))?;
        let entry = Sealed { nonce: STANDARD.encode(nonce), sealed: STANDARD.encode(sealed), updated: now() };
        self.change(|file| {
            file.entries.insert(format!("{}/{}", handle.scope, handle.name), entry);
            (true, ())
        })
    }

    fn open_entry(&self, handle: &Handle, entry: &Sealed) -> anyhow::Result<Secret> {
        let nonce: [u8; NONCE_LEN] = STANDARD
            .decode(&entry.nonce)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| anyhow!("{handle} is damaged in the store"))?;
        let mut sealed = STANDARD.decode(&entry.sealed).map_err(|_| anyhow!("{handle} is damaged in the store"))?;
        let opened = self
            .cipher()?
            .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::from(handle.to_string().into_bytes()), &mut sealed)
            .map_err(|_| anyhow!("{handle} does not open with this master key"))?;
        Ok(Secret(String::from_utf8_lossy(opened).into_owned()))
    }

    /// The secret under `handle`, or None when there is none.
    pub fn get(&self, handle: &Handle) -> anyhow::Result<Option<Secret>> {
        let file = self.load()?;
        match file.entries.get(&format!("{}/{}", handle.scope, handle.name)) {
            Some(entry) => self.open_entry(handle, entry).map(Some),
            None => Ok(None),
        }
    }

    /// Take the secret under `handle` away. False when there was none.
    pub fn remove(&self, handle: &Handle) -> anyhow::Result<bool> {
        self.change(|file| {
            let removed = file.entries.remove(&format!("{}/{}", handle.scope, handle.name)).is_some();
            (removed, removed)
        })
    }

    /// Every handle and when it was last set. Never a value.
    pub fn list(&self) -> anyhow::Result<Vec<(Handle, String)>> {
        let file = self.load()?;
        Ok(file
            .entries
            .iter()
            .filter_map(|(name, entry)| Handle::parse(name).ok().map(|handle| (handle, entry.updated.clone())))
            .collect())
    }

    /// Every secret that opens, for the scrubber: output is searched for all of them, not only
    /// the one a call used.
    pub fn all(&self) -> Vec<(Handle, Secret)> {
        self.all_read().unwrap_or_default()
    }

    /// Every secret that opens, or why the store could not be read at all (so a reader that
    /// keeps what it knew can tell a store that cannot be read now from one that holds none).
    fn all_read(&self) -> anyhow::Result<Vec<(Handle, Secret)>> {
        let file = self.load()?;
        Ok(file
            .entries
            .iter()
            .filter_map(|(name, entry)| {
                let handle = Handle::parse(name).ok()?;
                let secret = self.open_entry(&handle, entry).ok()?;
                Some((handle, secret))
            })
            .collect())
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn key_from_hex(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    if text.len() != 64 {
        return None;
    }
    let mut key = [0u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(key)
}

fn hex(key: &[u8; 32]) -> String {
    key.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The master key of the NyPi home `home`, made on first use. On a Mac with the default home it
/// is an entry of the login keychain (`sh.nypi.secrets`), so the key is not on the same disk in
/// the clear as the store it opens. Anywhere else (Linux, a host with no keychain session, a
/// home other than the default one, `NYPI_SECRETS_KEYCHAIN=off`), or once `secrets.key` exists,
/// it is that owner-only file, which `Protected` keeps every tool from reading.
pub fn master_key(home: &Path) -> anyhow::Result<[u8; 32]> {
    let file = home.join("secrets.key");
    if let Ok(text) = std::fs::read_to_string(&file) {
        return key_from_hex(&text).ok_or_else(|| anyhow!("{} does not hold a master key", file.display()));
    }
    let default_home = dirs::home_dir().map(|user| user.join(".nypi"));
    let keychain = cfg!(target_os = "macos")
        && default_home.as_deref() == Some(home)
        && !matches!(std::env::var("NYPI_SECRETS_KEYCHAIN").as_deref(), Ok("off"));
    if keychain {
        if let Some(key) = keychain_read() {
            return Ok(key);
        }
        let key = new_key()?;
        if keychain_write(&key) {
            return Ok(key);
        }
    }
    let key = new_key()?;
    // Two processes (or threads) making the first key at once: one key is published whole, and
    // the other takes it rather than sealing secrets under a key nobody keeps.
    match write_key_file(&file, &key) {
        Ok(()) => Ok(key),
        Err(error) => match std::fs::read_to_string(&file) {
            Ok(text) => key_from_hex(&text).ok_or_else(|| anyhow!("{} does not hold a master key", file.display())),
            Err(_) => Err(error),
        },
    }
}

/// Keep `key` as the master key of the NyPi home `home`, where `master_key` will find it: the
/// login keychain when `master_key` would use it, else `secrets.key`, replaced (decision D95: the
/// hub's store moved here with its key). The key is never an argument or a line of a log.
pub fn install_master_key(home: &Path, key: &[u8; 32]) -> anyhow::Result<()> {
    let file = home.join("secrets.key");
    let default_home = dirs::home_dir().map(|user| user.join(".nypi"));
    let keychain = cfg!(target_os = "macos")
        && default_home.as_deref() == Some(home)
        && !matches!(std::env::var("NYPI_SECRETS_KEYCHAIN").as_deref(), Ok("off"));
    if keychain && keychain_write(key) {
        // The keychain holds the new key durably (it read back), so the file may go now.
        let _ = std::fs::remove_file(&file);
        return Ok(());
    }
    // Renamed over the old file whole, so the old key stays until the new one is on disk.
    crate::atomic::write_private(&file, hex(key).as_bytes()).with_context(|| format!("cannot write {}", file.display()))
}

/// The key as 64 hex characters and back, for carrying it between machines.
pub fn key_to_hex(key: &[u8; 32]) -> String {
    hex(key)
}

pub fn key_from_text(text: &str) -> Option<[u8; 32]> {
    key_from_hex(text)
}

fn new_key() -> anyhow::Result<[u8; 32]> {
    let mut key = [0u8; 32];
    SystemRandom::new().fill(&mut key).map_err(|_| anyhow!("the system gave no random bytes"))?;
    Ok(key)
}

/// Publish a first key at `file`, whole, only when there is none: written and synced in a draft
/// of its own, then linked into place, which fails when another writer got there first (a reader
/// never sees an empty or half-written key, and no key is replaced).
fn write_key_file(file: &Path, key: &[u8; 32]) -> anyhow::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut bytes = [0u8; 8];
    SystemRandom::new().fill(&mut bytes).map_err(|_| anyhow!("the system gave no random bytes"))?;
    let draft = file.with_file_name(format!(".secrets.key.{}-{}.tmp", std::process::id(), u64::from_le_bytes(bytes)));
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true).mode(0o600);
        let mut handle = options.open(&draft)?;
        std::io::Write::write_all(&mut handle, hex(key).as_bytes())?;
        handle.sync_all()?;
        std::fs::hard_link(&draft, file)
    })();
    let _ = std::fs::remove_file(&draft);
    written.with_context(|| format!("cannot write {}", file.display()))
}

fn keychain_read() -> Option<[u8; 32]> {
    let output = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-a", KEYCHAIN_ACCOUNT, "-w"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    output.status.success().then(|| key_from_hex(&String::from_utf8_lossy(&output.stdout))).flatten()
}

/// Store the key through `security -i`, which reads the command from its input, so the key is
/// never an argument another process could list.
fn keychain_write(key: &[u8; 32]) -> bool {
    use std::io::Write;
    let spawned = std::process::Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = spawned else { return false };
    let command = format!("add-generic-password -U -s {KEYCHAIN_SERVICE} -a {KEYCHAIN_ACCOUNT} -w {}\n", hex(key));
    let wrote = child.stdin.take().is_some_and(|mut input| input.write_all(command.as_bytes()).is_ok());
    let done = child.wait().is_ok_and(|status| status.success());
    // Believed only when it reads back: a locked or absent keychain must fall back to the file.
    wrote && done && keychain_read().as_ref() == Some(key)
}

/// Takes every secret's value out of text on its way to the model, the session, and the logs,
/// leaving the handle in its place. It looks for the value as it is and as base64 of it (the
/// forms a server echoes a credential back in); a caller that sent a derived form (the
/// `user:password` of Basic auth) adds that form with `also`.
#[derive(Clone, Default)]
pub struct SecretScrubber {
    /// What to look for and what to put there, longest first, so a value that contains another
    /// is replaced whole.
    needles: Vec<(String, String)>,
}

impl std::fmt::Debug for SecretScrubber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretScrubber({} forms)", self.needles.len())
    }
}

impl SecretScrubber {
    pub fn new(secrets: impl IntoIterator<Item = (Handle, Secret)>) -> SecretScrubber {
        let mut scrubber = SecretScrubber::default();
        for (handle, secret) in secrets {
            scrubber.also(&handle, secret.expose());
        }
        scrubber
    }

    /// Also look for `form`, which gives away the secret `handle` names, and for its base64.
    pub fn also(&mut self, handle: &Handle, form: &str) {
        if form.len() < MIN_SCRUBBED {
            return;
        }
        let replacement = format!("[REDACTED:{handle}]");
        let encoded =
            [STANDARD.encode(form), STANDARD_NO_PAD.encode(form), URL_SAFE.encode(form), URL_SAFE_NO_PAD.encode(form)];
        for needle in std::iter::once(form.to_string()).chain(encoded) {
            if !self.needles.iter().any(|(known, _)| *known == needle) {
                self.needles.push((needle, replacement.clone()));
            }
        }
        self.needles.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.0.cmp(&b.0)));
    }

    pub fn scrub(&self, text: &str) -> String {
        let mut clean = text.to_string();
        for (needle, replacement) in &self.needles {
            if clean.contains(needle.as_str()) {
                clean = clean.replace(needle.as_str(), replacement);
            }
        }
        clean
    }

    /// Scrub every string inside a JSON value, object keys included, in place. Structured
    /// records are scrubbed this way, before they are serialized: once a value is JSON text, a
    /// secret holding a newline, a quote, a backslash, or a tab is escaped (`\n`, `\"`) and no
    /// longer matches, and a replacement made inside the text could break its syntax.
    pub fn scrub_value(&self, value: &mut serde_json::Value) {
        if self.needles.is_empty() {
            return;
        }
        match value {
            serde_json::Value::String(text) => {
                if self.needles.iter().any(|(needle, _)| text.contains(needle.as_str())) {
                    *text = self.scrub(text);
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(|item| self.scrub_value(item)),
            serde_json::Value::Object(fields) => {
                let dirty_keys =
                    fields.keys().any(|key| self.needles.iter().any(|(needle, _)| key.contains(needle.as_str())));
                if dirty_keys {
                    let taken = std::mem::take(fields);
                    for (key, mut field) in taken {
                        self.scrub_value(&mut field);
                        fields.insert(self.scrub(&key), field);
                    }
                } else {
                    fields.values_mut().for_each(|field| self.scrub_value(field));
                }
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
        }
    }

    /// `value` as JSON text, every string in it scrubbed first (see [`SecretScrubber::scrub_value`]).
    pub fn scrub_json<T: Serialize + ?Sized>(&self, value: &T) -> serde_json::Result<String> {
        let mut value = serde_json::to_value(value)?;
        self.scrub_value(&mut value);
        serde_json::to_string(&value)
    }

    /// Whether any secret is known: with none, scrubbing changes nothing.
    pub fn is_empty(&self) -> bool {
        self.needles.is_empty()
    }

    /// Where the longest end of `text` that could be the start of a secret begins (a byte
    /// index; `text.len()` when no end could be). Text streamed in pieces is safe to pass on
    /// only up to there: the rest may become a secret with the next piece (decision D101).
    pub fn unsafe_from(&self, text: &str) -> usize {
        let longest = self.needles.iter().map(|(needle, _)| needle.len()).max().unwrap_or(0);
        // A whole secret in the text is scrubbed whole: a cut never falls inside one.
        let whole: Vec<(usize, usize)> = self
            .needles
            .iter()
            .flat_map(|(needle, _)| text.match_indices(needle.as_str()).map(|(at, found)| (at, at + found.len())))
            .collect();
        let earliest = text.len().saturating_sub(longest.saturating_sub(1));
        (earliest..text.len())
            .filter(|start| text.is_char_boundary(*start))
            .find(|&start| {
                let rest = &text.as_bytes()[start..];
                let grows = self
                    .needles
                    .iter()
                    .any(|(needle, _)| needle.len() > rest.len() && needle.as_bytes().starts_with(rest));
                grows && !whole.iter().any(|&(from, to)| from < start && start < to)
            })
            .unwrap_or(text.len())
    }
}

/// Scrubs text that arrives in pieces, such as a model's reply streamed to a viewer (decision
/// D101): a secret split across two pieces is never passed on in part. Each piece hands back
/// what has become safe, scrubbed; what may still grow into a secret waits for the next piece,
/// or for [`StreamScrub::finish`].
#[derive(Clone, Debug, Default)]
pub struct StreamScrub {
    /// What came in and was not passed on yet.
    held: String,
}

impl StreamScrub {
    /// Take in `piece`; returns the scrubbed text that is safe to pass on now.
    pub fn push(&mut self, scrubber: &SecretScrubber, piece: &str) -> String {
        self.held.push_str(piece);
        let safe = scrubber.unsafe_from(&self.held);
        let ready: String = self.held.drain(..safe).collect();
        scrubber.scrub(&ready)
    }

    /// The end of the stream: whatever was held, scrubbed.
    pub fn finish(&mut self, scrubber: &SecretScrubber) -> String {
        scrubber.scrub(&std::mem::take(&mut self.held))
    }

    /// Whether text is held back, waiting to see if it grows into a secret.
    pub fn holding(&self) -> bool {
        !self.held.is_empty()
    }
}

/// The scrubber of a NyPi home's store, kept as current as the store (decision D87): a process
/// that runs for days (the daemon, the board) scrubs a secret `nypi secrets set` added after it
/// began. It notes the file's modification time and size, and reloads the store only when the
/// file appears or either changes; while there is no file it asks for no key (nor the keychain).
pub struct LiveScrubber {
    path: PathBuf,
    home: PathBuf,
    held: std::sync::Mutex<Held>,
    /// How long a store that could not be opened waits before it is tried again.
    retry: std::time::Duration,
}

/// What a live scrubber knows of its store.
#[derive(Default)]
struct Held {
    /// The file as it was when `scrubber` was made from it.
    seen: Option<FileSeen>,
    scrubber: std::sync::Arc<SecretScrubber>,
    /// When the store last failed to open: tried again after `retry`, not at every scrub (on a
    /// Mac each try may ask the keychain), and not only once the file changes (the failure may
    /// have been the keychain's, or a read's, and pass).
    failed: Option<std::time::Instant>,
}

/// A file's modification time and size, as last seen.
type FileSeen = (std::time::SystemTime, u64);

impl std::fmt::Debug for LiveScrubber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LiveScrubber({})", self.path.display())
    }
}

impl LiveScrubber {
    /// The scrubber of the store in the NyPi home `home` (`secrets.enc`).
    pub fn new(home: &Path) -> LiveScrubber {
        LiveScrubber {
            path: home.join("secrets.enc"),
            home: home.to_path_buf(),
            held: Default::default(),
            retry: std::time::Duration::from_secs(5),
        }
    }

    /// One that never reloads: for a store opened elsewhere, and for tests.
    pub fn fixed(scrubber: SecretScrubber) -> LiveScrubber {
        LiveScrubber {
            path: PathBuf::new(),
            home: PathBuf::new(),
            held: std::sync::Mutex::new(Held { scrubber: std::sync::Arc::new(scrubber), ..Held::default() }),
            retry: std::time::Duration::ZERO,
        }
    }

    /// The scrubber as the store reads now.
    pub fn current(&self) -> std::sync::Arc<SecretScrubber> {
        let mut held = self.held.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.path.as_os_str().is_empty() {
            return held.scrubber.clone();
        }
        let seen = std::fs::metadata(&self.path)
            .ok()
            .map(|meta| (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len()));
        let waiting = held.failed.is_some_and(|failed| failed.elapsed() < self.retry);
        if seen != held.seen && !waiting {
            // Gone: nothing is left to scrub. Changed: read it again. A store that cannot be
            // opened now keeps what was known and is not taken as seen, so it is tried again.
            let fresh = match seen {
                None => Ok(SecretScrubber::default()),
                Some(_) => SecretStore::open(&self.home).and_then(|store| store.all_read()).map(SecretScrubber::new),
            };
            match fresh {
                Ok(fresh) => {
                    held.scrubber = std::sync::Arc::new(fresh);
                    held.seen = seen;
                    held.failed = None;
                }
                Err(_) => held.failed = Some(std::time::Instant::now()),
            }
        }
        held.scrubber.clone()
    }

    pub fn scrub(&self, text: &str) -> String {
        self.current().scrub(text)
    }

    /// See [`SecretScrubber::scrub_value`].
    pub fn scrub_value(&self, value: &mut serde_json::Value) {
        self.current().scrub_value(value)
    }

    /// See [`SecretScrubber::scrub_json`].
    pub fn scrub_json<T: Serialize + ?Sized>(&self, value: &T) -> serde_json::Result<String> {
        self.current().scrub_json(value)
    }
}

/// Where a raw secret was seen, told without showing it: what it looks like, the 1-based line it
/// is on, and a hint that keeps the middle of the value out (`sk-…9z (len 48)`), so the one who
/// wrote the text can find the line without the secret being repeated back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretHit {
    pub what: &'static str,
    pub line: usize,
    pub masked: String,
}

/// Whether `text` looks like it holds a raw secret rather than a handle: a vendor's key prefix,
/// a private key's header, a bearer token, a password in a URL, or a long run of high-entropy
/// characters. Used to keep secrets out of the asset registry and the notes that name them.
pub fn looks_secret(text: &str) -> Option<&'static str> {
    find_secret_hit(text).map(|hit| hit.what)
}

/// What `looks_secret` finds, with the line it is on and a masked hint.
pub fn find_secret_hit(text: &str) -> Option<SecretHit> {
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY") {
        let line = text.lines().position(|line| line.contains("-----BEGIN")).unwrap_or(0) + 1;
        return Some(SecretHit { what: "a private key", line, masked: "-----BEGIN… (private key)".into() });
    }
    for (index, line) in text.lines().enumerate() {
        let spans = line.split(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | '<' | '>' | '[' | ']' | ',' | ';' | '|')
        });
        for span in spans {
            if let Some((what, value)) = span_hit(span) {
                return Some(SecretHit { what, line: index + 1, masked: mask(value) });
            }
        }
    }
    // ASCII lowering keeps byte offsets, so `at` points into `text` as well.
    // Every mention is looked at: prose that says "bearer" before a real token must not hide it.
    let lower = text.to_ascii_lowercase();
    for (at, _) in lower.match_indices("bearer ") {
        let rest = &text[at + "bearer ".len()..];
        let token = rest.split_whitespace().next().unwrap_or_default();
        if token.len() >= 16 {
            let start = at + "bearer ".len() + rest.find(token).unwrap_or(0);
            let line = text[..start].matches('\n').count() + 1;
            return Some(SecretHit { what: "a bearer token", line, masked: mask(token) });
        }
    }
    None
}

/// The secret in one span of a line, if any, and the value that is it.
fn span_hit(span: &str) -> Option<(&'static str, &str)> {
    match url_start(span) {
        Some(at) => words_hit(&span[..at]).or_else(|| url_hit(&span[at..])),
        None => words_hit(span),
    }
}

/// Where a URL (`scheme://`) begins in `span`.
fn url_start(span: &str) -> Option<usize> {
    let marker = span.find("://")?;
    let start = span[..marker]
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        .last()
        .map(|(at, _)| at)?;
    span[start..].starts_with(|c: char| c.is_ascii_alphabetic()).then_some(start)
}

/// Text that is not a URL, taken word by word: `KEY=value` and `name: value` both split.
fn words_hit(text: &str) -> Option<(&'static str, &str)> {
    text.split(['=', ':']).find_map(|word| value_hit(word).map(|what| (what, word)))
}

/// A URL is read by its parts. Its scheme, host, and path are names, never a key, however random
/// they look (a video's id, a commit hash); a password in its user part and the values of its
/// query and fragment are where a secret rides along.
fn url_hit(url: &str) -> Option<(&'static str, &str)> {
    let after = &url[url.find("://")? + 3..];
    let authority_end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let authority = &after[..authority_end];
    if let Some(at) = authority.rfind('@') {
        let userinfo = &authority[..at];
        let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
        if !password.is_empty() && !placeholder(password) {
            return Some(("credentials in a URL", password));
        }
        if let Some(what) = value_hit(user) {
            return Some((what, user));
        }
    }
    let rest = &after[authority_end..];
    let (before_fragment, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let query = before_fragment.split_once('?').map(|(_, query)| query).unwrap_or_default();
    let query_values = query.split('&').map(|part| part.split_once('=').map(|(_, value)| value).unwrap_or(part));
    let fragment_values = fragment.split('&').filter_map(|part| part.split_once('=').map(|(_, value)| value));
    query_values.chain(fragment_values).find_map(|value| match url_start(value) {
        Some(_) => span_hit(value),
        None => value_hit(value).map(|what| (what, value)),
    })
}

/// A password in a URL that only stands for one (`<password>`, `${PASS}`, `***`).
fn placeholder(password: &str) -> bool {
    const WORDS: [&str; 9] =
        ["password", "passwd", "pass", "pwd", "secret", "token", "changeme", "redacted", "example"];
    password.starts_with(['<', '{', '[', '$'])
        || password.ends_with(['>', '}', ']'])
        || password.chars().all(|c| matches!(c, '*' | 'x' | 'X' | '.'))
        || WORDS.contains(&password.to_ascii_lowercase().as_str())
}

/// One word: a vendor's key, or a long high-entropy run that is not a path.
fn value_hit(word: &str) -> Option<&'static str> {
    const PREFIXES: [(&str, &str); 9] = [
        ("sk-", "an API key (sk-...)"),
        ("ghp_", "a GitHub token"),
        ("gho_", "a GitHub token"),
        ("github_pat_", "a GitHub token"),
        ("xoxb-", "a Slack token"),
        ("xoxp-", "a Slack token"),
        ("AKIA", "an AWS access key"),
        ("AIza", "a Google API key"),
        ("glpat-", "a GitLab token"),
    ];
    let token_like = word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '='));
    if !token_like {
        return None;
    }
    for (prefix, what) in PREFIXES {
        if word.starts_with(prefix) && word.len() >= prefix.len() + 12 {
            return Some(what);
        }
    }
    if word.len() >= 32 && !path_like(word) && entropy(word) >= 4.0 {
        return Some("a long random string, as a key or token is");
    }
    None
}

/// A file, model, or repository path (`/var/lib/app/data/out.json`, `org/model-v3-turbo`),
/// which reads as random by its letters alone. Two or more separators with every segment short
/// is a path; so is one separator between two names that carry a `-`, `_`, or `.`, which the
/// standard base64 alphabet never does. A `+` or a segment of 32 or more is never a path's.
fn path_like(word: &str) -> bool {
    if word.contains('+') || !word.split('/').all(|segment| segment.len() < 32) {
        return false;
    }
    let named = |segment: &str| segment.contains(['-', '_', '.']);
    match word.matches('/').count() {
        0 => false,
        1 => word.split('/').filter(|segment| !segment.is_empty()).all(named),
        _ => true,
    }
}

/// A hint at a secret that shows at most its first three and last two characters, and only when
/// it is long enough that those few say nothing of the rest.
fn mask(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let len = chars.len();
    if len < 12 {
        return format!("… (len {len})");
    }
    let head: String = chars[..3].iter().collect();
    let tail: String = chars[len - 2..].iter().collect();
    format!("{head}…{tail} (len {len})")
}

/// Shannon entropy of `text`, in bits per character.
fn entropy(text: &str) -> f64 {
    let mut counts: BTreeMap<char, usize> = BTreeMap::new();
    for c in text.chars() {
        *counts.entry(c).or_default() += 1;
    }
    let total = text.chars().count() as f64;
    counts.values().map(|count| *count as f64 / total).map(|p| -p * p.log2()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, SecretStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SecretStore::with_master_key(dir.path().join("secrets.enc"), [7u8; 32]);
        (dir, store)
    }

    #[test]
    fn structured_scrubbing_catches_secrets_json_text_would_escape() {
        let pem = "-----BEGIN KEY-----\nabc\"def\\ghi\tjkl\n-----END KEY-----";
        let scrubber = SecretScrubber::new([(Handle::parse("cred://tls/key").unwrap(), Secret::new(pem))]);
        let record = serde_json::json!({"text": format!("key: {pem}"), "nested": [{"note": pem}], pem: 1, "n": 3});
        // Scrubbing the JSON text misses it: the newline, quote, backslash, and tab are escaped there.
        let text = serde_json::to_string(&record).unwrap();
        assert!(!scrubber.scrub(&text).contains("[REDACTED"), "text scrubbing cannot see an escaped value");
        let clean = scrubber.scrub_json(&record).unwrap();
        assert!(!clean.contains("abc") && !clean.contains("jkl"), "{clean}");
        let read: serde_json::Value = serde_json::from_str(&clean).expect("still valid JSON");
        assert_eq!(read["text"], "key: [REDACTED:cred://tls/key]");
        assert_eq!(read["nested"][0]["note"], "[REDACTED:cred://tls/key]");
        assert_eq!(read["[REDACTED:cred://tls/key]"], 1);
        assert_eq!(read["n"], 3);
        let live = LiveScrubber::fixed(scrubber);
        let mut value = serde_json::json!(["a", pem]);
        live.scrub_value(&mut value);
        assert_eq!(value, serde_json::json!(["a", "[REDACTED:cred://tls/key]"]));
    }

    #[test]
    fn every_bearer_mention_is_looked_at() {
        let text = "Send it as a bearer token, as before.\nAuthorization: Bearer abcdef0123456789abcdef0123";
        let hit = find_secret_hit(text).expect("the real token after the prose");
        assert_eq!((hit.what, hit.line), ("a bearer token", 2));
        assert!(find_secret_hit("use a bearer token here, a bearer one").is_none());
    }

    #[test]
    fn handles_are_read_strictly_and_written_one_way() {
        let handle = Handle::parse("cred://github/lucia-bot").unwrap();
        assert_eq!((handle.scope.as_str(), handle.name.as_str()), ("github", "lucia-bot"));
        assert_eq!(Handle::parse("github/lucia-bot").unwrap().to_string(), "cred://github/lucia-bot");
        for bad in ["cred://github", "cred:///x", "a/b/c", "git hub/x", "../etc/passwd", ""] {
            assert!(Handle::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn secrets_are_sealed_on_disk_and_open_only_with_their_key_and_name() {
        let (dir, store) = store();
        let handle = Handle::parse("cred://api/main").unwrap();
        assert!(store.get(&handle).unwrap().is_none());
        store.set(&handle, "tok-4f9a-very-secret").unwrap();
        store.set(&Handle::parse("cred://mail/smtp").unwrap(), "hunter2-password").unwrap();
        let on_disk = std::fs::read_to_string(dir.path().join("secrets.enc")).unwrap();
        assert!(!on_disk.contains("tok-4f9a") && !on_disk.contains("hunter2"), "values are sealed: {on_disk}");
        assert_eq!(store.get(&handle).unwrap().unwrap().expose(), "tok-4f9a-very-secret");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("secrets.enc")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // Listed by handle and time only; debug output shows no value.
        let listed = store.list().unwrap();
        assert_eq!(
            listed.iter().map(|(h, _)| h.to_string()).collect::<Vec<_>>(),
            ["cred://api/main", "cred://mail/smtp"]
        );
        assert!(!format!("{:?} {store:?}", store.get(&handle).unwrap()).contains("tok-4f9a"));

        // Another key does not open it, and neither does the entry under another name.
        let other = SecretStore::with_master_key(dir.path().join("secrets.enc"), [8u8; 32]);
        assert!(other.get(&handle).is_err());
        assert!(other.all().is_empty());
        let moved = on_disk.replace("\"api/main\"", "\"api/other\"");
        std::fs::write(dir.path().join("secrets.enc"), moved).unwrap();
        assert!(store.get(&Handle::parse("api/other").unwrap()).is_err(), "the handle is part of the seal");
        std::fs::write(dir.path().join("secrets.enc"), on_disk).unwrap();

        assert!(store.remove(&handle).unwrap() && !store.remove(&handle).unwrap());
        assert_eq!(store.all().len(), 1);
    }

    #[test]
    fn the_scrubber_takes_values_out_in_every_form_a_server_echoes() {
        let handle = Handle::parse("cred://api/main").unwrap();
        let mut scrubber = SecretScrubber::new([(handle.clone(), Secret::new("tok-4f9a-very-secret"))]);
        let encoded = STANDARD.encode("tok-4f9a-very-secret");
        let echoed = format!("Authorization: Bearer tok-4f9a-very-secret\nx-debug: {encoded}\nbody ok");
        let clean = scrubber.scrub(&echoed);
        assert!(!clean.contains("tok-4f9a") && !clean.contains(&encoded), "{clean}");
        assert_eq!(clean.matches("[REDACTED:cred://api/main]").count(), 2);
        // The form a Basic header carries is the caller's to add: base64 of `user:password`
        // need not contain base64 of the password (here the user name shifts the alignment).
        let basic = STANDARD.encode("root:tok-4f9a-very-secret");
        assert!(scrubber.scrub(&basic).contains(&basic));
        scrubber.also(&handle, "root:tok-4f9a-very-secret");
        assert_eq!(scrubber.scrub(&format!("Basic {basic}")), "Basic [REDACTED:cred://api/main]");
        // A value too short to be told from ordinary text is left alone.
        let short = SecretScrubber::new([(handle, Secret::new("abc"))]);
        assert_eq!(short.scrub("abc def"), "abc def");
    }

    /// A secret split across two pieces of a stream is never passed on in part (decision D101).
    #[test]
    fn a_secret_split_across_stream_pieces_is_never_passed_on() {
        let handle = Handle::parse("cred://api/main").unwrap();
        let scrubber = SecretScrubber::new([(handle, Secret::new("tok-4f9a-very-secret"))]);
        let reply = "Use tok-4f9a-very-secret for the call, then tok-4f9a again… done.";
        for size in 1..=reply.len() {
            let mut stream = StreamScrub::default();
            let mut out = String::new();
            let mut piece = String::new();
            for c in reply.chars() {
                piece.push(c);
                if piece.len() >= size {
                    let safe = stream.push(&scrubber, &std::mem::take(&mut piece));
                    assert!(!safe.contains("tok-4f9a-v"), "a part of the secret went out: {safe:?} (size {size})");
                    out.push_str(&safe);
                }
            }
            out.push_str(&stream.push(&scrubber, &piece));
            out.push_str(&stream.finish(&scrubber));
            assert_eq!(out, scrubber.scrub(reply), "pieces of {size} bytes");
        }
        // Ordinary text is held back only while it could still become the secret.
        let mut stream = StreamScrub::default();
        assert_eq!(stream.push(&scrubber, "Hello t"), "Hello ");
        assert!(stream.holding());
        assert_eq!(stream.push(&scrubber, "here"), "there");
        assert!(!stream.holding());
        assert_eq!(SecretScrubber::default().unsafe_from("tok-"), 4, "no secrets, nothing held");
    }

    #[test]
    fn raw_secrets_are_told_from_handles_and_ordinary_text() {
        assert!(looks_secret("sk-proj-9aF3kLmN0pQrStUv").is_some());
        assert!(looks_secret("-----BEGIN OPENSSH PRIVATE KEY-----\nb3Blbn...").is_some());
        assert!(looks_secret("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9abc").is_some());
        assert!(looks_secret("token 9f8e7d6c5b4a39281706f5e4d3c2b1a0ZyXwVuTs").is_some());
        for fine in [
            "cred://github/lucia-bot",
            "lucia-bot@example.com",
            "https://example.com/a/very/long/path/that/is/not/a/secret",
            "renews every March",
            "srv-mini.local",
        ] {
            assert_eq!(looks_secret(fine), None, "{fine}");
        }
    }

    #[test]
    fn urls_and_paths_are_names_not_keys() {
        for fine in [
            "https://www.bilibili.com/video/BV1xx411c7mD",
            "See [the talk](https://www.bilibili.com/video/BV1xx411c7mD), then the notes.",
            "https://github.com/rust-lang/rust/commit/3f2a9c1e8b7d6a5f4e3d2c1b0a9f8e7d6c5b4a39",
            "https://github.com/rust-lang/rust/pull/123456#issuecomment-1234567890",
            "https://docs.rs/tokio/latest/tokio/sync/struct.Mutex.html#method.lock",
            "https://api.example.com/v1/search?q=whisper&page=2#results",
            "https://user:${PASSWORD}@api.example.com/v1",
            "git clone https://git@api.example.com/team/project-with-a-long-name.git",
            "mlx-community/whisper-large-v3-turbo",
            "meta-llama/Llama-3.1-70B-Instruct-Turbo",
            "/var/lib/app/data/output-2026.json",
            "/tmp/work_item/output_transcript.txt",
            "github.com/rust-lang/rust/pull/123456",
        ] {
            assert_eq!(find_secret_hit(fine), None, "{fine}");
        }
    }

    #[test]
    fn secrets_riding_in_urls_and_tokens_are_still_caught() {
        let caught = [
            ("https://user:supersecretpass123@api.example.com", "credentials in a URL", "supersecretpass123"),
            ("postgres://app:Pa55w0rdLong@db.example.com/app", "credentials in a URL", "Pa55w0rdLong"),
            (
                "https://api.example.com/hook?token=sk-abcdefghijklmnopqrstuvwxyz123456",
                "an API key (sk-...)",
                "sk-abcdefghijklmnopqrstuvwxyz123456",
            ),
            (
                "https://api.example.com/v1/items?page=2&sig=Zx9Qm2Lr7Tk4Vb8Np3Hc6Wd1Yf5Gs0Ja2Ke",
                "a long random string, as a key or token is",
                "Zx9Qm2Lr7Tk4Vb8Np3Hc6Wd1Yf5Gs0Ja2Ke",
            ),
            (
                "https://app.example.com/callback#access_token=Zx9Qm2Lr7Tk4Vb8Np3Hc6Wd1Yf5Gs0Ja2Ke&state=1",
                "a long random string, as a key or token is",
                "Zx9Qm2Lr7Tk4Vb8Np3Hc6Wd1Yf5Gs0Ja2Ke",
            ),
            (
                "secret Zx9Qm2Lr7Tk4Vb8Np3Hc6/Wd1Yf5Gs0Ja2Ke==",
                "a long random string, as a key or token is",
                "Zx9Qm2Lr7Tk4Vb8Np3Hc6/Wd1Yf5Gs0Ja2Ke",
            ),
            ("API_KEY=ghp_9aF3kLmN0pQrStUvWxYz12", "a GitHub token", "ghp_9aF3kLmN0pQrStUvWxYz12"),
            ("token: AKIA9AF3KLMN0PQRSTUV", "an AWS access key", "AKIA9AF3KLMN0PQRSTUV"),
        ];
        for (text, what, secret) in caught {
            let hit = find_secret_hit(text).unwrap_or_else(|| panic!("missed: {text}"));
            assert_eq!(hit.what, what, "{text}");
            assert_eq!(hit.line, 1);
            let len = secret.chars().count();
            assert!(hit.masked.ends_with(&format!("(len {len})")), "{}", hit.masked);
            // Nothing past the first three and before the last two characters is shown.
            let middle = &secret[3..len - 2];
            for window in middle.as_bytes().windows(3) {
                assert!(!hit.masked.contains(std::str::from_utf8(window).unwrap()), "{} shows {secret}", hit.masked);
            }
        }
        assert_eq!(looks_secret("https://user:supersecretpass123@api.example.com"), Some("credentials in a URL"));
    }

    #[test]
    fn a_hit_names_its_line_and_masks_the_value() {
        let note =
            "# Report\n\nWatched https://www.bilibili.com/video/BV1xx411c7mD\nkey: sk-proj-9aF3kLmN0pQrStUvWxYz12\n";
        let hit = find_secret_hit(note).unwrap();
        assert_eq!(hit, SecretHit { what: "an API key (sk-...)", line: 4, masked: "sk-…12 (len 30)".into() });

        let bearer = find_secret_hit("curl \\\n  -H 'Authorization: Bearer eyJhbGciOiJIUzI1NiJ9abc'").unwrap();
        assert_eq!((bearer.what, bearer.line), ("a bearer token", 2));
        assert!(!bearer.masked.contains("hbGciOiJIUzI1NiJ9a"), "{}", bearer.masked);

        let key = find_secret_hit("notes\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3Blbn...").unwrap();
        assert_eq!(key, SecretHit { what: "a private key", line: 2, masked: "-----BEGIN… (private key)".into() });

        // A short value shows none of itself.
        let short = find_secret_hit("https://bot:hunter2x@api.example.com").unwrap();
        assert_eq!(short.masked, "… (len 8)");
    }

    #[test]
    fn a_home_that_is_not_the_default_keeps_its_key_in_an_owner_only_file() {
        let home = tempfile::tempdir().unwrap();
        let first = master_key(home.path()).unwrap();
        assert_eq!(master_key(home.path()).unwrap(), first, "made once, then read");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.path().join("secrets.key")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let store = SecretStore::open(home.path()).unwrap();
        let handle = Handle::parse("a/b").unwrap();
        store.set(&handle, "value-123456").unwrap();
        assert_eq!(SecretStore::open(home.path()).unwrap().get(&handle).unwrap().unwrap().expose(), "value-123456");
    }

    #[test]
    fn the_live_scrubber_takes_in_a_secret_set_after_it_began() {
        let home = tempfile::tempdir().unwrap();
        let live = LiveScrubber::new(home.path());
        assert_eq!(live.scrub("token tok_live_9f8e7d6c5b"), "token tok_live_9f8e7d6c5b");
        assert!(!home.path().join("secrets.key").exists(), "no store yet: no key was made");
        let store = SecretStore::open(home.path()).unwrap();
        store.set(&Handle::parse("cred://shop/token").unwrap(), "tok_live_9f8e7d6c5b").unwrap();
        assert_eq!(live.scrub("token tok_live_9f8e7d6c5b"), "token [REDACTED:cred://shop/token]");
        // A second secret changes the file again, and is taken in too.
        store.set(&Handle::parse("cred://mail/password").unwrap(), "hunter2-but-longer").unwrap();
        let clean = live.scrub("tok_live_9f8e7d6c5b and hunter2-but-longer");
        assert!(!clean.contains("tok_live") && !clean.contains("hunter2"), "{clean}");
        // Unchanged, the store is not read again.
        assert!(std::sync::Arc::ptr_eq(&live.current(), &live.current()));
    }

    /// A store that cannot be opened for a moment (its key unreadable) keeps what was known and
    /// is tried again later, not only once the file changes again.
    #[test]
    fn the_live_scrubber_tries_a_store_that_failed_to_open_again() {
        let home = tempfile::tempdir().unwrap();
        let store = SecretStore::open(home.path()).unwrap();
        store.set(&Handle::parse("cred://shop/token").unwrap(), "tok_live_9f8e7d6c5b").unwrap();
        let key = std::fs::read(home.path().join("secrets.key")).unwrap();
        std::fs::write(home.path().join("secrets.key"), b"not a key").unwrap();
        let mut live = LiveScrubber::new(home.path());
        live.retry = std::time::Duration::ZERO;
        assert_eq!(live.scrub("tok_live_9f8e7d6c5b"), "tok_live_9f8e7d6c5b", "nothing known yet");
        std::fs::write(home.path().join("secrets.key"), key).unwrap();
        // The store file did not change, yet the failure is not remembered as its state.
        assert_eq!(live.scrub("tok_live_9f8e7d6c5b"), "[REDACTED:cred://shop/token]");
    }

    /// Changes from many threads of one process are all kept: each starts from the last one.
    #[test]
    fn concurrent_changes_to_the_store_lose_none() {
        let (_dir, store) = store();
        let store = std::sync::Arc::new(store);
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let store = store.clone();
                std::thread::spawn(move || {
                    for m in 0..5 {
                        store.set(&Handle::parse(&format!("cred://t{n}/s{m}")).unwrap(), "value-123456").unwrap();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|thread| thread.join().unwrap());
        assert_eq!(store.list().unwrap().len(), 40);
        let left: Vec<_> = std::fs::read_dir(_dir.path()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 1, "no draft left: {left:?}");
    }

    /// Many first uses of a home at once agree on one master key, and every one of them can
    /// open what another sealed.
    #[test]
    fn a_first_master_key_made_at_once_is_one_key() {
        let home = tempfile::tempdir().unwrap();
        let keys: Vec<_> = (0..8)
            .map(|_| {
                let home = home.path().to_path_buf();
                std::thread::spawn(move || master_key(&home).unwrap())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert!(keys.iter().all(|key| *key == keys[0]), "every caller holds the one key");
        assert_eq!(master_key(home.path()).unwrap(), keys[0]);
        let left: Vec<_> = std::fs::read_dir(home.path()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 1, "no draft left: {left:?}");
    }

    /// Installing a key replaces the file whole and owner-only: the old key is there until the
    /// new one is, and a store sealed under the new key opens.
    #[test]
    fn an_installed_key_replaces_the_old_one_whole() {
        let home = tempfile::tempdir().unwrap();
        let old = master_key(home.path()).unwrap();
        let new = [42u8; 32];
        assert_ne!(old, new);
        install_master_key(home.path(), &new).unwrap();
        assert_eq!(master_key(home.path()).unwrap(), new);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.path().join("secrets.key")).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let left: Vec<_> = std::fs::read_dir(home.path()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 1, "no draft left: {left:?}");
    }
}
