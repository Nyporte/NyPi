//! Every prompt a model reads, by name (decisions D106 and D108): its built-in text lives in
//! `crates/nypi-core/prompts/<name>.md` and the user's own version in `~/.nypi/prompt/<name>.md`
//! replaces it while it exists and passes validation. A prompt is read where it is used, at the
//! start of the turn, activation, task, or call that sends it, so a version saved on the board or
//! edited on disk applies from the next one, and one under way finishes as it began (decision
//! D104: a leading system prompt never changes mid-run). Nothing the agent can call writes the
//! folder: it is inside NyPi's home (`Protected`).

use std::path::{Path, PathBuf};

use crate::config::Paths;

/// One prompt the user may rewrite.
#[derive(Clone, Copy, Debug)]
pub struct PromptInfo {
    /// The file's name without `.md`, and the name the board uses.
    pub name: &'static str,
    /// What the user calls it.
    pub title: &'static str,
    /// Who reads it, and when, in the user's words.
    pub reads: &'static str,
    pub builtin: &'static str,
    /// The placeholders filled in where it is used. Every placeholder listed here is required
    /// when saving or hot-reloading a user override.
    pub placeholders: &'static [&'static str],
}

/// Strip trailing ASCII line endings (`\r`, `\n`) at compile time so `.md` files with a POSIX
/// final newline match trimmed prompt text byte-for-byte.
pub const fn trim_end_newlines(s: &'static str) -> &'static str {
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b'\n' || bytes[end - 1] == b'\r') {
        end -= 1;
    }
    s.split_at(end).0
}

impl PromptInfo {
    /// Built-in prompt text without trailing line endings.
    pub fn builtin_text(&self) -> &'static str {
        trim_end_newlines(self.builtin)
    }
}

const NAMES: &[&str] = &["{{agent_name}}", "{{user_ref}}"];

/// In the order the Settings page lists them.
pub const PROMPTS: &[PromptInfo] = &[
    // --- Three planes' core charters ---
    PromptInfo {
        name: "chat",
        title: "Conversation",
        reads: "Lucia, when she talks with you. Read at the start of every turn.",
        builtin: include_str!("../prompts/chat.md"),
        placeholders: NAMES,
    },
    PromptInfo {
        name: "chat-lookup",
        title: "Conversation: looking things up",
        reads: "Lucia's read-only lookup after a first reply that promised one (decision D114). Read at every lookup.",
        builtin: include_str!("../prompts/chat-lookup.md"),
        placeholders: NAMES,
    },
    PromptInfo {
        name: "chat-lookup-opening",
        title: "Conversation: lookup brief",
        reads: "The opening message of a lookup: the conversation, the current status, and what Lucia already said.",
        builtin: include_str!("../prompts/chat-lookup-opening.md"),
        placeholders: &["{{conversation}}", "{{status}}", "{{opening}}"],
    },
    PromptInfo {
        name: "principal",
        title: "Planning",
        reads: "Lucia's planning, which decides what to do, starts work, and reviews it. Read at the start of every \
                planning step.",
        builtin: include_str!("../prompts/principal.md"),
        placeholders: NAMES,
    },
    PromptInfo {
        name: "worker",
        title: "Worker",
        reads: "Every task worker Lucia runs: the first part of its instructions. Read at the start of every turn.",
        builtin: include_str!("../prompts/worker.md"),
        placeholders: NAMES,
    },
    // --- Worker rules, framing, and prompt sections ---
    PromptInfo {
        name: "worker-rules",
        title: "Worker: general rules",
        reads: "Baseline rules added to every worker's `<rules>` section (one rule per line).",
        builtin: include_str!("../prompts/worker-rules.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "worker-tool-rules",
        title: "Worker: tool rules",
        reads: "Per-tool rules added to a worker's `<rules>` section when that tool is enabled (grouped under `## <name>`).",
        builtin: include_str!("../prompts/worker-tool-rules.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "worker-brief-conversation",
        title: "Worker: attached conversation",
        reads: "Added to a worker's task brief when recent conversation exchanges are attached.",
        builtin: include_str!("../prompts/worker-brief-conversation.md"),
        placeholders: &["{{conversation}}"],
    },
    PromptInfo {
        name: "user-attachments",
        title: "Attachments: the user's files",
        reads: "Added to a message the user sent with images or files (decision D141), for chat, the Principal, and a task's worker.",
        builtin: include_str!("../prompts/user-attachments.md"),
        placeholders: &["{{list}}"],
    },
    PromptInfo {
        name: "worker-brief-workspace",
        title: "Worker: workspace brief note",
        reads: "Added to a worker's task brief when the task has a vault workspace.",
        builtin: include_str!("../prompts/worker-brief-workspace.md"),
        placeholders: &["{{workspace}}"],
    },
    PromptInfo {
        name: "worker-review-feedback",
        title: "Worker: review send-back",
        reads: "Sent to a worker when the Principal sends a settled task back via `continue_task`.",
        builtin: include_str!("../prompts/worker-review-feedback.md"),
        placeholders: &["{{round}}", "{{max_rounds}}", "{{critique}}", "{{brief_ref}}"],
    },
    PromptInfo {
        name: "worker-agy-envelope",
        title: "Worker on agy: the task",
        reads: "The first prompt of a task carried out by the Antigravity CLI (`agy`): the brief, how to work, and how to report.",
        builtin: include_str!("../prompts/worker-agy-envelope.md"),
        placeholders: &["{{brief}}", "{{workspace_note}}", "{{fabric_note}}", "{{goal_plan}}"],
    },
    PromptInfo {
        name: "worker-acp-fabric",
        title: "Worker on a coding agent: the device fabric",
        reads: "Part of a coding agent's first prompt when NyPi gives it the task's Fabric MCP tools: where it runs, the tools, and the user's devices.",
        builtin: include_str!("../prompts/worker-acp-fabric.md"),
        placeholders: &["{{device}}", "{{tools}}", "{{devices}}"],
    },
    PromptInfo {
        name: "guardian-system",
        title: "Approval reviewer: role",
        reads: "The approval reviewer, which answers plainly safe requests before you are asked.",
        builtin: include_str!("../prompts/guardian-system.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "guardian-policy",
        title: "Approval reviewer: what may run unasked",
        reads: "Follows the reviewer's role: which actions run without asking you, and which you decide.",
        builtin: include_str!("../prompts/guardian-policy.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "guardian-review",
        title: "Approval reviewer: one request",
        reads: "Sent to the reviewer with each request a worker or agy makes.",
        builtin: include_str!("../prompts/guardian-review.md"),
        placeholders: &[
            "{{origin}}",
            "{{tool}}",
            "{{kind}}",
            "{{cwd}}",
            "{{summary}}",
            "{{locations}}",
            "{{policy_reason}}",
            "{{arguments}}",
            "{{task_context}}",
            "{{recent_steps}}",
        ],
    },
    PromptInfo {
        name: "worker-workspace",
        title: "Worker: workspace section",
        reads: "The pinned `<task_workspace>` section shown to a worker on every turn.",
        builtin: include_str!("../prompts/worker-workspace.md"),
        placeholders: &["{{path}}", "{{brief}}", "{{findings}}", "{{note}}"],
    },
    PromptInfo {
        name: "worker-project-plan",
        title: "Worker: project plan section",
        reads: "The pinned `<project_plan>` section shown to a worker when a task serves a goal.",
        builtin: include_str!("../prompts/worker-project-plan.md"),
        placeholders: &["{{goal}}", "{{path}}", "{{text}}", "{{note}}"],
    },
    PromptInfo {
        name: "portrait-intro",
        title: "Portrait: section intro",
        reads: "Introduces `<portrait>` in Chat, Principal, and Worker system prompts.",
        builtin: include_str!("../prompts/portrait-intro.md"),
        placeholders: &["{{portrait}}"],
    },
    PromptInfo {
        name: "goals-intro",
        title: "Goals: section intro",
        reads: "Introduces `<goals>` in a worker's system prompt.",
        builtin: include_str!("../prompts/goals-intro.md"),
        placeholders: &["{{goals}}"],
    },
    PromptInfo {
        name: "skills-intro",
        title: "Skills: section intro",
        reads: "Introduces `<available_skills>` in a worker's system prompt.",
        builtin: include_str!("../prompts/skills-intro.md"),
        placeholders: &["{{skills}}"],
    },
    PromptInfo {
        name: "briefing-pack",
        title: "Principal: briefing pack",
        reads: "Wraps the `<briefing_pack>` looked up before a Principal activation.",
        builtin: include_str!("../prompts/briefing-pack.md"),
        placeholders: &["{{took_ms}}", "{{items}}"],
    },
    // --- Inter-plane messages & Principal activation triggers ---
    PromptInfo {
        name: "chat-stimulus",
        title: "Chat: relaying from Principal",
        reads: "Sent to Chat when the Principal calls `stimulate_chat` to tell the user something, or \
                `ask_chairman` to put a decision to them.",
        builtin: include_str!("../prompts/chat-stimulus.md"),
        placeholders: &[
            "{{kind}}",
            "{{activation}}",
            "{{headline}}",
            "{{facts}}",
            "{{ask}}",
            "{{vault_note}}",
            "{{agent_name}}",
        ],
    },
    PromptInfo {
        name: "principal-user-signal",
        title: "Principal: user request",
        reads: "Opening message of a Principal P0 activation when Chat hands a request up with `[[PRINCIPAL]]`.",
        builtin: include_str!("../prompts/principal-user-signal.md"),
        placeholders: &["{{urgency}}", "{{where_line}}", "{{conversation}}", "{{gathered_block}}"],
    },
    PromptInfo {
        name: "principal-user-join",
        title: "Principal: follow-up user message",
        reads: "Steered into a running P0 activation when the user sends another message.",
        builtin: include_str!("../prompts/principal-user-join.md"),
        placeholders: &["{{conversation}}"],
    },
    PromptInfo {
        name: "principal-review-task",
        title: "Principal: task review",
        reads: "Opening message of a Principal P1 activation reviewing a settled task.",
        builtin: include_str!("../prompts/principal-review-task.md"),
        placeholders: &[
            "{{task}}",
            "{{name}}",
            "{{round}}",
            "{{status}}",
            "{{instruction}}",
            "{{done_when}}",
            "{{bounds}}",
            "{{goal_line}}",
            "{{workspace_line}}",
            "{{evidence}}",
            "{{report}}",
            "{{manifest}}",
            "{{verdict}}",
        ],
    },
    PromptInfo {
        name: "principal-review-verdict",
        title: "Principal: review criteria",
        reads: "Review verdict guidance included when review rounds remain for a settled task.",
        builtin: include_str!("../prompts/principal-review-verdict.md"),
        placeholders: &["{{task}}", "{{ledger_task}}", "{{rounds_left}}"],
    },
    PromptInfo {
        name: "principal-review-final",
        title: "Principal: final review round",
        reads: "Review verdict guidance included when no review rounds remain for a settled task.",
        builtin: include_str!("../prompts/principal-review-final.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "principal-review-batch",
        title: "Principal: batch task review",
        reads: "Wraps multiple settled tasks reviewed together in one Principal P1 activation.",
        builtin: include_str!("../prompts/principal-review-batch.md"),
        placeholders: &["{{count}}", "{{notes}}"],
    },
    PromptInfo {
        name: "principal-inbound",
        title: "Principal: inbound material",
        reads: "Opening message of a Principal P1 activation for external inbound material.",
        builtin: include_str!("../prompts/principal-inbound.md"),
        placeholders: &["{{source}}", "{{note}}", "{{text}}"],
    },
    PromptInfo {
        name: "principal-schedule",
        title: "Principal: scheduled trigger",
        reads: "Opening message of a Principal P1 activation when a schedule fires.",
        builtin: include_str!("../prompts/principal-schedule.md"),
        placeholders: &["{{schedule}}", "{{goal_note}}", "{{text}}"],
    },
    PromptInfo {
        name: "scheduled-task",
        title: "Scheduled task",
        reads: "What a fired schedule's prompt is handed over in: when it was set, by whom, and its text. Read at every \
                firing.",
        builtin: include_str!("../prompts/scheduled-task.md"),
        placeholders: &["{{trigger}}", "{{by}}", "{{set}}", "{{text}}"],
    },
    PromptInfo {
        name: "principal-idle",
        title: "Principal: Global Duty Review",
        reads: "Opening message of a Global Duty Review, the Principal's own look at her duties (P2). {{digest}} is \
                what was handed in with a review you asked for (the goals-first words of nypi goals review), and \
                nothing in one that started by itself.",
        builtin: include_str!("../prompts/principal-idle.md"),
        placeholders: &["{{why}}", "{{digest}}"],
    },
    PromptInfo {
        name: "principal-resume",
        title: "Principal: resuming after preemption",
        reads: "Sent to a suspended Principal activation when it resumes with intervening decisions.",
        builtin: include_str!("../prompts/principal-resume.md"),
        placeholders: &["{{delta}}"],
    },
    PromptInfo {
        name: "principal-acp-opening",
        title: "Principal: opening on a coding agent",
        reads: "The first message of an activation that runs on a coding agent: the charter, how to reach the \
                Principal's tools and that no other may be used, and the activation itself.",
        builtin: include_str!("../prompts/principal-acp-opening.md"),
        placeholders: &["{{charter}}", "{{server}}", "{{request}}"],
    },
    PromptInfo {
        name: "principal-handover",
        title: "Principal: taking over from a coding agent",
        reads: "Sent to NyPi's own model when a coding agent failed in the middle of an activation it had already \
                acted on, with what was done above it.",
        builtin: include_str!("../prompts/principal-handover.md"),
        placeholders: &["{{why}}"],
    },
    PromptInfo {
        name: "webhook-filing",
        title: "Inbound webhook: filing task",
        reads: "Task prompt created when external material arrives on the inbound webhook channel.",
        builtin: include_str!("../prompts/webhook-filing.md"),
        placeholders: &["{{note}}", "{{files}}", "{{from}}"],
    },
    // --- Global Duty Review, reflection, portrait, observer, compaction ---
    PromptInfo {
        name: "goal-review",
        title: "Global Duty Review: goals first",
        reads: "What nypi goals review adds to a Global Duty Review: the goals are taken first.",
        builtin: include_str!("../prompts/goal-review.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "reflection-system",
        title: "Looking back: role",
        reads: "The look back after a finished task, which writes lessons for later.",
        builtin: include_str!("../prompts/reflection-system.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "reflection",
        title: "Looking back: instructions",
        reads: "Follows the finished task's steps and outcome in the look back.",
        builtin: include_str!("../prompts/reflection.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "portrait-system",
        title: "Learning about you: role",
        reads: "The pass that keeps a short portrait of your lasting preferences from what you write.",
        builtin: include_str!("../prompts/portrait-system.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "portrait",
        title: "Learning about you: instructions",
        reads: "Comes before the portrait and your new messages in that pass.",
        builtin: include_str!("../prompts/portrait.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "idle-notes",
        title: "Global Duty Review: notes",
        reads: "How she tidies her notes during a Global Duty Review: it heads the vault's upkeep in the review's \
                briefing pack, when there is something to file.",
        builtin: include_str!("../prompts/idle-notes.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "observer-system",
        title: "Watching work: role",
        reads: "The check that watches a long task from outside and steers it when it goes wrong.",
        builtin: include_str!("../prompts/observer-system.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "observer",
        title: "Watching work: instructions",
        reads: "Comes before the task and its recent steps in that check.",
        builtin: include_str!("../prompts/observer.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "observer-compacted",
        title: "Watching work: post-compaction note",
        reads: "Added to the observer's check right after the worker's context was compacted.",
        builtin: include_str!("../prompts/observer-compacted.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "observer-steer",
        title: "Watching work: steer message",
        reads: "Wraps the observer's steering note when injected into a running worker.",
        builtin: include_str!("../prompts/observer-steer.md"),
        placeholders: &["{{steer}}"],
    },
    PromptInfo {
        name: "summary-system",
        title: "Summaries: role",
        reads: "The call that shortens a long conversation or task so it fits the model.",
        builtin: include_str!("../prompts/summary-system.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "summary",
        title: "Summaries: first summary",
        reads: "What a first summary must hold.",
        builtin: include_str!("../prompts/summary.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "summary-update",
        title: "Summaries: updating one",
        reads: "How an earlier summary takes in what came after it.",
        builtin: include_str!("../prompts/summary-update.md"),
        placeholders: &[],
    },
    // --- Harness nudges ---
    PromptInfo {
        name: "status-nudge",
        title: "Asking for a status line",
        reads: "Sent to a task that ended without a status line, when that setting is on.",
        builtin: include_str!("../prompts/status-nudge.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "continue-nudge",
        title: "Continuing without a schedule",
        reads: "Sent to a task that ended with Continuing without scheduling a way back.",
        builtin: include_str!("../prompts/continue-nudge.md"),
        placeholders: &["{{way_back}}"],
    },
    PromptInfo {
        name: "continue-nudge-schedule",
        title: "Continuing: schedule hint",
        reads: "Inserted into `continue-nudge` when the worker has the `schedule` tool.",
        builtin: include_str!("../prompts/continue-nudge-schedule.md"),
        placeholders: &[],
    },
    PromptInfo {
        name: "report-nudge",
        title: "Asking for report.md",
        reads: "Sent to a task that settled without a verified `report.md`, when that setting is on.",
        builtin: include_str!("../prompts/report-nudge.md"),
        placeholders: &["{{path}}", "{{why}}"],
    },
    PromptInfo {
        name: "disposition-nudge",
        title: "Asking planning to finish",
        reads: "Sent once to a planning step that ended without acting on what started it.",
        builtin: include_str!("../prompts/disposition-nudge.md"),
        placeholders: &[],
    },
];

/// The largest prompt the board saves: a prompt is read on every turn, and one this long is a
/// paste gone wrong rather than instructions.
pub const MAX_PROMPT_BYTES: usize = 128 * 1024;

pub fn info(name: &str) -> Option<&'static PromptInfo> {
    PROMPTS.iter().find(|prompt| prompt.name == name)
}

/// Validate `text` against `prompt`: non-empty, within `MAX_PROMPT_BYTES`, and containing every
/// placeholder listed in `prompt.placeholders`.
pub fn validate_text(prompt: &PromptInfo, text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("a prompt cannot be empty; restore the default instead".into());
    }
    if text.len() > MAX_PROMPT_BYTES {
        return Err(format!("a prompt can be at most {} KB", MAX_PROMPT_BYTES / 1024));
    }
    let missing: Vec<&str> =
        prompt.placeholders.iter().copied().filter(|placeholder| !text.contains(placeholder)).collect();
    if !missing.is_empty() {
        return Err(format!("prompt `{}` is missing required placeholder(s): {}", prompt.name, missing.join(", ")));
    }
    Ok(())
}

/// Validate `text` for the named prompt in `PROMPTS`.
pub fn validate_prompt(name: &str, text: &str) -> Result<(), String> {
    let prompt = info(name).ok_or_else(|| format!("there is no prompt named {name}"))?;
    validate_text(prompt, text)
}

/// Replace `{{placeholder}}` tokens in `template` in a single left-to-right pass so substituted
/// values (user conversation, tool outputs, worker reports) are never re-scanned for placeholders.
/// Keys in `vars` may be given either with `{{...}}` or bare (`"agent_name"`).
pub fn render_template(template: &str, vars: &[(&str, &str)]) -> String {
    if vars.is_empty() || !template.contains("{{") {
        return template.to_string();
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let key = &after_open[..close];
        let token = &rest[open..open + 2 + close + 2];
        if let Some((_, value)) = vars.iter().find(|(k, _)| *k == token || *k == key) {
            out.push_str(value);
        } else {
            out.push_str(token);
        }
        rest = &after_open[close + 2..];
    }
    out.push_str(rest);
    out
}

/// Parse a markdown prompt organized by `## <section>` headings into a map of section name to
/// non-empty lines (stripping an optional leading `- ` bullet).
pub fn parse_sections(text: &str) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut sections: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    let mut current: Option<String> = None;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if let Some(heading) = trimmed.strip_prefix("## ") {
            let key = heading.trim().to_string();
            if !key.is_empty() {
                sections.entry(key.clone()).or_default();
                current = Some(key);
            }
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if let Some(key) = &current {
            let line = trimmed.strip_prefix("- ").unwrap_or(trimmed).trim();
            if !line.is_empty() {
                sections.entry(key.clone()).or_default().push(line.to_string());
            }
        }
    }
    sections
}

/// The prompts of one NyPi home.
#[derive(Clone, Debug)]
pub struct PromptBook {
    dir: PathBuf,
}

impl PromptBook {
    pub fn new(paths: &Paths) -> PromptBook {
        PromptBook { dir: paths.prompt_dir() }
    }

    pub fn at(dir: &Path) -> PromptBook {
        PromptBook { dir: dir.to_path_buf() }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.md"))
    }

    /// Read and validate the user's override file for `prompt`:
    /// - `Ok(None)`: no override file, or the file is blank.
    /// - `Ok(Some(text))`: valid override in use.
    /// - `Err(why)`: override exists on disk but failed validation (missing placeholder, too large).
    pub fn own_checked(&self, prompt: &PromptInfo) -> Result<Option<String>, String> {
        let Ok(raw) = std::fs::read_to_string(self.file(prompt.name)) else {
            return Ok(None);
        };
        if raw.trim().is_empty() {
            return Ok(None);
        }
        validate_text(prompt, &raw)?;
        Ok(Some(raw.trim_end_matches(['\r', '\n']).to_string()))
    }

    /// The user's version, when there is one that is not blank and passes validation.
    pub fn own(&self, name: &str) -> Option<String> {
        let prompt = info(name)?;
        self.own_checked(prompt).ok().flatten()
    }

    /// Validation error on the user's override file for `name`, if one exists on disk and is invalid.
    pub fn own_error(&self, name: &str) -> Option<String> {
        let prompt = info(name)?;
        self.own_checked(prompt).err()
    }

    /// Validate `text` against the prompt named `name`.
    pub fn validate(&self, name: &str, text: &str) -> Result<(), String> {
        validate_prompt(name, text)
    }

    /// The prompts the user has a valid version of, by name.
    pub fn overridden(&self) -> Vec<String> {
        PROMPTS
            .iter()
            .filter(|prompt| matches!(self.own_checked(prompt), Ok(Some(_))))
            .map(|prompt| prompt.name.to_string())
            .collect()
    }

    /// Validate every user override file currently on disk, returning `(name, error)` pairs.
    pub fn validate_all(&self) -> Vec<(String, String)> {
        PROMPTS
            .iter()
            .filter_map(|prompt| self.own_checked(prompt).err().map(|err| (prompt.name.to_string(), err)))
            .collect()
    }

    /// Load the effective text for `name`, returning any validation error if a broken override on
    /// disk was rejected and fell back to the built-in prompt.
    pub fn load_checked(&self, name: &str) -> (String, Option<String>) {
        let Some(prompt) = info(name) else {
            return (String::new(), Some(format!("there is no prompt named {name}")));
        };
        match self.own_checked(prompt) {
            Ok(Some(text)) => (text, None),
            Ok(None) => (prompt.builtin_text().to_string(), None),
            Err(error) => (prompt.builtin_text().to_string(), Some(error)),
        }
    }

    /// The text in use now: the user's validated version, else the built-in one.
    pub fn text(&self, prompt: &PromptInfo) -> String {
        match self.own_checked(prompt) {
            Ok(Some(text)) => text,
            Ok(None) | Err(_) => prompt.builtin_text().to_string(),
        }
    }

    /// The text in use now for a prompt named in `PROMPTS`.
    pub fn get(&self, name: &str) -> String {
        match info(name) {
            Some(prompt) => self.text(prompt),
            None => String::new(),
        }
    }

    /// Load `name` (hot-reloading any valid override on disk) and render `vars` in a single pass.
    pub fn render(&self, name: &str, vars: &[(&str, &str)]) -> String {
        render_template(&self.get(name), vars)
    }

    /// Like `render`, also returning any validation error if an invalid disk override fell back
    /// to the built-in prompt.
    pub fn render_checked(&self, name: &str, vars: &[(&str, &str)]) -> (String, Option<String>) {
        let (template, err) = self.load_checked(name);
        (render_template(&template, vars), err)
    }

    /// Save the user's version, written whole beside the file and then moved over it. Refuses text
    /// that is empty, too large, or missing any required placeholder. A text equal to the built-in
    /// one removes the user's version instead.
    pub fn save(&self, name: &str, text: &str) -> Result<(), String> {
        let prompt = info(name).ok_or_else(|| format!("there is no prompt named {name}"))?;
        validate_text(prompt, text)?;
        if text.trim() == prompt.builtin_text().trim() {
            return self.reset(name);
        }
        // A draft of this write's own, then a rename: two saves at once never share a draft, and
        // a reader never sees half a prompt.
        nypi_vault::atomic::write(&self.file(name), text.as_bytes())
            .map_err(|error| format!("could not save the prompt: {error}"))
    }

    /// Go back to the built-in text.
    pub fn reset(&self, name: &str) -> Result<(), String> {
        info(name).ok_or_else(|| format!("there is no prompt named {name}"))?;
        match std::fs::remove_file(self.file(name)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("could not restore the default: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// Extract every `{{...}}` placeholder token from `text`.
    fn placeholders_in(text: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut rest = text;
        while let Some(open) = rest.find("{{") {
            let after = &rest[open + 2..];
            let Some(close) = after.find("}}") else { break };
            let key = &after[..close];
            if !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                found.insert(format!("{{{{{key}}}}}"));
            }
            rest = &after[close + 2..];
        }
        found
    }

    #[test]
    fn every_prompt_has_a_distinct_name_valid_builtin_and_matching_placeholders() {
        let mut names: Vec<_> = PROMPTS.iter().map(|prompt| prompt.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), PROMPTS.len());
        for prompt in PROMPTS {
            assert!(!prompt.title.is_empty(), "{} needs a title", prompt.name);
            assert!(!prompt.reads.is_empty(), "{} needs a reads description", prompt.name);
            validate_text(prompt, prompt.builtin).unwrap_or_else(|e| panic!("{}: {e}", prompt.name));
            let declared: BTreeSet<String> = prompt.placeholders.iter().map(|p| (*p).to_string()).collect();
            let actual = placeholders_in(prompt.builtin);
            assert_eq!(declared, actual, "prompt `{}` declared placeholders do not match built-in text", prompt.name);
        }
    }

    #[test]
    fn every_prompt_file_in_prompts_dir_is_registered() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("prompts");
        let on_disk: BTreeSet<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                (path.extension().and_then(|e| e.to_str()) == Some("md"))
                    .then(|| path.file_stem().and_then(|s| s.to_str()).map(str::to_string))
                    .flatten()
            })
            .collect();
        let registered: BTreeSet<String> = PROMPTS.iter().map(|p| p.name.to_string()).collect();
        assert_eq!(on_disk, registered, "prompts/ files and PROMPTS registry must match 1:1");
    }

    #[test]
    fn a_saved_version_replaces_the_builtin_until_reset() {
        let home = tempfile::tempdir().unwrap();
        let book = PromptBook::at(home.path());
        let chat = info("chat").unwrap();
        assert_eq!(book.text(chat), chat.builtin_text());
        let custom = "Be brief, {{agent_name}}, helping {{user_ref}} work.";
        book.save("chat", custom).unwrap();
        assert_eq!(book.get("chat"), custom);
        assert!(!home.path().join(".chat.md.partial").exists(), "the partial file is moved, not left");
        book.reset("chat").unwrap();
        assert_eq!(book.get("chat"), chat.builtin_text());
        book.reset("chat").unwrap();
    }

    #[test]
    fn saving_and_loading_validate_required_placeholders() {
        let home = tempfile::tempdir().unwrap();
        let book = PromptBook::at(home.path());
        assert!(book.save("nope", "x").is_err());
        assert!(book.save("chat", "  \n").is_err());
        assert!(book.save("chat", &"x".repeat(MAX_PROMPT_BYTES + 1)).is_err());

        // Missing one or both placeholders is rejected on save, naming what is missing.
        let err = book.save("chat", "Be brief, {{agent_name}}.").unwrap_err();
        assert!(err.contains("{{user_ref}}"), "{err}");
        let err = book.save("principal-review-task", "Review {{task}} only.").unwrap_err();
        assert!(err.contains("{{manifest}}") && err.contains("{{verdict}}"), "{err}");

        // A hand-edited file on disk missing a placeholder is ignored and falls back to built-in.
        std::fs::write(home.path().join("worker.md"), "You are {{agent_name}} with no user ref.").unwrap();
        assert!(book.own("worker").is_none());
        let issue = book.own_error("worker").expect("validation error reported");
        assert!(issue.contains("{{user_ref}}"), "{issue}");
        assert_eq!(book.validate_all(), vec![("worker".to_string(), issue.clone())]);
        let (effective, fallback_err) = book.load_checked("worker");
        assert_eq!(effective, info("worker").unwrap().builtin_text());
        assert_eq!(fallback_err.as_deref(), Some(issue.as_str()));

        // Fixing the file on disk hot-reloads immediately.
        let fixed = "You are {{agent_name}}, {{user_ref}} worker.";
        std::fs::write(home.path().join("worker.md"), fixed).unwrap();
        assert_eq!(book.own("worker").as_deref(), Some(fixed));
        assert!(book.own_error("worker").is_none());
        assert_eq!(book.get("worker"), fixed);

        // The built-in text saved back is no version of the user's.
        book.save("worker", info("worker").unwrap().builtin).unwrap();
        assert!(book.own("worker").is_none());
        // A blank file left by hand counts as none.
        std::fs::write(home.path().join("idle-notes.md"), "\n").unwrap();
        assert_eq!(book.get("idle-notes"), info("idle-notes").unwrap().builtin_text());
    }

    /// Decision D149: a Global Duty Review is the Principal's alone, so the prompt of one run with
    /// no chat in front (`idle`) is gone. A version of it the user once saved stays where it is
    /// and is nobody's: it is not read, and it is no error. The Principal's review keeps its two
    /// placeholders, so a version saved before still validates.
    #[test]
    fn the_review_has_one_opening_and_an_older_saved_one_still_validates() {
        assert!(info("idle").is_none());
        let home = tempfile::tempdir().unwrap();
        let book = PromptBook::at(home.path());
        std::fs::write(home.path().join("idle.md"), "An older review, with no chat in front.").unwrap();
        assert!(book.validate_all().is_empty() && book.own("idle").is_none());
        assert_eq!(info("principal-idle").unwrap().placeholders, ["{{why}}", "{{digest}}"]);
        let saved = "[Review ({{why}}).]\n{{digest}}\n\nLook over your duties.";
        book.save("principal-idle", saved).unwrap();
        assert_eq!(book.own("principal-idle").as_deref(), Some(saved));
        assert!(book.save("principal-idle", "[Review ({{why}}).]").unwrap_err().contains("{{digest}}"));
    }

    /// Decision D136: a fired schedule's envelope is a prompt of the user's like the others, never
    /// text in code.
    #[test]
    fn a_fired_schedules_envelope_is_a_prompt_of_the_users() {
        let home = tempfile::tempdir().unwrap();
        let book = PromptBook::at(home.path());
        let vars =
            [("trigger", "every 60 min"), ("by", "Lucia"), ("set", "2026-12-01 09:00"), ("text", "check {{by}}")];
        let fired = book.render("scheduled-task", &vars);
        assert!(fired.starts_with("This task was scheduled (every 60 min), set by Lucia on 2026-12-01 09:00 UTC."));
        assert!(fired.ends_with("\n\ncheck {{by}}"), "{fired}");
        assert!(book.save("scheduled-task", "Do {{text}}.").unwrap_err().contains("{{trigger}}"));
    }

    /// The words of `text`, lowercased, to look for one without matching a part of another.
    fn words(text: &str) -> BTreeSet<String> {
        text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).map(str::to_lowercase).collect()
    }

    /// Decisions D146 and D159: a Global Duty Review goes down five duties and has no way out
    /// through "a list ran out" or "it waits on the Chairman": when the listed items are done or
    /// wait, it goes on to deeper work, and `NOTHING` is only for when the running tasks already
    /// fill every slot with the best work. Said in the Principal's charter and its review's
    /// opening alike, the two places a review is described (decision D149).
    #[test]
    fn a_review_goes_down_five_duties_and_does_not_end_because_a_list_ran_out() {
        let text = |name: &str| info(name).unwrap().builtin_text();
        for name in ["principal", "principal-idle"] {
            let prompt = text(name);
            for way_out in [
                "when every duty is in order",
                "waiting on the user alone",
                "no upkeep remains",
                "Skip a milestone whose decision already waits on the user",
            ] {
                assert!(!prompt.contains(way_out), "{name} still says {way_out:?}");
            }
            for kept in [
                "never ends just because a list ran out or one item awaits the Chairman",
                "1. Running work",
                "2. Commitments and chains",
                "3. Active goals",
                "4. Deeper horizon: when listed items are done or awaiting the Chairman",
                "5. Signal discipline: never send empty status check-ins",
                "without re-asking",
                "`20-playbooks/`",
                "`30-entities/`",
                "`task_status`",
                "Reply",
                "exact `NOTHING` only when running tasks already saturate capacity with the highest-value work",
            ] {
                assert!(prompt.contains(kept), "{name} does not say {kept:?}");
            }
        }
        assert!(text("principal-idle").contains("`interrupt_current_tool: true`"));
        assert!(
            text("principal")
                .contains("It comes every ten minutes while no task runs, once an hour while tasks are running")
        );
        // Asked for with the goals first, a goal waiting on the user is not left alone either.
        let goals_first = text("goal-review");
        assert!(!goals_first.contains("Leave alone a goal"), "{goals_first}");
        assert!(goals_first.contains("its goal is not left alone for that"), "{goals_first}");
        assert!(goals_first.trim_end().ends_with("Then go on with the rest of your duties."));
    }

    /// Decisions D146, D154, and D159: only four matters are the Chairman's (money and commercial
    /// commitments; credentials, identity, and legal signing; an outside action in the user's name
    /// that cannot be undone or the loss of what cannot be replaced; a choice of direction with
    /// real stakes). The Principal decides everything else, a worker's Blocked or question
    /// included, and a worker does not report local trouble as Blocked. Each prompt that draws the
    /// line names all four, in its own words.
    #[test]
    fn only_the_chairmans_decisions_reach_the_user() {
        let text = |name: &str| info(name).unwrap().builtin_text();
        // Each boundary as any of these prompts may say it, in any case: every word of one of its
        // phrasings.
        let boundaries: [(&str, &[&[&str]]); 4] = [
            ("money", &[&["money", "commercial commitment"], &["money"]]),
            ("credentials and identity", &[&["credentials", "identity"]]),
            (
                "an outside action that cannot be undone",
                &[&["in the user's name that cannot be undone"], &["irreversible outward actions"]],
            ),
            ("direction", &[&["direction", "judgment is the point"], &["high-stakes", "direction"]]),
        ];
        for name in
            ["principal", "principal-idle", "worker-agy-envelope", "principal-review-verdict", "principal-review-batch"]
        {
            let prompt = text(name).to_lowercase();
            for (boundary, phrasings) in boundaries {
                assert!(
                    phrasings.iter().any(|words| words.iter().all(|word| prompt.contains(word))),
                    "{name} does not name the Chairman's {boundary}"
                );
            }
        }
        let charter = text("principal");
        for decided in [
            "Only four matters belong to the Chairman",
            "Capital and commercial commitments",
            "Credentials, identity, and legal signing",
            "Irreversible outward actions or irreplaceable loss",
            "High-stakes direction",
            "never pass a worker's question to the user unexamined",
            "treat it as a claim to verify, never a message to forward",
            "Everything else is routine operations: decide it yourself at once, verify it, and put it cleanly in \
             place without disturbing the user's own work in progress or asking permission",
            "complete all preparation and verification up to that line first, then ask once",
        ] {
            assert!(charter.contains(decided), "the charter does not say {decided:?}");
        }
        for name in ["principal-review-verdict", "principal-review-batch"] {
            let prompt = text(name);
            assert!(prompt.contains("routine operations") && prompt.contains("Blocked"), "{name}");
        }
        let verdict = text("principal-review-verdict");
        assert!(verdict.contains("never pass it on as it stands"), "{verdict}");
        assert!(verdict.contains("Do not call ask_chairman for any of these"), "{verdict}");
        assert!(text("principal-review-task").contains("not a message to pass on"));

        // The workers' side: local trouble is not Blocked, and a coding agent stops only at the
        // user's line, after the rest.
        let rules = text("worker-rules");
        let rule =
            rules.lines().find(|rule| rule.starts_with("Do not report Blocked for local trouble")).expect("the rule");
        assert!(rule.contains("Blocked is only for what the user alone can do"), "{rule}");
        assert_eq!(rules.lines().filter(|rule| rule.contains("Blocked")).count(), 1, "one rule, on one line");
        let envelope = text("worker-agy-envelope");
        for said in [
            "Route around technical errors and local snags yourself",
            "stop only at what the user alone can authorize or supply",
            "after finishing every independent part that can move",
            "`Blocked: <what only the user can do>`",
        ] {
            assert!(envelope.contains(said), "the envelope does not say {said:?}");
        }

        // Plain words (AGENTS.md): none of these prompts names a gate, a parrot, or leverage tiers.
        for name in [
            "principal",
            "principal-idle",
            "worker-agy-envelope",
            "idle-notes",
            "goal-review",
            "worker-rules",
            "principal-review-verdict",
            "principal-review-batch",
            "principal-review-task",
        ] {
            let said = words(text(name));
            for jargon in
                ["gate", "gates", "parrot", "parroting", "tier", "tiers", "orthogonal", "escalate", "escalated", "fan"]
            {
                assert!(!said.contains(jargon), "{name} says {jargon:?}");
            }
            assert!(!text(name).to_lowercase().contains("the owner"), "{name}");
        }
    }

    /// Decisions D154 and D159: the user is the Chairman and {{agent_name}} the General Manager.
    /// Routine operations are landed, not offered, and finished work is reported as an update with
    /// no `choices` and no `ask_user`, so it never waits on the user as a decision. What the
    /// Principal commands is said as fact: a coding agent's compute is not rationed, and it may
    /// run its own subagents and workflows.
    #[test]
    fn the_general_manager_lands_routine_work_and_reports_it_without_a_quiz() {
        let text = |name: &str| info(name).unwrap().builtin_text();
        for prompt in PROMPTS {
            assert!(!prompt.builtin_text().contains("chief of staff"), "{} keeps the old identity", prompt.name);
        }
        for name in ["principal", "chat", "worker"] {
            let prompt = text(name);
            assert!(prompt.contains("the General Manager of {{user_ref}} affairs"), "{name}");
            assert!(prompt.contains("Chairman"), "{name}");
        }
        assert!(text("chat-lookup").contains("the General Manager of {{user_ref}} affairs"));
        assert!(text("principal-idle").contains("the General Manager of the user's affairs"));

        // What was a question is now landed: no draft or branch is offered as merge-or-drop.
        for name in [
            "principal",
            "principal-idle",
            "worker-agy-envelope",
            "goal-review",
            "principal-review-verdict",
            "worker-rules",
        ] {
            let prompt = text(name);
            for gone in [
                "with `choices` to merge it or throw it away",
                "with `choices` to put it in place or drop it",
                "(with `choices`, such as apply it or drop it)",
                "never pushes, merges, or rebases",
                "never pushes or merges",
                "as a finished and checked draft",
                "Never push, merge into the user's branches",
            ] {
                assert!(!prompt.contains(gone), "{name} still says {gone:?}");
            }
        }
        let charter = text("principal");
        for said in [
            "Give rich executive updates, never housekeeping quizzes",
            "the outcome, decisive proof, current state, and the next move",
            "`stimulate_chat` only tells",
            "never pads itself with housekeeping options",
            "Only `ask_chairman` holds a message waiting on the user",
            "`recommended: true`",
        ] {
            assert!(charter.contains(said), "the charter does not say {said:?}");
        }
        let idle = text("principal-idle");
        assert!(idle.contains("`stimulate_chat`, which only tells"), "{idle}");
        assert!(idle.contains("without disturbing uncommitted user work or pushing externally"), "{idle}");
        let verdict = text("principal-review-verdict");
        assert!(verdict.contains("finished work is put in place, not offered"), "{verdict}");
        assert!(verdict.contains("stimulate_chat, which only tells"), "{verdict}");
        assert!(text("principal-review-batch").contains("as a short update through stimulate_chat, which only tells"));
        assert!(text("goal-review").contains("finished, checked, and landed"));

        // Chat tells an update as news, not as a question.
        assert!(text("chat").contains("do not turn it into a question or end with an offer of what to do next"));
        assert!(text("chat-stimulus").contains("without a question or an offer of what to do next"));

        // What the Principal commands, as fact: a coding agent's compute is not rationed.
        for said in [
            "treat `agy` compute and token capacity as uncapped whenever real, verified output justifies it",
            "native subagent spawning and multi-agent workflow orchestration",
            "`runner: \"native\"`",
            "`inspect_task_evidence`",
        ] {
            assert!(charter.contains(said), "the charter does not say {said:?}");
        }
        let envelope = text("worker-agy-envelope");
        for said in [
            "Compute and token capacity are uncapped whenever they buy real, verified output",
            "large-scale parallel subagents or workflows",
            "Protect the user's uncommitted work in progress",
            "never touch `~/.nypi`, any `.nypi` folder, or the `nypi` binary",
            "cite what ran and passed",
        ] {
            assert!(envelope.contains(said), "the envelope does not say {said:?}");
        }

        // The worker lands only what the brief asks and its checks pass, and never pushes.
        let rules = text("worker-rules");
        let rule = rules.lines().find(|rule| rule.starts_with("Never push")).expect("the rule");
        for named in [
            "reset, stash, or overwrite the uncommitted changes in it",
            "only after its checks pass",
            "leave it parked",
        ] {
            assert!(rule.contains(named), "the worker's rule does not say {named:?}");
        }
    }

    /// Decision D220: telling and asking are two tools. Every Principal prompt that has the user
    /// told something also names `ask_chairman` for a Chairman's decision, and none hands
    /// `stimulate_chat` a question or choices. The Reversible Execution Rule closes "direction"
    /// to execution: what can be undone locally and leaves the user's goals as they are is the
    /// General Manager's, and the charter names the forks that were taken for direction.
    #[test]
    fn a_reversible_choice_is_never_the_chairmans() {
        let text = |name: &str| info(name).unwrap().builtin_text();
        for name in [
            "principal",
            "principal-idle",
            "principal-review-verdict",
            "principal-review-batch",
            "principal-user-signal",
            "principal-acp-opening",
            "disposition-nudge",
        ] {
            let prompt = text(name);
            assert!(prompt.contains("ask_chairman"), "{name} does not name ask_chairman");
            for gone in
                ["no `choices` and no `ask_user`", "(no `choices`, no `ask_user`)", "with a question or `choices`"]
            {
                assert!(!prompt.contains(gone), "{name} still says {gone:?}");
            }
        }
        for name in ["principal", "principal-idle", "principal-review-verdict", "principal-review-batch"] {
            assert!(text(name).contains("Reversible Execution Rule"), "{name} does not name the rule");
        }
        let charter = text("principal");
        for matter in crate::principal::ChairmanMatter::ALL {
            assert!(charter.contains(&format!("(`{}`)", matter.tag())), "the charter does not name {}", matter.tag());
        }
        // The rule's test, and the execution forks it names as never the Chairman's.
        for said in [
            "can be undone locally",
            "leaves the user's product, career, and life goals as they are",
            "Direction means where the user is headed, never how you get the work there",
            "patch, draft, or branch after a rule, convention, or baseline changed",
            "restarting, pausing, or resuming an engineering or refactoring campaign",
            "worktrees, branches, rebases, and local merges",
            "ordinary engineering approaches",
            "which workstream to advance next",
        ] {
            assert!(charter.contains(said), "the charter does not say {said:?}");
        }
    }

    #[test]
    fn render_template_is_single_pass_and_immune_to_injected_placeholders() {
        let rendered = render_template(
            "Report: {{report}}\nVerdict: {{verdict}}",
            &[("report", "Look at {{verdict}} literally"), ("verdict", "ACCEPT")],
        );
        assert_eq!(rendered, "Report: Look at {{verdict}} literally\nVerdict: ACCEPT");
    }
}
