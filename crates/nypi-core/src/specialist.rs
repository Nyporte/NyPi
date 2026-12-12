//! Specialists (docs/architecture.md §4.5, principle B2): long-lived expert agents Lucia hands
//! work to. A profile lives in `~/.nypi/specialists/<name>/` (or a project's
//! `.nypi/specialists/<name>/`): `profile.json`, `instructions.md`, and `experience.md`, a log
//! each run appends to and the next run reads. A specialist is a NyPi runtime under its name,
//! model, and tools; its name gives it its own self-prompt layer, which it edits with
//! `self_prompt` as it learns. It works when a worker delegates to it (`delegate`) or when the
//! Principal starts a task on it (`TaskBrief::specialist`), and every run is a ledger task owned
//! by the specialist.
//!
//! Another agent CLI (Codex, Claude Code) is no longer a specialist kind (decision D129): a
//! coding agent works as a task's runner over ACP (`tasks.acpAgents`, decisions D109 to D111),
//! inside the sandbox and the Inspector's gate, and a program as a command tool
//! (`commandTools`). A profile still saying `"kind": "external"` is refused with that advice.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, anyhow, bail};
use nypi_vault::secrets::LiveScrubber;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::Paths;
use crate::ledger::TaskId;
use crate::runtime::{RuntimeOptions, SessionMode};
use crate::status::RunStatus;

/// Experience entries put in front of a specialist; older ones stay in the file.
const EXPERIENCE_ENTRIES: usize = 40;

/// What a specialist is. Only `native` runs; `external` is read so an older profile is refused
/// with a way forward instead of a parse error (decision D129).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpecialistKind {
    #[default]
    Native,
    External,
}

/// Why a profile of the retired external kind is not run, and what to set up instead.
pub const EXTERNAL_RETIRED: &str = "external specialists (agent CLIs run as subprocesses) were retired in decision \
D129: set a coding agent up under tasks.acpAgents in settings.json (check it with nypi acp check <agent>) and \
start tasks on it with runner, or expose a program as a tool under commandTools";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Profile {
    pub kind: SpecialistKind,
    pub description: String,
    pub domain: String,
    /// `provider/id`; the runtime's own model without one.
    pub model: Option<String>,
    pub thinking: Option<String>,
    /// Tool names (default: the usual set).
    pub tools: Option<Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct Specialist {
    pub name: String,
    pub dir: PathBuf,
    pub profile: Profile,
    pub instructions: String,
}

impl Specialist {
    pub fn experience_path(&self) -> PathBuf {
        self.dir.join("experience.md")
    }

    /// The newest experience entries, for the prompt.
    pub fn experience(&self) -> String {
        let text = std::fs::read_to_string(self.experience_path()).unwrap_or_default();
        let entries: Vec<&str> = text.lines().filter(|l| l.starts_with("- ")).collect();
        entries[entries.len().saturating_sub(EXPERIENCE_ENTRIES)..].join("\n")
    }

    /// Instructions plus experience: what the specialist is told about itself.
    pub fn briefing(&self) -> String {
        let mut text = format!("## Specialist: {}\n", self.name);
        if !self.profile.domain.is_empty() {
            text.push_str(&format!("Domain: {}\n", self.profile.domain));
        }
        if !self.instructions.trim().is_empty() {
            text.push_str(&format!("\n{}\n", self.instructions.trim()));
        }
        let experience = self.experience();
        if !experience.is_empty() {
            text.push_str(&format!("\n## Experience from earlier tasks (newest last)\n{experience}\n"));
        }
        text
    }

    /// Runtime options for a run in `cwd`, as a child of `parent` when delegated. Every
    /// specialist there is, is native: a profile of the retired kind never loads (`load`).
    pub fn native_options(&self, cwd: &Path, parent: Option<TaskId>) -> RuntimeOptions {
        RuntimeOptions {
            cwd: cwd.to_path_buf(),
            model: self.profile.model.clone(),
            thinking: self.profile.thinking.as_deref().and_then(nypi_ai::ThinkingLevel::parse),
            tools: self.profile.tools.clone(),
            session: SessionMode::New,
            agent_name: Some(self.name.clone()),
            append_prompt: Some(self.briefing()),
            parent_task: parent,
            // Delegation is one level deep.
            no_delegation: true,
            ..Default::default()
        }
    }

    /// Append one line about a finished run; the next run reads it. Scrubbed before it is cut,
    /// and written whole under the file's lock, so two runs that end together both leave theirs
    /// (decision D133).
    pub fn record_experience(
        &self,
        task: &TaskId,
        round: u32,
        status: &RunStatus,
        scrubber: &LiveScrubber,
    ) -> std::io::Result<()> {
        if status.kind != crate::status::StatusKind::Done {
            return Ok(());
        }
        let date = chrono::Local::now().format("%Y-%m-%d");
        let text = scrubber.scrub(&status.text);
        let summary: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(240).collect();
        let derived = if status.synthesized { " (status derived by NyPi)" } else { "" };
        let key = format!("[task {task} round {round}]");
        let line = format!("- {date} {}: {summary}{derived} {key}\n", status.kind.label());
        nypi_vault::atomic::update(&self.experience_path(), true, |before| {
            let mut log = before.unwrap_or_else(|| format!("# Experience of {}\n\n", self.name).into_bytes());
            // Replaying an accepted review is idempotent under the same whole-file lock.
            if String::from_utf8_lossy(&log).lines().any(|line| line.ends_with(&key)) {
                return Ok((None, ()));
            }
            if !log.ends_with(b"\n") {
                log.push(b'\n');
            }
            log.extend(line.as_bytes());
            Ok((Some(log), ()))
        })
    }
}

/// Global specialists, then the project's (a project one replaces a global one of the same
/// name). A project's profiles name programs to run, so they count only in a folder the user
/// trusts (decision D61).
pub fn specialist_dirs(paths: &Paths, cwd: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![paths.home.join("specialists")];
    if crate::trust::TrustStore::new(paths).resolve(cwd).is_trusted() {
        dirs.push(cwd.join(".nypi").join("specialists"));
    }
    dirs
}

/// Every specialist, plus one message per profile that could not be read.
pub fn load_all(paths: &Paths, cwd: &Path) -> (Vec<Specialist>, Vec<String>) {
    let mut found: BTreeMap<String, Specialist> = BTreeMap::new();
    let mut errors = Vec::new();
    for root in specialist_dirs(paths, cwd) {
        let Ok(entries) = std::fs::read_dir(&root) else { continue };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.join("profile.json").is_file() {
                continue;
            }
            match load(&dir) {
                Ok(specialist) => {
                    found.insert(specialist.name.clone(), specialist);
                }
                Err(error) => errors.push(format!("{}: {error:#}", dir.display())),
            }
        }
    }
    (found.into_values().collect(), errors)
}

pub fn find(paths: &Paths, cwd: &Path, name: &str) -> anyhow::Result<Specialist> {
    let (all, errors) = load_all(paths, cwd);
    // A profile of that name that does not load says why (an external one, decision D129).
    if !all.iter().any(|s| s.name == name)
        && let Some(dir) = specialist_dirs(paths, cwd)
            .into_iter()
            .rev()
            .map(|root| root.join(name))
            .find(|dir| dir.join("profile.json").is_file())
    {
        load(&dir)?;
    }
    all.into_iter().find(|s| s.name == name).ok_or_else(|| {
        let hint =
            if errors.is_empty() { String::new() } else { format!(" ({} profile(s) failed to load)", errors.len()) };
        anyhow!(
            "No specialist named {name}{hint}. nypi specialists lists them; nypi specialists new {name} creates one."
        )
    })
}

/// The specialist defined in `dir` (its `profile.json` and `instructions.md`).
pub(crate) fn load_one(dir: &Path) -> anyhow::Result<Specialist> {
    load(dir)
}

fn load(dir: &Path) -> anyhow::Result<Specialist> {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
    valid_name(&name)?;
    let text = std::fs::read_to_string(dir.join("profile.json"))?;
    let profile: Profile = serde_json::from_str(&text).context("profile.json is not a valid profile")?;
    if profile.kind == SpecialistKind::External {
        bail!("{name} is not loaded: {EXTERNAL_RETIRED}");
    }
    let instructions = std::fs::read_to_string(dir.join("instructions.md")).unwrap_or_default();
    Ok(Specialist { name, dir: dir.to_path_buf(), profile, instructions })
}

fn valid_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty() || name.len() > 40 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("specialist names use letters, digits, `-`, and `_`, up to 40 characters");
    }
    Ok(())
}

/// Create `~/.nypi/specialists/<name>/` with a native profile to edit. Refuses to overwrite.
pub fn create(paths: &Paths, name: &str) -> anyhow::Result<PathBuf> {
    valid_name(name)?;
    let dir = paths.home.join("specialists").join(name);
    if dir.exists() {
        bail!("{} already exists", dir.display());
    }
    std::fs::create_dir_all(&dir)?;
    let profile = json!({
        "kind": "native",
        "description": "Describe what this specialist is the expert for, in one sentence.",
        "domain": "",
        "thinking": "high",
        "tools": ["read", "bash", "edit", "write", "grep", "find", "ls"]
    });
    let instructions = "Describe how a master of this field works: the method, the standards, the checks before \
                        calling something done.\n";
    std::fs::write(dir.join("profile.json"), serde_json::to_string_pretty(&profile)? + "\n")?;
    std::fs::write(dir.join("instructions.md"), instructions)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A native profile is made, loaded, and keeps its experience; an older external profile is
    /// refused with where to go instead (decision D129).
    #[test]
    fn native_profiles_load_and_external_ones_are_refused_with_a_way_forward() {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let dir = create(&paths, "analyst").unwrap();
        let analyst = find(&paths, work.path(), "analyst").unwrap();
        let options = analyst.native_options(work.path(), None);
        assert_eq!((options.agent_name.as_deref(), options.no_delegation), (Some("analyst"), true));
        let status =
            RunStatus { kind: crate::status::StatusKind::Done, text: "checked the numbers".into(), synthesized: false };
        let scrubber = LiveScrubber::fixed(nypi_vault::secrets::SecretScrubber::new([(
            nypi_vault::secrets::Handle::parse("cred://x/y").unwrap(),
            nypi_vault::secrets::Secret::new("topsecret-value"),
        )]));
        analyst.record_experience(&TaskId("t-1".into()), 0, &status, &scrubber).unwrap();
        assert!(analyst.briefing().contains("checked the numbers [task t-1 round 0]"));
        // Runs that end together each leave their line, with no secret in it (decision D133).
        std::thread::scope(|scope| {
            for n in 0..8 {
                let (analyst, scrubber, mut status) = (&analyst, &scrubber, status.clone());
                status.text = format!("used topsecret-value {n}");
                scope.spawn(move || {
                    analyst.record_experience(&TaskId(format!("t-a{n}")), 0, &status, scrubber).unwrap()
                });
            }
        });
        let log = std::fs::read_to_string(analyst.experience_path()).unwrap();
        assert_eq!(log.matches("used [REDACTED:cred://x/y]").count(), 8, "{log}");
        assert!(!log.contains("topsecret-value") && log.matches("# Experience of").count() == 1, "{log}");
        assert!(create(&paths, "analyst").is_err(), "never overwrites");
        assert!(create(&paths, "bad name").is_err());

        std::fs::write(
            dir.join("profile.json"),
            r#"{"kind":"external","command":["codex","exec","--json","-"],"format":"codex-json"}"#,
        )
        .unwrap();
        let (all, errors) = load_all(&paths, work.path());
        assert!(all.is_empty());
        assert!(errors[0].contains("tasks.acpAgents") && errors[0].contains("commandTools"), "{errors:?}");
        let refused = format!("{:#}", find(&paths, work.path(), "analyst").unwrap_err());
        assert!(refused.contains("tasks.acpAgents"), "{refused}");
    }
}
