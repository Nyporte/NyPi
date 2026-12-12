//! How a coding agent is started (decision D109): the command its settings name, inside NyPi's
//! sandbox, without NyPi's own keys. A flag that skips its questions is passed only to a task's
//! agent whose user turned approvals off or allowed it by name, never to the Principal's
//! (decisions D137, D159).

use std::collections::HashSet;
use std::path::PathBuf;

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
    let binary = if inputs.settings.protocol == crate::config::HarnessProtocol::Codex && settings.binary == "codex" {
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

/// Probe only at launch. The board's readiness read never executes a configured program.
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
    let probe = |path| tokio::time::timeout(std::time::Duration::from_secs(3), version(path));
    let (a, b) = tokio::join!(probe(found.clone()), probe(bundled.clone()));
    match (a.ok().flatten(), b.ok().flatten()) {
        (None, None) => Err("neither Codex installation answered --version".into()),
        (a, b) if b > a => Ok(bundled),
        _ => Ok(found),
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

/// An explicit path chooses that file alone. Bare names keep the login PATH's precedence.
fn resolve_in(binary: &str, path: Option<&std::ffi::OsStr>, home: Option<&std::path::Path>) -> Option<PathBuf> {
    if binary.is_empty() {
        return None;
    }
    let given = crate::config::expand_home(binary);
    if binary.contains(std::path::MAIN_SEPARATOR) {
        return executable(&given).then_some(given);
    }
    path.into_iter()
        .flat_map(std::env::split_paths)
        .chain(nypi_vault::home::local_bin_dirs(home))
        .map(|dir| dir.join(binary))
        .find(|candidate| executable(candidate))
        .or_else(|| (binary == "codex").then(bundled_codex).flatten())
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
