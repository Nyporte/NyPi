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
use std::sync::{Arc, OnceLock};

use aho_corasick::{AhoCorasick, AhoCorasickKind, MatchKind};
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
    /// The master key, once found or made. Empty only for a home with no store and no key yet.
    key: OnceLock<[u8; 32]>,
    /// The home whose master key this is, and the keychain it may be in: where a first secret's
    /// key is made. None when the key was handed in.
    home: Option<(PathBuf, Option<Arc<dyn Keychain>>)>,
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
        SecretStore { path, key: OnceLock::from(key), home: None }
    }

    /// The store of the NyPi home `home`, with its master key found. Opening makes nothing: a
    /// home with no store yet gets its key with its first secret, and a store whose key cannot
    /// be read now (a locked keychain) or is gone is an error, never a new key.
    pub fn open(home: &Path) -> anyhow::Result<SecretStore> {
        SecretStore::open_with(home, login_keychain(home))
    }

    fn open_with(home: &Path, keychain: Option<Arc<dyn Keychain>>) -> anyhow::Result<SecretStore> {
        let path = home.join("secrets.enc");
        let key = match find_key(home, keychain.as_deref())? {
            Some(key) => OnceLock::from(key),
            None if exists(&path)? => return Err(lost_key(home)),
            None => OnceLock::new(),
        };
        Ok(SecretStore { path, key, home: Some((home.to_path_buf(), keychain)) })
    }

    /// The key to seal a secret with, made when this is the home's first.
    fn sealing_key(&self) -> anyhow::Result<[u8; 32]> {
        if let Some(key) = self.key.get() {
            return Ok(*key);
        }
        let (home, keychain) = self.home.as_ref().ok_or_else(|| anyhow!("the secret store has no master key"))?;
        let key = find_or_make_key(home, keychain.as_deref())?;
        Ok(*self.key.get_or_init(|| key))
    }

    /// The key to open entries with. One made since this store was opened (another process kept
    /// the first secret) is found here; none is ever made.
    fn opening_key(&self) -> anyhow::Result<[u8; 32]> {
        if let Some(key) = self.key.get() {
            return Ok(*key);
        }
        let (home, keychain) = self.home.as_ref().ok_or_else(|| anyhow!("the secret store has no master key"))?;
        let key = find_key(home, keychain.as_deref())?.ok_or_else(|| lost_key(home))?;
        Ok(*self.key.get_or_init(|| key))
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
        cipher(&self.sealing_key()?)?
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
        let opened = cipher(&self.opening_key()?)?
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
        self.all_read().map(|read| read.opened).unwrap_or_default()
    }

    /// Every secret that opens, with whether any did not. An error when the store cannot be read,
    /// or holds entries and none of them opens (the wrong key): a reader that keeps what it knew
    /// must never take that for a store that holds none.
    fn all_read(&self) -> anyhow::Result<AllRead> {
        let file = self.load()?;
        let mut opened = Vec::new();
        let mut failure = None;
        for (name, entry) in &file.entries {
            let handle = Handle::parse(name).map_err(|error| anyhow!(error));
            match handle.and_then(|handle| Ok((self.open_entry(&handle, entry)?, handle))) {
                Ok((secret, handle)) => opened.push((handle, secret)),
                Err(error) => failure = Some(error),
            }
        }
        match failure {
            Some(error) if opened.is_empty() => Err(error.context("no secret in the store opens")),
            failure => Ok(AllRead { opened, whole: failure.is_none() }),
        }
    }
}

/// What a store gave when all of it was read.
struct AllRead {
    opened: Vec<(Handle, Secret)>,
    /// Whether every entry opened.
    whole: bool,
}

fn cipher(key: &[u8; 32]) -> anyhow::Result<LessSafeKey> {
    let key = UnboundKey::new(&CHACHA20_POLY1305, key).map_err(|_| anyhow!("the master key is not usable"))?;
    Ok(LessSafeKey::new(key))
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

/// What asking a keychain for the master key came to. A key that is not there and one that
/// cannot be read now are different answers: only the first may ever lead to a new key.
enum KeychainRead {
    Found([u8; 32]),
    Missing,
    /// Locked, refused, or not a key: why, for the user.
    Unavailable(String),
}

/// Where a master key is kept apart from the store's disk: the login keychain, or a test's own.
trait Keychain: Send + Sync {
    fn read(&self) -> KeychainRead;
    /// Keep `key`; a key already there stays unless `replace`. The caller reads it back.
    fn write(&self, key: &[u8; 32], replace: bool) -> bool;
}

/// The login keychain, when it is where the home's key belongs: on a Mac, for the default home
/// by whichever spelling or link it is named, unless `NYPI_SECRETS_KEYCHAIN=off`.
fn login_keychain(home: &Path) -> Option<Arc<dyn Keychain>> {
    let default_home = dirs::home_dir().map(|user| crate::home::real_path(&user.join(".nypi")));
    let wanted = cfg!(target_os = "macos")
        && default_home == Some(crate::home::real_path(home))
        && !matches!(std::env::var("NYPI_SECRETS_KEYCHAIN").as_deref(), Ok("off"));
    wanted.then(|| Arc::new(LoginKeychain) as Arc<dyn Keychain>)
}

/// Whether `path` is there. A path that cannot be looked at is an error, not an absence.
fn exists(path: &Path) -> anyhow::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("cannot look at {}", path.display())),
    }
}

/// The key in `secrets.key`, or None only when there is no such file.
fn read_key_file(file: &Path) -> anyhow::Result<Option<[u8; 32]>> {
    match std::fs::read(file) {
        Ok(bytes) => key_from_hex(&String::from_utf8_lossy(&bytes))
            .map(Some)
            .ok_or_else(|| anyhow!("{} does not hold a master key", file.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", file.display())),
    }
}

/// The home's master key where it is kept, or None when there certainly is none. Makes nothing.
fn find_key(home: &Path, keychain: Option<&dyn Keychain>) -> anyhow::Result<Option<[u8; 32]>> {
    if let Some(key) = read_key_file(&home.join("secrets.key"))? {
        return Ok(Some(key));
    }
    match keychain.map(Keychain::read) {
        None | Some(KeychainRead::Missing) => Ok(None),
        Some(KeychainRead::Found(key)) => Ok(Some(key)),
        Some(KeychainRead::Unavailable(why)) => bail!(
            "the master key cannot be read from the login keychain now ({why}): unlock it (`security unlock-keychain`) \
             and try again; to keep a new home's key in an owner-only file instead, set NYPI_SECRETS_KEYCHAIN=off"
        ),
    }
}

/// A store with no key: what happened, and the way out.
fn lost_key(home: &Path) -> anyhow::Error {
    anyhow!(
        "{} is there but its master key is not, so no new key is made: put back {} (or the login keychain's \
         `{KEYCHAIN_SERVICE}` entry), or move secrets.enc away and set the secrets again",
        home.join("secrets.enc").display(),
        home.join("secrets.key").display()
    )
}

/// The master key of the NyPi home `home`, made on first use. On a Mac with the default home it
/// is an entry of the login keychain (`sh.nypi.secrets`), so the key is not on the same disk in
/// the clear as the store it opens. Anywhere else (Linux, a home other than the default one,
/// `NYPI_SECRETS_KEYCHAIN=off`), or once `secrets.key` exists, it is that owner-only file, which
/// `Protected` keeps every tool from reading. A key is made only for a home with no `secrets.enc`
/// and certainly no key (decision D133): one that cannot be read now is an error, since a new key
/// would hide the real one for good.
pub fn master_key(home: &Path) -> anyhow::Result<[u8; 32]> {
    find_or_make_key(home, login_keychain(home).as_deref())
}

fn find_or_make_key(home: &Path, keychain: Option<&dyn Keychain>) -> anyhow::Result<[u8; 32]> {
    if let Some(key) = find_key(home, keychain)? {
        return Ok(key);
    }
    if exists(&home.join("secrets.enc"))? {
        // Another process may have kept the first secret between the two looks, key first.
        return find_key(home, keychain)?.ok_or_else(|| lost_key(home));
    }
    let file = home.join("secrets.key");
    let key = new_key()?;
    if let Some(keychain) = keychain {
        // Believed only when it reads back. Two processes making the first key at once: the
        // keychain keeps the first one, and both take that.
        let _ = keychain.write(&key, false);
        if let KeychainRead::Found(kept) = keychain.read() {
            return Ok(kept);
        }
    }
    // The same race for the file: one key is published whole, and the other takes it rather than
    // sealing secrets under a key nobody keeps.
    match write_key_file(&file, &key) {
        Ok(()) => Ok(key),
        Err(error) => read_key_file(&file)?.ok_or(error),
    }
}

/// Keep `key` as the master key of the NyPi home `home`, where `master_key` will find it: the
/// login keychain when `master_key` would use it, else `secrets.key`, replaced (decision D95: the
/// hub's store moved here with its key). The key is never an argument or a line of a log.
pub fn install_master_key(home: &Path, key: &[u8; 32]) -> anyhow::Result<()> {
    install_key(home, login_keychain(home).as_deref(), key)
}

fn install_key(home: &Path, keychain: Option<&dyn Keychain>, key: &[u8; 32]) -> anyhow::Result<()> {
    let file = home.join("secrets.key");
    if let Some(keychain) = keychain
        && keychain.write(key, true)
        && matches!(keychain.read(), KeychainRead::Found(kept) if kept == *key)
    {
        // The keychain holds the new key durably (it read back), so the file may go now. One
        // that stays would be read first and hide it.
        return match std::fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).with_context(|| format!("cannot remove the old {}", file.display()))
            }
            _ => Ok(()),
        };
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
        crate::home::create_private_dir_all(dir)?;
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

/// The login keychain of the user running NyPi, through `/usr/bin/security`.
struct LoginKeychain;

/// How `security` exits when the item is not there (errSecItemNotFound, -25300, as one byte).
const ITEM_NOT_FOUND: i32 = 44;

impl Keychain for LoginKeychain {
    fn read(&self) -> KeychainRead {
        let output = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-a", KEYCHAIN_ACCOUNT, "-w"])
            .stdin(std::process::Stdio::null())
            .output();
        match output {
            Ok(output) => read_answer(output.status.code(), &output.stdout, &output.stderr),
            Err(error) => KeychainRead::Unavailable(error.to_string()),
        }
    }

    /// Stored through `security -i`, which reads the command from its input, so the key is never
    /// an argument another process could list.
    fn write(&self, key: &[u8; 32], replace: bool) -> bool {
        use std::io::Write;
        let spawned = std::process::Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        let Ok(mut child) = spawned else { return false };
        // Without `-U` an item that is already there is kept.
        let update = if replace { "-U " } else { "" };
        let command =
            format!("add-generic-password {update}-s {KEYCHAIN_SERVICE} -a {KEYCHAIN_ACCOUNT} -w {}\n", hex(key));
        let wrote = child.stdin.take().is_some_and(|mut input| input.write_all(command.as_bytes()).is_ok());
        let done = child.wait().is_ok_and(|status| status.success());
        wrote && done
    }
}

/// What `security find-generic-password -w` answered.
fn read_answer(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> KeychainRead {
    match code {
        Some(0) => match key_from_hex(&String::from_utf8_lossy(stdout)) {
            Some(key) => KeychainRead::Found(key),
            None => KeychainRead::Unavailable(format!("its `{KEYCHAIN_SERVICE}` entry does not hold a master key")),
        },
        Some(ITEM_NOT_FOUND) => KeychainRead::Missing,
        code => {
            let said = String::from_utf8_lossy(stderr).trim().to_string();
            let code = code.map_or("a signal".to_string(), |code| format!("code {code}"));
            KeychainRead::Unavailable(if said.is_empty() { format!("`security` ended with {code}") } else { said })
        }
    }
}

/// Takes every secret's value out of text on its way to the model, the session, and the logs,
/// leaving the handle in its place. It looks for the value as it is and in the forms it is echoed
/// back in: base64, escaped as inside a JSON string, and percent-encoded as in a URL. A caller
/// that sent a derived form (the `user:password` of Basic auth) adds that form with `also`.
///
/// The text is gone through once, leftmost and longest match first, and what was put in is never
/// looked at again: a short secret that happens to spell a part of another's handle does not
/// spoil its marker. Markers already in the text are kept whole the same way, so scrubbing what
/// was scrubbed changes nothing.
#[derive(Clone, Default)]
pub struct SecretScrubber {
    /// What to look for and what to put there; a marker stands for itself.
    needles: Vec<(String, String)>,
    /// Finds the needles, by their place in `needles`. None while there are none.
    finder: Option<AhoCorasick>,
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
            scrubber.add(&handle, secret.expose());
        }
        scrubber.rebuild();
        scrubber
    }

    /// Also look for `form`, which gives away the secret `handle` names, and for its encodings.
    pub fn also(&mut self, handle: &Handle, form: &str) {
        self.add(handle, form);
        self.rebuild();
    }

    fn add(&mut self, handle: &Handle, form: &str) {
        if form.len() < MIN_SCRUBBED {
            return;
        }
        let marker = format!("[REDACTED:{handle}]");
        let needles = forms_of(form).into_iter().map(|needle| (needle, marker.clone()));
        self.needles.extend(needles.chain(std::iter::once((marker.clone(), marker.clone()))));
    }

    /// Look for `other`'s secrets too, where this one does not know the form already.
    fn merge(&mut self, other: &SecretScrubber) {
        self.needles.extend(other.needles.iter().cloned());
        self.rebuild();
    }

    fn rebuild(&mut self) {
        let mut known = std::collections::HashSet::new();
        self.needles.retain(|(needle, _)| known.insert(needle.clone()));
        self.finder = (!self.needles.is_empty()).then(|| {
            AhoCorasick::builder()
                .match_kind(MatchKind::LeftmostLongest)
                // Not the DFA it would choose for few needles: with a few long keys in all their
                // forms that takes tens of megabytes.
                .kind(Some(AhoCorasickKind::ContiguousNFA))
                .build(self.needles.iter().map(|(needle, _)| needle.as_bytes()))
                .expect("secrets are far smaller than what the finder can hold")
        });
    }

    pub fn scrub(&self, text: &str) -> String {
        self.scrubbed(text).unwrap_or_else(|| text.to_string())
    }

    /// `text` with every secret replaced, or None when there is none in it.
    fn scrubbed(&self, text: &str) -> Option<String> {
        let finder = self.finder.as_ref()?;
        let mut clean = String::new();
        let mut from = 0;
        for found in finder.find_iter(text) {
            clean.push_str(&text[from..found.start()]);
            clean.push_str(&self.needles[found.pattern().as_usize()].1);
            from = found.end();
        }
        (from > 0).then(|| clean + &text[from..])
    }

    /// Scrub every string inside a JSON value, object keys included, in place. Structured
    /// records are scrubbed this way, before they are serialized: once a value is JSON text, a
    /// secret holding a newline, a quote, a backslash, or a tab is escaped (`\n`, `\"`), in more
    /// ways than `scrub` knows, and a replacement made inside the text could break its syntax.
    pub fn scrub_value(&self, value: &mut serde_json::Value) {
        if self.needles.is_empty() {
            return;
        }
        match value {
            serde_json::Value::String(text) => {
                if let Some(clean) = self.scrubbed(text) {
                    *text = clean;
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(|item| self.scrub_value(item)),
            serde_json::Value::Object(fields) => {
                if fields.keys().any(|key| self.scrubbed(key).is_some()) {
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
    ///
    /// With no secret known nothing can be replaced, so the value is written straight out, never
    /// built as a `serde_json::Value` first: the board sends every answer and event through here.
    /// The text reads back as the same JSON value either way, with two differences of spelling
    /// only: an object's keys come in the value's own order rather than sorted (`Value`'s maps are
    /// ordered by key), and an `f32` is written with its own shortest digits rather than those of
    /// the `f64` it is widened to inside a `Value`. Errors are the same: both refuse a map key that
    /// is not a string, number, or bool.
    pub fn scrub_json<T: Serialize + ?Sized>(&self, value: &T) -> serde_json::Result<String> {
        if self.is_empty() {
            return serde_json::to_string(value);
        }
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
        let Some(finder) = &self.finder else { return text.len() };
        let longest = self.needles.iter().map(|(needle, _)| needle.len()).max().unwrap_or(0);
        // What `scrub` replaces in the text is replaced whole: a cut never falls inside one.
        let whole: Vec<(usize, usize)> = finder.find_iter(text).map(|found| (found.start(), found.end())).collect();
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

/// The forms `value` is looked for in, itself first, each once.
fn forms_of(value: &str) -> Vec<String> {
    let mut forms = vec![value.to_string()];
    let encoded = STANDARD.encode(value);
    for upper in [true, false] {
        forms.extend(UrlForm::ALL.iter().map(|form| percent_encoded(value, *form, upper)));
        forms.push(percent_encoded(&encoded, UrlForm::Unreserved, upper));
    }
    for (slashes, html, ascii) in [
        (false, false, None),
        (true, false, None),
        (false, true, None),
        (false, false, Some(false)),
        (false, false, Some(true)),
        (true, false, Some(false)),
    ] {
        forms.push(json_escaped(value, slashes, html, ascii));
    }
    // Base64 inside a JSON string, from a serializer that escapes `/`.
    forms.push(encoded.replace('/', "\\/"));
    forms.extend([encoded, STANDARD_NO_PAD.encode(value), URL_SAFE.encode(value), URL_SAFE_NO_PAD.encode(value)]);
    let mut known = std::collections::HashSet::new();
    forms.retain(|form| known.insert(form.clone()));
    forms
}

/// Which bytes a writer of URLs leaves as they are (RFC 3986 and the WHATWG URL standard's sets):
/// each library draws the line elsewhere, so each is a form of its own.
#[derive(Clone, Copy)]
enum UrlForm {
    /// Only RFC 3986's unreserved characters: what most encoders of a value do.
    Unreserved,
    /// JavaScript's `encodeURIComponent`: those and `!'()*`.
    Component,
    /// A form or query string: those and `*`, with a space as `+` and `~` encoded.
    Form,
    /// The password of a URL (`https://user:password@host`).
    UserInfo,
    /// A whole query, or a path, put into a URL as it is written.
    Query,
    Path,
    /// Every byte, letters too.
    Every,
}

impl UrlForm {
    const ALL: [UrlForm; 7] = [
        UrlForm::Unreserved,
        UrlForm::Component,
        UrlForm::Form,
        UrlForm::UserInfo,
        UrlForm::Query,
        UrlForm::Path,
        UrlForm::Every,
    ];

    fn keeps(self, byte: u8) -> bool {
        if !byte.is_ascii_graphic() {
            return false;
        }
        let plain = byte.is_ascii_alphanumeric();
        match self {
            UrlForm::Unreserved => plain || b"-._~".contains(&byte),
            UrlForm::Component => plain || b"-._~!'()*".contains(&byte),
            UrlForm::Form => plain || b"-._*".contains(&byte),
            UrlForm::UserInfo => !b"\"#<>?^`{}/:;=@[\\]|".contains(&byte),
            UrlForm::Query => !b"\"#<>'".contains(&byte),
            UrlForm::Path => !b"\"#<>?^`{}".contains(&byte),
            UrlForm::Every => false,
        }
    }
}

fn percent_encoded(value: &str, form: UrlForm, upper: bool) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b' ' if matches!(form, UrlForm::Form) => out.push('+'),
            byte if form.keeps(byte) => out.push(byte as char),
            byte if upper => out.push_str(&format!("%{byte:02X}")),
            byte => out.push_str(&format!("%{byte:02x}")),
        }
    }
    out
}

/// `value` as it stands between the quotes of a JSON string. Serializers differ in what else they
/// escape: `/`, HTML's `<>&` (Go's), and everything past ASCII as `\uXXXX` (Python's; `ascii` says
/// whether its digits are upper case).
fn json_escaped(value: &str, slashes: bool, html: bool, ascii: Option<bool>) -> String {
    let quoted = serde_json::to_string(value).unwrap_or_default();
    let body = quoted.get(1..quoted.len().saturating_sub(1)).unwrap_or_default();
    let mut out = String::new();
    for c in body.chars() {
        match c {
            '/' if slashes => out.push_str("\\/"),
            '<' | '>' | '&' if html => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if !c.is_ascii() && ascii.is_some() => {
                for unit in c.encode_utf16(&mut [0u16; 2]) {
                    out.push_str(&if ascii == Some(true) {
                        format!("\\u{unit:04X}")
                    } else {
                        format!("\\u{unit:04x}")
                    });
                }
            }
            c => out.push(c),
        }
    }
    out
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
    keychain: Option<Arc<dyn Keychain>>,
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
            keychain: login_keychain(home),
            held: Default::default(),
            retry: std::time::Duration::from_secs(5),
        }
    }

    /// One that never reloads: for a store opened elsewhere, and for tests.
    pub fn fixed(scrubber: SecretScrubber) -> LiveScrubber {
        LiveScrubber {
            path: PathBuf::new(),
            home: PathBuf::new(),
            keychain: None,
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
        // Only a store that is certainly gone counts as none; one that cannot be looked at now
        // keeps what was known.
        let seen = match std::fs::metadata(&self.path) {
            Ok(meta) => Some((meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return held.scrubber.clone(),
        };
        let waiting = held.failed.is_some_and(|failed| failed.elapsed() < self.retry);
        if seen != held.seen && !waiting {
            // Gone: nothing is left to scrub. Changed: read it again. A store that cannot be
            // opened now, or of which nothing opens, keeps what was known and is not taken as
            // seen, so it is tried again.
            let fresh = match seen {
                None => Ok(SecretScrubber::default()),
                Some(_) => SecretStore::open_with(&self.home, self.keychain.clone())
                    .and_then(|store| store.all_read())
                    .map(|read| {
                        let mut fresh = SecretScrubber::new(read.opened);
                        // An entry that is damaged now may have opened before.
                        if !read.whole {
                            fresh.merge(&held.scrubber);
                        }
                        fresh
                    }),
            };
            match fresh {
                Ok(fresh) => {
                    held.scrubber = Arc::new(fresh);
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
        // As JSON text the newline, quote, backslash, and tab are escaped, which is a known form too.
        let text = scrubber.scrub(&serde_json::to_string(&record).unwrap());
        assert!(!text.contains("abc") && !text.contains("jkl"), "{text}");
        assert!(serde_json::from_str::<serde_json::Value>(&text).is_ok(), "still valid JSON");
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

    /// A keychain of a test's own: what it holds, and whether it can be read now.
    #[derive(Default)]
    struct TestKeychain {
        held: std::sync::Mutex<Option<[u8; 32]>>,
        locked: std::sync::atomic::AtomicBool,
    }

    impl TestKeychain {
        fn holding(key: [u8; 32]) -> Arc<TestKeychain> {
            Arc::new(TestKeychain { held: std::sync::Mutex::new(Some(key)), locked: false.into() })
        }

        fn lock(&self, locked: bool) {
            self.locked.store(locked, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl Keychain for TestKeychain {
        fn read(&self) -> KeychainRead {
            if self.locked.load(std::sync::atomic::Ordering::SeqCst) {
                return KeychainRead::Unavailable("User interaction is not allowed.".into());
            }
            self.held.lock().unwrap().map_or(KeychainRead::Missing, KeychainRead::Found)
        }

        fn write(&self, key: &[u8; 32], replace: bool) -> bool {
            let mut held = self.held.lock().unwrap();
            let takes = !self.locked.load(std::sync::atomic::Ordering::SeqCst) && (replace || held.is_none());
            if takes {
                *held = Some(*key);
            }
            takes
        }
    }

    /// A locked keychain never leads to a new key: nothing is written, a live scrubber keeps what
    /// it knew, and everything opens again once the keychain does (decision D133).
    #[test]
    fn a_locked_keychain_makes_no_key_and_empties_no_scrubber() {
        let home = tempfile::tempdir().unwrap();
        let keychain = TestKeychain::holding([9u8; 32]);
        let handle = Handle::parse("cred://shop/token").unwrap();
        let open = || SecretStore::open_with(home.path(), Some(keychain.clone()));
        open().unwrap().set(&handle, "tok_live_9f8e7d6c5b").unwrap();
        let mut live = LiveScrubber::new(home.path());
        live.keychain = Some(keychain.clone());
        live.retry = std::time::Duration::ZERO;
        assert_eq!(live.scrub("tok_live_9f8e7d6c5b"), "[REDACTED:cred://shop/token]");

        // Changed on disk while the keychain is locked: the store must be read again, and cannot.
        open().unwrap().set(&Handle::parse("cred://mail/password").unwrap(), "hunter2-but-longer").unwrap();
        keychain.lock(true);
        assert_eq!(live.scrub("tok_live_9f8e7d6c5b"), "[REDACTED:cred://shop/token]", "what was known stays");
        let error = open().unwrap_err().to_string();
        assert!(error.contains("login keychain") && error.contains("unlock"), "{error}");
        assert!(find_or_make_key(home.path(), Some(&*keychain)).is_err());
        assert!(!home.path().join("secrets.key").exists(), "no key file shadows the keychain's");

        keychain.lock(false);
        assert_eq!(open().unwrap().get(&handle).unwrap().unwrap().expose(), "tok_live_9f8e7d6c5b");
        assert!(!live.scrub("hunter2-but-longer").contains("hunter2"), "tried again, and taken in");
        // Locked before the first secret, no key is made either: one may be there already.
        let fresh = tempfile::tempdir().unwrap();
        keychain.lock(true);
        assert!(find_or_make_key(fresh.path(), Some(&*keychain)).is_err());
        assert_eq!(std::fs::read_dir(fresh.path()).unwrap().count(), 0);
    }

    /// A store whose key is gone is an error that names the way out, and is left as it is.
    #[test]
    fn a_store_whose_key_is_gone_never_gets_another() {
        let home = tempfile::tempdir().unwrap();
        let handle = Handle::parse("cred://a/b").unwrap();
        SecretStore::open(home.path()).unwrap().set(&handle, "value-123456").unwrap();
        let sealed = std::fs::read(home.path().join("secrets.enc")).unwrap();
        let key = std::fs::read(home.path().join("secrets.key")).unwrap();
        std::fs::remove_file(home.path().join("secrets.key")).unwrap();
        for error in [SecretStore::open(home.path()).map(drop), master_key(home.path()).map(drop)] {
            let error = error.unwrap_err().to_string();
            assert!(error.contains("secrets.key") && error.contains("move secrets.enc away"), "{error}");
        }
        assert!(!home.path().join("secrets.key").exists());
        // Nor with an empty keychain, whose `not found` is certain.
        assert!(find_or_make_key(home.path(), Some(&TestKeychain::default())).is_err());
        assert_eq!(std::fs::read(home.path().join("secrets.enc")).unwrap(), sealed);

        // A key file that is there and cannot be read is an error, not an absence.
        std::fs::create_dir(home.path().join("secrets.key")).unwrap();
        assert!(master_key(home.path()).unwrap_err().to_string().contains("cannot read"));
        std::fs::remove_dir(home.path().join("secrets.key")).unwrap();
        std::fs::write(home.path().join("secrets.key"), key).unwrap();
        assert_eq!(SecretStore::open(home.path()).unwrap().get(&handle).unwrap().unwrap().expose(), "value-123456");
    }

    /// Opening a home to read makes nothing; its first secret makes the key, in the keychain
    /// when there is one, and a key already there is kept.
    #[test]
    fn only_a_first_secret_makes_a_key() {
        let home = tempfile::tempdir().unwrap();
        let handle = Handle::parse("cred://a/b").unwrap();
        let store = SecretStore::open(home.path()).unwrap();
        assert!(store.get(&handle).unwrap().is_none() && store.all().is_empty() && store.list().unwrap().is_empty());
        assert!(!store.remove(&handle).unwrap());
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0, "reading made nothing");
        // Two stores opened before there was a key agree on one.
        let other = SecretStore::open(home.path()).unwrap();
        store.set(&handle, "value-123456").unwrap();
        other.set(&Handle::parse("cred://c/d").unwrap(), "value-abcdef").unwrap();
        assert_eq!(SecretStore::open(home.path()).unwrap().all().len(), 2);

        let home = tempfile::tempdir().unwrap();
        let keychain = TestKeychain::default();
        let key = find_or_make_key(home.path(), Some(&keychain)).unwrap();
        assert_eq!(*keychain.held.lock().unwrap(), Some(key));
        assert!(!home.path().join("secrets.key").exists());
        assert!(!keychain.write(&[1u8; 32], false), "a first key is never written over");
        assert_eq!(find_or_make_key(home.path(), Some(&keychain)).unwrap(), key);
        install_key(home.path(), Some(&keychain), &[2u8; 32]).unwrap();
        assert_eq!(find_key(home.path(), Some(&keychain)).unwrap(), Some([2u8; 32]));
    }

    #[test]
    fn securitys_answers_tell_missing_from_locked() {
        let key = "07".repeat(32);
        assert!(
            matches!(read_answer(Some(0), format!("{key}\n").as_bytes(), b""), KeychainRead::Found(k) if k == [7; 32])
        );
        assert!(matches!(read_answer(Some(44), b"", b"could not be found"), KeychainRead::Missing));
        assert!(matches!(read_answer(Some(0), b"other", b""), KeychainRead::Unavailable(_)));
        assert!(
            matches!(read_answer(Some(36), b"", b"not allowed"), KeychainRead::Unavailable(why) if why == "not allowed")
        );
        assert!(matches!(read_answer(None, b"", b""), KeychainRead::Unavailable(_)));
    }

    /// The keychain belongs to the default home by any spelling, and to no other.
    #[test]
    fn a_home_is_the_same_home_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        assert!(login_keychain(dir.path()).is_none());
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::os::unix::fs::symlink(&home, dir.path().join("link")).unwrap();
        let key = master_key(&dir.path().join("link")).unwrap();
        assert_eq!(master_key(&home).unwrap(), key);
        assert_eq!(master_key(&dir.path().join("gone/../link")).unwrap(), key);
        if cfg!(target_os = "macos") && std::env::var_os("NYPI_SECRETS_KEYCHAIN").is_none() {
            // Only asked which keychain it would be: nothing is read from it.
            let user = dirs::home_dir().unwrap();
            assert!(login_keychain(&user.join(".nypi")).is_some());
            assert!(login_keychain(&user.join("no-such-folder/../.nypi")).is_some());
        }
    }

    /// A store of which nothing opens is an error, so a scrubber keeps what it knew; one damaged
    /// entry costs neither the others nor what was known of it.
    #[test]
    fn entries_that_do_not_open_never_empty_the_live_scrubber() {
        let home = tempfile::tempdir().unwrap();
        let store = SecretStore::open(home.path()).unwrap();
        store.set(&Handle::parse("cred://shop/token").unwrap(), "tok_live_9f8e7d6c5b").unwrap();
        store.set(&Handle::parse("cred://mail/password").unwrap(), "hunter2-but-longer").unwrap();
        let mut live = LiveScrubber::new(home.path());
        live.retry = std::time::Duration::ZERO;
        let text = "tok_live_9f8e7d6c5b hunter2-but-longer";
        let clean = "[REDACTED:cred://shop/token] [REDACTED:cred://mail/password]";
        assert_eq!(live.scrub(text), clean);

        // Sealed again under another key behind its back: nothing opens with this home's.
        let path = home.path().join("secrets.enc");
        let good = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let wrong = SecretStore::with_master_key(path.clone(), [8u8; 32]);
        wrong.set(&Handle::parse("cred://x/y").unwrap(), "value-123456").unwrap();
        assert!(SecretStore::open(home.path()).unwrap().all_read().is_err());
        assert_eq!(live.scrub(text), clean, "what was known stays");

        // One entry damaged: the rest is read, and the damaged one is still known from before.
        let mut file: serde_json::Value = serde_json::from_slice(&good).unwrap();
        file["entries"]["shop/token"]["sealed"] = "AAAA".into();
        std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        let read = SecretStore::open(home.path()).unwrap().all_read().unwrap();
        assert_eq!((read.opened.len(), read.whole), (1, false));
        assert_eq!(live.scrub(text), clean);
        assert_eq!(LiveScrubber::new(home.path()).scrub("hunter2-but-longer"), "[REDACTED:cred://mail/password]");
    }

    #[test]
    fn the_scrubber_finds_json_escaped_and_percent_encoded_secrets() {
        let value = "p@ss w0rd/\"quoted\"\\&<tag>~é\n+%*!";
        let scrubber = SecretScrubber::new([(Handle::parse("cred://db/main").unwrap(), Secret::new(value))]);
        let marker = "[REDACTED:cred://db/main]";
        let echoed = [
            // Percent-encoded: strict, lower case, encodeURIComponent, a form's, every byte.
            "p%40ss%20w0rd%2F%22quoted%22%5C%26%3Ctag%3E~%C3%A9%0A%2B%25%2A%21",
            "p%40ss%20w0rd%2f%22quoted%22%5c%26%3ctag%3e~%c3%a9%0a%2b%25%2a%21",
            "p%40ss%20w0rd%2F%22quoted%22%5C%26%3Ctag%3E~%C3%A9%0A%2B%25*!",
            "p%40ss+w0rd%2F%22quoted%22%5C%26%3Ctag%3E%7E%C3%A9%0A%2B%25*%21",
            // JSON: plain, with `/` escaped, with HTML's characters escaped, ASCII only.
            r#"p@ss w0rd/\"quoted\"\\&<tag>~é\n+%*!"#,
            r#"p@ss w0rd\/\"quoted\"\\&<tag>~é\n+%*!"#,
            r#"p@ss w0rd/\"quoted\"\\\u0026\u003ctag\u003e~é\n+%*!"#,
            r#"p@ss w0rd/\"quoted\"\\&<tag>~\u00e9\n+%*!"#,
            r#"p@ss w0rd/\"quoted\"\\&<tag>~\u00E9\n+%*!"#,
        ];
        for form in echoed.iter().map(|form| form.to_string()).chain([
            value.bytes().map(|byte| format!("%{byte:02X}")).collect(),
            percent_encoded(&STANDARD.encode(value), UrlForm::Unreserved, true),
            STANDARD.encode(value),
        ]) {
            assert_eq!(scrubber.scrub(&format!("a={form}&b")), format!("a={marker}&b"), "{form}");
            // Streamed, no part of any form goes out ahead of the rest.
            for size in [1, 3, 7] {
                let mut stream = StreamScrub::default();
                let chars: Vec<char> = format!("a={form}&b").chars().collect();
                let mut out: String =
                    chars.chunks(size).map(|piece| stream.push(&scrubber, &piece.iter().collect::<String>())).collect();
                out.push_str(&stream.finish(&scrubber));
                assert_eq!(out, format!("a={marker}&b"), "{form} in pieces of {size}");
            }
        }
    }

    /// What was put in is not looked at again: a secret that spells a part of another's handle,
    /// or of the marker, spoils neither, and scrubbing twice is scrubbing once.
    #[test]
    fn markers_are_never_scrubbed_themselves() {
        let scrubber = SecretScrubber::new([
            (Handle::parse("cred://github/lucia-bot").unwrap(), Secret::new("ghp_0123456789abcdef")),
            (Handle::parse("cred://misc/pin").unwrap(), Secret::new("github")),
            (Handle::parse("cred://misc/word").unwrap(), Secret::new("REDACTED")),
        ]);
        let text = "key ghp_0123456789abcdef of github, REDACTED";
        let clean = "key [REDACTED:cred://github/lucia-bot] of [REDACTED:cred://misc/pin], [REDACTED:cred://misc/word]";
        assert_eq!(scrubber.scrub(text), clean);
        assert_eq!(scrubber.scrub(clean), clean, "scrubbed twice");
        let mut stream = StreamScrub::default();
        let mut out: String = clean.chars().map(|c| stream.push(&scrubber, &c.to_string())).collect();
        out.push_str(&stream.finish(&scrubber));
        assert_eq!(out, clean, "a marker streamed in pieces");
        // The longest secret wins where several begin, and overlapping ones leave nothing whole.
        let nested = SecretScrubber::new([
            (Handle::parse("a/short").unwrap(), Secret::new("abcdef")),
            (Handle::parse("a/long").unwrap(), Secret::new("abcdefghij")),
        ]);
        assert_eq!(nested.scrub("xabcdefghijx"), "x[REDACTED:cred://a/long]x");
    }

    /// With no secret known, `scrub_json` writes the value straight out: the same JSON value as
    /// the path through `serde_json::Value`, the same bytes wherever keys are already in order,
    /// the same errors, and an `f32` read back as the same `f32`. With a secret, it still scrubs.
    #[test]
    fn scrub_json_without_secrets_writes_the_same_json() {
        use std::collections::{BTreeMap, HashMap};
        #[derive(Serialize)]
        #[serde(tag = "kind", rename_all = "camelCase")]
        enum Event {
            Said { text: String, at: Option<String> },
            Counted { counts: HashMap<u64, i64>, ratio: f64, small: f32 },
        }
        #[derive(Serialize)]
        struct Answer<'a> {
            zeta: u64,
            alpha: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            none: Option<u8>,
            nested: Vec<Event>,
            unit: (),
            tuple: (i8, bool),
            not_a_number: f64,
            ordered: BTreeMap<String, Vec<u8>>,
        }
        let answer = Answer {
            zeta: u64::MAX,
            alpha: "quote \" backslash \\ newline \n tab \t 汉字 \u{1F600} \u{7}",
            none: None,
            nested: vec![
                Event::Said { text: "hello".into(), at: None },
                Event::Counted { counts: HashMap::from([(7, i64::MIN), (3, 0)]), ratio: 0.1 + 0.2, small: 1.1 },
            ],
            unit: (),
            tuple: (-128, true),
            not_a_number: f64::NAN,
            ordered: BTreeMap::from([("b".into(), vec![1]), ("a".into(), vec![])]),
        };
        let empty = SecretScrubber::default();
        /// The path every value took before: built as a `Value`, then written.
        fn through_value<T: Serialize + ?Sized>(value: &T) -> String {
            serde_json::to_string(&serde_json::to_value(value).unwrap()).unwrap()
        }
        let fast = empty.scrub_json(&answer).unwrap();
        let read = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
        let (fast_value, slow_value) = (read(&fast), read(&through_value(&answer)));
        // Only the f32's spelling differs: shortest f32 digits against the widened f64's.
        let small = |value: &serde_json::Value| value["nested"][1]["small"].as_f64().unwrap() as f32;
        assert_eq!(small(&fast_value), small(&slow_value));
        assert_eq!(small(&fast_value), 1.1f32);
        let without_small = |mut value: serde_json::Value| {
            value["nested"][1].as_object_mut().unwrap().remove("small");
            value
        };
        assert_eq!(without_small(fast_value), without_small(slow_value));

        // Keys already in order, and values that are JSON already, come out byte for byte.
        for value in [
            serde_json::json!({ "a": [1, 2.5, null], "b": { "c": "汉字 \" \\", "d": false } }),
            serde_json::json!("a bare string"),
            serde_json::json!([]),
        ] {
            assert_eq!(empty.scrub_json(&value).unwrap(), through_value(&value));
        }
        assert_eq!(empty.scrub_json("unsized str").unwrap(), "\"unsized str\"");
        let ordered = BTreeMap::from([("x", 1), ("y", 2)]);
        assert_eq!(empty.scrub_json(&ordered).unwrap(), through_value(&ordered));

        // A map whose keys cannot be JSON keys fails either way.
        let bad: HashMap<(u8, u8), u8> = HashMap::from([((1, 2), 3)]);
        assert!(empty.scrub_json(&bad).is_err());
        assert!(serde_json::to_value(&bad).is_err());

        // A known secret still takes the scrubbing path.
        let handle = Handle::parse("cred://shop/key").unwrap();
        let scrubber = SecretScrubber::new([(handle, Secret::new("tok-4f9a-very-secret"))]);
        let said = Event::Said { text: "the key is tok-4f9a-very-secret".into(), at: None };
        let scrubbed = scrubber.scrub_json(&said).unwrap();
        assert!(!scrubbed.contains("tok-4f9a-very-secret") && scrubbed.contains("cred://shop/key"), "{scrubbed}");
    }
}
