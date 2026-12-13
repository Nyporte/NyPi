//! Compaction of a runtime's session (Pi's algorithm and checkpoint prompt, decision D45): the
//! `Compactor` the runtime and its mid-run turn hook share, which plans, summarizes, persists the
//! checkpoint, and tells the front end, the board, and the audit log; and the runtime's own
//! entry points, before a prompt and on demand.

use super::*;

/// What compacting the session needs, shared by the runtime and its mid-run turn hook.
#[derive(Clone)]
pub(super) struct Compactor {
    session: Arc<Mutex<SessionStore>>,
    pub(super) inspector: Arc<Inspector>,
    bus: PulseBus,
    board: Option<Arc<crate::board_link::BoardLink>>,
    /// The run under way, told when a compaction went through, for the observer of its course.
    run: Arc<Mutex<RunState>>,
    /// The user's versions of the summary prompts (decision D106).
    prompts: crate::prompt_book::PromptBook,
}

impl Compactor {
    /// Tell the front end and the board.
    fn emit(&self, sink: &RuntimeSink, event: RuntimeEvent) {
        if let Some(board) = &self.board {
            board.event(&event);
        }
        let _ = sink.send(event);
    }

    /// Summarize older history and return the model context that follows. Errors are reported as
    /// alerts and returned.
    pub(super) async fn compact(
        &self,
        config: &AgentConfig,
        settings: &crate::config::CompactionSettings,
        retry: &nypi_ai::retry::RetryPolicy,
        reason: &str,
        sink: &RuntimeSink,
        abort: CancellationToken,
    ) -> anyhow::Result<Vec<Message>> {
        let plan = {
            let session = self.session.lock().unwrap();
            compaction::plan(&session, settings.keep_recent_tokens)
        };
        let Some(plan) = plan else { return Err(anyhow!("Nothing to compact yet")) };
        self.emit(sink, RuntimeEvent::CompactionStart { reason: reason.to_string() });
        let result = compaction::summarize(
            &plan,
            &self.prompts,
            &config.model,
            self.inspector.metered(
                crate::oneshot::ModelService::Compaction,
                &config.stream_fn,
                self.inspector.service_origin(),
            ),
            config.api_key.clone(),
            settings.reserve_tokens,
            retry,
            abort,
            |progress| {
                let notice = RetryNotice::summarization(progress, reason);
                report_retry(&self.inspector, self.board.as_deref(), sink, notice)
            },
        )
        .await;
        let outcome = result.and_then(|summary| {
            let mut session = self.session.lock().unwrap();
            session
                .append_compaction(summary, plan.first_kept_entry_id.clone(), plan.tokens_before, None)
                .context("Cannot persist compaction")?;
            Ok(session.context().messages)
        });
        match outcome {
            Ok(messages) => {
                self.inspector.record(
                    "harness",
                    json!({ "compaction": { "tokensBefore": plan.tokens_before, "reason": reason } }),
                );
                self.emit(sink, RuntimeEvent::CompactionEnd { tokens_before: plan.tokens_before, error: None });
                self.run.lock().unwrap().compacted = true;
                Ok(messages)
            }
            Err(error) => {
                let message = format!("{error:#}");
                self.emit(
                    sink,
                    RuntimeEvent::CompactionEnd { tokens_before: plan.tokens_before, error: Some(message.clone()) },
                );
                raise(&self.bus, &self.inspector, sink, Alert::new(AlertLevel::Error, message.clone()));
                Err(anyhow!(message))
            }
        }
    }

    /// Wait until the session holds `message`. The event forwarder persists messages as they end,
    /// a moment after the agent loop moves on; a compaction planned before then would drop them.
    pub(super) async fn persisted(&self, message: &Message) -> bool {
        for _ in 0..PERSIST_WAIT_TRIES {
            if self.session.lock().unwrap().entry_id_of(message).is_some() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }
}

/// Up to 5 s for the forwarder to persist the newest message before a mid-run compaction.
const PERSIST_WAIT_TRIES: usize = 500;

/// Record a retry in the audit log and tell the front end and the board.
pub(super) fn report_retry(
    inspector: &Inspector,
    board: Option<&crate::board_link::BoardLink>,
    sink: &RuntimeSink,
    notice: RetryNotice,
) {
    inspector.record("harness", json!({ "retry": &notice }));
    let event = RuntimeEvent::Retry { notice };
    if let Some(board) = board {
        board.event(&event);
    }
    let _ = sink.send(event);
}

impl Runtime {
    /// Compact when the context is nearly full, within the run's abort scope `cancel`.
    pub(super) async fn compact_if_needed(&mut self, reason: &str, cancel: &CancellationToken, sink: &RuntimeSink) {
        let tokens = compaction::context_tokens(&self.agent.messages);
        if compaction::should_compact(tokens, &self.agent.config.model, &self.settings.compaction) {
            let _ = self.compact_within(reason, cancel, sink).await;
        }
    }

    /// Summarize older history now, as a job of its own: an abort from now on stops it. Errors
    /// are reported as alerts and returned.
    pub async fn compact(&mut self, reason: &str, sink: &RuntimeSink) -> anyhow::Result<()> {
        let abort = self.agent.handle().begin_scope();
        self.compact_within(reason, &abort, sink).await
    }

    /// Summarize older history within the abort scope `cancel`.
    pub(super) async fn compact_within(
        &mut self,
        reason: &str,
        cancel: &CancellationToken,
        sink: &RuntimeSink,
    ) -> anyhow::Result<()> {
        let settings = (&self.settings.compaction, &self.settings.retry);
        let messages =
            self.compactor().compact(&self.agent.config, settings.0, settings.1, reason, sink, cancel.clone()).await?;
        self.agent.messages = messages;
        Ok(())
    }

    pub(super) fn compactor(&self) -> Compactor {
        Compactor {
            session: self.session.clone(),
            inspector: self.inspector.clone(),
            bus: self.bus.clone(),
            board: self.board.clone(),
            run: self.run.clone(),
            prompts: crate::prompt_book::PromptBook::new(&self.paths),
        }
    }
}
