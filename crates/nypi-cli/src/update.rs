//! `nypi update` (decision D98): this machine's NyPi from the public repository's releases,
//! never put in place unchecked and never left half replaced. The pipeline: fetch the release's
//! manifest and its signature, check the signature against the release key built into this
//! program (`nypi_core::update`), download the archive for this machine's target while hashing
//! it, refuse it unless its size and SHA-256 are the signed ones, unpack the one `nypi` it holds
//! (no other path, no link), run it with `--version` and refuse it unless it says the version
//! expected, keep the binary in place as `nypi.prev`, note the update as pending, and rename the
//! new one over `~/.nypi/bin/nypi`. The supervisor confirms a pending update once its services
//! stay up, and puts `nypi.prev` back when they do not.
//!
//! On macOS a release's archive holds `NyPi.app` instead (decision D103): the whole bundle is
//! unpacked under the same checks (no path that leaves it, no link), its `nypi` says the version
//! expected, and it goes where the app is installed (`/Applications`, else `~/Applications`) in
//! renames: the new bundle beside the old, the old one out of the way as `NyPi.app.prev`, the new
//! one into its place. `~/.nypi/bin/nypi` and `~/.local/bin/nypi` link to its `nypi`, which the
//! LaunchAgent runs, and a rollback puts `NyPi.app.prev` back the same way.

use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use nypi_core::config::{Paths, Settings};
use nypi_core::update::{Manifest, Source, Version};
use serde::{Deserialize, Serialize};

/// The target triple this binary was built for: which archive of a release is this machine's.
pub const TARGET: &str = env!("NYPI_TARGET");
/// How long a new binary gets to say its version.
const PREFLIGHT_WAIT: Duration = Duration::from_secs(5);
/// The largest manifest or signature taken.
const MAX_SMALL: usize = 1 << 20;

/// The binary the supervisor runs.
pub fn binary(paths: &Paths) -> PathBuf {
    paths.home.join("bin").join("nypi")
}

fn previous(paths: &Paths) -> PathBuf {
    paths.home.join("bin").join("nypi.prev")
}

fn pending_file(paths: &Paths) -> PathBuf {
    paths.home.join("run").join("update-pending.json")
}

fn state_file(paths: &Paths) -> PathBuf {
    paths.home.join("run").join("update-state.json")
}

/// An update put in place that the supervisor has not confirmed yet.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Pending {
    pub from_version: String,
    pub to_version: String,
    pub started_at: String,
    pub checked_at: String,
    /// Put in place by the supervisor itself, unasked: the user is told when it is confirmed.
    pub automatic: bool,
    /// The supervisor has stopped what ran the old binary once (decision D99).
    #[serde(default)]
    pub restarted: bool,
    /// How many times the supervisor has started while this update was pending.
    #[serde(default)]
    pub supervisor_starts: u32,
    /// Where the update put NyPi.app (decision D103); None for a single binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<String>,
}

/// What the updater remembers between checks.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct State {
    /// The manifest's `ETag`, and the version it named, so an unchanged release costs a 304.
    pub etag: Option<String>,
    pub latest: Option<String>,
    pub last_check: Option<String>,
    /// The version the user was last told of, once.
    pub notified: Option<String>,
    /// A version that did not stay up here: never applied again in the background.
    pub blocked_version: Option<String>,
    pub last_applied: Option<String>,
}

fn read_json<T: serde::de::DeserializeOwned + Default>(file: &Path) -> T {
    std::fs::read_to_string(file).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn write_json<T: Serialize>(file: &Path, value: &T) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let draft = file.with_extension("json.tmp");
    std::fs::write(&draft, serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?)?;
    std::fs::rename(draft, file)
}

pub fn pending(paths: &Paths) -> Option<Pending> {
    pending_file(paths).exists().then(|| read_json(&pending_file(paths)))
}

pub fn save_pending(paths: &Paths, pending: &Pending) {
    let _ = write_json(&pending_file(paths), pending);
}

pub fn clear_pending(paths: &Paths) {
    let _ = std::fs::remove_file(pending_file(paths));
}

pub fn state(paths: &Paths) -> State {
    read_json(&state_file(paths))
}

pub fn save_state(paths: &Paths, state: &State) {
    let _ = write_json(&state_file(paths), state);
}

/// What `apply` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied {
    /// Nothing newer: this is the version.
    UpToDate { version: String },
    /// The new binary is in place, pending the supervisor's confirmation.
    Swapped { from: String, to: String },
}

/// What `check` found.
#[derive(Clone, Debug)]
pub struct Checked {
    pub current: Version,
    pub latest: Manifest,
    pub newer: bool,
    pub page: String,
}

/// What `apply` may do.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// This version (`v0.4.1` or `0.4.1`), older ones too; else the latest, when it is newer.
    pub version: Option<String>,
    /// Take a manifest with no valid signature: a development build without a release key, by
    /// hand only.
    pub allow_unsigned: bool,
}

/// Where releases come from, and how they are checked.
pub struct Updater {
    paths: Paths,
    source: Source,
    /// The release key (base64); None in a development build.
    key: Option<String>,
    target: String,
    current: Version,
    http: reqwest::Client,
    /// The folder NyPi.app goes in; None: where it is installed, else `/Applications` when
    /// this user may write there, else `~/Applications`.
    apps: Option<PathBuf>,
    /// `~/.local/bin`, whose `nypi` links to the app's.
    user_bin: Option<PathBuf>,
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("nypi/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .build()
        .unwrap_or_default()
}

impl Updater {
    /// This machine's updater: the repository in its settings, the key built into the program.
    pub fn new(paths: &Paths, settings: &Settings) -> anyhow::Result<Updater> {
        let source = Source::github(&settings.update.repo).map_err(anyhow::Error::msg)?;
        let key = nypi_core::update::release_public_key().map(str::to_string);
        Ok(Updater {
            paths: paths.clone(),
            source,
            key,
            target: TARGET.into(),
            current: Version::current(),
            http: http(),
            apps: None,
            user_bin: crate::supervisor::user_bin(),
        })
    }

    /// An updater for tests: a loopback source, a test key, a target, and the version to call
    /// this one. An app goes in `Applications` inside the test's NyPi home, never the machine's.
    #[cfg(test)]
    pub fn with(paths: &Paths, source: Source, key: Option<String>, target: &str, current: Version) -> Updater {
        Updater {
            paths: paths.clone(),
            source,
            key,
            target: target.into(),
            current,
            http: http(),
            apps: Some(paths.home.join("Applications")),
            user_bin: None,
        }
    }

    /// Where NyPi.app goes (decision D103): where it is installed now, else `/Applications`
    /// when this user may write there (an administrator, or a folder of their own), else
    /// `~/Applications`.
    pub fn app_target(&self) -> PathBuf {
        if let Some(apps) = &self.apps {
            return apps.join("NyPi.app");
        }
        if let Some(app) = installed_bundle(&self.paths) {
            return app;
        }
        let bundles = nypi_core::protected::app_bundles();
        if let Some(app) = bundles.iter().find(|app| app.join("Contents").exists()) {
            return app.clone();
        }
        let applications = Path::new("/Applications");
        if writable(applications) {
            return applications.join("NyPi.app");
        }
        bundles.last().cloned().unwrap_or_else(|| applications.join("NyPi.app"))
    }

    async fn get(&self, url: &str, limit: usize) -> anyhow::Result<Vec<u8>> {
        let response = self.http.get(url).send().await?;
        anyhow::ensure!(response.status().is_success(), "{url} answered {}", response.status());
        let bytes = response.bytes().await?;
        anyhow::ensure!(bytes.len() <= limit, "{url} is larger than a manifest is");
        Ok(bytes.to_vec())
    }

    /// The release manifest (latest, or `tag`), its signature checked. `etag`: what the last
    /// check saw; None comes back when the release has not changed since.
    pub async fn manifest(
        &self,
        tag: Option<&str>,
        allow_unsigned: bool,
        etag: Option<&str>,
    ) -> anyhow::Result<Option<(Manifest, Option<String>)>> {
        let (url, signature_url) = self.source.manifest(tag);
        let mut request = self.http.get(&url);
        if let Some(etag) = etag {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        let response = request.send().await?;
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            return Ok(None);
        }
        anyhow::ensure!(response.status().is_success(), "no release manifest at {url} ({})", response.status());
        let etag = response.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_string);
        let bytes = response.bytes().await?.to_vec();
        anyhow::ensure!(bytes.len() <= MAX_SMALL, "the release manifest is too large");
        let manifest = match &self.key {
            Some(key) => {
                let signature = self.get(&signature_url, MAX_SMALL).await?;
                let signature = String::from_utf8_lossy(&signature).into_owned();
                nypi_core::update::verify(&bytes, &signature, key).map_err(anyhow::Error::msg)?
            }
            None if allow_unsigned => {
                eprintln!("Warning: this build has no release key; the manifest's signature is not checked.");
                nypi_core::update::read_unsigned(&bytes).map_err(anyhow::Error::msg)?
            }
            None => anyhow::bail!(
                "this build has no release key (NYPI_RELEASE_PUBKEY), so no release can be checked; a development \
                 build may pass --allow-unsigned by hand"
            ),
        };
        Ok(Some((manifest, etag)))
    }

    /// The latest release, and whether it is newer than this version.
    pub async fn check(&self, allow_unsigned: bool) -> anyhow::Result<Checked> {
        let (latest, _) =
            self.manifest(None, allow_unsigned, None).await?.ok_or_else(|| anyhow::anyhow!("no manifest"))?;
        let version = Version::parse(&latest.version).ok_or_else(|| anyhow::anyhow!("the release's version"))?;
        let page = self.source.page(&latest.tag);
        Ok(Checked { newer: version.newer_than(&self.current), current: self.current.clone(), latest, page })
    }

    /// Put a release in place: see the module's comment. Nothing of the installed binary changes
    /// unless every check passes.
    pub async fn apply(&self, options: &Options, automatic: bool) -> anyhow::Result<Applied> {
        let tag = options.version.as_deref().map(nypi_core::update::tag_of);
        let (manifest, _) = self
            .manifest(tag.as_deref(), options.allow_unsigned && !automatic, None)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no manifest"))?;
        let version = Version::parse(&manifest.version)
            .ok_or_else(|| anyhow::anyhow!("the release's version {} does not read", manifest.version))?;
        if options.version.is_none() && !version.newer_than(&self.current) {
            return Ok(Applied::UpToDate { version: self.current.to_string() });
        }
        let asset = manifest
            .assets
            .get(&self.target)
            .ok_or_else(|| anyhow::anyhow!("release {} has no build for {}", manifest.version, self.target))?;
        let bin = self.paths.home.join("bin");
        let staging = bin.join(".staging");
        std::fs::create_dir_all(&staging)?;
        let archive = staging.join(format!("{}.tar.gz", uuid::Uuid::new_v4().simple()));
        let outcome = self.put_in_place(&manifest, asset, &archive, &version, automatic).await;
        let _ = std::fs::remove_dir_all(&staging);
        let _ = std::fs::remove_file(bin.join("nypi.new"));
        outcome
    }

    async fn put_in_place(
        &self,
        manifest: &Manifest,
        asset: &nypi_core::update::Asset,
        archive: &Path,
        version: &Version,
        automatic: bool,
    ) -> anyhow::Result<Applied> {
        self.download(&self.source.asset(&manifest.tag, &asset.file), archive, asset).await?;
        let unpacked_dir = archive.with_extension("unpacked");
        let (from, to) = (archive.to_path_buf(), unpacked_dir.clone());
        let unpacked = tokio::task::spawn_blocking(move || extract(&from, &to)).await?.map_err(anyhow::Error::msg)?;
        let (from, to) = (self.current.to_string(), version.to_string());
        match unpacked {
            Unpacked::Binary(staged) => {
                if let Some(app) = installed_bundle(&self.paths) {
                    anyhow::bail!(
                        "this machine runs NyPi from {}, and release {to} has no app for it: install it with the \
                         installer instead",
                        app.display()
                    );
                }
                preflight(&staged, version).await?;
                let new = self.paths.home.join("bin").join("nypi.new");
                std::fs::rename(&staged, &new)?;
                swap(&self.paths, &new, &from, &to, automatic)?;
            }
            Unpacked::Bundle(staged) => {
                preflight(&staged.join("Contents").join("MacOS").join("nypi"), version).await?;
                // A build signed only ad hoc would be stopped by Gatekeeper if it were marked as
                // downloaded; nothing here marks it, but a copy made by hand may have been.
                if cfg!(target_os = "macos") {
                    let _ = tokio::process::Command::new("xattr")
                        .args(["-dr", "com.apple.quarantine"])
                        .arg(&staged)
                        .output()
                        .await;
                }
                let app_was_running = nypi_hub::notify::app_running(&self.paths.home);
                let target = self.app_target();
                let places = Places { target: target.clone(), user_bin: self.user_bin.clone() };
                swap_bundle(&self.paths, &staged, &places, &from, &to, automatic)?;
                if app_was_running {
                    relaunch_app(&self.paths, &target).await;
                }
            }
        }
        Ok(Applied::Swapped { from, to })
    }

    /// Download `url` to `to`, refusing it unless it is exactly `asset`'s size and SHA-256.
    async fn download(&self, url: &str, to: &Path, asset: &nypi_core::update::Asset) -> anyhow::Result<()> {
        let mut response = self.http.get(url).send().await?;
        anyhow::ensure!(response.status().is_success(), "{url} answered {}", response.status());
        let mut file = std::fs::File::create(to)?;
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        let mut size = 0u64;
        while let Some(chunk) = response.chunk().await? {
            size += chunk.len() as u64;
            anyhow::ensure!(size <= asset.size, "the archive is larger than the signed size");
            digest.update(&chunk);
            file.write_all(&chunk)?;
        }
        file.sync_all()?;
        anyhow::ensure!(size == asset.size, "the archive is {size} bytes, not the signed {}", asset.size);
        let sha: String = digest.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
        anyhow::ensure!(sha.eq_ignore_ascii_case(asset.sha256.trim()), "the archive's SHA-256 is not the signed one");
        Ok(())
    }
}

/// The app bundle a macOS release's archive holds (decision D103).
const APP: &str = "NyPi.app";

/// What a release archive held, unpacked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unpacked {
    /// One `nypi` (Linux, and macOS releases before decision D103).
    Binary(PathBuf),
    /// `NyPi.app`, with its `nypi` in `Contents/MacOS`.
    Bundle(PathBuf),
}

/// Unpack a release archive into the new folder `into`: its one top-level `nypi`, executable,
/// or its `NyPi.app`, whole. Anything else in it is left. An archive with a path that leaves it,
/// a link (or any entry that is not a plain file or a folder in the app), a name twice, or
/// neither `nypi` nor an app with one is refused whole.
pub fn extract(archive: &Path, into: &Path) -> Result<Unpacked, String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    std::fs::create_dir_all(into).map_err(|e| e.to_string())?;
    let mut binary = false;
    let mut bundle = false;
    for entry in tar.entries().map_err(|e| format!("the archive does not read: {e}"))? {
        let mut entry = entry.map_err(|e| format!("the archive does not read: {e}"))?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let parts: Vec<Component> = path.components().filter(|part| *part != Component::CurDir).collect();
        if path.is_absolute() || parts.iter().any(|part| !matches!(part, Component::Normal(_))) {
            return Err(format!("the archive has a path that leaves it: {}", path.display()));
        }
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            return Err(format!("the archive has a link: {}", path.display()));
        }
        let Some(first) = parts.first() else { continue };
        let is_binary = parts.len() == 1 && first.as_os_str() == "nypi";
        let in_app = first.as_os_str() == APP;
        if is_binary {
            if !kind.is_file() || binary {
                return Err("the archive's nypi is not one plain file".into());
            }
            binary = true;
        } else if in_app {
            // What a Mac's tar adds for extended attributes (`._name`) is no part of the app,
            // and would break its signature's seal.
            if parts.iter().any(|part| part.as_os_str().to_string_lossy().starts_with("._")) {
                continue;
            }
            bundle = true;
        } else {
            continue;
        }
        let relative: PathBuf = parts.iter().collect();
        let out_path = into.join(&relative);
        if kind.is_dir() && in_app {
            std::fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
            continue;
        }
        if !kind.is_file() {
            return Err(format!("the archive has an entry that is neither a file nor a folder: {}", path.display()));
        }
        if let Some(dir) = out_path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        // Executable when it was, never more than the owner may write.
        let mode = if is_binary { 0o755 } else { entry.header().mode().unwrap_or(0o644) & 0o755 };
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&out_path)
            .map_err(|e| format!("the archive has {} twice, or it cannot be written: {e}", path.display()))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        out.sync_all().map_err(|e| e.to_string())?;
        drop(out);
        std::fs::set_permissions(&out_path, std::fs::Permissions::from_mode(mode)).map_err(|e| e.to_string())?;
    }
    if bundle {
        let app = into.join(APP);
        let inside = app.join("Contents").join("MacOS").join("nypi");
        if !std::fs::symlink_metadata(&inside).is_ok_and(|meta| meta.is_file()) {
            return Err(format!("the archive's {APP} holds no Contents/MacOS/nypi"));
        }
        return Ok(Unpacked::Bundle(app));
    }
    if !binary {
        return Err("the archive holds no nypi".into());
    }
    Ok(Unpacked::Binary(into.join("nypi")))
}

/// Whether this user may make files in `dir`.
fn writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(name) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else { return false };
    // SAFETY: access reads a NUL-terminated path and reports through its return value.
    unsafe { libc::access(name.as_ptr(), libc::W_OK) == 0 }
}

/// The app the installed binary links to (decision D103): `~/.nypi/bin/nypi` is a link to
/// `<NyPi.app>/Contents/MacOS/nypi`.
pub fn installed_bundle(paths: &Paths) -> Option<PathBuf> {
    let link = std::fs::read_link(binary(paths)).ok()?;
    let link = if link.is_relative() { paths.home.join("bin").join(link) } else { link };
    let app = link.parent()?.parent()?.parent()?;
    let shaped = link.file_name()? == "nypi"
        && link.parent()?.file_name()? == "MacOS"
        && link.parent()?.parent()?.file_name()? == "Contents"
        && app.extension().is_some_and(|extension| extension == "app");
    shaped.then(|| app.to_path_buf())
}

/// Where the app an update replaced is kept: `~/.nypi/bin/NyPi.app.prev`, when that is on the
/// app's own disk (so keeping it and putting it back are renames); else beside the app.
fn previous_bundle(paths: &Paths, target: &Path) -> PathBuf {
    use std::os::unix::fs::MetadataExt;
    let bin = paths.home.join("bin");
    let parent = target.parent().unwrap_or(Path::new("/"));
    let device = |dir: &Path| std::fs::metadata(dir).map(|meta| meta.dev()).ok();
    match (device(&bin), device(parent)) {
        (Some(a), Some(b)) if a == b => bin.join(format!("{APP}.prev")),
        _ => parent.join(format!(".{APP}.prev")),
    }
}

/// Where an update puts the app, and the `~/.local/bin` whose `nypi` links to it.
struct Places {
    target: PathBuf,
    user_bin: Option<PathBuf>,
}

/// A folder by another name beside `of`, which no other update would take.
fn beside(of: &Path, what: &str) -> PathBuf {
    let parent = of.parent().unwrap_or(Path::new("/"));
    parent.join(format!(".{APP}.{what}-{}", uuid::Uuid::new_v4().simple()))
}

/// Copy a folder of plain files and folders (what `extract` makes), keeping each file's mode.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        } else {
            return Err(std::io::Error::other(format!("{} is not a plain file", entry.path().display())));
        }
    }
    Ok(())
}

/// Put the unpacked app in place (decision D103), each step that changes the installed app a
/// rename: the new app first beside the target (copied there when the staging folder is on
/// another disk), the installed app then kept as the previous one, the update noted as pending,
/// and the new app renamed into the target. The links and the LaunchAgent's file then name it.
fn swap_bundle(
    paths: &Paths,
    staged: &Path,
    places: &Places,
    from: &str,
    to: &str,
    automatic: bool,
) -> anyhow::Result<()> {
    let target = &places.target;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let new = beside(target, "new");
    if let Err(error) = std::fs::rename(staged, &new) {
        if error.raw_os_error() != Some(libc::EXDEV) {
            return Err(
                anyhow::Error::new(error).context(format!("cannot put the new app beside {}", target.display()))
            );
        }
        if let Err(error) = copy_tree(staged, &new) {
            let _ = std::fs::remove_dir_all(&new);
            return Err(anyhow::Error::new(error).context(format!("cannot copy the new app to {}", new.display())));
        }
    }
    // A machine that ran a single binary until now keeps it, for a rollback.
    let installed = binary(paths);
    if std::fs::symlink_metadata(&installed).is_ok_and(|meta| meta.is_file()) {
        let draft = paths.home.join("bin").join("nypi.prev.tmp");
        std::fs::copy(&installed, &draft)?;
        std::fs::rename(&draft, previous(paths))?;
    }
    let prev = previous_bundle(paths, target);
    if target.exists() {
        if prev.exists() {
            std::fs::remove_dir_all(&prev)?;
        }
        if let Err(error) = std::fs::rename(target, &prev) {
            let _ = std::fs::remove_dir_all(&new);
            return Err(anyhow::Error::new(error).context(format!("cannot set {} aside", target.display())));
        }
    }
    let now = chrono::Utc::now().to_rfc3339();
    let pending = Pending {
        from_version: from.into(),
        to_version: to.into(),
        started_at: now.clone(),
        checked_at: now,
        automatic,
        bundle: Some(target.display().to_string()),
        ..Default::default()
    };
    write_json(&pending_file(paths), &pending)?;
    if let Err(error) = std::fs::rename(&new, target) {
        // Nothing is left half done: the installed app goes back where it was.
        if prev.exists() {
            let _ = std::fs::rename(&prev, target);
        }
        let _ = std::fs::remove_dir_all(&new);
        clear_pending(paths);
        return Err(anyhow::Error::new(error).context(format!("cannot put the new app at {}", target.display())));
    }
    let program = target.join("Contents").join("MacOS").join("nypi");
    crate::supervisor::link_binaries(paths, &program, places.user_bin.as_deref())?;
    crate::supervisor::refresh_plist(paths, &program, true)?;
    Ok(())
}

/// Put the app an update replaced back at `target`, in renames; the app that failed goes.
fn roll_back_bundle(paths: &Paths, target: &Path, user_bin: Option<&Path>) -> anyhow::Result<()> {
    let prev = previous_bundle(paths, target);
    anyhow::ensure!(prev.exists(), "there is no previous app ({}) to go back to", prev.display());
    let failed = beside(target, "failed");
    if target.exists() {
        std::fs::rename(target, &failed)?;
    }
    if let Err(error) = std::fs::rename(&prev, target) {
        let _ = std::fs::rename(&failed, target);
        return Err(error.into());
    }
    let _ = std::fs::remove_dir_all(&failed);
    crate::supervisor::link_binaries(paths, &target.join("Contents").join("MacOS").join("nypi"), user_bin)?;
    Ok(())
}

/// The app a rollback is about: the pending update's, else the one the installed binary links to.
fn bundle_to_roll_back(paths: &Paths) -> Option<PathBuf> {
    pending(paths).and_then(|pending| pending.bundle).map(PathBuf::from).or_else(|| installed_bundle(paths))
}

/// Put back what the last update replaced: the previous app when there is one; else the
/// previous single binary, which a machine that ran one before its first app kept (the app that
/// replaced it goes, and the LaunchAgent's file names the binary again).
fn restore_previous(paths: &Paths) -> anyhow::Result<()> {
    let user_bin = crate::supervisor::user_bin();
    let user_bin = if cfg!(test) { None } else { user_bin };
    if let Some(target) = bundle_to_roll_back(paths) {
        if previous_bundle(paths, &target).exists() {
            return roll_back_bundle(paths, &target, user_bin.as_deref());
        }
        let prev = previous(paths);
        anyhow::ensure!(prev.exists(), "there is no previous app or binary to go back to");
        std::fs::rename(&prev, binary(paths))?;
        let failed = beside(&target, "failed");
        if std::fs::rename(&target, &failed).is_ok() {
            let _ = std::fs::remove_dir_all(&failed);
        }
        if let Some(dir) = user_bin.filter(|dir| dir.is_dir()) {
            let _ = crate::supervisor::link_to(&binary(paths), &dir.join("nypi"));
        }
        crate::supervisor::refresh_plist(paths, &binary(paths), false)?;
        return Ok(());
    }
    let prev = previous(paths);
    anyhow::ensure!(prev.exists(), "there is no previous binary ({}) to go back to", prev.display());
    std::fs::rename(&prev, binary(paths))?;
    Ok(())
}

/// NyPi.app was running on the bundle just replaced: it is stopped and started again from the
/// new one, in the menu bar, as it was.
async fn relaunch_app(paths: &Paths, target: &Path) {
    if cfg!(test) || !cfg!(target_os = "macos") {
        return;
    }
    let status: Option<serde_json::Value> =
        std::fs::read_to_string(paths.app_status()).ok().and_then(|text| serde_json::from_str(&text).ok());
    if let Some(pid) = status.and_then(|status| status["pid"].as_u64()).and_then(|pid| i32::try_from(pid).ok()) {
        // SAFETY: kill takes any pid and signal and reports failure through its return value.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        for _ in 0..30 {
            if !nypi_core::ledger::process_alive(pid as u32) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let _ = tokio::process::Command::new("open").args(["-g", "-a"]).arg(target).output().await;
}

/// The new binary runs here and says the version expected, within five seconds; else it is
/// refused (another architecture, a missing library, a broken file).
pub async fn preflight(binary: &Path, version: &Version) -> anyhow::Result<()> {
    let run = tokio::process::Command::new(binary).arg("--version").kill_on_drop(true).output();
    let output = tokio::time::timeout(PREFLIGHT_WAIT, run)
        .await
        .map_err(|_| anyhow::anyhow!("the new binary did not answer --version in time"))??;
    let said = String::from_utf8_lossy(&output.stdout);
    anyhow::ensure!(output.status.success(), "the new binary does not run here ({})", output.status);
    anyhow::ensure!(
        said.starts_with(&format!("nypi {version}")),
        "the new binary says {:?}, not nypi {version}",
        said.lines().next().unwrap_or_default()
    );
    Ok(())
}

/// Keep the installed binary as `nypi.prev`, note the update as pending, and rename the new one
/// over it: each step a rename, so no reader ever sees half a binary.
fn swap(paths: &Paths, new: &Path, from: &str, to: &str, automatic: bool) -> anyhow::Result<()> {
    let installed = binary(paths);
    if installed.exists() {
        let draft = paths.home.join("bin").join("nypi.prev.tmp");
        std::fs::copy(&installed, &draft)?;
        std::fs::rename(&draft, previous(paths))?;
    }
    let now = chrono::Utc::now().to_rfc3339();
    let pending = Pending {
        from_version: from.into(),
        to_version: to.into(),
        started_at: now.clone(),
        checked_at: now,
        automatic,
        ..Default::default()
    };
    write_json(&pending_file(paths), &pending)?;
    std::fs::rename(new, &installed)?;
    Ok(())
}

/// `nypi update rollback`: put `nypi.prev` back, or `NyPi.app.prev` on a machine that runs the
/// app. The version restored, from the pending note.
pub fn rollback(paths: &Paths) -> anyhow::Result<String> {
    let from = pending(paths).map(|pending| pending.from_version).unwrap_or_default();
    restore_previous(paths)?;
    clear_pending(paths);
    Ok(from)
}

/// When the binary a user typed `nypi` with is not the one the supervisor runs, the two can
/// differ after an update: a note on how to keep them one.
pub fn same_binary_note(paths: &Paths) -> Option<String> {
    let current = std::env::current_exe().ok()?;
    let installed = binary(paths);
    if current.canonicalize().ok()? == installed.canonicalize().ok()? {
        return None;
    }
    let linked = std::fs::symlink_metadata(&current).is_ok_and(|meta| meta.file_type().is_symlink());
    (!linked).then(|| {
        format!(
            "This nypi ({}) is a copy of its own; to keep it the one the supervisor runs: ln -sf {} {}",
            current.display(),
            installed.display(),
            current.display()
        )
    })
}

/// A new release in the background (supervisor, decision D98): checked every
/// `checkIntervalHours` (with this machine's own offset, so a fleet does not ask at once), and
/// told once per version; in `auto` mode put in place when `idle` says the machine is idle and
/// the window is open. True when a new binary was put in place (the supervisor then restarts).
pub async fn background(
    paths: &Paths,
    settings: &Settings,
    updater: &Updater,
    idle: impl Fn() -> bool,
    tell: impl AsyncFnOnce(String),
) -> bool {
    use nypi_core::config::UpdateMode;
    let mode = settings.update.effective_mode(settings.relay.enabled);
    if mode == UpdateMode::Off {
        return false;
    }
    let mut state = state(paths);
    let now = chrono::Utc::now();
    let every = chrono::Duration::seconds((settings.update.check_interval_hours.max(0.1) * 3600.0) as i64);
    let offset = chrono::Duration::seconds((machine_offset(paths) % 600) as i64);
    let due = state
        .last_check
        .as_deref()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .is_none_or(|last| now >= last.with_timezone(&chrono::Utc) + every + offset);
    if !due {
        return false;
    }
    state.last_check = Some(now.to_rfc3339());
    let fetched = updater.manifest(None, false, state.etag.as_deref()).await;
    let latest = match fetched {
        Ok(Some((manifest, etag))) => {
            state.etag = etag;
            state.latest = Some(manifest.version.clone());
            manifest.version
        }
        Ok(None) => match state.latest.clone() {
            Some(latest) => latest,
            None => {
                save_state(paths, &state);
                return false;
            }
        },
        Err(_) => {
            save_state(paths, &state);
            return false;
        }
    };
    let newer = Version::parse(&latest).is_some_and(|latest| latest.newer_than(&updater.current));
    let blocked = state.blocked_version.as_deref() == Some(latest.as_str());
    if !newer || blocked {
        save_state(paths, &state);
        return false;
    }
    let window_open = settings.update.auto_apply_window.as_deref().is_none_or(|window| {
        use chrono::Timelike;
        let local = chrono::Local::now();
        nypi_core::update::in_window(Some(window), local.hour() * 60 + local.minute())
    });
    if mode == UpdateMode::Auto && window_open && idle() {
        save_state(paths, &state);
        let options = Options { version: Some(latest.clone()), allow_unsigned: false };
        match updater.apply(&options, true).await {
            Ok(applied) => return matches!(applied, Applied::Swapped { .. }),
            // Said once per version, not failed silently at every check (decision D99).
            Err(error) => {
                eprintln!("automatic update to {latest} failed: {error:#}");
                let mut state = self::state(paths);
                if state.notified.as_deref() != Some(latest.as_str()) {
                    state.notified = Some(latest.clone());
                    save_state(paths, &state);
                    tell(format!(
                        "NyPi v{latest} is available, and automatic update failed ({error:#}) — run nypi update"
                    ))
                    .await;
                }
                return false;
            }
        }
    }
    if state.notified.as_deref() != Some(latest.as_str()) {
        state.notified = Some(latest.clone());
        save_state(paths, &state);
        tell(format!("NyPi v{latest} is available — run nypi update")).await;
        return false;
    }
    save_state(paths, &state);
    false
}

/// A number of this machine's own, from its home's path, so machines check at different times.
fn machine_offset(paths: &Paths) -> u64 {
    paths.home.display().to_string().bytes().fold(7u64, |acc, byte| acc.wrapping_mul(31).wrapping_add(byte as u64))
}

/// What the supervisor does with a pending update this round (decision D98).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Not yet: the services have not been up long enough.
    Wait,
    /// Every service has stayed up for 30 seconds: the update holds.
    Confirm,
    /// A service kept stopping, or never came up within 90 seconds: put the old binary back.
    RollBack,
}

pub const CONFIRM_AFTER: Duration = Duration::from_secs(30);
pub const GIVE_UP_AFTER: Duration = Duration::from_secs(90);

/// The verdict on `pending` at `now`: `healthy_for` is how long every service of this machine
/// has been up together (None while one is down), `crashed` whether one kept stopping.
pub fn verdict(
    pending: &Pending,
    now: chrono::DateTime<chrono::Utc>,
    healthy_for: Option<Duration>,
    crashed: bool,
) -> Verdict {
    if crashed {
        return Verdict::RollBack;
    }
    if healthy_for.is_some_and(|up| up >= CONFIRM_AFTER) {
        return Verdict::Confirm;
    }
    let started = chrono::DateTime::parse_from_rfc3339(&pending.started_at).map(|at| at.with_timezone(&chrono::Utc));
    let late = started.is_ok_and(|at| now - at > chrono::Duration::from_std(GIVE_UP_AFTER).unwrap_or_default());
    if late && healthy_for.is_none() { Verdict::RollBack } else { Verdict::Wait }
}

/// The update held: forget the pending note, and remember it as applied.
pub fn confirm(paths: &Paths) -> Option<Pending> {
    let pending = pending(paths)?;
    clear_pending(paths);
    let mut state = state(paths);
    state.last_applied = Some(pending.to_version.clone());
    save_state(paths, &state);
    Some(pending)
}

/// The update did not hold: put `nypi.prev` back, never try that version again in the
/// background, and say so. What to tell the user.
pub fn roll_back_failed(paths: &Paths) -> anyhow::Result<String> {
    let pending = pending(paths).unwrap_or_default();
    restore_previous(paths)?;
    let mut state = state(paths);
    state.blocked_version = Some(pending.to_version.clone());
    save_state(paths, &state);
    clear_pending(paths);
    Ok(format!(
        "Failed: update to v{} did not stay healthy; rolled back to v{}.",
        pending.to_version, pending.from_version
    ))
}

/// Whether a rollback is possible: there is a previous binary, or a previous app.
pub fn can_roll_back(paths: &Paths) -> bool {
    previous(paths).exists() || bundle_to_roll_back(paths).is_some_and(|app| previous_bundle(paths, &app).exists())
}

/// `nypi update keygen`: a release signing key. The private half goes to `out` (owner-only);
/// the public half is printed, to be built in with `NYPI_RELEASE_PUBKEY`.
pub fn keygen(out: &Path) -> anyhow::Result<String> {
    anyhow::ensure!(!out.exists(), "{} exists already; it is not overwritten", out.display());
    let pair = nypi_core::update::generate().map_err(anyhow::Error::msg)?;
    use base64::Engine;
    let text = base64::engine::general_purpose::STANDARD.encode(&pair.private_pkcs8);
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(out)?;
    file.write_all(text.as_bytes())?;
    Ok(pair.public)
}

/// `nypi update sign <manifest> [--key <file>]`: write `<manifest>.sig`. The key comes from the
/// file, or from `NYPI_RELEASE_SIGNING_KEY` (base64), as a release pipeline gives it.
pub fn sign(manifest: &Path, key: Option<&Path>) -> anyhow::Result<PathBuf> {
    let private = match key {
        Some(file) => std::fs::read(file)?,
        None => std::env::var("NYPI_RELEASE_SIGNING_KEY")
            .map_err(|_| anyhow::anyhow!("no key: pass --key <file> or set NYPI_RELEASE_SIGNING_KEY"))?
            .into_bytes(),
    };
    let private = nypi_core::update::read_private(&private).map_err(anyhow::Error::msg)?;
    let bytes = std::fs::read(manifest)?;
    nypi_core::update::read_unsigned(&bytes).map_err(anyhow::Error::msg)?;
    let signature = nypi_core::update::sign(&private, &bytes).map_err(anyhow::Error::msg)?;
    let out = PathBuf::from(format!("{}.sig", manifest.display()));
    std::fs::write(&out, signature)?;
    Ok(out)
}

/// `nypi update --node <name>`, in the hub (decision D98): the node checks and puts the release
/// in place itself, against its own release key, and says what it did.
pub async fn update_node(
    nodes: &nypi_hub::nodes::Nodes,
    name: &str,
    version: Option<String>,
) -> anyhow::Result<String> {
    let node = nodes.get(name).ok_or_else(|| anyhow::anyhow!("no node named {name} is connected"))?;
    node.update(version, Duration::from_secs(900)).await.map_err(|why| anyhow::anyhow!("{name}: {why}"))
}

/// How long a node gets to come back on its new version.
const BACK_WAIT: Duration = Duration::from_secs(180);

/// `nypi update --all`, in the hub: every node in turn (one that runs the relay only when
/// `include_relay`), each back on the new version before the next, stopping at the first that
/// fails; then the hub itself, restarted last.
pub async fn update_all(
    paths: &Paths,
    nodes: &nypi_hub::nodes::Nodes,
    version: Option<String>,
    include_relay: bool,
) -> anyhow::Result<i32> {
    let settings = Settings::load(paths, &paths.home).unwrap_or_default();
    let updater = Updater::new(paths, &settings)?;
    let target = match version {
        Some(version) => nypi_core::update::tag_of(&version).trim_start_matches('v').to_string(),
        None => updater.check(false).await?.latest.version,
    };
    nypi_hub::outln!("Updating every machine to NyPi {target}, one by one.");
    for (name, node) in nodes.paired() {
        let report = nypi_node::NodeLink::report(&*node);
        if report.relay && !include_relay {
            nypi_hub::outln!("{name}: left alone, it runs the relay (--include-relay updates it too).");
            continue;
        }
        if report.identity.version == target {
            nypi_hub::outln!("{name}: on {target} already.");
            continue;
        }
        let said = update_node(nodes, &name, Some(target.clone())).await;
        let said = match said {
            Ok(said) => said,
            Err(why) => anyhow::bail!("stopped at {name}: {why:#}"),
        };
        nypi_hub::outln!("{name}: {said}");
        let back = tokio::time::timeout(BACK_WAIT, async {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let now = nodes.get(&name).map(|node| nypi_node::NodeLink::report(&*node).identity.version);
                if now.as_deref() == Some(target.as_str()) {
                    return;
                }
            }
        });
        if back.await.is_err() {
            anyhow::bail!("stopped at {name}: it did not come back on {target} within three minutes");
        }
        nypi_hub::outln!("{name}: back, on {target}.");
    }
    let options = Options { version: Some(target.clone()), allow_unsigned: false };
    match updater.apply(&options, false).await? {
        Applied::UpToDate { version } => nypi_hub::outln!("The hub is on {version} already."),
        Applied::Swapped { from, to } => {
            nypi_hub::outln!("The hub: {to} is in place (was {from}); it starts again in a moment.");
            // After the answer has gone back to whoever asked.
            tokio::spawn(async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                let _ = crate::supervisor::restart();
            });
        }
    }
    Ok(0)
}

/// What a node does when the hub asks it to update (decision D98): put the release in place
/// with its own updater and key, answer, then start its supervisor again on it.
pub async fn update_for_hub(paths: &Paths, version: Option<String>) -> Result<String, String> {
    let settings = Settings::load(paths, &paths.home).unwrap_or_default();
    let updater = Updater::new(paths, &settings).map_err(|error| format!("{error:#}"))?;
    let options = Options { version, allow_unsigned: false };
    match updater.apply(&options, false).await.map_err(|error| format!("{error:#}"))? {
        Applied::UpToDate { version } => Ok(format!("on {version} already")),
        Applied::Swapped { from, to } => {
            // After the answer has gone to the hub.
            tokio::spawn(async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let _ = crate::supervisor::restart();
            });
            Ok(format!("{to} in place (was {from}); starting again on it"))
        }
    }
}
