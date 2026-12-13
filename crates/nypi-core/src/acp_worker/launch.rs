//! How a coding agent is started (decision D109): the command its settings name, inside NyPi's
//! sandbox, without NyPi's own keys. A flag that skips its questions is passed only to a task's
//! agent whose user turned approvals off or allowed it by name, never to the Principal's
//! (decisions D137, D159).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use crate::acp::{AcpLaunch, CodexMode};
use crate::config::AcpAgentSettings;
use crate::inspector::ApprovalMode;
use crate::ledger::TaskId;
use crate::sandbox::SandboxMode;

/// Flags that approve everything without asking: passed only to a task's agent that may skip its
/// questions (`LaunchInputs::skips_questions`), whatever else the settings say.
const NEVER_FLAGS: [&str; 5] = [
    "--dangerously-skip-permissions",
    "--dangerously-bypass-approvals-and-sandbox",
    "--yolo",
    "--auto-approve",
    "--allow-all",
];

/// The device decides startup policy from the caller's role, independently of model input.
#[derive(Clone, Copy)]
pub enum LaunchRole<'a> {
    Task(&'a TaskId),
    Principal,
    Check,
}

/// The command that starts the agent named `agent`, inside NyPi's sandbox when there is one.
pub struct LaunchInputs<'a> {
    pub agent: &'a str,
    pub settings: &'a AcpAgentSettings,
    pub sandbox: &'a crate::sandbox::Sandbox,
    pub cwd: PathBuf,
    pub role: LaunchRole<'a>,
    /// NyPi's own provider keys (`ANTHROPIC_API_KEY`, ...), never passed whatever `passEnv` says.
    pub own_keys: &'a HashSet<String>,
    /// The device's own `approval.mode` and `sandbox` mode, as its user set them.
    pub approval: ApprovalMode,
    pub sandbox_mode: SandboxMode,
}

impl LaunchInputs<'_> {
    /// Whether the agent runs without asking permission for its own calls (decision D159): a
    /// task's, when its user turned NyPi's approvals off or allowed it for this agent. The
    /// Principal's never (decision D137).
    pub fn skips_questions(&self) -> bool {
        matches!(self.role, LaunchRole::Task(_))
            && (self.approval == ApprovalMode::Off || self.settings.skip_permissions)
    }
}

pub async fn launch(inputs: LaunchInputs<'_>) -> Result<AcpLaunch, String> {
    let settings = inputs.settings;
    let binary = resolve_binary(&settings.binary)
        .ok_or_else(|| format!("the {} agent's program ({:?}) was not found", inputs.agent, settings.binary))?;
    let binary =
        if inputs.settings.protocol == crate::config::HarnessProtocol::Codex && settings.binary.trim() == "codex" {
            preferred_codex(&inputs, binary).await?
        } else {
            binary
        };
    let skips = inputs.skips_questions();
    let kept = |arg: &&String| skips || !never_flag(arg);
    let mut args: Vec<String> = settings.args.iter().filter(kept).cloned().collect();
    // An agent's own sandbox cannot apply inside NyPi's (a nested `sandbox-exec` is refused):
    // there NyPi's is the one, and the agent's flag only where NyPi has none although it was
    // asked for. A sandbox the user turned off is off for the agent too.
    if settings.sandbox
        && inputs.sandbox_mode == SandboxMode::Auto
        && !inputs.sandbox.is_active()
        && let Some(flag) = &settings.sandbox_flag
    {
        args.push(flag.clone());
    }
    if let (Some(agent), Some(flag)) = (&settings.agent, &settings.agent_flag) {
        args.push(flag.clone());
        args.push(agent.clone());
    }
    args.extend(settings.extra_args.iter().filter(kept).cloned());
    if skips
        && let Some(flag) = &settings.skip_permissions_flag
        && !args.contains(flag)
    {
        args.push(flag.clone());
    }
    if settings.protocol == crate::config::HarnessProtocol::Codex && !matches!(inputs.role, LaunchRole::Principal) {
        // A worker receives the session's Fabric tools. Inherited MCP servers and plugins would provide paths outside the session's own gate.
        args.extend(
            [
                "-c",
                "mcp_servers={}",
                "-c",
                "features.plugins=false",
                "-c",
                "features.apps=false",
                "-c",
                "features.hooks=false",
            ]
            .map(String::from),
        );
    }
    let command = inputs.sandbox.command(&binary);
    let mut launch = AcpLaunch {
        codex: (settings.protocol == crate::config::HarnessProtocol::Codex).then_some(
            if matches!(inputs.role, LaunchRole::Principal) {
                CodexMode::Principal
            } else if skips {
                CodexMode::Skip
            } else {
                CodexMode::Inspect
            },
        ),
        program: command.get_program().to_os_string(),
        args: command.get_args().map(|arg| arg.to_os_string()).collect(),
        env: Vec::new(),
        env_clear: Vec::new(),
        cwd: inputs.cwd,
    };
    launch.args.extend(args.into_iter().map(Into::into));
    for (name, value) in command.get_envs() {
        let name = name.to_string_lossy().to_string();
        match value {
            Some(value) => launch.env.push((name, value.to_string_lossy().to_string())),
            None => launch.env_clear.push(name),
        }
    }
    for name in &settings.pass_env {
        if inputs.own_keys.contains(name) {
            continue;
        }
        if let Ok(value) = std::env::var(name) {
            launch.env_clear.retain(|cleared| cleared != name);
            launch.env.push((name.clone(), value));
        }
    }
    for name in inputs.own_keys {
        launch.env_clear.push(name.clone());
    }
    // Its children are the task's: the hub refuses them its sockets as it refuses NyPi's own.
    if let LaunchRole::Task(task) = inputs.role {
        launch.env.push((crate::ledger::PARENT_TASK_ENV.to_string(), task.0.clone()));
    }
    Ok(launch)
}

fn never_flag(arg: &str) -> bool {
    NEVER_FLAGS.iter().any(|flag| arg == *flag || arg.starts_with(&format!("{flag}=")))
}

/// Probe only at launch. The board's readiness read never executes a configured program. A
/// version found once is not asked again while the file is the same (`CODEX_VERSIONS`).
async fn preferred_codex(inputs: &LaunchInputs<'_>, found: PathBuf) -> Result<PathBuf, String> {
    let Some(bundled) = bundled_codex().filter(|path| path != &found) else { return Ok(found) };
    let version = |path: PathBuf| async move {
        let mut command = inputs.sandbox.command(path);
        command
            .arg("--version")
            .current_dir(&inputs.cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        for key in inputs.own_keys {
            command.env_remove(key);
        }
        let mut child = crate::child::GroupChild::spawn(&mut command.into()).ok()?;
        let mut out = tokio::io::BufReader::new(child.pipes().1?);
        let line = nypi_node::lines::read_line(&mut out, 512).await.ok()??;
        if !child.wait().await.ok()?.success() {
            return None;
        }
        semver::Version::parse(line.strip_prefix("codex-cli ")?.trim()).ok()
    };
    let probe = |path: PathBuf| {
        CODEX_VERSIONS.of(path, |path| async move {
            tokio::time::timeout(std::time::Duration::from_secs(3), version(path)).await.ok().flatten()
        })
    };
    let (a, b) = tokio::join!(probe(found.clone()), probe(bundled.clone()));
    match (a, b) {
        (None, None) => Err("neither Codex installation answered --version".into()),
        (a, b) if b > a => Ok(bundled),
        _ => Ok(found),
    }
}

/// The Codex versions found, so each launch does not start two programs that may take seconds to
/// answer. An entry is what one file said, keyed by its path and its stamp, and never changes: a
/// file upgraded in place, or a link pointed at another, has another stamp and is asked again.
/// Only a version that was read is kept: a probe that failed or ran out of time is asked again.
static CODEX_VERSIONS: LazyLock<Versions> = LazyLock::new(Versions::default);

/// What a file is for a version read of it: when its contents last changed and their length, read
/// through any link to the file it names.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    modified: SystemTime,
    len: u64,
}

impl Stamp {
    fn of(path: &Path) -> Option<Stamp> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Stamp { modified: meta.modified().ok()?, len: meta.len() })
    }
}

/// The last version read of each program path, with the stamp it was read at: one entry a path.
#[derive(Default)]
struct Versions(Mutex<HashMap<PathBuf, (Stamp, semver::Version)>>);

impl Versions {
    /// `path`'s version: the one read before while its stamp is unchanged, else what `probe` reads.
    async fn of<F, P>(&self, path: PathBuf, probe: P) -> Option<semver::Version>
    where
        P: FnOnce(PathBuf) -> F,
        F: std::future::Future<Output = Option<semver::Version>>,
    {
        let stamp = Stamp::of(&path);
        if let Some(stamp) = &stamp
            && let Some((known, version)) = self.0.lock().unwrap().get(&path)
            && known == stamp
        {
            return Some(version.clone());
        }
        let version = probe(path.clone()).await?;
        // Kept only when the file is still the one probed: changed meanwhile, it is asked again.
        if let Some(stamp) = stamp.filter(|stamp| Stamp::of(&path).as_ref() == Some(stamp)) {
            self.0.lock().unwrap().insert(path, (stamp, version.clone()));
        }
        Some(version)
    }
}

/// Discovery reports a launchable file; a directory or ordinary data file is unavailable.
fn executable(path: &std::path::Path) -> bool {
    let Ok(meta) = path.metadata() else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn bundled_codex() -> Option<PathBuf> {
    let path = PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex");
    (cfg!(target_os = "macos") && executable(&path)).then_some(path)
}

/// The program a setting names: a path as it is, else a name found on `PATH`.
pub fn resolve_binary(binary: &str) -> Option<PathBuf> {
    resolve_in(binary, std::env::var_os("PATH").as_deref(), dirs::home_dir().as_deref())
}

/// An explicit path chooses that file alone. Bare names keep the login PATH's precedence, among
/// its absolute folders only: an empty entry (`PATH=":/usr/bin"`), `.`, or another relative one
/// names the working folder, which a bare name must never run a program from.
fn resolve_in(binary: &str, path: Option<&std::ffi::OsStr>, home: Option<&Path>) -> Option<PathBuf> {
    let binary = binary.trim();
    if binary.is_empty() {
        return None;
    }
    let given = crate::config::expand_home(binary);
    if binary.contains(std::path::MAIN_SEPARATOR) {
        return executable(&given).then_some(given);
    }
    search_dirs(path, home)
        .map(|dir| dir.join(binary))
        .find(|candidate| executable(candidate))
        .or_else(|| (binary == "codex").then(bundled_codex).flatten())
}

/// The folders a bare name is looked for in, in order: `PATH`'s, then the user's own bin folders,
/// each only when it is absolute.
fn search_dirs(path: Option<&std::ffi::OsStr>, home: Option<&Path>) -> impl Iterator<Item = PathBuf> {
    path.into_iter()
        .flat_map(std::env::split_paths)
        .chain(nypi_vault::home::local_bin_dirs(home))
        .filter(|dir| dir.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A GUI launch sees the user's install even without PATH, while an explicit path stays explicit.
    #[test]
    fn lookup_uses_local_bin_after_path() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join(".local/bin");
        std::fs::create_dir_all(&local).unwrap();
        for bin in [local.as_path(), dir.path()] {
            std::os::unix::fs::symlink(std::env::current_exe().unwrap(), bin.join("harness")).unwrap();
        }
        assert_eq!(resolve_in("harness", None, Some(dir.path())), Some(local.join("harness")));
        assert_eq!(
            resolve_in("harness", Some(dir.path().as_os_str()), Some(dir.path())),
            Some(dir.path().join("harness"))
        );
        assert_eq!(resolve_in("./absent/harness", None, Some(dir.path())), None);
    }

    /// Decision D164 keeps PATH's order; an empty or relative entry is the working folder, and a
    /// bare name never runs from it. A name is read without the space around it.
    #[test]
    fn a_bare_name_is_never_found_in_the_working_folder() {
        let dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), dir.path().join("codex")).unwrap();
        // The folder as the process's working folder reaches it, by a relative path.
        let here = std::env::current_dir().unwrap();
        let up = std::path::PathBuf::from_iter(here.components().skip(1).map(|_| ".."));
        let relative = up.join(dir.path().strip_prefix("/").unwrap());
        assert!(relative.is_relative() && executable(&relative.join("codex")));
        for entries in [
            format!(":{}:/nonexistent", relative.display()),
            format!("{}:", relative.display()),
            ".:bin::/nonexistent".to_string(),
        ] {
            let path = std::ffi::OsString::from(&entries);
            let found = resolve_in("harness-absent", Some(&path), Some(home.path()));
            assert_eq!(found, None, "{entries}");
            let found = resolve_in("codex", Some(&path), Some(home.path()));
            assert!(found.as_deref().is_none_or(Path::is_absolute), "{entries}: {found:?}");
            assert_ne!(found.as_deref(), Some(relative.join("codex").as_path()), "{entries}");
            assert!(search_dirs(Some(&path), Some(home.path())).all(|dir| dir.is_absolute()), "{entries}");
        }
        let dirs: Vec<PathBuf> = search_dirs(Some(":/nonexistent:.:bin".as_ref()), None).collect();
        let local: Vec<PathBuf> = nypi_vault::home::local_bin_dirs(None).collect();
        assert_eq!(dirs, [vec![PathBuf::from("/nonexistent")], local].concat());

        let absolute = std::ffi::OsString::from(format!(":{}", dir.path().display()));
        let codex = Some(dir.path().join("codex"));
        assert_eq!(resolve_in("  codex \n", Some(&absolute), Some(home.path())), codex);
        assert_eq!(resolve_in("codex", Some(&absolute), Some(home.path())), codex);
        assert_eq!(resolve_in("   ", Some(&absolute), Some(home.path())), None);
    }

    /// A version read once is not asked again while the file is unchanged; a changed length, a
    /// changed time, or a link pointed elsewhere asks again; a failed probe is never kept.
    #[tokio::test]
    async fn a_codex_version_is_probed_once_per_file_as_it_is() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("codex");
        std::fs::write(&file, "v1").unwrap();
        let versions = Versions::default();
        let probes = AtomicUsize::new(0);
        let read = |answer: Option<&'static str>| {
            let probes = &probes;
            move |_: PathBuf| async move {
                probes.fetch_add(1, Ordering::SeqCst);
                answer.map(|version| semver::Version::parse(version).unwrap())
            }
        };
        let v1 = semver::Version::parse("1.0.0").unwrap();
        assert_eq!(versions.of(file.clone(), read(Some("1.0.0"))).await, Some(v1.clone()));
        assert_eq!(versions.of(file.clone(), read(Some("9.9.9"))).await, Some(v1.clone()), "kept");
        assert_eq!(probes.load(Ordering::SeqCst), 1, "no second program started");

        // Upgraded in place: another length.
        std::fs::write(&file, "v2-longer").unwrap();
        assert_eq!(versions.of(file.clone(), read(Some("2.0.0"))).await.unwrap().major, 2);
        // The same length, another time.
        std::fs::write(&file, "v3-longer").unwrap();
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(later).unwrap();
        assert_eq!(versions.of(file.clone(), read(Some("3.0.0"))).await.unwrap().major, 3);
        assert_eq!(probes.load(Ordering::SeqCst), 3);

        // A failure is not kept and does not take the place of what was read.
        let other = dir.path().join("other");
        std::fs::write(&other, "x").unwrap();
        assert_eq!(versions.of(other.clone(), read(None)).await, None);
        assert_eq!(versions.of(other.clone(), read(Some("4.0.0"))).await.unwrap().major, 4);
        assert_eq!(probes.load(Ordering::SeqCst), 5);
        assert_eq!(versions.of(file.clone(), read(None)).await.unwrap().major, 3, "still the file's");

        // Through a link: the file it names is what is stamped.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert_eq!(versions.of(link.clone(), read(Some("4.0.0"))).await.unwrap().major, 4);
        std::fs::write(&other, "upgraded").unwrap();
        assert_eq!(versions.of(link.clone(), read(Some("5.0.0"))).await.unwrap().major, 5);
        assert_eq!(probes.load(Ordering::SeqCst), 7);
        // A file that cannot be stamped is probed each time.
        let gone = dir.path().join("gone");
        assert!(versions.of(gone.clone(), read(Some("1.0.0"))).await.is_some());
        assert!(versions.of(gone, read(Some("1.0.0"))).await.is_some());
        assert_eq!(probes.load(Ordering::SeqCst), 9);
    }

    #[test]
    fn flags_that_skip_every_question_are_never_passed() {
        assert!(never_flag("--dangerously-skip-permissions"));
        assert!(never_flag("--yolo"));
        assert!(never_flag("--dangerously-skip-permissions=true"));
        assert!(!never_flag("--sandbox"));
    }

    const SKIP: &str = "--dangerously-skip-permissions";

    /// The flags agy is started with: a program that exists stands in for it, NyPi's sandbox
    /// absent as on a system with none.
    async fn flags(
        task: bool,
        approval: ApprovalMode,
        sandbox_mode: SandboxMode,
        edit: impl Fn(&mut AcpAgentSettings),
    ) -> Vec<String> {
        let mut settings = AcpAgentSettings::agy();
        settings.binary = std::env::current_exe().unwrap().display().to_string();
        settings.extra_args = vec!["--yolo".into(), "--verbose".into()];
        edit(&mut settings);
        let id = TaskId("t-1".into());
        let launch = launch(LaunchInputs {
            agent: "agy",
            settings: &settings,
            sandbox: &crate::sandbox::Sandbox::default(),
            cwd: std::env::temp_dir(),
            role: if task { LaunchRole::Task(&id) } else { LaunchRole::Principal },
            own_keys: &HashSet::new(),
            approval,
            sandbox_mode,
        })
        .await
        .unwrap();
        launch.args.iter().map(|arg| arg.to_string_lossy().to_string()).collect()
    }

    /// Decision D159: a task's agent skips its questions when the user turned approvals off or
    /// allowed it for the agent, its extra flags then kept; the Principal's never does, whatever
    /// the settings say (decision D137); and a task under approvals keeps them.
    #[tokio::test]
    async fn a_tasks_agent_skips_its_questions_only_when_the_user_allowed_it_and_the_principals_never() {
        let auto = SandboxMode::Auto;
        let off = flags(true, ApprovalMode::Off, auto, |_| {}).await;
        assert!(off.contains(&SKIP.to_string()) && off.contains(&"--yolo".to_string()), "{off:?}");
        assert_eq!(off.iter().filter(|arg| *arg == SKIP).count(), 1);

        let allowed = flags(true, ApprovalMode::Risky, auto, |s| s.skip_permissions = true).await;
        assert!(allowed.contains(&SKIP.to_string()), "{allowed:?}");

        let given = flags(true, ApprovalMode::Off, auto, |s| s.extra_args.push(SKIP.into())).await;
        assert_eq!(given.iter().filter(|arg| *arg == SKIP).count(), 1, "not passed twice: {given:?}");

        let principal = flags(false, ApprovalMode::Off, auto, |s| {
            s.skip_permissions = true;
            s.extra_args.push(SKIP.into());
            s.args.push("--allow-all".into());
        })
        .await;
        assert!(principal.iter().all(|arg| !never_flag(arg)), "the Principal's agent asks: {principal:?}");
        assert!(principal.contains(&"--verbose".to_string()));

        let risky = flags(true, ApprovalMode::Risky, auto, |_| {}).await;
        assert!(risky.iter().all(|arg| !never_flag(arg)), "{risky:?}");
        assert!(flags(true, ApprovalMode::All, auto, |_| {}).await.iter().all(|arg| !never_flag(arg)));
        let unnamed = flags(true, ApprovalMode::Off, auto, |s| s.skip_permissions_flag = None).await;
        assert!(!unnamed.contains(&SKIP.to_string()) && unnamed.contains(&"--yolo".to_string()), "{unnamed:?}");
    }

    /// Decision D159: the agent's own sandbox flag stands in for NyPi's only where it was asked
    /// for and the system has none; a sandbox the user turned off is off for the agent too.
    #[tokio::test]
    async fn the_agents_sandbox_flag_is_passed_only_where_a_sandbox_was_asked_for() {
        let with = |mode| flags(true, ApprovalMode::Risky, mode, |_| {});
        assert!(with(SandboxMode::Auto).await.contains(&"--sandbox".to_string()));
        assert!(!with(SandboxMode::Off).await.contains(&"--sandbox".to_string()));
        let unsandboxed = flags(true, ApprovalMode::Risky, SandboxMode::Auto, |s| s.sandbox = false).await;
        assert!(!unsandboxed.contains(&"--sandbox".to_string()));
    }
}
