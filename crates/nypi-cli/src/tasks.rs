//! `nypi tasks`: the task ledger for people. Lists open (or all) tasks, shows one in full, and
//! checks that a task can be resumed before `nypi tasks resume` opens its session.

use anyhow::bail;
use nypi_core::config::Paths;
use nypi_core::ledger::{Ledger, RESTART_LIMIT, TaskId, TaskRecord};
use nypi_core::task_pool::{Stop, TaskPool};

pub fn list(paths: &Paths, all: bool) -> anyhow::Result<i32> {
    let ledger = Ledger::new(paths.ledger());
    let mut tasks: Vec<TaskRecord> = ledger.load().into_values().collect();
    tasks.sort_by(|a, b| a.created.cmp(&b.created));
    let shown: Vec<&TaskRecord> = tasks.iter().filter(|t| all || !t.state.is_terminal()).collect();
    if shown.is_empty() {
        let scope = if all { "" } else { " open" };
        nypi_hub::outln!("No{scope} tasks in {}.", ledger.path().display());
        if !all && !tasks.is_empty() {
            nypi_hub::outln!("{} finished task(s); nypi tasks --all lists them.", tasks.len());
        }
        return Ok(0);
    }
    for task in shown.iter().rev().take(50).rev() {
        nypi_hub::outln!("{}", line(task));
    }
    if shown.iter().any(|t| t.is_interrupted()) {
        nypi_hub::outln!(
            "\nInterrupted tasks resume when their session is opened again, or with: nypi tasks resume <id>"
        );
    }
    Ok(0)
}

fn line(task: &TaskRecord) -> String {
    let state = if task.is_interrupted() { "interrupted".to_string() } else { task.state.label().to_string() };
    let goal: String = task.goal.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(90).collect();
    format!("{}  {:<11}  {}  {:<8}  {goal}", task.id, state, local(&task.heartbeat_at), task.origin)
}

fn local(at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(at)
        .map(|t| t.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|_| "?".into())
}

pub fn show(paths: &Paths, id: &str) -> anyhow::Result<i32> {
    let Some(task) = Ledger::new(paths.ledger()).get(&TaskId(id.to_string())) else {
        nypi_hub::errln!("No task {id} in the ledger.");
        return Ok(1);
    };
    let state =
        if task.is_interrupted() { format!("{} (interrupted)", task.state.label()) } else { task.state.label().into() };
    nypi_hub::outln!("Task {}  {state}", task.id);
    nypi_hub::outln!("Goal: {}", task.goal);
    nypi_hub::outln!("Owner: {} · origin {} · attempts {}/{RESTART_LIMIT}", task.owner, task.origin, task.attempt());
    nypi_hub::outln!("Created {} · last heartbeat {}", local(&task.created), local(&task.heartbeat_at));
    if let Some(parent) = &task.parent {
        nypi_hub::outln!("Part of task {parent}");
    }
    if let Some(goal) = &task.goal_id {
        nypi_hub::outln!("Serves goal {goal} (nypi goals)");
    }
    if let Some(activation) = &task.spawned_by_activation {
        nypi_hub::outln!("Started by the Principal's activation {activation}");
    }
    if let Some(workspace) = &task.workspace {
        nypi_hub::outln!("Workspace: {workspace}/ in the vault");
    }
    nypi_hub::outln!("Directory: {}", task.cwd.display());
    match &task.session_path {
        Some(path) => nypi_hub::outln!("Session: {}", path.display()),
        None => nypi_hub::outln!("Session: not saved (cannot be resumed)"),
    }
    if let Some(pulse) = &task.pulse {
        nypi_hub::outln!("Trace: nypi trace {pulse}");
    }
    if !task.note.is_empty() {
        nypi_hub::outln!("Status: {}", task.note);
    }
    if !task.wake.is_empty() {
        nypi_hub::outln!("Waiting on schedule {} to continue (nypi schedule lists them)", task.wake.join(", "));
    }
    for tool in &task.open_tools {
        nypi_hub::outln!("Cut off while running: {} {}", tool.tool, tool.summary);
    }
    Ok(0)
}

/// `nypi tasks cancel` (decision D221). The cancel is recorded first, and only while the task
/// has not settled, so a run that ends after it never writes Done over it. Run inside the hub
/// (carried there while one runs, decision D153), `live` is the hub's task pool, and the run of
/// the task is stopped through it: a worker's, a coding agent's and its process alike. With no
/// hub running, or for a task no run of the hub holds, the ledger's cancel is all there is.
pub fn cancel(paths: &Paths, id: &str, live: Option<&TaskPool>) -> anyhow::Result<i32> {
    let ledger = Ledger::new(paths.ledger());
    let id = TaskId(id.to_string());
    let Some(task) = ledger.get(&id) else {
        nypi_hub::errln!("No task {id} in the ledger.");
        return Ok(1);
    };
    if !ledger.cancel(&id)? {
        // Settled already, or as this was asked.
        let state = ledger.get(&id).map_or(task.state, |now| now.state);
        nypi_hub::outln!("Task {id} is already {}.", state.label());
        return Ok(0);
    }
    match live.map(|pool| pool.stop(&id)) {
        Some(Stop::Stopping) => nypi_hub::outln!("Cancelled task {id}. The hub is stopping its run."),
        Some(Stop::LetGo) => {
            nypi_hub::outln!("Cancelled task {id}. Its last round had ended; the Principal will not send it back.")
        }
        Some(Stop::NotHere) | None => {
            nypi_hub::outln!("Cancelled task {id}.");
            if !task.is_interrupted() && nypi_core::ledger::process_alive(task.pid) && task.pid != std::process::id() {
                nypi_hub::outln!(
                    "Its process (pid {}) is still running; stop the run there (Ctrl-C or /abort).",
                    task.pid
                );
            }
        }
    }
    Ok(0)
}

/// The task, if `nypi tasks resume` can continue it.
pub fn resumable(paths: &Paths, id: &str) -> anyhow::Result<TaskRecord> {
    let Some(task) = Ledger::new(paths.ledger()).get(&TaskId(id.to_string())) else {
        bail!("No task {id} in the ledger")
    };
    if !task.is_interrupted() {
        bail!("Task {id} is {} and was not interrupted; nothing to resume", task.state.label());
    }
    match &task.session_path {
        Some(path) if path.exists() => Ok(task),
        Some(path) => bail!("Task {id}'s session file {} no longer exists", path.display()),
        None => bail!("Task {id} ran without a saved session, so it cannot be resumed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_core::ledger::{LedgerEvent, TaskState, now};

    /// A task the ledger holds, of a process that is gone, in `state`.
    fn recorded(paths: &Paths, id: &str, state: TaskState) -> TaskId {
        let task = TaskId(id.into());
        let created = LedgerEvent::Created {
            task: task.clone(),
            at: now(),
            goal: "count the files".into(),
            prompt: "count the files".into(),
            owner: "worker".into(),
            origin: "hub".into(),
            parent: None,
            session_id: "s".into(),
            session_path: None,
            cwd: paths.home.clone(),
            remote: None,
            pid: i32::MAX as u32 - 7,
            pulse: None,
        };
        let settled = LedgerEvent::State { task: task.clone(), at: now(), state, note: String::new() };
        Ledger::new(paths.ledger()).append_all(&[created, settled]).unwrap();
        task
    }

    /// Decision D221: with no hub running, a cancel is the ledger's alone, recorded only while the
    /// task has not settled; a task that settled stays as it settled, and an unknown one is an
    /// error.
    #[tokio::test]
    async fn without_a_hub_a_cancel_is_the_ledgers_and_never_closes_settled_work() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let ledger = Ledger::new(paths.ledger());
        let waiting = recorded(&paths, "t-waiting", TaskState::Waiting);
        let done = recorded(&paths, "t-done", TaskState::Done);
        let cancel = |id: &str| {
            let (paths, id) = (paths.clone(), id.to_string());
            nypi_hub::output::capture(async move { cancel(&paths, &id, None) })
        };

        let (code, said) = cancel("t-waiting").await;
        assert_eq!((code.unwrap(), said.as_str()), (0, "Cancelled task t-waiting.\n"));
        assert_eq!(ledger.get(&waiting).unwrap().state, TaskState::Cancelled);
        let (code, said) = cancel("t-done").await;
        assert_eq!((code.unwrap(), said.as_str()), (0, "Task t-done is already done.\n"));
        assert_eq!(ledger.get(&done).unwrap().state, TaskState::Done);
        let (code, said) = cancel("t-none").await;
        assert_eq!((code.unwrap(), said.as_str()), (1, "No task t-none in the ledger.\n"));
    }
}
