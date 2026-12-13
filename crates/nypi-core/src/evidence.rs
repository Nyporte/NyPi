//! A task's evidence (decision D87): what the Principal reviews a settled task by, beside the
//! worker's own words. The worker writes `report.md` in its workspace (a contract check, its
//! findings and deliverables, the paths it ruled out); the harness draws the **evidence
//! manifest** from the task's session, which the worker cannot write: every `[tN]` the report
//! cites, resolved to the call behind it (tool, arguments, status, time, an excerpt of what came
//! back), and whether a check ran after the task's last change to a file. The Principal reads
//! any step in full with `inspect_task_evidence`, from the same session file, in process.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use nypi_ai::{Message, text_of};
use serde_json::Value;

use crate::config::Paths;
use crate::ledger::{Ledger, TaskId, TaskRecord};
use crate::read_model::ReadCache;

/// An excerpt of a cited step's output, in the manifest.
pub const EXCERPT_CHARS: usize = 400;
/// What `inspect_task_evidence` returns at most, per call.
pub const INSPECT_CHARS: usize = 8000;
/// The report the Principal is shown, at most.
pub const REPORT_CHARS: usize = 6000;
/// A session larger than this is not read for evidence: the manifest says it could not be.
const MAX_SESSION_BYTES: u64 = 256 * 1024 * 1024;
/// The worker's report, in its workspace.
pub const REPORT_FILE: &str = "report.md";
/// A step's line on the board, at most (decision D159).
pub const HEADLINE_CHARS: usize = 160;
/// What a step was given and what came back, at most, as the board opens a step.
pub const CALL_CHARS: usize = 4000;
pub const OUTPUT_CHARS: usize = 2000;
/// Tools that change files.
const FILE_CHANGES: [&str; 2] = ["write", "edit"];
/// What a call of a coding agent over ACP is, by the protocol's own `kind` (decision D109):
/// whatever the agent names its tools, a change is a change and a command is a command.
const ACP_CHANGES: [&str; 3] = ["edit", "delete", "move"];
/// What a coding agent's call through NyPi's fabric did, by the fabric tool the hub carried out
/// (decision D110): an agent reports such a call as kind `other`.
const FABRIC_CHANGES: [&str; 2] = ["nypi_write", "nypi_edit"];
const FABRIC_COMMANDS: [&str; 2] = ["nypi_bash", "nypi_on_device"];
/// Whether a step changes files.
fn changes_files(step: &Step) -> bool {
    FILE_CHANGES.contains(&step.tool.as_str())
        || step.kind.as_deref().is_some_and(|kind| ACP_CHANGES.contains(&kind))
        || step.fabric.as_deref().is_some_and(|tool| FABRIC_CHANGES.contains(&tool))
}

/// Whether a step runs commands, which may change files and may check them.
fn runs_commands(step: &Step) -> bool {
    step.tool == "bash"
        || step.kind.as_deref() == Some("execute")
        || step.fabric.as_deref().is_some_and(|tool| FABRIC_COMMANDS.contains(&tool))
}

/// Verification refers to the same device and folder. An unrelated read or shell success
/// provides no evidence about an edit.
fn checks(step: &Step, change: &Step) -> bool {
    if step.is_error
        || step.device != change.device
        || step.arguments.get("device") != change.arguments.get("device")
        || step.arguments.get("folder") != change.arguments.get("folder")
        || step.arguments.get("cwd") != change.arguments.get("cwd")
    {
        return false;
    }
    match step.action() {
        Action::Read => {
            step.arguments["path"].as_str().is_some_and(|path| Some(path) == change.arguments["path"].as_str())
        }
        Action::Command => step.command().is_some_and(|command| crate::inspector::is_check_command(&command)),
        _ => false,
    }
}

/// One tool call of a task's session, by the reference its result was given.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub reference: String,
    pub tool: String,
    pub arguments: Value,
    pub is_error: bool,
    pub duration_ms: Option<u64>,
    /// The ACP kind of a coding agent's call (`edit`, `execute`, `read`), None for NyPi's own.
    pub kind: Option<String>,
    /// The fabric tool a coding agent's call was (`nypi_bash`), and the device it ran on.
    pub fabric: Option<String>,
    pub device: Option<String>,
    /// What came back, without its leading reference.
    pub output: String,
    /// Its place among the session's messages.
    pub position: usize,
}

impl Step {
    /// The call in a line: the tool and what it was given.
    pub fn call(&self) -> String {
        // A fabric call reads as the tool it was, on the device it ran on: `nypi_bash [vps] ...`.
        let (tool, summarized) = match &self.fabric {
            Some(fabric) => (fabric.as_str(), fabric.trim_start_matches(crate::fabric::PREFIX)),
            None => (self.tool.as_str(), self.tool.as_str()),
        };
        let mut arguments = self.arguments.clone();
        if let Some(map) = arguments.as_object_mut() {
            map.remove("device");
            map.remove("toolSummary");
        }
        let summary = one_line(&crate::inspector::call_summary(summarized, &arguments), 200);
        let tool = match &self.device {
            Some(device) => format!("{tool} [{device}]"),
            None => tool.to_string(),
        };
        if summary.is_empty() { tool } else { format!("{tool} {summary}") }
    }

    /// What the step did, by NyPi's tool, the fabric tool a coding agent called, or the kind ACP
    /// gave its call (decision D159): the board shows it as a word, never by its tool's name.
    pub fn action(&self) -> Action {
        let named = self.fabric.as_deref().map(|tool| tool.trim_start_matches(crate::fabric::PREFIX));
        let by_tool = |tool: &str| match tool {
            "bash" | "on_device" => Some(Action::Command),
            "write" => Some(Action::Write),
            "edit" => Some(Action::Edit),
            "read" | "vault_read" => Some(Action::Read),
            "grep" | "find" | "ls" | "vault_search" | "devices" => Some(Action::Search),
            "http_request" | "web_fetch" | "web_search" => Some(Action::Request),
            _ => None,
        };
        let by_kind = |kind: &str| match kind {
            "execute" => Some(Action::Command),
            "edit" => Some(Action::Edit),
            "delete" => Some(Action::Delete),
            "move" => Some(Action::Move),
            "read" => Some(Action::Read),
            "search" => Some(Action::Search),
            "fetch" => Some(Action::Request),
            _ => None,
        };
        named
            .and_then(by_tool)
            .or_else(|| self.kind.as_deref().and_then(by_kind))
            .or_else(|| by_tool(&self.tool))
            .unwrap_or(Action::Other)
    }

    /// The command a step ran, when it ran one: NyPi's `bash`, a fabric command, or a coding
    /// agent's `execute` (its `command` a string or the program and its arguments).
    fn command(&self) -> Option<String> {
        match &self.arguments["command"] {
            Value::String(command) => Some(command.clone()),
            Value::Array(parts) => {
                let mut words: Vec<String> =
                    parts.iter().map(|part| part.as_str().map_or_else(|| part.to_string(), str::to_string)).collect();
                if let Some(Value::Array(rest)) = self.arguments.get("args") {
                    words
                        .extend(rest.iter().map(|part| part.as_str().map_or_else(|| part.to_string(), str::to_string)));
                }
                Some(words.join(" "))
            }
            _ => None,
        }
    }

    /// The step in a line a person scans (decision D159): a command without the setup around it
    /// (`export PATH=… &&`, `cd … &&`, `set -e;`), anything else as its call reads, cut to
    /// `HEADLINE_CHARS`.
    pub fn headline(&self) -> String {
        let text = match (self.action(), self.command()) {
            (Action::Command, Some(command)) => without_setup(&command),
            _ => {
                let call = self.call();
                let tool = self.call_tool();
                call.strip_prefix(tool.as_str()).map(str::trim_start).unwrap_or(&call).to_string()
            }
        };
        let text = if text.trim().is_empty() { self.call() } else { text };
        one_line(&text, HEADLINE_CHARS)
    }

    /// The call as `call` opens it: the tool, and the device it ran on.
    fn call_tool(&self) -> String {
        let tool = self.fabric.as_deref().unwrap_or(&self.tool);
        match &self.device {
            Some(device) => format!("{tool} [{device}]"),
            None => tool.to_string(),
        }
    }

    /// What the step was given, whole, for a person to read: the command as it was written, else
    /// the arguments laid out, cut to `CALL_CHARS` (decision D159).
    pub fn call_text(&self) -> String {
        let text = self.command().unwrap_or_else(|| {
            let mut arguments = self.arguments.clone();
            if let Some(map) = arguments.as_object_mut() {
                map.remove("device");
                map.remove("toolSummary");
            }
            match &arguments {
                Value::Null => String::new(),
                Value::Object(map) if map.is_empty() => String::new(),
                _ => serde_json::to_string_pretty(&arguments).unwrap_or_default(),
            }
        });
        cut(&text, CALL_CHARS)
    }

    /// What came back, its lines kept, cut to `OUTPUT_CHARS` (decision D159).
    pub fn output_text(&self) -> String {
        cut(self.output.trim_end(), OUTPUT_CHARS)
    }

    fn status(&self) -> String {
        let state = if self.is_error { "error" } else { "ok" };
        match self.duration_ms {
            Some(ms) => format!("{state} · {}", duration(ms)),
            None => state.to_string(),
        }
    }
}

fn duration(ms: u64) -> String {
    if ms < 1000 { format!("{ms} ms") } else { format!("{:.1} s", ms as f64 / 1000.0) }
}

/// Every referenced tool call of a session, in order, whole.
pub fn session_steps(session: &Path) -> Vec<Step> {
    read_steps(session, "", None).map(|read| read.steps).unwrap_or_default()
}

/// The steps of a session file, taken line by line, so no more of it is in memory than a message
/// and what its steps keep: each text cut to `keep` characters when given.
fn read_steps(session: &Path, anchor: &str, keep: Option<usize>) -> Option<TaskSteps> {
    let bytes = std::fs::metadata(session).ok()?.len();
    if bytes > MAX_SESSION_BYTES {
        return Some(TaskSteps { steps: Vec::new(), run_start: 0, oversized_bytes: Some(bytes) });
    }
    let mut reader = StepReader { keep, ..StepReader::default() };
    crate::session::read_messages(session, |message| reader.take(&message, anchor)).ok()?;
    Some(TaskSteps { steps: reader.steps, run_start: reader.run_start, oversized_bytes: None })
}

/// The steps of a session as its messages are read, in the order written, compacted ones included.
#[derive(Default)]
struct StepReader {
    calls: HashMap<String, (String, Value)>,
    steps: Vec<Step>,
    run_start: usize,
    position: usize,
    /// How much of each text to keep; all of it when None.
    keep: Option<usize>,
}

impl StepReader {
    fn take(&mut self, message: &Message, anchor: &str) {
        let position = self.position;
        self.position += 1;
        match message {
            Message::User(user) if !anchor.is_empty() && text_of(&user.content).contains(anchor) => {
                self.run_start = position;
            }
            Message::Assistant(reply) => {
                for call in reply.tool_calls() {
                    let mut arguments = call.arguments.clone();
                    self.shorten(&mut arguments);
                    self.calls.insert(call.id.clone(), (call.name.clone(), arguments));
                }
            }
            Message::ToolResult(result) => {
                let text = text_of(&result.content);
                let Some((reference, output)) = leading_reference(&text) else { return };
                let (tool, mut arguments) = self
                    .calls
                    .get(&result.tool_call_id)
                    .cloned()
                    .unwrap_or_else(|| (result.tool_name.clone(), Value::Null));
                // What a coding agent gave only after it announced the call (decision D134).
                if let Some(refined) = result.details.as_ref().and_then(|d| d.get(crate::acp_worker::ARGUMENTS_DETAIL))
                {
                    arguments = refined.clone();
                    self.shorten(&mut arguments);
                }
                let detail = |key: &str| result.details.as_ref().and_then(|d| d[key].as_str()).map(str::to_string);
                self.steps.push(Step {
                    reference,
                    tool,
                    arguments,
                    is_error: result.is_error,
                    duration_ms: result.duration_ms,
                    kind: detail("acpKind"),
                    fabric: detail("fabricTool"),
                    device: detail("fabricDevice"),
                    output: match self.keep {
                        Some(keep) => output.chars().take(keep).collect(),
                        None => output.to_string(),
                    },
                    position,
                });
            }
            _ => {}
        }
    }

    /// Cut the long texts of a call's arguments (a file `write` carries whole).
    fn shorten(&self, value: &mut Value) {
        let Some(keep) = self.keep else { return };
        match value {
            Value::String(text) if text.len() > keep => *text = text.chars().take(keep).collect(),
            Value::Array(items) => items.iter_mut().for_each(|item| self.shorten(item)),
            Value::Object(fields) => fields.values_mut().for_each(|item| self.shorten(item)),
            _ => {}
        }
    }
}

fn leading_reference(text: &str) -> Option<(String, &str)> {
    let rest = text.strip_prefix("[t")?;
    let (number, output) = rest.split_once(']')?;
    number.chars().all(|c| c.is_ascii_digit()).then(|| (format!("t{number}"), output.trim_start()))
}

/// A task's steps, and where its latest run began among them (the prompt of that run, when
/// it is found; the start of the session otherwise).
pub struct TaskSteps {
    /// Actual file size when the evidence reader declined a session above its bound.
    pub oversized_bytes: Option<u64>,
    pub steps: Vec<Step>,
    pub run_start: usize,
}

impl TaskSteps {
    /// What they weigh in memory, about.
    fn weight(&self) -> u64 {
        fn of(value: &Value) -> usize {
            16 + match value {
                Value::String(text) => text.len(),
                Value::Array(items) => items.iter().map(of).sum(),
                Value::Object(fields) => fields.iter().map(|(key, value)| key.len() + 64 + of(value)).sum(),
                _ => 0,
            }
        }
        self.steps.iter().map(|step| (256 + step.output.len() + of(&step.arguments)) as u64).sum()
    }
}

/// The steps of ledger task `task`, read from its session once for each state of its file and kept
/// in `reads` (decisions D120, D121): the chat view, traces, a task's story, and the Principal's
/// review all ask for the same sessions, some of them megabytes, and a finished task's never
/// changes. Only the steps are kept, each text as far as any of them shows it (decision D135).
pub fn task_steps(reads: &ReadCache, paths: &Paths, task: &TaskId) -> Option<Arc<TaskSteps>> {
    let task = Ledger::new(paths.ledger()).get(task)?;
    let anchor: String = task.prompt.chars().take(200).collect();
    reads.file(task.session_path.as_ref()?, &anchor, |session| {
        // One more than is shown, so a text that was cut is still said to be.
        let steps = read_steps(session, &anchor, Some(INSPECT_CHARS + 1))?;
        let weight = steps.weight();
        Some((steps, weight))
    })
}

/// Whether a task's latest run changed a file that nothing looked at afterwards (decision D87).
/// Kept on its own beside the steps: traces and telemetry ask it of every finished task they list,
/// and the answer is a word where the steps are megabytes (decision D135).
pub fn unchecked_change(reads: &ReadCache, task: &TaskRecord) -> bool {
    struct Unchecked(bool);
    let Some(session) = &task.session_path else { return false };
    let anchor: String = task.prompt.chars().take(200).collect();
    reads
        .file(session, &anchor, |session| {
            let steps = read_steps(session, &anchor, Some(INSPECT_CHARS + 1))?;
            Some((Unchecked(manifest(&steps, "").unchecked_change()), 1))
        })
        .is_some_and(|unchecked| unchecked.0)
}

/// What the harness found behind a report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Manifest {
    pub oversized_bytes: Option<u64>,
    /// The cited steps, in the order first cited.
    pub cited: Vec<Step>,
    /// References that match no step of the task's session.
    pub unknown: Vec<String>,
    /// Calls of the latest run that changed files (`write`, `edit`) or ran commands (`bash`).
    pub changes: Vec<String>,
    /// How many calls of the latest run changed files.
    pub file_changes: usize,
    /// The latest run's last change to a file, and the check that ran after it, if any.
    pub last_change: Option<Mark>,
    pub checked_after: Option<Mark>,
    /// Tool results of the latest run.
    pub run_steps: usize,
}

/// A step the manifest points at: its reference and its call in a line.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub reference: String,
    pub call: String,
}

impl Mark {
    fn of(step: &Step) -> Mark {
        Mark { reference: step.reference.clone(), call: one_line(&step.call(), 100) }
    }
}

impl std::fmt::Display for Mark {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.reference, self.call)
    }
}

/// What a step did, as the board words it (decision D159).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Command,
    Write,
    Edit,
    Delete,
    Move,
    Read,
    Search,
    Request,
    Other,
}

impl Manifest {
    /// The task changed a file and nothing looked at the result afterwards.
    pub fn unchecked_change(&self) -> bool {
        self.last_change.is_some() && self.checked_after.is_none()
    }

    /// The manifest as the Principal reads it. `done` says the worker reported Done.
    pub fn render(&self, done: bool) -> String {
        let mut lines = vec![
            "## Harness Evidence Manifest".to_string(),
            "(Drawn by the harness from the task's session; the worker did not write this.)".to_string(),
        ];
        if let Some(bytes) = self.oversized_bytes {
            lines.push(format!("Session too large to verify ({bytes} bytes, limit {MAX_SESSION_BYTES})."));
            return lines.join("\n");
        }
        if self.cited.is_empty() && self.unknown.is_empty() {
            lines.push(format!(
                "- The report cites no tool result, although the latest run has {} step(s).",
                self.run_steps
            ));
        }
        for step in &self.cited {
            lines.push(format!("- [{}] {} · {}", step.reference, step.call(), step.status()));
            let excerpt = excerpt(&step.output, EXCERPT_CHARS);
            if !excerpt.is_empty() {
                lines.push(format!("  > {excerpt}"));
            }
        }
        for reference in &self.unknown {
            lines.push(format!("- [{reference}] matches no tool result of this task: treat that claim as unverified"));
        }
        if self.changes.is_empty() {
            lines.push("Changes: the latest run changed no file and ran no command.".into());
        } else {
            lines.push(format!("Changes in the latest run: {}", self.changes.join("; ")));
        }
        match (&self.last_change, &self.checked_after) {
            (Some(change), Some(check)) => {
                lines.push(format!("Checked after the last file change ({change}): {check}"))
            }
            (Some(change), None) if done => lines.push(format!(
                "WARNING: the task changed a file ({change}) and reported Done with no check after it (no successful check or read of the changed file)."
            )),
            (Some(change), None) => lines.push(format!("Nothing checked the last file change ({change}).")),
            (None, _) => {}
        }
        lines.join("\n")
    }
}

/// The manifest behind `cited_in` (the report and the final reply), for `steps`.
pub fn manifest(steps: &TaskSteps, cited_in: &str) -> Manifest {
    let mut manifest = Manifest { oversized_bytes: steps.oversized_bytes, ..Manifest::default() };
    if manifest.oversized_bytes.is_some() {
        return manifest;
    }
    let mut seen = Vec::new();
    for reference in crate::citations::references(cited_in) {
        if reference.contains(':') || seen.contains(&reference) {
            continue;
        }
        seen.push(reference.clone());
        match steps.steps.iter().find(|step| step.reference == reference) {
            Some(step) => manifest.cited.push(step.clone()),
            None => manifest.unknown.push(reference),
        }
    }
    let run: Vec<&Step> = steps.steps.iter().filter(|step| step.position >= steps.run_start).collect();
    manifest.run_steps = run.len();
    let mut last_change_at = None;
    for (index, step) in run.iter().enumerate() {
        if changes_files(step) || runs_commands(step) {
            manifest.changes.push(format!("[{}] {}", step.reference, one_line(&step.call(), 100)));
        }
        if changes_files(step) {
            manifest.file_changes += 1;
        }
        if changes_files(step) && !step.is_error {
            last_change_at = Some(index);
            manifest.last_change = Some(Mark::of(step));
        }
    }
    if let Some(at) = last_change_at {
        manifest.checked_after = run[at + 1..].iter().find(|step| checks(step, run[at])).map(|step| Mark::of(step));
    }
    manifest
}

/// A report belongs to the task and round that produced it. If an earlier draft already used
/// the round's name, the pool chose the next numeric suffix when it set the final report aside.
pub fn report_path(
    vault: &nypi_vault::vault::Vault,
    task: &TaskRecord,
    round: u32,
) -> Result<Option<String>, nypi_vault::vault::VaultError> {
    let Some(workspace) = task.workspace.as_ref().filter(|_| round <= task.round) else { return Ok(None) };
    if round == task.round {
        return vault.stored_path(&format!("{workspace}/{REPORT_FILE}")).map(Some);
    }
    let first = vault.stored_path(&format!("{workspace}/report.round-{round}.md"))?;
    let Some((dir, _)) = first.rsplit_once('/') else { return Ok(None) };
    let prefix = format!("{dir}/report.round-{round}-");
    let entries = match vault.list(dir) {
        Err(nypi_vault::vault::VaultError::NotFound(_)) => return Ok(None),
        result => result?,
    };
    let last = entries
        .into_iter()
        .filter_map(|e| {
            let number = e.path.strip_prefix(&prefix)?.strip_suffix(".md")?.parse::<u32>().ok()?;
            Some((number, e.path))
        })
        .max_by_key(|(n, _)| *n);
    Ok(Some(last.map_or(first, |(_, path)| path)))
}

/// A settled task as the Principal reviews it: the brief as it reads now, the worker's report
/// (`report.md`, else its final reply), and the manifest.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dossier {
    pub brief: Option<String>,
    pub findings: Option<String>,
    /// `report.md`, when the worker wrote one.
    pub report: Option<String>,
    pub manifest: String,
    pub unchecked_change: bool,
}

/// The dossier of ledger task `task`, whose workspace is `workspace` and final reply `answer`.
pub fn dossier(
    reads: &ReadCache,
    paths: &Paths,
    vault: Option<&nypi_vault::store::VaultStore>,
    task: &TaskId,
    workspace: Option<&str>,
    answer: &str,
    done: bool,
) -> Dossier {
    let read = |name: &str| {
        let (vault, workspace) = (vault?, workspace?);
        vault
            .read(&vault.vault().stored_path(&format!("{workspace}/{name}")).ok()?)
            .ok()
            .filter(|text| !text.trim().is_empty())
    };
    let report = read(REPORT_FILE);
    let cited_in = format!("{}\n{answer}", report.as_deref().unwrap_or_default());
    let (manifest, unchecked_change) = match task_steps(reads, paths, task) {
        Some(steps) => {
            let manifest = manifest(&steps, &cited_in);
            (manifest.render(done), manifest.unchecked_change() && done)
        }
        None => ("## Harness Evidence Manifest\n(The task's session could not be read.)".to_string(), false),
    };
    Dossier { brief: read("brief.md"), findings: read("findings.md"), report, manifest, unchecked_change }
}

/// `inspect_task_evidence`'s answer: the steps `refs` names in full, or every step in a line
/// each without any, cut at `INSPECT_CHARS`.
pub fn inspect(steps: &[Step], refs: &[String]) -> String {
    let mut text = String::new();
    if refs.is_empty() {
        text.push_str(&format!("{} step(s); name refs to read any in full.\n", steps.len()));
        for step in steps {
            text.push_str(&format!("- [{}] {} · {}\n", step.reference, step.call(), step.status()));
        }
    } else {
        // Every ref gets an equal share, counted in characters as the cap is, and stays within
        // it: its heading and framing first, then its arguments (at most half of what is left,
        // unless the output leaves more of it unused), then its output. A long argument (a
        // file's content written in CJK, three bytes a character) never starves its own output
        // or pushes the refs after it past the cap.
        let share = INSPECT_CHARS / refs.len().max(1);
        for reference in refs {
            let reference = reference.trim().trim_start_matches('[').trim_end_matches(']');
            match steps.iter().find(|step| step.reference == reference) {
                Some(step) => {
                    let head = format!("## [{}] {} · {}\nArguments:\n", step.reference, step.tool, step.status());
                    let framing = head.chars().count() + "\nOutput:\n\n\n".chars().count();
                    let room = share.saturating_sub(framing);
                    let arguments = serde_json::to_string_pretty(&step.arguments).unwrap_or_default();
                    let for_arguments = (room / 2).max(room.saturating_sub(step.output.chars().count()));
                    let arguments = cut_marked(&arguments, for_arguments);
                    let output = cut_marked(&step.output, room - arguments.chars().count());
                    text.push_str(&format!("{head}{arguments}\nOutput:\n{output}\n\n"));
                }
                None => text.push_str(&format!("## [{reference}]\nNo step of this task has that reference.\n\n")),
            }
        }
    }
    if text.chars().count() > INSPECT_CHARS {
        text = format!("{}… [cut at {INSPECT_CHARS} characters]", text.chars().take(INSPECT_CHARS).collect::<String>());
    }
    text
}

fn excerpt(text: &str, chars: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= chars { line } else { format!("{}…", line.chars().take(chars).collect::<String>()) }
}

fn one_line(text: &str, chars: usize) -> String {
    excerpt(text, chars)
}

/// `text` in at most `chars` characters, its end marked `… [cut]` (inside the count) when it was
/// cut.
fn cut_marked(text: &str, chars: usize) -> String {
    const MARK: &str = "… [cut]";
    if text.chars().count() <= chars {
        return text.to_string();
    }
    let mark = MARK.chars().count();
    match chars.checked_sub(mark) {
        Some(keep) => format!("{}{MARK}", text.chars().take(keep).collect::<String>()),
        None => text.chars().take(chars).collect(),
    }
}

/// `text` cut to `chars` characters, its lines kept, with a mark where it was cut.
fn cut(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(chars).collect::<String>())
    }
}

/// A command without the setup a worker puts before the work (decision D159): leading
/// `export`, `cd`, `set`, `source`, `unset`, and `ulimit` steps joined by `&&` or `;`. What is
/// left is the command as written; a command that is only setup stays whole.
fn without_setup(command: &str) -> String {
    let mut rest = command.trim();
    while let Some((head, tail)) = first_step(rest) {
        let word = head.split_whitespace().next().unwrap_or_default();
        let setup = matches!(word, "export" | "cd" | "set" | "source" | "." | "unset" | "ulimit" | "pushd")
            || (word.contains('=') && head.split_whitespace().count() == 1);
        if !setup || tail.trim().is_empty() {
            break;
        }
        rest = tail.trim_start();
    }
    rest.to_string()
}

/// The first step of a shell line and what follows its `&&` or `;`, outside quotes; None when the
/// line is one step.
fn first_step(line: &str) -> Option<(&str, &str)> {
    let mut quote = None;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) if c == b'\\' => i += 1,
            Some(_) => {}
            None => match c {
                b'\'' | b'"' => quote = Some(c),
                b'\\' => i += 1,
                b';' | b'\n' => return Some((&line[..i], &line[i + 1..])),
                b'&' if bytes.get(i + 1) == Some(&b'&') => return Some((&line[..i], &line[i + 2..])),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_ai::{AssistantMessage, ContentBlock, StopReason, ToolResultMessage};
    use serde_json::json;

    fn call(id: &str, name: &str, arguments: Value) -> Message {
        let mut reply = AssistantMessage::empty("faux", "faux", "faux-1");
        reply.stop_reason = StopReason::ToolUse;
        reply.content = vec![ContentBlock::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments,
            arguments_error: None,
            thought_signature: None,
        }];
        Message::Assistant(reply)
    }

    fn result(id: &str, name: &str, text: &str, is_error: bool) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: name.into(),
            content: vec![ContentBlock::text(text)],
            details: None,
            is_error,
            timestamp: 0,
            duration_ms: Some(1200),
        })
    }

    fn steps(messages: Vec<Message>) -> TaskSteps {
        let mut reader = StepReader::default();
        messages.iter().for_each(|message| reader.take(message, ""));
        TaskSteps { steps: reader.steps, run_start: reader.run_start, oversized_bytes: None }
    }

    #[test]
    fn cited_steps_are_resolved_and_an_unchecked_change_is_flagged() {
        let session = vec![
            Message::user_text("fix the importer"),
            call("c1", "read", json!({ "path": "src/import.rs" })),
            result("c1", "read", "[t1] fn import() {}", false),
            call("c2", "edit", json!({ "path": "src/import.rs" })),
            result("c2", "edit", "[t2] Edited src/import.rs", false),
        ];
        let manifest = manifest(&steps(session.clone()), "Read it [t1], fixed it [t2], tests pass [t9].");
        assert_eq!(manifest.cited.iter().map(|s| s.reference.as_str()).collect::<Vec<_>>(), ["t1", "t2"]);
        assert_eq!(manifest.unknown, ["t9"]);
        assert!(manifest.unchecked_change());
        let shown = manifest.render(true);
        assert!(
            shown.contains("- [t1] read src/import.rs · ok · 1.2 s") && shown.contains("> fn import() {}"),
            "{shown}"
        );
        assert!(shown.contains("[t9] matches no tool result") && shown.contains("WARNING"), "{shown}");

        // A failed test, a successful unrelated command and a different file prove nothing.
        for (tool, arguments, failed) in [
            ("bash", json!({"command":"cargo test"}), true),
            ("bash", json!({"command":"pwd"}), false),
            ("read", json!({"path":"other.rs"}), false),
        ] {
            let mut unchecked = session.clone();
            unchecked.push(call("c3", tool, arguments));
            unchecked.push(result("c3", tool, "[t3] output", failed));
            assert!(super::manifest(&steps(unchecked), "").unchecked_change());
        }
        let mut checked = session;
        checked.push(call("c3", "bash", json!({ "command": "cargo test" })));
        checked.push(result("c3", "bash", "[t3] test result: ok", false));
        let after = super::manifest(&steps(checked.clone()), "Fixed [t2], tests pass [t3].");
        assert!(!after.unchecked_change());
        assert!(after.render(true).contains("Checked after the last file change ([t2] edit"));
        let full = inspect(&steps(checked).steps, &["t3".into(), "[t7]".into()]);
        assert!(full.contains("## [t3] bash · ok") && full.contains("test result: ok"), "{full}");
        assert!(full.contains("## [t7]\nNo step"), "{full}");
    }

    /// P2-15: refs are given equal shares counted in characters. A multi-kilobyte CJK
    /// `write_file` argument is cut within its own share (and says so), its output still shows,
    /// and every ref after it keeps its share: the whole stays within `INSPECT_CHARS`, with no
    /// ref dropped by the final cut.
    #[test]
    fn a_long_cjk_argument_keeps_to_its_share_and_leaves_the_other_refs_theirs() {
        let numbered = |reference: &str, tool: &str, arguments: Value, output: &str| Step {
            reference: reference.into(),
            output: output.into(),
            ..step(tool, arguments)
        };
        let content = "写入的内容".repeat(1500);
        let steps = [
            numbered("t1", "write_file", json!({ "path": "说明.md", "content": content }), "wrote 说明.md"),
            numbered("t2", "bash", json!({ "command": "cargo test" }), &"结果".repeat(3000)),
            numbered("t3", "bash", json!({ "command": "ls" }), "src\ntests\n"),
            numbered("t4", "read", json!({ "path": "a.rs" }), "fn main() {}\n"),
        ];
        let refs: Vec<String> = ["t1", "t2", "t3", "t4"].map(String::from).to_vec();
        let text = inspect(&steps, &refs);
        assert!(text.chars().count() <= INSPECT_CHARS, "{}", text.chars().count());
        assert!(!text.contains("[cut at"), "no ref was dropped by the final cut");
        let share = INSPECT_CHARS / refs.len();
        let sections: Vec<&str> = text.split("## [").skip(1).collect();
        assert_eq!(sections.len(), 4, "{text}");
        for section in &sections {
            assert!(section.chars().count() + 4 <= share, "{} > {share}", section.chars().count());
        }
        let (arguments, output) = sections[0].split_once("\nOutput:\n").unwrap();
        assert!(arguments.contains("写入的内容") && arguments.ends_with("… [cut]"), "{arguments}");
        assert!(output.starts_with("wrote 说明.md"), "the output keeps its place: {output}");
        let (_, output) = sections[1].split_once("\nOutput:\n").unwrap();
        assert!(output.chars().filter(|c| *c == '结').count() > 100 && output.contains("… [cut]"), "{output}");
        assert!(sections[2].contains("src\ntests") && sections[3].contains("fn main() {}"), "{text}");
    }

    fn step(tool: &str, arguments: Value) -> Step {
        Step {
            reference: "t1".into(),
            tool: tool.into(),
            arguments,
            is_error: false,
            duration_ms: Some(268),
            kind: None,
            fabric: None,
            device: None,
            output: "line one\nline two\n".into(),
            position: 0,
        }
    }

    /// A step reads as what it did and a line a person scans (decision D159): a command without
    /// the setup before it, quotes respected, one that is only setup whole; a coding agent's call
    /// by its ACP kind, a fabric call by the tool the hub carried out.
    #[test]
    fn a_step_reads_as_its_action_and_a_clean_line() {
        let bash = |command: &str| step("bash", json!({ "command": command }));
        let line = |command: &str| bash(command).headline();
        assert_eq!(
            line(r#"export PATH="$HOME/.cargo/bin:$PATH" && cd /work/nypi && cargo test -p a"#),
            "cargo test -p a"
        );
        assert_eq!(line("set -e; cd /w; RUST_LOG=debug cargo run"), "RUST_LOG=debug cargo run");
        assert_eq!(line("echo 'a && b'; ls"), "echo 'a && b'; ls");
        assert_eq!(line("cd /work"), "cd /work", "only setup stays whole");
        assert_eq!(line("FOO=1 && make"), "make");
        assert_eq!(bash("cd /w && make").call_text(), "cd /w && make", "the call is whole");
        assert_eq!(bash("x").action(), Action::Command);
        assert!(line(&format!("cd /w && {}", "y".repeat(400))).chars().count() <= HEADLINE_CHARS + 1);

        let read = step("read", json!({ "path": "src/lib.rs" }));
        assert_eq!((read.action(), read.headline()), (Action::Read, "src/lib.rs".to_string()));
        assert_eq!(read.call_text(), "{\n  \"path\": \"src/lib.rs\"\n}");
        assert_eq!(read.output_text(), "line one\nline two", "lines are kept");

        let mut agent = step("Run tests", json!({ "command": ["cargo", "test"] }));
        agent.kind = Some("execute".into());
        assert_eq!((agent.action(), agent.headline()), (Action::Command, "cargo test".to_string()));
        agent.kind = Some("delete".into());
        agent.arguments = json!({ "path": "old.rs" });
        assert_eq!(agent.action(), Action::Delete);
        agent.kind = Some("think".into());
        assert_eq!(agent.action(), Action::Other);

        let mut fabric = step("mcp", json!({ "path": "notes.md", "device": "laptop" }));
        fabric.fabric = Some("nypi_write".into());
        fabric.device = Some("laptop".into());
        assert_eq!((fabric.action(), fabric.headline()), (Action::Write, "notes.md".to_string()));
        assert!(!fabric.call_text().contains("laptop"), "the device is the step's, not its arguments'");
        assert_eq!(step("web_fetch", json!({ "url": "https://example.com" })).action(), Action::Request);
    }

    /// A session is read line by line for its steps: the latest run by its prompt, each text as
    /// far as it is shown (a cut one still says so), and a file too large to read is said to be
    /// unread rather than read into memory. Asking only whether a change went unchecked keeps no
    /// steps, so asking it of every task lets go of nothing (decision D135).
    #[test]
    fn a_sessions_steps_are_kept_small_and_parsed_once() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let mut store = crate::session::SessionStore::create(&paths.home.join("sessions"), dir.path());
        for message in [
            Message::user_text("fix the importer"),
            call("c1", "write", json!({ "path": "a.rs", "content": "x".repeat(3 * INSPECT_CHARS) })),
            result("c1", "write", "[t1] wrote a.rs", false),
            Message::user_text("now the exporter"),
            call("c2", "bash", json!({ "command": "cat big" })),
            result("c2", "bash", &format!("[t2] {}", "y".repeat(3 * INSPECT_CHARS)), false),
            call("c3", "edit", json!({ "path": "b.rs" })),
            result("c3", "edit", "[t3] edited b.rs", false),
        ] {
            store.append_message(message).unwrap();
        }
        let session = store.path.clone();
        let reads = ReadCache::new();
        let created = json!({ "event": "created", "task": "t-1", "at": "2026-11-25T10:00:00+00:00", "goal": "g",
            "prompt": "now the exporter", "owner": "lucia", "origin": "principal", "parent": null, "sessionId": "s",
            "sessionPath": session, "cwd": "/work", "pid": 0, "pulse": null });
        crate::jsonl::append(&paths.ledger(), &created).unwrap();
        let id = TaskId("t-1".into());
        let task = Ledger::new(paths.ledger()).get(&id).unwrap();
        for _ in 0..3 {
            assert!(unchecked_change(&reads, &task));
        }
        let stats = reads.stats();
        assert_eq!((stats.files_parsed, stats.files_shared), (1, 2));
        assert!(stats.file_bytes <= 1024, "a word, not the steps: {}", stats.file_bytes);
        let steps = task_steps(&reads, &paths, &id).unwrap();
        assert_eq!((steps.steps.len(), steps.run_start), (3, 3));
        assert!(steps.weight() < 3 * INSPECT_CHARS as u64, "{}", steps.weight());
        assert!(inspect(&steps.steps, &["t2".into()]).contains("[cut"), "a cut output is said to be");
        assert!(Arc::ptr_eq(&steps, &task_steps(&reads, &paths, &id).unwrap()), "kept");
        assert_eq!(session_steps(&session)[0].arguments["content"].as_str().unwrap().len(), 3 * INSPECT_CHARS);

        std::fs::File::options().append(true).open(&session).unwrap().set_len(MAX_SESSION_BYTES + 1).unwrap();
        assert_eq!(task_steps(&reads, &paths, &id).unwrap().oversized_bytes, Some(MAX_SESSION_BYTES + 1));
    }
}
