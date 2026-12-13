//! Running: a prompt becomes a task, the agent loop runs with recall, retries, recovery and
//! compaction around it, the status line is enforced, and a reflection looks back afterwards.

use tokio_util::task::AbortOnDropHandle;

use super::active::ActiveRun;
use super::*;

/// Check the current policy immediately before a paid service on an admitted external driver.
pub(super) fn native_service_permitted(
    live: &crate::live_settings::LiveSettings,
    admitted: Option<&crate::config::WorkerRunner>,
) -> bool {
    use crate::config::WorkerRunner;
    match admitted {
        Some(WorkerRunner::Native) => true,
        Some(agent @ WorkerRunner::Acp(_)) => {
            live.settings().tasks.order(agent).is_ok_and(|order| order.contains(&WorkerRunner::Native))
        }
        _ => false,
    }
}

/// A new executor can take only a single untouched opening prompt. An incomplete tool call is
/// evidence too, even if the native loop never received a result or compacted past its old history.
fn untouched_worker_prompt(prior: Option<&[Message]>, added: &[Message]) -> bool {
    let Some(prior) = prior else { return false };
    let tool = |message: &Message| match message {
        Message::ToolResult(_) => true,
        Message::Assistant(reply) => reply.content.iter().any(|b| matches!(b, nypi_ai::ContentBlock::ToolCall { .. })),
        _ => false,
    };
    !prior.iter().any(|m| matches!(m, Message::User(_)) || tool(m))
        && added.iter().filter(|m| matches!(m, Message::User(_))).count() == 1
        && !added.iter().any(tool)
}

/// What one run is (decision D129): given to the run it shapes, and gone with it. Every field
/// left at its default leaves the runtime's own: its place, its thinking level, its channel as
/// the ledger's origin, and a task of its own.
#[derive(Clone, Debug, Default)]
pub struct RunRequest {
    /// Issued with the request, so an abort between admission and preparation reaches this run.
    pub cancel: Option<CancellationToken>,
    /// The id the run's task is recorded under, when whoever starts it has already named it.
    pub task: Option<TaskId>,
    /// A send-back round of `task` (decision D129): the task is in the ledger already, and this
    /// run is round `round` of it, under the same id.
    pub round: u32,
    /// The task's name in lists (decision D116); made from its text without one.
    pub title: Option<String>,
    /// The task's workspace in the vault, pinned into the prompt on every turn (decision D78).
    pub workspace: Option<String>,
    /// Where the run works, when not at the runtime's own place (decision D79).
    pub focus: Option<crate::place::Focus>,
    /// The goal the task serves, and the Principal's activation that started it (D85).
    pub goal: Option<String>,
    pub activation: Option<String>,
    /// The causal trace the task is of (decision D121).
    pub trace_id: Option<String>,
    /// When the Principal reviews the task (decision D87), kept in its record (decision D135).
    pub review_policy: crate::task_pool::ReviewPolicy,
    /// How the run sets its thinking level (decision D113).
    pub thinking: Option<RunThinking>,
    /// Where the run comes from in the ledger (a fired schedule's `timer`), when it is not the
    /// runtime's own front end.
    pub origin: Option<String>,
    /// The initial task brief, rendered for a later allowed executor if the first prompt fails cleanly.
    pub executor_brief: Option<Box<crate::task_pool::TaskBrief>>,
    /// What the user attached to the request the run carries out (decision D141): put on its
    /// opening prompt, for NyPi's own loop and an ACP agent alike.
    pub attachments: Vec<crate::attachments::UserAttachment>,
}

/// How one task's run sets its thinking level, for that run only (decision D113).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunThinking {
    /// The level the Principal chose for the task.
    Set(ThinkingLevel),
    /// At most this level: a quick lookup whose answer goes to the user unreviewed, for which no
    /// level was chosen. A level already lower is kept.
    AtMost(ThinkingLevel),
}

impl Runtime {
    /// Run one user prompt to completion, persisting and auditing every message.
    pub async fn prompt(&mut self, text: &str, sink: &RuntimeSink) -> anyhow::Result<RunOutcome> {
        self.prompt_message(Message::user_text(text), sink).await
    }

    pub async fn prompt_message(&mut self, message: Message, sink: &RuntimeSink) -> anyhow::Result<RunOutcome> {
        let pulse = self.bus.publish(
            PulseSource::user(&self.channel),
            None,
            PulsePayload::UserMessage { delivery: Delivery::Prompt, text: message_text(&message) },
        );
        self.prompt_caused(message, pulse, RunRequest::default(), sink).await
    }

    /// Run a prompt whose pulse the caller already published (a module delegating to this
    /// runtime), as `request` says.
    pub async fn prompt_caused(
        &mut self,
        message: Message,
        pulse: PulseId,
        request: RunRequest,
        sink: &RuntimeSink,
    ) -> anyhow::Result<RunOutcome> {
        let text = message_text(&message);
        let mut message = message;
        let attachments = request.attachments.clone();
        let (mut run, scope) = ActiveRun::begin(self, request, &text);
        // Acceptance covers preparation too: memory lookup can call an embedding provider.
        let task = run.begin_task(&text, &pulse, sink).context("could not record the task in the ledger")?;
        run.inspector.set_cause(Some(pulse.clone()));
        run.of_task(task);
        // What the user attached goes with the opening prompt (decision D141), for NyPi's own loop
        // and an ACP agent alike: where the run works on this computer, with the files' places.
        if !attachments.is_empty() {
            run.attach(&mut message, &attachments, scope.focus.as_ref());
        }
        // An ACP agent is given its brief whole: no memories are added to it (D111).
        if matches!(run.driver, Driver::Model) {
            run.open_valve(&mut message, &text, &pulse).await;
        }
        let outcome = run.run_prompt(Some(message), &pulse, &scope, sink).await;
        // An image was for the turn it came with: a round sent back, or a compaction, does not
        // carry it again (its label stays).
        if !attachments.is_empty() {
            crate::attachments::strip_images(&mut run.agent.messages);
        }
        let outcome = run.settle(outcome, sink);
        let origin = run.inspector.service_origin();
        drop(run);
        if let Ok(outcome) = &outcome {
            self.reflect_on(&text, outcome, origin);
        }
        if let Some(portrait) = &self.portrait {
            portrait.after_turn();
        }
        outcome
    }

    /// Put `attachments` on `message` (decision D141). A run on another device is told vault paths
    /// only: a path of this computer means nothing there.
    pub(super) fn attach(
        &self,
        message: &mut Message,
        attachments: &[crate::attachments::UserAttachment],
        focus: Option<&crate::place::Focus>,
    ) {
        let here = self.place.here_name();
        let local =
            focus.and_then(|focus| focus.device.as_deref()).is_none_or(|device| here.as_deref() == Some(device));
        let prompts = crate::prompt_book::PromptBook::new(&self.paths);
        let vault_root = self.paths.vault();
        let scrubber = crate::shared::live_scrubber(&self.paths.home);
        let how =
            crate::attachments::Materialize { vault_root: &vault_root, local, scrubber: &scrubber, prompts: &prompts };
        crate::attachments::materialize(attachments, &how).onto(message);
    }

    /// Take up `request` as the run under way, and begin its abort scope: an abort from now on
    /// stops whatever prepares the run (a compaction) and the run itself.
    pub(super) fn begin_run(&mut self, request: RunRequest, asked: &str) -> RunScope {
        let focus = self.place.focus_of(request.focus.clone());
        let cancel = self.agent.handle().use_scope(request.cancel.clone().unwrap_or_default());
        let request = RunRequest { focus: focus.clone(), ..request };
        *self.run.lock().unwrap() = RunState { request, asked: asked.to_string(), ..Default::default() };
        // What the approval reviewer reads as the task the user wants (decision D109), for this
        // run alone, a resumed one included (decision D131).
        let context: String = asked.chars().take(4000).collect();
        self.inspector.set_task_context(&context);
        RunScope { cancel, focus }
    }

    /// The run is over: nothing of its request is left for the next, nor its prompt for an
    /// approval asked outside any run.
    pub(super) fn end_run(&mut self) {
        // Also after a panic that left the lock poisoned (`ActiveRun`).
        *self.run.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = RunState::default();
        self.inspector.set_task_context("");
    }

    /// The portrait keeper, for a conversational module in front of this runtime (chat).
    pub fn portrait(&self) -> Option<Arc<crate::portrait::PortraitKeeper>> {
        self.portrait.clone()
    }

    /// The memory valve, for a conversational module in front of this runtime (chat).
    pub fn valve(&self) -> Option<crate::valve::MemoryValve> {
        self.valve.clone()
    }

    /// Let the memory valve attach what bears on `text` (decision D32), and publish its decision.
    async fn open_valve(&mut self, message: &mut Message, text: &str, pulse: &PulseId) {
        let Some(valve) = &self.valve else { return };
        let Some(decision) = valve.consider(text, &self.agent.messages).await else { return };
        crate::valve::attach(message, &decision);
        self.bus.publish(PulseSource::module("memory"), Some(pulse.clone()), PulsePayload::MemoryValve { decision });
    }

    /// Look back on a finished task in the background when it is likely to teach something
    /// (principle A8). The run's answer never waits for it.
    pub(super) fn reflect_on(&mut self, goal: &str, outcome: &RunOutcome, origin: crate::inspector::ServiceOrigin) {
        // A harness-only worker must not spend native tokens on a post-run reflection either.
        let admitted = self.admitted_service_runner();
        if !native_service_permitted(&self.live_settings, admitted.as_ref()) {
            return;
        }
        let Some(task) = outcome.task.clone() else { return };
        let review = crate::reflection::RunReview {
            task: &task,
            goal,
            status: &outcome.status,
            answer: &outcome.answer,
            messages: &outcome.new_messages,
        };
        let settings = &self.settings.reflection;
        // Scripted test models reflect only when asked: a reflection would eat the next scripted reply.
        let scripted = self.agent.config.model.api == nypi_ai::Api::Faux;
        if !crate::reflection::qualifies(settings, &review)
            || (scripted && settings.mode != crate::reflection::ReflectionMode::Always)
        {
            return;
        }
        let model = settings
            .model
            .as_deref()
            .and_then(|r| self.registry.find(r).cloned())
            .unwrap_or_else(|| self.agent.config.model.clone());
        let api_key = if model == self.agent.config.model {
            self.agent.config.api_key.clone()
        } else {
            resolve_model_key(&model, &self.paths.auth())
        };
        let agent_name = self.settings.agent_name.clone();
        let self_prompt = std::fs::read_to_string(self.paths.self_prompt(&agent_name)).unwrap_or_default();
        // The user's versions of the look back's prompts, when they saved some (decision D106).
        let book = crate::prompt_book::PromptBook::new(&self.paths);
        let prompt = crate::reflection::build_prompt(
            &review,
            &self_prompt,
            &book.get("reflection"),
            &crate::shared::live_scrubber(&self.paths.home),
        );
        let system = book.get("reflection-system");
        let (stream_fn, paths, inspector, goal) =
            (self.agent.config.stream_fn.clone(), self.paths.clone(), self.inspector.clone(), goal.to_string());
        let retry = self.settings.retry.clone();
        let live = self.live_settings.clone();
        self.reflections.add(tokio::spawn(async move {
            let permitted = || native_service_permitted(&live, admitted.as_ref());
            let reflection = match crate::reflection::reflect(
                &model,
                inspector
                    .metered(crate::oneshot::ModelService::Reflection, &stream_fn, origin)
                    .while_permitted(&permitted),
                api_key,
                &system,
                prompt,
                &retry,
                CancellationToken::new(),
            )
            .await
            {
                Ok(reflection) => reflection,
                Err(error) => {
                    inspector.record("reflection", json!({ "task": task, "error": format!("{error:#}") }));
                    return None;
                }
            };
            match crate::reflection::apply(&paths, &agent_name, &task, &goal, &reflection).await {
                Ok(applied) => {
                    inspector
                        .record("reflection", json!({ "task": task, "reflection": reflection, "applied": applied }));
                    applied.summary(&task)
                }
                Err(error) => {
                    inspector.alert(Alert::new(
                        AlertLevel::Warning,
                        format!("Could not save the reflection on {task}: {error:#}"),
                    ));
                    None
                }
            }
        }));
    }

    /// Summaries of reflections that have finished, without waiting for the others: this runtime's
    /// own, and those on tasks of the runtimes beside it (`Reflections`).
    pub fn finished_reflections(&mut self) -> Vec<String> {
        self.reflections.finished()
    }

    /// Wait up to `limit` for running reflections (a process about to exit).
    pub async fn wait_reflections(&mut self, limit: std::time::Duration) -> Vec<String> {
        let mut summaries = Vec::new();
        let deadline = tokio::time::Instant::now() + limit;
        // A portrait pass on the last messages is background work of the same kind.
        if let Some(portrait) = &self.portrait {
            portrait.wait(limit).await;
        }
        for handle in self.reflections.take() {
            if let Ok(Ok(Some(summary))) = tokio::time::timeout_at(deadline, handle).await {
                summaries.push(summary);
            }
        }
        summaries
    }

    /// Run a front end's job as `request` says: a prompt, or the resumption of an interrupted
    /// task (which goes on as its own record says).
    pub async fn run_job(&mut self, job: &Job, request: RunRequest, sink: &RuntimeSink) -> anyhow::Result<RunOutcome> {
        match job {
            Job::Prompt(text) => {
                let message = Message::user_text(text);
                let pulse = self.bus.publish(
                    PulseSource::user(&self.channel),
                    None,
                    PulsePayload::UserMessage { delivery: Delivery::Prompt, text: text.clone() },
                );
                self.prompt_caused(message, pulse, request, sink).await
            }
            Job::Resume(task) => self.resume_in_scope(task, request.cancel.unwrap_or_default(), sink).await,
            Job::Sourced { text, source, cause } => {
                let pulse = self.bus.publish(
                    source.clone(),
                    cause.clone(),
                    PulsePayload::UserMessage { delivery: Delivery::Prompt, text: text.clone() },
                );
                self.prompt_caused(Message::user_text(text), pulse, request, sink).await
            }
        }
    }

    pub(super) async fn run_prompt(
        &mut self,
        message: Option<Message>,
        pulse: &PulseId,
        scope: &RunScope,
        sink: &RuntimeSink,
    ) -> anyhow::Result<RunOutcome> {
        // An ACP agent (decision D109) holds its own prompt, tools, and context: what only a
        // model NyPi prompts itself needs is skipped for it (decision D111).
        self.prepare_driver(scope, sink).await?;
        let mut new_messages = self.run_agent(message, scope, sink).await?;
        if matches!(self.driver, Driver::Model)
            && let Some(recovery) = self.recovery_for(&new_messages)
        {
            new_messages.extend(self.recover(recovery, scope, sink).await?);
        }
        let main_answer = last_text(&new_messages);
        let mut answer = main_answer.clone();
        let mut status = last_assistant(&new_messages)
            .filter(|a| a.stop_reason == StopReason::Stop)
            .and_then(|a| status::parse(&a.text()));
        if status.is_none()
            && self.settings.enforce_status_line
            && last_assistant(&new_messages).is_some_and(|a| a.stop_reason == StopReason::Stop)
        {
            self.inspector.record("harness", json!({ "statusNudge": true }));
            let nudge = Message::user_text(crate::prompt_book::PromptBook::new(&self.paths).get("status-nudge"));
            let nudged = self.run_agent(Some(nudge), scope, sink).await?;
            if let Some(reply) = last_assistant(&nudged).filter(|a| a.stop_reason == StopReason::Stop) {
                status = status::parse(&reply.text());
                let reply = reply.text();
                if !reply.trim().is_empty() {
                    answer = if main_answer.trim().is_empty() { reply } else { format!("{main_answer}\n\n{reply}") };
                }
            }
            new_messages.extend(nudged);
        }
        // Continuing is a promise, and the turn that made it is over (decision D59): it stands
        // only with a schedule set during this run to bring the agent back. Otherwise the agent
        // is told to go on, a bounded number of times, and then the user is told it is stuck.
        let mut nudges = 0;
        while let Some(promise) = status.clone().filter(|s| s.kind == status::StatusKind::Continuing) {
            if self.settings.max_continuations == 0 || !self.continuations().is_empty() {
                break;
            }
            if nudges == self.settings.max_continuations {
                let unkept = status::unkept_promise(&promise, nudges);
                self.raise(sink, Alert::new(AlertLevel::Warning, format!("{unkept}")));
                status = Some(unkept);
                break;
            }
            nudges += 1;
            self.inspector.record("harness", json!({ "continueNudge": nudges, "promise": &promise.text }));
            let prompts = crate::prompt_book::PromptBook::new(&self.paths);
            let nudge = Message::user_text(status::continue_nudge(&prompts, self.can_schedule()));
            let continued = self.run_agent(Some(nudge), scope, sink).await?;
            let reply = last_assistant(&continued).cloned();
            new_messages.extend(continued);
            match reply {
                Some(reply) if reply.stop_reason == StopReason::Stop => {
                    let text = last_text(&new_messages);
                    if !text.trim().is_empty() && !answer.ends_with(text.trim_end()) {
                        answer = format!("{}\n\n{text}", answer.trim_end());
                    }
                    // A reply without a status line leaves the promise standing, to be asked again.
                    status = status::parse(&reply.text()).or(Some(promise));
                }
                // An error, an abort, or a cut-off reply: the stop reason says how the run ended.
                _ => status = None,
            }
        }
        // A task with a workspace ends with its dossier (decision D87): once, a Done or Blocked
        // without a report.md that cites what the run did is sent back to write it.
        if let Some(nudge) = self.report_missing(status.as_ref(), &new_messages) {
            self.inspector.record("harness", json!({ "reportNudge": true }));
            let written = self.run_agent(Some(Message::user_text(nudge)), scope, sink).await?;
            if let Some(reply) = last_assistant(&written).filter(|a| a.stop_reason == StopReason::Stop) {
                let text = reply.text();
                if let Some(again) = status::parse(&text) {
                    status = Some(again);
                }
                if !text.trim().is_empty() && !answer.ends_with(text.trim_end()) {
                    answer = format!("{}\n\n{}", answer.trim_end(), text.trim());
                }
            }
            new_messages.extend(written);
            // The dossier turn is the run's last: a promise made there is not nudged again, so
            // it stands only with a way back set during the run (decision D59). Without one the
            // round would settle Continuing with nothing to wake it, left Running in the ledger
            // until the watchdog stalls it, so it becomes the same unkept promise as above.
            if let Some(promise) = status.clone().filter(|s| s.kind == status::StatusKind::Continuing)
                && self.settings.max_continuations > 0
                && self.continuations().is_empty()
            {
                let unkept = status::unkept_promise(&promise, nudges);
                self.raise(sink, Alert::new(AlertLevel::Warning, format!("{unkept}")));
                status = Some(unkept);
            }
        }
        // As in Pi, an aborted run is not followed by compaction: the user asked for a stop.
        if last_assistant(&new_messages).is_none_or(|a| a.stop_reason != StopReason::Aborted) {
            self.compact_if_needed("context nearly full", &scope.cancel, sink).await;
        }

        let last = last_assistant(&new_messages).cloned();
        // Stopped for making no progress: that, not "stopped by the user", is how it ended.
        if let Some(quiet) = *self.stuck.lock().unwrap() {
            status = Some(status::RunStatus {
                kind: status::StatusKind::Failed,
                text: format!(
                    "it made no progress for {} minutes (a model stream, MCP call, or tool that never answered) and \
                     was stopped; the task can be resumed with nypi tasks",
                    quiet.as_secs() / 60
                ),
                synthesized: true,
            });
        }
        // Without a status line the stop reason says how the run ended. A plain reply is Done
        // (decision D105); only a run asked to state its status is warned that it did not.
        let status = status.unwrap_or_else(|| {
            let derived = status::synthesize(last.as_ref());
            if derived.kind == status::StatusKind::Done && self.settings.enforce_status_line {
                self.raise(sink, Alert::new(AlertLevel::Warning, "The run ended without a status line"));
            }
            derived
        });
        self.inspector.record("harness", json!({ "runStatus": &status }));
        let tool_results = new_messages.iter().filter(|m| matches!(m, Message::ToolResult(_))).count();
        let citations = self.citations.lock().unwrap().resolve(&answer, &self.agent.messages, tool_results);
        if !citations.is_empty() {
            self.inspector.record("harness", json!({ "citations": &citations }));
        }
        self.bus.publish(
            PulseSource::module(RUNTIME_MODULE),
            Some(pulse.clone()),
            PulsePayload::RunSettled { status: status.clone(), answer: answer.clone() },
        );
        // A final dossier turn can itself schedule a follow-up and settle Continuing.
        // Bind the way back from the status and tool receipts of the whole round.
        let wake = if status.kind == status::StatusKind::Continuing { self.continuations() } else { Vec::new() };
        let outcome = RunOutcome {
            final_stop: last.as_ref().map(|a| a.stop_reason),
            error: last.as_ref().and_then(|a| a.error_message.clone()),
            new_messages,
            status,
            answer,
            pulse: pulse.clone(),
            task: None,
            wake,
            citations,
        };
        if outcome.final_stop == Some(StopReason::Error) {
            self.raise(
                sink,
                Alert::new(AlertLevel::Error, format!("Run failed: {}", outcome.error.clone().unwrap_or_default())),
            );
        }
        Ok(outcome)
    }

    /// Every way an external driver can request a paid helper uses this admitted suffix.
    pub(super) fn has_native_fallback(&self) -> bool {
        self.remaining_executors.contains(&crate::config::WorkerRunner::Native)
    }

    /// A task admits paid background services only up to the native executor's original
    /// position. The observer also needs the active candidate when later tool events arrive.
    fn admitted_service_runner(&self) -> Option<crate::config::WorkerRunner> {
        use crate::config::WorkerRunner;
        match &self.driver {
            Driver::Model => Some(WorkerRunner::Native),
            Driver::Acp(worker) if self.has_native_fallback() => Some(WorkerRunner::Acp(worker.agent().into())),
            Driver::Acp(_) => None,
        }
    }

    /// Prepare the currently selected driver before its first prompt on this round.
    async fn prepare_driver(&mut self, scope: &RunScope, sink: &RuntimeSink) -> anyhow::Result<()> {
        let model = matches!(self.driver, Driver::Model);
        if model {
            self.refresh_mcp_tools(sink).await;
        }
        let service_runner = self.admitted_service_runner();
        let may_observe = native_service_permitted(&self.live_settings, service_runner.as_ref());
        self.run.lock().unwrap().service_runner = service_runner;
        if may_observe {
            self.ensure_observer();
        }
        self.refresh_folder(sink);
        if let Err(error) = self.refresh_live(sink) {
            if model {
                return Err(error);
            }
            // An external harness chooses its own model. Keep the native edit pending for a later native run.
            self.raise(sink, Alert::new(AlertLevel::Warning, format!("Native work selection: {error:#}")));
        }
        if model {
            // A run at a folder on another device reads that folder's context files there.
            let context = self.place.remote_context(scope.focus.as_ref()).await;
            self.run.lock().unwrap().place_context = context;
            self.changed = self.apply_run();
            // The model and level this run goes on are fixed now (decision D144).
            self.note_runs_on();
            self.refresh_system_prompt();
            // As in Pi, an abort during this compaction is an abort of the prompt: the run's
            // scope is cancelled, and its request ends aborted.
            self.compact_if_needed("context nearly full", &scope.cancel, sink).await;
        }
        // An ACP agent keeps its own prompt (decision D111): NyPi's sections are not its transcript.
        if model {
            self.sync_transcript();
        }
        Ok(())
    }

    /// Run the agent, retrying a reply that failed with a transient provider error, as Pi does:
    /// wait with exponential backoff (an abort ends the wait), drop the failed reply from the
    /// transcript, and continue from where it stopped. The failed reply stays in the session file
    /// and in the returned messages; providers never replay an errored reply (transform.rs).
    async fn run_agent(
        &mut self,
        mut prompt: Option<Message>,
        scope: &RunScope,
        sink: &RuntimeSink,
    ) -> anyhow::Result<Vec<Message>> {
        let kept = self.agent.messages.len();
        loop {
            let (mut added, refusal) = self.run_agent_once(prompt.clone(), scope, sink).await;
            let device = match &self.driver {
                Driver::Acp(worker) => {
                    let Some(refused) = refusal else {
                        if last_assistant(&added).is_some_and(|m| m.stop_reason == StopReason::Stop) {
                            self.live_settings.outages.observe(
                                worker.account().as_ref(),
                                worker.agent(),
                                None,
                                None,
                                &self.inspector,
                            );
                        }
                        return Ok(added);
                    };
                    self.live_settings.outages.observe(
                        worker.account().as_ref(),
                        worker.agent(),
                        Some(refused.reason),
                        self.remaining_executors.front().map(|r| r.name()),
                        &self.inspector,
                    );
                    if !refused.safe_to_replay {
                        return Ok(added);
                    }
                    worker.device().map(str::to_owned)
                }
                Driver::Model => {
                    // Native retries remain with the provider's retry authority before changing executor.
                    self.retry_native(&mut added, scope, sink).await;
                    if last_assistant(&added).is_none_or(|m| m.stop_reason != StopReason::Error) {
                        return Ok(added);
                    }
                    scope.focus.as_ref().filter(|f| !self.place.focus_is_local(f)).and_then(|f| f.device.clone())
                }
            };
            // A fresh session cannot reconstruct prior work, a send-back, or live steering.
            if self.remaining_executors.is_empty()
                || scope.cancel.is_cancelled()
                || !untouched_worker_prompt(self.agent.messages.get(..kept), &added)
            {
                return Ok(added);
            }
            let request = self.run.lock().unwrap().request.clone();
            let Some(brief) = request.executor_brief.filter(|_| request.round == 0) else { return Ok(added) };
            if !self.next_executor(&brief.runner, device.as_deref(), scope, sink).await {
                return Ok(added);
            }
            self.agent.messages.truncate(kept);
            let book = crate::prompt_book::PromptBook::new(&self.paths);
            let workspace = request.workspace.as_deref();
            let text = match &self.driver {
                Driver::Model => brief.for_worker(workspace, &book),
                Driver::Acp(worker) => brief.for_agent(&self.paths, workspace, worker.fabric_note(), &book),
            };
            let mut message = Message::user_text(text);
            self.attach(&mut message, &request.attachments, scope.focus.as_ref());
            prompt = Some(message);
            self.prepare_driver(scope, sink).await?;
        }
    }

    /// Finish retrying the current provider on its existing transcript and cancellation scope.
    async fn retry_native(&mut self, added: &mut Vec<Message>, scope: &RunScope, sink: &RuntimeSink) {
        let mut batch = 0;
        loop {
            let retry = self.retry.clone();
            let next = retry.after_run(&self.settings.retry, &added[batch..], |notice| {
                report_retry(&self.inspector, self.board.as_deref(), sink, notice)
            });
            let Next::Retry { delay_ms } = next else { break };
            let heartbeat = self.spawn_heartbeat();
            let waited = nypi_ai::retry::back_off(delay_ms, &scope.cancel).await;
            drop(heartbeat);
            if !waited {
                if let Some(notice) = retry.cancelled() {
                    report_retry(&self.inspector, self.board.as_deref(), sink, notice);
                }
                break;
            }
            crate::retry::drop_failed_reply(&mut self.agent);
            batch = added.len();
            added.extend(self.run_agent_once(None, scope, sink).await.0);
        }
    }

    /// Switch only after a clean refusal. Commit the new owner before it can act.
    async fn next_executor(
        &mut self,
        wanted: &crate::config::WorkerRunner,
        device: Option<&str>,
        scope: &RunScope,
        sink: &RuntimeSink,
    ) -> bool {
        use crate::config::WorkerRunner;
        let task = self.task.lock().unwrap().clone();
        while let Some(next) = self.remaining_executors.pop_front() {
            if scope.cancel.is_cancelled() {
                return false;
            }
            // A previous candidate can block on its device for seconds. Read again after that wait.
            let settings = self.live_settings.settings();
            if !settings.tasks.allows_admitted(wanted, &next) {
                continue;
            }
            let driver = match &next {
                WorkerRunner::Native => Driver::Model,
                WorkerRunner::Auto => unreachable!("resolved on admission"),
                WorkerRunner::Acp(name) => {
                    let opened = async {
                        self.made_from
                            .check_worker_harness(
                                device,
                                name,
                                settings.tasks.acp_agent(name),
                                &self.live_settings.outages,
                                settings.principal.fallback_cooldown_seconds,
                            )
                            .map_err(|why| why.to_string())?;
                        let worker = self.acp_agent(name, task.as_ref(), scope.focus.clone())?;
                        worker
                            .connect_reporting(
                                &self.inspector,
                                self.remaining_executors.front().map(WorkerRunner::name),
                            )
                            .await?;
                        Ok::<_, String>(worker)
                    }
                    .await;
                    match opened {
                        Ok(worker) => Driver::Acp(worker),
                        Err(error) => {
                            if !self.made_from.outage_reported(&self.live_settings.outages, device, name) {
                                self.raise(
                                    sink,
                                    Alert::new(AlertLevel::Warning, format!("{name} could not take the task: {error}")),
                                );
                            }
                            continue;
                        }
                    }
                }
            };
            if scope.cancel.is_cancelled() {
                return false;
            }
            if let Some(id) = task.as_ref() {
                let agent = match &driver {
                    Driver::Acp(worker) => Some(worker.agent().into()),
                    Driver::Model => None,
                };
                if let Err(error) =
                    self.ledger.append(&LedgerEvent::Harness { task: id.clone(), at: ledger::now(), agent })
                {
                    self.raise(
                        sink,
                        Alert::new(AlertLevel::Error, format!("Task {id} could not record its executor: {error}")),
                    );
                    return false;
                }
            }
            match driver {
                Driver::Acp(worker) => self.select_acp(worker),
                Driver::Model => {
                    self.driver = Driver::Model;
                    self.settings.compaction = settings.compaction.clone();
                    self.connect_mcp().await;
                }
            }
            return true;
        }
        false
    }

    /// The nudge to write `report.md`, when this run should have: it is on a workspace, it ended
    /// Done or Blocked, and the workspace has no report, or one that cites none of the run's
    /// tool results although it ran tools (decision D87).
    fn report_missing(&self, status: Option<&RunStatus>, added: &[Message]) -> Option<String> {
        let kind = status?.kind;
        if !matches!(kind, status::StatusKind::Done | status::StatusKind::Blocked)
            || !self.settings.tasks.require_report.applies(self.agent.config.model.api)
        {
            return None;
        }
        let workspace = self.workspace()?;
        let vault = self.vault.as_ref()?;
        let path = format!("{workspace}/{}", crate::evidence::REPORT_FILE);
        let report = vault.read(&path).unwrap_or_default();
        let ran = added.iter().any(|m| matches!(m, Message::ToolResult(_)));
        let index = self.citations.lock().unwrap();
        let verified = crate::citations::references(&report).iter().any(|reference| index.get(reference).is_some());
        drop(index);
        if !report.trim().is_empty() && (verified || !ran) {
            return None;
        }
        let why = if report.trim().is_empty() { "there is no report.md" } else { "report.md cites no tool result" };
        Some(crate::prompt_book::PromptBook::new(&self.paths).render("report-nudge", &[("path", &path), ("why", why)]))
    }

    /// Only this task round's successful calls can supply its way back. A prompt can already
    /// have fired by the time the model finishes its reply.
    pub(super) fn continuations(&self) -> Vec<String> {
        let task = self.task.lock().unwrap().clone();
        let Some(record) = task.and_then(|id| self.ledger.get(&id)) else { return Vec::new() };
        crate::schedule::ScheduleStore::new(self.paths.schedules()).continuations(&record.created_schedules)
    }

    /// Whether the agent has the `schedule` tool, its only way to come back later on its own.
    pub(super) fn can_schedule(&self) -> bool {
        self.agent.config.tools.iter().any(|tool| tool.definition().name == "schedule")
    }

    /// Tell the ledger the running task is alive for as long as the handle is held, so a run that
    /// was dropped or panicked is never reported alive (decision D134); none without a task.
    fn spawn_heartbeat(&self) -> Option<AbortOnDropHandle<()>> {
        self.task.lock().unwrap().clone().map(|task| {
            let (ledger, inspector) = (self.ledger.clone(), self.inspector.clone());
            AbortOnDropHandle::new(tokio::spawn(async move {
                let mut beat = tokio::time::interval(HEARTBEAT_INTERVAL);
                beat.tick().await;
                loop {
                    beat.tick().await;
                    let event = LedgerEvent::Heartbeat { task: task.clone(), at: ledger::now() };
                    if let Err(error) = ledger.append(&event) {
                        inspector.alert(Alert::new(AlertLevel::Error, format!("Task ledger write failed: {error}")));
                    }
                }
            }))
        })
    }

    async fn run_agent_once(
        &mut self,
        prompt: Option<Message>,
        scope: &RunScope,
        sink: &RuntimeSink,
    ) -> (Vec<Message>, Option<crate::acp_worker::Refusal>) {
        let (tx, mut rx) = mpsc::unbounded_channel::<AgentEvent>();
        let session = self.session.clone();
        let inspector = self.inspector.clone();
        let outer = sink.clone();
        let bus = self.bus.clone();
        let citations = self.citations.clone();
        let cause = self.inspector.cause();
        let board = self.board.clone();
        let retry = self.retry.clone();
        let heartbeat = self.spawn_heartbeat();
        let (task, run) = (self.task.clone(), self.run.clone());
        let progress = Arc::new(Mutex::new(tokio::time::Instant::now()));
        let stuck = self.spawn_stuck_watch(&progress);
        *self.turn_run.lock().unwrap() = Some(TurnSettings { sink: sink.clone(), prompt: self.prompt_sources() });
        let forwarder = tokio::spawn(async move {
            // A tool's partial output is progress only when it changed: a tool may repeat what
            // it has so far on a timer (`bash` does, twice a second) while nothing happens.
            let mut partials: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
            // The turn's tool calls and what each came to, for the observer of the run's course.
            let mut asked: std::collections::HashMap<String, String> = std::collections::HashMap::new();
            let mut digest: Vec<String> = Vec::new();
            let mut under_way = false;
            while let Some(event) = rx.recv().await {
                match &event {
                    AgentEvent::AgentStart => under_way = true,
                    AgentEvent::AgentEnd { .. } => under_way = false,
                    _ => {}
                }
                match &event {
                    AgentEvent::ToolExecutionStart { call_id, tool_name, arguments } => {
                        let summary: String = call_summary(tool_name, arguments).chars().take(160).collect();
                        asked.insert(call_id.clone(), format!("{tool_name} {summary}"));
                    }
                    AgentEvent::ToolExecutionEnd { call_id, output, .. } => {
                        let call = asked.remove(call_id).unwrap_or_default();
                        let came: String =
                            nypi_ai::text_of(&output.content).split_whitespace().collect::<Vec<_>>().join(" ");
                        let came: String = came.chars().take(200).collect();
                        let state = if output.is_error { "FAILED" } else { "ok" };
                        digest.push(format!("- {call} -> {state}: {came}"));
                    }
                    AgentEvent::TurnEnd { .. } => {
                        let (turn_index, compacted) = {
                            let mut run = run.lock().unwrap();
                            run.turns += 1;
                            (run.turns, std::mem::take(&mut run.compacted))
                        };
                        bus.publish(
                            PulseSource::module(RUNTIME_MODULE),
                            cause.clone(),
                            PulsePayload::TurnCompleted {
                                task: task.lock().unwrap().as_ref().map(|task| task.0.clone()),
                                turn_index,
                                recent_calls_digest: std::mem::take(&mut digest),
                                compacted,
                            },
                        );
                    }
                    _ => {}
                }
                let moved = match &event {
                    AgentEvent::ToolExecutionUpdate { call_id, partial, .. } => {
                        use std::hash::{Hash, Hasher};
                        let mut hasher = std::collections::hash_map::DefaultHasher::new();
                        serde_json::to_string(partial).unwrap_or_default().hash(&mut hasher);
                        partials.insert(call_id.clone(), hasher.finish()) != Some(hasher.finish())
                    }
                    _ => true,
                };
                if moved {
                    *progress.lock().unwrap() = tokio::time::Instant::now();
                }
                inspector.record_event(&event);
                if let Some(payload) = tool_pulse(&event) {
                    let finished = match &payload {
                        PulsePayload::ToolFinished { call_id, .. } => Some(call_id.clone()),
                        _ => None,
                    };
                    let id = bus.publish(PulseSource::module(RUNTIME_MODULE), cause.clone(), payload);
                    if let Some(call_id) = finished {
                        citations.lock().unwrap().set_pulse(&call_id, id);
                    }
                }
                // Persist at message end, so a crash mid-run keeps everything completed so far. A
                // user's image is kept as its label only (decision D141): the file is in the vault.
                if let AgentEvent::MessageEnd { message } = &event
                    && let Err(error) = session.lock().unwrap().append_message(kept(message))
                {
                    inspector.alert(Alert::new(AlertLevel::Error, format!("Session write failed: {error}")));
                }
                let ended = retry.observe(&event);
                let event = RuntimeEvent::Agent { event };
                if let Some(board) = &board {
                    board.event(&event);
                }
                let _ = outer.send(event);
                if let Some(notice) = ended {
                    report_retry(&inspector, board.as_deref(), &outer, notice);
                }
            }
            // The run was dropped or panicked before it could say it ended: the board is told, or
            // it would show the run working for good.
            if under_way && let Some(board) = &board {
                board.event(&RuntimeEvent::Agent { event: AgentEvent::AgentEnd { new_messages: Vec::new() } });
            }
        });
        let prompts: Vec<Message> = prompt.into_iter().collect();
        let added = match &self.driver {
            Driver::Model => (self.agent.prompt(prompts, scope, &tx).await, None),
            Driver::Acp(worker) => worker.clone().run_with_status(&mut self.agent, prompts, scope, &tx).await,
        };
        *self.turn_run.lock().unwrap() = None;
        drop(tx);
        let _ = forwarder.await;
        drop((heartbeat, stuck));
        added
    }

    /// Stop the run once nothing at all has happened in it for `stuckMinutes`: the heartbeat
    /// says the process lives, not that the run moves, so without this a hung stream or tool
    /// would keep its conversation busy, and everything queued behind it waiting, for good.
    /// It watches for as long as the handle is held: left behind by a dropped run, it would stop
    /// the next one for that one's silence (decision D134).
    fn spawn_stuck_watch(&self, progress: &Arc<Mutex<tokio::time::Instant>>) -> Option<AbortOnDropHandle<()>> {
        // A request starts with no stop of its own: what an earlier one left is not this one's.
        *self.stuck.lock().unwrap() = None;
        let limit = std::time::Duration::try_from_secs_f64(self.settings.stuck_minutes * 60.0).ok()?;
        if limit.is_zero() {
            return None;
        }
        let (progress, stuck, agent, inspector) =
            (progress.clone(), self.stuck.clone(), self.agent.handle(), self.inspector.clone());
        let check = (limit / 10).clamp(std::time::Duration::from_millis(50), std::time::Duration::from_secs(30));
        Some(AbortOnDropHandle::new(tokio::spawn(async move {
            loop {
                tokio::time::sleep(check).await;
                if inspector.is_asking() {
                    // Waiting for the user is the approval timeout's to end, not this.
                    *progress.lock().unwrap() = tokio::time::Instant::now();
                    continue;
                }
                let quiet = progress.lock().unwrap().elapsed();
                if quiet >= limit {
                    *stuck.lock().unwrap() = Some(quiet);
                    let minutes = quiet.as_secs().div_ceil(60);
                    inspector.record("harness", json!({ "stuck": { "quietSeconds": quiet.as_secs() } }));
                    inspector.alert(Alert::new(
                        AlertLevel::Error,
                        format!("The run made no progress for {minutes} minutes and was stopped"),
                    ));
                    agent.abort();
                    return;
                }
            }
        })))
    }

    /// Whether the run's final reply calls for context recovery (Pi's `_checkCompaction`, cases 1
    /// and 2): a context overflow, or a reply cut off below the model's output limit. Only a reply
    /// from the current model counts: another model's limits say nothing about this one.
    fn recovery_for(&self, messages: &[Message]) -> Option<Recovery> {
        let Some(Message::Assistant(last)) = messages.last() else { return None };
        let model = &self.agent.config.model;
        if !self.settings.compaction.enabled
            || last.stop_reason == StopReason::Aborted
            || last.provider != model.provider
            || last.model != model.id
        {
            return None;
        }
        let overflow = nypi_ai::overflow::is_context_overflow(last, Some(model.context_window));
        // Only a stop below the limit the request asked for says the reply was cut short; when the
        // server's default limit applied, the stop may be that default.
        let asked = nypi_ai::requested_max_tokens(model, self.agent.config.max_tokens).unwrap_or(0);
        if !overflow && !nypi_ai::overflow::is_recoverable_length(last, asked) {
            return None;
        }
        Some(Recovery { failed: last.clone(), overflow })
    }

    /// Compact, then continue the run once from before the failed reply. A completed reply that
    /// overflowed silently cannot be continued, so it is only compacted. The failed reply leaves
    /// model context for good through a context edit, as Pi's `_omitRecoveryAttempt` does, so a
    /// cut-off reply is never replayed; it stays in the session file.
    async fn recover(
        &mut self,
        recovery: Recovery,
        scope: &RunScope,
        sink: &RuntimeSink,
    ) -> anyhow::Result<Vec<Message>> {
        let reason = if recovery.overflow { "context overflow" } else { "truncated reply" };
        if recovery.failed.stop_reason == StopReason::Stop {
            let _ = self.compact_within(reason, &scope.cancel, sink).await;
            return Ok(Vec::new());
        }
        let failed = Message::Assistant(recovery.failed);
        let omitted = {
            let mut session = self.session.lock().unwrap();
            session.entry_id_of(&failed).map(|id| session.append_context_edit(&id, None))
        };
        if let Some(Err(error)) = omitted {
            self.raise(sink, Alert::new(AlertLevel::Error, format!("Session write failed: {error:#}")));
        }
        self.agent.messages.retain(|m| *m != failed);
        if self.compact_within(reason, &scope.cancel, sink).await.is_err() {
            return Ok(Vec::new());
        }
        let added = self.run_agent(None, scope, sink).await?;
        if self.recovery_for(&added).is_some_and(|again| again.failed.stop_reason != StopReason::Stop) {
            let message = if recovery.overflow {
                "Context overflow recovery failed after one compact-and-retry attempt. Try reducing context or \
                 switching to a larger-context model."
            } else {
                "Truncated response recovery failed after one compact-and-retry attempt."
            };
            self.raise(sink, Alert::new(AlertLevel::Error, message));
        }
        Ok(added)
    }
}

/// A message as the session file keeps it: a user's images by their labels (decision D141).
fn kept(message: &Message) -> Message {
    let mut message = message.clone();
    crate::attachments::strip_images(std::slice::from_mut(&mut message));
    message
}
