//! Project trust (decision D61), ported from Pi's `core/trust-manager.ts` and
//! `core/project-trust.ts`: a folder's own NyPi configuration (`.nypi/settings.json`,
//! `.nypi/specialists`, `.nypi/skills`, `.agents/skills`) can add programs
//! as tools and start MCP servers, so it is loaded only from folders the user has said they
//! trust. Decisions live in `~/.nypi/trust.json`, a map from a canonical path to true or false;
//! the nearest ancestor with a decision wins, as in Pi. Only the user writes it (`nypi trust`,
//! or the question a terminal asks at startup); the Inspector guard and the tool sandbox keep
//! the agent away from it.
//!
//! The programs a folder's `settings.json` names (`mcpServers`, `commandTools`) need more than
//! that (decision D133): the user's yes to exactly that folder, for exactly the file they said
//! yes to. The decision then holds the file's SHA-256 digest (its pin). Trust a folder inherits
//! from one above it, or a file a `git pull` changed, starts none of them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Paths;

/// What in a folder needs the user's trust before NyPi loads it, relative to the folder.
const TRUST_REQUIRING: [&str; 4] = [".nypi/settings.json", ".nypi/specialists", ".nypi/skills", ".agents/skills"];

/// Whether a folder's own configuration may be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trust {
    /// The user trusts this folder or one above it.
    Trusted,
    /// The user declined this folder or one above it.
    Declined,
    /// Nobody has decided, and the folder has configuration that would be loaded: it is not.
    Undecided { found: Vec<String> },
}

impl Trust {
    pub fn is_trusted(&self) -> bool {
        *self == Trust::Trusted
    }
}

/// The user's decision for one folder, as the store keeps it: `true`, `false`, or, for a trusted
/// folder whose settings file names programs, the decision with that file's digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum Decision {
    Plain(bool),
    #[serde(rename_all = "camelCase")]
    Pinned {
        trusted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings_sha256: Option<String>,
    },
}

impl Decision {
    fn trusted(&self) -> bool {
        match self {
            Decision::Plain(trusted) | Decision::Pinned { trusted, .. } => *trusted,
        }
    }

    fn pin(&self) -> Option<&str> {
        match self {
            Decision::Pinned { trusted: true, settings_sha256 } => settings_sha256.as_deref(),
            _ => None,
        }
    }
}

/// A folder's own `.nypi/settings.json` as it was read once: the bytes that are parsed are the
/// bytes whose digest is pinned, shown to the user, or compared, so nothing can change the file
/// between two of them.
#[derive(Clone, Debug)]
pub struct ProjectFile {
    pub path: PathBuf,
    bytes: Vec<u8>,
}

impl ProjectFile {
    /// The file of `folder`; None when it has none that reads.
    pub fn read(folder: &Path) -> Option<ProjectFile> {
        let path = folder.join(".nypi").join("settings.json");
        let bytes = std::fs::read(&path).ok()?;
        Some(ProjectFile { path, bytes })
    }

    pub fn parse(&self) -> anyhow::Result<serde_json::Value> {
        serde_json::from_slice(&self.bytes)
            .map_err(|error| anyhow::anyhow!("invalid settings file {}: {error}", self.path.display()))
    }

    /// The SHA-256 digest of the file, in hexadecimal.
    pub fn digest(&self) -> String {
        let digest = ring::digest::digest(&ring::digest::SHA256, &self.bytes);
        digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The programs the file names, as `mcpServers.docs` and `commandTools.lint`.
    pub fn programs(&self) -> Vec<String> {
        self.parse().map(|value| crate::config::project_programs(&value)).unwrap_or_default()
    }
}

pub struct TrustStore {
    path: PathBuf,
}

/// The path trust is recorded under: symlinks resolved, so one folder has one name, also when
/// it does not exist yet (a declined parent covers a folder created later).
fn canonical(dir: &Path) -> PathBuf {
    crate::protected::real_path(dir)
}

/// The trust-requiring configuration that exists in `cwd`, whoever it belongs to.
fn project_resources(cwd: &Path) -> Vec<String> {
    TRUST_REQUIRING.iter().filter(|entry| cwd.join(entry).exists()).map(|entry| entry.to_string()).collect()
}

impl TrustStore {
    pub fn new(paths: &Paths) -> Self {
        TrustStore { path: paths.home.join("trust.json") }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The configuration in `cwd` that is that folder's own and needs the user's trust. What
    /// NyPi loads anyway is not a project's: in the user's home directory `.nypi` is NyPi's own
    /// home and `.agents/skills` is the user-level skill folder, so a daemon working there has
    /// nothing to ask about.
    pub fn found(&self, cwd: &Path) -> Vec<String> {
        let own = self.path.parent().map(crate::protected::real_path);
        let at_home = dirs::home_dir().is_some_and(|home| canonical(&home) == canonical(cwd));
        project_resources(cwd)
            .into_iter()
            .filter(|entry| {
                let inside_own = own.as_ref().is_some_and(|home| canonical(&cwd.join(entry)).starts_with(home));
                let user_level = at_home && entry == ".agents/skills";
                !(inside_own || user_level)
            })
            .collect()
    }

    /// The decisions on file. A store that cannot be read counts as empty: nothing is trusted.
    fn read(&self) -> BTreeMap<PathBuf, Decision> {
        decisions_of(std::fs::read(&self.path).ok().as_deref())
    }

    /// The decision that applies to `cwd` and the folder it was made for: its own, or the
    /// nearest ancestor's.
    pub fn decision(&self, cwd: &Path) -> Option<(PathBuf, bool)> {
        let decisions = self.read();
        let cwd = canonical(cwd);
        cwd.ancestors().find_map(|dir| decisions.get(dir).map(|decision| (dir.to_path_buf(), decision.trusted())))
    }

    /// The folders the user trusts, for what keeps their `.nypi` from the agent's programs.
    pub fn trusted_folders(&self) -> Vec<PathBuf> {
        self.read().into_iter().filter(|(_, decision)| decision.trusted()).map(|(dir, _)| dir).collect()
    }

    /// Whether the programs in `file`, `cwd`'s own settings file, may start: the user said yes to
    /// exactly this folder while the file was exactly this (decision D133).
    pub fn pinned(&self, cwd: &Path, file: &ProjectFile) -> bool {
        self.read().get(&canonical(cwd)).and_then(Decision::pin).is_some_and(|pin| pin == file.digest())
    }

    /// The programs of `cwd`'s settings file that a trusted folder would add and the user has not
    /// said yes to as the file is now, with the file: what there is to ask about.
    pub fn unpinned_programs(&self, cwd: &Path) -> Option<(ProjectFile, Vec<String>)> {
        if !matches!(self.decision(cwd), Some((_, true))) || !self.found(cwd).iter().any(|e| e == TRUST_REQUIRING[0]) {
            return None;
        }
        let file = ProjectFile::read(cwd)?;
        let programs = file.programs();
        (!programs.is_empty() && !self.pinned(cwd, &file)).then_some((file, programs))
    }

    /// Whether `cwd`'s configuration may be loaded. As in Pi, a folder with nothing to load is
    /// trusted unless the user declined it, and an undecided folder with something to load is
    /// not: the caller asks the user, or leaves the configuration out.
    pub fn resolve(&self, cwd: &Path) -> Trust {
        match self.decision(cwd) {
            Some((_, true)) => Trust::Trusted,
            Some((_, false)) => Trust::Declined,
            None => match self.found(cwd) {
                found if found.is_empty() => Trust::Trusted,
                found => Trust::Undecided { found },
            },
        }
    }

    /// Record (or with `None`, forget) the user's decision for `dir`. A yes pins the folder's own
    /// settings file as it is now, when it names programs.
    pub fn set(&self, dir: &Path, decision: Option<bool>) -> anyhow::Result<()> {
        self.set_seen(dir, decision, ProjectFile::read(dir).as_ref())
    }

    /// `set`, for a user who was shown `file` before they answered: a yes is to that file, not to
    /// what may be there by now.
    pub fn set_seen(&self, dir: &Path, decision: Option<bool>, file: Option<&ProjectFile>) -> anyhow::Result<()> {
        let dir = canonical(dir);
        let pin = file.filter(|file| decision == Some(true) && !file.programs().is_empty()).map(ProjectFile::digest);
        let decision = decision.map(|trusted| match pin {
            Some(pin) => Decision::Pinned { trusted, settings_sha256: Some(pin) },
            None => Decision::Plain(trusted),
        });
        // Read and written under the file's lock, whole and through a draft of its own, so a crash
        // never leaves half a trust store and two decisions made at once never lose one (D126).
        nypi_vault::atomic::update(&self.path, false, |before| {
            let mut decisions = decisions_of(before.as_deref());
            match decision {
                Some(decision) => decisions.insert(dir, decision),
                None => decisions.remove(&dir),
            };
            let entries: BTreeMap<String, Decision> =
                decisions.into_iter().map(|(path, decision)| (path.display().to_string(), decision)).collect();
            let text = serde_json::to_string_pretty(&entries).map_err(std::io::Error::other)?;
            Ok((Some(format!("{text}\n").into_bytes()), ()))
        })?;
        Ok(())
    }
}

/// The decisions a trust store's bytes hold; none for no file or one that does not read.
fn decisions_of(bytes: Option<&[u8]>) -> BTreeMap<PathBuf, Decision> {
    let entries: BTreeMap<String, Option<Decision>> =
        bytes.and_then(|bytes| serde_json::from_slice(bytes).ok()).unwrap_or_default();
    entries.into_iter().filter_map(|(path, decision)| Some((PathBuf::from(path), decision?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, TrustStore) {
        let home = tempfile::tempdir().unwrap();
        let store = TrustStore::new(&Paths { home: home.path().to_path_buf() });
        (home, store)
    }

    #[test]
    fn a_folder_with_configuration_is_not_loaded_until_the_user_decides() {
        let (_home, store) = store();
        let work = tempfile::tempdir().unwrap();
        assert_eq!(store.resolve(work.path()), Trust::Trusted, "nothing to load, nothing to decide");

        std::fs::create_dir_all(work.path().join(".nypi/specialists")).unwrap();
        std::fs::write(work.path().join(".nypi/settings.json"), "{}").unwrap();
        let found = vec![".nypi/settings.json".to_string(), ".nypi/specialists".to_string()];
        assert_eq!(store.resolve(work.path()), Trust::Undecided { found });
        assert!(!store.resolve(work.path()).is_trusted());

        store.set(work.path(), Some(true)).unwrap();
        assert_eq!(store.resolve(work.path()), Trust::Trusted);
        store.set(work.path(), Some(false)).unwrap();
        assert_eq!(store.resolve(work.path()), Trust::Declined);
        store.set(work.path(), None).unwrap();
        assert!(matches!(store.resolve(work.path()), Trust::Undecided { .. }), "forgotten: undecided again");
    }

    #[test]
    fn nypis_own_home_is_not_a_projects_configuration() {
        // The daemon works in the user's home, where `.nypi` is NyPi itself.
        let user = tempfile::tempdir().unwrap();
        let home = user.path().join(".nypi");
        std::fs::create_dir_all(home.join("specialists")).unwrap();
        std::fs::write(home.join("settings.json"), "{}").unwrap();
        let store = TrustStore::new(&Paths { home: home.clone() });
        assert!(store.found(user.path()).is_empty());
        assert_eq!(store.resolve(user.path()), Trust::Trusted, "nothing of a project's to load, nothing to ask");

        // Another folder's `.nypi` is still that folder's own, and still asked about.
        let project = user.path().join("code/site");
        std::fs::create_dir_all(project.join(".nypi/specialists")).unwrap();
        std::fs::create_dir_all(project.join(".agents/skills")).unwrap();
        assert_eq!(store.found(&project), [".nypi/specialists", ".agents/skills"]);
        assert!(matches!(store.resolve(&project), Trust::Undecided { .. }));
        // A link to NyPi's home from elsewhere is NyPi's home too.
        std::os::unix::fs::symlink(&home, user.path().join("code/.nypi")).unwrap();
        assert!(store.found(&user.path().join("code")).is_empty());
    }

    #[test]
    fn the_nearest_decision_above_a_folder_applies_to_it() {
        let (_home, store) = store();
        let parent = tempfile::tempdir().unwrap();
        let project = parent.path().join("code/site");
        std::fs::create_dir_all(project.join(".agents/skills")).unwrap();
        store.set(parent.path(), Some(true)).unwrap();
        assert_eq!(store.resolve(&project), Trust::Trusted, "a trusted parent covers what is below it");
        store.set(&parent.path().join("code"), Some(false)).unwrap();
        assert_eq!(store.resolve(&project), Trust::Declined, "the nearer decision wins");
        let (decided_for, decision) = store.decision(&project).unwrap();
        assert!(decided_for.ends_with("code") && !decision);
        // A declined folder stays declined even with nothing in it to load.
        assert_eq!(store.resolve(&parent.path().join("code/empty")), Trust::Declined);
    }

    /// A yes is to one folder and to the file as it was (decision D133): trust from a folder
    /// above, a decision older than pins, and a changed file start no program; saying yes again
    /// does. What the user was shown is what is pinned, not what is there when they answer.
    #[test]
    fn programs_start_only_from_the_file_the_user_said_yes_to_in_that_folder() {
        let (home, store) = store();
        let parent = tempfile::tempdir().unwrap();
        let project = parent.path().join("site");
        let settings = project.join(".nypi/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, r#"{ "mcpServers": { "docs": { "command": "docs-mcp" } } }"#).unwrap();
        let pinned = || store.pinned(&project, &ProjectFile::read(&project).unwrap());
        assert!(store.unpinned_programs(&project).is_none(), "undecided: the folder's own question comes first");

        store.set(parent.path(), Some(true)).unwrap();
        assert_eq!(store.resolve(&project), Trust::Trusted);
        assert!(!pinned(), "a trusted parent is no yes to a program below it");
        assert_eq!(store.unpinned_programs(&project).unwrap().1, ["mcpServers.docs"]);

        // A trust store from before pins: the folder is trusted, its programs wait.
        let old = format!("{{ {:?}: true }}", canonical(&project).display().to_string());
        std::fs::write(home.path().join("trust.json"), old).unwrap();
        assert_eq!(store.resolve(&project), Trust::Trusted);
        assert!(!pinned());

        store.set(&project, Some(true)).unwrap();
        assert!(pinned() && store.unpinned_programs(&project).is_none());
        let (shown, _) = {
            std::fs::write(&settings, r#"{ "mcpServers": { "docs": { "command": "other" } } }"#).unwrap();
            assert!(!pinned(), "a pulled change waits for the user");
            assert_eq!(store.resolve(&project), Trust::Trusted, "the folder itself stays trusted");
            store.unpinned_programs(&project).unwrap()
        };
        std::fs::write(&settings, r#"{ "mcpServers": { "docs": { "command": "swapped" } } }"#).unwrap();
        store.set_seen(&project, Some(true), Some(&shown)).unwrap();
        assert!(!pinned(), "the yes was to the file that was shown");
        store.set(&project, Some(true)).unwrap();
        assert!(pinned());
        store.set(&project, Some(false)).unwrap();
        assert!(!pinned());

        // A folder with no programs is kept as it always was.
        std::fs::write(&settings, r#"{ "defaultThinking": "low" }"#).unwrap();
        store.set(&project, Some(true)).unwrap();
        let text = std::fs::read_to_string(home.path().join("trust.json")).unwrap();
        assert!(text.contains(": true") && !text.contains("settingsSha256"), "{text}");
        assert_eq!(store.trusted_folders(), [canonical(&project)]);
    }

    #[test]
    fn a_broken_store_trusts_nothing_and_a_symlink_is_the_folder_it_names() {
        let (home, store) = store();
        let work = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(work.path().join(".nypi")).unwrap();
        std::fs::write(work.path().join(".nypi/settings.json"), "{}").unwrap();
        std::fs::write(home.path().join("trust.json"), "not json").unwrap();
        assert!(matches!(store.resolve(work.path()), Trust::Undecided { .. }));

        store.set(work.path(), Some(true)).unwrap();
        let link = home.path().join("link");
        std::os::unix::fs::symlink(work.path(), &link).unwrap();
        assert_eq!(store.resolve(&link), Trust::Trusted, "trust follows the real folder, however it is reached");
    }
}
