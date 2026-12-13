//! The Principal's tools beside the stores': `stimulate_chat` and `ask_chairman` (decision D220),
//! the task pool's controls,
//! `conclude_activation`, `inspect_task_evidence`, and the store wrapper that records what each
//! change was for. (Chat's `tasks_inspect` became `inspect_task` in crate::observe, D114.)

use std::sync::Arc;

use async_trait::async_trait;
use nypi_agent::{Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use serde_json::{Value, json};

use crate::config::Paths;
use crate::place::Focus;
use crate::pulse::{Delivery, PulseSource};
use crate::schedule::ScheduleStore;
use crate::task_pool::{TaskBrief, TaskPool};

use super::*;

/// `stimulate_chat`: the Principal's one-way word to the user, through the chat module's voice
/// (decision D220). It tells and never asks: it has no question and no choices, so a report of
/// work never waits on the user as a decision.
pub(super) struct StimulateChat {
    pub(super) stimulate: Arc<dyn Fn(Stimulus) + Send + Sync>,
    pub(super) current: CurrentSlot,
}

/// The kinds of what `stimulate_chat` tells (decision D220): a question is `ask_chairman`'s.
const TOLD_KINDS: [&str; 3] = ["result", "update", "alert"];

#[async_trait]
impl Tool for StimulateChat {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "stimulate_chat".into(),
            description: "Have the chat module tell the user something, one way. You never speak to the user \
                          yourself: chat does, in Lucia's one voice, keeping every fact you put in must_convey \
                          (results, numbers, [tN] citations, links). Use it for an answer, a result, finished work \
                          (local commits and merges included) with its proof and the next move you are taking, or a \
                          risk they must know now. It cannot ask anything and nothing waits on a reply: what you \
                          could decide yourself you decide and report here. Only a decision that is the Chairman's \
                          (money, credentials or legal signing, an outside action in the user's name that cannot be \
                          undone, the direction of their product, career, or life) goes through ask_chairman."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["kind", "headline", "must_convey"],
                "properties": {
                    "kind": { "type": "string", "enum": TOLD_KINDS },
                    "headline": { "type": "string", "description": "What it is about, in a line" },
                    "must_convey": { "type": "array", "items": { "type": "string" }, "description": "Every fact the user must hear" },
                    "vault_ref": { "type": "string", "description": "A vault note with the details" },
                    "artifacts": artifacts_schema(),
                    "done": { "type": "boolean", "description": DONE_DESCRIPTION }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        // The schema has no question: one given anyway is refused, never dropped, so the model
        // does not believe it asked (decision D220).
        if ["ask_user", "choices"].iter().any(|key| !args[*key].is_null()) {
            return Ok(ToolOutput::error(
                "stimulate_chat only tells: it has no `ask_user` or `choices`. Decide what is yours and report it \
                 here; a decision that is the Chairman's (money, credentials or legal signing, an outside action \
                 in the user's name that cannot be undone, the direction of their product, career, or life) goes \
                 through ask_chairman.",
            ));
        }
        let kind = match args["kind"].as_str().map(str::trim) {
            None | Some("") => "update",
            Some(kind) if let Some(known) = TOLD_KINDS.into_iter().find(|known| *known == kind) => known,
            Some(other) => {
                return Ok(ToolOutput::error(format!(
                    "kind is result, update, or alert, not {other}; a question for the Chairman goes through \
                     ask_chairman"
                )));
            }
        };
        let told = Told { kind, ask_user: None, choices: Vec::new(), category: None };
        Ok(tell(&self.stimulate, &self.current, &args, told))
    }
}

/// `ask_chairman`: the one way a decision reaches the user (decision D220), for the four matters
/// that are the Chairman's alone. Its message waits on the user's answer, so it asks for the
/// matter by name and for the question itself.
pub(super) struct AskChairman {
    pub(super) stimulate: Arc<dyn Fn(Stimulus) + Send + Sync>,
    pub(super) current: CurrentSlot,
}

#[async_trait]
impl Tool for AskChairman {
    fn definition(&self) -> ToolDefinition {
        let categories: Vec<&str> = ChairmanMatter::ALL.iter().map(|matter| matter.tag()).collect();
        ToolDefinition {
            name: "ask_chairman".into(),
            description: "Put a decision that only the Chairman can make to the user, through chat, and hold it \
                          waiting for their answer. Only four matters qualify, named as `category`: money \
                          (spending, a paid purchase, a commercial commitment); credentials_or_legal (credentials or \
                          two-factor codes, proving identity, signing anything legal); irreversible_outward (an \
                          outside action in the user's name that cannot be undone, such as a push, an email or \
                          message to others, a public post or release, or permanently deleting irreplaceable data); \
                          life_or_product_direction (a major choice of the user's product, career, business, or life \
                          direction where their own judgment is the point). Everything that can be undone locally \
                          and leaves those goals as they are is yours to decide, never a question: reusing or \
                          rewriting a patch, draft, or branch; pausing, restarting, or reordering a campaign; \
                          worktrees, branches, and local merges; one engineering approach over another; which \
                          work comes next. Finish everything up to the decision first, then ask once, with the \
                          context and your recommendation."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["category", "headline", "must_convey", "ask_user"],
                "properties": {
                    "category": { "type": "string", "enum": categories, "description": "Which of the Chairman's four matters this decision is" },
                    "headline": { "type": "string", "description": "What the decision is about, in a line" },
                    "must_convey": { "type": "array", "items": { "type": "string" }, "description": "The context the user needs to decide: what was done up to this point, what each answer leads to, and your recommendation" },
                    "ask_user": { "type": "string", "description": "The question, as the Chairman is to answer it" },
                    "choices": {
                        "type": "array",
                        "minItems": MIN_CHOICES,
                        "maxItems": MAX_CHOICES,
                        "description": "Two to four answers the user may pick from, when the decision has a few clear ones; leave it out for an open question. Each reply is sent as the user's own message when picked, so make it whole in itself",
                        "items": {
                            "type": "object",
                            "required": ["label", "reply"],
                            "properties": {
                                "label": { "type": "string", "description": "A few words on its button: \"Buy the annual plan\", \"Plan B\", \"Not now\"" },
                                "reply": { "type": "string", "description": "The user's message when picked, naming what it decides: \"Buy the annual plan for $96.\"" },
                                "description": { "type": "string", "description": "Its trade-off or effect, in one line" },
                                "recommended": { "type": "boolean", "description": "True for the one you recommend" }
                            }
                        }
                    },
                    "vault_ref": { "type": "string", "description": "A vault note with the details" },
                    "artifacts": artifacts_schema(),
                    "done": { "type": "boolean", "description": DONE_DESCRIPTION }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let named = args["category"].as_str().unwrap_or_default();
        let Some(category) = ChairmanMatter::of_tag(named) else {
            return Ok(ToolOutput::error(
                "`category` is money, credentials_or_legal, irreversible_outward, or life_or_product_direction. A \
                 choice that fits none of them is yours to decide: decide it, and report it with stimulate_chat.",
            ));
        };
        let Some(ask_user) = text_of(&args, "ask_user") else {
            return Ok(ToolOutput::error("`ask_user` is the question the Chairman is to answer"));
        };
        let choices = match DecisionChoice::from_args(&args["choices"]) {
            Ok(choices) => choices,
            Err(error) => return Ok(ToolOutput::error(error)),
        };
        let told = Told { kind: "question", ask_user: Some(ask_user), choices, category: Some(category) };
        Ok(tell(&self.stimulate, &self.current, &args, told))
    }
}

/// What one of the two tools that reach the user adds to what they share.
struct Told {
    kind: &'static str,
    ask_user: Option<String>,
    choices: Vec<DecisionChoice>,
    category: Option<ChairmanMatter>,
}

/// A call's trimmed text argument, when it says something.
fn text_of(args: &Value, key: &str) -> Option<String> {
    args[key].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
}

/// The notes, files, and links a call attaches beneath chat's message (decision D114).
fn artifacts_schema() -> Value {
    json!({
        "type": "array",
        "description": "Notes, files, or links worth opening beneath chat's message. The reports and evidence of this activation's tasks are attached without asking",
        "items": {
            "type": "object",
            "required": ["kind", "target"],
            "properties": {
                "kind": { "type": "string", "enum": ["vault", "file", "url"] },
                "label": { "type": "string", "description": "A few words naming it" },
                "target": { "type": "string", "description": "The vault path, the file's path, or the https:// address" }
            }
        }
    })
}

/// Hand chat what a `stimulate_chat` or `ask_chairman` call gave (decision D220): one stimulus,
/// one way to the user. The activation is disposed of, and what was told is the result's
/// `details`, which its story keeps (`told`).
fn tell(
    stimulate: &Arc<dyn Fn(Stimulus) + Send + Sync>,
    current: &CurrentSlot,
    args: &Value,
    told: Told,
) -> ToolOutput {
    let must_convey: Vec<String> = args["must_convey"]
        .as_array()
        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let Some(headline) = text_of(args, "headline") else { return ToolOutput::error("`headline` is required") };
    let current = current.lock().unwrap().clone().unwrap_or_default();
    let artifacts: Vec<ArtifactRef> = args["artifacts"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let field = |key: &str| item[key].as_str().map(str::trim).unwrap_or_default().to_string();
                    let (kind, target) = (field("kind"), field("target"));
                    let known = ["vault", "file", "url"].contains(&kind.as_str());
                    (known && !target.is_empty()).then(|| {
                        let label = Some(field("label")).filter(|label| !label.is_empty());
                        ArtifactRef { label: label.unwrap_or_else(|| target.clone()), kind, target }
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let (task_ids, task_rounds) = {
        let work = current.work.lock().unwrap();
        (work.ledger_tasks.clone(), work.task_rounds.clone())
    };
    let stimulus = Stimulus {
        activation: current.id.clone(),
        kind: told.kind.into(),
        headline,
        must_convey,
        ask_user: told.ask_user,
        vault_ref: text_of(args, "vault_ref"),
        // The tasks it reviewed or started, by their ledger ids (decision D114).
        task_ids,
        task_rounds,
        artifacts,
        trace_id: Some(current.trace_id.clone()).filter(|trace| !trace.is_empty()),
        direct: None,
        choices: told.choices,
        category: told.category,
    };
    {
        let mut work = current.work.lock().unwrap();
        work.stimulated = true;
        work.asked_chairman |= stimulus.category.is_some();
        work.headlines.push(stimulus.headline.clone());
    }
    stimulate(stimulus.clone());
    let said = match stimulus.category {
        Some(_) => {
            "Chat puts the question to the user as soon as it is free; their answer comes to you as their message."
        }
        None => "Chat tells the user, in its own words, as soon as it is free.",
    };
    let mut output = ToolOutput::text(said).with_details(serde_json::to_value(&stimulus).unwrap_or(Value::Null));
    output.terminate = done(args);
    output
}

/// What a `stimulate_chat` or `ask_chairman` call had chat tell, from its result's `details`
/// (`tell` writes them): what the activation's story keeps as `StimulatedChat`.
pub(super) fn told(tool: &str, output: &ToolOutput) -> Option<Stimulus> {
    if output.is_error || !matches!(tool, "stimulate_chat" | "ask_chairman") {
        return None;
    }
    serde_json::from_value(output.details.clone()?).ok()
}

/// The task a `start_task` call began, as its result's `details` name it (decision D150): what
/// the activation's story keeps of the call (`ActivationEvent::ToolResult::task`), so nobody
/// reads the id out of the reply's words.
pub(super) fn started_task(output: &ToolOutput) -> Option<&str> {
    output.details.as_ref()?.get("task")?.as_str()
}

/// What `done` on `start_task`, `stimulate_chat`, and `ask_chairman` means (decision D113).
const DONE_DESCRIPTION: &str = "True when this call is the last thing this activation needs: the activation ends as \
                                soon as it succeeds, with no further reply from you. Default false.";

/// Whether a call asked to end the activation once it succeeds.
fn done(args: &Value) -> bool {
    args["done"].as_bool().unwrap_or(false)
}

/// The review a task gets when `start_task` names none (decision D113): a quick lookup (no
/// workspace asked for, no proof of done, no goal) goes straight to the user; anything else is
/// reviewed as soon as it settles.
pub(super) fn default_review(args: &Value, done_when: &str, goal: Option<&str>) -> crate::task_pool::ReviewPolicy {
    if args["workspace"].as_bool() == Some(false) && done_when.trim().is_empty() && goal.is_none() {
        crate::task_pool::ReviewPolicy::Direct
    } else {
        crate::task_pool::ReviewPolicy::Immediate
    }
}

pub(super) fn task_tools(pool: &TaskPool, max_rounds: u32, current: &CurrentSlot, paths: &Paths) -> Vec<Arc<dyn Tool>> {
    [TaskAction::Start, TaskAction::Steer, TaskAction::Cancel, TaskAction::Status, TaskAction::Continue]
        .into_iter()
        .map(|action| {
            Arc::new(TaskTool {
                action,
                pool: pool.clone(),
                max_rounds,
                current: current.clone(),
                goals: paths.goals(),
            }) as Arc<dyn Tool>
        })
        .collect()
}

#[derive(Clone, Copy)]
pub(super) enum TaskAction {
    Start,
    Steer,
    Cancel,
    Status,
    Continue,
}

/// The task pool's controls, the Principal's (they were chat's before D84).
pub(super) struct TaskTool {
    pub(super) action: TaskAction,
    pub(super) pool: TaskPool,
    pub(super) max_rounds: u32,
    pub(super) current: CurrentSlot,
    /// The goals file, to check the goal a task is started for.
    pub(super) goals: std::path::PathBuf,
}

#[async_trait]
impl Tool for TaskTool {
    fn definition(&self) -> ToolDefinition {
        let task_id =
            json!({ "type": "string", "description": "The task (t-...); may be left out when only one is working" });
        let (name, description, mut parameters) = match self.action {
            TaskAction::Start => (
                "start_task",
                "Hand a task to a worker, which has a strong model and every tool (files, the shell, the network, \
                 devices). Give it in one sentence as `topic`: with `topic` alone, the user's conversation handed \
                 to you is attached verbatim, with where they are. A self-contained `instruction` goes without the \
                 conversation unless `include_conversation` is true. Match the brief to the work. The fast lane, for \
                 what the user asks now that one worker run can carry out, check, and answer (a lookup, a \
                 diagnosis, an explanation, a small self-contained change): `workspace: false`, `review_policy: \
                 direct`, and `done: true`, with the check it must pass in `done_when` when it changes something. \
                 Multi-step, cross-cutting, risky, or unasked background work needs `workspace: true`, \
                 `done_when`, `bounds`, and a review. Brief it to land what its checks pass: in a git repository \
                 a local commit and merge (on a branch of its own in a separate worktree while the user's \
                 checkout is dirty, left parked there until it is clean; never a push), and elsewhere the file \
                 updated in place, with a draft beside it only for a risky or subjective rewrite. Give `folder` \
                 and `device` only when needed. \
                 The files the user attached to their message go with the task unless `attachments` names \
                 others. Several tasks may work at once. Returns the task's id.",
                json!({
                    "type": "object",
                    "properties": {
                        "topic": { "type": "string", "description": "The task in one sentence" },
                        "title": { "type": "string", "description": "The task's name in every list: two to six plain words, like a short heading (\"Compare RAG frameworks\", \"Fix the importer\"). Not a sentence" },
                        "instruction": { "type": "string", "description": "The task in a few self-contained sentences; optional. With it, the conversation goes along only with include_conversation" },
                        "done_when": { "type": "string", "description": "The proof needed before it counts as done; optional" },
                        "workspace": {
                            "type": "boolean",
                            "description": "Create a 10-workspaces/ folder in the vault for working notes on multi-step research or engineering work. Set false for the fast lane (lookups, diagnoses, small self-checking changes). Left out, a task with done_when gets one."
                        },
                        "include_conversation": {
                            "type": "boolean",
                            "description": "Attach recent verbatim chat turns when the worker needs the user's exact phrasing. Defaults to true when only `topic` is given, false when `instruction` is provided."
                        },
                        "bounds": { "type": "string", "description": "Where to stop, beyond the usual boundaries" },
                        "attachments": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "The files the worker is given, by their vault paths (attachments/<name>). Leave it out to give it what the user attached to their message; an empty list gives none"
                        },
                        "folder": { "type": "string", "description": "Folder to work in, when not where the user is" },
                        "device": { "type": "string", "description": "Device that folder is on, when not this computer" },
                        "goal": { "type": "string", "description": "The goal (g-...) this task advances: its project plan is shown to the worker" },
                        "runner": {
                            "type": "string",
                            "description": "Use auto to try the user's worker executors in order on the task's device. A named runner starts at its position in the configured order. Native must be enabled to use NyPi's own worker for vault writes, goals, schedules, or assets. A coding agent reaches the user's other devices, reads the vault, and makes cred:// requests through NyPi's fabric tools, each call judged by NyPi"
                        },
                        "thinking": {
                            "type": "string",
                            "enum": ["off", "minimal", "low", "medium", "high", "xhigh"],
                            "description": "How hard NyPi's own worker thinks on this task; the settings' level when left out. Use low or minimal for a quick lookup, high for hard analysis. A fast-lane task (workspace false, review_policy direct) without done_when is a lookup and thinks at most low unless you say otherwise; one with done_when (a diagnosis or a change that checks itself) thinks at the settings' level"
                        },
                        "done": { "type": "boolean", "description": DONE_DESCRIPTION },
                        "review_policy": {
                            "type": "string",
                            "enum": ["immediate", "batch_unless_failed", "direct"],
                            "description": "immediate: review it as soon as it settles (the default, except for a task with workspace false, no done_when, and no goal, which defaults to direct). batch_unless_failed: when it settles Done while tasks for the same goal (or started by this activation) still work, review it with them (a Blocked or Failed one is reviewed at once). direct: the fast lane, for a lookup, a diagnosis, or a small change one worker run carries out and checks itself; when it settles Done, its answer goes straight to chat to tell the user, and you are not woken (a Blocked or Failed one is reviewed at once)"
                        }
                    }
                }),
            ),
            TaskAction::Steer => (
                "steer_task",
                "Add an instruction to a working task. when=now: after the worker's current step. when=after: once the \
                 task would otherwise finish. With interrupt_current_tool, the command it is running now is stopped \
                 and it takes the instruction at once.",
                json!({
                    "type": "object",
                    "properties": {
                        "task_id": task_id,
                        "message": { "type": "string" },
                        "when": { "type": "string", "enum": ["now", "after"] },
                        "interrupt_current_tool": {
                            "type": "boolean",
                            "description": "With when=now: stop the tool call the worker is running (a stalled command, or one headed the wrong way) instead of waiting for it to end; the task goes on. Default false."
                        }
                    }
                }),
            ),
            TaskAction::Cancel => (
                "cancel_task",
                "Stop a working task.",
                json!({ "type": "object", "properties": { "task_id": task_id } }),
            ),
            TaskAction::Status => (
                "task_status",
                "What a task is doing (how long it has run, its recent tool calls), or every task without task_id.",
                json!({ "type": "object", "properties": { "task_id": task_id } }),
            ),
            TaskAction::Continue => (
                "continue_task",
                "Send a settled task back to its worker because its report falls short of what counts as done. The \
                 worker keeps what it learned. Say in critique what is missing and a path to try.",
                json!({
                    "type": "object",
                    "required": ["task_id", "critique"],
                    "properties": { "task_id": { "type": "string" }, "critique": { "type": "string" } }
                }),
            ),
        };
        // A native specialist may carry a task out (principle B2, decision D129): offered while
        // the user has one, so the definition stays the same for everyone else.
        if matches!(self.action, TaskAction::Start) {
            let own = self.pool.own();
            let (roster, _) = crate::specialist::load_all(&own.paths(), &own.cwd());
            if !roster.is_empty() {
                let names: Vec<&str> = roster.iter().map(|s| s.name.as_str()).collect();
                let who: Vec<String> =
                    roster.iter().map(|s| format!("{}: {}", s.name, s.profile.description)).collect();
                parameters["properties"]["specialist"] = json!({
                    "type": "string",
                    "enum": names,
                    "description": format!(
                        "The specialist who carries it out, with its own model, tools, instructions, and experience, \
                         when the work is in its domain; NyPi's own worker without one. Specialists: {}",
                        who.join("; ")
                    ),
                });
            }
        }
        ToolDefinition { name: name.into(), description: description.into(), parameters }
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let current = self.current.lock().unwrap().clone().unwrap_or_default();
        let source = PulseSource::module(PRINCIPAL_MODULE);
        // A full pool never wedges the Principal's one loop: a start or a send-back waits for a
        // slot only so long, and not at all once the call is cancelled (a P0 request suspends
        // the activation through this token).
        let admission = crate::task_pool::Admission::principal(ctx.cancel.clone());
        let text = |key: &str| args[key].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
        let task_id = text("task_id");
        let touched = |task: &str| {
            let mut work = current.work.lock().unwrap();
            work.tasks_acted = true;
            if !work.tasks.iter().any(|known| known == task) {
                work.tasks.push(task.to_string());
            }
        };
        Ok(match self.action {
            TaskAction::Start => match (text("topic"), text("instruction")) {
                (None, None) => ToolOutput::error("give the task in one sentence as `topic`"),
                (topic, instruction) => {
                    let goal = text("goal");
                    if let Some(goal) = &goal
                        && crate::goals::GoalsFile::new(self.goals.clone()).find(goal).is_none()
                    {
                        return Ok(ToolOutput::error(format!(
                            "No goal {goal}: the goals and their ids are in goals (action list)."
                        )));
                    }
                    if let Some(goal) = &goal {
                        let mut work = current.work.lock().unwrap();
                        if !work.goals.contains(goal) {
                            work.goals.push(goal.clone());
                        }
                    }
                    let done_when = text("done_when").unwrap_or_default();
                    let review_policy = match args["review_policy"].as_str() {
                        None => default_review(&args, &done_when, goal.as_deref()),
                        Some("immediate") => crate::task_pool::ReviewPolicy::Immediate,
                        Some("batch_unless_failed") => crate::task_pool::ReviewPolicy::BatchUnlessFailed,
                        Some("direct") => crate::task_pool::ReviewPolicy::Direct,
                        Some(other) => {
                            return Ok(ToolOutput::error(format!(
                                "review_policy is immediate, batch_unless_failed, or direct, not {other}"
                            )));
                        }
                    };
                    let thinking = match args["thinking"].as_str() {
                        None => None,
                        Some(level) => match nypi_ai::ThinkingLevel::parse(level) {
                            Some(level) if level <= nypi_ai::ThinkingLevel::Xhigh => Some(level),
                            _ => {
                                return Ok(ToolOutput::error(format!(
                                    "thinking is off, minimal, low, medium, high, or xhigh, not {level}"
                                )));
                            }
                        },
                    };
                    // A self-contained instruction goes lean (decision D105); a topic alone leans
                    // on the user's own words (decision D82).
                    let with_conversation = args["include_conversation"].as_bool().unwrap_or(instruction.is_none());
                    // What the user attached goes along unless the Principal names others
                    // (decision D141), each checked against the vault's attachments.
                    let attachments = match args.get("attachments") {
                        None | Some(Value::Null) => current.attachments.clone(),
                        Some(Value::Array(paths)) => {
                            let paths: Vec<String> =
                                paths.iter().filter_map(|path| path.as_str().map(str::to_string)).collect();
                            let vault_root = self.pool.own().paths().vault();
                            let checked = crate::attachments::vault_at(&vault_root)
                                .map_err(|error| error.to_string())
                                .and_then(|vault| crate::attachments::check_paths(&vault, &paths));
                            match checked {
                                Ok(checked) => checked,
                                Err(error) => {
                                    return Ok(ToolOutput::error(format!(
                                        "attachments: {error}. Name files under attachments/ by their vault paths, \
                                         or leave attachments out to give the user's own."
                                    )));
                                }
                            }
                        }
                        Some(_) => {
                            return Ok(ToolOutput::error("attachments is a list of vault paths (attachments/<name>)"));
                        }
                    };
                    let direct = review_policy == crate::task_pool::ReviewPolicy::Direct;
                    let brief = TaskBrief {
                        runner: crate::config::WorkerRunner::parse(&text("runner").unwrap_or_default()),
                        review_policy,
                        goal,
                        spawned_by_activation: Some(current.id.clone()).filter(|id| !id.is_empty()),
                        trace_id: Some(current.trace_id.clone()).filter(|trace| !trace.is_empty()),
                        title: text("title").unwrap_or_default(),
                        conversation: current.conversation.clone().filter(|_| with_conversation),
                        workspace: args["workspace"].as_bool(),
                        topic: topic.unwrap_or_default(),
                        instruction: instruction.unwrap_or_default(),
                        done_when,
                        thinking,
                        specialist: text("specialist"),
                        bounds: text("bounds"),
                        attachments,
                        place: match (text("device"), text("folder")) {
                            (device, Some(folder)) => Some(Focus { device, folder }),
                            (Some(device), None) => {
                                return Ok(ToolOutput::error(format!(
                                    "`device` needs `folder`: the folder on {device} the task works in"
                                )));
                            }
                            (None, None) => current.focus.clone(),
                        },
                    };
                    let name = brief.name();
                    match self.pool.start_within(brief, source, current.cause.clone(), &admission).await {
                        Ok(begun) => {
                            touched(&begun.task.0);
                            {
                                let mut work = current.work.lock().unwrap();
                                work.started.push(format!("{} ({name})", begun.task));
                                if !work.ledger_tasks.contains(&begun.task.0) {
                                    work.ledger_tasks.push(begun.task.0.clone());
                                    work.task_rounds.insert(begun.task.0.clone(), 0);
                                }
                            }
                            let workspace = begun
                                .workspace
                                .as_ref()
                                .map(|w| format!(" Its workspace is {w}/ in the vault."))
                                .unwrap_or_default();
                            let beside = match &begun.runner {
                                crate::config::WorkerRunner::Acp(agent) => {
                                    format!(" The coding agent {agent} carries it out.")
                                }
                                _ => String::new(),
                            };
                            let review = if direct {
                                "If it settles Done, chat tells the user its answer; you review it only if it is \
                                 Blocked or Failed."
                            } else {
                                "You review it when it settles."
                            };
                            let mut output = ToolOutput::text(format!(
                                "Started task {} (pulse {}).{workspace}{beside} {review}",
                                begun.task, begun.pulse
                            ))
                            .with_details(
                                json!({ "task": begun.task, "workspace": begun.workspace, "runner": begun.runner }),
                            );
                            output.terminate = done(&args);
                            output
                        }
                        Err(error) => ToolOutput::error(error),
                    }
                }
            },
            TaskAction::Steer => match text("message").or_else(|| text("instruction")) {
                None => ToolOutput::error("`message` must not be empty"),
                Some(message) => {
                    let interrupt = args["interrupt_current_tool"].as_bool().unwrap_or(false);
                    let cause = current.cause.clone();
                    if args["when"] == "after" {
                        if interrupt {
                            return Ok(ToolOutput::error(
                                "interrupt_current_tool goes with when=now: a follow-up waits for the task to end",
                            ));
                        }
                        match self.pool.instruct(task_id.as_deref(), &message, Delivery::FollowUp, source, cause) {
                            Ok(key) => {
                                touched(&key);
                                ToolOutput::text("Queued for when the task ends.")
                            }
                            Err(error) => ToolOutput::error(error),
                        }
                    } else {
                        match self.pool.steer(task_id.as_deref(), &message, interrupt, source, cause) {
                            Ok((key, interrupted)) => {
                                touched(&key);
                                ToolOutput::text(match (interrupt, interrupted) {
                                    (true, true) => {
                                        "Sent; the tool call it was running was stopped, and the worker \
                                                     takes the instruction now."
                                    }
                                    (true, false) => {
                                        "Sent; no tool call was running, so the worker sees it after its \
                                                      current step."
                                    }
                                    _ => "Sent; the worker sees it after its current step.",
                                })
                                .with_details(json!({ "task": key, "interrupted": interrupted }))
                            }
                            Err(error) => ToolOutput::error(error),
                        }
                    }
                }
            },
            TaskAction::Cancel => match self.pool.cancel(task_id.as_deref()) {
                Ok(key) => {
                    touched(&key);
                    ToolOutput::text("Cancelling the task.")
                }
                Err(error) => ToolOutput::error(error),
            },
            TaskAction::Status => ToolOutput::text(self.pool.describe(task_id.as_deref())),
            TaskAction::Continue => match (task_id, text("critique")) {
                (Some(task), Some(critique)) => {
                    match self
                        .pool
                        .continue_task_within(
                            &task,
                            &critique,
                            self.max_rounds,
                            source,
                            current.cause.clone(),
                            &admission,
                        )
                        .await
                    {
                        Ok((round, _)) => {
                            touched(&task);
                            let mut work = current.work.lock().unwrap();
                            work.task_rounds.entry(task.clone()).or_insert(round.saturating_sub(1));
                            if !work.ledger_tasks.contains(&task) {
                                work.ledger_tasks.push(task.clone());
                            }
                            drop(work);
                            ToolOutput::text(format!("Sent back (round {round}). You review it when it settles again."))
                        }
                        Err(error) => ToolOutput::error(error),
                    }
                }
                _ => ToolOutput::error("`task_id` and `critique` are required"),
            },
        })
    }
}

/// A store tool of the Principal's, with what each change was for (decision D85): a schedule
/// it adds records its `goal` and the activation that set it, and a goal it changes is one the
/// activation touched.
pub(super) struct Attributing {
    pub(super) inner: Arc<dyn Tool>,
    pub(super) current: CurrentSlot,
    pub(super) schedules: ScheduleStore,
}

#[async_trait]
impl Tool for Attributing {
    fn definition(&self) -> ToolDefinition {
        let mut definition = self.inner.definition();
        if definition.name == "schedule"
            && let Some(properties) = definition.parameters.pointer_mut("/properties").and_then(Value::as_object_mut)
        {
            properties.insert(
                "goal".into(),
                json!({ "type": "string", "description": "For add: the goal (g-...) this schedule serves" }),
            );
        }
        definition
    }

    fn execution_mode(&self) -> nypi_agent::ExecutionMode {
        self.inner.execution_mode()
    }

    fn prepare_arguments(&self, arguments: Value) -> Value {
        self.inner.prepare_arguments(arguments)
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let name = self.inner.definition().name;
        let output = self.inner.execute(args.clone(), ctx).await?;
        if output.is_error {
            return Ok(output);
        }
        let current = self.current.lock().unwrap().clone().unwrap_or_default();
        if !crate::introspect::reads_only(&name, &args) {
            current.work.lock().unwrap().stores_changed = true;
        }
        // What the call set or changed is in its result's `details`, by id (decision D150): the
        // tool that made the id says it there, and the reply's words are the model's to read.
        match name.as_str() {
            "schedule" => {
                if let Some(schedule) = crate::tools::schedule::ScheduleTool::added(&output) {
                    let goal = args["goal"].as_str().map(str::trim).filter(|goal| !goal.is_empty());
                    let activation = Some(current.id.clone()).filter(|id| !id.is_empty());
                    if let Err(error) = self.schedules.attribute(schedule, goal.map(str::to_string), activation) {
                        let text = nypi_ai::text_of(&output.content);
                        let said = format!("{text}\n(Its goal could not be recorded: {error:#})");
                        return Ok(ToolOutput { content: vec![nypi_ai::ContentBlock::text(said)], ..output });
                    }
                    if let Some(goal) = goal {
                        touch_goal(&current, goal);
                    }
                }
            }
            "goals" => {
                if let Some(goal) = crate::tools::GoalsTool::changed(&output) {
                    touch_goal(&current, goal);
                }
            }
            _ => {}
        }
        Ok(output)
    }
}

pub(super) fn touch_goal(current: &Current, goal: &str) {
    let mut work = current.work.lock().unwrap();
    if !work.goals.iter().any(|known| known == goal) {
        work.goals.push(goal.to_string());
    }
}

/// `conclude_activation`: the Principal says, with a reason, that what woke it needs nothing
/// more (decision D87), so no activation ends having silently done nothing.
pub(super) struct ConcludeActivation {
    pub(super) current: CurrentSlot,
}

pub(super) const DISPOSITIONS: [&str; 3] = ["already_handled", "waiting_on_running_task", "noted_only"];

#[async_trait]
impl Tool for ConcludeActivation {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "conclude_activation".into(),
            description: "Say that this activation needs nothing more, and why: already_handled (it was done \
                          before, or by another activation), waiting_on_running_task (a task under way will settle \
                          it; name the task), noted_only (nothing to do, and the user need not hear of it). Use it \
                          only when no task, store change, stimulate_chat, or ask_chairman is called for. It ends \
                          the activation at once: the reason is its summary."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["disposition", "reason"],
                "properties": {
                    "disposition": { "type": "string", "enum": DISPOSITIONS },
                    "reason": { "type": "string", "description": "Why, in a sentence" }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let disposition = args["disposition"].as_str().unwrap_or_default().trim();
        if !DISPOSITIONS.contains(&disposition) {
            return Ok(ToolOutput::error(format!("disposition is one of {}", DISPOSITIONS.join(", "))));
        }
        let Some(reason) = args["reason"].as_str().map(str::trim).filter(|r| !r.is_empty()) else {
            return Ok(ToolOutput::error("`reason` must say why"));
        };
        let current = self.current.lock().unwrap().clone().unwrap_or_default();
        current.work.lock().unwrap().concluded = Some((disposition.to_string(), reason.to_string()));
        // The reason is the activation's summary: no further reply is asked for (decision D113).
        let mut output = ToolOutput::text(format!("Concluded ({disposition}): {reason}"))
            .with_details(json!({ "disposition": disposition, "reason": reason }));
        output.terminate = true;
        Ok(output)
    }
}

/// `inspect_task_evidence`: any step of a task's session in full (decision D87), read in
/// process from the session file its ledger record names, scrubbed of secrets.
pub(super) struct InspectTaskEvidence {
    pub(super) paths: Paths,
    pub(super) scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
    pub(super) reads: Arc<crate::read_model::ReadCache>,
}

#[async_trait]
impl Tool for InspectTaskEvidence {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "inspect_task_evidence".into(),
            description: "Read what a task's tool calls returned, in full: the steps named in refs (t3, t8), or \
                          every step in a line each without refs. For a claim in a report or the manifest that \
                          looks thin: the raw output, the diff, the exit status. Up to 8,000 characters a call."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["task_id"],
                "properties": {
                    "task_id": { "type": "string", "description": "The task (t-...)" },
                    "refs": { "type": "array", "items": { "type": "string" }, "description": "References such as t3" }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let Some(task) = args["task_id"].as_str().map(str::trim).filter(|t| !t.is_empty()) else {
            return Ok(ToolOutput::error("`task_id` is required"));
        };
        let refs: Vec<String> = args["refs"]
            .as_array()
            .map(|refs| refs.iter().filter_map(|r| r.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let (paths, task_id, reads) = (self.paths.clone(), crate::ledger::TaskId(task.to_string()), self.reads.clone());
        let steps = tokio::task::spawn_blocking(move || crate::evidence::task_steps(&reads, &paths, &task_id)).await?;
        Ok(match steps {
            None => ToolOutput::error(format!(
                "No session of task {task} can be read (it is not in the ledger, or ran without one)."
            )),
            Some(steps) => ToolOutput::text(self.scrubber.scrub(&crate::evidence::inspect(&steps.steps, &refs))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_pool::ReviewPolicy;

    /// The choices a call gives are made tidy (decision D144): trimmed and cut, unlabelled and
    /// repeated ones dropped, the reply the label when none was given, one recommendation, four
    /// at most; one choice alone is no choice, and the model is told so.
    #[test]
    fn choices_are_tidied_capped_and_refused_when_fewer_than_two() {
        let given = json!([
            { "label": "  Merge the branch ", "reply": " Merge nypi/fix into main.\nThen delete it. ", "description": " Tests pass. ", "recommended": true },
            { "label": "", "reply": "nothing" },
            { "label": "merge the branch", "reply": "again" },
            { "label": "Not now", "recommended": true, "description": "   " },
            { "label": "Plan B" },
            { "label": "Plan C" },
            { "label": "Plan D" }
        ]);
        let choices = DecisionChoice::from_args(&given).unwrap();
        assert_eq!(choices.len(), MAX_CHOICES);
        assert_eq!(
            choices[0],
            DecisionChoice {
                label: "Merge the branch".into(),
                reply: "Merge nypi/fix into main.\nThen delete it.".into(),
                description: Some("Tests pass.".into()),
                recommended: true,
            }
        );
        assert_eq!(
            choices[1],
            DecisionChoice { label: "Not now".into(), reply: "Not now".into(), description: None, recommended: false },
            "one recommendation at most; the reply is the label when none was given"
        );
        let labels: Vec<&str> = choices.iter().map(|choice| choice.label.as_str()).collect();
        assert_eq!(labels, ["Merge the branch", "Not now", "Plan B", "Plan C"]);
        assert_eq!(DecisionChoice::from_args(&Value::Null).unwrap(), Vec::new());
        assert_eq!(DecisionChoice::from_args(&json!([])).unwrap(), Vec::new());
        let one = DecisionChoice::from_args(&json!([{ "label": "Yes" }, { "label": " " }])).unwrap_err();
        assert!(one.contains("2 to 4"), "{one}");
        assert!(DecisionChoice::from_args(&json!("Yes or no")).is_err());
    }

    fn ctx() -> ToolContext {
        let (sink, _) = tokio::sync::mpsc::unbounded_channel();
        ToolContext::new("c1".into(), "stimulate_chat".into(), tokio_util::sync::CancellationToken::new(), sink)
    }

    type Heard = Arc<Mutex<Vec<Stimulus>>>;

    fn hearing() -> (Heard, Arc<dyn Fn(Stimulus) + Send + Sync>) {
        let told: Heard = Arc::default();
        let to = told.clone();
        (told, Arc::new(move |stimulus| to.lock().unwrap().push(stimulus)))
    }

    /// Decision D220: `stimulate_chat` tells and never asks. Its schema has no question, no
    /// choices, and no `question` kind, and a call that gives one anyway is refused with nothing
    /// told, so a report never waits on the user as a decision and the model never believes it
    /// asked.
    #[tokio::test]
    async fn stimulate_chat_only_tells() {
        let (heard, stimulate) = hearing();
        let tool = StimulateChat { stimulate, current: Arc::default() };
        let definition = tool.definition();
        let properties = definition.parameters["properties"].as_object().unwrap();
        assert!(!properties.contains_key("ask_user") && !properties.contains_key("choices"), "{properties:?}");
        assert!(!properties.contains_key("category"));
        assert_eq!(properties["kind"]["enum"], json!(["result", "update", "alert"]));

        for refused in [
            json!({ "kind": "update", "headline": "The fix is ready", "must_convey": [], "ask_user": "Merge it?" }),
            json!({ "kind": "result", "headline": "The fix is ready", "must_convey": [],
                    "choices": [{ "label": "Merge", "reply": "Merge." }, { "label": "Drop", "reply": "Drop." }] }),
            json!({ "kind": "question", "headline": "The fix is ready", "must_convey": [] }),
        ] {
            let output = tool.execute(refused.clone(), ctx()).await.unwrap();
            assert!(output.is_error, "{refused}");
            assert!(nypi_ai::text_of(&output.content).contains("ask_chairman"), "{refused}");
        }
        assert!(heard.lock().unwrap().is_empty(), "nothing is told from a refused call");

        let args =
            json!({ "kind": "result", "headline": "The fix is merged", "must_convey": ["Tests pass."], "done": true });
        let output = tool.execute(args, ctx()).await.unwrap();
        assert!(!output.is_error && output.terminate);
        let stimulus = heard.lock().unwrap().pop().unwrap();
        assert_eq!((stimulus.kind.as_str(), stimulus.category), ("result", None));
        assert!(!stimulus.asks_user());
        assert_eq!(told("stimulate_chat", &output), Some(stimulus), "the story keeps what the result names");
    }

    /// Decision D220: `ask_chairman` takes a decision only with its Chairman's matter named, and
    /// the question itself; its choices are made tidy as before (decision D144), and the stimulus
    /// it gives chat waits on the user. An older stimulus reads without choices or a matter.
    #[tokio::test]
    async fn ask_chairman_names_its_matter_and_carries_its_question_and_choices() {
        let (heard, stimulate) = hearing();
        let tool = AskChairman { stimulate, current: Arc::default() };
        let definition = tool.definition();
        let required = definition.parameters["required"].as_array().unwrap();
        for key in ["category", "headline", "must_convey", "ask_user"] {
            assert!(required.contains(&json!(key)), "{key} is required");
        }
        let tags: Vec<&str> = ChairmanMatter::ALL.iter().map(|matter| matter.tag()).collect();
        assert_eq!(tags, ["money", "credentials_or_legal", "irreversible_outward", "life_or_product_direction"]);
        assert_eq!(definition.parameters["properties"]["category"]["enum"], json!(tags));
        for matter in ChairmanMatter::ALL {
            assert_eq!(ChairmanMatter::of_tag(matter.tag()), Some(matter));
            assert_eq!(serde_json::to_value(matter).unwrap(), json!(matter.tag()), "stored as named");
        }

        let base = json!({ "category": "money", "headline": "The annual plan is cheaper", "must_convey": ["$96 a year."], "ask_user": "Buy it?" });
        let with = |key: &str, value: Value| {
            let mut args = base.clone();
            args[key] = value;
            args
        };
        for refused in [
            with("category", Value::Null),
            with("category", json!("engineering")),
            with("ask_user", json!("  ")),
            with("choices", json!([{ "label": "Only" }])),
        ] {
            assert!(tool.execute(refused.clone(), ctx()).await.unwrap().is_error, "{refused}");
        }
        assert!(heard.lock().unwrap().is_empty(), "nothing is asked from a refused call");

        let choices = json!([{ "label": "Buy", "reply": "Buy the annual plan for $96.", "recommended": true }, { "label": "Not now", "reply": "Not now." }]);
        let output = tool.execute(with("choices", choices), ctx()).await.unwrap();
        assert!(!output.is_error && !output.terminate);
        let stimulus = heard.lock().unwrap().pop().unwrap();
        assert_eq!(told("ask_chairman", &output), Some(stimulus.clone()));
        assert_eq!((stimulus.kind.as_str(), stimulus.category), ("question", Some(ChairmanMatter::Money)));
        assert_eq!(stimulus.ask_user.as_deref(), Some("Buy it?"));
        assert!(stimulus.asks_user());
        let written = serde_json::to_value(&stimulus).unwrap();
        assert_eq!(written["category"], "money");
        assert_eq!(
            written["choices"][0],
            json!({ "label": "Buy", "reply": "Buy the annual plan for $96.", "recommended": true })
        );
        assert_eq!(written["choices"][1], json!({ "label": "Not now", "reply": "Not now." }));

        let old: Stimulus =
            serde_json::from_value(json!({ "activation": "a-1", "kind": "result", "headline": "Done" })).unwrap();
        assert!(old.choices.is_empty() && old.category.is_none());
        let written = serde_json::to_value(&old).unwrap();
        assert!(written.get("choices").is_none() && written.get("category").is_none(), "nothing empty is written");
    }

    /// A task named without a review policy is reviewed unless it is plainly a quick lookup
    /// (decision D113).
    #[test]
    fn a_quick_lookup_named_without_a_review_goes_straight_to_the_user() {
        let lean = json!({ "instruction": "Look up the time in Tokyo.", "workspace": false });
        assert_eq!(default_review(&lean, "", None), ReviewPolicy::Direct);
        assert_eq!(default_review(&lean, "it answers", None), ReviewPolicy::Immediate, "proof asked for");
        assert_eq!(default_review(&lean, "", Some("g-1")), ReviewPolicy::Immediate, "for a goal");
        let unsaid = json!({ "instruction": "Look up the time in Tokyo." });
        assert_eq!(default_review(&unsaid, "", None), ReviewPolicy::Immediate, "workspace left out");
        let heavy = json!({ "instruction": "Refactor the parser.", "workspace": true });
        assert_eq!(default_review(&heavy, "", None), ReviewPolicy::Immediate);
    }
}
