//! A runtime's side of the task ledger: a task is written before its run, heartbeats and the
//! ending are recorded, and a task a dead process left is taken up again from its session.

use super::*;

use std::sync::Arc;

impl Runtime {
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
        let focus = self.place.focus_of(focus);
        let local = self.settings.tasks.acp_agent(name).cloned();
        let startup =
            std::time::Duration::from_secs(local.as_ref().map_or(30, |profile| profile.startup_timeout_seconds).max(1));
        // The tests' connection, in memory: no node and no fabric.
        if let Some(connector) = self.made_from.acp.clone() {
            let cwd = self.folder_at(focus.as_ref());
            let launch = crate::acp::AcpLaunch {
                program: name.into(),
                args: Vec::new(),
                env: Vec::new(),
                env_clear: Vec::new(),
                cwd,
            };
            return Ok(self.install_acp(name, launch, connector, startup, None, None, None, None));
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
            program: name.into(),
            args: Vec::new(),
            env: Vec::new(),
            env_clear: Vec::new(),
            cwd: std::path::PathBuf::from(folder),
        };
        let worker =
            self.install_acp(name, launch, connector, startup, target, server.map(|s| (s, log)), note, session);
        Ok(worker)
    }

    #[allow(clippy::too_many_arguments)]
    fn install_acp(
        &mut self,
        name: &str,
        launch: crate::acp::AcpLaunch,
        connector: crate::acp::AcpConnector,
        startup_timeout: std::time::Duration,
        target: Option<crate::place::CallTarget>,
        fabric: Option<(String, crate::fabric::FabricCallLog)>,
        fabric_note: Option<String>,
        fabric_session: Option<Arc<crate::fabric::FabricSession>>,
    ) -> Arc<crate::acp_worker::AcpWorker> {
        let (fabric_server_name, fabric_log) = match fabric {
            Some((server, log)) => (Some(server), Some(log)),
            None => (None, None),
        };
        let worker = Arc::new(crate::acp_worker::AcpWorker::new(crate::acp_worker::AcpWorkerSetup {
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
        }));
        self.driver = Driver::Acp(worker.clone());
        self.settings.compaction.enabled = false;
        self.inspector.record("harness", serde_json::json!({ "acpAgent": name }));
        worker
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
    pub(super) fn begin_task(&mut self, text: &str, pulse: &PulseId, sink: &RuntimeSink) -> Option<TaskId> {
        let request = self.run.lock().unwrap().request.clone();
        let round = request.round;
        let id = request.task.clone().unwrap_or_else(ledger::new_task_id);
        let title = ledger::short_title(request.title.as_deref().unwrap_or(text));
        let running =
            LedgerEvent::State { task: id.clone(), at: ledger::now(), state: TaskState::Running, note: String::new() };
        let mut events = if round > 0 && self.ledger.get(&id).is_some() {
            let reopened = LedgerEvent::Reopened {
                task: id.clone(),
                at: ledger::now(),
                round,
                prompt: text.to_string(),
                pid: std::process::id(),
                pulse: Some(pulse.clone()),
            };
            vec![reopened, running]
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
            let mut events = vec![
                created,
                running,
                LedgerEvent::Titled { task: id.clone(), at: ledger::now(), title: title.clone() },
            ];
            // The task's notes are found from its record (decision D79).
            if let Some(workspace) = request.workspace.clone() {
                events.push(LedgerEvent::Workspace { task: id.clone(), at: ledger::now(), workspace });
            }
            events
        };
        // And the goal it serves, with the activation that started it (decision D85) and the
        // causal trace it is of (decision D121).
        let RunRequest { goal, activation, trace_id, .. } = request.clone();
        if goal.is_some() || activation.is_some() || trace_id.is_some() {
            events.push(LedgerEvent::Campaign { task: id.clone(), at: ledger::now(), goal, activation, trace_id });
        }
        // One write and one sync for the task's start, before its first model call (D120).
        if let Err(error) = self.ledger.append_all(&events) {
            self.raise(sink, Alert::new(AlertLevel::Error, format!("Task ledger write failed: {error}")));
            return None;
        }
        *self.task.lock().unwrap() = Some(id.clone());
        self.report_task(Some(crate::board_link::LinkTask {
            id: id.0.clone(),
            title,
            pulse: Some(pulse.0.clone()),
            activation: request.activation,
            trace_id: request.trace_id,
        }));
        Some(id)
    }

    fn report_task(&self, task: Option<crate::board_link::LinkTask>) {
        if let Some(board) = &self.board {
            board.task(task);
        }
    }

    /// Record how the run left its task, and hand the outcome back.
    pub(super) fn end_task(
        &mut self,
        task: Option<TaskId>,
        outcome: anyhow::Result<RunOutcome>,
        sink: &RuntimeSink,
    ) -> anyhow::Result<RunOutcome> {
        *self.task.lock().unwrap() = None;
        self.report_task(None);
        let Some(id) = task else { return outcome };
        // Stopped for a move of the hub: left running, for the next hub to take up.
        let stopped = outcome.as_ref().is_ok_and(|o| o.final_stop == Some(StopReason::Aborted));
        if stopped && self.handing_over.is_on() {
            return outcome.map(|mut outcome| {
                outcome.task = Some(id);
                outcome
            });
        }
        let (state, note) = match &outcome {
            Ok(outcome) => (
                TaskState::from_run(&outcome.status, outcome.final_stop == Some(StopReason::Aborted)),
                ledger::excerpt(&outcome.status.to_string()),
            ),
            Err(error) => (TaskState::Failed, ledger::excerpt(&format!("{error:#}"))),
        };
        let wake = outcome.as_ref().map(|o| o.wake.clone()).unwrap_or_default();
        let event = if state == TaskState::Running && !wake.is_empty() {
            // Continuing, with a way back: the scheduler owns the next step.
            let on = ledger::WaitPredicate::of_wakes(&wake);
            LedgerEvent::Waiting { task: id.clone(), at: ledger::now(), schedules: wake, note, on }
        } else {
            LedgerEvent::State { task: id.clone(), at: ledger::now(), state, note }
        };
        if let Err(error) = self.ledger.append(&event) {
            self.raise(sink, Alert::new(AlertLevel::Error, format!("Task ledger write failed: {error}")));
        }
        outcome.map(|mut outcome| {
            outcome.task = Some(id);
            outcome
        })
    }

    /// Continue a task a dead process left unfinished (Pi durable's resume): the lost attempt is
    /// counted, tool calls that were cut off are answered as interrupted instead of run again,
    /// and the run picks up from the session's transcript. Past `RESTART_LIMIT` attempts the task
    /// fails instead, so work that keeps killing the process ends.
    pub async fn resume_task(&mut self, id: &TaskId, sink: &RuntimeSink) -> anyhow::Result<RunOutcome> {
        let record = self.ledger.get(id).ok_or_else(|| anyhow!("No task {id} in the ledger"))?;
        if record.session_id != self.session_id() {
            return Err(anyhow!("Task {id} belongs to another session; open that session to resume it"));
        }
        if !record.is_interrupted() {
            return Err(anyhow!("Task {id} is {} and not interrupted", record.state.label()));
        }
        if record.attempts >= RESTART_LIMIT {
            let note = format!("interrupted {} times; not resumed again (restart limit)", record.attempts);
            self.ledger.append(&LedgerEvent::State {
                task: id.clone(),
                at: ledger::now(),
                state: TaskState::Failed,
                note: note.clone(),
            })?;
            self.raise(sink, Alert::new(AlertLevel::Error, format!("Task {id} failed: {note}")));
            return Err(anyhow!("Task {id} failed: {note}"));
        }
        self.ledger.append(&LedgerEvent::Resumed { task: id.clone(), at: ledger::now(), pid: std::process::id() })?;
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
            workspace: record.workspace.clone(),
            goal: record.goal_id.clone(),
            activation: record.spawned_by_activation.clone(),
            trace_id: record.trace_id.clone(),
            focus,
            ..Default::default()
        };
        let scope = self.begin_run(request, &record.prompt);
        let pulse = self.bus.publish(
            PulseSource::module("ledger"),
            record.pulse.clone(),
            PulsePayload::Delegated {
                delivery: Delivery::Prompt,
                text: format!("resume {id} (attempt {}): {}", record.attempts + 1, record.goal),
            },
        );
        self.inspector.record("harness", json!({ "taskResumed": id, "attempt": record.attempts + 1 }));
        *self.task.lock().unwrap() = Some(id.clone());
        self.report_task(Some(crate::board_link::LinkTask {
            id: id.0.clone(),
            title: record.title(),
            pulse: Some(pulse.0.clone()),
            activation: record.spawned_by_activation.clone(),
            trace_id: record.trace_id.clone(),
        }));
        self.inspector.set_cause(Some(pulse.clone()));
        let outcome = self.continue_interrupted(&record, &pulse, &scope, sink).await;
        self.inspector.set_cause(None);
        let outcome = self.end_task(Some(id.clone()), outcome, sink);
        self.end_run();
        if let Ok(outcome) = &outcome {
            self.reflect_on(&record.prompt, outcome);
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
        let prompt_seen =
            self.agent.messages.iter().any(|m| matches!(m, Message::User(u) if text_of(&u.content) == record.prompt));
        if !prompt_seen {
            // The process died before the prompt reached the session.
            return self.run_prompt(Some(Message::user_text(&record.prompt)), pulse, scope, sink).await;
        }
        // A reply cut off mid-stream ends in an aborted or errored message; it is not replayed.
        if let Some(Message::Assistant(last)) = self.agent.messages.last()
            && matches!(last.stop_reason, StopReason::Error | StopReason::Aborted)
        {
            self.agent.messages.pop();
        }
        self.answer_interrupted_calls(record);
        match self.agent.messages.last() {
            // The reply was complete; only its end state was lost.
            Some(Message::Assistant(last)) if last.tool_calls().is_empty() => {
                let last = last.clone();
                let status = status::parse(&last.text()).unwrap_or_else(|| status::synthesize(Some(&last)));
                if status.kind == status::StatusKind::Continuing && self.settings.max_continuations > 0 {
                    // It promised to go on and its process died: hold it to its word (D59).
                    let prompts = crate::prompt_book::PromptBook::new(&self.paths);
                    let nudge = Message::user_text(status::continue_nudge_with(&prompts, self.can_schedule()));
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
                    wake: Vec::new(),
                    citations: Default::default(),
                })
            }
            _ => self.run_prompt(None, pulse, scope, sink).await,
        }
    }

    /// Give every unanswered call of the last reply a result: cut off while running, or never started.
    fn answer_interrupted_calls(&mut self, record: &TaskRecord) {
        let Some(Message::Assistant(last)) =
            self.agent.messages.iter().rev().find(|m| matches!(m, Message::Assistant(_))).cloned()
        else {
            return;
        };
        let answered: Vec<String> = self
            .agent
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::ToolResult(r) => Some(r.tool_call_id.clone()),
                _ => None,
            })
            .collect();
        for call in last.tool_calls().into_iter().filter(|c| !answered.contains(&c.id)) {
            let text = if record.open_tools.iter().any(|t| t.call_id == call.id) {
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
            if let Err(error) = self.session.lock().unwrap().append_message(result.clone()) {
                self.inspector.alert(Alert::new(AlertLevel::Error, format!("Session write failed: {error}")));
            }
            self.agent.messages.push(result);
        }
    }
}

/// How an ACP session is opened on `node` (decision D110): the node starts the harness by its own
/// settings, and its lines become the connection the agent's client speaks over. The Fabric
/// session, when there is one, answers the requests of the endpoint the node serves; it ends with
/// the connection. What the harness last wrote reaches the client as its stderr.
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
            Ok(bridge(session, fabric))
        })
    })
}

/// The connection an `AcpClient` speaks over, made of a node's session.
fn bridge(
    mut session: nypi_node::NodeAcpSession,
    fabric: Option<Arc<crate::fabric::FabricSession>>,
) -> crate::acp::AcpConnection {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    let (err_ours, err_theirs) = tokio::io::duplex(1 << 14);
    let mcp_servers = session.mcp_server.iter().map(nypi_node::proto::McpServerConfig::to_value).collect();
    let serving = fabric.as_ref().map(|fabric| {
        let requests = std::mem::replace(&mut session.rx_fabric, tokio::sync::mpsc::unbounded_channel().1);
        // This connection's own: a later connection of the same session is served afresh.
        let conn = tokio_util::sync::CancellationToken::new();
        let serving = fabric.clone().serve(requests, session.tx_fabric.clone(), conn.clone());
        (serving, conn)
    });
    tokio::spawn(async move {
        let (their_read, mut their_write) = tokio::io::split(theirs);
        let mut err_write = err_theirs;
        let mut from_client = tokio::io::BufReader::new(their_read).lines();
        loop {
            tokio::select! {
                line = from_client.next_line() => match line {
                    Ok(Some(line)) => { let _ = session.tx_lines.send(line); }
                    // The client let go: the session ends.
                    _ => break,
                },
                said = session.rx_lines.recv() => match said {
                    Some(nypi_node::AcpIncoming::Line(line)) => {
                        if their_write.write_all(format!("{line}\n").as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    Some(nypi_node::AcpIncoming::Closed { reason, stderr_tail }) => {
                        let why = [reason, stderr_tail].into_iter().flatten().collect::<Vec<_>>().join("\n");
                        let _ = err_write.write_all(format!("{why}\n").as_bytes()).await;
                        break;
                    }
                    None => break,
                },
            }
        }
        if let Some((serving, conn)) = serving {
            // Calls of this connection still under way are withdrawn; the session lives on.
            conn.cancel();
            serving.abort();
        }
        drop(fabric);
        drop(session);
    });
    let (reader, writer) = tokio::io::split(ours);
    crate::acp::AcpConnection {
        reader: Box::new(reader),
        writer: Box::new(writer),
        child: None,
        stderr: Some(Box::new(err_ours)),
        mcp_servers,
    }
}
