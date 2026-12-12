//! The hub reconstructs its Principal queue from accepted triggers. The decision and task
//! already on disk take precedence over replay. A tool's external effect and its reply cannot
//! be committed together, so an interrupted dispatch with no receipt is reported as uncertain.

use std::collections::{HashMap, HashSet};
use std::io;

use super::{journal::*, runner::*, *};

/// Both the ACP bridge and the native loop pass this final gate before running a tool.
pub(super) struct BeforeDispatch {
    pub(super) current: CurrentSlot,
    pub(super) logs: Logs,
}

#[async_trait::async_trait]
impl nypi_agent::ToolGate for BeforeDispatch {
    async fn check(
        &self,
        call: &nypi_ai::ToolCall,
        _: &serde_json::Value,
        _: Option<&Focus>,
    ) -> Option<nypi_agent::Block> {
        let current = self.current.lock().unwrap();
        let why = match current.as_ref() {
            Some(current) => {
                let event =
                    ActivationEvent::Dispatching { at: now(), tool: call.name.clone(), call_id: call.id.clone() };
                self.logs.event(&current.id, &event).err()?.to_string()
            }
            None => "no active Principal activation".into(),
        };
        Some(nypi_agent::Block { reason: format!("could not record Principal dispatch: {why}"), terminate: true })
    }
}

/// The story is authoritative. An older hub wrote Created before its index, and a child can
/// claim its parent before either side of a join appears in the index.
fn pending_stories(paths: &Paths, index: &[ActivationLine]) -> io::Result<Vec<(String, Arc<Vec<ActivationEvent>>)>> {
    let mut indexed = HashMap::new();
    let mut ids = Vec::new();
    for line in index {
        if indexed.insert(line.id.clone(), line.state.as_str()).is_none() {
            ids.push(line.id.clone());
        }
    }
    match std::fs::read_dir(paths.activation_logs()) {
        Ok(entries) => {
            let mut orphans = Vec::new();
            for entry in entries {
                let path = entry?.path();
                if path.extension().is_some_and(|ext| ext == "jsonl")
                    && let Some(id) = path.file_stem().and_then(|id| id.to_str())
                    && !indexed.contains_key(id)
                {
                    orphans.push(id.to_owned());
                }
            }
            orphans.sort();
            ids.extend(orphans);
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    ids.into_iter()
        .filter(|id| !matches!(indexed.get(id).copied(), Some("finished" | "joined")))
        .map(|id| Ok((id.clone(), crate::jsonl::records(&paths.activation_log(&id))?)))
        .collect()
}

/// Rebuild the original batch or the user's joined conversation from the typed child trigger.
fn include(trigger: &mut Trigger, child: &Trigger) {
    match (trigger, child) {
        (first @ Trigger::TaskSettled(_), Trigger::TaskSettled(other)) => {
            let mut tasks: Vec<_> = first.settled_tasks().into_iter().cloned().collect();
            tasks.push(*other.clone());
            *first = Trigger::TaskSettledBatch { tasks };
        }
        (Trigger::TaskSettledBatch { tasks }, Trigger::TaskSettled(other)) => tasks.push(*other.clone()),
        (
            Trigger::UserSignal { conversation, attachments, .. },
            Trigger::UserSignal { conversation: more, attachments: given, .. },
        ) => {
            conversation.push('\n');
            conversation.push_str(more);
            for attachment in given {
                if !attachments.contains(attachment) {
                    attachments.push(attachment.clone());
                }
            }
        }
        _ => {}
    }
}

impl Runner {
    /// Called once in the hub before live wakes. A terminal story or a decision always wins.
    pub(super) fn recover(&mut self) -> io::Result<()> {
        let paths = self.parts.paths.clone();
        let index = crate::jsonl::records::<ActivationLine>(&paths.activations_index())?;
        let pending = pending_stories(&paths, &index)?;
        if pending.is_empty() {
            return Ok(());
        }
        let decisions = crate::jsonl::records::<Decision>(&paths.decisions())?;
        let decisions: HashMap<_, _> = decisions.iter().map(|d| (&d.activation_id, d)).collect();
        let ledger = crate::ledger::Ledger::new(paths.ledger()).try_snapshot()?;
        let created: HashSet<_> = index.iter().filter(|l| l.state == "created").map(|l| &l.id).collect();
        // Preserve the order of joins; a child's claim survives the loss of either descriptive entry.
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        let mut parents = HashMap::new();
        let mut linked = |child: &str, parent: &str| {
            if parents.insert(child.to_owned(), parent.to_owned()).is_none() {
                children.entry(parent.to_owned()).or_default().push(child.to_owned());
            }
        };
        for line in index.iter().filter(|l| l.state == "joined") {
            linked(&line.id, &line.summary);
        }
        for (id, story) in &pending {
            for event in story.iter() {
                match event {
                    ActivationEvent::JoinedTo { parent, .. } => linked(id, parent),
                    ActivationEvent::Joined { activation, .. } => linked(activation, id),
                    _ => {}
                }
            }
        }
        for (id, story) in pending {
            let Some(ActivationEvent::Created { at, trigger, trace_id, cause, .. }) = story.first() else {
                // An index reservation without a payload has not accepted a request.
                continue;
            };
            let mut trigger = trigger.as_ref().clone();
            for child in children.get(&id).into_iter().flatten() {
                let story = crate::jsonl::records::<ActivationEvent>(&paths.activation_log(child))?;
                if let Some(ActivationEvent::Created { trigger: other, .. }) = story.first() {
                    include(&mut trigger, other);
                }
            }
            let mut activation = Activation::of(Wake { id: id.clone(), trigger, cause: cause.clone() });
            activation.created = at.clone();
            if let Some(trace) = trace_id {
                activation.trace_id = trace.clone();
            }
            if !created.contains(&id) {
                self.logs.index(&activation, at.clone(), "created", String::new())?;
            }
            if let Some(parent) = parents.get(&id) {
                self.logs.moved(&activation, Transition::JoinedInto { into: parent.clone() })?;
                continue;
            }
            if let Some(ActivationEvent::Finished { at, summary, .. }) = story.last() {
                self.logs.index(&activation, at.clone(), "finished", summary.clone())?;
                continue;
            }
            if let Some(decision) = decisions.get(&id) {
                activation.tokens = decision.tokens;
                activation.cost = decision.cost;
                activation.spent = Spent {
                    model: decision.model.clone(),
                    run_ms: decision.duration_ms,
                    input: decision.input_tokens,
                    output: decision.output_tokens,
                    cache_read: decision.cache_read_tokens,
                    cache_write: decision.cache_write_tokens,
                };
                self.logs.moved(&activation, Transition::Finished { summary: decision.summary.clone() })?;
                continue;
            }
            self.restore(activation, &story, &ledger)?;
        }
        // A failure or last sibling may already have been accepted before the crash. Release
        // the same held dossiers its live arrival would release, before choosing the next turn.
        let leads: Vec<_> = self.queued.iter().flat_map(|a| a.trigger.settled_tasks().into_iter().cloned()).collect();
        let mut waiting = Vec::new();
        for held in std::mem::take(&mut self.held) {
            if leads.iter().any(|lead| held.goes_with(lead)) {
                self.queued.push(held.activation);
            } else {
                waiting.push(held);
            }
        }
        self.held = waiting;
        self.queued.sort_by_key(|a| a.priority);
        Ok(())
    }

    /// An in-flight model request may be retried only where the story proves no tool was admitted.
    fn restore(
        &mut self,
        mut activation: Activation,
        story: &[ActivationEvent],
        ledger: &std::collections::BTreeMap<crate::ledger::TaskId, crate::ledger::TaskRecord>,
    ) -> io::Result<()> {
        let tasks: Vec<_> = ledger
            .values()
            .filter(|t| t.spawned_by_activation.as_deref() == Some(&activation.id))
            .map(|t| t.id.0.clone())
            .collect();
        let uncertain = story.iter().any(|event| {
            matches!(
                event,
                ActivationEvent::Dispatching { .. }
                    | ActivationEvent::ToolResult { .. }
                    | ActivationEvent::StimulatedChat { .. }
                    | ActivationEvent::Started { guarded: false, .. }
            )
        });
        // Completed provider calls remain billable even when their tool result is uncertain.
        for event in story {
            if let ActivationEvent::AssistantTurn {
                model,
                duration_ms,
                input_tokens,
                cache_read_tokens,
                cache_write_tokens,
                output_tokens,
                cost,
                ..
            } = event
            {
                activation.tokens += input_tokens + output_tokens;
                activation.cost += cost;
                activation.spent.run_ms += duration_ms;
                activation.spent.input += input_tokens;
                activation.spent.cache_read += cache_read_tokens;
                activation.spent.cache_write += cache_write_tokens;
                activation.spent.output += output_tokens;
                if !model.is_empty() {
                    activation.spent.model.clone_from(model);
                }
            }
        }
        if uncertain || !tasks.is_empty() {
            let summary = if tasks.is_empty() {
                "The hub restarted during this activation. A tool may have acted. Its outcome needs reconciliation."
                    .to_owned()
            } else {
                format!(
                    "The hub restarted after this activation started ledger tasks {}. Their records carry the work.",
                    tasks.join(", ")
                )
            };
            let decision = Decision {
                activation_id: activation.id.clone(),
                at: now(),
                topic: activation.topic.clone(),
                priority: activation.priority.label().into(),
                trigger_kind: activation.trigger.kind().into(),
                trace_id: Some(activation.trace_id.clone()),
                disposition: "interrupted".into(),
                summary: summary.clone(),
                tasks_touched: tasks,
                tokens: activation.tokens,
                cost: activation.cost,
                model: activation.spent.model.clone(),
                duration_ms: activation.spent.run_ms,
                input_tokens: activation.spent.input,
                cache_read_tokens: activation.spent.cache_read,
                cache_write_tokens: activation.spent.cache_write,
                output_tokens: activation.spent.output,
                ..Default::default()
            };
            let seq = self.journal.append(decision.clone())?;
            self.logs.moved(&activation, Transition::Finished { summary: summary.clone() })?;
            (self.parts.finished)(Decision { seq, ..decision });
            self.parts.inspector.alert(crate::inspector::Alert::new(
                crate::inspector::AlertLevel::Warning,
                format!("{}: {summary}", activation.id),
            ));
            return Ok(());
        }
        // A scheduled activation can survive both sides of the schedule's start receipt.
        // Its accepted story owns the request even when the schedule has consumed the offer.
        activation.recovered = Some(if story.iter().any(|e| matches!(e, ActivationEvent::Started { .. })) {
            Recovered::Started
        } else {
            Recovered::Queued
        });
        if let Trigger::TaskSettled(s) = &activation.trigger
            && s.done()
            && s.brief.review_policy == crate::task_pool::ReviewPolicy::BatchUnlessFailed
        {
            let siblings: Vec<_> = ledger
                .values()
                .filter(|t| {
                    t.id.0 != s.ledger_id()
                        && t.awaits_settlement()
                        && ((s.brief.goal.is_some() && t.goal_id == s.brief.goal)
                            || (s.brief.spawned_by_activation.is_some()
                                && t.spawned_by_activation == s.brief.spawned_by_activation))
                })
                .map(|t| t.id.clone())
                .collect();
            if !siblings.is_empty() {
                let now = tokio::time::Instant::now();
                let age = chrono::DateTime::parse_from_rfc3339(&activation.created)
                    .ok()
                    .and_then(|at| (chrono::Utc::now() - at.to_utc()).to_std().ok())
                    .unwrap_or_default();
                let until = now + self.parts.batch_hold.saturating_sub(age);
                self.held.push(Held { since: now, until, why: HoldReason::RecoveredSiblings(siblings), activation });
                return Ok(());
            }
        }
        // Admission already happened. A smaller queue limit at restart may not evict it.
        self.queued.push(activation);
        Ok(())
    }
}
