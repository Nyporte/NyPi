//! The task pool (decision D78): the background tasks of one conversation, several at a time.
//! The principal hands a task over as a brief: what to do, what counts as done, and where to
//! stop. A brief that asks for one (`workspace`), or says what counts as done without declining
//! one, gets a workspace in the vault (`10-workspaces/YYMMDD-<slug>/` with `brief.md` and
//! `findings.md`), which the working agent sees on every turn, so its notes outlive any
//! compaction; a quick lookup gets none and leaves nothing in the vault (decision D105).
//!
//! A task the Principal starts always gets a runtime of its own beside the conversation's (the
//! same home, folder, model, and tools; a new session and a bus thread of its own, decision
//! D104), so it begins with a clean transcript and the conversation's own session never moves
//! under chat. Other callers' first task runs in the conversation's own worker, which keeps the
//! conversation's working context, and one started while that is busy goes beside it; up to
//! `tasks.maxConcurrent` work at once. A task that settled stays in the pool until the
//! principal has reviewed it, so a report that falls short can be sent back to the agent that
//! wrote it, with its context intact (`continue_task`).
//!
//! A brief may be a topic (decision D82): a one-line anchor, with what the user said in the
//! conversation attached verbatim by the harness instead of retold by the principal. A worker
//! may still add what counts as done to the workspace's `brief.md`, and the principal reviews
//! against the brief as it reads then. A runtime beside the conversation's
//! connects its MCP servers in its own task, so starting a task never waits on them; and the
//! conversation's own worker begins a fresh session when a task is for another place than its
//! last one, so one project's transcript does not lead the next astray.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::config::{TaskSettings, WorkerRunner};
use crate::ledger::{self, TaskId};
use crate::place::Focus;
use crate::pulse::{Delivery, PulseId, PulseSource};
use crate::runtime::{RunOutcome, Runtime};
use crate::status::{RunStatus, StatusKind};
use crate::worker::{RunSetup, WorkerEvent, WorkerHandle};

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
    /// leaves it to `tasks.defaultRunner`.
    #[serde(skip_serializing_if = "WorkerRunner::is_auto")]
    pub runner: WorkerRunner,
    /// The thinking level the Principal chose for a NyPi worker's run of it (decision D113);
    /// the settings' level without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<nypi_ai::ThinkingLevel>,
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
    fn is_immediate(&self) -> bool {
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
    /// A quick lookup (decision D113): no workspace, and its Done answer goes to the user with
    /// no review.
    pub fn is_lean(&self) -> bool {
        self.review_policy == ReviewPolicy::Direct && self.workspace == Some(false)
    }

    /// What a run of this task starts with besides its text.
    fn run_setup(&self, id: TaskId, workspace: Option<String>) -> RunSetup {
        RunSetup {
            id: Some(id),
            workspace,
            focus: self.place.clone(),
            fresh_session: false,
            goal: self.goal.clone(),
            activation: self.spawned_by_activation.clone(),
            trace_id: self.trace_id.clone(),
            thinking: self.thinking,
            lean: self.is_lean(),
            title: Some(self.name()),
            origin: None,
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

    /// The task as the working agent is given it.
    pub fn for_worker(&self, workspace: Option<&str>) -> String {
        let conv = crate::prompt_book::info("worker-brief-conversation").expect("registered").builtin_text();
        let ws = crate::prompt_book::info("worker-brief-workspace").expect("registered").builtin_text();
        self.render_for_worker(workspace, conv, ws)
    }

    /// `for_worker`, reading `worker-brief-conversation` and `worker-brief-workspace` through
    /// `prompts` for hot reload.
    pub fn for_worker_with(&self, workspace: Option<&str>, prompts: &crate::prompt_book::PromptBook) -> String {
        let conv = prompts.get("worker-brief-conversation");
        let ws = prompts.get("worker-brief-workspace");
        self.render_for_worker(workspace, &conv, &ws)
    }

    fn render_for_worker(&self, workspace: Option<&str>, conv_template: &str, ws_template: &str) -> String {
        let mut text = match (self.topic.trim(), self.instruction.trim()) {
            (topic, "") => format!("Topic: {topic}"),
            ("", instruction) => instruction.to_string(),
            (topic, instruction) => format!("Topic: {topic}\n\n{instruction}"),
        };
        if let Some(conversation) = self.conversation.as_deref().filter(|c| !c.trim().is_empty()) {
            let block = crate::prompt_book::render_template(conv_template, &[("conversation", conversation.trim())]);
            text.push_str(&format!("\n\n{block}"));
        }
        if !self.done_when.trim().is_empty() {
            text.push_str(&format!("\n\nDone when: {}", self.done_when.trim()));
        }
        if let Some(bounds) = self.bounds.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            text.push_str(&format!("\nStop before: {bounds}"));
        }
        if let Some(workspace) = workspace {
            let block = crate::prompt_book::render_template(ws_template, &[("workspace", workspace)]);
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
                Settlement { status: outcome.status.clone(), answer: outcome.answer.clone(), evidence }
            }
            Err(error) => Settlement {
                status: RunStatus { kind: StatusKind::Failed, text: error.clone(), synthesized: true },
                answer: String::new(),
                evidence: "The run ended in an error before it could report.".into(),
            },
        }
    }
}

enum Lane {
    /// The conversation's own worker.
    Own,
    /// A runtime of the task's own, beside it.
    Beside(WorkerHandle),
}

struct Run {
    brief: TaskBrief,
    /// What carries it out: `Native`, or the ACP agent by name.
    runner: WorkerRunner,
    workspace: Option<String>,
    lane: Lane,
    /// The ledger task of the run under way or last ended (a continuation is a task of its own).
    current: TaskId,
    /// Times the principal sent it back.
    round: u32,
    /// The pulse that started the run under way or last ended.
    pulse: PulseId,
    settled: Option<Settlement>,
}

/// What `start` gives back.
#[derive(Clone, Debug)]
pub struct Started {
    pub task: TaskId,
    pub workspace: Option<String>,
    pub pulse: PulseId,
    /// Whether it runs in a runtime of its own beside the conversation's worker.
    pub beside: bool,
    /// What carries it out: `Native`, or an ACP agent.
    pub runner: WorkerRunner,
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
    pub describe: String,
}

struct Inner {
    own: WorkerHandle,
    max: usize,
    vault: Option<Arc<nypi_vault::store::VaultStore>>,
    runs: Mutex<BTreeMap<String, Run>>,
    /// Where the last task the pool ran on the conversation's own worker worked; None before
    /// the first (what the worker held then is the conversation's own).
    own_place: Mutex<Option<Option<Focus>>>,
}

#[derive(Clone)]
pub struct TaskPool(Arc<Inner>);

impl TaskPool {
    /// The pool of the conversation whose own worker is `own`. `max` tasks run at once; `vault`
    /// is where workspaces are made, when the conversation has one.
    pub fn new(own: WorkerHandle, max: usize, vault: Option<Arc<nypi_vault::store::VaultStore>>) -> TaskPool {
        TaskPool(Arc::new(Inner { own, max: max.max(1), vault, runs: Mutex::default(), own_place: Mutex::default() }))
    }

    /// The conversation's own worker.
    pub fn own(&self) -> &WorkerHandle {
        &self.0.own
    }

    fn lane<'a>(&'a self, run: &'a Run) -> &'a WorkerHandle {
        match &run.lane {
            Lane::Own => &self.0.own,
            Lane::Beside(worker) => worker,
        }
    }

    /// Tasks working now.
    /// The approvals waiting for the user now (decision D114): the conversation's own worker's
    /// (no task) and each task's beside it, by the task's key.
    pub fn waiting_approvals(&self) -> Vec<(Option<String>, crate::inspector::ApprovalEvent)> {
        let mut waiting: Vec<_> = self.0.own.inspector().waiting_approvals().into_iter().map(|a| (None, a)).collect();
        let runs = self.0.runs.lock().unwrap();
        for (key, run) in runs.iter() {
            if let Lane::Beside(worker) = &run.lane {
                waiting.extend(worker.inspector().waiting_approvals().into_iter().map(|a| (Some(key.clone()), a)));
            }
        }
        waiting
    }

    pub fn running(&self) -> usize {
        let runs = self.0.runs.lock().unwrap();
        let tracked = runs.values().filter(|run| run.settled.is_none()).count();
        // The own worker may be on work the pool did not start (a schedule's prompt, a resume).
        let own_tracked = runs.values().any(|run| run.settled.is_none() && matches!(run.lane, Lane::Own));
        tracked + usize::from(self.0.own.current().is_some() && !own_tracked)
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
        while vault.vault().resolve(&path).is_ok_and(|resolved| resolved.exists()) {
            number += 1;
            path = format!("{base}-{number}");
        }
        vault
            .write(&format!("{path}/brief.md"), &brief.brief_note(task), nypi_vault::vault::WriteMode::Replace)
            .ok()?;
        vault.write(&format!("{path}/findings.md"), FINDINGS_START, nypi_vault::vault::WriteMode::Replace).ok()?;
        Some(path)
    }

    /// Hand a task over. It runs in the conversation's own worker when that is free, and
    /// otherwise in a runtime of its own beside it; refused when `tasks.maxConcurrent` are
    /// already working.
    pub async fn start(
        &self,
        brief: TaskBrief,
        source: PulseSource,
        cause: Option<PulseId>,
    ) -> Result<Started, String> {
        if brief.what().is_empty() {
            return Err("a task needs a topic or an instruction".into());
        }
        let working = self.running();
        if working >= self.0.max {
            return Err(format!(
                "{working} tasks are working, which is the limit (tasks.maxConcurrent). Wait for one to settle, \
                 steer one, or cancel one."
            ));
        }
        let task = ledger::new_task_id();
        let settings = self.0.own.settings_now().tasks;
        let mut runner = self.route(&brief, &settings)?;
        // A workspace is the principal's choice (decision D105); without one stated, a brief
        // that says what counts as done is worth one. A quick lookup leaves nothing in the vault.
        let worth = brief.workspace.unwrap_or(!brief.done_when.trim().is_empty());
        let workspace = if worth { self.provision(&brief, &task) } else { None };
        let prompts = crate::prompt_book::PromptBook::new(&self.0.own.paths());
        // An ACP agent is started and its session opened before the task is handed to it, so an
        // agent that cannot run leaves the task to NyPi's own worker before anything was done.
        let mut acp_worker = None;
        let mut fabric_note = None;
        if let WorkerRunner::Acp(agent) = &runner {
            match self.beside_acp(&task, agent, &brief).await {
                Ok((worker, note)) => {
                    fabric_note = note;
                    acp_worker = Some(worker);
                }
                Err(error) => {
                    let explicit = matches!(&brief.runner, WorkerRunner::Acp(_));
                    let fallback = settings.acp_agent(agent).is_none_or(|agent| agent.fallback_to_native);
                    if explicit && !fallback {
                        return Err(format!("The coding agent {agent} could not take the task: {error}"));
                    }
                    self.0.own.inspector().alert(crate::inspector::Alert::new(
                        crate::inspector::AlertLevel::Warning,
                        format!("{agent} could not take task {task} ({error}); NyPi's own worker carries it out"),
                    ));
                    runner = WorkerRunner::Native;
                }
            }
        }
        let text = match &runner {
            WorkerRunner::Acp(_) => self.envelope(&brief, workspace.as_deref(), fabric_note.as_deref(), &prompts),
            _ => brief.for_worker_with(workspace.as_deref(), &prompts),
        };
        let mut setup = brief.run_setup(task.clone(), workspace.clone());
        // The Principal's tasks are unrelated to one another and to the conversation: each starts
        // afresh beside it (decision D104), never inheriting another task's transcript.
        let own_free = brief.spawned_by_activation.is_none() && self.0.own.current().is_none();
        let (lane, pulse) = if let Some(worker) = acp_worker {
            let pulse = worker.start_with(&text, source, cause, setup)?;
            (Lane::Beside(worker), pulse)
        } else if own_free {
            // Another place than the last task's: what the worker held is another project's.
            let mut last = self.0.own_place.lock().unwrap();
            setup.fresh_session = last.as_ref().is_some_and(|before| *before != brief.place);
            *last = Some(brief.place.clone());
            drop(last);
            (Lane::Own, self.0.own.start_with(&text, source, cause, setup)?)
        } else {
            let worker = self.beside(&task).await?;
            let pulse = worker.start_with(&text, source, cause, setup)?;
            (Lane::Beside(worker), pulse)
        };
        let beside = matches!(lane, Lane::Beside(_));
        let run = Run {
            runner: runner.clone(),
            brief,
            workspace: workspace.clone(),
            lane,
            current: task.clone(),
            round: 0,
            pulse: pulse.clone(),
            settled: None,
        };
        self.0.runs.lock().unwrap().insert(task.0.clone(), run);
        Ok(Started { task, workspace, pulse, beside, runner })
    }

    /// What carries a task out (decision D109): NyPi's own worker for another device, else the
    /// brief's runner, else `tasks.defaultRunner`, when that agent can run here. An agent that
    /// cannot is passed over for NyPi's own worker, with a warning the first time, unless the
    /// brief named it and it is set not to fall back.
    fn route(&self, brief: &TaskBrief, settings: &TaskSettings) -> Result<WorkerRunner, String> {
        let wanted = match &brief.runner {
            WorkerRunner::Auto => settings.default_runner.clone(),
            named => named.clone(),
        };
        let WorkerRunner::Acp(agent) = wanted else { return Ok(WorkerRunner::Native) };
        let explicit = matches!(&brief.runner, WorkerRunner::Acp(_));
        let profile = settings.acp_agent(&agent);
        // A device decides what it hosts: the hub need not know the agent itself.
        let fallback = profile.is_none_or(|profile| profile.fallback_to_native);
        let named = brief.place.as_ref().and_then(|place| place.device.clone());
        // A device a runtime with no register of devices cannot reach by name is not this computer.
        if named.is_some() && !self.0.own.knows_devices() {
            return Ok(WorkerRunner::Native);
        }
        let remote = named.filter(|device| self.0.own.is_other_device(device));
        let reached = match (&remote, profile) {
            // A harness on another device (decision D110): as that device declares it.
            (Some(device), _) => self.0.own.acp_reachable_on(device, &agent),
            (None, Some(profile)) => self.0.own.acp_reachable(&agent, profile),
            (None, None) if explicit => {
                return Err(format!(
                    "No coding agent is named {agent}. The user's agents: {}; or use runner native.",
                    settings.acp_agent_names().join(", ")
                ));
            }
            (None, None) => return Ok(WorkerRunner::Native),
        };
        let at = remote.as_ref().map(|device| format!(" on {device}")).unwrap_or_default();
        match reached {
            Ok(()) => Ok(WorkerRunner::Acp(agent)),
            Err(why) if explicit && !fallback => Err(format!("The coding agent {agent}{at} cannot run: {why}")),
            Err(Unreachable::Scripted) => Ok(WorkerRunner::Native),
            Err(Unreachable::Missing(why)) => {
                warn_once(&format!("{agent}{at}"), || {
                    self.0.own.inspector().alert(crate::inspector::Alert::new(
                        crate::inspector::AlertLevel::Warning,
                        format!("Tasks run on NyPi's own worker: {why}"),
                    ));
                });
                Ok(WorkerRunner::Native)
            }
        }
    }

    /// The first prompt an ACP agent gets: the brief, how to work, and how to report
    /// (`worker-agy-envelope`). The vault is NyPi's: the agent reports in its reply, and the
    /// harness keeps that reply as the workspace's `report.md`.
    fn envelope(
        &self,
        brief: &TaskBrief,
        workspace: Option<&str>,
        fabric_note: Option<&str>,
        prompts: &crate::prompt_book::PromptBook,
    ) -> String {
        let text = brief.for_worker_with(None, prompts);
        let workspace_note = workspace
            .map(|w| {
                format!(
                    "- NyPi keeps this task's notes in its own workspace ({w}/), which you cannot write. Put \
                     your findings in your final reply; NyPi saves it there as report.md.\n"
                )
            })
            .unwrap_or_default();
        let goal_plan = brief
            .goal
            .as_deref()
            .and_then(|goal| crate::campaign::project_plan(&self.0.own.paths(), goal))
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

    /// A runtime of the task's own whose turns run in the ACP agent `agent`, its session open on
    /// the device the brief names; and what its brief says of the task's fabric.
    async fn beside_acp(
        &self,
        task: &TaskId,
        agent: &str,
        brief: &TaskBrief,
    ) -> Result<(WorkerHandle, Option<String>), String> {
        // Its runtime is fitted for the agent (decision D124): what the task's fabric offers,
        // the conversation's model catalog, and none of the hub's MCP servers (decision D111).
        let mut runtime = self.runtime_for(task, crate::runtime::Engine::Acp)?;
        runtime.set_focus(brief.place.clone());
        let acp = runtime.use_acp_agent(agent, Some(task))?;
        acp.connect().await?;
        let note = acp.fabric_note().map(str::to_string);
        Ok((self.spawn_beside(runtime, task), note))
    }

    /// A worker of the task's own: a runtime like the conversation's, asking the same approver
    /// and raising its alerts in the same place, its events passed on marked with the task.
    async fn beside(&self, task: &TaskId) -> Result<WorkerHandle, String> {
        let runtime = self.runtime_for(task, crate::runtime::Engine::Model)?;
        Ok(self.spawn_beside(runtime, task))
    }

    fn runtime_for(&self, task: &TaskId, engine: crate::runtime::Engine) -> Result<Runtime, String> {
        let own = &self.0.own;
        let options = crate::runtime::RuntimeOptions { engine, ..own.beside(&format!("task:{task}")) };
        let mut runtime =
            Runtime::new(options).map_err(|error| format!("a runtime for the task could not be made: {error:#}"))?;
        runtime.set_task_owner("worker");
        // Its runs come from where the conversation's do (the ledger's origin).
        runtime.set_origin(own.origin());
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
        // task's start, never the conversation that started it.
        let alerts = own.inspector().clone();
        let (worker, mut events) = crate::worker::spawn_then(runtime, move |runtime| {
            Box::pin(async move {
                for error in runtime.connect_mcp().await {
                    alerts.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, error));
                }
            })
        });
        let (out, key) = (own.events().clone(), task.0.clone());
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if out.send(WorkerEvent::Beside { task: key.clone(), event: Box::new(event) }).is_err() {
                    break;
                }
            }
        });
        worker
    }

    /// The task a call means: the one named, or the only one working when none is.
    fn find(&self, task: Option<&str>) -> Result<String, String> {
        let runs = self.0.runs.lock().unwrap();
        match task.map(str::trim).filter(|t| !t.is_empty()) {
            Some(task) if runs.contains_key(task) => Ok(task.to_string()),
            Some(task) => Err(format!("No task {task} here. {}", list(&runs))),
            None => {
                let working: Vec<&String> =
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
        let key = match self.find(task) {
            Ok(key) => key,
            Err(_) if task.is_none() && self.0.own.current().is_some() => {
                return Ok(("the running task".to_string(), self.0.own.clone()));
            }
            Err(error) => return Err(error),
        };
        let runs = self.0.runs.lock().unwrap();
        let run = runs.get(&key).ok_or("the task is gone")?;
        if run.settled.is_some() {
            return Err(format!("Task {key} has settled; use continue_task to send it back, or start a new one."));
        }
        Ok((key, self.lane(run).clone()))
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
        let key = match self.find(task) {
            Ok(key) => key,
            Err(error) if task.is_none() => {
                return if self.0.own.abort() { Ok("the running task".into()) } else { Err(error) };
            }
            Err(error) => return Err(error),
        };
        let runs = self.0.runs.lock().unwrap();
        let run = runs.get(&key).ok_or("the task is gone")?;
        if self.lane(run).abort() { Ok(key) } else { Err(format!("Task {key} is not working.")) }
    }

    /// Stop everything that works. Returns whether anything did.
    pub fn cancel_all(&self) -> bool {
        let runs = self.0.runs.lock().unwrap();
        let mut any = self.0.own.abort();
        for run in runs.values() {
            if let Lane::Beside(worker) = &run.lane {
                any |= worker.abort();
            }
        }
        any
    }

    /// What one task, or every task, is doing.
    pub fn describe(&self, task: Option<&str>) -> String {
        let runs = self.0.runs.lock().unwrap();
        if let Some(task) = task.map(str::trim).filter(|t| !t.is_empty()) {
            return match runs.get(task) {
                Some(run) => describe(task, run, self.lane(run)),
                None => format!("No task {task} here. {}", list(&runs)),
            };
        }
        let mut lines: Vec<String> = runs.iter().map(|(id, run)| describe(id, run, self.lane(run))).collect();
        let own_tracked = runs.values().any(|run| run.settled.is_none() && matches!(run.lane, Lane::Own));
        if !own_tracked && self.0.own.current().is_some() {
            lines.insert(0, self.0.own.describe());
        }
        if lines.is_empty() { "Idle.".into() } else { lines.join("\n\n") }
    }

    pub fn views(&self) -> Vec<TaskView> {
        let runs = self.0.runs.lock().unwrap();
        runs.iter()
            .map(|(id, run)| TaskView {
                task: id.clone(),
                name: run.brief.name(),
                goal: run.brief.goal.clone(),
                workspace: run.workspace.clone(),
                round: run.round,
                settled: run.settled.as_ref().map(|settled| settled.status.kind),
                describe: describe(id, run, self.lane(run)),
            })
            .collect()
    }

    /// The task whose run was recorded in the ledger as `ledger_task`, when the pool started it.
    /// The ledger task of `task`'s run under way or last ended (a round sent back is a ledger
    /// task of its own).
    pub fn ledger_task(&self, task: &str) -> Option<TaskId> {
        self.0.runs.lock().unwrap().get(task).map(|run| run.current.clone())
    }

    pub fn key_of(&self, ledger_task: &TaskId) -> Option<String> {
        let runs = self.0.runs.lock().unwrap();
        runs.iter().find(|(_, run)| run.current == *ledger_task).map(|(key, _)| key.clone())
    }

    /// The task running in the conversation's own worker, when the pool started it.
    pub fn own_task(&self) -> Option<String> {
        let runs = self.0.runs.lock().unwrap();
        runs.iter().find(|(_, run)| run.settled.is_none() && matches!(run.lane, Lane::Own)).map(|(key, _)| key.clone())
    }

    /// A task's run ended. Returns what the principal reviews: the brief, the workspace, the
    /// round, and how it came out. None for a task the pool does not know.
    pub fn settled(&self, task: &str, outcome: &Result<RunOutcome, String>) -> Option<Review> {
        let mut runs = self.0.runs.lock().unwrap();
        let run = runs.get_mut(task)?;
        let settlement = Settlement::of(outcome);
        run.settled = Some(settlement.clone());
        // An ACP agent cannot write the vault: its final reply is the workspace's report.
        if let (WorkerRunner::Acp(_), Some(workspace), Some(vault)) = (&run.runner, &run.workspace, &self.0.vault)
            && !settlement.answer.trim().is_empty()
        {
            let scrubber = crate::shared::live_scrubber(&self.0.own.paths().home);
            let path = format!("{workspace}/{}", crate::evidence::REPORT_FILE);
            let _ = vault.write(&path, &scrubber.scrub(&settlement.answer), nypi_vault::vault::WriteMode::Replace);
        }
        Some(Review {
            task: task.to_string(),
            ledger_task: run.current.clone(),
            brief: run.brief.clone(),
            workspace: run.workspace.clone(),
            round: run.round,
            pulse: run.pulse.clone(),
            settlement,
        })
    }

    /// Send a settled task back to the agent that reported on it, with what its report lacks.
    /// The run continues in the same runtime, so the agent still has what it learned; it is a
    /// new task in the ledger. Returns the round this makes, and the pulse that starts it.
    pub fn continue_task(
        &self,
        task: &str,
        critique: &str,
        max_rounds: u32,
        source: PulseSource,
        cause: Option<PulseId>,
    ) -> Result<(u32, PulseId), String> {
        let mut runs = self.0.runs.lock().unwrap();
        let Some(run) = runs.get_mut(task.trim()) else { return Err(format!("No task {task} here. {}", list(&runs))) };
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
        let round = run.round + 1;
        let next = ledger::new_task_id();
        let prompts = crate::prompt_book::PromptBook::new(&self.0.own.paths());
        let round_str = round.to_string();
        let max_str = max_rounds.to_string();
        let brief_ref = run.workspace.as_deref().map(|w| format!(" ({w}/brief.md)")).unwrap_or_default();
        let text = prompts.render(
            "worker-review-feedback",
            &[
                ("round", &round_str),
                ("max_rounds", &max_str),
                ("critique", critique.trim()),
                ("brief_ref", &brief_ref),
            ],
        );
        let setup = run.brief.run_setup(next.clone(), run.workspace.clone());
        let worker = match &run.lane {
            Lane::Own => &self.0.own,
            Lane::Beside(worker) => worker,
        };
        run.pulse = worker.start_with(&text, source, cause, setup)?;
        run.round = round;
        run.current = next;
        run.settled = None;
        Ok((round, run.pulse.clone()))
    }

    /// Whether a task other than `task` that goes with it (serves the same goal, or was started
    /// by the same activation) is working.
    pub fn siblings_working(&self, task: &str, brief: &TaskBrief) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
        self.0.runs.lock().unwrap().iter().any(|(id, run)| {
            id != task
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
            id != task
                && run.settled.is_none()
                && (same(&run.brief.goal, &brief.goal)
                    || same(&run.brief.spawned_by_activation, &brief.spawned_by_activation))
                && self.lane(run).current().is_some_and(|info| info.last_progress.elapsed() <= within)
        })
    }

    /// Whether the task is working (again): it was started, or sent back, and has not settled.
    pub fn is_working(&self, task: &str) -> bool {
        self.0.runs.lock().unwrap().get(task).is_some_and(|run| run.settled.is_none())
    }

    /// The principal is through with a task: its runtime beside the conversation's is let go.
    pub fn release(&self, task: &str) {
        let mut runs = self.0.runs.lock().unwrap();
        if runs.get(task).is_some_and(|run| run.settled.is_some()) {
            runs.remove(task);
        }
    }
}

/// What the principal is given to review when a task settles.
#[derive(Clone, Debug)]
pub struct Review {
    pub task: String,
    /// The ledger task of the run that just ended (`nypi tasks show` reads its report).
    pub ledger_task: TaskId,
    /// The pulse that started that run.
    pub pulse: PulseId,
    pub brief: TaskBrief,
    pub workspace: Option<String>,
    /// Times it was sent back before this settlement.
    pub round: u32,
    pub settlement: Settlement,
}

fn describe(id: &str, run: &Run, worker: &WorkerHandle) -> String {
    let by = match &run.runner {
        WorkerRunner::Acp(agent) => format!(" (carried out by {agent})"),
        _ => String::new(),
    };
    let head = format!("Task {id}: {}{by}", run.brief.name());
    let workspace = run.workspace.as_deref().map(|w| format!("\nWorkspace: {w}/")).unwrap_or_default();
    match &run.settled {
        Some(settled) => format!("{head}\nSettled ({}), waiting for review.{workspace}", settled.status),
        None => {
            let state = worker.current().map(|info| info.describe()).unwrap_or_else(|| "Starting.".into());
            let round = if run.round > 0 { format!(" (sent back {} time(s))", run.round) } else { String::new() };
            format!("{head}{round}\n{state}{workspace}")
        }
    }
}

fn list(runs: &BTreeMap<String, Run>) -> String {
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

/// Run `warn` the first time an agent is passed over in this process.
fn warn_once(agent: &str, warn: impl FnOnce()) {
    static WARNED: std::sync::OnceLock<Mutex<std::collections::BTreeSet<String>>> = std::sync::OnceLock::new();
    if WARNED.get_or_init(Mutex::default).lock().unwrap().insert(agent.to_string()) {
        warn();
    }
}
