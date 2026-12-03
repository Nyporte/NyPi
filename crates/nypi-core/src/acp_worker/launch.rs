//! How a coding agent is started (decision D109): the command its settings name, inside NyPi's
//! sandbox, without NyPi's own keys and without any flag that skips its questions.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::acp::AcpLaunch;
use crate::config::AcpAgentSettings;
use crate::ledger::TaskId;

/// Flags that approve everything without asking: never passed, whatever the settings say.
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
    pub task: Option<&'a TaskId>,
    /// NyPi's own provider keys (`ANTHROPIC_API_KEY`, ...), never passed whatever `passEnv` says.
    pub own_keys: &'a HashSet<String>,
}

pub fn launch(inputs: LaunchInputs<'_>) -> Result<AcpLaunch, String> {
    let settings = inputs.settings;
    let binary = resolve_binary(&settings.binary)
        .ok_or_else(|| format!("the {} agent's program ({:?}) was not found", inputs.agent, settings.binary))?;
    let mut args: Vec<String> = settings.args.clone();
    // An agent's own sandbox cannot apply inside NyPi's (a nested `sandbox-exec` is refused):
    // there NyPi's is the one, and the agent's flag only where NyPi has none.
    if settings.sandbox
        && !inputs.sandbox.is_active()
        && let Some(flag) = &settings.sandbox_flag
    {
        args.push(flag.clone());
    }
    if let (Some(agent), Some(flag)) = (&settings.agent, &settings.agent_flag) {
        args.push(flag.clone());
        args.push(agent.clone());
    }
    args.extend(settings.extra_args.iter().filter(|arg| !never_flag(arg)).cloned());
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
}
