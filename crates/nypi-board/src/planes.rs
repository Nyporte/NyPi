//! The three planes as the board shows them (decision D86): chat's turns, the Principal's stack
//! and its activations step by step, the tasks under the goals they serve, and the vault. All
//! of it is read from what the planes keep on disk (`chat/turns.jsonl`, `principal/`, the
//! decision journal, the ledger, the goals file, the vault), so it shows whether or not a hub
//! runs; the activations are the read model's (`read_model::activations`). The logs are scrubbed of
//! secrets when written; what is read from the vault here is scrubbed again before it is served.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use nypi_board_proto::{
    ActivationCard, ActivationDetail, ActivationPriority, ActivationRow, ActivationStep, BriefingItemView,
    BriefingView, ChatCard, ChatToolCall, ChatTurn, ChatView, GoalCard, GoalGroup, GoalTerm, Planes, PrincipalCard,
    SignalPill, StimulusView, TaskNode, Topic, TurnAttachment, VaultFolder, VaultNoteText, VaultView, read_tag,
};
use nypi_core::config::{Paths, Settings};
use nypi_core::goals::{Goal, GoalsFile, Term};
use nypi_core::ledger::{TaskId, TaskRecord, TaskState};
use nypi_core::principal::{self, ActivationEvent, Trigger};
use nypi_core::read_model::activations::{self, Act};
use nypi_core::read_model::traces::Store;
use nypi_core::read_model::{Inputs, ReadCache, economics};
use nypi_vault::secrets::SecretScrubber;
use nypi_vault::vault::{ATTACHMENTS, LAYOUT, NoteFile, Vault};

use super::failure::{ReadError, optional_vault_read};

/// Turns `/api/chat` sends at most.
pub const CHAT_TURNS: usize = 200;
/// Notes listed per folder of the vault (`listed`).
const NOTES_PER_FOLDER: usize = 200;

/// The local day's start.
pub(super) fn midnight(now: DateTime<Utc>) -> DateTime<Utc> {
    let local = now.with_timezone(&chrono::Local).date_naive();
    local
        .and_hms_opt(0, 0, 0)
        .and_then(|start| start.and_local_timezone(chrono::Local).earliest())
        .map_or(now, |start| start.with_timezone(&Utc))
}

/// Chat and the Principal for the home screen. Of chat the page reads whether it has a model to
/// answer on and its flight, which the caller puts in. The error is why the Principal's status
/// did not read (`principal_status`): the card shows it idle, and the home screen says why.
pub fn planes(
    reads: &ReadCache,
    paths: &Paths,
    settings: &Settings,
    now: DateTime<Utc>,
) -> (Planes, Option<std::io::Error>) {
    let (principal, unread) = principal_card_read(reads, paths, settings, now);
    (Planes { chat: ChatCard { has_model: has_model(paths, settings, now), live: None }, principal }, unread)
}

/// The Principal's saved status as `principal/status.json` reads (decision D201): None while no
/// live writer holds it. A file that does not read is the error, never taken for idle in
/// silence: the card still draws (as idle, which is all the board can say), and the caller
/// reports why.
pub(super) fn principal_status(paths: &Paths) -> Result<Option<principal::SavedStatus>, std::io::Error> {
    principal::try_saved_status(paths)
}

/// Whether chat has a model to answer on (decision D152): the settings name one for chat or for
/// the work, which chat runs on without one of its own, or a hub runs (its runtime has one,
/// however it was chosen). False only in a home where no model was chosen yet.
fn has_model(paths: &Paths, settings: &Settings, now: DateTime<Utc>) -> bool {
    let named = |model: &Option<String>| model.as_deref().is_some_and(|model| !model.trim().is_empty());
    named(&settings.chat.model) || named(&settings.default_model) || nypi_hub::daemon::alive(paths, now)
}

/// How urgent an activation is, on the wire.
pub(super) fn priority(priority: principal::Priority) -> ActivationPriority {
    match priority {
        principal::Priority::P0 => ActivationPriority::P0,
        principal::Priority::P1 => ActivationPriority::P1,
        principal::Priority::P2 => ActivationPriority::P2,
    }
}

/// What an activation is about, on the wire (decision D158): from what woke it, in its parts. With
/// no trigger read, the words its log kept.
pub(super) fn topic_of(trigger: Option<&Trigger>, kept: &str) -> Topic {
    let Some(trigger) = trigger else { return Topic::Said { text: kept.to_string() } };
    match trigger {
        Trigger::UserSignal { topic, .. } => Topic::Said { text: topic.clone() },
        Trigger::TaskSettled(settled) => {
            Topic::Review { task: settled.task.clone(), name: settled.brief.name(), again: settled.review_attempts > 0 }
        }
        Trigger::TaskSettledBatch { tasks } => Topic::ReviewBatch {
            tasks: tasks.iter().map(|settled| settled.task.clone()).collect(),
            goal: tasks.first().and_then(|first| first.brief.goal.clone()),
        },
        Trigger::Inbound { note, .. } => Topic::Material { note: note.clone() },
        Trigger::SchedulePrompt { text, .. } => Topic::Schedule { text: nypi_core::ledger::short_title(text) },
        Trigger::Idle { why, .. } => {
            Topic::GlobalReview { why: super::brain::why(nypi_core::review_log::Why::of_word(why)) }
        }
    }
}

/// An activation of the Principal's status, with what it is about read from its story (the read
/// model keeps each story once for every reader).
fn card_of(reads: &ReadCache, paths: &Paths, view: &principal::ActivationView) -> ActivationCard {
    let act = activations::act(reads, paths, &view.id);
    ActivationCard {
        id: view.id.clone(),
        priority: priority(view.priority),
        kind: read_tag(&view.kind),
        topic: topic_of(act.as_ref().and_then(|act| act.trigger.as_ref()), &view.topic),
        steps: view.steps as u32,
        created: view.created.clone(),
    }
}

/// The Principal's stack and queue now, what it decided today, and what its model calls of today
/// spent, whether or not what they were for has ended.
pub(super) fn principal_card(
    reads: &ReadCache,
    paths: &Paths,
    settings: &Settings,
    now: DateTime<Utc>,
) -> PrincipalCard {
    // A stream of one activation draws the card beside its story; the home screen reports an
    // unreadable status (`planes`), so it is not said twice here.
    principal_card_read(reads, paths, settings, now).0
}

/// `principal_card`, with why the status did not read.
fn principal_card_read(
    reads: &ReadCache,
    paths: &Paths,
    settings: &Settings,
    now: DateTime<Utc>,
) -> (PrincipalCard, Option<std::io::Error>) {
    let start = midnight(now);
    let (status, unread) = match principal_status(paths) {
        Ok(saved) => (saved.map(|saved| saved.status).unwrap_or_default(), None),
        Err(error) => (principal::PrincipalStatus::default(), Some(error)),
    };
    let spends = economics::principal_spends(reads, paths, start.timestamp_millis(), now.timestamp_millis() + 1);
    let card = PrincipalCard {
        model: super::settings::principal_model(settings),
        active: status.active.as_ref().map(|view| card_of(reads, paths, view)),
        suspended: status.suspended.iter().map(|view| card_of(reads, paths, view)).collect(),
        queued: status.queued.iter().map(|view| card_of(reads, paths, view)).collect(),
        decisions_today: activations::decisions_since(paths, start.timestamp_millis()) as u32,
        cost_today: spends.ok().map(|calls| calls.iter().map(|call| call.usage.cost).sum()),
        live: None,
    };
    (card, unread)
}

/// The newest `limit` turns, oldest first, each with what opens beneath it, built afresh: what
/// `/api/chat` serves, kept, through `chat_view_shared`.
#[cfg(test)]
pub fn chat_view(paths: &Paths, limit: usize) -> ChatView {
    match chat_view_reading(&ReadCache::new(), paths, limit, &mut Inputs::default()).unwrap() {
        ChatRead::Whole(view) | ChatRead::Partial(view) => view,
    }
}

/// A chat view as it was read.
enum ChatRead {
    /// Read from everything it is made of.
    Whole(ChatView),
    /// The audit log did not read, so the tasks' final answers are unknown and their citations
    /// were read from the ledger's note (`SettledAnswers::cited_in`). The audit log is no input of
    /// the view, so such a view is never kept: kept, it would be served until some other file
    /// changed, long after the log reads again.
    Partial(ChatView),
}

/// `/api/chat`'s turns, recording every file it reads.
fn chat_view_reading(reads: &ReadCache, paths: &Paths, limit: usize, inputs: &mut Inputs) -> std::io::Result<ChatRead> {
    inputs.read(paths.chat_turns());
    let acknowledged = super::acknowledged_file(paths);
    inputs.read(acknowledged);
    let dismissed = super::acknowledged_keys(reads, paths)?;
    inputs.read(paths.ledger());
    let ledger = nypi_core::ledger::Ledger::new(paths.ledger()).try_snapshot()?;
    // Read only: a board with no vault yet does not make one.
    inputs.read(paths.vault().join(nypi_vault::vault::WORKSPACES));
    let vault = Vault::open_existing(&paths.vault()).ok();
    // Release the fold before opening any files referenced by a turn. The snapshot shares
    // the record vector so long replies and tool results need no intermediate copies.
    let log = nypi_core::chat::turn_log(paths).read(Clone::clone)?;
    let visible = log.visible(limit, |id| !dismissed.contains(&format!("decision:{id}")));
    // The tasks each turn tells of, once: their final answers are read for all of them together.
    let told: Vec<Vec<TaskId>> = visible
        .iter()
        .map(|turn| turn.stimulus.as_ref().map(|s| stimulus_tasks(paths, s)).unwrap_or_default())
        .collect();
    let answers = SettledAnswers::read(reads, paths, &ledger, told.iter().flatten());
    let kept = Kept { ledger: &ledger, vault: vault.as_ref(), answers: &answers };
    let turns = visible
        .into_iter()
        .zip(&told)
        .map(|(turn, tasks)| ChatTurn {
            attachments: attachments(reads, paths, turn, tasks, &kept, inputs),
            ..chat_turn(turn)
        })
        .collect();
    let view = ChatView { turns, live: None };
    Ok(match answers.unread {
        true => ChatRead::Partial(view),
        false => ChatRead::Whole(view),
    })
}

/// What the turns' attachments are read against, read once for the whole view.
#[derive(Clone, Copy)]
struct Kept<'a> {
    ledger: &'a BTreeMap<TaskId, TaskRecord>,
    vault: Option<&'a Vault>,
    answers: &'a SettledAnswers,
}

/// The tasks a stimulus tells of: those it names, or, logged before decision D114, the tasks its
/// activation started.
fn stimulus_tasks(paths: &Paths, stimulus: &principal::Stimulus) -> Vec<TaskId> {
    let tasks: Vec<TaskId> = stimulus.task_ids.iter().map(|id| TaskId(id.clone())).collect();
    if tasks.is_empty() && !stimulus.activation.is_empty() {
        return nypi_core::ledger::Ledger::new(paths.ledger()).spawned_by(&stimulus.activation);
    }
    tasks
}

/// A task's final answer as its last run settled it (`runSettled`'s `answer`), kept in the read
/// cache by the task's session file and its last ledger event.
struct SettledAnswer(String);

/// The final answers of the tasks a chat view tells of, read as a task's story reads them
/// (`read_model::story`, `StoryStep::Ended.answer`), so the Evidence chip beneath a turn counts
/// the same citations as the Evidence drawer of its task (decision D87): the report and the final
/// answer, never the ledger's short note.
///
/// Cache rule: an answer is kept by the task's session file (stamped) and named by the task's
/// last ledger event and round. A run writes its session before it settles, publishes its
/// `runSettled` (which the audit log records) and only then settles the ledger, so any new answer
/// comes with a new ledger event, and so with a new name. The audit log itself is no input of the
/// chat view: it grows with every call of every plane, and the ledger (an input) moves with every
/// answer that matters here.
struct SettledAnswers {
    answers: std::collections::HashMap<TaskId, String>,
    /// The audit log did not read: the answers missing are unknown, not empty.
    unread: bool,
}

impl SettledAnswers {
    fn read<'a>(
        reads: &ReadCache,
        paths: &Paths,
        ledger: &BTreeMap<TaskId, TaskRecord>,
        told: impl IntoIterator<Item = &'a TaskId>,
    ) -> SettledAnswers {
        let mut out = SettledAnswers { answers: Default::default(), unread: false };
        // Only a task whose session is there has evidence to count (`evidence::task_steps`), and a
        // task whose first run has not ended has no answer yet: neither is looked for in the log,
        // which would be scanned again at every view for an answer that cannot be kept.
        let mut wanted: Vec<&TaskRecord> = Vec::new();
        let answerable = |record: &&TaskRecord| {
            record.session_path.as_ref().is_some_and(|session| session.is_file())
                && !(record.round == 0 && matches!(record.state, TaskState::Planned | TaskState::Running))
        };
        for id in told {
            let Some(record) = ledger.get(id).filter(answerable) else { continue };
            if out.answers.contains_key(id) || wanted.iter().any(|known| known.id == *id) {
                continue;
            }
            match Self::kept(reads, record, None) {
                Some(answer) => {
                    out.answers.insert(id.clone(), answer);
                }
                None => wanted.push(record),
            }
        }
        if wanted.is_empty() {
            return out;
        }
        // One pass over the log for every task not kept yet, from the oldest one's story's start:
        // its pulses only, which are all a run's end is told by (`story::Scope` takes a task's
        // pulses by their causes alone).
        let begun =
            |record: &TaskRecord| DateTime::parse_from_rfc3339(&record.created).ok().map(|at| at.with_timezone(&Utc));
        let oldest = wanted.iter().filter_map(|record| begun(record)).min();
        let from = oldest.map(|at| (at - nypi_core::read_model::story::LEAD).to_rfc3339()).unwrap_or_default();
        let days = oldest.map_or(2, |at| (Utc::now() - at).num_days().max(0) as usize + 2);
        let audit = nypi_core::read_model::audit::raw_is_pulse;
        let pulses = reads.load_window(&paths.audit(), days, &from, |line| {
            audit(line).then(|| nypi_core::read_model::audit::parse(line)).flatten()
        });
        let Ok(pulses) = pulses else {
            out.unread = true;
            return out;
        };
        for record in wanted {
            let story = nypi_core::read_model::story::tell(ledger, record, &pulses);
            // The last run's end, as the drawer takes it (`story::beside`).
            let answer = story
                .steps
                .iter()
                .rev()
                .find_map(|step| match step {
                    nypi_core::read_model::story::Step::Ended { answer, .. } => Some(answer.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            Self::kept(reads, record, Some(&answer));
            out.answers.insert(record.id.clone(), answer);
        }
        out
    }

    /// The answer kept for `record`, or (with `found`) keep that one.
    fn kept(reads: &ReadCache, record: &TaskRecord, found: Option<&str>) -> Option<String> {
        let session = record.session_path.as_ref()?;
        let name = format!("settled-answer|{}|{}|{:?}", record.round, record.heartbeat_at, record.state);
        let kept = reads.file(session, &name, |_| {
            let answer = found?.to_string();
            let weight = answer.len() as u64;
            Some((SettledAnswer(answer), weight))
        })?;
        Some(kept.0.clone())
    }

    /// What a task's citations are read from beside its report: its final answer; the ledger's
    /// note only when the log that holds the answer did not read.
    fn cited_in<'a>(&'a self, record: &'a TaskRecord) -> &'a str {
        match self.answers.get(&record.id) {
            Some(answer) => answer,
            None if self.unread => &record.note,
            None => "",
        }
    }
}

/// The conversation with its attachments and its turns' traces (`chat_view`, then
/// `traces::attach`), built once for each state of the files it is made from and shared by every
/// page of the same home (decision D120), kept in the board's `ReadCache` (decision D121): each
/// open page rebuilt it on every turn, and on every connect. Those files are the conversation's,
/// the ledger, the Principal's index, journal, and status (which the traces read), and each
/// attached task's `report.md` and session, which a worker writes without the vault's index
/// knowing.
pub fn chat_view_shared(reads: &ReadCache, paths: &Paths, limit: usize) -> std::io::Result<ChatView> {
    // Whether the Principal's process lives decides what its saved status says, file unchanged.
    // A status that does not read is a state of its own in the salt: the view built while it was
    // unreadable is never served as one built while it read (the file is an input, so mending it
    // builds the view again too). The home screen reports why it did not read (`planes`).
    let principal = match principal_status(paths) {
        Ok(Some(_)) => "alive",
        Ok(None) => "idle",
        Err(_) => "unreadable",
    };
    let salt = format!("{limit}|{principal}");
    // A partial view leaves the cache as an error does, and is served all the same.
    enum NotKept {
        Failed(std::io::Error),
        Partial(Box<ChatView>),
    }
    let built = reads.try_view(&paths.home, "chat", &salt, |inputs| {
        for file in [paths.activations_index(), paths.decisions(), paths.principal_status()] {
            inputs.read(file);
        }
        let (mut view, whole) = match chat_view_reading(reads, paths, limit, inputs).map_err(NotKept::Failed)? {
            ChatRead::Whole(view) => (view, true),
            ChatRead::Partial(view) => (view, false),
        };
        super::traces::attach(reads, paths, &mut view.turns).map_err(NotKept::Failed)?;
        match whole {
            true => Ok(Some(view)),
            false => Err(NotKept::Partial(Box::new(view))),
        }
    });
    match built {
        Ok(view) => Ok(view.unwrap_or_default()),
        Err(NotKept::Partial(view)) => Ok(*view),
        Err(NotKept::Failed(error)) => Err(error),
    }
}

/// What opens beneath a turn's reply (decision D114), drawn from what the planes keep: the
/// report and evidence of each task a stimulus tells of (for turns logged before D114, the
/// tasks its activation started), its notes and artifacts, and the lookups the turn made.
fn attachments(
    reads: &ReadCache,
    paths: &Paths,
    turn: &nypi_core::chat::TurnRecord,
    tasks: &[TaskId],
    kept: &Kept,
    inputs: &mut Inputs,
) -> Vec<TurnAttachment> {
    let Kept { ledger, vault, answers } = *kept;
    let mut out = Vec::new();
    if let Some(stimulus) = &turn.stimulus {
        let mut reported_notes: std::collections::HashMap<String, String> = Default::default();
        for id in tasks {
            let Some(record) = ledger.get(id) else { continue };
            let round = stimulus.task_rounds.get(&id.0).copied().unwrap_or_else(|| {
                super::traces::ms_of(&turn.at)
                    .map_or(record.round, |at| nypi_core::ledger::Ledger::new(paths.ledger()).round_at(id, at))
            });
            let report_path = vault.and_then(|v| nypi_core::evidence::report_path(v, record, round).ok().flatten());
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
            if report.is_some()
                || (round == record.round
                    && ((record.workspace.is_some() && !active) || record.note.chars().count() >= 120))
            {
                if report.is_some()
                    && let Some(path) = &report_path
                    && let Some(workspace) = &record.workspace
                {
                    reported_notes.insert(format!("{workspace}/{}", nypi_core::evidence::REPORT_FILE), path.clone());
                }
                let chars = report.as_deref().unwrap_or(&record.note).chars().count();
                out.push(TurnAttachment::Report {
                    task_id: id.0.clone(),
                    round: report.is_some().then_some(round),
                    title: record.title(),
                    has_report_md: report.is_some(),
                    chars: u32::try_from(chars).unwrap_or(u32::MAX),
                });
            }
            if round == record.round
                && let Some(steps) = nypi_core::evidence::task_steps(reads, paths, id)
                    .filter(|steps| !steps.steps.is_empty() || steps.oversized_bytes.is_some())
            {
                // What the drawer cites from (`story::beside`): the report and the final answer, so
                // a task with no `report.md` (the fast lane) counts the citations of its answer.
                let cited_in = format!("{}\n{}", report.as_deref().unwrap_or_default(), answers.cited_in(record));
                let manifest = nypi_core::evidence::manifest(&steps, &cited_in);
                let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
                out.push(TurnAttachment::Evidence {
                    task_id: id.0.clone(),
                    verified: count(manifest.cited.len()),
                    unknown: count(manifest.unknown.len()),
                    changes: count(manifest.changes.len()),
                    // Only a task reported Done claims its change was checked (decision D87);
                    // one running, blocked, failed, or cancelled has said no such thing.
                    unchecked_change: record.state == TaskState::Done && manifest.unchecked_change(),
                });
            }
        }
        let named = |target: &str| {
            stimulus.artifacts.iter().any(|artifact| artifact.target == target)
                || reported_notes.contains_key(target)
                || reported_notes.values().any(|path| path == target)
        };
        if let Some(note) = stimulus.vault_ref.as_ref().filter(|note| !named(note)) {
            out.push(TurnAttachment::VaultNote { path: note.clone(), label: note_label(note) });
        }
        for artifact in &stimulus.artifacts {
            out.push(match artifact.kind.as_str() {
                "vault" => TurnAttachment::VaultNote {
                    path: reported_notes.get(&artifact.target).unwrap_or(&artifact.target).clone(),
                    label: artifact.label.clone(),
                },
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
        task_ids: stimulus.task_ids.clone(),
        choices: stimulus
            .choices
            .iter()
            .map(|choice| nypi_board_proto::DecisionChoiceView {
                label: choice.label.clone(),
                reply: choice.reply.clone(),
                description: choice.description.clone(),
                recommended: choice.recommended,
            })
            .collect(),
    }
}

/// Preserve both parts across the serde-only board boundary.
fn wire_focus(focus: &nypi_core::place::Focus) -> nypi_board_proto::Focus {
    nypi_board_proto::Focus { device: focus.device.clone(), folder: focus.folder.clone() }
}

/// The resolved folder recorded by the worker, including the full path on another device.
pub(super) fn task_place(task: &TaskRecord) -> nypi_board_proto::Focus {
    match &task.remote {
        Some(remote) => nypi_board_proto::Focus { device: Some(remote.device.clone()), folder: remote.folder.clone() },
        None => wire_focus(&nypi_core::place::Focus::here(&task.cwd)),
    }
}

pub(super) fn chat_turn(turn: &nypi_core::chat::TurnRecord) -> ChatTurn {
    ChatTurn {
        turn_id: turn.turn_id.clone(),
        at: turn.at.clone(),
        origin: read_tag(&turn.origin),
        parent_turn_id: turn.parent_turn_id.clone(),
        ttft_ms: turn.ttft_ms,
        focus: turn.focus.as_ref().map(wire_focus),
        input: turn
            .input
            .as_ref()
            .map(|i| nypi_board_proto::UserInput { reply_to: i.reply_to.clone(), pending: i.pending }),
        user_text: turn.user_text.clone(),
        user_attachments: turn
            .user_attachments
            .iter()
            .map(|a| nypi_board_proto::UserAttachment {
                path: a.path.clone(),
                name: a.name.clone(),
                mime_type: a.mime_type.clone(),
                bytes: a.bytes,
            })
            .collect(),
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

/// An activation's summary (`read_model::activations::Row`), on the wire. Its priority, kind, and
/// state are read as the logs keep them: one that no version knows is the catch-all, never a
/// line left out (decision D148).
fn activation_row(row: activations::Row, act: &Act) -> ActivationRow {
    ActivationRow {
        topic: topic_of(act.trigger.as_ref(), &row.topic),
        id: row.id,
        priority: read_tag(&row.priority),
        kind: read_tag(&row.kind),
        state: read_tag(&row.state),
        created: row.created,
        finished: row.finished,
        summary: row.summary,
        disposition: row.disposition,
        tasks: row.tasks,
        goals: row.goals,
        stimulated_chat: row.stimulated_chat,
        tokens: row.tokens,
        cost: row.cost,
    }
}

/// The task a Principal's tool call started or acted on, for a link: the one a `start_task`
/// call began, as its line of the story names it (`started`, decision D150), or the `task_id`
/// the call was given.
pub(super) fn task_of(tool: &str, arguments: &serde_json::Value, started: Option<&str>) -> Option<String> {
    match tool {
        "start_task" => started.map(str::to_string),
        "steer_task" | "cancel_task" | "task_status" | "continue_task" => {
            arguments["task_id"].as_str().map(str::to_string)
        }
        _ => None,
    }
}

/// `/api/activation/:id`, read once through the read model (decision D127).
pub fn activation_detail(reads: &ReadCache, paths: &Paths, id: &str) -> std::io::Result<Option<ActivationDetail>> {
    let Some(act) = activations::try_act(reads, paths, id)? else { return Ok(None) };
    let row = activations::indexed_row(paths, &act, &activations::alive(paths))?;
    Ok(Some(activation_detail_of(row, &act, |id| activations::act(reads, paths, id))))
}

/// An activation's detail from what `store` holds: a trace's detail asks this of every activation
/// in it without reading the logs again.
pub fn activation_detail_in(store: &Store, id: &str) -> Option<ActivationDetail> {
    let act = store.act(id)?;
    let row = store.activation_row(&act);
    Some(activation_detail_of(row, &act, |id| store.act(id)))
}

/// `other` reads another activation's story: one that joined this one is named by what it was
/// about.
fn activation_detail_of(
    row: activations::Row,
    act: &Act,
    other: impl Fn(&str) -> Option<std::sync::Arc<Act>>,
) -> ActivationDetail {
    let mut detail = ActivationDetail { row: activation_row(row, act), ..Default::default() };
    for event in act.events.clone() {
        let step = match event {
            ActivationEvent::Created { trigger, .. } => {
                detail.focus = trigger.focus().as_ref().map(wire_focus);
                detail.trigger = serde_json::to_string_pretty(&trigger).unwrap_or_default();
                continue;
            }
            ActivationEvent::Dispatching { .. } | ActivationEvent::JoinedTo { .. } => continue,
            ActivationEvent::Started { at, .. } => {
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
                            kind: read_tag(&item.kind),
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
                ..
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
            ActivationEvent::ToolResult { at, tool, arguments, output, duration_ms, is_error, task, .. } => {
                let task = task_of(&tool, &arguments, task.as_deref());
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
            ActivationEvent::Joined { at, activation, topic } => {
                let joined = other(&activation);
                let topic = topic_of(joined.as_ref().and_then(|joined| joined.trigger.as_ref()), &topic);
                ActivationStep::Joined { at, activation, topic }
            }
            ActivationEvent::Finished { at, summary, tokens, cost, .. } => {
                ActivationStep::Finished { at, summary, tokens, cost }
            }
        };
        detail.steps.push(step);
    }
    detail
}

/// A goal as the board shows it, with the tasks that served it.
fn goal_card(paths: &Paths, goal: &Goal, served: &[TaskRecord]) -> GoalCard {
    let project = goal.attribute("vault").map(|folder| folder.trim_end_matches('/').to_string());
    let plan =
        project.as_ref().map(|folder| format!("{folder}/plan.md")).filter(|plan| paths.vault().join(plan).is_file());
    GoalCard {
        id: goal.id.clone(),
        term: match goal.term {
            Term::Short => GoalTerm::Short,
            Term::Medium => GoalTerm::Medium,
            Term::Long => GoalTerm::Long,
        },
        text: goal.text.clone(),
        done: goal.done,
        due: goal.attribute("due").map(str::to_string),
        next: goal.attribute("next").map(str::to_string),
        project,
        plan,
        tasks: served.len() as u32,
        // The folder the goal names (`dir:`) first; else where its newest task worked in one.
        spot: goal
            .attribute("dir")
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(|folder| nypi_board_proto::Focus { folder: folder.into(), device: None })
            .or_else(|| {
                let mut newest_first: Vec<_> = served.iter().collect();
                newest_first.sort_by(|a, b| b.heartbeat_at.cmp(&a.heartbeat_at));
                newest_first.into_iter().find_map(|task| project_spot(paths, task))
            }),
    }
}

/// Where a task worked when that was a project folder (decision D144), as a chat turn's `focus`
/// reads: not the user's own home or the filesystem's root (where a task given no folder runs),
/// and not inside NyPi's home (a workspace in the vault is no place the user speaks from).
fn project_spot(paths: &Paths, task: &TaskRecord) -> Option<nypi_board_proto::Focus> {
    match &task.remote {
        Some(remote) => {
            let folder = remote.folder.trim();
            if folder.is_empty() || folder == "~" || folder == "~/" || folder == "/" {
                return None;
            }
        }
        None => {
            let cwd = task.cwd.as_path();
            let user_home = nypi_vault::home::expand_home("~/");
            if cwd.as_os_str().is_empty() || cwd == std::path::Path::new("/") || cwd == user_home {
                return None;
            }
            if cwd.starts_with(&paths.home) {
                return None;
            }
        }
    };
    Some(task_place(task))
}

/// The tasks of the home screen's tree under the goals they serve, in the tree's order; a
/// task working for another stays with its parent's goal. Those that serve none come last.
pub fn campaigns(paths: &Paths, graph: &[TaskNode], ledger: &nypi_core::ledger::Ledger) -> Vec<GoalGroup> {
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
            None => groups.push(GoalGroup {
                goal: Some(goal_card(paths, goal, &ledger.for_goal(&goal.id).unwrap_or_default())),
                tasks: vec![node.clone()],
            }),
        }
    }
    if !loose.tasks.is_empty() {
        groups.push(loose);
    }
    groups
}

/// The notes of one folder a listing holds, by path: all of them up to `NOTES_PER_FOLDER`, and of
/// more the ones changed last. The page opens the note changed last when none is asked for
/// (decision D147), and a folder of task workspaces is named by date, so its first notes by path
/// are its oldest.
fn listed(mut notes: Vec<NoteFile>) -> Vec<NoteFile> {
    if notes.len() > NOTES_PER_FOLDER {
        notes.sort_by_key(|note| std::cmp::Reverse(note.modified));
        notes.truncate(NOTES_PER_FOLDER);
        notes.sort_by(|a, b| a.path.cmp(&b.path));
    }
    notes
}

/// `/api/vault`: every goal (open first), and the notes of each folder of the vault. Before there
/// is a vault its folders are empty, and looking makes none.
pub fn vault_view(paths: &Paths) -> Result<VaultView, ReadError> {
    let ledger = nypi_core::ledger::Ledger::new(paths.ledger());
    let mut goals = Vec::new();
    for goal in GoalsFile::new(paths.goals()).goals() {
        goals.push(goal_card(paths, &goal, &ledger.for_goal(&goal.id)?));
    }
    goals.sort_by_key(|goal| goal.done);
    let vault = optional_vault_read(Vault::open_existing(&paths.vault()))?;
    let folders = LAYOUT
        .iter()
        .filter(|folder| **folder != ATTACHMENTS)
        .map(|folder| {
            let notes = match &vault {
                Some(vault) => optional_vault_read(vault.try_note_files(folder))?.unwrap_or_default(),
                None => Vec::new(),
            };
            let notes = listed(notes).into_iter().map(super::records::vault_note).collect();
            Ok(VaultFolder { name: folder.to_string(), notes })
        })
        .collect::<Result<Vec<_>, ReadError>>()?;
    Ok(VaultView { goals, folders })
}

/// Search every indexed note, including custom folders and files outside the browse window.
pub fn search_vault(reads: &ReadCache, paths: &Paths, query: &str) -> Result<Vec<VaultFolder>, ReadError> {
    let Some(vault) = optional_vault_read(Vault::open_existing(&paths.vault()))? else { return Ok(Vec::new()) };
    // Hold one connection for this reader. Refresh reconciles Markdown written by other tools.
    let shared = reads
        .view(&paths.home, "vault-index", "", |_| {
            Some(std::sync::Arc::new(std::sync::Mutex::new(None::<nypi_vault::index::VaultIndex>)))
        })
        .expect("always initialized");
    let mut held = shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let unread = |_| ReadError::Failed("vault search index could not be read".into());
    match held.as_mut() {
        Some(index) => index.refresh(&vault).map(|_| ()).map_err(unread)?,
        None => *held = Some(nypi_vault::index::VaultIndex::open(&vault).map_err(unread)?),
    }
    let hits = held.as_mut().expect("opened above").search_current(&vault, query, 200, None).map_err(unread)?;
    drop(held);
    let mut folders: Vec<VaultFolder> = Vec::new();
    for hit in hits {
        let name = hit.path.split_once('/').map_or("", |(folder, _)| folder);
        let pos = folders.iter().position(|f| f.name == name).unwrap_or_else(|| {
            folders.push(VaultFolder { name: name.to_owned(), notes: Vec::new() });
            folders.len() - 1
        });
        let modified = vault.resolve(&hit.path)?.metadata()?.modified()?;
        folders[pos].notes.push(super::records::vault_note(NoteFile { path: hit.path, modified: Some(modified) }));
    }
    Ok(folders)
}

/// `/api/vault?path=…`: one note, as the vault's own checks allow it read.
pub fn vault_note(paths: &Paths, relative: &str, scrubber: &SecretScrubber) -> Result<VaultNoteText, ReadError> {
    let vault = Vault::open_existing(&paths.vault())?;
    let located = vault.stored_path(relative)?;
    let text = vault.read(&located)?;
    let modified = std::fs::metadata(vault.resolve(&located)?)
        .and_then(|meta| meta.modified())
        .map(|at| DateTime::<Utc>::from(at).to_rfc3339())
        .unwrap_or_default();
    Ok(VaultNoteText { path: relative.trim().to_string(), modified, text: scrubber.scrub(&text) })
}

#[cfg(test)]
mod tests {
    use nypi_board_proto::TurnAttachment;
    use serde_json::json;

    use super::super::fixture::{Home, task};
    use super::*;

    /// A folder with more notes than a listing holds lists the ones changed last, so the note the
    /// page opens when none is asked for (the newest, decision D147) is always among them; they
    /// stay in path order, and a folder within the bound is listed whole.
    #[test]
    fn a_long_folder_lists_the_notes_changed_last() {
        let at = |secs: u64| Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs));
        // Task workspaces are named by date: the first by path are the oldest.
        let mut notes: Vec<NoteFile> = (0..NOTES_PER_FOLDER as u64 + 5)
            .map(|n| NoteFile { path: format!("10-workspaces/{n:04}/report.md"), modified: at(1000 + n) })
            .collect();
        notes.push(NoteFile { path: "10-workspaces/untimed.md".into(), modified: None });
        let kept = listed(notes.clone());
        assert_eq!(kept.len(), NOTES_PER_FOLDER);
        assert_eq!(kept[0].path, "10-workspaces/0005/report.md", "the oldest five and the untimed one are left out");
        assert_eq!(kept.last().unwrap().path, format!("10-workspaces/{:04}/report.md", NOTES_PER_FOLDER + 4));
        assert!(kept.windows(2).all(|pair| pair[0].path < pair[1].path), "by path");
        notes.truncate(NOTES_PER_FOLDER);
        assert_eq!(listed(notes.clone()), notes, "within the bound, as it is");
    }

    /// Browsing caps a folder, while lexical search sees even its oldest note's body.
    #[test]
    fn vault_search_reaches_past_the_browse_window() {
        let home = Home::new();
        let vault = Vault::open(&home.paths.vault()).unwrap();
        for n in 0..=NOTES_PER_FOLDER {
            let body = if n == 0 { "needleplatypus" } else { "daily log" };
            vault.write(&format!("00-inbox/{n}.md"), body, nypi_vault::vault::WriteMode::Replace).unwrap();
        }
        let results = search_vault(&ReadCache::new(), &home.paths, "needleplatypus").unwrap();
        assert_eq!(results[0].notes[0].path, "00-inbox/0.md");
        assert_eq!(listed(vault.note_files("00-inbox")).len(), NOTES_PER_FOLDER);
    }

    /// A goal's spot is where its newest task worked in a project folder: a remote one reads as
    /// a chat turn's focus does, and the user's home, the root, and NyPi's own home are no project
    /// (decision D144).
    #[test]
    fn a_goal_spot_is_its_newest_project_folder() {
        let home = Home::new();
        let goal = |mut record: TaskRecord, heartbeat: &str| {
            record.goal_id = Some("g-1".into());
            record.heartbeat_at = heartbeat.into();
            record
        };
        let mut tasks = BTreeMap::new();
        let mut older = goal(task("t-old", TaskState::Done, None, "s1"), "2026-11-05T10:00:00+00:00");
        older.cwd = "/srv/site".into();
        let mut remote = goal(task("t-remote", TaskState::Done, None, "s2"), "2026-11-05T11:00:00+00:00");
        remote.remote = Some(nypi_core::place::DeviceFolder { device: "mini".into(), folder: "~/code/app".into() });
        let mut vault = goal(task("t-vault", TaskState::Done, None, "s3"), "2026-11-05T12:00:00+00:00");
        vault.cwd = home.paths.vault().join("10-projects/shop");
        let mut root = goal(task("t-root", TaskState::Done, None, "s4"), "2026-11-05T13:00:00+00:00");
        root.cwd = "/".into();
        for record in [older, remote, vault, root] {
            tasks.insert(record.id.clone(), record);
        }
        let found = tasks.values().filter_map(|record| project_spot(&home.paths, record)).collect::<Vec<_>>();
        let local = |path: &str| nypi_board_proto::Focus { folder: path.into(), device: None };
        let remote = nypi_board_proto::Focus { folder: "~/code/app".into(), device: Some("mini".into()) };
        assert_eq!(found, vec![local("/srv/site"), remote.clone()]);
        let mut shop = Goal {
            id: "g-1".into(),
            term: Term::Short,
            done: false,
            text: "ship the shop".into(),
            attributes: Vec::new(),
            line: 0,
        };
        assert_eq!(
            goal_card(
                &home.paths,
                &shop,
                &tasks.values().filter(|r| r.goal_id.as_deref() == Some(&shop.id)).cloned().collect::<Vec<_>>()
            )
            .spot,
            Some(remote)
        );
        // The folder the goal names comes first.
        shop.attributes.push(("dir".into(), "~/code/shop".into()));
        assert_eq!(
            goal_card(
                &home.paths,
                &shop,
                &tasks.values().filter(|r| r.goal_id.as_deref() == Some(&shop.id)).cloned().collect::<Vec<_>>()
            )
            .spot,
            Some(local("~/code/shop"))
        );
        shop.attributes.clear();
        tasks.retain(|id, _| id.0 == "t-root");
        assert_eq!(
            goal_card(
                &home.paths,
                &shop,
                &tasks.values().filter(|r| r.goal_id.as_deref() == Some(&shop.id)).cloned().collect::<Vec<_>>()
            )
            .spot,
            None
        );
    }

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

    /// A worker's session in its own folder: each call (id, tool, arguments) and the result it
    /// got, numbered `[tN]` by the harness as it is.
    fn worker_session(
        home: &Home,
        folder: &str,
        calls: &[(&str, &str, serde_json::Value, &str)],
    ) -> std::path::PathBuf {
        let dir = home.paths.home.join("sessions").join(folder);
        let mut store = nypi_core::session::SessionStore::create(&dir, std::path::Path::new("/work"));
        let message = |value: serde_json::Value| serde_json::from_value::<nypi_ai::Message>(value).unwrap();
        store.append_message(nypi_ai::Message::user_text("Fix the build")).unwrap();
        for (id, tool, arguments, output) in calls {
            store
                .append_message(message(json!({ "role": "assistant", "api": "faux", "provider": "faux", "model": "m",
                    "content": [ { "type": "toolCall", "id": id, "name": tool, "arguments": arguments } ],
                    "stopReason": "toolUse", "timestamp": 1 })))
                .unwrap();
            store
                .append_message(message(json!({ "role": "toolResult", "toolCallId": id, "toolName": tool,
                    "content": [ { "type": "text", "text": output } ], "isError": false, "timestamp": 2 })))
                .unwrap();
        }
        let mut files: Vec<std::path::PathBuf> = walk(&dir);
        files.retain(|path| path.extension().is_some_and(|x| x == "jsonl"));
        files.pop().expect("the session was written")
    }

    /// The Evidence chip of `turn`'s first task.
    fn evidence_of(view: &ChatView, turn: &str) -> (u32, u32, bool) {
        let turn = view.turns.iter().find(|t| t.turn_id == turn).unwrap();
        turn.attachments
            .iter()
            .find_map(|attachment| match attachment {
                TurnAttachment::Evidence { verified, unknown, unchecked_change, .. } => {
                    Some((*verified, *unknown, *unchecked_change))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("no Evidence chip: {:?}", turn.attachments))
    }

    /// P1-25: a task with no `report.md` (the fast lane, `workspace: false`) cites its tool
    /// results in its final answer. The Evidence chip beneath the turn that tells of it counts
    /// them as its Evidence drawer does (the answer the run settled with, `runSettled`), not
    /// from the ledger's short note, which cites nothing.
    #[test]
    fn a_fast_lane_tasks_chip_counts_its_final_answers_citations_as_its_drawer_does() {
        let home = Home::new();
        let session = worker_session(
            &home,
            "fast",
            &[
                ("w1", "bash", json!({ "command": "cargo test" }), "[t1] test result: ok"),
                ("w2", "read", json!({ "path": "/work/src/lib.rs" }), "[t2] fn main() {}"),
            ],
        );
        for event in [
            json!({ "event": "created", "task": "t-fast", "at": home.ago(100), "goal": "Fix the build",
                "prompt": "Fix the build", "owner": "lucia", "origin": "principal", "parent": null, "sessionId": "s1",
                "sessionPath": session, "cwd": "/work", "pid": 0, "pulse": "p-1" }),
            json!({ "event": "state", "task": "t-fast", "at": home.ago(50), "state": "done", "note": "Done" }),
        ] {
            home.append(&home.paths.ledger(), &event.to_string());
        }
        let answer = "The build passes [t1]; the entry point is as it should be [t2]. See also [t9].";
        home.audit(&[home.pulse(
            55,
            "p-2",
            Some("p-1"),
            json!({ "kind": "runSettled", "status": { "kind": "done", "text": "Done" }, "answer": answer }),
        )]);
        home.turn(json!({ "turnId": "c-fast", "at": home.ago(30), "origin": "principalStimulus",
            "replyText": "The build passes.", "stimulus": { "activation": "a-1", "kind": "result",
            "headline": "Build", "mustConvey": [], "taskIds": ["t-fast"] } }));
        let reads = ReadCache::new();
        let view = chat_view_shared(&reads, &home.paths, 50).unwrap();
        let (verified, unknown, unchecked) = evidence_of(&view, "c-fast");
        assert_eq!((verified, unknown, unchecked), (2, 1, false));
        let secrets = SecretScrubber::default();
        let drawer = super::super::story::kept(&reads, &home.paths, "t-fast", &secrets, None).unwrap().unwrap();
        assert_eq!(drawer.report, None, "no report.md: the answer alone is cited");
        assert_eq!(
            (verified as usize, unknown as usize, unchecked),
            (drawer.verified_refs.len(), drawer.unknown_refs.len(), drawer.unchecked_change),
            "the chip and the drawer count the same"
        );
        // Built again (a turn appended), the answer is the one kept, and still the same count.
        home.turn(json!({ "turnId": "c-later", "at": home.ago(10), "origin": "userSay", "userText": "Thanks",
            "replyText": "You're welcome." }));
        let again = chat_view_shared(&reads, &home.paths, 50).unwrap();
        assert_eq!(evidence_of(&again, "c-fast"), (2, 1, false));
    }

    /// P1-25: while the audit log does not read, a task's citations are read from the ledger's
    /// note, and that view is not kept: once the log reads again, the next view cites the final
    /// answer the run settled with, though no file the view is made from changed meanwhile. A task
    /// whose session is gone, or whose first run has not ended, is not looked for in the log.
    #[test]
    fn an_unreadable_audit_log_degrades_to_the_note_and_recovers_by_itself() {
        let home = Home::new();
        let session = worker_session(
            &home,
            "fast",
            &[
                ("w1", "bash", json!({ "command": "cargo test" }), "[t1] test result: ok"),
                ("w2", "read", json!({ "path": "/work/src/lib.rs" }), "[t2] fn main() {}"),
            ],
        );
        let created = |task: &str, session: &std::path::Path| {
            json!({ "event": "created", "task": task, "at": home.ago(100), "goal": "Fix the build",
                "prompt": "Fix the build", "owner": "lucia", "origin": "principal", "parent": null, "sessionId": "s1",
                "sessionPath": session, "cwd": "/work", "pid": 0, "pulse": "p-1" })
        };
        let gone = home.paths.home.join("sessions/gone.jsonl");
        for event in [
            created("t-fast", &session),
            json!({ "event": "state", "task": "t-fast", "at": home.ago(50), "state": "done", "note": "Checked [t1]." }),
            created("t-gone", &gone),
            json!({ "event": "state", "task": "t-gone", "at": home.ago(50), "state": "done", "note": "Done" }),
            created("t-new", &session),
        ] {
            home.append(&home.paths.ledger(), &event.to_string());
        }
        let answer = "The build passes [t1]; the entry point is as it should be [t2]. See also [t9].";
        home.audit(&[home.pulse(
            55,
            "p-2",
            Some("p-1"),
            json!({ "kind": "runSettled", "status": { "kind": "done", "text": "Done" }, "answer": answer }),
        )]);
        home.turn(json!({ "turnId": "c-fast", "at": home.ago(30), "origin": "principalStimulus",
            "replyText": "The build passes.", "stimulus": { "activation": "a-1", "kind": "result",
            "headline": "Build", "mustConvey": [], "taskIds": ["t-fast"] } }));
        let ledger = nypi_core::ledger::Ledger::new(home.paths.ledger()).try_snapshot().unwrap();
        let reads = ReadCache::new();
        let only = |id: &str| SettledAnswers::read(&reads, &home.paths, &ledger, [&TaskId(id.into())]);
        for id in ["t-gone", "t-new"] {
            let answers = only(id);
            assert!(answers.answers.is_empty() && !answers.unread, "{id} is not looked for");
        }

        // The day's audit file stops reading: a folder where the file was.
        let mut days = walk(&home.paths.audit());
        days.retain(|path| path.extension().is_some_and(|x| x == "jsonl"));
        let day = days.pop().expect("the audit log was written");
        let saved = home.paths.home.join("audit-saved.jsonl");
        std::fs::rename(&day, &saved).unwrap();
        std::fs::create_dir(&day).unwrap();
        assert!(only("t-fast").unread);
        for _ in 0..2 {
            let view = chat_view_shared(&reads, &home.paths, 50).unwrap();
            assert_eq!(evidence_of(&view, "c-fast"), (1, 0, false), "the note's citations while the log is unread");
        }

        std::fs::remove_dir(&day).unwrap();
        std::fs::rename(&saved, &day).unwrap();
        let view = chat_view_shared(&reads, &home.paths, 50).unwrap();
        assert_eq!(evidence_of(&view, "c-fast"), (2, 1, false), "the final answer's, with nothing else changed");
        let built = reads.stats().views_built;
        assert_eq!(evidence_of(&chat_view_shared(&reads, &home.paths, 50).unwrap(), "c-fast"), (2, 1, false));
        assert_eq!(reads.stats().views_built, built, "the whole view is kept");
    }

    /// P1-25: only a task that reported Done claims its changes were checked. One running,
    /// blocked, failed, or cancelled that changed a file with no check after it shows no amber
    /// "unchecked change" on its chip, as its drawer shows none; one Done does, on both.
    #[test]
    fn only_a_done_task_shows_an_unchecked_change() {
        let home = Home::new();
        let reads = ReadCache::new();
        let secrets = SecretScrubber::default();
        for (n, state) in ["running", "blockedOnUser", "failed", "cancelled", "done"].into_iter().enumerate() {
            let id = format!("t-{state}");
            let session = worker_session(
                &home,
                state,
                &[("w1", "write", json!({ "path": "/work/notes.txt", "content": "x" }), "[t1] wrote 1 byte")],
            );
            for event in [
                json!({ "event": "created", "task": id, "at": home.ago(100), "goal": "Edit notes",
                    "prompt": "Edit notes", "owner": "lucia", "origin": "principal", "parent": null,
                    "sessionId": format!("s-{state}"), "sessionPath": session, "cwd": "/work", "pid": 0,
                    "pulse": format!("p-{n}") }),
                json!({ "event": "state", "task": id, "at": home.ago(50), "state": state, "note": "" }),
            ] {
                home.append(&home.paths.ledger(), &event.to_string());
            }
            let turn = format!("c-{state}");
            home.turn(json!({ "turnId": turn, "at": home.ago(30), "origin": "principalStimulus",
                "replyText": "Notes.", "stimulus": { "activation": "a-1", "kind": "result", "headline": "Notes",
                "mustConvey": [], "taskIds": [id] } }));
            let view = chat_view_shared(&reads, &home.paths, 50).unwrap();
            let (.., unchecked) = evidence_of(&view, &turn);
            assert_eq!(unchecked, state == "done", "{state}");
            let drawer = super::super::story::kept(&reads, &home.paths, &id, &secrets, None).unwrap().unwrap();
            assert_eq!(unchecked, drawer.unchecked_change, "{state}: the chip and the drawer agree");
        }
    }

    /// DESIGN-8: a `principal/status.json` that does not read is no Principal at rest in silence:
    /// the card is drawn idle, the error goes to whoever reports it, and the shared chat view
    /// built meanwhile is told apart from one built while it read.
    #[test]
    fn an_unreadable_principal_status_is_shown_idle_and_reported() {
        let home = Home::new();
        let settings = Settings::default();
        let status = home.paths.principal_status();
        std::fs::create_dir_all(status.parent().unwrap()).unwrap();
        std::fs::write(&status, b"{ torn").unwrap();
        let reads = ReadCache::new();
        let (planes, unread) = planes(&reads, &home.paths, &settings, Utc::now());
        assert!(unread.is_some_and(|error| error.kind() == std::io::ErrorKind::InvalidData));
        assert!(planes.principal.active.is_none() && planes.principal.queued.is_empty());
        home.turn(json!({ "turnId": "c-1", "at": home.ago(30), "origin": "userSay", "userText": "Hi", "replyText": "Hello." }));
        let torn = chat_view_shared(&reads, &home.paths, 50).unwrap();
        assert_eq!(torn.turns.len(), 1);
        // Mended (no live writer: idle), it reads, and the view is built again for it.
        std::fs::remove_file(&status).unwrap();
        let built = reads.stats().views_built;
        let (_, unread) = super::planes(&reads, &home.paths, &settings, Utc::now());
        assert!(unread.is_none());
        assert_eq!(chat_view_shared(&reads, &home.paths, 50).unwrap(), torn);
        assert_eq!(reads.stats().views_built, built + 1, "an unreadable status is a state of the view's own");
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
        // Older ledger entries keep the worker envelope as the goal and have no titled event.
        let goal = "You are carrying out a task for the user on behalf of NyPi, the user's personal agent.\n\nTopic: Run the tests";
        for event in [
            json!({ "event": "created", "task": "t-1", "at": home.ago(100), "goal": goal,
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
        let view = chat_view(&home.paths, 50);
        let of = |id: &str| view.turns.iter().find(|turn| turn.turn_id == id).unwrap().attachments.clone();
        let told = of("c-1");
        assert_eq!(
            told,
            [
                TurnAttachment::Report {
                    task_id: "t-1".into(),
                    round: Some(0),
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
        let first = chat_view_shared(&reads, &one.paths, 50).unwrap();
        assert_eq!(first.turns[0].reply_text, "Here is the report.");
        assert_eq!((report(&first), evidence(&first)), (Some(false), false));
        assert_eq!(chat_view_shared(&reads, &two.paths, 50).unwrap().turns[0].reply_text, "Another home.");
        std::fs::create_dir_all(one.paths.vault().join("10-workspaces/tests")).unwrap();
        std::fs::write(one.paths.vault().join("10-workspaces/tests/report.md"), "The tests pass [t1].\n").unwrap();
        let reported = chat_view_shared(&reads, &one.paths, 50).unwrap();
        assert_eq!((report(&reported), evidence(&reported)), (Some(true), false));
        std::fs::copy(&written, later(&one)).unwrap();
        let evidenced = chat_view_shared(&reads, &one.paths, 50).unwrap();
        assert_eq!((report(&evidenced), evidence(&evidenced)), (Some(true), true));
        // A later round and an archive rename both preserve the report this turn announced.
        let vault = Vault::open_existing(&one.paths.vault()).unwrap();
        std::fs::rename(
            one.paths.vault().join("10-workspaces/tests/report.md"),
            one.paths.vault().join("10-workspaces/tests/report.round-0.md"),
        )
        .unwrap();
        vault.write("10-workspaces/tests/report.md", "Round one", nypi_vault::vault::WriteMode::Replace).unwrap();
        one.append(
            &one.paths.ledger(),
            &json!({"event":"reopened","task":"t-1","at":one.ago(1),"round":1,"prompt":"again","pid":0}).to_string(),
        );
        vault.archive("10-workspaces/tests", "2026-11").unwrap();
        let saved = chat_view_shared(&reads, &one.paths, 50).unwrap();
        assert!(matches!(
            &saved.turns[0].attachments[0],
            TurnAttachment::Report { round: Some(0), has_report_md: true, .. }
        ));
        let record = nypi_core::ledger::Ledger::new(one.paths.ledger()).get(&TaskId("t-1".into())).unwrap();
        for (round, expected) in [(0, "The tests pass [t1]."), (1, "Round one")] {
            let path = nypi_core::evidence::report_path(&vault, &record, round).unwrap().unwrap();
            assert_eq!(vault.read(&path).unwrap().trim(), expected);
        }
        let theirs = chat_view_shared(&reads, &two.paths, 50).unwrap();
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
        let view = chat_view(&home.paths, 50);
        let of = |id: &str| view.turns.iter().find(|turn| turn.turn_id == id).unwrap().attachments.clone();
        assert_eq!(
            of("c-direct"),
            [TurnAttachment::Report {
                task_id: "t-done".into(),
                round: Some(0),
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
        use super::super::fixture::{TaskSpec, created, finished, settled, tool};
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
        let review = |id: &str| {
            let detail =
                super::super::story::kept(&ReadCache::new(), &home.paths, id, &SecretScrubber::default(), None)
                    .unwrap()
                    .unwrap();
            let accepted = detail.steps.iter().find_map(|step| match step {
                nypi_board_proto::StoryStep::Review { accepted, .. } => Some(*accepted),
                _ => None,
            });
            (accepted, detail.rounds)
        };
        assert_eq!(review("t-a"), (Some(true), 0), "the sibling was accepted");
        assert_eq!(review("t-b"), (Some(false), 1), "the one it named was sent back");
    }

    /// Decision D150: the step of a `start_task` call links to the task the call began by the id
    /// its line of the story carries, never by its reply's words; a story kept before then,
    /// which named the task only in those words, links the same.
    #[test]
    fn a_start_task_step_links_to_its_task_by_the_storys_id() {
        use super::super::fixture::{created, finished, started, tool, user_signal};
        let home = Home::new();
        home.activation(
            "a-new",
            &[
                created(&home, 100, principal::Priority::P0, "Build it", user_signal("Build it")),
                started(&home, 95, json!({ "instruction": "Build it" }), "t-new", "p-new"),
                tool(&home, 94, "steer_task", json!({ "task_id": "t-new", "message": "faster" }), "Steered."),
                tool(&home, 93, "goals", json!({ "action": "list" }), "Started task t-not (pulse p-x)."),
                finished(&home, 90, "Started the build.", 0.001),
            ],
        );
        let old = [
            json!({ "event": "created", "at": home.ago(80), "priority": "P0", "topic": "Run it",
                "trigger": { "kind": "userSignal", "topic": "Run it", "urgency": "normal", "conversation": "",
                    "gathered": "", "focus": null } }),
            json!({ "event": "toolResult", "at": home.ago(75), "tool": "start_task", "callId": "c1",
                "arguments": { "instruction": "Run it" }, "output": "Started task t-old (pulse p-old). You review it when it settles.",
                "durationMs": 40, "isError": false }),
            json!({ "event": "finished", "at": home.ago(70), "summary": "Started it.", "tokens": 5, "cost": 0.001 }),
        ];
        home.activation_lines("a-old", &old.iter().map(serde_json::Value::to_string).collect::<Vec<_>>());
        let links = |id: &str| -> Vec<(String, Option<String>)> {
            activation_detail(&ReadCache::new(), &home.paths, id)
                .unwrap()
                .unwrap()
                .steps
                .into_iter()
                .filter_map(|step| match step {
                    ActivationStep::Tool { name, task, .. } => Some((name, task)),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            links("a-new"),
            [
                ("start_task".to_string(), Some("t-new".to_string())),
                ("steer_task".into(), Some("t-new".into())),
                ("goals".into(), None),
            ]
        );
        assert_eq!(links("a-old"), [("start_task".to_string(), Some("t-old".to_string()))]);
    }
}
