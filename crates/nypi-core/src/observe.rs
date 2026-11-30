//! What chat's lookups read of NyPi itself (decision D114): `inspect_task`, the work under
//! way and done (the pool, the ledger, a task's report, notes, evidence manifest, and steps),
//! and `inspect_system`, NyPi's own state (the Principal's activations, health and alerts,
//! spending and cache use, the causal chains between the planes, and the live settings).
//!
//! Only reading, and only what the planes already keep: the ledger, the activations' logs, the
//! decision journal, chat's turns, the audit log, the outbox, and the settings files. Disk is
//! read off the async threads, the audit log only for the days asked about, and everything
//! returned goes through the `LiveScrubber`, so a secret's value never reaches chat; secrets
//! are named by their `cred://` handles only. Nothing here depends on the hub or the board.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use nypi_agent::{ExecutionMode, Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use serde_json::{Value, json};

use crate::config::Paths;
use crate::ledger::{Ledger, TaskId, TaskState};
use crate::principal::{ActivationEvent, DecisionJournal, PrincipalHandle};
use crate::task_pool::TaskPool;

/// The most either tool returns.
pub const OBSERVE_CHARS: usize = 6000;
/// The window `inspect_system` looks back over by default, and at most, in hours.
const DEFAULT_HOURS: i64 = 24;
const MAX_HOURS: i64 = 168;

/// What the tools read from.
pub struct Sources {
    pub pool: TaskPool,
    pub principal: PrincipalHandle,
    pub inspector: Arc<crate::inspector::Inspector>,
    pub scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
    pub vault: Option<Arc<nypi_vault::tools::VaultStore>>,
    pub place: Arc<crate::place::Place>,
    pub paths: Paths,
    /// The folder whose `.nypi/settings.json` counts with the user's.
    pub cwd: PathBuf,
}

/// `inspect_task` and `inspect_system`.
pub fn tools(sources: Sources) -> Vec<Arc<dyn Tool>> {
    let sources = Arc::new(sources);
    vec![Arc::new(InspectTask(sources.clone())) as Arc<dyn Tool>, Arc::new(InspectSystem(sources)) as Arc<dyn Tool>]
}

impl Sources {
    /// What goes back to the model: scrubbed, and cut at `OBSERVE_CHARS`.
    fn finish(&self, text: String) -> ToolOutput {
        let text = self.scrubber.scrub(&text);
        ToolOutput::text(clip(&text, OBSERVE_CHARS))
    }
}

fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    format!("{}… [cut]", text.chars().take(chars).collect::<String>())
}

fn one_line(text: &str, chars: usize) -> String {
    crate::principal::one_line(text, chars)
}

/// Milliseconds since the epoch of an RFC 3339 time, or None.
fn ms_of(at: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(at).ok().map(|at| at.timestamp_millis())
}

/// `inspect_task`: the work, overall or one task in depth.
struct InspectTask(Arc<Sources>);

#[async_trait]
impl Tool for InspectTask {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "inspect_task".into(),
            description: "Read the work under way and done. Without task_id: the tasks running (with the command \
                          each is in and its latest output), the newest tasks of the ledger, what the Principal is \
                          doing, and its recent decisions. With task_id: one task in depth."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "A ledger task id (t-...) or a task the pool lists; leave it out for the overview"
                    },
                    "section": {
                        "type": "string",
                        "enum": ["summary", "report", "findings", "evidence", "steps"],
                        "description": "With task_id: summary (the default: its state, its live output, its brief, and what its evidence shows), report (report.md, or its final reply), findings (findings.md), evidence (the whole evidence manifest), or steps (its tool calls; with refs, those in full)"
                    },
                    "refs": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "For section steps: the steps to read in full, as [\"t3\", \"t5\"]; left out, every step in a line"
                    }
                }
            }),
        }
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Parallel
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let sources = self.0.clone();
        let task = args["task_id"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
        let section = args["section"].as_str().unwrap_or("summary").to_string();
        let refs: Vec<String> = args["refs"]
            .as_array()
            .map(|refs| refs.iter().filter_map(|r| r.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let text = tokio::task::spawn_blocking(move || match task {
            None => Ok(overview(&sources)),
            Some(task) => one_task(&sources, &task, &section, &refs),
        })
        .await?;
        Ok(match text {
            Ok(text) => self.0.finish(text),
            Err(error) => ToolOutput::error(error),
        })
    }
}

/// The pool, the ledger's newest tasks, the Principal's stack, and its recent decisions.
fn overview(sources: &Sources) -> String {
    let mut recent: Vec<_> =
        Ledger::new(sources.paths.ledger()).load().into_values().filter(|task| task.parent.is_none()).collect();
    recent.sort_by(|a, b| b.heartbeat_at.cmp(&a.heartbeat_at));
    let tasks: Vec<String> = recent
        .iter()
        .take(10)
        .map(|task| {
            format!(
                "- {} {} {}: {}",
                task.id,
                task.state.label(),
                task.heartbeat_at.get(..16).unwrap_or_default(),
                one_line(&task.goal, 120)
            )
        })
        .collect();
    let decisions: Vec<String> = sources
        .principal
        .journal()
        .recent(5)
        .iter()
        .map(|d| format!("- #{} [{}] {}: {}", d.seq, d.priority, d.topic, one_line(&d.summary, 200)))
        .collect();
    let none = |lines: Vec<String>| if lines.is_empty() { "(none)".to_string() } else { lines.join("\n") };
    format!(
        "## Task pool\n{}\n\n## Recent tasks\n{}\n\n## Principal\n{}\n\n## Recent decisions\n{}",
        sources.pool.describe(None),
        none(tasks),
        sources.principal.status().describe(),
        none(decisions),
    )
}

/// One task: `task` is a ledger id or a key of the pool's.
fn one_task(sources: &Sources, task: &str, section: &str, refs: &[String]) -> Result<String, String> {
    let ledger = Ledger::new(sources.paths.ledger());
    let id = sources.pool.ledger_task(task).unwrap_or_else(|| TaskId(task.to_string()));
    let Some(record) = ledger.get(&id) else {
        return Err(format!("No task {task} in the ledger: inspect_task without task_id lists them."));
    };
    let done = record.state == TaskState::Done;
    let dossier = || {
        crate::evidence::dossier(
            &sources.paths,
            sources.vault.as_deref(),
            &id,
            record.workspace.as_deref(),
            &record.note,
            done,
        )
    };
    Ok(match section {
        "report" => {
            let dossier = dossier();
            match dossier.report {
                Some(report) => format!("## report.md of {id}\n{report}"),
                None if !record.note.trim().is_empty() => format!("## Final reply of {id}\n{}", record.note),
                None => format!("Task {id} has no report yet ({}).", record.state.label()),
            }
        }
        "findings" => match dossier().findings {
            Some(findings) => format!("## findings.md of {id}\n{findings}"),
            None => format!("Task {id} keeps no findings.md (it has no workspace, or wrote none)."),
        },
        "evidence" => dossier().manifest,
        "steps" => match crate::evidence::task_steps(&sources.paths, &id) {
            Some(steps) => crate::evidence::inspect(&steps.steps, refs),
            None => format!("The session of task {id} cannot be read."),
        },
        _ => {
            let mut text = format!(
                "## Task {id}\nState: {} (last heard of {})\nWhat it was asked: {}",
                record.state.label(),
                record.heartbeat_at.get(..19).unwrap_or_default(),
                one_line(&record.goal, 400)
            );
            if let Some(workspace) = &record.workspace {
                let _ = write!(text, "\nWorkspace: {workspace}/ in the vault");
            }
            if let Some(activation) = &record.spawned_by_activation {
                let _ = write!(text, "\nStarted by activation {activation}");
            }
            if !record.note.trim().is_empty() {
                let _ = write!(text, "\nIts last word: {}", one_line(&record.note, 600));
            }
            let key = sources.pool.key_of(&id).unwrap_or_else(|| id.0.clone());
            let live = sources.pool.describe(Some(&key));
            if !live.starts_with("No task") {
                let _ = write!(text, "\n\n## Now\n{live}");
            }
            if let Some(steps) = crate::evidence::task_steps(&sources.paths, &id) {
                let report = record
                    .workspace
                    .as_deref()
                    .zip(sources.vault.as_deref())
                    .and_then(|(workspace, vault)| {
                        vault.read(&format!("{workspace}/{}", crate::evidence::REPORT_FILE)).ok()
                    })
                    .unwrap_or_default();
                let manifest = crate::evidence::manifest(&steps, &format!("{report}\n{}", record.note));
                let _ = write!(
                    text,
                    "\n\n## Evidence in brief\n{} step(s) in its latest run; {} cited and found, {} cited and not \
                     found; {} change(s){}",
                    manifest.run_steps,
                    manifest.cited.len(),
                    manifest.unknown.len(),
                    manifest.changes.len(),
                    if manifest.unchecked_change() { "; the last file change was never checked" } else { "" }
                );
            }
            text
        }
    })
}

/// `inspect_system`: NyPi's own state.
struct InspectSystem(Arc<Sources>);

#[async_trait]
impl Tool for InspectSystem {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "inspect_system".into(),
            description: "Read NyPi's own state: what the Principal did and is doing, its health, what it spends, how \
                          a request went through the planes, and its live settings."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["view"],
                "properties": {
                    "view": {
                        "type": "string",
                        "enum": ["activation", "health", "economics", "traces", "config"],
                        "description": "activation (the Principal's stack, recent activations and decisions, or one activation step by step with id), health (approvals waiting, recent alerts, stalled, blocked, or failed tasks, notices not yet seen, idle-time budget, retries and errors), economics (tokens, cache use, cost, and chat's time to first reply, by plane and model), traces (recent requests through chat, the Principal, and the tasks, or one with id), config (the models and thinking levels in use, prompts the user changed, devices and their coding agents, schedules)"
                    },
                    "id": { "type": "string", "description": "An activation (a-...), a chat turn (c-...), or a task (t-...), for activation or traces" },
                    "hours": { "type": "integer", "description": "How far back health, economics, and traces look, in hours (default 24, at most 168)" }
                }
            }),
        }
    }

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Parallel
    }

    async fn execute(&self, args: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let sources = self.0.clone();
        let view = args["view"].as_str().unwrap_or_default().to_string();
        let id = args["id"].as_str().map(str::trim).filter(|id| !id.is_empty()).map(str::to_string);
        let hours = args["hours"].as_i64().unwrap_or(DEFAULT_HOURS).clamp(1, MAX_HOURS);
        let text = tokio::task::spawn_blocking(move || match view.as_str() {
            "activation" => Ok(activation(&sources, id.as_deref())),
            "health" => Ok(health(&sources, hours)),
            "economics" => Ok(economics(&sources, hours)),
            "traces" => Ok(traces(&sources, id.as_deref(), hours)),
            "config" => Ok(config(&sources)),
            other => Err(format!("view is activation, health, economics, traces, or config, not {other}")),
        })
        .await?;
        Ok(match text {
            Ok(text) => self.0.finish(text),
            Err(error) => ToolOutput::error(error),
        })
    }
}

/// The Principal's stack, recent activations, and decisions; or one activation's story.
fn activation(sources: &Sources, id: Option<&str>) -> String {
    let paths = &sources.paths;
    if let Some(id) = id {
        let story = crate::principal::read_activation(paths, id);
        if story.is_empty() {
            return format!("No activation {id} is logged.");
        }
        let lines: Vec<String> = story.iter().map(event_line).collect();
        return format!("## Activation {id}\n{}", lines.join("\n"));
    }
    let lines: Vec<String> = crate::principal::activation_lines(paths)
        .into_iter()
        .rev()
        .take(10)
        .map(|line| {
            let summary =
                if line.summary.is_empty() { String::new() } else { format!(": {}", one_line(&line.summary, 160)) };
            format!(
                "- {} {} {} [{}] {}{summary}",
                line.at.get(..19).unwrap_or_default(),
                line.id,
                line.state,
                line.kind,
                one_line(&line.topic, 100)
            )
        })
        .collect();
    let decisions: Vec<String> = DecisionJournal::new(paths)
        .recent(10)
        .iter()
        .map(|d| {
            format!(
                "- #{} {} [{}] {}: {} ({})",
                d.seq,
                d.activation_id,
                d.trigger_kind,
                one_line(&d.topic, 80),
                one_line(&d.summary, 160),
                d.disposition
            )
        })
        .collect();
    format!(
        "## Principal now\n{}\n\n## Recent activations\n{}\n\n## Recent decisions\n{}",
        sources.principal.status().describe(),
        if lines.is_empty() { "(none)".into() } else { lines.join("\n") },
        if decisions.is_empty() { "(none)".into() } else { decisions.join("\n") },
    )
}

/// One step of an activation's story, in a line or two.
fn event_line(event: &ActivationEvent) -> String {
    let time = |at: &str| at.get(11..19).unwrap_or_default().to_string();
    match event {
        ActivationEvent::Created { at, priority, topic, trigger } => {
            format!("{} created [{}] {} ({})", time(at), priority.label(), one_line(topic, 120), trigger.kind())
        }
        ActivationEvent::Started { at } => format!("{} started", time(at)),
        ActivationEvent::Briefed { at, pack } => {
            let items: Vec<String> = pack.items.iter().map(|item| one_line(&item.title, 60)).collect();
            format!(
                "{} briefed: {}",
                time(at),
                if items.is_empty() { "nothing found".into() } else { items.join("; ") }
            )
        }
        ActivationEvent::AssistantTurn {
            at,
            text,
            tool_calls,
            model,
            duration_ms,
            input_tokens,
            cache_read_tokens,
            output_tokens,
            ..
        } => {
            let calls: Vec<String> =
                tool_calls.iter().filter_map(|call| call["name"].as_str().map(str::to_string)).collect();
            let said = if text.trim().is_empty() { String::new() } else { format!(" said: {}", one_line(text, 200)) };
            format!(
                "{} model call ({model}, {duration_ms} ms, {input_tokens} in, {cache_read_tokens} cached, {output_tokens} out){said}{}",
                time(at),
                if calls.is_empty() { String::new() } else { format!(" calls: {}", calls.join(", ")) }
            )
        }
        ActivationEvent::ToolResult { at, tool, output, duration_ms, is_error, .. } => format!(
            "{} {tool}{} ({duration_ms} ms): {}",
            time(at),
            if *is_error { " failed" } else { "" },
            one_line(output, 240)
        ),
        ActivationEvent::Joined { at, activation, .. } => format!("{} joined by {activation}", time(at)),
        ActivationEvent::Suspended { at, by_activation, .. } => format!("{} suspended for {by_activation}", time(at)),
        ActivationEvent::Resumed { at, .. } => format!("{} resumed", time(at)),
        ActivationEvent::StimulatedChat { at, stimulus } => {
            format!("{} had chat tell the user: {}", time(at), one_line(&stimulus.headline, 160))
        }
        ActivationEvent::Nudged { at, .. } => format!("{} nudged to dispose of it", time(at)),
        ActivationEvent::Finished { at, summary, duration_ms, tokens, .. } => {
            format!("{} finished ({duration_ms} ms, {tokens} tokens): {}", time(at), one_line(summary, 300))
        }
    }
}

/// Approvals, alerts, tasks in trouble, unseen notices, the idle-time budget, and the audit
/// log's counts for the window.
fn health(sources: &Sources, hours: i64) -> String {
    let since = chrono::Utc::now().timestamp_millis() - hours * 3_600_000;
    let mut text = format!("## Health over the last {hours} hour(s)");
    let approvals: Vec<String> = sources
        .pool
        .waiting_approvals()
        .into_iter()
        .filter_map(|(task, event)| match event {
            crate::inspector::ApprovalEvent::Waiting { tool, summary, reason, .. } => {
                let task = task.map(|task| format!(" (task {task})")).unwrap_or_default();
                Some(format!("- {tool}: {}{task}; asked because {}", one_line(&summary, 160), one_line(&reason, 120)))
            }
            crate::inspector::ApprovalEvent::Closed { .. } => None,
        })
        .collect();
    let _ = write!(
        text,
        "\n\nApprovals waiting: {}",
        if approvals.is_empty() { "none".into() } else { format!("\n{}", approvals.join("\n")) }
    );
    let alerts: Vec<String> = sources
        .inspector
        .recent_alerts(20)
        .into_iter()
        .filter(|alert| ms_of(&alert.at).is_some_and(|at| at >= since))
        .take(10)
        .map(|alert| {
            format!("- {} {:?}: {}", alert.at.get(..19).unwrap_or_default(), alert.level, one_line(&alert.message, 200))
        })
        .collect();
    let _ = write!(
        text,
        "\n\nRecent alerts: {}",
        if alerts.is_empty() { "none".into() } else { format!("\n{}", alerts.join("\n")) }
    );
    let troubled: Vec<String> = Ledger::new(sources.paths.ledger())
        .load()
        .into_values()
        .filter(|task| matches!(task.state, TaskState::Stalled | TaskState::BlockedOnUser | TaskState::Failed))
        .filter(|task| ms_of(&task.heartbeat_at).is_some_and(|at| at >= since))
        .map(|task| format!("- {} {}: {}", task.id, task.state.label(), one_line(&task.goal, 120)))
        .collect();
    let _ = write!(
        text,
        "\n\nTasks stalled, blocked, or failed: {}",
        if troubled.is_empty() { "none".into() } else { format!("\n{}", troubled.join("\n")) }
    );
    let unseen = crate::outbox::Outbox::new(sources.paths.outbox()).open().len();
    let _ = write!(text, "\n\nNotices not yet seen by the user: {unseen}");
    if let Ok(settings) = crate::config::Settings::load(&sources.paths, &sources.cwd) {
        let (passes, tokens) = crate::dmn::PassLog::new(sources.paths.dmn_passes()).today(chrono::Utc::now());
        let dmn = &settings.dmn;
        let _ = write!(
            text,
            "\n\nIdle time: {} today: {passes} of {} pass(es), {tokens} of {} token(s)",
            if dmn.enabled { "on" } else { "off" },
            dmn.max_passes_per_day,
            dmn.daily_tokens
        );
    }
    let days = usize::try_from((hours + 23) / 24).unwrap_or(1);
    let (mut retries, mut errors, mut auto, mut escalated, mut fabric, mut fabric_errors) = (0, 0, 0, 0, 0, 0);
    for record in crate::audit_log::load(&sources.paths.audit(), days) {
        if record["ts"].as_str().and_then(ms_of).is_none_or(|at| at < since) {
            continue;
        }
        let payload = &record["payload"];
        match record["source"].as_str().unwrap_or_default() {
            "approval" if payload["stage"] == "guardian" => {
                if payload["autoApproved"] == true {
                    auto += 1
                } else {
                    escalated += 1
                }
            }
            "fabric" if payload["result"].is_object() => {
                fabric += 1;
                fabric_errors += u32::from(payload["result"]["isError"] == true);
            }
            "alert" if payload["level"] == "error" => errors += 1,
            _ => {}
        }
        if payload["retry"].is_object() {
            retries += 1;
        }
    }
    let _ = write!(
        text,
        "\n\nFrom the audit log: {retries} retry notice(s), {errors} error alert(s); the approval reviewer let \
         {auto} call(s) run and passed {escalated} to the user; {fabric} fabric call(s), {fabric_errors} failed"
    );
    text
}

/// Tokens split by cache use.
#[derive(Default)]
struct Spent {
    calls: u64,
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    cost: f64,
}

impl Spent {
    fn add(&mut self, input: u64, cache_read: u64, cache_write: u64, output: u64, cost: f64) {
        self.calls += 1;
        self.input += input;
        self.cache_read += cache_read;
        self.cache_write += cache_write;
        self.output += output;
        self.cost += cost;
    }

    fn line(&self, name: &str) -> String {
        let prompt = self.input + self.cache_read + self.cache_write;
        let hit = if prompt == 0 { 0.0 } else { self.cache_read as f64 * 100.0 / prompt as f64 };
        format!(
            "- {name}: {} call(s), {} in ({} cached, {hit:.0}% from cache, {} written), {} out, ${:.4}",
            self.calls, prompt, self.cache_read, self.cache_write, self.output, self.cost
        )
    }
}

/// What the planes spent in the window, by plane and by model, and chat's time to first reply.
fn economics(sources: &Sources, hours: i64) -> String {
    let since = chrono::Utc::now().timestamp_millis() - hours * 3_600_000;
    let mut planes: BTreeMap<&str, Spent> = BTreeMap::new();
    let mut models: BTreeMap<String, Spent> = BTreeMap::new();
    let mut ttft: Vec<u64> = Vec::new();
    let mut lookup_ttft: Vec<u64> = Vec::new();
    for turn in crate::chat::read_turns(&sources.paths) {
        if ms_of(&turn.at).is_none_or(|at| at < since) {
            continue;
        }
        let args = (turn.input_tokens, turn.cache_read_tokens, turn.cache_write_tokens, turn.output_tokens, turn.cost);
        planes.entry("Chat").or_default().add(args.0, args.1, args.2, args.3, args.4);
        if !turn.model.is_empty() {
            models.entry(turn.model.clone()).or_default().add(args.0, args.1, args.2, args.3, args.4);
        }
        if turn.ttft_ms > 0 {
            match turn.origin.as_str() {
                "userSay" => ttft.push(turn.ttft_ms),
                "chatLookup" => lookup_ttft.push(turn.ttft_ms),
                _ => {}
            }
        }
    }
    for d in DecisionJournal::new(&sources.paths).load() {
        if ms_of(&d.at).is_none_or(|at| at < since) || d.model.is_empty() {
            continue;
        }
        planes.entry("Principal").or_default().add(
            d.input_tokens,
            d.cache_read_tokens,
            d.cache_write_tokens,
            d.output_tokens,
            d.cost,
        );
        models.entry(d.model.clone()).or_default().add(
            d.input_tokens,
            d.cache_read_tokens,
            d.cache_write_tokens,
            d.output_tokens,
            d.cost,
        );
    }
    let days = usize::try_from((hours + 23) / 24).unwrap_or(1);
    for record in crate::audit_log::load(&sources.paths.audit(), days) {
        let payload = &record["payload"];
        if record["source"] != "agent" || payload["type"] != "message_end" || payload["message"]["role"] != "assistant"
        {
            continue;
        }
        if record["ts"].as_str().and_then(ms_of).is_none_or(|at| at < since) {
            continue;
        }
        let message = &payload["message"];
        let usage = &message["usage"];
        let n = |key: &str| usage[key].as_u64().unwrap_or(0);
        let (input, read, write, output) = (n("input"), n("cacheRead"), n("cacheWrite"), n("output"));
        let cost = usage["cost"]["total"].as_f64().unwrap_or(0.0);
        planes.entry("Worker").or_default().add(input, read, write, output, cost);
        if let Some(model) = message["model"].as_str().filter(|model| !model.is_empty()) {
            let provider = message["provider"].as_str().unwrap_or_default();
            let name = if provider.is_empty() { model.to_string() } else { format!("{provider}/{model}") };
            models.entry(name).or_default().add(input, read, write, output, cost);
        }
    }
    let mut text = format!("## Spending over the last {hours} hour(s)\nBy plane:");
    for (name, spent) in &planes {
        let _ = write!(text, "\n{}", spent.line(name));
    }
    if planes.is_empty() {
        text.push_str("\n(nothing spent)");
    }
    text.push_str("\n\nBy model:");
    for (name, spent) in &models {
        let _ = write!(text, "\n{}", spent.line(name));
    }
    ttft.sort_unstable();
    match (ttft.get(ttft.len() / 2), ttft.last()) {
        (Some(median), Some(max)) => {
            let _ = write!(
                text,
                "\n\nChat's time to first reply: median {median} ms, slowest {max} ms, over {} reply(ies)",
                ttft.len()
            );
        }
        _ => text.push_str("\n\nChat's time to first reply: no replies recorded in the window"),
    }
    lookup_ttft.sort_unstable();
    if let (Some(median), Some(max)) = (lookup_ttft.get(lookup_ttft.len() / 2), lookup_ttft.last()) {
        let _ = write!(
            text,
            "\nChat's lookups (to first word): median {median} ms, slowest {max} ms, over {} lookup(s)",
            lookup_ttft.len()
        );
    }
    text
}

/// Recent requests through the planes, or one in depth: a chat turn with the lookup that
/// followed it, the activations it began, what they decided, and the tasks they touched.
fn traces(sources: &Sources, id: Option<&str>, hours: i64) -> String {
    let paths = &sources.paths;
    match id {
        Some(id) if id.starts_with("a-") => return activation(sources, Some(id)),
        Some(id) if id.starts_with("t-") => {
            return one_task(sources, id, "summary", &[]).unwrap_or_else(|error| error);
        }
        _ => {}
    }
    let since = chrono::Utc::now().timestamp_millis() - hours * 3_600_000;
    let turns = crate::chat::read_turns(paths);
    let decisions = DecisionJournal::new(paths).load();
    let lines = crate::principal::activation_lines(paths);
    let chain = |turn: &crate::chat::TurnRecord, deep: bool| -> String {
        let said = turn
            .user_text
            .as_deref()
            .map(|text| one_line(text, 100))
            .or_else(|| turn.stimulus.as_ref().map(|s| format!("(Principal) {}", one_line(&s.headline, 100))))
            .unwrap_or_default();
        let mut text = format!(
            "- {} {} [{}] \"{said}\": first reply in {} ms, turn {} ms",
            turn.at.get(..19).unwrap_or_default(),
            turn.turn_id,
            turn.origin,
            turn.ttft_ms,
            turn.duration_ms
        );
        let follows: Vec<&crate::chat::TurnRecord> =
            turns.iter().filter(|other| other.parent_turn_id.as_deref() == Some(turn.turn_id.as_str())).collect();
        let mut activations: Vec<String> = turn.signals_fired.iter().map(|s| s.activation_id.clone()).collect();
        for lookup in &follows {
            let _ = write!(
                text,
                "\n  lookup {}: {} read(s){}, {} ms",
                lookup.turn_id,
                lookup.tool_calls.len(),
                if lookup.tool_calls.iter().any(|call| call.is_error) { " (some failed)" } else { "" },
                lookup.duration_ms
            );
            if deep {
                let _ = write!(text, "\n    replied: {}", one_line(&lookup.reply_text, 300));
            }
            activations.extend(lookup.signals_fired.iter().map(|s| s.activation_id.clone()));
        }
        if deep {
            let _ = write!(text, "\n  replied: {}", one_line(&turn.reply_text, 300));
        }
        for activation in activations {
            let state = lines
                .iter()
                .rev()
                .find(|line| line.id == activation)
                .map(|line| line.state.clone())
                .unwrap_or_else(|| "queued".into());
            let _ = write!(text, "\n  -> Principal {activation} ({state})");
            for d in decisions.iter().filter(|d| d.activation_id == activation) {
                let _ = write!(text, ": {} [{}]", one_line(&d.summary, if deep { 400 } else { 140 }), d.disposition);
                if !d.tasks_touched.is_empty() {
                    let _ = write!(text, "\n     tasks: {}", d.tasks_touched.join(", "));
                }
            }
        }
        text
    };
    if let Some(id) = id {
        return match turns.iter().find(|turn| turn.turn_id == id) {
            Some(turn) => {
                // A lookup's trace is its first reply's.
                let root = turn
                    .parent_turn_id
                    .as_deref()
                    .and_then(|parent| turns.iter().find(|other| other.turn_id == parent))
                    .unwrap_or(turn);
                format!("## Trace of {}\n{}", root.turn_id, chain(root, true))
            }
            None => format!("No chat turn {id} is logged."),
        };
    }
    let roots: Vec<String> = turns
        .iter()
        .rev()
        .filter(|turn| turn.origin != "chatLookup" && ms_of(&turn.at).is_some_and(|at| at >= since))
        .take(15)
        .map(|turn| chain(turn, false))
        .collect();
    if roots.is_empty() {
        return format!("No requests in the last {hours} hour(s).");
    }
    format!("## Recent requests, newest first (last {hours} hour(s))\n{}", roots.join("\n"))
}

/// The models and thinking levels in use, prompts the user changed, devices and their coding
/// agents, schedules, and the default runner.
fn config(sources: &Sources) -> String {
    let settings = crate::config::Settings::load(&sources.paths, &sources.cwd).unwrap_or_default();
    let value = serde_json::to_value(&settings).unwrap_or(Value::Null);
    let mut text = "## Models".to_string();
    for slot in crate::live_settings::MODEL_SLOTS {
        let model = match crate::live_settings::value_at(&value, slot.key) {
            Value::String(model) if !model.is_empty() => model.clone(),
            _ => slot.fallback.map(|fallback| format!("({fallback})")).unwrap_or_else(|| "(not set)".into()),
        };
        let thinking = slot
            .thinking
            .and_then(|key| crate::live_settings::value_at(&value, key).as_str().map(str::to_string))
            .map(|level| format!(", thinking {level}"))
            .unwrap_or_default();
        let _ = write!(text, "\n- {} ({}): {model}{thinking}", slot.title, slot.key);
    }
    let book = crate::prompt_book::PromptBook::new(&sources.paths);
    let changed = book.overridden();
    let broken = book.validate_all();
    let _ = write!(
        text,
        "\n\n## Prompts\nChanged by the user: {}",
        if changed.is_empty() { "none".into() } else { changed.join(", ") }
    );
    for (name, error) in broken {
        let _ = write!(text, "\n- {name}: the user's version is not used ({})", one_line(&error, 160));
    }
    let devices = sources.place.devices();
    text.push_str("\n\n## Devices");
    if devices.is_empty() {
        text.push_str("\nOnly this computer.");
    }
    for device in devices {
        let agents: Vec<String> = device.harnesses.iter().filter(|h| h.available).map(|h| h.name.clone()).collect();
        let _ = write!(
            text,
            "\n- {} ({}, {}){}{}",
            device.name,
            device.kind,
            if device.connected { "connected" } else { "not connected" },
            if device.system.is_empty() { String::new() } else { format!(", {}", device.system) },
            if agents.is_empty() { String::new() } else { format!(", coding agents: {}", agents.join(", ")) }
        );
    }
    let schedules = crate::schedule::ScheduleStore::new(sources.paths.schedules()).active().len();
    let runner = serde_json::to_value(&settings.tasks.default_runner).unwrap_or(Value::Null);
    let _ = write!(
        text,
        "\n\n## Work\nActive schedules: {schedules}\nTasks go to: {}",
        runner.as_str().map(str::to_string).unwrap_or_else(|| runner.to_string())
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spending_reads_as_cache_share() {
        let mut spent = Spent::default();
        spent.add(100, 300, 0, 20, 0.01);
        assert!(spent.line("Chat").contains("400 in (300 cached, 75% from cache"), "{}", spent.line("Chat"));
    }
}
