//! The run under way as a guard (decision D134): what `begin_run` took up is put back when the
//! guard goes, however that is. A run that comes to its end settles its task first; one that is
//! dropped half way (its caller gave up on it) or that panicked leaves the runtime as it was
//! before, no longer says it works, and has its task closed in the ledger.

use super::*;

/// The runtime, while it runs. `run.settle` ends the run's task as it came out.
pub(super) struct ActiveRun<'a> {
    runtime: &'a mut Runtime,
    cancel: CancellationToken,
    /// The run's task, until it is settled.
    task: Option<TaskId>,
}

impl<'a> ActiveRun<'a> {
    /// Take up `request` on `runtime`, and begin its scope.
    pub(super) fn begin(runtime: &'a mut Runtime, request: RunRequest, asked: &str) -> (ActiveRun<'a>, RunScope) {
        let scope = runtime.begin_run(request, asked);
        (ActiveRun { runtime, cancel: scope.cancel.clone(), task: None }, scope)
    }

    /// The task the run is of, as the ledger has it from now on, and as the run's records name
    /// it (decision D135). Only an accepted task reaches this point.
    pub(super) fn of_task(&mut self, task: TaskId) {
        let request = self.runtime.run.lock().unwrap().request.clone();
        let work = |task: &TaskId| crate::inspector::Work {
            task: task.clone(),
            round: request.round,
            trace_id: request.trace_id.clone(),
        };
        self.runtime.inspector.set_work(Some(work(&task)));
        self.task = Some(task);
    }

    /// The run came to its end: its task is recorded as it came out.
    pub(super) fn settle(
        &mut self,
        outcome: anyhow::Result<RunOutcome>,
        sink: &RuntimeSink,
    ) -> anyhow::Result<RunOutcome> {
        let task = self.task.take();
        let stopped = self.cancel.is_cancelled();
        self.runtime.end_task(task, outcome, stopped, sink)
    }
}

impl std::ops::Deref for ActiveRun<'_> {
    type Target = Runtime;

    fn deref(&self) -> &Runtime {
        self.runtime
    }
}

impl std::ops::DerefMut for ActiveRun<'_> {
    fn deref_mut(&mut self) -> &mut Runtime {
        self.runtime
    }
}

impl Drop for ActiveRun<'_> {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            // Nothing the run started may go on for it.
            self.cancel.cancel();
            self.runtime.abandoned(task);
        }
        *self.runtime.turn_run.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.runtime.inspector.set_work(None);
        self.runtime.inspector.set_cause(None);
        self.runtime.restore_run();
        self.runtime.end_run();
    }
}

impl Runtime {
    /// A run that did not come to its end: what became of its task depends on why (D134).
    /// - It panicked: it failed, and says so at once.
    /// - The hub hands over (a run halted where it is, decision D95): left running, for the hub
    ///   that takes over to resume.
    /// - The process stops with the run in it: left running too, and found interrupted and
    ///   resumed at the next start (decision D22). That is told by the async runtime itself:
    ///   what is spawned on one that is shutting down never runs.
    /// - Its caller let go of it and the process goes on: failed. Left running, it would be
    ///   flagged only once it had been silent for long, and never resumed while this lives.
    fn abandoned(&self, task: TaskId) {
        *self.task.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        if let Some(board) = &self.board {
            board.task(None);
        }
        if self.handing_over.is_on() {
            return;
        }
        let (ledger, inspector, moving) = (self.ledger.clone(), self.inspector.clone(), self.handing_over.clone());
        let fail = move |why: &str| {
            // Asked again: what is spawned below runs a moment later.
            if moving.is_on() {
                return;
            }
            let (at, note) = (ledger::now(), why.to_string());
            let event = LedgerEvent::State { task: task.clone(), at, state: TaskState::Failed, note };
            // Only a task still running fails: one cancelled meanwhile stays so (decision D221).
            if let Err(error) = ledger.append_when(event, |record| record.state == TaskState::Running) {
                inspector.alert(Alert::new(AlertLevel::Error, format!("Task ledger write failed: {error}")));
            }
        };
        if std::thread::panicking() {
            fail("Failed: the run ended in a fault of NyPi's own (a panic)");
        } else if let Ok(running) = tokio::runtime::Handle::try_current() {
            running.spawn(async move { fail("Failed: the run was given up before it ended") });
        }
    }
}
