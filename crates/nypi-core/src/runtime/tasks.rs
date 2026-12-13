//! A runtime's side of the task ledger: a task is written before its run, heartbeats and the
//! ending are recorded, and a task a dead process left is taken up again from its session.

use super::*;

use std::sync::Arc;

impl Runtime {
    /// Whether it was made with a scripted model: it never starts a real agent.
    pub(crate) fn is_scripted(&self) -> bool {
        self.made_from.stream_fn.is_some() || self.model().api == nypi_ai::Api::Faux
    }

    /// The connection given for the Principal's own agent (the tests).
    pub(crate) fn principal_acp(&self) -> Option<crate::acp::AcpConnector> {
        self.made_from.principal_acp.clone()
    }

    /// How this computer starts coding agents: by its own settings, unless another host was given.
    pub(crate) fn harness_host(&self) -> Arc<dyn nypi_node::HarnessHost> {
        let given = self.made_from.harness_host.clone();
        given.unwrap_or_else(|| Arc::new(crate::device::LocalHarnessHost::new(self.paths.clone())))
    }

    /// Run this runtime's turns in the ACP agent `name` from now on (decisions D109, D110), and
    /// return it, not yet started. The agent runs on the node of the device `focus` is on (this
    /// computer's own, or another's), started there by that device's own settings, in the folder
    /// of the focus; it is given the task's Fabric MCP server, through which it reaches the other
    /// devices, judged by this hub. It keeps its own context, so the runtime does not compact.
    /// The agent's session lives as long as the runtime: the task it is made for works there.
    pub fn use_acp_agent(
        &mut self,
        name: &str,
        task: Option<&TaskId>,
        focus: Option<crate::place::Focus>,
    ) -> Result<Arc<crate::acp_worker::AcpWorker>, String> {
        let worker = self.acp_agent(name, task, focus)?;
        self.select_acp(worker.clone());
        Ok(worker)
    }

    /// Prepare a candidate independently of the active driver. A failed session opening
    /// cannot replace the task's executor or misattribute the round's final report.
    pub(super) fn acp_agent(
        &self,
        name: &str,
        task: Option<&TaskId>,
        focus: Option<crate::place::Focus>,
    ) -> Result<Arc<crate::acp_worker::AcpWorker>, String> {
        let focus = self.place.focus_of(focus);
        let local = self.settings.tasks.acp_agent(name).cloned();
        let startup =
            std::time::Duration::from_secs(local.as_ref().map_or(30, |profile| profile.startup_timeout_seconds).max(1));
        // The hub speaks the session wherever the agent runs, so the model and the level it sets are
        // the hub's settings' for the agent of that name.
        let wants = local.as_ref().map(|profile| crate::acp_worker::SessionWants::for_task(name, profile));
        let wants = wants.unwrap_or_default();
        // The tests' connection, in memory: no node and no fabric.
        if let Some(connector) = self.made_from.acp.clone() {
            let cwd = self.folder_at(focus.as_ref());
            let launch = crate::acp::AcpLaunch {
                codex: None,
                program: name.into(),
                args: Vec::new(),
                env: Vec::new(),
                env_clear: Vec::new(),
                cwd,
            };
            return Ok(self.make_acp(name, launch, connector, startup, None, None, None, None, wants));
        }
        let crate::place::HarnessSite { node, folder, target } = self.place.node_for(focus.as_ref())?;
        // How the agent reaches the fabric is its device's to say (decision D111): a harness on
        // another device follows that device's own profile; one here, this computer's.
        let transport = match target.as_ref().and_then(|target| target.device.as_ref()) {
            Some(_) => None,
            None => local.as_ref().map(|profile| profile.mcp_transport),
        };
        let log: crate::fabric::FabricCallLog = Arc::default();
        let fabric = self.settings.tasks.fabric.clone();
        let session = fabric.enabled.then(|| {
            Arc::new(crate::fabric::FabricSession::new(crate::fabric::FabricSetup {
                native_admitted: self.has_native_fallback(),
                settings: fabric,
                tools: &self.agent.config.tools,
                place: self.place.clone(),
                inspector: self.inspector.clone(),
                agent: name.to_string(),
                device: target.as_ref().and_then(|target| target.device.clone()),
                task: self.task.clone(),
                home: self.paths.home.clone(),
                log: log.clone(),
                focus: focus.clone(),
            }))
        });
        let session = session.filter(|session| !session.is_empty());
        let server = session.as_ref().map(|_| format!("nypi_{}", nypi_node::fabric_mcp::nonce(4)));
        let note = session.as_ref().map(|session| self.fabric_note(session, target.as_ref()));
        let connector =
            node_connector(node, name, folder.clone(), task.cloned(), server.clone(), transport, session.clone());
        let launch = crate::acp::AcpLaunch {
            codex: None,
            program: name.into(),
            args: Vec::new(),
            env: Vec::new(),
            env_clear: Vec::new(),
            cwd: std::path::PathBuf::from(folder),
        };
        let worker =
            self.make_acp(name, launch, connector, startup, target, server.map(|s| (s, log)), note, session, wants);
        Ok(worker)
    }

    #[allow(clippy::too_many_arguments)]
    fn make_acp(
        &self,
        name: &str,
        launch: crate::acp::AcpLaunch,
        connector: crate::acp::AcpConnector,
        startup_timeout: std::time::Duration,
        target: Option<crate::place::CallTarget>,
        fabric: Option<(String, crate::fabric::FabricCallLog)>,
        fabric_note: Option<String>,
        fabric_session: Option<Arc<crate::fabric::FabricSession>>,
        wants: crate::acp_worker::SessionWants,
    ) -> Arc<crate::acp_worker::AcpWorker> {
        let (fabric_server_name, fabric_log) = match fabric {
            Some((server, log)) => (Some(server), Some(log)),
            None => (None, None),
        };
        Arc::new(crate::acp_worker::AcpWorker::new(crate::acp_worker::AcpWorkerSetup {
            native_admitted: self.has_native_fallback(),
            agent: name.to_string(),
            launch,
            connector,
            startup_timeout,
            inspector: self.inspector.clone(),
            task: self.task.clone(),
            home: self.paths.home.clone(),
            target,
            mcp_servers: Vec::new(),
            fabric_server_name,
            fabric_log,
            fabric_note,
            fabric_session,
            wants,
        }))
    }

    pub(super) fn select_acp(&mut self, worker: Arc<crate::acp_worker::AcpWorker>) {
        self.inspector.record("harness", serde_json::json!({ "acpAgent": worker.agent() }));
        self.driver = Driver::Acp(worker.clone());
        self.runs_on.acp(worker);
        self.settings.compaction.enabled = false;
    }

    /// What the agent's brief says of the fabric (`worker-acp-fabric`): where it runs, the
    /// tools, and the devices.
    fn fabric_note(&self, session: &crate::fabric::FabricSession, target: Option<&crate::place::CallTarget>) -> String {
        let here = self.place.here_name().unwrap_or_else(|| "this computer".into());
        let device = match target.and_then(|target| target.device.clone()) {
            Some(device) => format!("the device {device}"),
            None => format!("this computer ({here}), where NyPi's hub runs"),
        };
        let book = crate::prompt_book::PromptBook::new(&self.paths);
        book.render(
            "worker-acp-fabric",
            &[("device", &device), ("tools", &session.tool_names().join(", ")), ("devices", &session.devices_text())],
        )
    }
    /// Set who owns this runtime's tasks in the ledger.
    pub fn set_task_owner(&mut self, owner: impl Into<String>) {
        self.owner = owner.into();
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Tasks of this session that a dead process left unfinished, oldest first.
    pub fn interrupted_tasks(&self) -> Vec<TaskRecord> {
        self.ledger.interrupted(&self.session_id())
    }

    /// Record intent before the run starts (principle B6): the task exists before its effects.
    /// A send-back round (decision D129) is the same task again: its record says so, and the
    /// state it settled in gives way to Running.
    pub(super) fn begin_task(&mut self, text: &str, pulse: &PulseId, sink: &RuntimeSink) -> std::io::Result<TaskId> {
        let request = self.run.lock().unwrap().request.clone();
        let round = request.round;
        let id = request.task.clone().unwrap_or_else(ledger::new_task_id);
        let title = ledger::short_title(request.title.as_deref().unwrap_or(text));
        let running =
            LedgerEvent::State { task: id.clone(), at: ledger::now(), state: TaskState::Running, note: String::new() };
        let reopening = round > 0 && self.ledger.try_snapshot()?.contains_key(&id);
        let mut events = if reopening {
            let reopened = LedgerEvent::Reopened {
                task: id.clone(),
                at: ledger::now(),
                round,
                prompt: text.to_string(),
                pid: std::process::id(),
                pulse: Some(pulse.clone()),
            };
            vec![reopened]
        } else {
            let session = self.session.lock().unwrap();
            let created = LedgerEvent::Created {
                task: id.clone(),
                at: ledger::now(),
                goal: ledger::excerpt(text),
                prompt: text.to_string(),
                owner: self.owner.clone(),
                origin: request.origin.clone().unwrap_or_else(|| self.channel.clone()),
                parent: self.parent_task.clone(),
                session_id: session.header.id.clone(),
                session_path: session.is_persistent().then(|| session.path.clone()),
                cwd: self.folder_at(request.focus.as_ref()),
                remote: self.remote_at(request.focus.as_ref()),
                pid: std::process::id(),
                pulse: Some(pulse.clone()),
            };
            drop(session);
            let mut events =
                vec![created, LedgerEvent::Titled { task: id.clone(), at: ledger::now(), title: title.clone() }];
            // The task's notes are found from its record (decision D79).
            if let Some(workspace) = request.workspace.clone() {
                events.push(LedgerEvent::Workspace { task: id.clone(), at: ledger::now(), workspace });
            }
            events
        };
        // And the goal it serves, with the activation that started it (decision D85), the causal
        // trace it is of (decision D121), and when it is reviewed (decision D135).
        let RunRequest { goal, activation, trace_id, review_policy, .. } = request.clone();
        if goal.is_some() || activation.is_some() || trace_id.is_some() || !review_policy.is_immediate() {
            let (task, at) = (id.clone(), ledger::now());
            events.push(LedgerEvent::Campaign { task, at, goal, activation, trace_id, review_policy });
        }
        // A lost external session cannot be resumed by replaying its prompt on a native model.
        if let Driver::Acp(worker) = &self.driver {
            events.push(LedgerEvent::Harness {
                task: id.clone(),
                at: ledger::now(),
                agent: Some(worker.agent().into()),
            });
        }
        // The ledger points at a session marker already written. A crash between these writes
        // leaves an unaccepted marker with no model or tool dispatch.
        {
            let mut session = self.session.lock().unwrap();
            if session.is_persistent() {
                let entry = session.append_task_round(&id, round).map_err(std::io::Error::other)?;
                let start = crate::ledger::SessionRound { entry, attachments: request.attachments.clone() };
                events.push(LedgerEvent::SessionRound { task: id.clone(), at: ledger::now(), start });
            }
        }
        // A complete start includes its attribution even if the write tears before Running.
        events.push(running);
        // A send-back round never takes up a task that was cancelled meanwhile (decision D221).
        let written = match reopening {
            true => self.ledger.append_all_when(&id, events, |record| record.state != TaskState::Cancelled),
            false => self.ledger.append_all(&events).map(|()| true),
        };
        match written {
            Ok(true) => {}
            Ok(false) => {
                return Err(std::io::Error::other(format!("task {id} was cancelled; it is not taken up again")));
            }
            Err(error) => {
                self.raise(sink, Alert::new(AlertLevel::Error, format!("Task ledger write failed: {error}")));
                return Err(error);
            }
        }
        *self.task.lock().unwrap() = Some(id.clone());
        self.report_task(Some(crate::board_link::LinkTask {
            id: id.0.clone(),
            title,
            pulse: Some(pulse.0.clone()),
            activation: request.activation,
            trace_id: request.trace_id,
        }));
        Ok(id)
    }

    fn report_task(&self, task: Option<crate::board_link::LinkTask>) {
        if let Some(board) = &self.board {
            board.task(task);
        }
    }

    /// Record how the run left its task, and hand the outcome back. `stopped`: the run's scope
    /// was cancelled (a cancel of the task, the board's Stop, `/abort`, or the no-progress
    /// watchdog, whose stop ends the task failed instead) before it ended.
    ///
    /// A task that was stopped, or that the ledger already holds as cancelled, ends cancelled
    /// whatever its last turn said (decision D221): a run that finished as the cancel came, or
    /// after `nypi tasks cancel` recorded it, never writes Done over it, and its outcome says it
    /// was stopped, so nothing reviews it as done. The settlement is written only while the
    /// record is not already settled (`Ledger::settle`).
    pub(super) fn end_task(
        &mut self,
        task: Option<TaskId>,
        outcome: anyhow::Result<RunOutcome>,
        stopped: bool,
        sink: &RuntimeSink,
    ) -> anyhow::Result<RunOutcome> {
        *self.task.lock().unwrap() = None;
        self.report_task(None);
        // The watchdog stops a run that made no progress through the same scope; that stop is
        // the harness's, and the run's status already says it failed.
        let stuck = self.stuck.lock().unwrap().take().is_some();
        let Some(id) = task else { return outcome };
        let stopped = !stuck && (stopped || outcome.as_ref().is_ok_and(|o| o.final_stop == Some(StopReason::Aborted)));
        // Stopped for a move of the hub: left running, for the next hub to take up.
        if stopped && self.handing_over.is_on() {
            return outcome.map(|mut outcome| {
                outcome.task = Some(id);
                outcome
            });
        }
        let (state, note) = match &outcome {
            _ if stopped => (TaskState::Cancelled, ledger::excerpt(&status::stopped().to_string())),
            Ok(outcome) => (TaskState::from_run(&outcome.status), ledger::excerpt(&outcome.status.to_string())),
            Err(error) => (TaskState::Failed, ledger::excerpt(&format!("{error:#}"))),
        };
        let wake = outcome.as_ref().map(|o| o.wake.clone()).unwrap_or_default();
        let event = if state == TaskState::Running && !wake.is_empty() {
            // Continuing, with a way back: the scheduler owns the next step.
            LedgerEvent::Waiting { task: id.clone(), at: ledger::now(), schedules: wake, note }
        } else {
            LedgerEvent::State { task: id.clone(), at: ledger::now(), state, note }
        };
        let cancelled = match self.ledger.settle(event) {
            Ok(true) => state == TaskState::Cancelled,
            // Settled before this run ended: what the record holds stands.
            Ok(false) => self.ledger.get(&id).is_some_and(|record| record.state == TaskState::Cancelled),
            Err(error) => {
                self.raise(sink, Alert::new(AlertLevel::Error, format!("Task ledger write failed: {error}")));
                // The model has finished, but callers and reviewers still need a durable task result.
                return Err(error).context("could not record task settlement");
            }
        };
        outcome.map(|mut outcome| {
            outcome.task = Some(id);
            if cancelled {
                outcome.final_stop = Some(StopReason::Aborted);
                outcome.status = status::stopped();
                outcome.wake.clear();
            }
            outcome
        })
    }

    /// Continue a task a dead process left unfinished (Pi durable's resume): the lost attempt is
    /// counted, tool calls that were cut off are answered as interrupted instead of run again,
    /// and the run picks up from the session's transcript. Past `RESTART_LIMIT` attempts the task
    /// fails instead, so work that keeps killing the process ends.
    pub async fn resume_task(&mut self, id: &TaskId, sink: &RuntimeSink) -> anyhow::Result<RunOutcome> {
        self.resume_in_scope(id, CancellationToken::new(), sink).await
    }

    pub(super) async fn resume_in_scope(
        &mut self,
        id: &TaskId,
        cancel: CancellationToken,
        sink: &RuntimeSink,
    ) -> anyhow::Result<RunOutcome> {
        let record =
            self.ledger.try_snapshot()?.get(id).cloned().ok_or_else(|| anyhow!("No task {id} in the ledger"))?;
        // The watchdog, a manual resume and a cancellation can all observe the interrupted task.
        // Claim or settle only the exact record this worker inspected, before its first model call.
        let record_event = |event| -> anyhow::Result<()> {
            anyhow::ensure!(
                self.ledger.append_when(event, |current| current == &record)?,
                "Task {id} changed before its resume was recorded"
            );
            Ok(())
        };
        if record.session_id != self.session_id() {
            return Err(anyhow!("Task {id} belongs to another session; open that session to resume it"));
        }
        if !record.is_interrupted() {
            return Err(anyhow!("Task {id} is {} and not interrupted", record.state.label()));
        }
        let refusal = if let Some(agent) = &record.harness {
            Some(format!("The {agent} session was interrupted with an uncertain outcome."))
        } else if matches!(self.driver, Driver::Model) {
            self.live_settings.settings().tasks.order(&crate::config::WorkerRunner::Native).err()
        } else {
            None
        };
        if let Some(note) = refusal {
            record_event(LedgerEvent::State {
                task: id.clone(),
                at: ledger::now(),
                state: TaskState::Failed,
                note: note.clone(),
            })?;
            self.raise(sink, Alert::new(AlertLevel::Error, format!("Task {id} cannot resume: {note}")));
            return Err(anyhow!(note));
        }
        if record.attempt() >= RESTART_LIMIT {
            let note = format!("interrupted {} times; not resumed again (restart limit)", record.attempt());
            record_event(LedgerEvent::State {
                task: id.clone(),
                at: ledger::now(),
                state: TaskState::Failed,
                note: note.clone(),
            })?;
            self.raise(sink, Alert::new(AlertLevel::Error, format!("Task {id} failed: {note}")));
            return Err(anyhow!("Task {id} failed: {note}"));
        }
        // Published first, so the event names it (decision D135); no run is begun until the
        // event is written.
        let attempt = record.attempt() + 1;
        let pulse = self.bus.publish(
            PulseSource::module("ledger"),
            record.pulse.clone(),
            PulsePayload::Delegated {
                delivery: Delivery::Prompt,
                text: format!("resume {id} (attempt {attempt}): {}", record.goal),
            },
        );
        record_event(LedgerEvent::Resumed {
            task: id.clone(),
            at: ledger::now(),
            pid: std::process::id(),
            pulse: Some(pulse.clone()),
        })?;
        // The task goes on where it was: its notes in the vault, and the campaign it serves, are
        // pinned again before the next turn's prompt is built (decisions D78, D85), at the folder
        // it worked at.
        let focus = record
            .remote
            .as_ref()
            .map(|remote| crate::place::Focus { device: Some(remote.device.clone()), folder: remote.folder.clone() });
        let focus = focus.or_else(|| (record.cwd != self.cwd).then(|| crate::place::Focus::here(&record.cwd)));
        let request = RunRequest {
            task: Some(id.clone()),
            round: record.round,
            cancel: Some(cancel),
            workspace: record.workspace.clone(),
            goal: record.goal_id.clone(),
            activation: record.spawned_by_activation.clone(),
            trace_id: record.trace_id.clone(),
            review_policy: record.review_policy,
            focus,
            ..Default::default()
        };
        let (mut run, scope) = super::active::ActiveRun::begin(self, request, &record.prompt);
        run.inspector.set_cause(Some(pulse.clone()));
        run.of_task(id.clone());
        run.inspector.record("harness", json!({ "taskResumed": id, "attempt": attempt }));
        *run.task.lock().unwrap() = Some(id.clone());
        run.report_task(Some(crate::board_link::LinkTask {
            id: id.0.clone(),
            title: record.title(),
            pulse: Some(pulse.0.clone()),
            activation: record.spawned_by_activation.clone(),
            trace_id: record.trace_id.clone(),
        }));
        let outcome = run.continue_interrupted(&record, &pulse, &scope, sink).await;
        let outcome = run.settle(outcome, sink);
        // Reflection can return after a different task has taken this runtime.
        let origin = run.inspector.service_origin();
        drop(run);
        if let Ok(outcome) = &outcome {
            self.reflect_on(&record.prompt, outcome, origin);
        }
        outcome
    }

    async fn continue_interrupted(
        &mut self,
        record: &TaskRecord,
        pulse: &PulseId,
        scope: &RunScope,
        sink: &RuntimeSink,
    ) -> anyhow::Result<RunOutcome> {
        let prompt_seen = match record.session_round.as_ref() {
            Some(start) => {
                let accepted = self.ledger.try_snapshot()?;
                self.session.lock().unwrap().round_saw_prompt(&start.entry, &record.id, record.round, &accepted)?
            }
            // Older ledgers did not record a session marker. Preserve their text-based recovery.
            None => self
                .agent
                .messages
                .iter()
                .any(|m| matches!(m, Message::User(u) if text_of(&u.content) == record.prompt)),
        };
        if !prompt_seen {
            anyhow::ensure!(
                record.unreconciled_calls().next().is_none(),
                "Dispatched tools lack their opening prompt in the session; their effects are uncertain"
            );
            // The process died before the prompt reached the session.
            let mut prompt = Message::user_text(&record.prompt);
            if let Some(start) = record.session_round.as_ref().filter(|s| !s.attachments.is_empty()) {
                self.attach(&mut prompt, &start.attachments, scope.focus.as_ref());
            }
            let outcome = self.run_prompt(Some(prompt), pulse, scope, sink).await;
            // The source file stays in the vault; image bytes were for this prompt alone.
            if record.session_round.as_ref().is_some_and(|start| !start.attachments.is_empty()) {
                crate::attachments::strip_images(&mut self.agent.messages);
            }
            return outcome;
        }
        // A reply cut off mid-stream ends in an aborted or errored message; it is not replayed.
        if let Some(Message::Assistant(last)) = self.agent.messages.last()
            && last.api != "acp"
            && matches!(last.stop_reason, StopReason::Error | StopReason::Aborted)
        {
            self.agent.messages.pop();
        }
        self.answer_interrupted_calls(record)?;
        if record.unreconciled_calls().next().is_some() {
            // A second recovery can trust the session only after every owed result was saved.
            self.ledger.append(&LedgerEvent::InterruptionsSaved { task: record.id.clone(), at: ledger::now() })?;
        }
        match self.agent.messages.last() {
            // The reply was complete; only its end state was lost.
            Some(Message::Assistant(last)) if last.tool_calls().is_empty() => {
                let last = last.clone();
                let status = (last.stop_reason == StopReason::Stop)
                    .then(|| status::parse(&last.text()))
                    .flatten()
                    .unwrap_or_else(|| status::synthesize(Some(&last)));
                let continuing = status.kind == status::StatusKind::Continuing;
                let wake = if continuing { self.continuations() } else { Vec::new() };
                if continuing && wake.is_empty() && self.settings.max_continuations > 0 {
                    // It promised to go on and its process died: hold it to its word (D59).
                    let prompts = crate::prompt_book::PromptBook::new(&self.paths);
                    let nudge = Message::user_text(status::continue_nudge(&prompts, self.can_schedule()));
                    return self.run_prompt(Some(nudge), pulse, scope, sink).await;
                }
                Ok(RunOutcome {
                    final_stop: Some(last.stop_reason),
                    error: last.error_message.clone(),
                    answer: last.text(),
                    new_messages: Vec::new(),
                    status,
                    pulse: pulse.clone(),
                    task: None,
                    wake,
                    citations: Default::default(),
                })
            }
            _ => self.run_prompt(None, pulse, scope, sink).await,
        }
    }

    /// Give every unanswered call of the last reply a result: cut off while running, or never started.
    fn answer_interrupted_calls(&mut self, record: &TaskRecord) -> anyhow::Result<()> {
        // Tool call IDs are scoped to their own assistant reply. A previous reply may reuse them.
        let reply = self
            .agent
            .messages
            .iter()
            .enumerate()
            .rev()
            .find(|(_, m)| matches!(m, Message::Assistant(_) | Message::User(_)));
        let Some((at, Message::Assistant(last))) = reply else {
            anyhow::ensure!(
                record.unreconciled_calls().next().is_none(),
                "The session is missing the dispatched tool call; its effects are uncertain"
            );
            return Ok(());
        };
        let last = last.clone();
        let calls = last.tool_calls();
        anyhow::ensure!(
            record.unreconciled_calls().all(|id| calls.iter().any(|call| call.id == id)),
            "The session does not identify every dispatched tool call; their effects are uncertain"
        );
        let answered: Vec<String> = self.agent.messages[at + 1..]
            .iter()
            .filter_map(|message| match message {
                Message::ToolResult(result) => Some(result.tool_call_id.clone()),
                _ => None,
            })
            .collect();
        for call in calls.into_iter().filter(|c| !answered.contains(&c.id)) {
            let text = if record.unreconciled_calls().any(|id| id == call.id) {
                "Interrupted: NyPi stopped while this tool was running, and it was not run again. Its effects may be \
                 partial; check them before retrying."
            } else {
                "Not run: NyPi stopped before this tool started."
            };
            let result = Message::ToolResult(ToolResultMessage {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                content: vec![ContentBlock::text(text)],
                details: None,
                is_error: true,
                timestamp: nypi_ai::now_ms(),
                duration_ms: None,
            });
            self.session
                .lock()
                .unwrap()
                .append_message(result.clone())
                .context("could not save an interrupted tool result")?;
            self.agent.messages.push(result);
        }
        Ok(())
    }
}

/// How an ACP session is opened on `node` (decision D110): the node starts the harness by its own
/// settings, and its lines become the connection the agent's client speaks over. The Fabric
/// session, when there is one, answers the requests of the endpoint the node serves until the
/// connection ends.
fn node_connector(
    node: Arc<dyn nypi_node::NodeLink>,
    agent: &str,
    folder: String,
    task: Option<TaskId>,
    server: Option<String>,
    transport: Option<nypi_node::proto::FabricTransport>,
    fabric: Option<Arc<crate::fabric::FabricSession>>,
) -> crate::acp::AcpConnector {
    let agent = agent.to_string();
    Arc::new(move |_launch: crate::acp::AcpLaunch| {
        let request = nypi_node::AcpOpenRequest {
            session_id: format!("acp-{}", uuid::Uuid::now_v7().simple()),
            agent: agent.clone(),
            cwd: folder.clone(),
            task: task.as_ref().map(|task| task.0.clone()),
            fabric_server_name: server.clone(),
            fabric_transport: transport,
        };
        let (node, fabric) = (node.clone(), fabric.clone());
        Box::pin(async move {
            let session = node.open_acp(request).await?;
            Ok(connection_of(session, fabric))
        })
    })
}

/// The connection an `AcpClient` speaks over, made of a node's session: its lines as they are
/// (decision D134), with the Fabric session answering the endpoint's requests beside it.
fn connection_of(
    mut session: nypi_node::NodeAcpSession,
    fabric: Option<Arc<crate::fabric::FabricSession>>,
) -> crate::acp::AcpConnection {
    let serving = fabric.map(|fabric| {
        let requests = std::mem::replace(&mut session.rx_fabric, tokio::sync::mpsc::unbounded_channel().1);
        // This connection's own: a later connection of the same session is served afresh, and
        // the calls of this one still under way are withdrawn when it ends.
        let conn = tokio_util::sync::CancellationToken::new();
        let serving = fabric.serve(requests, session.tx_fabric.clone(), conn.clone());
        (conn.drop_guard(), tokio_util::task::AbortOnDropHandle::new(serving))
    });
    crate::acp::AcpConnection::of_session(session, serving)
}
