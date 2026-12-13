//! The task pool (decision D78): the background tasks of one conversation, several at a time.
//! The principal hands a task over as a brief: what to do, what counts as done, and where to
//! stop. A brief that asks for one (`workspace`), or says what counts as done without declining
//! one, gets a workspace in the vault (`10-workspaces/YYMMDD-<slug>/` with `brief.md` and
//! `findings.md`), which the working agent sees on every turn, so its notes outlive any
//! compaction; a quick lookup gets none and leaves nothing in the vault (decision D105).
//!
//! Every task gets a runtime of its own beside the conversation's (the same home, folder, model,
//! and tools; a new session and a bus thread of its own, decision D104), so it begins with a
//! clean transcript and the conversation's own session never moves under chat; up to
//! `tasks.maxConcurrent` work at once, besides what the conversation's own worker runs (a
//! schedule's prompt, a resume). A task that settled stays in the pool until the principal has
//! reviewed it, so a report that falls short can be sent back to the agent that wrote it, with its
//! context intact (`continue_task`): the same task, under the same id, round after round (decision
//! D129). The report a round left is set aside as `report.round-{r}.md` before the next one starts
//! (decision D135), so a round that writes none is never reviewed by an older one's. A brief may
//! name a native specialist (principle B2): its runtime is then the specialist's, with its model,
//! tools, instructions, and experience.
//!
//! A brief may be a topic (decision D82): a one-line anchor, with what the user said in the
//! conversation attached verbatim by the harness instead of retold by the principal. A worker
//! may still add what counts as done to the workspace's `brief.md`, and the principal reviews
//! against the brief as it reads then. A runtime beside the conversation's connects its MCP
//! servers in its own task, so starting a task never waits on them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::config::{TaskSettings, WorkerRunner};
use crate::ledger::{self, TaskId};
use crate::place::Focus;
use crate::pulse::{Delivery, PulseId, PulseSource};
use crate::runtime::{RunOutcome, RunRequest, RunThinking, Runtime};
use crate::status::{RunStatus, StatusKind};
use crate::worker::WorkerHandle;

/// The most a quick lookup's run thinks when the Principal chose no level (decision D113): a
/// two-command lookup does not need the settings' default effort to summarize what it read. A
/// direct task that states what counts as done is a focused change that checks itself (decision
/// D144) and thinks at the settings' level.
pub const LEAN_THINKING: nypi_ai::ThinkingLevel = nypi_ai::ThinkingLevel::Low;

/// A task's contract, as the principal writes it when handing the task over.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskBrief {
    pub title: String,
    /// The task in one sentence, as the principal anchors it when the conversation says the
    /// rest (decision D82). Stands for the instruction when there is none.
    pub topic: String,
    pub instruction: String,
    /// The proof this task needs before it may be called done (a passing reproduction, data
    /// checked against its primary source, a verified HTTP status). Empty for a one-step action.
    pub done_when: String,
    /// Where to stop, beyond the fixed conduct rules.
    pub bounds: Option<String>,
    /// The device and folder to work at: where the owner was when they asked, unless the
    /// principal names another. The conversation's own place without one.
    pub place: Option<Focus>,
    /// The recent exchanges of the conversation, verbatim, attached by the harness.
    pub conversation: Option<String>,
    /// Whether the task gets a workspace in the vault (decision D105): the principal's choice;
    /// without one, a brief that says what counts as done gets it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<bool>,
    /// The goal (`g-…`) the task serves: its project plan is pinned into the worker's prompt
    /// (decision D85).
    pub goal: Option<String>,
    /// The Principal's activation (`a-…`) that started it.
    pub spawned_by_activation: Option<String>,
    /// The causal trace it is of (decision D121): the activation's that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// When the Principal reviews it (decision D87).
    #[serde(skip_serializing_if = "ReviewPolicy::is_immediate")]
    pub review_policy: ReviewPolicy,
    /// Who carries it out (decision D109): NyPi's own worker or a coding agent over ACP; `auto`
    /// selects the configured worker order.
    #[serde(skip_serializing_if = "WorkerRunner::is_auto")]
    pub runner: WorkerRunner,
    /// The thinking level the Principal chose for a NyPi worker's run of it (decision D113);
    /// the settings' level without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<nypi_ai::ThinkingLevel>,
    /// The native specialist whose runtime carries it out (principle B2, decision D129): its
    /// model, tools, instructions, and experience. NyPi's own worker without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub specialist: Option<String>,
    /// What the user attached to the request it came of (decision D141), named, never its
    /// bytes: put before the worker with its opening prompt.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::attachments::UserAttachment>,
}

/// When a settled task is reviewed (decision D87).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewPolicy {
    /// As soon as it settles.
    #[default]
    Immediate,
    /// Settled Done while tasks for the same goal (or started by the same activation) still
    /// work: with them, once they settle or the hold runs out. Blocked or Failed: at once.
    BatchUnlessFailed,
    /// Settled Done: not reviewed, its answer goes to chat to tell the user, with no
    /// activation of the Principal's (decision D105). Blocked or Failed: reviewed at once.
    Direct,
}

impl ReviewPolicy {
    pub(crate) fn is_immediate(&self) -> bool {
        *self == ReviewPolicy::Immediate
    }
}

/// The heading of the section of `brief.md` that says what counts as done.
const DONE_WHEN: &str = "## Done when";
/// What briefs written before decision D105 said in that section until the worker set it: read
/// as unset, so a workspace made then and resumed now is not reviewed against it.
const LEGACY_DONE_WHEN_UNSET: &str = "(not set yet: the worker sets it on its first step, from the conversation)";

/// What counts as done, as the workspace's `brief.md` says now: its last `## Done when`
/// section (the worker may have appended one), or None while there is none or it is empty.
pub fn done_when_in(brief: &str) -> Option<String> {
    let at = brief.rfind(DONE_WHEN)?;
    let rest = &brief[at + DONE_WHEN.len()..];
    let section = match rest.find("\n## ") {
        Some(end) => &rest[..end],
        None => rest,
    };
    let section = section.trim();
    (!section.is_empty() && section != LEGACY_DONE_WHEN_UNSET).then(|| section.to_string())
}

impl TaskBrief {
    /// The first prompt an ACP agent gets: the brief, how to work, and how to report
    /// (`worker-agy-envelope`). The vault is NyPi's: the agent reports in its reply, and the
    /// harness keeps that reply as the workspace's `report.md`.
    pub(crate) fn for_agent(
        &self,
        paths: &crate::config::Paths,
        workspace: Option<&str>,
        fabric_note: Option<&str>,
        prompts: &crate::prompt_book::PromptBook,
    ) -> String {
        let text = self.for_worker(None, prompts);
        let workspace_note = workspace
            .map(|w| {
                format!(
                    "- NyPi keeps this task's notes in its own workspace ({w}/), which you cannot write. Put \
                     your findings in your final reply; NyPi saves it there as report.md.\n"
                )
            })
            .unwrap_or_default();
        let goal_plan = self
            .goal
            .as_deref()
            .and_then(|goal| crate::campaign::project_plan(paths, goal))
            .map(|plan| {
                format!(
                    "\nThe goal this task serves, and its plan (for context):\n{}\n",
                    crate::campaign::plan_section_with(&plan, prompts)
                )
            })
            .unwrap_or_default();
        prompts.render(
            "worker-agy-envelope",
            &[
                ("brief", &text),
                ("workspace_note", &workspace_note),
                (
                    "fabric_note",
                    fabric_note.map(|note| format!("{}\n", note.trim_end())).as_deref().unwrap_or_default(),
                ),
                ("goal_plan", &goal_plan),
            ],
        )
    }

    /// A lean task (decisions D113, D144): no workspace, and its Done answer goes to the user
    /// with no review; a quick lookup, or a focused request a single run carries out and checks.
    pub fn is_lean(&self) -> bool {
        self.review_policy == ReviewPolicy::Direct && self.workspace == Some(false)
    }

    /// What round `round` of this task, under `id`, is run as.
    fn request(&self, id: TaskId, workspace: Option<String>, round: u32) -> RunRequest {
        RunRequest {
            cancel: None,
            task: Some(id),
            round,
            title: Some(self.name()),
            workspace,
            focus: self.place.clone(),
            goal: self.goal.clone(),
            activation: self.spawned_by_activation.clone(),
            trace_id: self.trace_id.clone(),
            review_policy: self.review_policy,
            thinking: self.run_thinking(),
            origin: None,
            attachments: self.attachments.clone(),
            executor_brief: None,
        }
    }

    /// How its run sets its thinking level (decisions D113, D144): the level chosen, else at
    /// most `LEAN_THINKING` for a quick lookup (lean, with nothing to prove), else the settings'.
    /// A lean task with `done_when` carries a change and its check, and is not held down.
    pub fn run_thinking(&self) -> Option<RunThinking> {
        let lookup = self.is_lean() && self.done_when.trim().is_empty();
        match (self.thinking, lookup) {
            (Some(level), _) => Some(RunThinking::Set(level)),
            (None, true) => Some(RunThinking::AtMost(LEAN_THINKING)),
            (None, false) => None,
        }
    }

    /// The task's name in lists and its workspace's folder (decision D116): the Principal's
    /// title, else the first sentence of its topic or instruction, one line at most.
    pub fn name(&self) -> String {
        let source = [&self.title, &self.topic, &self.instruction]
            .into_iter()
            .find(|text| !text.trim().is_empty())
            .unwrap_or(&self.instruction);
        ledger::short_title(source)
    }

    /// What the task is, in the principal's words: the instruction, else the topic.
    pub fn what(&self) -> &str {
        if self.instruction.trim().is_empty() { self.topic.trim() } else { self.instruction.trim() }
    }

    /// The task as the working agent is given it. `worker-brief-conversation` and
    /// `worker-brief-workspace` are read through `prompts`, so the user's versions apply from the
    /// next task.
    pub fn for_worker(&self, workspace: Option<&str>, prompts: &crate::prompt_book::PromptBook) -> String {
        let mut text = match (self.topic.trim(), self.instruction.trim()) {
            (topic, "") => format!("Topic: {topic}"),
            ("", instruction) => instruction.to_string(),
            (topic, instruction) => format!("Topic: {topic}\n\n{instruction}"),
        };
        if let Some(conversation) = self.conversation.as_deref().filter(|c| !c.trim().is_empty()) {
            let block = prompts.render("worker-brief-conversation", &[("conversation", conversation.trim())]);
            text.push_str(&format!("\n\n{block}"));
        }
        if !self.done_when.trim().is_empty() {
            text.push_str(&format!("\n\nDone when: {}", self.done_when.trim()));
        }
        if let Some(bounds) = self.bounds.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            text.push_str(&format!("\nStop before: {bounds}"));
        }
        if let Some(workspace) = workspace {
            let block = prompts.render("worker-brief-workspace", &[("workspace", workspace)]);
            text.push_str(&format!("\n\n{block}"));
        }
        text
    }

    fn brief_note(&self, task: &TaskId) -> String {
        let mut note = format!(
            "---\ntitle: {}\nkind: brief\ntask: {task}\nstatus: open\nupdated: {}\n---\n# {}\n\n## Instruction\n{}\n",
            self.name().replace('\n', " "),
            chrono::Local::now().format("%Y-%m-%d"),
            self.name(),
            self.what()
        );
        if !self.done_when.trim().is_empty() {
            note.push_str(&format!("\n{DONE_WHEN}\n{}\n", self.done_when.trim()));
        }
        if let Some(bounds) = self.bounds.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            note.push_str(&format!("\n## Stop before\n{bounds}\n"));
        }
        if let Some(place) = &self.place {
            note.push_str(&format!("\n## Place\n{place}\n"));
        }
        if let Some(conversation) = self.conversation.as_deref().filter(|c| !c.trim().is_empty()) {
            note.push_str(&format!("\n## Conversation\n{}\n", conversation.trim()));
        }
        note
    }
}

const FINDINGS_START: &str = "# Findings\n\nWhat this task has established so far: facts checked against their source \
(with the [tN] that shows it), approaches that turned out false and why, and dead ends not to walk again.\n";

/// How a task came out, as the principal reviews it.
#[derive(Clone, Debug)]
pub struct Settlement {
    /// The provider ended normally and the specialist reported Done.
    clean: bool,
    pub status: RunStatus,
    pub answer: String,
    /// What the report cites, checked by the harness, in one line.
    pub evidence: String,
}

impl Settlement {
    pub fn of(outcome: &Result<RunOutcome, String>) -> Settlement {
        match outcome {
            Ok(outcome) => {
                let sources = outcome.citations.footer().unwrap_or_default();
                let evidence = if sources.trim().is_empty() {
                    "The report cites no tool result.".to_string()
                } else {
                    sources.trim().to_string()
                };
                Settlement {
                    clean: outcome.clean_done(),
                    status: outcome.status.clone(),
                    answer: outcome.answer.clone(),
                    evidence,
                }
            }
            Err(error) => Settlement {
                clean: false,
                status: RunStatus { kind: StatusKind::Failed, text: error.clone(), synthesized: true },
                answer: String::new(),
                evidence: "The run ended in an error before it could report.".into(),
            },
        }
    }
}

struct Run {
    brief: TaskBrief,
    workspace: Option<String>,
    /// The worker of its own runtime, beside the conversation's.
    worker: WorkerHandle,
    /// Times the principal sent it back.
    round: u32,
    /// The pulse that started the round under way or last ended.
    pulse: PulseId,
    /// How the last round came out; None while one runs, and while one is being sent back
    /// (`SendingBack`).
    settled: Option<Settlement>,
    /// The round whose reply the harness kept as `report.md`, while it is still under that name:
    /// an ACP agent's, which writes nothing in the vault itself.
    reported: Option<u32>,
}

/// A settled task on its way back to its worker (decision D135): its settlement is taken from the
/// pool, so to everyone it works again and nobody else sends it back or lets it go, while its
/// last report is set aside with the pool let go. Unless the round started, both are put back
/// when this goes.
struct SendingBack<'a> {
    pool: &'a TaskPool,
    task: TaskId,
    /// None once the round started.
    settled: Option<Settlement>,
    reported: Option<u32>,
    workspace: Option<String>,
    /// Where the last report was set aside, shared with the blocking move that sets it there.
    aside: Arc<Mutex<Aside>>,
}

/// The move of a send-back's last report aside (decision D135), run off the async threads. The
/// move and the `SendingBack` that waits for it may end in either order (a send-back can be
/// dropped while the move is under way): whichever learns last that the round will not start
/// puts the report back, under this lock, so it is never left under another name.
#[derive(Default)]
struct Aside {
    /// Where the report went, once the move finished and the send-back still wanted it.
    moved: Option<String>,
    finished: bool,
    /// The send-back went before the move finished: the move puts the report back itself.
    abandoned: bool,
}

impl SendingBack<'_> {
    /// Where the last report is now, once its move finished.
    fn aside(&self) -> Option<String> {
        self.aside.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).moved.clone()
    }
}

impl Drop for SendingBack<'_> {
    fn drop(&mut self) {
        let Some(settled) = self.settled.take() else { return };
        let moved = {
            let mut aside = self.aside.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if !aside.finished {
                aside.abandoned = true;
            }
            aside.moved.take()
        };
        // On this failure path the rename back is done here, before the settlement is put back,
        // so a later send-back never sets aside a report that is still being moved. It is one
        // rename inside the vault; nothing here may panic or be left detached in a drop.
        if let (Some(aside), Some(workspace)) = (&moved, &self.workspace) {
            self.pool.put_report_back(&self.task, workspace, aside);
        }
        let mut runs = self.pool.0.runs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(run) = runs.get_mut(&self.task) {
            (run.settled, run.reported) = (Some(settled), self.reported);
        }
    }
}

/// How long the Principal waits for a free task slot before its call fails in band: long enough
/// for a quick task's slot to pass to the next start in the same activation, short enough that a
/// full pool never wedges the Principal's one loop (a P0 request of the user's cancels the wait
/// at once through the call's own token).
pub(crate) const PRINCIPAL_SLOT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How a caller waits for a slot of the pool: until it is cancelled, or for so long at most.
/// The default waits as long as it takes, as `start` and `continue_task` always did.
#[derive(Clone, Default)]
pub(crate) struct Admission {
    pub(crate) cancel: Option<tokio_util::sync::CancellationToken>,
    pub(crate) within: Option<std::time::Duration>,
}

impl Admission {
    /// The Principal's: bounded by `PRINCIPAL_SLOT_WAIT`, and given up at once when its call is
    /// cancelled.
    pub(crate) fn principal(cancel: tokio_util::sync::CancellationToken) -> Admission {
        Admission { cancel: Some(cancel), within: Some(PRINCIPAL_SLOT_WAIT) }
    }

    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(tokio_util::sync::CancellationToken::is_cancelled)
    }
}

/// Run `work` (the vault's files and index) on Tokio's blocking threads, off the async workers.
/// A panic in it goes on as the panic it was, never swallowed; None only when the runtime is
/// shutting down and the work never ran to an end.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => Some(done),
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(_) => None,
    }
}

/// What `start` gives back.
#[derive(Clone, Debug)]
pub struct Started {
    /// Its one id, in the pool and the ledger, every round (decision D129).
    pub task: TaskId,
    pub workspace: Option<String>,
    pub pulse: PulseId,
    /// What carries it out: `Native`, or an ACP agent.
    pub runner: WorkerRunner,
}

/// A task at work, and the trace it is of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Working {
    pub task: String,
    pub name: String,
    pub trace_id: Option<String>,
}

/// A task as the principal sees it in a list.
#[derive(Clone, Debug)]
pub struct TaskView {
    pub task: String,
    pub name: String,
    /// The goal it serves.
    pub goal: Option<String>,
    pub workspace: Option<String>,
    pub round: u32,
    /// None while it runs.
    pub settled: Option<StatusKind>,
    /// What it runs on (decision D144): `provider/model, thinking …`, or `agy/<model>`.
    pub runs_on: Option<String>,
    pub describe: String,
}

struct Inner {
    own: WorkerHandle,
    slots: Arc<tokio::sync::Semaphore>,
    vault: Option<Arc<nypi_vault::store::VaultStore>>,
    runs: Mutex<BTreeMap<TaskId, Run>>,
}

#[derive(Clone)]
pub struct TaskPool(Arc<Inner>);

impl TaskPool {
    /// The pool of the conversation whose own worker is `own`. `max` tasks run at once; `vault`
    /// is where workspaces are made, when the conversation has one.
    pub fn new(own: WorkerHandle, max: usize, vault: Option<Arc<nypi_vault::store::VaultStore>>) -> TaskPool {
        let slots = own.pool_slots(max);
        TaskPool(Arc::new(Inner { own, slots, vault, runs: Mutex::default() }))
    }

    /// Both admission paths wait here. The semaphore lives with the pool and is never closed.
    #[cfg(test)]
    async fn slot(&self) -> tokio::sync::OwnedSemaphorePermit {
        self.admit(&Admission::default()).await.expect("an unbounded admission always gets a slot")
    }

    /// Wait for a slot as `admission` says: a cancel ends the wait at once (and wins over a slot
    /// that is free at the same moment), and so does the end of its bound. Waiting takes nothing
    /// of the task: whatever is given up here leaves the pool as it was.
    async fn admit(&self, admission: &Admission) -> Result<tokio::sync::OwnedSemaphorePermit, String> {
        let cancelled = async {
            match &admission.cancel {
                Some(cancel) => cancel.cancelled().await,
                None => std::future::pending().await,
            }
        };
        let bound = async {
            match admission.within {
                Some(within) => tokio::time::sleep(within).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = cancelled => Err("Cancelled while waiting for a free task slot; nothing was started.".into()),
            permit = self.0.slots.clone().acquire_owned() => Ok(permit.expect("pool semaphore stays open")),
            () = bound => Err(format!(
                "All task slots are in use (tasks.maxConcurrent) and none came free within {}s, so nothing was \
                 started. A settling task wakes you: start it then, or cancel or steer a running task instead.",
                admission.within.unwrap_or_default().as_secs()
            )),
        }
    }

    /// The conversation's own worker.
    pub fn own(&self) -> &WorkerHandle {
        &self.0.own
    }

    /// The approvals waiting for the user now (decision D114): the conversation's own worker's
    /// (no task) and each task's, by its id.
    pub fn waiting_approvals(&self) -> Vec<(Option<String>, crate::inspector::ApprovalEvent)> {
        let mut waiting: Vec<_> = self.0.own.inspector().waiting_approvals().into_iter().map(|a| (None, a)).collect();
        let runs = self.0.runs.lock().unwrap();
        for (task, run) in runs.iter() {
            waiting.extend(run.worker.inspector().waiting_approvals().into_iter().map(|a| (Some(task.0.clone()), a)));
        }
        waiting
    }

    /// Tasks working now, with the conversation's own worker when it runs something.
    pub fn running(&self) -> usize {
        let runs = self.0.runs.lock().unwrap();
        let tracked = runs.values().filter(|run| run.settled.is_none()).count();
        tracked + usize::from(self.0.own.current().is_some())
    }

    /// Make the task's workspace in the vault: `10-workspaces/YYMMDD-<slug>/` with the brief and
    /// an empty findings note. None without a vault, or when the folder cannot be made (the
    /// task then runs without one).
    fn provision(&self, brief: &TaskBrief, task: &TaskId) -> Option<String> {
        let vault = self.0.vault.as_ref()?;
        let day = chrono::Local::now().format("%y%m%d");
        let base = format!("{}/{day}-{}", nypi_vault::vault::WORKSPACES, nypi_vault::vault::slug(&brief.name()));
        let mut path = base.clone();
        let mut number = 1;
        // A chat link keeps this name after archiving. Reserve a fresh directory atomically so
        // concurrent tasks with the same brief also keep separate reports.
        use std::os::unix::fs::DirBuilderExt;
        loop {
            let stored = vault.vault().stored_path(&path).ok()?;
            if stored == path {
                let dir = vault.vault().resolve(&path).ok()?;
                match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                    Ok(()) => break,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(_) => return None,
                }
            }
            number += 1;
            path = format!("{base}-{number}");
        }
        // The brief carries the conversation as it was said, secrets and all (decision D133).
        let note = crate::shared::live_scrubber(&self.0.own.paths().home).scrub(&brief.brief_note(task));
        for (name, text) in [("brief.md", note.as_str()), ("findings.md", FINDINGS_START)] {
            if vault.write(&format!("{path}/{name}"), text, nypi_vault::vault::WriteMode::Replace).is_err() {
                self.unprovision(&path, task);
                return None;
            }
        }
        Some(path)
    }

    /// Take back the workspace `provision` made for `task`, whose start then failed. Only the two
    /// notes written there go, while they are still what was written, and the folder only when
    /// nothing else is in it: whatever anyone put there meanwhile stays.
    fn unprovision(&self, workspace: &str, task: &TaskId) {
        let Some(vault) = &self.0.vault else { return };
        let Ok(folder) = vault.vault().resolve(workspace) else { return };
        let of_task = format!("\ntask: {task}\n");
        let written = |name: &str, ours: &dyn Fn(&str) -> bool| {
            let path = folder.join(name);
            if std::fs::read_to_string(&path).is_ok_and(|text| ours(&text)) {
                let _ = std::fs::remove_file(&path);
            }
        };
        written("brief.md", &|text| text.contains(&of_task));
        written("findings.md", &|text| text == FINDINGS_START);
        let _ = std::fs::remove_dir(&folder);
    }

    fn warn(&self, message: String) {
        let alert = crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, message);
        self.0.own.inspector().alert(alert);
    }

    /// Set the report of round `round` aside (decision D135): `report.md` becomes
    /// `report.round-{round}.md`, or the next free name after it. Returns where it went; None
    /// when there is none, or when it cannot be moved, which is told and stops nothing.
    fn set_report_aside(&self, task: &TaskId, workspace: Option<&str>, round: u32) -> Option<String> {
        let (workspace, vault) = (workspace?, self.0.vault.as_ref()?);
        let report = format!("{workspace}/{}", crate::evidence::REPORT_FILE);
        let there = |path: &str| vault.vault().resolve(path).is_ok_and(|path| path.exists());
        if !there(&report) {
            return None;
        }
        let mut aside = format!("{workspace}/report.round-{round}.md");
        let mut number = 1;
        while there(&aside) {
            number += 1;
            aside = format!("{workspace}/report.round-{round}-{number}.md");
        }
        match vault.rename(&report, &aside) {
            Ok(()) => Some(aside),
            Err(error) => {
                self.warn(format!("Task {task}: round {round}'s report could not be set aside: {error}"));
                None
            }
        }
    }

    /// Put a send-back's report back under its own name, where it was set aside.
    fn put_report_back(&self, task: &TaskId, workspace: &str, aside: &str) {
        let Some(vault) = &self.0.vault else { return };
        if let Err(error) = vault.rename(aside, &format!("{workspace}/{}", crate::evidence::REPORT_FILE)) {
            self.warn(format!("Task {task}: its report stays at {aside}: {error}"));
        }
    }

    /// Wait for capacity, then prepare and start the task in its own runtime.
    pub async fn start(
        &self,
        brief: TaskBrief,
        source: PulseSource,
        cause: Option<PulseId>,
    ) -> Result<Started, String> {
        self.start_within(brief, source, cause, &Admission::default()).await
    }

    /// `start`, waiting for capacity as `admission` says (the Principal's calls, decision D129).
    pub(crate) async fn start_within(
        &self,
        brief: TaskBrief,
        source: PulseSource,
        cause: Option<PulseId>,
        admission: &Admission,
    ) -> Result<Started, String> {
        if brief.what().is_empty() {
            return Err("a task needs a topic or an instruction".into());
        }
        let slot = self.admit(admission).await?;
        let task = ledger::new_task_id();
        let settings = self.0.own.settings_now().tasks;
        let prompts = crate::prompt_book::PromptBook::new(&self.0.own.paths());
        let may_handoff = brief.specialist.is_none() && settings.order(&brief.runner)?.len() > 1;
        let (runner, worker, fabric_note) = self.prepare_worker(&task, &brief, settings).await?;
        // Preparing (choosing a device, opening an agent) can take a while: a call cancelled
        // meanwhile starts nothing, and nothing of the task is left behind.
        const GIVEN_UP: &str = "Cancelled while the task was being prepared; nothing was started.";
        if admission.cancelled() {
            return Err(GIVEN_UP.into());
        }
        // A workspace is the principal's choice (decision D105); without one stated, a brief
        // that says what counts as done is worth one. A quick lookup leaves nothing in the vault,
        // and neither does a task nothing could carry out: it is made once a worker is there
        // (decision D134).
        let worth = brief.workspace.unwrap_or(!brief.done_when.trim().is_empty());
        // The vault's folder, notes, and index are written off the async threads.
        let workspace = match worth {
            true => {
                let (pool, brief, task) = (self.clone(), brief.clone(), task.clone());
                blocking(move || pool.provision(&brief, &task)).await.flatten()
            }
            false => None,
        };
        let text = match &runner {
            WorkerRunner::Acp(_) => {
                brief.for_agent(&self.0.own.paths(), workspace.as_deref(), fabric_note.as_deref(), &prompts)
            }
            _ => brief.for_worker(workspace.as_deref(), &prompts),
        };
        if admission.cancelled() {
            if let Some(workspace) = workspace {
                let pool = self.clone();
                blocking(move || pool.unprovision(&workspace, &task)).await;
            }
            return Err(GIVEN_UP.into());
        }
        let mut request = self.request(&brief, task.clone(), workspace.clone(), 0);
        if may_handoff {
            // Render the original request for whichever executor actually accepts a clean handoff.
            request.executor_brief = Some(Box::new(brief.clone()));
        }
        // The task is known before its run can settle (decision D131): its settlement takes the
        // same lock, so one that comes at once waits for the entry rather than finding none, and
        // the run is neither lost nor left holding a `tasks.maxConcurrent` slot for good.
        let mut runs = self.0.runs.lock().unwrap();
        let pulse = match worker.start_in_slot(&text, source, cause, request, Some(slot)) {
            Ok(pulse) => pulse,
            Err(error) => {
                drop(runs);
                if let Some(workspace) = workspace {
                    let pool = self.clone();
                    blocking(move || pool.unprovision(&workspace, &task)).await;
                }
                return Err(error);
            }
        };
        let run = Run {
            brief,
            workspace: workspace.clone(),
            worker,
            round: 0,
            pulse: pulse.clone(),
            settled: None,
            reported: None,
        };
        runs.insert(task.clone(), run);
        drop(runs);
        Ok(Started { task, workspace, pulse, runner })
    }

    /// What round `round` of a task is run as: its runs come from where the conversation's do
    /// (the ledger's origin).
    fn request(&self, brief: &TaskBrief, id: TaskId, workspace: Option<String>, round: u32) -> RunRequest {
        RunRequest { origin: Some(self.0.own.origin().to_string()), ..brief.request(id, workspace, round) }
    }

    /// The native specialist named `name` (principle B2), as the conversation's folder knows it.
    fn specialist(&self, name: &str) -> Result<crate::specialist::Specialist, String> {
        let paths = self.0.own.paths();
        crate::specialist::find(&paths, &self.0.own.cwd(), name).map_err(|error| format!("{error:#}"))
    }

    /// Select on the target device before handing off the brief. A failed attempt has no task
    /// side effects and consumes neither a second task id nor a second pool permit.
    async fn prepare_worker(
        &self,
        task: &TaskId,
        brief: &TaskBrief,
        mut settings: TaskSettings,
    ) -> Result<(WorkerRunner, WorkerHandle, Option<String>), String> {
        let specialist = brief.specialist.as_deref().map(|name| self.specialist(name)).transpose()?;
        let wanted = if specialist.is_some() {
            if let WorkerRunner::Acp(agent) = &brief.runner {
                return Err(format!("a task cannot name both a specialist and coding agent {agent}"));
            }
            &WorkerRunner::Native
        } else {
            &brief.runner
        };
        let mut failures = Vec::new();
        let mut outages_seen = Vec::new();
        let order = settings.order(wanted)?;
        let home = self.0.own.paths().home;
        let outages = crate::acp_worker::availability::Outages::for_home(&home);
        let device =
            brief.place.as_ref().and_then(|p| p.device.as_deref()).filter(|name| self.0.own.is_other_device(name));
        for (i, runner) in order.iter().cloned().enumerate() {
            // Opening a prior session may have waited on another process or device.
            if i > 0 {
                settings = self.0.own.settings_now().tasks;
                if !settings.allows_admitted(wanted, &runner) {
                    failures.push(format!("{} is outside the current Worker order", runner.name()));
                    continue;
                }
            }
            let attempt = match &runner {
                WorkerRunner::Acp(agent) => match self.reachable(brief, &settings, agent) {
                    Ok(()) => self.beside_acp(task, agent, brief, &order[i + 1..]).await,
                    Err(Unreachable::Scripted) => Err("no scripted connection".into()),
                    Err(Unreachable::Missing(why)) => Err(why),
                },
                WorkerRunner::Native => {
                    let remaining = if specialist.is_some() { &[][..] } else { &order[i + 1..] };
                    self.beside(task, specialist.as_ref(), remaining).await.map(|worker| (worker, None))
                }
                WorkerRunner::Auto => unreachable!("resolved before admission"),
            };
            match attempt {
                Ok((worker, note)) => {
                    if !failures.is_empty() {
                        self.warn(format!("{}; task {task} runs on {}", failures.join("; "), runner.name()));
                    }
                    return Ok((runner, worker, note));
                }
                Err(error) => {
                    let reason = format!("{} could not take task {task}: {error}", runner.name());
                    if self.0.own.outage_reported(&outages, device, runner.name()) {
                        outages_seen.push(reason);
                    } else {
                        failures.push(reason);
                    }
                }
            }
            // A named specialist can only run with its own native profile.
            if specialist.is_some() {
                break;
            }
        }
        failures.extend(outages_seen);
        Err(format!("No executor could take the task: {}", failures.join("; ")))
    }

    /// Local profiles and the target device's advertised harnesses have different authorities.
    fn reachable(&self, brief: &TaskBrief, settings: &TaskSettings, agent: &str) -> Result<(), Unreachable> {
        let named = brief.place.as_ref().and_then(|focus| focus.device.as_deref());
        if let Some(device) = named {
            if !self.0.own.knows_devices() {
                return Err(Unreachable::Missing(format!("device {device} is unknown")));
            }
            if self.0.own.is_other_device(device) {
                return self.0.own.acp_reachable_on(device, agent);
            }
        }
        let profile = settings
            .acp_agent(agent)
            .ok_or_else(|| Unreachable::Missing(format!("No coding agent is named {agent}")))?;
        self.0.own.acp_reachable(agent, profile)
    }

    /// A runtime of the task's own whose turns run in the ACP agent `agent`, its session open on
    /// the device the brief names; and what its brief says of the task's fabric.
    async fn beside_acp(
        &self,
        task: &TaskId,
        agent: &str,
        brief: &TaskBrief,
        remaining: &[WorkerRunner],
    ) -> Result<(WorkerHandle, Option<String>), String> {
        // Its runtime is fitted for the agent (decision D124): what the task's fabric offers,
        // the conversation's model catalog, and none of the hub's MCP servers (decision D111).
        let options = crate::runtime::RuntimeOptions {
            // Fit the native tools only if this task may need them after a clean refusal.
            engine: if remaining.contains(&WorkerRunner::Native) {
                crate::runtime::Engine::Model
            } else {
                crate::runtime::Engine::Acp
            },
            ..self.0.own.beside(&format!("task:{task}"))
        };
        let mut runtime = self.runtime_for(options, "worker")?;
        runtime.remaining_executors = remaining.iter().cloned().collect();
        let acp = runtime.use_acp_agent(agent, Some(task), brief.place.clone())?;
        acp.connect_reporting(self.0.own.inspector(), remaining.first().map(WorkerRunner::name)).await?;
        let note = acp.fabric_note().map(str::to_string);
        Ok((self.spawn_beside(runtime, task), note))
    }

    /// A worker of the task's own: a runtime like the conversation's, or the specialist's the
    /// brief names, asking the same approver and raising its alerts in the same place, its
    /// events passed on marked with the task.
    async fn beside(
        &self,
        task: &TaskId,
        specialist: Option<&crate::specialist::Specialist>,
        remaining: &[WorkerRunner],
    ) -> Result<WorkerHandle, String> {
        let thread = format!("task:{task}");
        let own = self.0.own.beside(&thread);
        // A specialist's profile on the conversation's template, as a delegation's (decision D156).
        let (options, owner) = match specialist {
            Some(specialist) => {
                (own.with_profile(specialist.native_options(&own.cwd, None), &thread), specialist.name.clone())
            }
            None => (own, "worker".to_string()),
        };
        let mut runtime = self.runtime_for(options, &owner)?;
        runtime.remaining_executors = remaining.iter().cloned().collect();
        Ok(self.spawn_beside(runtime, task))
    }

    fn runtime_for(&self, options: crate::runtime::RuntimeOptions, owner: &str) -> Result<Runtime, String> {
        let own = &self.0.own;
        let mut runtime =
            Runtime::new(options).map_err(|error| format!("a runtime for the task could not be made: {error:#}"))?;
        runtime.set_task_owner(owner);
        if let Some(approver) = own.inspector().approver() {
            runtime.inspector().set_approver(approver);
        }
        Ok(runtime)
    }

    fn spawn_beside(&self, mut runtime: Runtime, task: &TaskId) -> WorkerHandle {
        let own = &self.0.own;
        if let Some(mut alerts) = runtime.take_alerts() {
            // What was raised while it was made is not this task's news.
            while alerts.try_recv().is_ok() {}
            let inspector = own.inspector().clone();
            tokio::spawn(async move {
                while let Some(alert) = alerts.recv().await {
                    inspector.alert(alert);
                }
            });
        }
        // Its MCP servers are connected in its own task: a slow or unreachable server delays this
        // task's start, never the conversation that started it. Its events go where the
        // conversation's worker's go, marked with the task (decision D129).
        let alerts = own.inspector().clone();
        crate::worker::spawn_then(runtime, Some(task.clone()), own.events().clone(), move |runtime| {
            Box::pin(async move {
                for error in runtime.connect_mcp().await {
                    alerts.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, error));
                }
            })
        })
    }

    /// The task a call means: the one named, or the only one working when none is.
    fn find(&self, task: Option<&str>) -> Result<TaskId, String> {
        let runs = self.0.runs.lock().unwrap();
        match task.map(str::trim).filter(|t| !t.is_empty()) {
            Some(task) if runs.contains_key(&TaskId(task.to_string())) => Ok(TaskId(task.to_string())),
            Some(task) => Err(format!("No task {task} here. {}", list(&runs))),
            None => {
                let working: Vec<&TaskId> =
                    runs.iter().filter(|(_, run)| run.settled.is_none()).map(|(id, _)| id).collect();
                match working.as_slice() {
                    [only] => Ok((*only).clone()),
                    [] => Err("No task is working.".into()),
                    _ => Err(format!("Several tasks are working; name one with task_id. {}", list(&runs))),
                }
            }
        }
    }

    /// The working task a call means, and the worker it runs in.
    fn working(&self, task: Option<&str>) -> Result<(String, WorkerHandle), String> {
        // Work the pool did not start (a resumed task, a schedule's prompt) is the own worker's.
        let id = match self.find(task) {
            Ok(id) => id,
            Err(_) if task.is_none() && self.0.own.current().is_some() => {
                return Ok(("the running task".to_string(), self.0.own.clone()));
            }
            Err(error) => return Err(error),
        };
        let runs = self.0.runs.lock().unwrap();
        let run = runs.get(&id).ok_or("the task is gone")?;
        if run.settled.is_some() {
            return Err(format!("Task {id} has settled; use continue_task to send it back, or start a new one."));
        }
        Ok((id.0, run.worker.clone()))
    }

    /// Add an instruction to a working task.
    pub fn instruct(
        &self,
        task: Option<&str>,
        text: &str,
        delivery: Delivery,
        source: PulseSource,
        cause: Option<PulseId>,
    ) -> Result<String, String> {
        let (key, worker) = self.working(task)?;
        worker.instruct(text, delivery, source, cause)?;
        Ok(key)
    }

    /// Steer a working task after its current step, or, with `interrupt_current_tool`, at once:
    /// the tool call it is carrying out is stopped and the task goes on with the instruction.
    /// Returns which task, and whether a tool call was stopped.
    pub fn steer(
        &self,
        task: Option<&str>,
        text: &str,
        interrupt_current_tool: bool,
        source: PulseSource,
        cause: Option<PulseId>,
    ) -> Result<(String, bool), String> {
        let (key, worker) = self.working(task)?;
        let (_, interrupted) = worker.steer_interrupting(text, interrupt_current_tool, source, cause)?;
        Ok((key, interrupted))
    }

    /// Stop a working task. Returns which one.
    pub fn cancel(&self, task: Option<&str>) -> Result<String, String> {
        let id = match self.find(task) {
            Ok(id) => id,
            Err(error) if task.is_none() => {
                return if self.0.own.abort() { Ok("the running task".into()) } else { Err(error) };
            }
            Err(error) => return Err(error),
        };
        let runs = self.0.runs.lock().unwrap();
        let run = runs.get(&id).ok_or("the task is gone")?;
        if run.worker.abort() { Ok(id.0) } else { Err(format!("Task {id} is not working.")) }
    }

    /// Stop a task the user cancelled (decision D221), whose cancel the ledger holds already: its
    /// run is told to stop, by the pool or the conversation's own worker, and its settlement
    /// then writes nothing over the cancel. A task whose round had ended, waiting for the
    /// Principal, is let go, so it is never sent back.
    pub fn stop(&self, task: &TaskId) -> Stop {
        {
            let mut runs = self.0.runs.lock().unwrap();
            if let Some(run) = runs.get(task) {
                if run.settled.is_some() {
                    runs.remove(task);
                    return Stop::LetGo;
                }
                // A send-back still queued has no run to stop yet, and its round will not begin.
                run.worker.abort();
                return Stop::Stopping;
            }
        }
        if self.0.own.abort_task(task) { Stop::Stopping } else { Stop::NotHere }
    }

    /// Whether the ledger holds `task` as cancelled (decision D221).
    fn cancelled(&self, task: &TaskId) -> bool {
        let ledger = crate::ledger::Ledger::new(self.0.own.paths().ledger());
        ledger.get(task).is_some_and(|record| record.state == crate::ledger::TaskState::Cancelled)
    }

    /// A task the user cancelled is let go of the pool, its settlement unreviewed (decision
    /// D221). Reads the ledger: called on a blocking thread from async code.
    fn let_go_if_cancelled(&self, task: &TaskId) -> bool {
        let cancelled = self.cancelled(task);
        if cancelled {
            self.0.runs.lock().unwrap().remove(task);
        }
        cancelled
    }

    /// Stop everything that works. Returns whether anything did.
    pub fn cancel_all(&self) -> bool {
        let runs = self.0.runs.lock().unwrap();
        let mut any = self.0.own.abort();
        for run in runs.values() {
            any |= run.worker.abort();
        }
        any
    }

    /// What one task, or every task, is doing.
    pub fn describe(&self, task: Option<&str>) -> String {
        let runs = self.0.runs.lock().unwrap();
        if let Some(task) = task.map(str::trim).filter(|t| !t.is_empty()) {
            return match runs.get(&TaskId(task.to_string())) {
                Some(run) => describe(task, run),
                None => format!("No task {task} here. {}", list(&runs)),
            };
        }
        let mut lines: Vec<String> = runs.iter().map(|(id, run)| describe(&id.0, run)).collect();
        if self.0.own.current().is_some() {
            let on = self.0.own.runs_on().map(|on| format!("\nOn: {on}")).unwrap_or_default();
            lines.insert(0, format!("{}{on}", self.0.own.describe()));
        }
        if lines.is_empty() { "Idle.".into() } else { lines.join("\n\n") }
    }

    /// What the pool's task `task` is doing now; None when the pool holds no such task, so
    /// nobody has to read `describe`'s words to learn that (decision D150).
    pub fn doing(&self, task: &str) -> Option<String> {
        self.0.runs.lock().unwrap().get(&TaskId(task.to_string())).map(|run| describe(task, run))
    }

    pub fn views(&self) -> Vec<TaskView> {
        let runs = self.0.runs.lock().unwrap();
        runs.iter()
            .map(|(id, run)| TaskView {
                task: id.0.clone(),
                name: run.brief.name(),
                goal: run.brief.goal.clone(),
                workspace: run.workspace.clone(),
                round: run.round,
                settled: run.settled.as_ref().map(|settled| settled.status.kind),
                runs_on: run.worker.runs_on(),
                describe: describe(&id.0, run),
            })
            .collect()
    }

    /// The trace the pool's task `task` is of.
    pub fn trace(&self, task: &str) -> Option<String> {
        self.0.runs.lock().unwrap().get(&TaskId(task.to_string())).and_then(|run| run.brief.trace_id.clone())
    }

    /// Those of `tasks` that work now.
    pub fn working_now(&self, tasks: &[String]) -> Vec<Working> {
        let runs = self.0.runs.lock().unwrap();
        tasks
            .iter()
            .filter_map(|task| Some((task, runs.get(&TaskId(task.clone()))?)))
            .filter(|(_, run)| run.settled.is_none())
            .map(|(task, run)| Working {
                task: task.clone(),
                name: run.brief.name(),
                trace_id: run.brief.trace_id.clone(),
            })
            .collect()
    }

    /// Whether the pool started the task `task` and still holds it.
    pub fn knows(&self, task: &TaskId) -> bool {
        self.0.runs.lock().unwrap().contains_key(task)
    }

    /// A task's run ended. Returns what the principal reviews: the brief, the workspace, the
    /// round, and how it came out. None for a task the pool does not know, and for one that was
    /// cancelled (decision D221): whoever cancelled it knows, and it is let go unreviewed.
    pub fn settled(&self, task: &TaskId, outcome: &Result<RunOutcome, String>) -> Option<Review> {
        let settlement = Settlement::of(outcome);
        let settling = self.settling(task)?;
        let reported = self.keep_report(task, &settling, &settlement.answer);
        if self.let_go_if_cancelled(task) {
            return None;
        }
        self.commit(task, settling, settlement, reported)
    }

    /// `settled`, its ledger read and its `report.md` written on Tokio's blocking threads, for a
    /// caller on the async ones (chat's forwarder): the report is on disk before the review is
    /// handed back, as with `settled`, so the Principal never reviews a round without it. The
    /// round reads as settled only from `commit`, after the disk work, with no wait between it
    /// and the caller's handoff: a sibling's batch hold must not see this round settled before
    /// its review is on its way, or it would be let go alone (decision D87).
    pub async fn settled_async(&self, task: &TaskId, outcome: &Result<RunOutcome, String>) -> Option<Review> {
        let settlement = Settlement::of(outcome);
        let (pool, id, answer) = (self.clone(), task.clone(), settlement.answer.clone());
        let (settling, reported) = blocking(move || {
            let settling = pool.settling(&id)?;
            let reported = pool.keep_report(&id, &settling, &answer);
            // The run was not settled while its report was kept, so a stop could not let it go:
            // a cancel that came meanwhile is honoured here (decision D221), never reviewed.
            if pool.let_go_if_cancelled(&id) {
                return None;
            }
            Some((settling, reported))
        })
        .await
        .flatten()?;
        self.commit(task, settling, settlement, reported)
    }

    /// What a settlement's disk work needs of its run, read under the pool's lock; None for a
    /// task the pool does not know, or one the user cancelled (let go here).
    fn settling(&self, task: &TaskId) -> Option<Settling> {
        if self.let_go_if_cancelled(task) {
            return None;
        }
        let runs = self.0.runs.lock().unwrap();
        let run = runs.get(task)?;
        Some(Settling {
            brief: run.brief.clone(),
            workspace: run.workspace.clone(),
            round: run.round,
            pulse: run.pulse.clone(),
            runner: run.worker.executor(),
            reported: run.reported,
        })
    }

    /// Keep the round's report on disk with the pool let go: every reader of the pool (chat's
    /// status, the Principal's tools) would otherwise wait on the vault and the log. An ACP
    /// agent cannot write the vault: its final reply is the workspace's report. Gives back the
    /// round whose report the workspace now holds.
    fn keep_report(&self, task: &TaskId, settling: &Settling, answer: &str) -> Option<u32> {
        let reported = settling.reported;
        let (WorkerRunner::Acp(_), Some(workspace), Some(vault)) =
            (&settling.runner, &settling.workspace, &self.0.vault)
        else {
            return reported;
        };
        let mut kept = false;
        if !answer.trim().is_empty() {
            let scrubber = crate::shared::live_scrubber(&self.0.own.paths().home);
            let path = format!("{workspace}/{}", crate::evidence::REPORT_FILE);
            match vault.write(&path, &scrubber.scrub(answer), nypi_vault::vault::WriteMode::Replace) {
                Ok(_) => kept = true,
                Err(error) => self.warn(format!("Task {task}: its reply was not kept as report.md: {error}")),
            }
        }
        // A round that left no report is not reviewed by an earlier one's: one is there only
        // when it could not be set aside as the task was sent back.
        match reported {
            _ if kept => Some(settling.round),
            Some(earlier) if earlier < settling.round => {
                self.set_report_aside(task, Some(workspace), earlier).is_none().then_some(earlier)
            }
            other => other,
        }
    }

    /// The round is settled: from here it reads so, and the review is what is handed on. None
    /// when the run went meanwhile (stopped by the user while its report was kept).
    fn commit(
        &self,
        task: &TaskId,
        settling: Settling,
        settlement: Settlement,
        reported: Option<u32>,
    ) -> Option<Review> {
        let mut runs = self.0.runs.lock().unwrap();
        // Only the round whose report was kept: a settlement never lands on a later round's run.
        let run = runs.get_mut(task).filter(|run| run.round == settling.round)?;
        run.settled = Some(settlement.clone());
        run.reported = reported;
        let Settling { brief, workspace, round, pulse, .. } = settling;
        Some(Review { task: task.clone(), brief, workspace, round, pulse, settlement })
    }

    /// Send a settled task back to the agent that reported on it, with what its report lacks.
    /// The run continues in the same runtime, so the agent still has what it learned, and it is
    /// the same task, under the same id, a round further (decision D129). What the last round
    /// reported is set aside first (decision D135). Returns the round this makes, and the pulse
    /// that starts it.
    pub async fn continue_task(
        &self,
        task: &str,
        critique: &str,
        max_rounds: u32,
        source: PulseSource,
        cause: Option<PulseId>,
    ) -> Result<(u32, PulseId), String> {
        self.continue_task_within(task, critique, max_rounds, source, cause, &Admission::default()).await
    }

    /// `continue_task`, waiting for capacity as `admission` says. Nothing of the task is taken
    /// while it waits: its settlement stays in the pool, so it reads as settled, `stop` lets it
    /// go, and a wait that is given up (cancelled, out of time, or dropped) leaves it as it was.
    pub(crate) async fn continue_task_within(
        &self,
        task: &str,
        critique: &str,
        max_rounds: u32,
        source: PulseSource,
        cause: Option<PulseId>,
        admission: &Admission,
    ) -> Result<(u32, PulseId), String> {
        let id = TaskId(task.trim().to_string());
        let claimable = |runs: &BTreeMap<TaskId, Run>| -> Result<(), String> {
            let Some(run) = runs.get(&id) else { return Err(format!("No task {task} here. {}", list(runs))) };
            if run.settled.is_none() {
                return Err(format!("Task {task} is still working; steer it instead."));
            }
            if run.round >= max_rounds {
                return Err(format!(
                    "Task {task} was already sent back {} times (tasks.maxReviewRounds). Tell the user candidly what \
                 was achieved and what is still open.",
                    run.round
                ));
            }
            if critique.trim().is_empty() {
                return Err("`critique` must say what the report lacks".into());
            }
            Ok(())
        };
        let refused_by_user = || {
            self.0.runs.lock().unwrap().remove(&id);
            Err(format!("Task {task} was cancelled by the user; it is not sent back."))
        };
        if self.cancelled(&id) {
            return refused_by_user();
        }
        claimable(&self.0.runs.lock().unwrap())?;
        let slot = self.admit(admission).await?;
        // The wait may have been long: the user may have cancelled the task, the Principal's call
        // been stopped, or another send-back or a stop taken the round meanwhile. Each is looked
        // at again before anything is taken.
        if admission.cancelled() {
            return Err("Cancelled while waiting for a free task slot; nothing was sent back.".into());
        }
        if self.cancelled(&id) {
            return refused_by_user();
        }
        // Claim this settled round only now, with a slot in hand. Dropping it puts it back.
        let (mut back, wrote, round, request) = {
            let mut runs = self.0.runs.lock().unwrap();
            claimable(&runs)?;
            let run = runs.get_mut(&id).expect("claimable");
            let round = run.round + 1;
            let back = SendingBack {
                pool: self,
                task: id.clone(),
                settled: run.settled.take(),
                reported: run.reported,
                workspace: run.workspace.clone(),
                aside: Arc::default(),
            };
            // An ACP agent's report that is still there may be older than the last round's.
            let wrote = run.reported.unwrap_or(run.round);
            let request = self.request(&run.brief, id.clone(), run.workspace.clone(), round);
            (back, wrote, round, request)
        };
        // The report is moved aside on a blocking thread. If this send-back goes first, the move
        // puts it back itself (`Aside`).
        let (pool, aside, task_id, workspace) = (self.clone(), back.aside.clone(), id.clone(), back.workspace.clone());
        blocking(move || {
            let moved = pool.set_report_aside(&task_id, workspace.as_deref(), wrote);
            let mut state = aside.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.finished = true;
            match (state.abandoned, moved, workspace) {
                (true, Some(moved), Some(workspace)) => pool.put_report_back(&task_id, &workspace, &moved),
                (true, ..) => {}
                (false, moved, _) => state.moved = moved,
            }
        })
        .await;
        let prompts = crate::prompt_book::PromptBook::new(&self.0.own.paths());
        let round_str = round.to_string();
        let max_str = max_rounds.to_string();
        let set_aside = back.aside();
        let last = set_aside.as_deref().map(|aside| format!("; your last report is now {aside}")).unwrap_or_default();
        let brief_ref = back.workspace.as_deref().map(|w| format!(" ({w}/brief.md{last})")).unwrap_or_default();
        let text = prompts.render(
            "worker-review-feedback",
            &[
                ("round", &round_str),
                ("max_rounds", &max_str),
                ("critique", critique.trim()),
                ("brief_ref", &brief_ref),
            ],
        );
        // From here the run can settle, which waits for this lock. (It is taken after `back` was
        // made, so it is let go before `back` puts anything back.)
        let mut runs = self.0.runs.lock().unwrap();
        let run = runs.get_mut(&id).ok_or_else(|| format!("No task {task} here."))?;
        // A new round must still be allowed here and able to use its executor on the task's device.
        run.worker.check_review_host().map_err(|reason| format!("Task {id} cannot continue: {reason}"))?;
        let executor = run.worker.executor();
        let settings = self.0.own.settings_now().tasks;
        if !settings.order(&run.brief.runner)?.contains(&executor) {
            return Err(format!("Task {id} cannot continue: {} is outside the current worker policy", executor.name()));
        }
        if let WorkerRunner::Acp(name) = &executor {
            self.reachable(&run.brief, &settings, name)
                .map_err(|reason| format!("Task {id} cannot continue: {reason}"))?;
        }
        let pulse = run.worker.start_in_slot(&text, source, cause, request, Some(slot))?;
        (run.pulse, run.round) = (pulse.clone(), round);
        if set_aside.is_some() {
            run.reported = None;
        }
        back.settled = None;
        Ok((round, pulse))
    }

    /// Whether a task other than `task` that goes with it (serves the same goal, or was started
    /// by the same activation) is working.
    pub fn siblings_working(&self, task: &str, brief: &TaskBrief) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
        self.0.runs.lock().unwrap().iter().any(|(id, run)| {
            id.0 != task
                && run.settled.is_none()
                && (same(&run.brief.goal, &brief.goal)
                    || same(&run.brief.spawned_by_activation, &brief.spawned_by_activation))
        })
    }

    /// Whether a working task that goes with `task` (as for `siblings_working`) showed progress
    /// (began, or started, printed from, or ended a tool call) within `within`.
    pub fn siblings_active_recently(&self, task: &str, brief: &TaskBrief, within: std::time::Duration) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
        self.0.runs.lock().unwrap().iter().any(|(id, run)| {
            id.0 != task
                && run.settled.is_none()
                && (same(&run.brief.goal, &brief.goal)
                    || same(&run.brief.spawned_by_activation, &brief.spawned_by_activation))
                && run.worker.current().is_some_and(|info| info.last_progress.elapsed() <= within)
        })
    }

    /// A later round proves the Principal sent this one back, even if that later round has settled.
    pub fn continued_after(&self, task: &str, round: u32) -> bool {
        self.0.runs.lock().unwrap().get(&TaskId(task.to_string())).is_some_and(|run| run.round > round)
    }

    /// Accept this particular round once. A stale review cannot release or teach from its successor.
    pub fn accept_round(&self, task: &str, round: u32) {
        let id = TaskId(task.to_owned());
        let run = {
            let mut runs = self.0.runs.lock().unwrap();
            if !runs.get(&id).is_some_and(|r| r.round == round && r.settled.is_some()) {
                return;
            }
            runs.remove(&id).expect("checked under the same lock")
        };
        if let Some(settled) = run.settled.filter(|s| s.clean)
            && let Some(name) = run.brief.specialist
            && let Ok(specialist) = self.specialist(&name)
            && let Err(error) = specialist.record_experience(
                &id,
                round,
                &settled.status,
                &crate::shared::live_scrubber(&self.0.own.paths().home),
            )
        {
            self.warn(format!("{name}: could not update the experience log: {error}"));
        }
    }

    /// The principal is through with a task: its runtime beside the conversation's is let go.
    pub fn release(&self, task: &str, round: u32) {
        let mut runs = self.0.runs.lock().unwrap();
        let id = TaskId(task.to_string());
        if runs.get(&id).is_some_and(|run| run.round == round && run.settled.is_some()) {
            runs.remove(&id);
        }
    }
}

/// What `TaskPool::stop` did for a task the user cancelled (decision D221).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// Its run was told to stop; it ends cancelled.
    Stopping,
    /// Its round had ended, waiting for the Principal: let go, never sent back.
    LetGo,
    /// No run of it is here.
    NotHere,
}

/// A settling round's run, as its report is kept (`TaskPool::settling`).
struct Settling {
    brief: TaskBrief,
    workspace: Option<String>,
    round: u32,
    pulse: PulseId,
    runner: WorkerRunner,
    reported: Option<u32>,
}

/// What the principal is given to review when a task settles.
#[derive(Clone, Debug)]
pub struct Review {
    /// The task, in the pool and the ledger alike (decision D129).
    pub task: TaskId,
    /// The pulse that started the round that just ended.
    pub pulse: PulseId,
    pub brief: TaskBrief,
    pub workspace: Option<String>,
    /// Times it was sent back before this settlement.
    pub round: u32,
    pub settlement: Settlement,
}

/// A task in a few lines: its name, what it runs on (decision D144: the model and level, or the
/// coding agent and its session's model), and how it stands.
fn describe(id: &str, run: &Run) -> String {
    let on = match (run.worker.runs_on(), &run.worker.executor()) {
        (Some(on), WorkerRunner::Acp(_)) => format!(" (carried out by {on})"),
        (None, WorkerRunner::Acp(agent)) => format!(" (carried out by {agent})"),
        (Some(on), _) => format!(" (on {on})"),
        (None, _) => String::new(),
    };
    let head = format!("Task {id}: {}{on}", run.brief.name());
    let workspace = run.workspace.as_deref().map(|w| format!("\nWorkspace: {w}/")).unwrap_or_default();
    match &run.settled {
        Some(settled) => format!("{head}\nSettled ({}), waiting for review.{workspace}", settled.status),
        None => {
            let state = run.worker.current().map(|info| info.describe()).unwrap_or_else(|| "Starting.".into());
            let round = if run.round > 0 { format!(" (sent back {} time(s))", run.round) } else { String::new() };
            format!("{head}{round}\n{state}{workspace}")
        }
    }
}

fn list(runs: &BTreeMap<TaskId, Run>) -> String {
    if runs.is_empty() {
        return "No tasks are known here.".into();
    }
    let known: Vec<String> = runs.iter().map(|(id, run)| format!("{id} ({})", run.brief.name())).collect();
    format!("Known tasks: {}.", known.join(", "))
}

/// Why an ACP agent cannot carry a task out here.
#[derive(Debug)]
pub enum Unreachable {
    /// A runtime on a scripted test model starts no real agent.
    Scripted,
    Missing(String),
}

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unreachable::Scripted => write!(f, "a scripted test runtime starts no real agent"),
            Unreachable::Missing(why) => write!(f, "{why}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A quick lookup thinks at most `LEAN_THINKING` unless a level was chosen; a fast-lane task
    /// that says what counts as done carries a change and its check, and is not held down
    /// (decision D144).
    #[test]
    fn only_a_lookup_is_held_to_lean_thinking() {
        let lean = TaskBrief {
            instruction: "Look up the time in Tokyo.".into(),
            workspace: Some(false),
            review_policy: ReviewPolicy::Direct,
            ..Default::default()
        };
        assert_eq!(lean.run_thinking(), Some(RunThinking::AtMost(LEAN_THINKING)));
        let change = TaskBrief { done_when: "cargo test passes".into(), ..lean.clone() };
        assert!(change.is_lean());
        assert_eq!(change.run_thinking(), None, "the settings' level");
        let chosen = TaskBrief { thinking: Some(nypi_ai::ThinkingLevel::High), ..change };
        assert_eq!(chosen.run_thinking(), Some(RunThinking::Set(nypi_ai::ThinkingLevel::High)));
        let reviewed = TaskBrief { review_policy: ReviewPolicy::Immediate, ..lean };
        assert_eq!(reviewed.run_thinking(), None);
    }

    /// What a task runs on is in what chat's status and `inspect_task` read (decision D144):
    /// NyPi's own worker's model and level, while it works and once it settled.
    #[tokio::test]
    async fn a_task_says_what_it_runs_on_while_it_works_and_once_it_settled() {
        use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let hold = Arc::new(tokio::sync::Notify::new());
        let held = FauxResponse { steps: vec![FauxStep::Hold(hold.clone())], ..FauxResponse::text("Done: three.") };
        let faux = FauxProvider::new(vec![held]);
        crate::config::Settings::save_global(
            &crate::config::Paths { home: home.path().into() },
            &["tasks", "runnerOrder"],
            serde_json::json!(["native"]),
        )
        .unwrap();
        let runtime = Runtime::new(crate::runtime::RuntimeOptions {
            cwd: work.path().to_path_buf(),
            paths: Some(crate::config::Paths { home: home.path().to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: crate::runtime::SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        let (own, mut events) = crate::worker::spawn(runtime);
        let pool = TaskPool::new(own, 2, None);
        let brief = TaskBrief {
            instruction: "count the files".into(),
            title: "Count files".into(),
            workspace: Some(false),
            review_policy: ReviewPolicy::Direct,
            ..Default::default()
        };
        let started = pool.start(brief, PulseSource::module("test"), None).await.unwrap();
        // The lookup's level is set as its run begins.
        let working = loop {
            let described = pool.describe(None);
            if described.contains("thinking ") && pool.views()[0].runs_on.is_some() {
                break described;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        assert!(
            working.contains(&format!("Task {}: Count files (on faux/faux-1, thinking ", started.task)),
            "{working}"
        );
        let view = pool.views().remove(0);
        assert!(view.runs_on.as_deref().is_some_and(|on| on.starts_with("faux/faux-1, thinking ")), "{view:?}");
        hold.notify_one();
        let outcome = loop {
            if let crate::worker::WorkerEvent::Settled { outcome, .. } = events.recv().await.unwrap() {
                break outcome;
            }
        };
        pool.settled(&started.task, &outcome).unwrap();
        let settled = pool.describe(Some(&started.task.0));
        assert!(settled.contains("(on faux/faux-1, thinking ") && settled.contains("Settled ("), "{settled}");
        // Whether the pool holds a task is an answer of its own (decision D150): nobody reads
        // the sentence `describe` has for a task it does not hold.
        assert!(pool.doing(&started.task.0).is_some_and(|doing| doing.contains("Settled (")));
        assert_eq!(pool.doing("t-00000000"), None);
        assert!(pool.describe(Some("t-00000000")).starts_with("No task t-00000000 here."));
    }

    /// Decision D221: a task the user cancelled while it works is stopped through the pool, and
    /// its settlement is let go unreviewed; one cancelled while its ended round waits for the
    /// Principal is let go at once and never sent back.
    #[tokio::test]
    async fn a_cancelled_task_is_stopped_and_never_reviewed_or_sent_back() {
        use crate::ledger::{Ledger, TaskState};
        use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = crate::config::Paths { home: home.path().into() };
        let (hold, asked) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
        let faux = FauxProvider::answering({
            let (hold, asked) = (hold.clone(), asked.clone());
            move |ctx| {
                let asked_of = |message: &nypi_ai::Message| match message {
                    nypi_ai::Message::User(user) => nypi_ai::text_of(&user.content),
                    _ => String::new(),
                };
                Some(if ctx.messages.iter().any(|message| asked_of(message).contains("get blocked")) {
                    FauxResponse::text("Blocked: the user's API key is needed.")
                } else {
                    asked.notify_one();
                    FauxResponse { steps: vec![FauxStep::Hold(hold.clone())], ..FauxResponse::text("Done: three.") }
                })
            }
        });
        crate::config::Settings::save_global(&paths, &["tasks", "runnerOrder"], serde_json::json!(["native"])).unwrap();
        let runtime = Runtime::new(crate::runtime::RuntimeOptions {
            cwd: work.path().to_path_buf(),
            paths: Some(paths.clone()),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: crate::runtime::SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        let (own, mut events) = crate::worker::spawn(runtime);
        let pool = TaskPool::new(own, 2, None);
        let ledger = Ledger::new(paths.ledger());
        let brief = |instruction: &str| TaskBrief {
            instruction: instruction.into(),
            workspace: Some(false),
            review_policy: ReviewPolicy::Immediate,
            ..Default::default()
        };
        let mut settled = async |task: &TaskId| loop {
            if let crate::worker::WorkerEvent::Settled { task: Some(of), outcome, .. } = events.recv().await.unwrap()
                && &of == task
            {
                break outcome;
            }
        };

        let working = pool.start(brief("count the files"), PulseSource::module("test"), None).await.unwrap();
        asked.notified().await;
        assert!(ledger.cancel(&working.task).unwrap());
        assert_eq!(pool.stop(&working.task), Stop::Stopping);
        let outcome = settled(&working.task).await;
        assert!(pool.settled(&working.task, &outcome).is_none(), "a cancelled task is not reviewed");
        assert!(!pool.knows(&working.task));
        assert_eq!(ledger.get(&working.task).unwrap().state, TaskState::Cancelled);

        let waiting = pool.start(brief("get blocked"), PulseSource::module("test"), None).await.unwrap();
        let outcome = settled(&waiting.task).await;
        assert!(pool.settled(&waiting.task, &outcome).is_some(), "Blocked is reviewed");
        assert_eq!(ledger.get(&waiting.task).unwrap().state, TaskState::BlockedOnUser);
        assert!(ledger.cancel(&waiting.task).unwrap());
        assert_eq!(pool.stop(&waiting.task), Stop::LetGo);
        let sent = pool.continue_task(&waiting.task.0, "try again", 3, PulseSource::module("test"), None).await;
        assert!(sent.unwrap_err().contains("cancelled"));
        assert_eq!(ledger.get(&waiting.task).unwrap().state, TaskState::Cancelled);
        assert_eq!(pool.stop(&TaskId("t-00000000".into())), Stop::NotHere);
    }

    /// Starts and send-backs contend for one permit. Cancelling a queued send-back restores its
    /// claim; unwinding a prepared round releases the permit for the next waiter.
    #[tokio::test]
    async fn starts_and_send_backs_share_capacity_even_on_cancel_and_unwind() {
        use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
        let home = tempfile::tempdir().unwrap();
        let hold = Arc::new(tokio::sync::Notify::new());
        let faux = FauxProvider::new(vec![
            FauxResponse::text("Done: first."),
            FauxResponse { steps: vec![FauxStep::Hold(hold)], ..FauxResponse::text("Done: second.") },
            FauxResponse::text("Done: revised."),
        ]);
        crate::config::Settings::save_global(
            &crate::config::Paths { home: home.path().into() },
            &["tasks", "runnerOrder"],
            serde_json::json!(["native"]),
        )
        .unwrap();
        let runtime = Runtime::new(crate::runtime::RuntimeOptions {
            cwd: home.path().into(),
            paths: Some(crate::config::Paths { home: home.path().into() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: crate::runtime::SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        let (own, mut events) = crate::worker::spawn(runtime);
        let pool = TaskPool::new(own, 1, None);
        let brief = TaskBrief { instruction: "count".into(), workspace: Some(false), ..Default::default() };
        let source = || PulseSource::module("test");
        let first = pool.start(brief.clone(), source(), None).await.unwrap();
        while let Some(event) = events.recv().await {
            if let crate::worker::WorkerEvent::Settled { outcome, .. } = event {
                pool.settled(&first.task, &outcome).unwrap();
                break;
            }
        }
        let second = pool.start(brief, source(), None).await.unwrap();
        let resume = || pool.continue_task(&first.task.0, "recount", 2, source(), None);
        {
            let mut queued = Box::pin(resume());
            assert!(futures::poll!(queued.as_mut()).is_pending());
            assert_eq!(pool.0.slots.available_permits(), 0);
        }
        let mut queued = Box::pin(resume());
        assert!(futures::poll!(queued.as_mut()).is_pending());
        // The scripted hold belongs to the second run; wait until it has consumed that response.
        while faux.requests().len() < 2 {
            tokio::task::yield_now().await;
        }
        pool.0.runs.lock().unwrap()[&second.task].worker.abort();
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(5), queued).await.unwrap().unwrap().0, 1);
        // A dropped reservation, including one unwound by a preparation failure, is reusable.
        let guard = pool.slot().await;
        assert!(
            tokio::spawn(async move {
                let _guard = guard;
                panic!("simulated worker panic");
            })
            .await
            .unwrap_err()
            .is_panic()
        );
        assert_eq!(pool.0.slots.available_permits(), 1);
    }

    /// The Principal's wait for a slot (P1-12): a cancelled call gives up at once, even when a slot
    /// is free; a full pool answers within its bound; and a send-back that waited takes nothing
    /// of the task until it holds a slot, so a stop meanwhile wins and the round stays settled.
    #[tokio::test]
    async fn a_principal_waiting_for_a_slot_gives_up_cleanly() {
        use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
        let home = tempfile::tempdir().unwrap();
        let faux = FauxProvider::new(vec![
            FauxResponse::text("Done: first."),
            FauxResponse { steps: vec![FauxStep::Hold(Arc::default())], ..FauxResponse::text("Done: second.") },
        ]);
        crate::config::Settings::save_global(
            &crate::config::Paths { home: home.path().into() },
            &["tasks", "runnerOrder"],
            serde_json::json!(["native"]),
        )
        .unwrap();
        let runtime = Runtime::new(crate::runtime::RuntimeOptions {
            cwd: home.path().into(),
            paths: Some(crate::config::Paths { home: home.path().into() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: crate::runtime::SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        let (own, mut events) = crate::worker::spawn(runtime);
        let pool = TaskPool::new(own, 1, None);
        let brief = TaskBrief { instruction: "count".into(), workspace: Some(false), ..Default::default() };
        let source = || PulseSource::module("test");
        let cancelled = tokio_util::sync::CancellationToken::new();
        cancelled.cancel();
        let given_up = Admission { cancel: Some(cancelled.clone()), within: None };

        // A free slot, but the call was already stopped: nothing starts.
        let refused = pool.start_within(brief.clone(), source(), None, &given_up).await.unwrap_err();
        assert!(refused.starts_with("Cancelled while waiting"), "{refused}");
        assert!(pool.views().is_empty());
        assert_eq!(pool.0.slots.available_permits(), 1);

        let first = pool.start(brief.clone(), source(), None).await.unwrap();
        while let Some(event) = events.recv().await {
            if let crate::worker::WorkerEvent::Settled { outcome, .. } = event {
                // Settled off the async threads, as `settled` does it: the round it ended.
                assert_eq!(pool.settled_async(&first.task, &outcome).await.unwrap().round, 0);
                break;
            }
        }
        let second = pool.start(brief.clone(), source(), None).await.unwrap();
        assert_eq!(pool.0.slots.available_permits(), 0);

        let refused = pool.start_within(brief.clone(), source(), None, &given_up).await.unwrap_err();
        assert!(refused.starts_with("Cancelled while waiting"), "{refused}");
        let bounded = Admission { cancel: None, within: Some(std::time::Duration::from_millis(50)) };
        let refused = pool.start_within(brief, source(), None, &bounded).await.unwrap_err();
        assert!(refused.starts_with("All task slots are in use"), "{refused}");
        let refused =
            pool.continue_task_within(&first.task.0, "recount", 2, source(), None, &bounded).await.unwrap_err();
        assert!(refused.starts_with("All task slots are in use"), "{refused}");
        assert_eq!(pool.views().len(), 2);
        let view = pool.views().into_iter().find(|view| view.task == first.task.0).unwrap();
        assert_eq!((view.round, view.settled.is_some()), (0, true), "a send-back that waited took nothing");

        // A stop while the send-back waits wins: once a slot comes free, there is no task to send.
        let waiting = Admission::principal(tokio_util::sync::CancellationToken::new());
        let mut queued = Box::pin(pool.continue_task_within(&first.task.0, "recount", 2, source(), None, &waiting));
        assert!(futures::poll!(queued.as_mut()).is_pending());
        assert!(matches!(pool.stop(&first.task), Stop::LetGo));
        while faux.requests().len() < 2 {
            tokio::task::yield_now().await;
        }
        pool.0.runs.lock().unwrap()[&second.task].worker.abort();
        let refused = tokio::time::timeout(std::time::Duration::from_secs(5), queued).await.unwrap().unwrap_err();
        assert!(refused.starts_with("No task"), "{refused}");
        assert_eq!(pool.0.slots.available_permits(), 1);
    }

    /// A send-back whose round cannot start leaves the task as it was: settled, with its report
    /// under its own name (decision D135).
    #[tokio::test]
    async fn a_send_back_that_cannot_start_puts_the_report_and_the_settlement_back() {
        use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let held = FauxResponse { steps: vec![FauxStep::Hold(Arc::default())], ..FauxResponse::text("") };
        let faux = FauxProvider::new(vec![FauxResponse::text("Done: counted."), held]);
        crate::config::Settings::save_global(
            &crate::config::Paths { home: home.path().into() },
            &["tasks", "runnerOrder"],
            serde_json::json!(["native"]),
        )
        .unwrap();
        let runtime = Runtime::new(crate::runtime::RuntimeOptions {
            cwd: work.path().to_path_buf(),
            paths: Some(crate::config::Paths { home: home.path().to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: crate::runtime::SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        let vault = runtime.vault().cloned().unwrap();
        let (own, mut events) = crate::worker::spawn(runtime);
        let pool = TaskPool::new(own, 2, Some(vault.clone()));
        let brief = TaskBrief { instruction: "count".into(), workspace: Some(true), ..Default::default() };
        let source = || PulseSource::module("test");
        let started = pool.start(brief, source(), None).await.unwrap();
        let outcome = loop {
            if let crate::worker::WorkerEvent::Settled { outcome, .. } = events.recv().await.unwrap() {
                break outcome;
            }
        };
        pool.settled(&started.task, &outcome).unwrap();
        let folder = started.workspace.unwrap();
        let report = format!("{folder}/{}", crate::evidence::REPORT_FILE);
        vault.write(&report, "Three.", nypi_vault::vault::WriteMode::Replace).unwrap();

        let worker = pool.0.runs.lock().unwrap()[&started.task].worker.clone();
        worker.start("something else", source(), None).unwrap();
        let refused = pool.continue_task(&started.task.0, "count again", 2, source(), None).await.unwrap_err();
        assert!(refused.contains("busy"), "{refused}");
        assert_eq!(vault.read(&report).unwrap(), "Three.");
        assert!(vault.read(&format!("{folder}/report.round-0.md")).is_err());
        let view = pool.views().remove(0);
        assert_eq!((view.round, view.settled), (0, Some(StatusKind::Done)));
        worker.abort();
    }
}
