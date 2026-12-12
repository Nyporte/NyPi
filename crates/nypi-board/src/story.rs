//! A task's story on the wire (`/api/task/:id`, and the worker's spans of a trace): the read
//! model's telling (`read_model::story`) with what the board adds from beside the log: the goal and
//! plan it serves, its workspace's notes, the evidence its report cites, and the Principal's
//! verdicts (decisions D85 to D87, D135). Kept in the board's `ReadCache` for each state of what it
//! is read from, whichever page asked.

use std::collections::BTreeMap;
use std::path::Path;

use nypi_board_proto::{
    EvidenceAction, EvidenceEntry, EvidenceManifest, NoteWhat, PinnedNote, StoryStep, TaskDetail, TaskRef, Tone,
};
use nypi_core::config::Paths;
use nypi_core::evidence::{Action, Manifest};
use nypi_core::ledger::{self, Ledger, Standing, TaskId, TaskRecord, TaskState};
use nypi_core::read_model::audit::ms_of;
use nypi_core::read_model::story::{self, Noted, Step, Story};
use nypi_core::read_model::{Inputs, ReadCache, activations};
use nypi_vault::secrets::SecretScrubber;
use nypi_vault::vault::Vault;
use serde_json::Value;

use super::records::standing;

/// The manifest as a person reads it (decision D159): each cited step typed, its texts scrubbed
/// and cut as the core cuts them; the Principal's text of the same manifest is not sent.
fn evidence(manifest: &Manifest, scrubber: &SecretScrubber) -> EvidenceManifest {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let entries = manifest
        .cited
        .iter()
        .map(|step| EvidenceEntry {
            reference: step.reference.clone(),
            action: match step.action() {
                Action::Command => EvidenceAction::Command,
                Action::Write => EvidenceAction::Write,
                Action::Edit => EvidenceAction::Edit,
                Action::Delete => EvidenceAction::Delete,
                Action::Move => EvidenceAction::Move,
                Action::Read => EvidenceAction::Read,
                Action::Search => EvidenceAction::Search,
                Action::Request => EvidenceAction::Request,
                Action::Other => EvidenceAction::Other,
            },
            tool: step.fabric.clone().unwrap_or_else(|| step.tool.clone()),
            device: step.device.clone(),
            headline: scrubber.scrub(&step.headline()),
            call: scrubber.scrub(&step.call_text()),
            output: scrubber.scrub(&step.output_text()),
            ok: !step.is_error,
            duration_ms: step.duration_ms,
        })
        .collect();
    EvidenceManifest {
        entries,
        run_steps: count(manifest.run_steps),
        file_changes: count(manifest.file_changes),
        last_change: manifest.last_change.as_ref().map(|mark| mark.reference.clone()),
        checked_after: manifest.checked_after.as_ref().map(|mark| mark.reference.clone()),
    }
}

/// Audit records another view has read already, from `from` on: a trace's detail reads them once
/// for its spans and every task's story.
#[derive(Clone, Copy)]
pub struct Known<'a> {
    pub records: &'a [Value],
    pub from: i64,
    /// The ledger as it stood before they were read.
    pub tasks: &'a BTreeMap<TaskId, TaskRecord>,
    /// The log's files, stamped before they were read.
    pub inputs: &'a Inputs,
}

impl Known<'_> {
    /// Whether they hold all of `task`'s story: they go back to before it began, and it stands now
    /// as it did when they were read.
    fn whole(&self, task: &TaskRecord) -> bool {
        let began = ms_of(&task.created).is_some_and(|at| at - story::LEAD.num_milliseconds() >= self.from);
        let same = self.tasks.get(&task.id).is_some_and(|then| {
            (then.state, &then.heartbeat_at, &then.pulses) == (task.state, &task.heartbeat_at, &task.pulses)
        });
        began && same
    }
}

/// The story of task `id` (decision D127): of one under way, made anew when the newest audit file
/// or a file of its own changed, and at least every ten seconds; of one that rests, when what it
/// was made from changed. `known` spares a build of its own scan of the log.
pub fn kept(
    reads: &ReadCache,
    paths: &Paths,
    id: &str,
    secrets: &SecretScrubber,
    known: Option<&Known>,
) -> std::io::Result<Option<TaskDetail>> {
    let tasks = Ledger::new(paths.ledger()).try_snapshot()?;
    let Some(task) = tasks.get(&TaskId(id.to_string())) else { return Ok(None) };
    // How a task stands is in part whether its process lives, which no file says; a child's shows
    // in its parent's story.
    let standing = |task: &TaskRecord| task.standing(ledger::process_alive);
    let mut salt = standing(task).label().to_string();
    let mut moving = !matches!(standing(task), Standing::Interrupted) && !task.state.is_terminal();
    for child in tasks.values().filter(|other| other.parent.as_ref() == Some(&task.id)) {
        salt.push_str(standing(child).label());
        moving |= standing(child) == Standing::Running;
    }
    if moving {
        let tick = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 10);
        salt.push_str(&format!("@{tick}"));
    }
    reads.try_view(&paths.home, &format!("story:{id}"), &salt, |inputs| {
        build(reads, paths, id, moving, secrets, known, inputs)
    })
}

/// A task's story as its records, the ledger, and its workspace tell it, recording every file read.
fn build(
    reads: &ReadCache,
    paths: &Paths,
    id: &str,
    moving: bool,
    secrets: &SecretScrubber,
    known: Option<&Known>,
    inputs: &mut Inputs,
) -> std::io::Result<Option<TaskDetail>> {
    inputs.read(paths.ledger());
    let tasks = Ledger::new(paths.ledger()).try_snapshot()?;
    let Some(task) = tasks.get(&TaskId(id.to_string())) else { return Ok(None) };
    let story = match known.filter(|known| known.whole(task)) {
        Some(known) => {
            if moving {
                inputs.read_before(known.inputs);
            }
            story::tell(&tasks, task, known.records)
        }
        None => {
            if moving && let Some(newest) = nypi_core::audit_log::audit_files(&paths.audit(), 1)?.into_iter().next() {
                inputs.read(newest);
            }
            story::load(reads, paths, &tasks, task)?
        }
    };
    let mut detail = detail(&tasks, task, story, ledger::process_alive);
    beside(reads, paths, task, &mut detail, secrets, inputs);
    Ok(Some(detail))
}

/// The story as the page shows it, with the tasks around it.
pub fn detail(
    tasks: &BTreeMap<TaskId, TaskRecord>,
    task: &TaskRecord,
    story: Story,
    alive: impl Fn(u32) -> bool,
) -> TaskDetail {
    let reference = |task: &TaskRecord| TaskRef { id: task.id.0.clone(), goal: task.title() };
    let children: Vec<&TaskRecord> = tasks.values().filter(|t| t.parent.as_ref() == Some(&task.id)).collect();
    let mut detail = TaskDetail {
        id: task.id.0.clone(),
        goal: task.title(),
        prompt: ledger::own_brief(&task.prompt).to_string(),
        state: standing(task.standing(&alive)),
        note: nypi_core::status::note_text(&task.note).to_string(),
        origin: task.origin.clone(),
        created: task.created.clone(),
        updated: task.heartbeat_at.clone(),
        attempts: task.attempt(),
        parent: task.parent.as_ref().and_then(|parent| tasks.get(parent)).map(reference),
        children: children.iter().map(|child| reference(child)).collect(),
        usage: usage(&story.usage),
        steps: story.steps.into_iter().map(step).collect(),
        ..TaskDetail::default()
    };
    if detail.steps.is_empty() {
        let (at, text, from) = (task.created.clone(), task.prompt.clone(), task.origin.clone());
        detail.steps.push(StoryStep::Prompt { at, text, from });
    }
    for child in children {
        let (at, state) = (child.created.clone(), standing(child.standing(&alive)));
        place(&mut detail.steps, StoryStep::Child { at, task: reference(child), state });
    }
    detail
}

fn step(step: Step) -> StoryStep {
    match step {
        Step::Prompt { at, text, from } => StoryStep::Prompt { at, text, from },
        Step::Said { at, model, text, thinking, usage, error } => {
            StoryStep::Said { at, model, text, thinking, usage: self::usage(&usage), error }
        }
        Step::Tool(tool) => StoryStep::Tool {
            at: tool.at,
            call_id: tool.call_id,
            name: tool.name,
            summary: nypi_core::flight::argument_summary(&tool.arguments),
            arguments: serde_json::to_string_pretty(&tool.arguments).unwrap_or_default(),
            output: tool.output,
            truncated: tool.truncated,
            is_error: tool.is_error,
            duration_ms: tool.duration_ms,
            device: tool.arguments["device"].as_str().filter(|device| !device.is_empty()).map(str::to_string),
        },
        Step::Note { at, tone, what, detail } => {
            let tone = match tone {
                story::Tone::Plain => Tone::Plain,
                story::Tone::Good => Tone::Good,
                story::Tone::Warning => Tone::Warning,
                story::Tone::Bad => Tone::Bad,
            };
            StoryStep::Note { at, tone, what: note_what(what), detail }
        }
        Step::Steer { at, text } => StoryStep::Steer { at, text },
        // As the run's record says it; a status this version does not know is the catch-all.
        Step::Ended { at, status, text, answer } => {
            StoryStep::Ended { at, status: nypi_board_proto::read_tag(&status), text, answer }
        }
    }
}

/// What a note is of, on the wire (decision D158).
fn note_what(noted: Noted) -> NoteWhat {
    match noted {
        Noted::StoppedOnBoard => NoteWhat::StoppedOnBoard,
        Noted::Steered { from } => NoteWhat::Steered { from },
        Noted::FollowUp { from } => NoteWhat::FollowUp { from },
        Noted::MemoriesAttached => NoteWhat::MemoriesAttached,
        Noted::Alert { level } => NoteWhat::Alert { level: nypi_board_proto::read_tag(&level) },
        Noted::ApprovalAsked { tool } => NoteWhat::ApprovalAsked { tool },
        Noted::ApprovalAnswered { approved } => NoteWhat::ApprovalAnswered { approved },
        Noted::Retry { attempt, max_attempts, delay_ms } => NoteWhat::Retry { attempt, max_attempts, delay_ms },
        Noted::CameThrough { attempts } => NoteWhat::CameThrough { attempts },
        Noted::GaveUp { attempts } => NoteWhat::GaveUp { attempts },
        Noted::Compacted { tokens_before } => NoteWhat::Compacted { tokens_before },
        Noted::ModelChanged => NoteWhat::ModelChanged,
        Noted::Resumed { attempt } => NoteWhat::Resumed { attempt },
        Noted::Recovered => NoteWhat::Recovered,
    }
}

/// Put a step where it falls in the story.
fn place(steps: &mut Vec<StoryStep>, step: StoryStep) {
    fn at(step: &StoryStep) -> &str {
        match step {
            StoryStep::Prompt { at, .. }
            | StoryStep::Said { at, .. }
            | StoryStep::Tool { at, .. }
            | StoryStep::Note { at, .. }
            | StoryStep::Child { at, .. }
            | StoryStep::Ended { at, .. }
            | StoryStep::Steer { at, .. }
            | StoryStep::Review { at, .. } => at,
        }
    }
    let position = steps.iter().position(|other| at(other) > at(&step)).unwrap_or(steps.len());
    steps.insert(position, step);
}

/// What a story has beside the log (decisions D85, D86): the goal and activation it is for, where
/// it works, the plan and workspace it works under, the evidence, and the Principal's verdicts on
/// its reports, each where it fell. Every file it reads is recorded in `inputs` first.
fn beside(
    reads: &ReadCache,
    paths: &Paths,
    task: &TaskRecord,
    detail: &mut TaskDetail,
    scrubber: &SecretScrubber,
    inputs: &mut Inputs,
) {
    detail.goal_id = task.goal_id.clone();
    detail.activation = task.spawned_by_activation.clone();
    let folder = |path: &str| {
        Path::new(path).file_name().map_or_else(|| path.to_string(), |name| name.to_string_lossy().into_owned())
    };
    detail.place = match &task.remote {
        Some(remote) => format!("{} on {}", folder(&remote.folder), remote.device),
        None => task.cwd.display().to_string(),
    };
    inputs.read(paths.goals());
    let vault = Vault::open_existing(&paths.vault()).ok();
    // Read from disk through the vault's own checks, not through its index: a worker writes these
    // as it goes. A note not there yet is an input too, so it shows once it is.
    let mut note = |path: String| {
        let vault = vault.as_ref()?;
        if let Ok(file) = vault.resolve(&path) {
            inputs.read(file);
        }
        vault.read(&path).ok().map(|text| PinnedNote { path, text: scrubber.scrub(&text) })
    };
    detail.plan =
        task.goal_id.as_deref().and_then(|goal| nypi_core::campaign::plan_path(paths, goal)).and_then(&mut note);
    if let Some(workspace) = &task.workspace {
        let mut text = |name: &str| note(format!("{workspace}/{name}")).map(|note| note.text);
        detail.brief = text("brief.md");
        detail.findings = text("findings.md");
        detail.report = text(nypi_core::evidence::REPORT_FILE);
    }
    if vault.is_none() {
        inputs.read(paths.vault());
    }
    // What the Principal reviews it by: the manifest the harness draws from its session (D87).
    if let Some(session) = &task.session_path {
        inputs.read(session);
    }
    if let Some(steps) = nypi_core::evidence::task_steps(reads, paths, &task.id) {
        let answer = detail.steps.iter().rev().find_map(|step| match step {
            StoryStep::Ended { answer, .. } => Some(answer.as_str()),
            _ => None,
        });
        let cited_in = format!("{}\n{}", detail.report.as_deref().unwrap_or_default(), answer.unwrap_or_default());
        let manifest = nypi_core::evidence::manifest(&steps, &cited_in);
        let done = task.state == TaskState::Done;
        detail.verified_refs = manifest.cited.iter().map(|step| step.reference.clone()).collect();
        detail.unknown_refs = manifest.unknown.clone();
        detail.unchecked_change = done && manifest.unchecked_change();
        detail.manifest = Some(evidence(&manifest, scrubber));
    }
    inputs.read(paths.decisions());
    for (decision, sent_back) in activations::reviews(reads, paths, &task.id.0) {
        inputs.read(paths.activation_log(&decision.activation_id));
        detail.rounds += u32::from(sent_back);
        place(
            &mut detail.steps,
            StoryStep::Review {
                at: decision.at,
                activation: decision.activation_id,
                accepted: !sent_back,
                summary: decision.summary,
            },
        );
    }
}

/// What was spent, as the wire carries it.
pub fn usage(usage: &nypi_core::read_model::Usage) -> nypi_board_proto::Usage {
    nypi_board_proto::Usage {
        input_tokens: usage.input_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_write_tokens: usage.cache_write_tokens,
        output_tokens: usage.output_tokens,
        cost: usage.cost,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::fixture::{Home, task};
    use super::*;

    fn task_detail(
        tasks: &BTreeMap<TaskId, TaskRecord>,
        id: &str,
        records: &[Value],
        alive: impl Fn(u32) -> bool,
    ) -> Option<TaskDetail> {
        let task = tasks.get(&TaskId(id.to_string()))?;
        Some(detail(tasks, task, story::tell(tasks, task, records), alive))
    }

    fn record(seq: u64, ts: &str, source: &str, payload: Value, cause: Option<&str>) -> Value {
        let mut record = json!({ "ts": ts, "session": "s1", "seq": seq, "source": source, "payload": payload });
        if let Some(cause) = cause {
            record["cause"] = json!(cause);
        }
        record
    }

    fn pulse(id: &str, causation: Option<&str>, payload: Value) -> Value {
        json!({ "id": id, "causation": causation, "source": { "type": "userInput", "channel": "tui" }, "payload": payload })
    }

    #[test]
    fn a_task_reads_as_a_story_with_tool_results_and_its_child() {
        let mut tasks = BTreeMap::new();
        tasks.insert(TaskId("t1".into()), task("t1", TaskState::Done, None, "s1"));
        let mut child = task("t2", TaskState::Done, Some("t1"), "s2");
        child.created = "2026-11-05T10:00:30+00:00".into();
        tasks.insert(TaskId("t2".into()), child);
        let root = "pulse-t1";
        let usage =
            json!({ "input": 100, "output": 20, "cacheRead": 300, "cacheWrite": 100, "cost": { "total": 0.01 } });
        let records = vec![
            record(
                0,
                "2026-11-05T09:00:00+00:00",
                "pulse",
                pulse("old", None, json!({ "kind": "userMessage", "text": "earlier" })),
                None,
            ),
            record(
                1,
                "2026-11-05T09:59:59+00:00",
                "pulse",
                pulse(root, None, json!({ "kind": "userMessage", "delivery": "prompt", "text": "fix the build" })),
                None,
            ),
            record(
                2,
                "2026-11-05T10:00:01+00:00",
                "agent",
                json!({ "type": "message_end", "message": { "role": "assistant", "model": "m", "usage": usage, "stopReason": "toolUse",
                "content": [ { "type": "thinking", "thinking": "look first" }, { "type": "toolCall", "id": "c1", "name": "bash", "arguments": { "command": "cargo build" } } ] } }),
                Some(root),
            ),
            record(
                3,
                "2026-11-05T10:00:02+00:00",
                "pulse",
                pulse(
                    "p3",
                    Some(root),
                    json!({ "kind": "toolFinished", "callId": "c1", "tool": "bash", "isError": true, "durationMs": 1500 }),
                ),
                None,
            ),
            record(
                4,
                "2026-11-05T10:00:02+00:00",
                "agent",
                json!({ "type": "message_end", "message": { "role": "toolResult", "toolCallId": "c1", "toolName": "bash", "isError": true, "content": [ { "type": "text", "text": "error[E0425]" } ] } }),
                Some(root),
            ),
            record(
                5,
                "2026-11-05T10:00:03+00:00",
                "harness",
                json!({ "retry": { "type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "errorMessage": "overloaded" } }),
                Some(root),
            ),
            json!({ "ts": "2026-11-05T10:01:00+00:00", "session": "s2", "seq": 1, "source": "agent", "cause": root,
                "payload": { "type": "message_end", "message": { "role": "assistant", "content": [ { "type": "text", "text": "child work" } ] } } }),
            record(
                6,
                "2026-11-05T10:02:00+00:00",
                "pulse",
                pulse(
                    "p6",
                    Some(root),
                    json!({ "kind": "runSettled", "status": { "kind": "done", "text": "built" }, "answer": "Fixed." }),
                ),
                None,
            ),
        ];
        let detail = task_detail(&tasks, "t1", &records, |_| true).unwrap();
        let kinds: Vec<&str> = detail
            .steps
            .iter()
            .map(|s| match s {
                StoryStep::Prompt { .. } => "prompt",
                StoryStep::Said { .. } => "said",
                StoryStep::Tool { .. } => "tool",
                StoryStep::Note { .. } => "note",
                StoryStep::Child { .. } => "child",
                StoryStep::Ended { .. } => "ended",
                StoryStep::Steer { .. } => "steer",
                StoryStep::Review { .. } => "review",
            })
            .collect();
        assert_eq!(kinds, ["prompt", "said", "tool", "note", "child", "ended"], "{:#?}", detail.steps);
        let StoryStep::Tool { summary, output, is_error, duration_ms, .. } = &detail.steps[2] else { unreachable!() };
        assert_eq!(
            (summary.as_str(), output.as_deref(), *is_error, *duration_ms),
            ("cargo build", Some("error[E0425]"), true, Some(1500))
        );
        // Split as billed (decision D121): cache writes are counted, not folded into the input.
        let billed = nypi_board_proto::Usage {
            input_tokens: 100,
            cache_read_tokens: 300,
            cache_write_tokens: 100,
            output_tokens: 20,
            cost: 0.01,
        };
        assert_eq!(detail.usage, billed);
        assert_eq!(detail.usage.cache_hit_pct(), Some(60.0), "cache_read / (input + cache_read + cache_write)");
        assert_eq!(
            nypi_core::read_model::cache_hit_pct(100, 300, 100),
            detail.usage.cache_hit_pct(),
            "the one definition"
        );
        assert_eq!(detail.children.len(), 1);
    }

    /// Two notes about a call recorded before the call (its approval asked and answered while
    /// the call's message was still on its way to the log) go in after it, and a later call of
    /// the same message still gets its own result: the calls after the insert move by two.
    #[test]
    fn early_notes_about_a_call_move_the_calls_after_it_by_as_many() {
        let mut tasks = BTreeMap::new();
        tasks.insert(TaskId("t1".into()), task("t1", TaskState::Done, None, "s1"));
        let root = "pulse-t1";
        let at = "2026-11-05T10:00:01+00:00";
        let call = |id: &str, command: &str| json!({ "type": "toolCall", "id": id, "name": "bash", "arguments": { "command": command } });
        let result = |id: &str, text: &str| {
            json!({ "type": "message_end", "message": { "role": "toolResult", "toolCallId": id, "toolName": "bash",
                "isError": false, "content": [ { "type": "text", "text": text } ] } })
        };
        let records = vec![
            record(
                1,
                "2026-11-05T09:59:59+00:00",
                "pulse",
                pulse(root, None, json!({ "kind": "userMessage", "delivery": "prompt", "text": "push it" })),
                None,
            ),
            record(
                2,
                at,
                "approval",
                json!({ "request": { "callId": "c1", "tool": "bash", "summary": "git push", "reason": "pushes" } }),
                Some(root),
            ),
            record(
                3,
                at,
                "approval",
                json!({ "decision": { "callId": "c1", "approved": true, "note": "" } }),
                Some(root),
            ),
            record(
                4,
                at,
                "agent",
                json!({ "type": "message_end", "message": { "role": "assistant", "model": "m", "stopReason": "toolUse",
                    "content": [ call("c1", "git push"), call("c2", "git log") ] } }),
                Some(root),
            ),
            record(5, at, "agent", result("c1", "pushed"), Some(root)),
            record(6, at, "agent", result("c2", "one commit"), Some(root)),
        ];
        let detail = task_detail(&tasks, "t1", &records, |_| true).unwrap();
        let shown: Vec<String> = detail
            .steps
            .iter()
            .map(|step| match step {
                StoryStep::Tool { call_id, output, .. } => format!("{call_id}={}", output.as_deref().unwrap_or("-")),
                StoryStep::Note { what: NoteWhat::ApprovalAsked { tool }, .. } => format!("asked {tool}"),
                StoryStep::Note { what: NoteWhat::ApprovalAnswered { approved }, .. } => format!("approved {approved}"),
                StoryStep::Prompt { .. } => "prompt".into(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            shown,
            ["prompt", "c1=pushed", "asked bash", "approved true", "c2=one commit"],
            "{:#?}",
            detail.steps
        );
    }

    /// A task sent back is one story: every round's records are in it, those that name the task and
    /// those of rounds before records did, and a record that names another task is not, whatever
    /// its cause (decision D135). A report of a round's own is what its evidence is read from.
    #[test]
    fn every_round_of_a_task_is_in_its_story() {
        let mut tasks = BTreeMap::new();
        let mut sent_back = task("t1", TaskState::Done, None, "s1");
        sent_back.pulses = ["p-0", "p-1"].map(|id| nypi_core::pulse::PulseId(id.into())).to_vec();
        sent_back.pulse = sent_back.pulses.last().cloned();
        tasks.insert(TaskId("t1".into()), sent_back);
        let said = |seq: u64, text: &str, cause: &str, named: Option<&str>| {
            let payload = json!({ "type": "message_end", "message": { "role": "assistant", "stopReason": "stop",
                "content": [ { "type": "text", "text": text } ] } });
            let mut record = record(seq, &format!("2026-11-05T10:00:{seq:02}+00:00"), "agent", payload, Some(cause));
            if let Some(task) = named {
                record["taskId"] = json!(task);
            }
            record
        };
        let prompt = |seq: u64, id: &str| {
            let words = json!({ "kind": "delegated", "delivery": "prompt", "text": id });
            record(seq, &format!("2026-11-05T10:00:{seq:02}+00:00"), "pulse", pulse(id, None, words), None)
        };
        let records = [
            prompt(0, "p-0"),
            said(1, "round 0, unnamed", "p-0", None),
            prompt(2, "p-1"),
            said(3, "round 1", "p-1", Some("t1")),
            said(4, "another's", "p-1", Some("t9")),
            said(5, "named alone", "p-lost", Some("t1")),
            said(6, "nobody's", "p-lost", None),
        ];
        let shown: Vec<String> = task_detail(&tasks, "t1", &records, |_| true)
            .unwrap()
            .steps
            .into_iter()
            .map(|step| match step {
                StoryStep::Prompt { text, .. } | StoryStep::Said { text, .. } => text,
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(shown, ["p-0", "round 0, unnamed", "p-1", "round 1", "named alone"]);
    }

    /// Records read already make the same story as a scan of its own; ones that begin after the
    /// task, or were read before it moved on, are not used. A home without a vault is not given
    /// one by a look, and a workspace that leaves the vault shows nothing.
    #[test]
    fn records_already_read_are_used_only_when_they_hold_the_whole_story() {
        let home = Home::new();
        super::super::fixture::chain(&home, "");
        let secrets = SecretScrubber::default();
        let now = home.now.timestamp_millis();
        let tasks = Ledger::new(home.paths.ledger()).load();
        let fresh =
            |known: Option<&Known>| kept(&ReadCache::new(), &home.paths, "t-1", &secrets, known).unwrap().unwrap();
        let scanned = fresh(None);
        assert!(scanned.steps.len() > 2, "{scanned:#?}");
        assert!(!home.paths.vault().exists(), "a look makes no vault");
        let records =
            ReadCache::new().load_window(&home.paths.audit(), 3, "", nypi_core::read_model::audit::parse).unwrap();
        let inputs = Inputs::default();
        let known = Known { records: &records, from: now - 86_400_000, tasks: &tasks, inputs: &inputs };
        assert_eq!(fresh(Some(&known)), scanned);
        assert_eq!(fresh(Some(&Known { from: now, records: &[], ..known })), scanned, "they begin too late");
        let then = BTreeMap::new();
        assert_eq!(fresh(Some(&Known { tasks: &then, records: &[], ..known })), scanned, "it was not there then");

        let outside = home.paths.home.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("report.md"), "not a note").unwrap();
        std::fs::create_dir_all(home.paths.vault()).unwrap();
        home.append(
            &home.paths.ledger(),
            &json!({ "event": "workspace", "task": "t-1", "at": home.ago(10), "workspace": "../outside" }).to_string(),
        );
        assert_eq!(fresh(None).report, None);
        assert_eq!(std::fs::read_dir(home.paths.vault()).unwrap().count(), 0);
    }
}
