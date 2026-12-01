//! The three planes as the board shows them (decision D86): chat's turns, the Principal's stack
//! and its activations step by step, the tasks under the goals they serve, and the vault. All
//! of it is read from what the planes keep on disk (`chat/turns.jsonl`, `principal/`, the
//! decision journal, the ledger, the goals file, the vault), so the board, a process of its
//! own, shows it whichever process runs them. The logs are scrubbed of secrets when written;
//! what is read from the vault here is scrubbed again before it is served.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Utc};
use nypi_board_proto::{
    ActivationCard, ActivationDetail, ActivationRow, ActivationStep, BriefingItemView, BriefingView, ChatCard,
    ChatToolCall, ChatTurn, ChatView, GoalCard, GoalGroup, PinnedNote, Planes, PrincipalCard, PrincipalView,
    SignalPill, StimulusView, StoryStep, TaskDetail, TaskNode, TurnAttachment, VaultFolder, VaultNote, VaultNoteText,
    VaultView,
};
use nypi_core::config::{Paths, Settings};
use nypi_core::goals::{Goal, GoalsFile};
use nypi_core::ledger::{TaskId, TaskRecord, TaskState};
use nypi_core::principal::{self, ActivationEvent, Decision, DecisionJournal};
use nypi_vault::secrets::SecretScrubber;

use nypi_core::read_model::traces::Store;
use nypi_core::read_model::{Inputs, ReadCache};

/// Turns `/api/chat` sends at most.
pub const CHAT_TURNS: usize = 200;
/// Notes listed per folder of the vault.
const NOTES_PER_FOLDER: usize = 200;

fn since_midnight(at: &str, midnight: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(at).is_ok_and(|at| at.with_timezone(&Utc) >= midnight)
}

fn midnight(now: DateTime<Utc>) -> DateTime<Utc> {
    let local = now.with_timezone(&chrono::Local).date_naive();
    local
        .and_hms_opt(0, 0, 0)
        .and_then(|start| start.and_local_timezone(chrono::Local).earliest())
        .map_or(now, |start| start.with_timezone(&Utc))
}

/// Chat and the Principal for the home screen.
pub fn planes(paths: &Paths, settings: &Settings, now: DateTime<Utc>) -> Planes {
    Planes { chat: chat_card(paths, settings, now), principal: principal_card(paths, settings, now) }
}

fn chat_card(paths: &Paths, settings: &Settings, now: DateTime<Utc>) -> ChatCard {
    let turns = nypi_core::chat::turns(paths);
    let start = midnight(now);
    let mut card = ChatCard {
        on: settings.chat.model.is_some(),
        model: settings.chat.model.clone().unwrap_or_default(),
        ..Default::default()
    };
    for turn in turns.iter().filter(|turn| since_midnight(&turn.at, start)) {
        card.turns_today += 1;
        for call in &turn.tool_calls {
            card.reads_today += 1;
            card.timeouts_today += u32::from(call.timed_out);
        }
        card.signals_today += turn.signals_fired.len() as u32;
    }
    if let Some(last) = turns.iter().rev().find(|turn| !turn.skipped) {
        card.last_at = Some(last.at.clone());
        card.last_said = last
            .user_text
            .clone()
            .or_else(|| last.stimulus.as_ref().map(|stimulus| stimulus.headline.clone()))
            .unwrap_or_default();
        card.last_reply = last.reply_text.clone();
    }
    card
}

fn card_of(view: &principal::ActivationView) -> ActivationCard {
    ActivationCard {
        id: view.id.clone(),
        priority: view.priority.label().into(),
        kind: view.kind.clone(),
        topic: view.topic.clone(),
        steps: view.steps as u32,
        created: view.created.clone(),
    }
}

fn principal_card(paths: &Paths, settings: &Settings, now: DateTime<Utc>) -> PrincipalCard {
    let start = midnight(now);
    let status = principal::saved_status(paths).map(|saved| saved.status).unwrap_or_default();
    let today: Vec<Decision> =
        DecisionJournal::new(paths).load().into_iter().filter(|decision| since_midnight(&decision.at, start)).collect();
    PrincipalCard {
        on: settings.chat.model.is_some(),
        model: settings.principal.model.clone().or_else(|| settings.default_model.clone()).unwrap_or_default(),
        active: status.active.as_ref().map(card_of),
        suspended: status.suspended.iter().map(card_of).collect(),
        queued: status.queued.iter().map(card_of).collect(),
        decisions_today: today.len() as u32,
        cost_today: today.iter().map(|decision| decision.cost).sum(),
        live: None,
    }
}

/// The newest `limit` turns, oldest first, each with what opens beneath it, built afresh: what
/// `/api/chat` serves, kept, through `chat_view_shared`.
#[cfg(test)]
pub fn chat_view(paths: &Paths, settings: &Settings, limit: usize) -> ChatView {
    chat_view_reading(&ReadCache::new(), paths, settings, limit, &mut Inputs::default())
}

/// `/api/chat`'s turns, recording every file it reads.
fn chat_view_reading(
    reads: &ReadCache,
    paths: &Paths,
    settings: &Settings,
    limit: usize,
    inputs: &mut Inputs,
) -> ChatView {
    inputs.read(paths.chat_turns());
    let turns = nypi_core::chat::turns(paths);
    let from = turns.len().saturating_sub(limit);
    inputs.read(paths.ledger());
    let ledger = nypi_core::ledger::Ledger::new(paths.ledger()).load();
    // Read only: a board with no vault yet does not make one.
    inputs.read(paths.vault().join(".index.jsonl"));
    let vault = paths.vault().is_dir().then(|| nypi_vault::vault::Vault::open(&paths.vault()).ok()).flatten();
    let turns = turns[from..]
        .iter()
        .map(|turn| ChatTurn {
            attachments: attachments(reads, paths, turn, &ledger, vault.as_ref(), inputs),
            ..chat_turn(turn)
        })
        .collect();
    ChatView { model: settings.chat.model.clone(), turns, live: None }
}

/// The conversation with its attachments and its turns' traces (`chat_view`, then
/// `traces::attach`), built once for each state of the files it is made from and shared by every
/// page of the same home (decision D120), kept in the board's `ReadCache` (decision D121): each
/// open page rebuilt it on every turn, and on every connect. Those files are the conversation's,
/// the ledger, the Principal's index, journal, and status (which the traces read), and each
/// attached task's `report.md` and session, which a worker writes without the vault's index
/// knowing.
pub fn chat_view_shared(reads: &ReadCache, paths: &Paths, settings: &Settings, limit: usize) -> ChatView {
    // Whether the Principal's process lives decides what its saved status says, file unchanged.
    let alive = principal::saved_status(paths).is_some();
    let salt = format!("{limit}|{:?}|{alive}", settings.chat.model);
    reads
        .view(&paths.home, "chat", &salt, |inputs| {
            for file in [paths.activations_index(), paths.decisions(), paths.principal_status()] {
                inputs.read(file);
            }
            let mut view = chat_view_reading(reads, paths, settings, limit, inputs);
            super::traces::attach(paths, settings, &mut view.turns);
            Some(view)
        })
        .unwrap_or_default()
}

/// What opens beneath a turn's reply (decision D114), drawn from what the planes keep: the
/// report and evidence of each task a stimulus tells of (for turns logged before D114, the
/// tasks its activation started), its notes and artifacts, and the lookups the turn made.
pub(super) fn attachments(
    reads: &ReadCache,
    paths: &Paths,
    turn: &nypi_core::chat::TurnRecord,
    ledger: &BTreeMap<TaskId, TaskRecord>,
    vault: Option<&nypi_vault::vault::Vault>,
    inputs: &mut Inputs,
) -> Vec<TurnAttachment> {
    let mut out = Vec::new();
    if let Some(stimulus) = &turn.stimulus {
        let mut tasks: Vec<TaskId> = stimulus.task_ids.iter().map(|id| TaskId(id.clone())).collect();
        if tasks.is_empty() && !stimulus.activation.is_empty() {
            tasks = ledger
                .values()
                .filter(|task| task.spawned_by_activation.as_deref() == Some(stimulus.activation.as_str()))
                .map(|task| task.id.clone())
                .collect();
        }
        let mut reported_notes: Vec<String> = Vec::new();
        for id in tasks {
            let Some(record) = ledger.get(&id) else { continue };
            let report_path = record
                .workspace
                .as_deref()
                .map(|workspace| format!("{workspace}/{}", nypi_core::evidence::REPORT_FILE));
            if let Some(path) = &report_path {
                inputs.read(paths.vault().join(path));
            }
            if let Some(session) = &record.session_path {
                inputs.read(session);
            }
            let report = report_path
                .as_deref()
                .zip(vault)
                .and_then(|(path, vault)| vault.read(path).ok())
                .filter(|text| !text.trim().is_empty());
            let active = matches!(record.state, TaskState::Planned | TaskState::Running);
            if report.is_some() || (record.workspace.is_some() && !active) || record.note.chars().count() >= 120 {
                if report.is_some()
                    && let Some(path) = &report_path
                {
                    reported_notes.push(path.clone());
                }
                let chars = report.as_deref().unwrap_or(&record.note).chars().count();
                out.push(TurnAttachment::Report {
                    task_id: id.0.clone(),
                    title: record.goal.lines().next().unwrap_or_default().chars().take(80).collect(),
                    has_report_md: report.is_some(),
                    chars: u32::try_from(chars).unwrap_or(u32::MAX),
                });
            }
            if let Some(steps) =
                nypi_core::evidence::task_steps(reads, paths, &id).filter(|steps| !steps.steps.is_empty())
            {
                let cited_in = format!("{}\n{}", report.as_deref().unwrap_or_default(), record.note);
                let manifest = nypi_core::evidence::manifest(&steps, &cited_in);
                let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
                out.push(TurnAttachment::Evidence {
                    task_id: id.0.clone(),
                    verified: count(manifest.cited.len()),
                    unknown: count(manifest.unknown.len()),
                    changes: count(manifest.changes.len()),
                    unchecked_change: manifest.unchecked_change(),
                });
            }
        }
        let named = |target: &str| {
            stimulus.artifacts.iter().any(|artifact| artifact.target == target)
                || reported_notes.iter().any(|path| path == target)
        };
        if let Some(note) = stimulus.vault_ref.as_ref().filter(|note| !named(note)) {
            out.push(TurnAttachment::VaultNote { path: note.clone(), label: note_label(note) });
        }
        for artifact in &stimulus.artifacts {
            out.push(match artifact.kind.as_str() {
                "vault" => TurnAttachment::VaultNote { path: artifact.target.clone(), label: artifact.label.clone() },
                kind => TurnAttachment::Artifact {
                    artifact_kind: kind.to_string(),
                    label: artifact.label.clone(),
                    target: artifact.target.clone(),
                },
            });
        }
    }
    if !turn.tool_calls.is_empty() {
        let mut tools: Vec<String> = Vec::new();
        for call in &turn.tool_calls {
            if !tools.contains(&call.name) {
                tools.push(call.name.clone());
            }
        }
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        out.push(TurnAttachment::Lookups {
            count: count(turn.tool_calls.len()),
            tools,
            errors: count(turn.tool_calls.iter().filter(|call| call.is_error).count()),
            timed_out: count(turn.tool_calls.iter().filter(|call| call.timed_out).count()),
        });
    }
    out
}

/// A note's name as a chip shows it: its file name without `.md`.
fn note_label(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name).to_string()
}

fn stimulus_view(stimulus: &principal::Stimulus) -> StimulusView {
    StimulusView {
        activation: stimulus.activation.clone(),
        kind: stimulus.kind.clone(),
        headline: stimulus.headline.clone(),
        must_convey: stimulus.must_convey.clone(),
        ask_user: stimulus.ask_user.clone(),
        vault_ref: stimulus.vault_ref.clone(),
        task_ids: stimulus.task_ids.clone(),
        artifacts: stimulus
            .artifacts
            .iter()
            .map(|artifact| nypi_board_proto::ArtifactView {
                kind: artifact.kind.clone(),
                label: artifact.label.clone(),
                target: artifact.target.clone(),
            })
            .collect(),
    }
}

pub(super) fn chat_turn(turn: &nypi_core::chat::TurnRecord) -> ChatTurn {
    ChatTurn {
        turn_id: turn.turn_id.clone(),
        at: turn.at.clone(),
        origin: turn.origin.clone(),
        parent_turn_id: turn.parent_turn_id.clone(),
        ttft_ms: turn.ttft_ms,
        focus: turn.focus.as_ref().map(|focus| focus.to_string()),
        user_text: turn.user_text.clone(),
        stimulus: turn.stimulus.as_ref().map(stimulus_view),
        recalled_memories: turn.recalled_memories.clone(),
        thinking: turn.thinking.clone(),
        tool_calls: turn
            .tool_calls
            .iter()
            .map(|call| ChatToolCall {
                name: call.name.clone(),
                arguments: serde_json::to_string_pretty(&call.arguments).unwrap_or_default(),
                duration_ms: call.duration_ms,
                output: call.output_excerpt.clone(),
                timed_out: call.timed_out,
                is_error: call.is_error,
            })
            .collect(),
        signals: turn
            .signals_fired
            .iter()
            .map(|signal| SignalPill {
                topic: signal.topic.clone(),
                urgency: signal.urgency.clone(),
                activation: signal.activation_id.clone(),
            })
            .collect(),
        reply_text: turn.reply_text.clone(),
        skipped: turn.skipped,
        tokens: turn.tokens,
        cost: turn.cost,
        model: turn.model.clone(),
        duration_ms: turn.duration_ms,
        input_tokens: turn.input_tokens,
        cache_read_tokens: turn.cache_read_tokens,
        cache_write_tokens: turn.cache_write_tokens,
        output_tokens: turn.output_tokens,
        trace_id: None,
        attachments: Vec::new(),
    }
}

/// Every activation, newest first: its course from the index, its decision from the journal.
/// One the index left running whose process is gone is `stopped`: it went with the process.
fn activation_rows(paths: &Paths) -> Vec<ActivationRow> {
    let lines = principal::activation_index(paths);
    let decisions = DecisionJournal::new(paths).load();
    let alive = alive_activations(paths);
    let mut rows: BTreeMap<String, ActivationRow> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for line in lines.iter() {
        let row = rows.entry(line.id.clone()).or_insert_with(|| {
            order.push(line.id.clone());
            ActivationRow { id: line.id.clone(), created: line.at.clone(), ..Default::default() }
        });
        take_line(row, line);
    }
    for decision in decisions {
        if let Some(row) = rows.get_mut(&decision.activation_id) {
            take_decision(row, decision);
        }
    }
    order.into_iter().rev().filter_map(|id| rows.remove(&id)).map(|row| stopped_unless_alive(row, &alive)).collect()
}

/// The activations the Principal's process says it holds now (running, set aside, or queued).
fn alive_activations(paths: &Paths) -> std::collections::HashSet<String> {
    principal::saved_status(paths)
        .map(|saved| {
            let status = saved.status;
            status.active.iter().chain(&status.suspended).chain(&status.queued).map(|view| view.id.clone()).collect()
        })
        .unwrap_or_default()
}

/// What one line of the activations' index says of its activation.
fn take_line(row: &mut ActivationRow, line: &principal::ActivationLine) {
    if let Some(priority) = line.priority {
        row.priority = priority.label().into();
    }
    if !line.kind.is_empty() {
        row.kind = line.kind.clone();
    }
    if !line.topic.is_empty() {
        row.topic = line.topic.clone();
    }
    row.state = match line.state.as_str() {
        "created" => "queued",
        "started" | "resumed" => "active",
        other => other,
    }
    .to_string();
    if matches!(line.state.as_str(), "finished" | "joined") {
        row.finished = Some(line.at.clone());
        row.summary = line.summary.clone();
    }
}

/// What the Principal's decision says of its activation.
fn take_decision(row: &mut ActivationRow, decision: nypi_core::principal::Decision) {
    row.summary = decision.summary;
    row.tokens = decision.tokens;
    row.cost = decision.cost;
    row.tasks = decision.tasks_touched;
    row.goals = decision.goals_touched;
    row.stimulated_chat = decision.stimulated_chat;
    row.disposition = decision.disposition;
}

/// An activation the index leaves under way whose process no longer holds it was stopped.
fn stopped_unless_alive(mut row: ActivationRow, alive: &std::collections::HashSet<String>) -> ActivationRow {
    if matches!(row.state.as_str(), "queued" | "active" | "suspended") && !alive.contains(&row.id) {
        row.state = "stopped".into();
    }
    row
}

/// `/api/principal`.
pub fn principal_view(paths: &Paths, settings: &Settings, now: DateTime<Utc>) -> PrincipalView {
    PrincipalView { card: principal_card(paths, settings, now), activations: activation_rows(paths) }
}

/// The task a Principal's tool call started or acted on, for a link.
pub(super) fn task_of(tool: &str, arguments: &serde_json::Value, output: &str) -> Option<String> {
    match tool {
        "start_task" => output
            .strip_prefix("Started task ")
            .and_then(|rest| rest.split_whitespace().next())
            .map(|id| id.trim_end_matches(['.', ',']).to_string()),
        "steer_task" | "cancel_task" | "task_status" | "continue_task" => {
            arguments["task_id"].as_str().map(str::to_string)
        }
        _ => None,
    }
}

/// `/api/activation/:id`, read once through the read model (decision D127).
pub fn activation_detail(paths: &Paths, id: &str) -> Option<ActivationDetail> {
    let now = chrono::Utc::now().timestamp_millis();
    let store = Store::open(paths, now, now);
    activation_detail_in(&store, id)
}

/// An activation's detail from what `store` holds: its row from the index's and the journal's
/// lines of that activation alone, and its story from its log as the store read it once. A
/// trace's detail asks this of every activation in it without reading the logs again.
pub fn activation_detail_in(store: &Store, id: &str) -> Option<ActivationDetail> {
    let act = store.act(id)?;
    let mut row = ActivationRow { id: id.to_string(), ..Default::default() };
    for line in store.lines.iter().filter(|line| line.id == id) {
        if row.created.is_empty() {
            row.created = line.at.clone();
        }
        take_line(&mut row, line);
    }
    for decision in store.decisions.iter().filter(|decision| decision.activation_id == id) {
        take_decision(&mut row, decision.clone());
    }
    let row = stopped_unless_alive(row, &store.alive);
    let events = act.events.clone();
    let mut detail = ActivationDetail { row, ..Default::default() };
    for event in events {
        let step = match event {
            ActivationEvent::Created { trigger, .. } => {
                detail.trigger = serde_json::to_string_pretty(&trigger).unwrap_or_default();
                continue;
            }
            ActivationEvent::Started { at } => {
                detail.started = Some(at);
                continue;
            }
            ActivationEvent::Nudged { at, text } => ActivationStep::Nudged { at, text },
            ActivationEvent::Briefed { pack, .. } => {
                detail.briefing = Some(BriefingView {
                    took_ms: pack.took_ms,
                    items: pack
                        .items
                        .into_iter()
                        .map(|item| BriefingItemView {
                            kind: item.kind,
                            title: item.title,
                            path: item.path,
                            text: item.text,
                            links: item.links,
                        })
                        .collect(),
                });
                continue;
            }
            ActivationEvent::AssistantTurn {
                at,
                thinking,
                text,
                tool_calls,
                stop_reason,
                model,
                duration_ms,
                input_tokens,
                cache_read_tokens,
                cache_write_tokens,
                output_tokens,
                cost,
            } => ActivationStep::Said {
                at,
                thinking,
                text,
                calls: tool_calls.iter().filter_map(|call| call["name"].as_str().map(str::to_string)).collect(),
                stopped: matches!(stop_reason.as_str(), "aborted" | "error"),
                model,
                duration_ms,
                usage: nypi_board_proto::Usage {
                    input_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    output_tokens,
                    cost,
                },
            },
            ActivationEvent::ToolResult { at, tool, arguments, output, duration_ms, is_error, .. } => {
                let task = task_of(&tool, &arguments, &output);
                ActivationStep::Tool {
                    at,
                    arguments: serde_json::to_string_pretty(&arguments).unwrap_or_default(),
                    name: tool,
                    output,
                    duration_ms,
                    is_error,
                    task,
                }
            }
            ActivationEvent::StimulatedChat { at, stimulus } => {
                ActivationStep::Stimulus { at, stimulus: stimulus_view(&stimulus) }
            }
            ActivationEvent::Suspended { at, by_activation, step_count, .. } => {
                ActivationStep::Suspended { at, by: by_activation, step_count: step_count as u32 }
            }
            ActivationEvent::Resumed { at, delta_summary } => ActivationStep::Resumed { at, delta: delta_summary },
            ActivationEvent::Joined { at, activation, topic } => ActivationStep::Joined { at, activation, topic },
            ActivationEvent::Finished { at, summary, tokens, cost, .. } => {
                ActivationStep::Finished { at, summary, tokens, cost }
            }
        };
        detail.steps.push(step);
    }
    Some(detail)
}

/// A goal as the board shows it, with the tasks that served it.
fn goal_card(paths: &Paths, goal: &Goal, tasks: &BTreeMap<TaskId, TaskRecord>) -> GoalCard {
    let served: Vec<&TaskRecord> =
        tasks.values().filter(|task| task.goal_id.as_deref() == Some(goal.id.as_str())).collect();
    let project = goal.attribute("vault").map(|folder| folder.trim_end_matches('/').to_string());
    let plan =
        project.as_ref().map(|folder| format!("{folder}/plan.md")).filter(|plan| paths.vault().join(plan).is_file());
    GoalCard {
        id: goal.id.clone(),
        term: goal.term.label().to_lowercase(),
        text: goal.text.clone(),
        done: goal.done,
        due: goal.attribute("due").map(str::to_string),
        next: goal.attribute("next").map(str::to_string),
        project,
        plan,
        tasks: served.len() as u32,
        last_task: served.iter().max_by(|a, b| a.heartbeat_at.cmp(&b.heartbeat_at)).map(|task| task.id.0.clone()),
    }
}

/// The tasks of the home screen's tree under the goals they serve, in the tree's order; a
/// task working for another stays with its parent's goal. Those that serve none come last.
pub fn campaigns(paths: &Paths, graph: &[TaskNode], tasks: &BTreeMap<TaskId, TaskRecord>) -> Vec<GoalGroup> {
    let goals = GoalsFile::new(paths.goals()).goals();
    let mut groups: Vec<GoalGroup> = Vec::new();
    let mut loose = GoalGroup::default();
    let mut root_goal: Option<String> = None;
    for node in graph {
        if node.depth == 0 {
            root_goal = node.goal_id.clone();
        }
        let goal = if node.depth == 0 { node.goal_id.clone() } else { node.goal_id.clone().or(root_goal.clone()) };
        let Some(goal) = goal.and_then(|id| goals.iter().find(|known| known.id == id)) else {
            loose.tasks.push(node.clone());
            continue;
        };
        match groups.iter_mut().find(|group| group.goal.as_ref().is_some_and(|card| card.id == goal.id)) {
            Some(group) => group.tasks.push(node.clone()),
            None => groups.push(GoalGroup { goal: Some(goal_card(paths, goal, tasks)), tasks: vec![node.clone()] }),
        }
    }
    if !loose.tasks.is_empty() {
        groups.push(loose);
    }
    groups
}

/// `/api/vault`: every goal (open first), and the notes of each folder of the vault.
pub fn vault_view(paths: &Paths, tasks: &BTreeMap<TaskId, TaskRecord>) -> VaultView {
    let mut goals: Vec<GoalCard> =
        GoalsFile::new(paths.goals()).goals().iter().map(|goal| goal_card(paths, goal, tasks)).collect();
    goals.sort_by_key(|goal| goal.done);
    let vault = paths.vault();
    let folders = nypi_vault::vault::LAYOUT
        .iter()
        .filter(|folder| **folder != nypi_vault::vault::ATTACHMENTS)
        .map(|folder| {
            let mut notes = Vec::new();
            notes_in(&vault, &vault.join(folder), 0, &mut notes);
            notes.sort_by(|a: &VaultNote, b| a.path.cmp(&b.path));
            notes.truncate(NOTES_PER_FOLDER);
            VaultFolder { name: folder.to_string(), notes }
        })
        .collect();
    VaultView { goals, folders }
}

fn notes_in(vault: &Path, dir: &Path, depth: usize, found: &mut Vec<VaultNote>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        match entry.metadata() {
            Ok(meta) if meta.is_dir() && depth < 4 => notes_in(vault, &path, depth + 1, found),
            Ok(meta) if meta.is_file() && path.extension().is_some_and(|ext| ext == "md") => {
                found.push(VaultNote {
                    path: path.strip_prefix(vault).unwrap_or(&path).display().to_string(),
                    modified: meta.modified().map(|at| DateTime::<Utc>::from(at).to_rfc3339()).unwrap_or_default(),
                });
            }
            _ => {}
        }
    }
}

/// `/api/vault?path=…`: one note, as the vault's own checks allow it read.
pub fn vault_note(paths: &Paths, relative: &str, scrubber: &SecretScrubber) -> Option<VaultNoteText> {
    let vault = nypi_vault::vault::Vault::open(&paths.vault()).ok()?;
    let file = vault.resolve(relative).ok()?;
    let text = vault.read(relative).ok()?;
    let modified = std::fs::metadata(&file)
        .and_then(|meta| meta.modified())
        .map(|at| DateTime::<Utc>::from(at).to_rfc3339())
        .unwrap_or_default();
    Some(VaultNoteText { path: relative.trim().to_string(), modified, text: scrubber.scrub(&text) })
}

/// What a task's story adds since the planes (decisions D85, D86): the goal and activation it
/// is for, where it works, the plan and workspace it works under, and the Principal's
/// verdicts on its reports, each where it fell in the story. Every file it reads is recorded in
/// `inputs` first, so a story kept for later (`web.rs`) is built again when one changes.
pub fn task_extras(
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
    if let Some(plan) = task.goal_id.as_deref().and_then(|goal| nypi_core::campaign::plan_path(paths, goal)) {
        inputs.read(paths.vault().join(plan));
    }
    detail.plan = task
        .goal_id
        .as_deref()
        .and_then(|goal| nypi_core::campaign::project_plan(paths, goal))
        .map(|plan| PinnedNote { path: plan.path, text: scrubber.scrub(&plan.text) });
    detail.workspace = task.workspace.clone();
    if let Some(workspace) = &task.workspace {
        // Read from disk, not through the vault's index: a worker writes these as it goes.
        let mut read = |name: &str| {
            let file = paths.vault().join(workspace).join(name);
            inputs.read(&file);
            std::fs::read_to_string(file).ok().map(|text| scrubber.scrub(&text))
        };
        detail.brief = read("brief.md");
        detail.findings = read("findings.md");
        detail.report = read(nypi_core::evidence::REPORT_FILE);
    }
    // What the Principal reviews it by: the manifest the harness draws from its session (D87).
    inputs.read(paths.ledger());
    if let Some(session) = &task.session_path {
        inputs.read(session);
    }
    if let Some(steps) = nypi_core::evidence::task_steps(reads, paths, &task.id) {
        let answer = detail
            .steps
            .iter()
            .rev()
            .find_map(|step| match step {
                StoryStep::Ended { answer, .. } => Some(answer.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let cited_in = format!("{}\n{answer}", detail.report.as_deref().unwrap_or_default());
        let manifest = nypi_core::evidence::manifest(&steps, &cited_in);
        let done = task.state == nypi_core::ledger::TaskState::Done;
        detail.verified_refs = manifest.cited.iter().map(|step| step.reference.clone()).collect();
        detail.unknown_refs = manifest.unknown.clone();
        detail.unchecked_change = done && manifest.unchecked_change();
        detail.manifest = Some(scrubber.scrub(&manifest.render(done)));
    }
    // Reviews: the Principal's activations on this task's settlement, alone or with others.
    inputs.read(paths.decisions());
    for decision in DecisionJournal::new(paths).load() {
        if !matches!(decision.trigger_kind.as_str(), "taskSettled" | "taskSettledBatch")
            || !decision.tasks_touched.contains(&task.id.0)
        {
            continue;
        }
        inputs.read(paths.activation_log(&decision.activation_id));
        // Sent back only when a `continue_task` that went through names this task: a review of a
        // batch sends back some of its tasks and accepts the rest (as `Act::sent_back` reads it).
        let sent_back = principal::read_activation(paths, &decision.activation_id).iter().any(|event| {
            matches!(event, ActivationEvent::ToolResult { tool, arguments, is_error: false, .. }
                if tool == "continue_task" && arguments["task_id"].as_str().map(str::trim) == Some(task.id.0.as_str()))
        });
        detail.rounds += u32::from(sent_back);
        let step = StoryStep::Review {
            at: decision.at.clone(),
            activation: decision.activation_id.clone(),
            accepted: !sent_back,
            summary: decision.summary.clone(),
        };
        let position = detail.steps.iter().position(|existing| at_of(existing) > decision.at.as_str());
        detail.steps.insert(position.unwrap_or(detail.steps.len()), step);
    }
}

fn at_of(step: &StoryStep) -> &str {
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

/// The observer's steer, as it told the working agent (decisions D78, D129), when it said one.
pub fn steer_step(at: &str, said: Option<&str>) -> Option<StoryStep> {
    let text = said.filter(|say| !say.trim().is_empty())?;
    Some(StoryStep::Steer { at: at.to_string(), text: text.to_string() })
}

#[cfg(test)]
mod tests {
    use nypi_board_proto::TurnAttachment;
    use serde_json::json;

    use super::super::traces::fixture::Home;
    use super::*;

    /// A task's session with one command and its check, for the evidence manifest.
    fn session(home: &Home) -> std::path::PathBuf {
        let dir = home.paths.home.join("sessions");
        let mut store = nypi_core::session::SessionStore::create(&dir, std::path::Path::new("/work"));
        let message = |value: serde_json::Value| serde_json::from_value::<nypi_ai::Message>(value).unwrap();
        store.append_message(nypi_ai::Message::user_text("Run the tests")).unwrap();
        store
            .append_message(message(json!({ "role": "assistant", "api": "faux", "provider": "faux", "model": "m",
                "content": [ { "type": "toolCall", "id": "w1", "name": "bash", "arguments": { "command": "cargo test" } } ],
                "stopReason": "toolUse", "timestamp": 1 })))
            .unwrap();
        store
            .append_message(message(json!({ "role": "toolResult", "toolCallId": "w1", "toolName": "bash",
                "content": [ { "type": "text", "text": "[t1] test result: ok" } ], "isError": false, "timestamp": 2 })))
            .unwrap();
        let mut files: Vec<std::path::PathBuf> = walk(&dir);
        files.retain(|path| path.extension().is_some_and(|x| x == "jsonl"));
        files.pop().expect("the session was written")
    }

    fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() { out.extend(walk(&path)) } else { out.push(path) }
        }
        out
    }

    /// What opens beneath a reply (decision D114): a stimulus's tasks give their report and
    /// evidence, its note and artifacts are listed once each, a lookup's reads are summed up,
    /// and a stimulus logged before D114 finds its tasks through its activation.
    #[test]
    fn a_reply_carries_what_can_be_opened_beneath_it() {
        let home = Home::new();
        let session = session(&home);
        let ledger = home.paths.ledger();
        for event in [
            json!({ "event": "created", "task": "t-1", "at": home.ago(100), "goal": "Run the tests",
                "prompt": "Run the tests", "owner": "lucia", "origin": "principal", "parent": null, "sessionId": "s1",
                "sessionPath": session, "cwd": "/work", "pid": 0, "pulse": "p-1" }),
            json!({ "event": "campaign", "task": "t-1", "at": home.ago(100), "activation": "a-1" }),
            json!({ "event": "workspace", "task": "t-1", "at": home.ago(90), "workspace": "10-workspaces/tests" }),
            json!({ "event": "state", "task": "t-1", "at": home.ago(50), "state": "done", "note": "" }),
        ] {
            home.append(&ledger, &event.to_string());
        }
        std::fs::create_dir_all(home.paths.vault().join("10-workspaces/tests")).unwrap();
        std::fs::write(home.paths.vault().join("10-workspaces/tests/report.md"), "The tests pass [t1].\n").unwrap();
        home.turn(json!({ "turnId": "c-1", "at": home.ago(30), "origin": "principalStimulus", "replyText": "The tests pass.",
            "stimulus": { "activation": "a-1", "kind": "result", "headline": "Tests", "mustConvey": ["They pass."],
                "vaultRef": "10-workspaces/tests/report.md", "taskIds": ["t-1"],
                "artifacts": [ { "kind": "url", "label": "The CI run", "target": "https://ci.example.com/run/7" },
                               { "kind": "vault", "label": "The report", "target": "10-workspaces/tests/report.md" } ] } }));
        home.turn(json!({ "turnId": "c-2", "at": home.ago(20), "origin": "principalStimulus", "replyText": "Done.",
            "stimulus": { "activation": "a-1", "kind": "result", "headline": "Tests", "mustConvey": ["Done."] } }));
        home.turn(json!({ "turnId": "c-3", "at": home.ago(10), "origin": "chatLookup", "parentTurnId": "c-0", "replyText": "Nothing runs.",
            "toolCalls": [
                { "name": "inspect_task", "arguments": {}, "durationMs": 5, "outputExcerpt": "", "timedOut": false, "isError": false },
                { "name": "read", "arguments": {}, "durationMs": 1500, "outputExcerpt": "", "timedOut": true, "isError": true },
                { "name": "inspect_task", "arguments": {}, "durationMs": 5, "outputExcerpt": "", "timedOut": false, "isError": false } ] }));
        let view = chat_view(&home.paths, &Settings::default(), 50);
        let of = |id: &str| view.turns.iter().find(|turn| turn.turn_id == id).unwrap().attachments.clone();
        let told = of("c-1");
        assert_eq!(
            told,
            [
                TurnAttachment::Report {
                    task_id: "t-1".into(),
                    title: "Run the tests".into(),
                    has_report_md: true,
                    chars: 21
                },
                TurnAttachment::Evidence {
                    task_id: "t-1".into(),
                    verified: 1,
                    unknown: 0,
                    changes: 1,
                    unchecked_change: false
                },
                TurnAttachment::Artifact {
                    artifact_kind: "url".into(),
                    label: "The CI run".into(),
                    target: "https://ci.example.com/run/7".into()
                },
                TurnAttachment::VaultNote { path: "10-workspaces/tests/report.md".into(), label: "The report".into() },
            ]
        );
        // Logged before D114: the activation's tasks.
        assert!(matches!(&of("c-2")[0], TurnAttachment::Report { task_id, .. } if task_id == "t-1"), "{:?}", of("c-2"));
        assert_eq!(
            of("c-3"),
            [TurnAttachment::Lookups {
                count: 3,
                tools: vec!["inspect_task".into(), "read".into()],
                errors: 1,
                timed_out: 1
            }]
        );
        let lookup = view.turns.iter().find(|turn| turn.turn_id == "c-3").unwrap();
        assert_eq!(lookup.parent_turn_id.as_deref(), Some("c-0"));
    }

    /// The shared chat view (decision D120) is its own home's, and is built again when what its
    /// attachments read changes out of the vault's index: a `report.md` the worker writes straight
    /// to its workspace, and a task's session appearing.
    #[test]
    fn the_shared_chat_view_is_per_home_and_follows_reports_and_sessions() {
        let (one, two) = (Home::new(), Home::new());
        let written = session(&one);
        let later = |home: &Home| home.paths.home.join("sessions").join("later.jsonl");
        for (home, reply) in [(&one, "Here is the report."), (&two, "Another home.")] {
            let later = later(home);
            for event in [
                json!({ "event": "created", "task": "t-1", "at": home.ago(100), "goal": "Run the tests",
                    "prompt": "Run the tests", "owner": "lucia", "origin": "principal", "parent": null, "sessionId": "s1",
                    "sessionPath": later, "cwd": "/work", "pid": 0, "pulse": "p-1" }),
                json!({ "event": "workspace", "task": "t-1", "at": home.ago(90), "workspace": "10-workspaces/tests" }),
                json!({ "event": "state", "task": "t-1", "at": home.ago(50), "state": "done", "note": "" }),
            ] {
                home.append(&home.paths.ledger(), &event.to_string());
            }
            home.turn(json!({ "turnId": "c-1", "at": home.ago(30), "origin": "principalStimulus", "replyText": reply,
                "stimulus": { "activation": "a-1", "kind": "result", "headline": "Tests", "mustConvey": [], "taskIds": ["t-1"] } }));
        }
        let settings = Settings::default();
        let report = |view: &ChatView| {
            view.turns[0].attachments.iter().find_map(|attachment| match attachment {
                TurnAttachment::Report { has_report_md, .. } => Some(*has_report_md),
                _ => None,
            })
        };
        let evidence = |view: &ChatView| {
            view.turns[0].attachments.iter().any(|attachment| matches!(attachment, TurnAttachment::Evidence { .. }))
        };
        // One cache for both homes, as a board that served two would hold: views stay apart.
        let reads = ReadCache::new();
        let first = chat_view_shared(&reads, &one.paths, &settings, 50);
        assert_eq!(first.turns[0].reply_text, "Here is the report.");
        assert_eq!((report(&first), evidence(&first)), (Some(false), false));
        assert_eq!(chat_view_shared(&reads, &two.paths, &settings, 50).turns[0].reply_text, "Another home.");
        std::fs::create_dir_all(one.paths.vault().join("10-workspaces/tests")).unwrap();
        std::fs::write(one.paths.vault().join("10-workspaces/tests/report.md"), "The tests pass [t1].\n").unwrap();
        let reported = chat_view_shared(&reads, &one.paths, &settings, 50);
        assert_eq!((report(&reported), evidence(&reported)), (Some(true), false));
        std::fs::copy(&written, later(&one)).unwrap();
        let evidenced = chat_view_shared(&reads, &one.paths, &settings, 50);
        assert_eq!((report(&evidenced), evidence(&evidenced)), (Some(true), true));
        let theirs = chat_view_shared(&reads, &two.paths, &settings, 50);
        assert_eq!((report(&theirs), evidence(&theirs)), (Some(false), false), "the other home's view is its own");
    }

    /// A direct-delivery stimulus whose `vault_ref` is already the task's `report.md` does not
    /// duplicate it as a second note chip, and a running task with no report yet does not show a
    /// premature `Report` chip.
    #[test]
    fn attachments_skip_duplicate_report_note_and_unwritten_running_task() {
        let home = Home::new();
        let ledger = home.paths.ledger();
        for event in [
            json!({ "event": "created", "task": "t-done", "at": home.ago(100), "goal": "Write report",
                "prompt": "Write report", "owner": "lucia", "origin": "principal", "parent": null, "sessionId": "s1",
                "sessionPath": null, "cwd": "/work", "pid": 0, "pulse": "p-1" }),
            json!({ "event": "workspace", "task": "t-done", "at": home.ago(90), "workspace": "10-workspaces/done" }),
            json!({ "event": "state", "task": "t-done", "at": home.ago(50), "state": "done", "note": "" }),
            json!({ "event": "created", "task": "t-run", "at": home.ago(40), "goal": "Still running",
                "prompt": "Still running", "owner": "lucia", "origin": "principal", "parent": null, "sessionId": "s2",
                "sessionPath": null, "cwd": "/work", "pid": 0, "pulse": "p-2" }),
            json!({ "event": "workspace", "task": "t-run", "at": home.ago(35), "workspace": "10-workspaces/run" }),
            json!({ "event": "state", "task": "t-run", "at": home.ago(30), "state": "running", "note": "" }),
        ] {
            home.append(&ledger, &event.to_string());
        }
        std::fs::create_dir_all(home.paths.vault().join("10-workspaces/done")).unwrap();
        std::fs::write(home.paths.vault().join("10-workspaces/done/report.md"), "Finished cleanly.\n").unwrap();
        home.turn(
            json!({ "turnId": "c-direct", "at": home.ago(20), "origin": "principalStimulus", "replyText": "Done.",
            "stimulus": { "activation": "a-direct", "kind": "result", "headline": "Done", "mustConvey": ["Done."],
                "vaultRef": "10-workspaces/done/report.md", "taskIds": ["t-done"] } }),
        );
        home.turn(
            json!({ "turnId": "c-started", "at": home.ago(10), "origin": "principalStimulus", "replyText": "Started.",
            "stimulus": { "activation": "a-run", "kind": "update", "headline": "Started", "mustConvey": ["Started."],
                "taskIds": ["t-run"] } }),
        );
        let view = chat_view(&home.paths, &Settings::default(), 50);
        let of = |id: &str| view.turns.iter().find(|turn| turn.turn_id == id).unwrap().attachments.clone();
        assert_eq!(
            of("c-direct"),
            [TurnAttachment::Report {
                task_id: "t-done".into(),
                title: "Write report".into(),
                has_report_md: true,
                chars: 18
            }]
        );
        assert!(of("c-started").is_empty(), "{:?}", of("c-started"));
    }

    /// A review of a batch that sends one task back and accepts the other is a rejection of the
    /// one it named only (`continue_task`'s `task_id`, as `Act::sent_back` reads it).
    #[test]
    fn a_batch_review_sends_back_only_the_task_it_names() {
        use super::super::traces::fixture::{TaskSpec, created, finished, settled, tool};
        let home = Home::new();
        for id in ["t-a", "t-b"] {
            home.task(TaskSpec {
                id,
                goal: "Check it",
                created: 300,
                ended: Some(200),
                state: "done",
                pulse: id,
                session: id,
                ..Default::default()
            });
        }
        let one = |id: &str| match settled(id) {
            principal::Trigger::TaskSettled(settled) => *settled,
            _ => unreachable!(),
        };
        home.activation(
            "a-batch",
            &[
                created(
                    &home,
                    198,
                    principal::Priority::P1,
                    "Review 2 tasks",
                    principal::Trigger::TaskSettledBatch { tasks: vec![one("t-a"), one("t-b")] },
                ),
                tool(
                    &home,
                    195,
                    "continue_task",
                    json!({ "task_id": " t-b ", "critique": "Show the run." }),
                    "Sent back",
                ),
                finished(&home, 190, "Sent t-b back.", 0.001),
            ],
        );
        home.decision(
            json!({ "seq": 1, "activationId": "a-batch", "at": home.ago(190), "triggerKind": "taskSettledBatch",
            "summary": "Sent t-b back.", "tasksTouched": ["t-a", "t-b"], "disposition": "tasks_touched" }),
        );
        let tasks = nypi_core::ledger::Ledger::new(home.paths.ledger()).load();
        let review = |id: &str| {
            let task = &tasks[&nypi_core::ledger::TaskId(id.into())];
            let mut detail = TaskDetail::default();
            let mut inputs = Inputs::default();
            task_extras(&ReadCache::new(), &home.paths, task, &mut detail, &SecretScrubber::default(), &mut inputs);
            let accepted = detail.steps.iter().find_map(|step| match step {
                StoryStep::Review { accepted, .. } => Some(*accepted),
                _ => None,
            });
            (accepted, detail.rounds)
        };
        assert_eq!(review("t-a"), (Some(true), 0), "the sibling was accepted");
        assert_eq!(review("t-b"), (Some(false), 1), "the one it named was sent back");
    }
}
