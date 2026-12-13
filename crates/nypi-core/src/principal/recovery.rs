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
/// A child that was itself a batch (siblings joined before it was) brings every task it holds.
fn include(trigger: &mut Trigger, child: &Trigger) {
    match (trigger, child) {
        (
            first @ (Trigger::TaskSettled(_) | Trigger::TaskSettledBatch { .. }),
            Trigger::TaskSettled(_) | Trigger::TaskSettledBatch { .. },
        ) => {
            let mut tasks: Vec<_> = first.settled_tasks().into_iter().cloned().collect();
            tasks.extend(child.settled_tasks().into_iter().cloned());
            *first = Trigger::TaskSettledBatch { tasks };
        }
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

/// Whether `story` shows `settled`'s round already told to the user (`let_go_unreviewed`).
fn told_in(story: &[ActivationEvent], settled: &Settled) -> bool {
    story.iter().any(|event| match event {
        ActivationEvent::StimulatedChat { stimulus, .. } => match stimulus.task_rounds.get(settled.ledger_id()) {
            Some(round) => *round == settled.round,
            None => stimulus.task_rounds.is_empty() && stimulus.task_ids.iter().any(|id| id == settled.ledger_id()),
        },
        _ => false,
    })
}

/// Every activation joined into `parent`, and into those, depth first in the order they joined:
/// a review waiting in the queue takes later settlements, and may itself be joined into another.
fn descendants(children: &HashMap<String, Vec<String>>, parent: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen = HashSet::from([parent.to_owned()]);
    let mut stack: Vec<&String> = children.get(parent).into_iter().flatten().rev().collect();
    while let Some(child) = stack.pop() {
        if seen.insert(child.clone()) {
            found.push(child.clone());
            stack.extend(children.get(child).into_iter().flatten().rev());
        }
    }
    found
}

impl Runner {
    /// Called once in the hub before live wakes. A terminal story or a decision always wins.
    pub(super) fn recover(&mut self) -> io::Result<()> {
        let paths = self.parts.paths.clone();
        let index = crate::jsonl::records::<ActivationLine>(&paths.activations_index())?;
        let pending = pending_stories(&paths, &index)?;
        let direct = self.direct.pending()?;
        if pending.is_empty() && direct.is_empty() {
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
        // Everything recovery reads is read before it writes or tells anything: a story, a
        // child's story, the ledger, or chat's turns that does not read fails the start with
        // nothing changed, and the next start finds the same work waiting.
        let mut accepted = Vec::new();
        for (id, story) in pending {
            let Some(ActivationEvent::Created { at, trigger, trace_id, cause, .. }) = story.first() else {
                // An index reservation without a payload has not accepted a request.
                continue;
            };
            let mut trigger = trigger.as_ref().clone();
            for child in descendants(&children, &id) {
                let story = crate::jsonl::records::<ActivationEvent>(&paths.activation_log(&child))?;
                if let Some(ActivationEvent::Created { trigger: other, .. }) = story.first() {
                    include(&mut trigger, other);
                }
            }
            let mut activation = Activation::of(Wake { id: id.clone(), trigger, cause: cause.clone() });
            activation.created = at.clone();
            if let Some(trace) = trace_id {
                activation.trace_id = trace.clone();
            }
            accepted.push((activation, story));
        }
        // A direct delivery chat already told (its turn names the delivery) whose journal line a
        // crash cut off: only its receipt is written, and the user is not told it a second time.
        let told: HashSet<String> = if direct.iter().any(|waiting| !decisions.contains_key(&waiting.id)) {
            crate::chat::try_turns(&paths)?
                .iter()
                .filter(|turn| turn.origin == "principalStimulus")
                .filter_map(|turn| turn.stimulus.as_ref()?.direct.clone())
                .collect()
        } else {
            HashSet::new()
        };
        // A review that failed made its retry durable before it was finished (`Runner::finish`):
        // the retry's settlements carry a higher `review_attempts` for the same task and round.
        // One left open beside its retry by a crash is closed here, not reviewed a second time.
        let mut attempts: HashMap<(String, u32), u8> = HashMap::new();
        for (activation, _) in &accepted {
            for settled in activation.trigger.settled_tasks() {
                let seen = attempts.entry((settled.ledger_id().to_owned(), settled.round)).or_default();
                *seen = (*seen).max(settled.review_attempts);
            }
        }
        let covered = |settled: &Settled| {
            attempts
                .get(&(settled.ledger_id().to_owned(), settled.round))
                .is_some_and(|seen| *seen > settled.review_attempts)
        };
        for (mut activation, story) in accepted {
            let id = activation.id.clone();
            let at = activation.created.clone();
            if !created.contains(&id) {
                self.logs.index(&activation, at, "created", String::new())?;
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
            let settled = activation.trigger.settled_tasks();
            if settled.iter().any(|settled| covered(settled)) {
                // A batch can mix attempts: its first-time tasks went to the retry, while one
                // already reviewed twice was to be told as it stands. What the retry does not
                // hold, the story does not show told, and no later round took over is told now.
                let uncovered = settled
                    .into_iter()
                    .filter(|settled| {
                        !covered(settled)
                            && !told_in(&story, settled)
                            && ledger
                                .get(&crate::ledger::TaskId(settled.ledger_id().to_owned()))
                                .is_none_or(|record| record.round <= settled.round)
                    })
                    .cloned()
                    .collect();
                self.superseded(activation, uncovered)?;
                continue;
            }
            self.restore(activation, &story, &ledger)?;
        }
        // Direct settlements accepted before the stop: one whose delivery the journal holds was
        // told (only its receipt in `direct.json` was left), one chat's turns show told gets its
        // receipt, and the others are delivered now, before any live wake, under their own id.
        for waiting in direct {
            if decisions.contains_key(&waiting.id) {
                self.direct.delivered(&waiting.id)?;
            } else if told.contains(&waiting.id) {
                self.direct_receipt(&waiting.id, &waiting.settled)?;
            } else {
                self.deliver_direct(&waiting.id, &waiting.settled);
            }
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

    /// A review whose retry was accepted before the hub stopped: its end is written as the
    /// retry's start, and its tasks are the retry's to review.
    /// `uncovered` are the tasks its retry does not hold: they are let go and told first.
    fn superseded(&mut self, activation: Activation, uncovered: Vec<Settled>) -> io::Result<()> {
        if !uncovered.is_empty() {
            self.let_go_unreviewed(
                &activation,
                uncovered,
                "A task finished, but reviewing it failed with a model or network error",
                "The Principal could not review it, twice, and the hub restarted before the user was told.".into(),
            );
        }
        let summary = "The review failed and the hub restarted before it was closed; it is reviewed again.".to_owned();
        let decision = Decision {
            activation_id: activation.id.clone(),
            at: now(),
            topic: activation.topic.clone(),
            priority: activation.priority.label().into(),
            trigger_kind: activation.trigger.kind().into(),
            trace_id: Some(activation.trace_id.clone()),
            disposition: "error".into(),
            summary: summary.clone(),
            ..Default::default()
        };
        let seq = self.journal.append(decision.clone())?;
        self.logs.moved(&activation, Transition::Finished { summary })?;
        (self.parts.finished)(Decision { seq, ..decision });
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
