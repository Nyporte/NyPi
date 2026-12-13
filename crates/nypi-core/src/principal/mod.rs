//! The Principal (decision D84): the executive plane of a conversation. The chat module talks
//! with the user and reads; the task pool's workers act on devices; the Principal, between
//! them, decides. It runs on the strongest model, never speaks to the user (it asks the chat
//! module to: `stimulate_chat` tells, and `ask_chairman` puts a decision that is the Chairman's,
//! decision D220), and its objective is to advance the user's goals: it
//! starts, steers, reviews, and sends back tasks, and keeps Lucia's own stores (vault, goals,
//! memory, assets, schedules).
//!
//! It is one, and does one thing at a time: an **activation**. Whatever wakes it (the user
//! through the chat module, P0; a task that settled, material handed in, a schedule's prompt,
//! P1; a Global Duty Review, P2) becomes an activation with an id (`a-...`), queued by
//! priority. When the user's signal arrives while a lower one runs, only the model's request in
//! flight is stopped: the steps it completed are kept, the activation is suspended, the user's
//! runs to its end, and the suspended one resumes with a note of what was decided meanwhile,
//! read from the decision journal. A second signal from the user while theirs runs joins it.
//!
//! Nothing here happens out of sight: every activation's steps are written to
//! `principal/activations/<id>.jsonl` as they happen, its life to `stores/activations.jsonl`,
//! and its outcome to `stores/decisions.jsonl`, all through the secret scrubber.

use std::sync::{Arc, Mutex};

use nypi_agent::{Agent, AgentConfig, Tool};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::config::Paths;
use crate::place::Focus;
use crate::pulse::PulseId;
use crate::schedule::ScheduleStore;
use crate::status::StatusKind;
use crate::task_pool::{Review, TaskBrief, TaskPool};

mod acp;
mod direct;
mod fallback;
pub mod handed;
mod harness;
mod journal;
mod recovery;
mod runner;
mod tools;

pub use journal::{
    ActivationEvent, ActivationLine, Decision, DecisionJournal, SavedStatus, activation_index, activation_lines,
    read_activation, saved_status, try_saved_status,
};

pub(crate) use acp::on_this_computer;
pub use fallback::AcpSource;

use journal::{Logs, Transition};
use runner::{Runner, Touched, Wake};
use tools::{AskChairman, Attributing, ConcludeActivation, InspectTaskEvidence, StimulateChat, task_tools};

/// The module name on pulses and audit records.
pub const PRINCIPAL_MODULE: &str = "principal";

/// Decisions shown in the prompt, newest last.
const RECENT_DECISIONS: usize = 15;

/// A tool's output kept in an activation's log.
const LOGGED_OUTPUT_CHARS: usize = 20_000;

/// A decision's summary, as the journal keeps it.
const SUMMARY_CHARS: usize = 800;

/// A worker's report as the Principal is shown it.
const REPORT_CHARS: usize = 4000;

/// How urgent what woke the Principal is. P0 comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Priority {
    /// The user, through the chat module.
    P0,
    /// An event: a task settled, material was handed in, a schedule fired.
    P1,
    /// The Global Duty Review (decision D145): nobody asked, she looks over her duties.
    P2,
}

impl Priority {
    pub fn label(self) -> &'static str {
        match self {
            Priority::P0 => "P0 User",
            Priority::P1 => "P1 Event",
            Priority::P2 => "P2 Idle",
        }
    }
}

/// What woke the Principal, with what it needs to know.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Trigger {
    /// The chat module handed the user's request up, after replying to them.
    UserSignal {
        /// The user's words in a line, made by the harness (decision D114): chat drafts nothing.
        topic: String,
        /// What the user said, whole (decision D114); empty in activations logged before.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        user_text: String,
        /// `normal`, or `interrupt` (it stops whatever runs, the user's too).
        urgency: String,
        /// The conversation as it stood after chat's reply, verbatim.
        conversation: String,
        /// What chat looked up in that turn, in brief.
        gathered: String,
        focus: Option<Focus>,
        /// The decision this request answers, when explicitly targeted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<String>,
        /// The user's turn that began the trace (decision D121); None in activations logged
        /// before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trace_id: Option<String>,
        /// What the user attached to their message (decision D141), named, never its bytes:
        /// shown to the Principal with its opening message, and handed on to the tasks it starts.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<crate::attachments::UserAttachment>,
    },
    /// A task the Principal started settled, and is its to review.
    TaskSettled(Box<Settled>),
    /// Tasks for the same goal, or started by the same activation, settled together and are
    /// reviewed in one pass (decision D87).
    TaskSettledBatch { tasks: Vec<Settled> },
    /// Material came in from outside (the inbound webhook).
    Inbound { source: String, note: String, text: String },
    /// A schedule fired with a prompt, for the goal it serves, where it was set.
    SchedulePrompt {
        schedule: String,
        /// The scheduler's occurrence; absent on older stories and ordinary sourced prompts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occurrence: Option<u64>,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focus: Option<Focus>,
    },
    /// A Global Duty Review (decision D145; `idle` in every log since D85): `why` is the word of
    /// the clock it came by (`review_log::Why::word`: `quiet`, `periodic`, or `manual` for one
    /// asked for by hand), `digest` the words handed in with one asked for by hand (what `nypi
    /// goals review` adds), empty for one the clocks started. What a review opens with is its
    /// briefing pack's (decision D149); a story kept before then holds the state it was given
    /// here, which is why the name stays.
    Idle {
        why: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        digest: String,
    },
}

/// A task that settled, as the Principal reviews it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "StoredSettled")]
pub struct Settled {
    /// The task, in the pool and the ledger alike (decision D129).
    pub task: String,
    /// The ledger task of the round that settled, when it was another than `task`: what a
    /// record written before decision D129 says, when each round was a ledger task of its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ledger_task: Option<String>,
    pub round: u32,
    pub workspace: Option<String>,
    pub brief: TaskBrief,
    /// How the run ended (decision D150): what decides anything by the status reads this, never
    /// the words of `status`. `statusKind` on the line, since a trigger's own tag is `kind`.
    pub status_kind: StatusKind,
    /// The status in words, as the run gave it (`Done: built`): shown, never read for its kind.
    pub status: String,
    pub answer: String,
    pub evidence: String,
    /// Reviews of this settlement whose model call failed (decision D104): one more is held and
    /// run, after which the user is told what the task reported.
    #[serde(skip_serializing_if = "is_zero")]
    pub review_attempts: u8,
}

fn is_zero(n: &u8) -> bool {
    *n == 0
}

/// A settlement as a line of an activation's story holds it. One kept before decision D150
/// names no `statusKind`: its kind is the word its status begins with, read here, once, as the
/// line is read. A status that begins with none of the four words was never a Done, and reads
/// as `Failed`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredSettled {
    task: String,
    #[serde(default)]
    ledger_task: Option<String>,
    round: u32,
    workspace: Option<String>,
    brief: TaskBrief,
    #[serde(default)]
    status_kind: Option<StatusKind>,
    status: String,
    answer: String,
    evidence: String,
    #[serde(default)]
    review_attempts: u8,
}

impl From<StoredSettled> for Settled {
    fn from(stored: StoredSettled) -> Settled {
        let StoredSettled {
            task,
            ledger_task,
            round,
            workspace,
            brief,
            status_kind,
            status,
            answer,
            evidence,
            review_attempts,
        } = stored;
        let status_kind = status_kind.or_else(|| StatusKind::leading(&status)).unwrap_or(StatusKind::Failed);
        Settled { task, ledger_task, round, workspace, brief, status_kind, status, answer, evidence, review_attempts }
    }
}

impl Settled {
    /// The ledger task of the round that settled.
    pub fn ledger_id(&self) -> &str {
        self.ledger_task.as_deref().unwrap_or(&self.task)
    }

    /// The worker reported Done.
    pub fn done(&self) -> bool {
        self.status_kind == StatusKind::Done
    }

    /// Whether `other` is reviewed with it: it serves the same goal, or the same activation
    /// started it.
    fn goes_with(&self, other: &Settled) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
        same(&self.brief.goal, &other.brief.goal)
            || same(&self.brief.spawned_by_activation, &other.brief.spawned_by_activation)
    }
}

/// A decision keeps one journal address even if its first reply's Chat receipt was lost.
/// Hash the caller's target so a filename never contains client-supplied path components.
pub(crate) fn decision_activation_id(target: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, target.as_bytes());
    let key: String = digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
    format!("a-reply-{key}")
}

/// The first reply was already accepted. Unlike a filesystem failure, this settles a stale card.
#[derive(Debug)]
pub(crate) struct DecisionAnswered;

impl std::fmt::Display for DecisionAnswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("This decision already has an accepted reply.")
    }
}

impl std::error::Error for DecisionAnswered {}

pub(crate) fn decision_answered() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::AlreadyExists, DecisionAnswered)
}

impl Trigger {
    /// The user's request as chat hands it up (decision D114): their words whole, their topic
    /// the first 80 characters of them, the conversation as it stood after chat's reply, and
    /// what chat read on the way.
    pub fn user_signal(
        user_text: &str,
        urgency: &str,
        conversation: String,
        gathered: String,
        focus: Option<Focus>,
    ) -> Trigger {
        Trigger::UserSignal {
            topic: one_line(user_text, 80),
            user_text: user_text.trim().to_string(),
            urgency: urgency.to_string(),
            conversation,
            gathered,
            focus,
            reply_to: None,
            trace_id: None,
            attachments: Vec::new(),
        }
    }

    /// The same, with what the user attached to their message (decision D141). Sent with no
    /// words, its topic names the files.
    pub fn with_attachments(mut self, given: Vec<crate::attachments::UserAttachment>) -> Trigger {
        if let Trigger::UserSignal { attachments, topic, .. } = &mut self {
            if topic.trim().is_empty() {
                *topic = one_line(&crate::attachments::summary(&given), 80);
            }
            *attachments = given;
        }
        self
    }

    /// Preserve the addressed decision across journal recovery and both Principal runners.
    pub(crate) fn with_reply_to(mut self, target: Option<String>) -> Self {
        if let Self::UserSignal { reply_to, .. } = &mut self {
            *reply_to = target;
        }
        self
    }

    /// A joined signal uses the running activation's task defaults. Keep requests with
    /// distinct destinations or a new bundle of files in their own activation.
    fn can_join(&self, active: &Self) -> bool {
        matches!((self, active),
            (Self::UserSignal { focus, reply_to, attachments, .. },
             Self::UserSignal { focus: here, reply_to: decision, .. })
                if focus == here && reply_to == decision && attachments.is_empty())
    }

    /// What the user attached to the message that woke it.
    pub fn attachments(&self) -> &[crate::attachments::UserAttachment] {
        match self {
            Trigger::UserSignal { attachments, .. } => attachments,
            _ => &[],
        }
    }

    /// The same, of the causal trace `trace` (decision D121): the user's turn that began it.
    pub fn with_trace(mut self, trace: &str) -> Trigger {
        if let Trigger::UserSignal { trace_id, .. } = &mut self {
            *trace_id = Some(trace.to_string());
        }
        self
    }

    /// The trace what woke the Principal belongs to, when it came from one (decision D121): the
    /// user's turn behind a signal, the trace a settled task was started in (a batch's first
    /// task's that names one). A schedule, inbound material, and a review begin a trace of
    /// their own, under the activation's id.
    pub fn trace_id(&self) -> Option<&str> {
        match self {
            Trigger::UserSignal { trace_id, .. } => trace_id.as_deref(),
            Trigger::TaskSettled(settled) => settled.brief.trace_id.as_deref(),
            Trigger::TaskSettledBatch { tasks } => tasks.iter().find_map(|settled| settled.brief.trace_id.as_deref()),
            Trigger::Inbound { .. } | Trigger::SchedulePrompt { .. } | Trigger::Idle { .. } => None,
        }
    }

    /// A firing that the hub must hand off exactly once, even when the order is offered again.
    pub fn occurrence(&self) -> Option<(&str, u64)> {
        match self {
            Trigger::SchedulePrompt { schedule, occurrence: Some(number), .. } => Some((schedule, *number)),
            _ => None,
        }
    }

    pub fn priority(&self) -> Priority {
        match self {
            Trigger::UserSignal { .. } => Priority::P0,
            Trigger::TaskSettled(_)
            | Trigger::TaskSettledBatch { .. }
            | Trigger::Inbound { .. }
            | Trigger::SchedulePrompt { .. } => Priority::P1,
            Trigger::Idle { .. } => Priority::P2,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Trigger::UserSignal { .. } => "userSignal",
            Trigger::TaskSettled(_) => "taskSettled",
            Trigger::TaskSettledBatch { .. } => "taskSettledBatch",
            Trigger::Inbound { .. } => "inbound",
            Trigger::SchedulePrompt { .. } => "schedulePrompt",
            Trigger::Idle { .. } => "idle",
        }
    }

    pub fn topic(&self) -> String {
        match self {
            Trigger::UserSignal { topic, .. } => topic.clone(),
            Trigger::TaskSettled(settled) if settled.review_attempts > 0 => {
                format!("Review task {} again: {}", settled.task, settled.brief.name())
            }
            Trigger::TaskSettled(settled) => format!("Review task {}: {}", settled.task, settled.brief.name()),
            Trigger::TaskSettledBatch { tasks } => {
                let names: Vec<&str> = tasks.iter().map(|settled| settled.task.as_str()).collect();
                match tasks.first().and_then(|first| first.brief.goal.as_deref()) {
                    Some(goal) => format!("Review {} tasks for goal {goal}: {}", tasks.len(), names.join(", ")),
                    None => format!("Review {} tasks started together: {}", tasks.len(), names.join(", ")),
                }
            }
            Trigger::Inbound { note, .. } => format!("File {note}"),
            Trigger::SchedulePrompt { text, .. } => format!("Scheduled: {}", crate::ledger::short_title(text)),
            Trigger::Idle { why, .. } => match crate::review_log::Why::of_word(why) {
                crate::review_log::Why::Quiet => "Global Duty Review (work went quiet)".into(),
                crate::review_log::Why::Periodic => "Global Duty Review (hourly)".into(),
                _ => "Global Duty Review (asked for)".into(),
            },
        }
    }

    /// From a task's settlement, for review.
    pub fn settled(review: &Review) -> Trigger {
        Trigger::TaskSettled(Box::new(Settled {
            task: review.task.0.clone(),
            ledger_task: None,
            round: review.round,
            workspace: review.workspace.clone(),
            brief: review.brief.clone(),
            status_kind: review.settlement.status.kind,
            status: review.settlement.status.to_string(),
            answer: review.settlement.answer.clone(),
            evidence: review.settlement.evidence.clone(),
            review_attempts: 0,
        }))
    }

    /// The tasks it is the review of.
    pub fn settled_tasks(&self) -> Vec<&Settled> {
        match self {
            Trigger::TaskSettled(settled) => vec![settled],
            Trigger::TaskSettledBatch { tasks } => tasks.iter().collect(),
            _ => Vec::new(),
        }
    }

    /// Whether it must end disposed of (decision D87): the user's request, a task's
    /// settlement, a schedule's prompt.
    fn needs_disposition(&self) -> bool {
        matches!(
            self,
            Trigger::UserSignal { .. }
                | Trigger::TaskSettled(_)
                | Trigger::TaskSettledBatch { .. }
                | Trigger::Inbound { .. }
                | Trigger::SchedulePrompt { .. }
        )
    }

    fn urgent(&self) -> bool {
        matches!(self, Trigger::UserSignal { urgency, .. } if urgency == "interrupt")
    }

    pub fn focus(&self) -> Option<Focus> {
        match self {
            Trigger::UserSignal { focus, .. } | Trigger::SchedulePrompt { focus, .. } => focus.clone(),
            _ => None,
        }
    }

    fn conversation(&self) -> Option<String> {
        match self {
            Trigger::UserSignal { conversation, .. } if !conversation.trim().is_empty() => Some(conversation.clone()),
            _ => None,
        }
    }

    /// The activation's opening message. `dossiers` are the settled tasks' briefs, reports, and
    /// evidence manifests as they read now, in the order of `settled_tasks`.
    fn message(
        &self,
        prompts: &crate::prompt_book::PromptBook,
        max_rounds: u32,
        dossiers: &[crate::evidence::Dossier],
    ) -> String {
        match self {
            Trigger::UserSignal { urgency, conversation, gathered, focus, reply_to, user_text, .. } => {
                let where_line =
                    focus.as_ref().map(|focus| format!("\nWhere the user is: {focus}")).unwrap_or_default();
                // An answer to a decision reaches the Principal whole and by the decision's id,
                // whatever the conversation above had to cut (a long question it quoted).
                let conversation = match reply_to.as_deref().filter(|_| !user_text.trim().is_empty()) {
                    Some(id) => {
                        let answer =
                            format!("The user's answer to decision {id}, in their own words:\n{}", user_text.trim());
                        match conversation.trim() {
                            "" => answer,
                            above => format!("{above}\n\n{answer}"),
                        }
                    }
                    None => conversation.trim().to_string(),
                };
                let gathered_block = if gathered.trim().is_empty() {
                    String::new()
                } else {
                    format!("\n\nWhat chat looked up in that turn:\n{gathered}")
                };
                prompts.render(
                    "principal-user-signal",
                    &[
                        ("urgency", urgency.as_str()),
                        ("where_line", &where_line),
                        ("conversation", conversation.trim()),
                        ("gathered_block", &gathered_block),
                    ],
                )
            }
            Trigger::TaskSettled(settled) => review_note(prompts, settled, max_rounds, dossiers.first()),
            Trigger::TaskSettledBatch { tasks } => {
                let notes: String = tasks
                    .iter()
                    .enumerate()
                    .map(|(at, settled)| review_note(prompts, settled, max_rounds, dossiers.get(at)))
                    .collect::<Vec<_>>()
                    .join("\n\n---\n\n");
                let count = tasks.len().to_string();
                prompts.render("principal-review-batch", &[("count", &count), ("notes", &notes)])
            }
            Trigger::Inbound { source, note, text } => prompts.render(
                "principal-inbound",
                &[("source", source.as_str()), ("note", note.as_str()), ("text", text.as_str())],
            ),
            Trigger::SchedulePrompt { schedule, text, goal, .. } => {
                let goal_note = goal
                    .as_ref()
                    .map(|goal| format!(" It serves goal {goal}: give that `goal` to a task you start for it."))
                    .unwrap_or_default();
                prompts.render(
                    "principal-schedule",
                    &[("schedule", schedule.as_str()), ("goal_note", &goal_note), ("text", text.as_str())],
                )
            }
            Trigger::Idle { why, digest } => {
                let why = crate::review_log::Why::of_word(why).told();
                // The words handed in follow the opening line; with none, nothing does.
                let words = match digest.trim() {
                    "" => String::new(),
                    words => format!("\n{words}"),
                };
                prompts.render("principal-idle", &[("why", why), ("digest", &words)])
            }
        }
    }
}

/// An activation's opening message without the situation above it: what woke the Principal.
pub fn activation_text(opening: &str) -> &str {
    let mut text = opening;
    for close in ["</situational_radar>", "</briefing_pack>"] {
        if let Some(at) = text.find(close) {
            text = text[at + close.len()..].trim_start();
        }
    }
    text
}

/// What the Principal asks the chat module to tell the user (decision D84): the chat module
/// is the only voice, and phrases this in it, keeping every fact.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Stimulus {
    pub activation: String,
    /// `result`, `question`, `update`, `alert`.
    pub kind: String,
    pub headline: String,
    pub must_convey: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault_ref: Option<String>,
    /// The ledger tasks (`t-...`) it tells of, filled in by the harness (decision D114): their
    /// reports and evidence open beneath chat's message.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub task_ids: Vec<String>,
    /// Rounds whose reports the Principal attached. Older turns have only task ids.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub task_rounds: std::collections::BTreeMap<String, u32>,
    /// Notes, files, and links the Principal attached.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<ArtifactRef>,
    /// The causal trace it tells of (decision D121); the turn that conveys it carries it on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// A `direct` task's answer delivered without a review (decision D105): the id of the
    /// delivery, which its line in the decision journal is under. None for a stimulus an
    /// activation asked for. Marked since decision D121, so the board links a delivery to its task
    /// by ids, never by time or headline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct: Option<String>,
    /// What the user may pick from, when the Principal needs a decision with a few clear answers
    /// (decision D144): two to four, each with the words sent as the user's reply when it is
    /// picked. The board shows them as cards beneath chat's message; chat's words name them, so
    /// a reply in words works everywhere.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<DecisionChoice>,
    /// Which of the Chairman's four matters the question is, as `ask_chairman` named it (decision
    /// D220). None for everything `stimulate_chat` tells, and for a stimulus written before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<ChairmanMatter>,
}

/// The four matters that are the Chairman's to decide (decisions D154, D220): the only questions
/// `ask_chairman` takes, each named by its `category`. Every other choice is the General
/// Manager's, and `stimulate_chat` cannot ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChairmanMatter {
    /// Spending money, a paid purchase, or a commercial commitment.
    Money,
    /// Credentials or two-factor codes, proving identity, or signing anything legal.
    CredentialsOrLegal,
    /// An outside action in the user's name that cannot be undone, or the permanent loss of
    /// irreplaceable data.
    IrreversibleOutward,
    /// A major choice of product, career, business, or life direction where the user's own
    /// judgment is the point.
    LifeOrProductDirection,
}

impl ChairmanMatter {
    pub const ALL: [ChairmanMatter; 4] = [
        ChairmanMatter::Money,
        ChairmanMatter::CredentialsOrLegal,
        ChairmanMatter::IrreversibleOutward,
        ChairmanMatter::LifeOrProductDirection,
    ];

    /// Its name as the tool's schema and the stored stimulus give it.
    pub fn tag(self) -> &'static str {
        match self {
            ChairmanMatter::Money => "money",
            ChairmanMatter::CredentialsOrLegal => "credentials_or_legal",
            ChairmanMatter::IrreversibleOutward => "irreversible_outward",
            ChairmanMatter::LifeOrProductDirection => "life_or_product_direction",
        }
    }

    /// The matter a call named, by its tag.
    pub fn of_tag(tag: &str) -> Option<ChairmanMatter> {
        ChairmanMatter::ALL.into_iter().find(|matter| matter.tag() == tag.trim())
    }

    /// What chat is told the decision is about, in its note.
    pub(crate) fn told(self) -> &'static str {
        match self {
            ChairmanMatter::Money => "money or a commercial commitment",
            ChairmanMatter::CredentialsOrLegal => "credentials, proving identity, or legal signing",
            ChairmanMatter::IrreversibleOutward => {
                "an outside action in the user's name that cannot be undone, or data that cannot be replaced"
            }
            ChairmanMatter::LifeOrProductDirection => "the direction of the user's product, career, or life",
        }
    }
}

impl Stimulus {
    /// Only an explicit question or a set of choices creates a decision for the user.
    pub(crate) fn asks_user(&self) -> bool {
        !self.choices.is_empty() || self.ask_user.as_deref().is_some_and(|ask| !ask.trim().is_empty())
    }
}

/// The most choices a stimulus offers, and the fewest that make a choice (decision D144).
pub const MAX_CHOICES: usize = 4;
pub const MIN_CHOICES: usize = 2;
/// How long each part of a choice may be, in characters.
const CHOICE_LABEL_CHARS: usize = 80;
const CHOICE_DESCRIPTION_CHARS: usize = 240;
const CHOICE_REPLY_CHARS: usize = 600;

/// One answer the user may pick (decision D144), for a decision that is the Chairman's (decision D154).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DecisionChoice {
    /// A few words on its button: "Buy the annual plan", "Plan B", "Not now".
    pub label: String,
    /// What is sent as the user's message when it is picked, whole in itself, since it is all the
    /// next turn reads of the choice: "Buy the annual plan for $96."
    pub reply: String,
    /// Its trade-off or effect, in one line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The Principal's recommendation; one choice at most.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub recommended: bool,
}

impl DecisionChoice {
    /// The choices an `ask_chairman` call gave, made tidy: each part trimmed and cut to its
    /// length, entries without a label dropped, the same label kept once, the reply the label
    /// when none was given, one recommendation at most, and `MAX_CHOICES` at most. Empty when
    /// none were given; an error the model can read when fewer than `MIN_CHOICES` are left.
    pub fn from_args(value: &serde_json::Value) -> Result<Vec<DecisionChoice>, String> {
        let items = match value {
            serde_json::Value::Null => return Ok(Vec::new()),
            serde_json::Value::Array(items) => items,
            _ => return Err("`choices` is a list of objects with `label` and `reply`".into()),
        };
        let field = |item: &serde_json::Value, key: &str, chars: usize| {
            let text = one_line(item[key].as_str().unwrap_or_default(), chars);
            (!text.is_empty()).then_some(text)
        };
        let mut choices: Vec<DecisionChoice> = Vec::new();
        for item in items {
            let Some(label) = field(item, "label", CHOICE_LABEL_CHARS) else { continue };
            if choices.iter().any(|known| known.label.eq_ignore_ascii_case(&label)) {
                continue;
            }
            // A reply keeps its lines: it is the user's whole message.
            let reply = item["reply"].as_str().map(str::trim).filter(|reply| !reply.is_empty());
            let reply = reply.map(|reply| reply.chars().take(CHOICE_REPLY_CHARS).collect());
            let recommended =
                item["recommended"].as_bool().unwrap_or(false) && !choices.iter().any(|known| known.recommended);
            choices.push(DecisionChoice {
                reply: reply.unwrap_or_else(|| label.clone()),
                label,
                description: field(item, "description", CHOICE_DESCRIPTION_CHARS),
                recommended,
            });
        }
        if items.is_empty() {
            return Ok(Vec::new());
        }
        if choices.len() < MIN_CHOICES {
            return Err(format!(
                "`choices` needs {MIN_CHOICES} to {MAX_CHOICES} entries with distinct labels; leave it out for an \
                 open question (ask_user)"
            ));
        }
        choices.truncate(MAX_CHOICES);
        Ok(choices)
    }
}

/// A note, file, or link beneath chat's message (decision D114).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArtifactRef {
    /// `vault`, `file`, or `url`.
    pub kind: String,
    pub label: String,
    pub target: String,
}

/// An activation as the status and the board show it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivationView {
    pub id: String,
    pub priority: Priority,
    pub kind: String,
    pub topic: String,
    /// Steps completed so far (model turns and tool results).
    pub steps: usize,
    pub created: String,
}

/// What the Principal is doing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrincipalStatus {
    pub active: Option<ActivationView>,
    /// The top of the stack last.
    pub suspended: Vec<ActivationView>,
    /// In the order they will run.
    pub queued: Vec<ActivationView>,
    /// What its last activation ran on (`agy/<model>`, or NyPi's own `provider/model`), and
    /// how its agent is doing when it failed (decision D144). Filled in as the status is read
    /// (`PrincipalHandle::status`), never kept in the saved status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<String>,
}

impl PrincipalStatus {
    /// In a few lines, for the chat module and the task tools.
    pub fn describe(&self) -> String {
        let line = |view: &ActivationView| {
            format!("{} [{}] {} ({} steps)", view.id, view.priority.label(), view.topic, view.steps)
        };
        let mut lines = vec![match &self.active {
            Some(active) => format!("Active: {}", line(active)),
            None => "Idle.".to_string(),
        }];
        for view in self.suspended.iter().rev() {
            lines.push(format!("Suspended: {}", line(view)));
        }
        for view in &self.queued {
            lines.push(format!("Queued: {}", line(view)));
        }
        if let Some(on) = &self.runs_on {
            let when = if self.active.is_some() { "Runs on" } else { "Last ran on" };
            lines.push(format!("{when}: {on}"));
        }
        lines.join("\n")
    }
}

/// A new activation's id.
pub fn new_activation_id() -> String {
    format!("a-{}", &uuid::Uuid::now_v7().simple().to_string()[16..])
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub(crate) fn one_line(text: &str, chars: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= chars { line } else { format!("{}…", line.chars().take(chars).collect::<String>()) }
}

/// What the tools of the activation under way need to know of it.
#[derive(Clone, Default)]
struct Current {
    id: String,
    /// The causal trace the activation is of (decision D121): what it starts and says carries it.
    trace_id: String,
    cause: Option<PulseId>,
    focus: Option<Focus>,
    conversation: Option<String>,
    /// What the user attached to the requests it handles (decision D141): a task it starts takes
    /// them unless `start_task` names others.
    attachments: Vec<crate::attachments::UserAttachment>,
    work: Arc<Mutex<Touched>>,
}

type CurrentSlot = Arc<Mutex<Option<Current>>>;

/// How the rest of the conversation reaches the Principal.
#[derive(Clone)]
pub struct PrincipalHandle {
    inbox: mpsc::UnboundedSender<Wake>,
    logs: Logs,
    status: Arc<Mutex<PrincipalStatus>>,
    journal: DecisionJournal,
    paths: Paths,
    standing: Arc<Mutex<fallback::Standing>>,
    review: Arc<ReviewWatch>,
    direct: direct::DirectQueue,
}

/// The Global Duty Review's clocks (decision D145), and the signal that a run began or ended: the
/// runner reads the clocks when it has nothing to do, and the handle is told of every run, so the
/// quiet clock runs from the moment work stopped, whatever the runner was doing then.
struct ReviewWatch {
    clocks: Mutex<crate::global_review::Clocks>,
    changed: tokio::sync::Notify,
}

impl PrincipalHandle {
    /// What the Principal runs on under `settings`, and how its agent is doing, in a line.
    pub fn describe_runner(&self, settings: &crate::config::Settings) -> String {
        fallback::describe(&self.standing, settings)
    }

    /// Accept the request on disk before publishing it to the runner. Scheduled occurrences
    /// already have a durable offer, and a direct delivery has no Principal activation.
    pub fn wake_caused(&self, id: String, trigger: Trigger, cause: Option<PulseId>) -> std::io::Result<()> {
        if self.inbox.is_closed() {
            return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the Principal stopped"));
        }
        let wake = Wake { id, trigger, cause };
        // A direct settlement is no activation, but it is accepted on disk all the same before
        // the runner hears of it: a busy Principal and then a crash or a move must not lose it
        // (the hub's recovery delivers what `principal/direct.json` still holds).
        if let Trigger::TaskSettled(settled) = &wake.trigger
            && wake.direct()
            && !self.direct.accept(&wake.id, settled)?
        {
            return Ok(());
        }
        if wake.trigger.occurrence().is_none()
            && !wake.direct()
            && !self
                .logs
                .moved(&runner::Activation::of(wake.clone()), Transition::Created { summary: String::new() })?
        {
            return Ok(());
        }
        self.inbox.send(wake).map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the Principal stopped"))
    }

    /// The id is returned only after handoff succeeded.
    pub fn wake(&self, trigger: Trigger) -> std::io::Result<String> {
        let id = new_activation_id();
        self.wake_caused(id.clone(), trigger, None)?;
        Ok(id)
    }

    /// A run began or ended, the pool's or the conversation's own worker's, and `executing` says
    /// whether any works now. The Global Duty Review's clocks follow it: every ten minutes while
    /// none works, every hour while one does (decisions D145, D146).
    pub fn work_changed(&self, executing: bool) {
        self.review.clocks.lock().unwrap().work(executing, tokio::time::Instant::now());
        self.review.changed.notify_one();
    }

    /// Whether a Global Duty Review runs or waits now: there is one at a time (decision D145).
    pub fn reviewing(&self) -> bool {
        let status = self.status.lock().unwrap();
        status.active.iter().chain(&status.suspended).chain(&status.queued).any(|activation| activation.kind == "idle")
    }

    /// What it is doing, and what it runs on (decision D144).
    pub fn status(&self) -> PrincipalStatus {
        let mut status = self.status.lock().unwrap().clone();
        status.runs_on = self.standing.lock().unwrap().runs_on();
        status
    }

    pub fn journal(&self) -> &DecisionJournal {
        &self.journal
    }

    pub fn paths(&self) -> &Paths {
        &self.paths
    }
}

/// Says that a task's review ended: accepted, whether chat was asked to tell the user, the round.
pub type ReviewEnded = Arc<dyn Fn(&Settled, bool, bool, u32) + Send + Sync>;

/// Everything the Principal is made of.
pub struct PrincipalParts {
    /// The model, its key, and its stream; the tools and prompt are filled in here.
    pub config: AgentConfig,
    /// How it follows the Planning model (`principal.model`, else the work model; decision
    /// D106); None keeps the model it was given (tests).
    pub live: Option<crate::live_settings::SlotLive>,
    /// How its ACP agent is reached; None runs every activation in NyPi's own loop (a scripted
    /// test model with no connection of its own).
    pub acp: Option<AcpSource>,
    /// Lucia's own stores, in full: vault, goals, memory, assets, schedules.
    pub store_tools: Vec<Arc<dyn Tool>>,
    pub pool: TaskPool,
    /// Hands a stimulus to the chat module.
    pub stimulate: Arc<dyn Fn(Stimulus) + Send + Sync>,
    pub reviewed: ReviewEnded,
    /// Says that an activation finished, with its decision (or why it never ran, or which other
    /// one it joined: `seq` 0).
    pub finished: Arc<dyn Fn(Decision) + Send + Sync>,
    /// The hub's local working directory, also available when the focus is remote.
    pub cwd: std::path::PathBuf,
    pub paths: Paths,
    pub agent_name: String,
    /// How the prompts name the user: "Ana's", or "the user's" without a name.
    pub user_ref: String,
    pub place: Arc<crate::place::Place>,
    pub vault: Option<Arc<nypi_vault::store::VaultStore>>,
    pub scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
    /// The user's portrait, for the system prompt; None when it is off.
    pub portrait: Option<crate::portrait::Portrait>,
    pub max_rounds: u32,
    pub max_queued: usize,
    /// Nudge an user's or event's activation that disposed of nothing (decision D87).
    pub enforce_disposition: bool,
    /// How long a `batch_unless_failed` settlement waits for its siblings.
    pub batch_hold: std::time::Duration,
    /// Where it says what it is doing while an activation is in flight (decision D88).
    pub board: Option<Arc<crate::board_link::BoardLink>>,
    /// The episodic memory a briefing pack draws facts from.
    pub valve: Option<crate::valve::MemoryValve>,
    /// The settings as they are now (the Global Duty Review's switch, the vault's archive age),
    /// read again whenever they are used, never only at the start (decisions D142, D145).
    pub live_settings: Arc<crate::live_settings::LiveSettings>,
    /// How a reply that failed with a transient error is retried (`settings.retry`); a review
    /// that failed for good is held as long as a first retry waits before it runs again.
    pub retry: nypi_ai::retry::RetryPolicy,
    /// Where its retries are recorded, beside chat's and the worker's.
    pub inspector: Arc<crate::inspector::Inspector>,
    /// What the read model keeps between reads (decision D121): the sessions its reviews read.
    pub reads: Arc<crate::read_model::ReadCache>,
    /// The hub's flag for a move to another machine (decision D95): once one began, no Global
    /// Duty Review starts.
    pub handing_over: crate::runtime::HandingOver,
}

/// Start the Principal in a task of its own. With `recover` (the hub's own process alone), what
/// an earlier run accepted is restored first; when that cannot be read the Principal does not
/// start and the error is given back, so the hub fails to start rather than running on with a
/// Principal that would never answer (its runner never spawned, every handoff refused).
pub fn start(parts: PrincipalParts, recover: bool) -> std::io::Result<PrincipalHandle> {
    let (inbox, waking) = mpsc::unbounded_channel();
    let status: Arc<Mutex<PrincipalStatus>> = Arc::default();
    let journal = DecisionJournal::new(&parts.paths);
    let standing: Arc<Mutex<fallback::Standing>> = Arc::default();
    // The review's clocks run from here: a process that just started never reviews at once.
    let review = Arc::new(ReviewWatch {
        clocks: Mutex::new(crate::global_review::Clocks::new(tokio::time::Instant::now())),
        changed: tokio::sync::Notify::new(),
    });
    let logs = Logs { paths: parts.paths.clone(), scrubber: parts.scrubber.clone() };
    let handle = PrincipalHandle {
        logs: logs.clone(),
        inbox,
        status: status.clone(),
        journal: journal.clone(),
        paths: parts.paths.clone(),
        standing: standing.clone(),
        review: review.clone(),
        direct: direct::DirectQueue::new(&parts.paths, parts.scrubber.clone()),
    };
    let current: CurrentSlot = Arc::default();
    // The stores' tools, with what each change was for: a schedule is set for a goal and by an
    // activation, a goal the Principal changes is one it touched (decision D85), and any change
    // to a store disposes of what woke it (decision D87).
    let mut tools: Vec<Arc<dyn Tool>> = parts
        .store_tools
        .iter()
        .map(|tool| {
            Arc::new(Attributing {
                inner: tool.clone(),
                current: current.clone(),
                schedules: ScheduleStore::new(parts.paths.schedules()),
            }) as Arc<dyn Tool>
        })
        .collect();
    tools.extend(task_tools(&parts.pool, parts.max_rounds, &current, &parts.paths));
    tools.push(Arc::new(StimulateChat { stimulate: parts.stimulate.clone(), current: current.clone() }));
    tools.push(Arc::new(AskChairman { stimulate: parts.stimulate.clone(), current: current.clone() }));
    tools.push(Arc::new(ConcludeActivation { current: current.clone() }));
    tools.push(Arc::new(InspectTaskEvidence {
        paths: parts.paths.clone(),
        scrubber: parts.scrubber.clone(),
        reads: parts.reads.clone(),
    }));
    let mut config = AgentConfig { tools, ..parts.config.clone() };
    config.gates.push(Arc::new(recovery::BeforeDispatch { current: current.clone(), logs: logs.clone() }));
    let agent = Agent::new(config, Vec::new());
    let settings_changed = crate::shared::settings_changed(&parts.paths.home);
    let mut executive = Runner {
        direct: handle.direct.clone(),
        warm: fallback::warm(parts.acp.as_ref(), &parts.scrubber),
        standing,
        unmet_said: Default::default(),
        review_on: parts.live_settings.settings().global_review.enabled,
        review,
        parts,
        agent: Some(agent),
        logs,
        journal,
        status,
        current,
        queued: Vec::new(),
        suspended: Vec::new(),
        held: Vec::new(),
        settings_changed,
    };
    // Recover before exposing the handle, so a live submission cannot race the startup scan.
    if recover && let Err(error) = executive.recover() {
        executive.storage_error(&error);
        return Err(std::io::Error::new(error.kind(), format!("could not recover the Principal's work: {error}")));
    }
    tokio::spawn(executive.run(waking));
    Ok(handle)
}

/// What the Principal is shown of a settled task (decision D78, moved here by D84): the brief
/// as it reads now, the worker's `report.md` (its final reply without one), and the evidence
/// manifest the harness drew from the task's session (decision D87).
fn review_note(
    prompts: &crate::prompt_book::PromptBook,
    settled: &Settled,
    max_rounds: u32,
    dossier: Option<&crate::evidence::Dossier>,
) -> String {
    let ledger_task = settled.ledger_id().to_string();
    let Settled { task, round, workspace, brief, status, answer, evidence, .. } = settled;
    let set_since = dossier.and_then(|dossier| dossier.brief.as_deref()).and_then(crate::task_pool::done_when_in);
    let done_when = match (&set_since, brief.done_when.trim()) {
        (Some(set), _) => set.as_str(),
        (None, "") => "(none stated: judge it by the instruction)",
        (None, given) => given,
    };
    let bounds =
        brief.bounds.as_deref().map(str::trim).filter(|b| !b.is_empty()).unwrap_or("(only the fixed boundaries)");
    let goal_line = brief.goal.as_deref().map(|goal| format!("\nServes goal: {goal}")).unwrap_or_default();
    let workspace_line = workspace.as_deref().map(|w| format!("\nWorkspace: {w}/ in the vault")).unwrap_or_default();
    let cut = |text: &str, chars: usize| {
        let text = text.trim();
        if text.chars().count() > chars {
            format!("{}… [cut]", text.chars().take(chars).collect::<String>())
        } else {
            text.to_string()
        }
    };
    let report = match dossier.and_then(|dossier| dossier.report.as_deref()) {
        Some(report) => format!(
            "The worker's report:\n{}\n\nIts final reply:\n{}",
            cut(report, crate::evidence::REPORT_CHARS),
            cut(answer, 1500)
        ),
        None => format!("The worker's reply:\n{}", cut(answer, REPORT_CHARS)),
    };
    let manifest = dossier.map(|dossier| format!("\n\n{}", dossier.manifest)).unwrap_or_default();
    let rounds_left = max_rounds.saturating_sub(*round);
    let verdict = if rounds_left == 0 {
        prompts.get("principal-review-final")
    } else {
        let left_str = rounds_left.to_string();
        prompts.render(
            "principal-review-verdict",
            &[("task", task.as_str()), ("ledger_task", ledger_task.as_str()), ("rounds_left", &left_str)],
        )
    };
    let name = brief.name();
    let round_str = round.to_string();
    prompts.render(
        "principal-review-task",
        &[
            ("task", task.as_str()),
            ("name", &name),
            ("round", &round_str),
            ("status", status.as_str()),
            ("instruction", brief.what()),
            ("done_when", done_when),
            ("bounds", bounds),
            ("goal_line", &goal_line),
            ("workspace_line", &workspace_line),
            ("evidence", evidence.as_str()),
            ("report", &report),
            ("manifest", &manifest),
            ("verdict", &verdict),
        ],
    )
}
