//! How a coding agent is started (decision D109): the command its settings name, inside NyPi's
//! sandbox, without NyPi's own keys. A flag that skips its questions is passed only to a task's
//! agent whose user turned approvals off or allowed it by name, never to the Principal's
//! (decisions D137, D159).

use std::collections::HashSet;
use std::path::PathBuf;

use crate::acp::AcpLaunch;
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

/// The command that starts the agent named `agent`, inside NyPi's sandbox when there is one.
pub struct LaunchInputs<'a> {
    pub agent: &'a str,
    pub settings: &'a AcpAgentSettings,
    pub sandbox: &'a crate::sandbox::Sandbox,
    pub cwd: PathBuf,
    /// The task it runs; None for the Principal's agent and `nypi acp check`, which never skip
    /// a question.
    pub task: Option<&'a TaskId>,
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
        self.task.is_some() && (self.approval == ApprovalMode::Off || self.settings.skip_permissions)
    }
}

pub fn launch(inputs: LaunchInputs<'_>) -> Result<AcpLaunch, String> {
    let settings = inputs.settings;
    let binary = resolve_binary(&settings.binary)
        .ok_or_else(|| format!("the {} agent's program ({:?}) was not found", inputs.agent, settings.binary))?;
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
    let command = inputs.sandbox.command(&binary);
    let mut launch = AcpLaunch {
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
    if let Some(task) = inputs.task {
        launch.env.push((crate::ledger::PARENT_TASK_ENV.to_string(), task.0.clone()));
    }
    Ok(launch)
}

fn never_flag(arg: &str) -> bool {
    NEVER_FLAGS.iter().any(|flag| arg == *flag || arg.starts_with(&format!("{flag}=")))
}

/// The program a setting names: a path as it is, else a name found on `PATH`.
pub fn resolve_binary(binary: &str) -> Option<PathBuf> {
    let binary = binary.trim();
    if binary.is_empty() {
        return None;
    }
    let given = crate::config::expand_home(binary);
    if given.components().count() > 1 {
        return given.is_file().then_some(given);
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join(binary))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn flags(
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
            task: task.then_some(&id),
            own_keys: &HashSet::new(),
            approval,
            sandbox_mode,
        })
        .unwrap();
        launch.args.iter().map(|arg| arg.to_string_lossy().to_string()).collect()
    }

    /// Decision D159: a task's agent skips its questions when the user turned approvals off or
    /// allowed it for the agent, its extra flags then kept; the Principal's never does, whatever
    /// the settings say (decision D137); and a task under approvals keeps them.
    #[test]
    fn a_tasks_agent_skips_its_questions_only_when_the_user_allowed_it_and_the_principals_never() {
        let auto = SandboxMode::Auto;
        let off = flags(true, ApprovalMode::Off, auto, |_| {});
        assert!(off.contains(&SKIP.to_string()) && off.contains(&"--yolo".to_string()), "{off:?}");
        assert_eq!(off.iter().filter(|arg| *arg == SKIP).count(), 1);

        let allowed = flags(true, ApprovalMode::Risky, auto, |s| s.skip_permissions = true);
        assert!(allowed.contains(&SKIP.to_string()), "{allowed:?}");

        let given = flags(true, ApprovalMode::Off, auto, |s| s.extra_args.push(SKIP.into()));
        assert_eq!(given.iter().filter(|arg| *arg == SKIP).count(), 1, "not passed twice: {given:?}");

        let principal = flags(false, ApprovalMode::Off, auto, |s| {
            s.skip_permissions = true;
            s.extra_args.push(SKIP.into());
            s.args.push("--allow-all".into());
        });
        assert!(principal.iter().all(|arg| !never_flag(arg)), "the Principal's agent asks: {principal:?}");
        assert!(principal.contains(&"--verbose".to_string()));

        let risky = flags(true, ApprovalMode::Risky, auto, |_| {});
        assert!(risky.iter().all(|arg| !never_flag(arg)), "{risky:?}");
        assert!(flags(true, ApprovalMode::All, auto, |_| {}).iter().all(|arg| !never_flag(arg)));
        let unnamed = flags(true, ApprovalMode::Off, auto, |s| s.skip_permissions_flag = None);
        assert!(!unnamed.contains(&SKIP.to_string()) && unnamed.contains(&"--yolo".to_string()), "{unnamed:?}");
    }

    /// Decision D159: the agent's own sandbox flag stands in for NyPi's only where it was asked
    /// for and the system has none; a sandbox the user turned off is off for the agent too.
    #[test]
    fn the_agents_sandbox_flag_is_passed_only_where_a_sandbox_was_asked_for() {
        let with = |mode| flags(true, ApprovalMode::Risky, mode, |_| {});
        assert!(with(SandboxMode::Auto).contains(&"--sandbox".to_string()));
        assert!(!with(SandboxMode::Off).contains(&"--sandbox".to_string()));
        let unsandboxed = flags(true, ApprovalMode::Risky, SandboxMode::Auto, |s| s.sandbox = false);
        assert!(!unsandboxed.contains(&"--sandbox".to_string()));
    }
}
