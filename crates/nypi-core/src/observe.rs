//! What chat's lookups read of NyPi itself (decision D114): `inspect_task`, the work under
//! way and done (the pool, the ledger, a task's report, notes, evidence manifest, and steps),
//! and `inspect_system`, NyPi's own state (the Principal's activations, health and alerts,
//! spending and cache use, the causal chains between the planes, and the live settings).
//!
//! Only reading, and only what the planes already keep: the ledger, the activations' logs, the
//! decision journal, chat's turns, the audit log, the outbox, and the settings files. Health,
//! spending, and traces are the read model's (decision D121, `read_model`), the same the board
//! shows, read through the `ReadCache` the conversation holds. Disk is read off the async
//! threads, the audit log only for the days asked about, and everything returned goes through
//! the `LiveScrubber`, so a secret's value never reaches chat; secrets are named by their
//! `cred://` handles only. Nothing here depends on the hub or the board.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use nypi_agent::{ExecutionMode, Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use serde_json::{Value, json};

use crate::config::Paths;
use crate::ledger::{self, Ledger, Standing, TaskId, TaskState};
use crate::principal::{ActivationEvent, DecisionJournal, PrincipalHandle};
use crate::read_model::{Economics, Health, Plane, ReadCache, Tally};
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
    pub vault: Option<Arc<nypi_vault::store::VaultStore>>,
    pub place: Arc<crate::place::Place>,
    pub paths: Paths,
    /// The folder whose `.nypi/settings.json` counts with the user's.
    pub cwd: PathBuf,
    /// What the read model keeps between lookups (decision D121): the conversation's own.
    pub reads: Arc<ReadCache>,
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
                task.standing(ledger::process_alive).label(),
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

/// One task, by its id: the same in the pool and the ledger (decision D129).
fn one_task(sources: &Sources, task: &str, section: &str, refs: &[String]) -> Result<String, String> {
    let ledger = Ledger::new(sources.paths.ledger());
    let id = TaskId(task.trim().to_string());
    let Some(record) = ledger.get(&id) else {
        return Err(format!("No task {task} in the ledger: inspect_task without task_id lists them."));
    };
    let standing = record.standing(ledger::process_alive);
    let done = record.state == TaskState::Done;
    let dossier = || {
        crate::evidence::dossier(
            &sources.reads,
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
                None => format!("Task {id} has no report yet ({}).", standing.label()),
            }
        }
        "findings" => match dossier().findings {
            Some(findings) => format!("## findings.md of {id}\n{findings}"),
            None => format!("Task {id} keeps no findings.md (it has no workspace, or wrote none)."),
        },
        "evidence" => dossier().manifest,
        "steps" => match crate::evidence::task_steps(&sources.reads, &sources.paths, &id) {
            Some(steps) => crate::evidence::inspect(&steps.steps, refs),
            None => format!("The session of task {id} cannot be read."),
        },
        _ => {
            let mut text = format!(
                "## Task {id}\nState: {} (last heard of {})\nWhat it was asked: {}",
                standing.label(),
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
            if let Some(doing) = sources.pool.doing(&id.0) {
                let _ = write!(text, "\n\n## Now\n{doing}");
            }
            if let Some(steps) = crate::evidence::task_steps(&sources.reads, &sources.paths, &id) {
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
                        "description": "activation (the Principal's stack, recent activations and decisions, or one activation step by step with id), health (approvals waiting, recent alerts, interrupted, stalled, blocked, or failed tasks, notices not yet seen, the Global Duty Review and its reviews today, retries and errors), economics (tokens, cache use, cost, and chat's time to first reply, by plane and model), traces (recent requests through chat, the Principal, and the tasks, or one with id), config (the models and thinking levels in use, prompts the user changed, devices and their coding agents, schedules)"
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
            "economics" => Ok(spending(&sources.reads, &sources.paths, hours)),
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
        let story = match crate::principal::read_activation(paths, id) {
            Ok(story) => story,
            Err(error) => return format!("Could not read activation {id}: {error}"),
        };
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
        ActivationEvent::Created { at, priority, topic, trigger, .. } => {
            format!("{} created [{}] {} ({})", time(at), priority.label(), one_line(topic, 120), trigger.kind())
        }
        ActivationEvent::JoinedTo { at, parent } => format!("{} joined {parent}", time(at)),
        ActivationEvent::Dispatching { at, tool, .. } => format!("{} dispatching {tool}", time(at)),
        ActivationEvent::Started { at, .. } => format!("{} started", time(at)),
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

/// Approvals, alerts, tasks in trouble, unseen notices, the Global Duty Review's switch and its
/// reviews today, and the audit log's counts for the window.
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
        .filter(|task| ms_of(&task.heartbeat_at).is_some_and(|at| at >= since))
        .map(|task| (task.standing(ledger::process_alive), task))
        .filter(|(standing, _)| {
            matches!(
                standing,
                Standing::Interrupted
                    | Standing::Recorded(TaskState::Stalled | TaskState::BlockedOnUser | TaskState::Failed)
            )
        })
        .map(|(standing, task)| format!("- {} {}: {}", task.id, standing.label(), one_line(&task.goal, 120)))
        .collect();
    let _ = write!(
        text,
        "\n\nTasks interrupted, stalled, blocked, or failed: {}",
        if troubled.is_empty() { "none".into() } else { format!("\n{}", troubled.join("\n")) }
    );
    let unseen = crate::outbox::Outbox::new(sources.paths.outbox()).open().len();
    let _ = write!(text, "\n\nNotices not yet seen by the user: {unseen}");
    match crate::config::Settings::load(&sources.paths, &sources.cwd) {
        // Said as what it is, never left out (decision D156).
        Err(error) => drop(write!(text, "\n\nSettings: {error}")),
        Ok(settings) => {
            let _ = write!(text, "\n\nThe Principal runs on: {}", sources.principal.describe_runner(&settings));
            let (reviews, tokens) =
                crate::review_log::PassLog::new(sources.paths.dmn_passes()).today(chrono::Utc::now());
            let _ = write!(
                text,
                "\n\nGlobal Duty Review: {} ({}); today: {reviews} review(s), {tokens} token(s)",
                if settings.global_review.enabled { "on" } else { "off" },
                crate::global_review::cadence(),
            );
        }
    }
    let now = chrono::Utc::now().timestamp_millis();
    let health = match Health::over(&sources.reads, &sources.paths, now, since) {
        Ok(value) => value,
        Err(error) => return format!("Could not read audit data: {error}"),
    };
    let _ = write!(
        text,
        "\n\nFrom the audit log: {} retry notice(s), {} error alert(s); the approval reviewer let {} call(s) run \
         and passed {} to the user; {} fabric call(s), {} failed",
        health.retry_notices,
        health.alert_errors,
        health.guardian_auto_approved,
        health.guardian_escalated,
        health.fabric_calls,
        health.fabric_errors
    );
    text
}

/// A plane's or a model's spending in a line: its prompt tokens split by cache use, with the
/// read model's one cache hit rate.
fn spent_line(name: &str, tally: &Tally) -> String {
    let usage = &tally.usage;
    let hit = usage.cache_hit_pct().unwrap_or(0.0);
    format!(
        "- {name}: {} call(s), {} in ({} cached, {hit:.0}% from cache, {} written), {} out, ${:.4}",
        tally.calls,
        usage.prompt_tokens(),
        usage.cache_read_tokens,
        usage.cache_write_tokens,
        usage.output_tokens,
        usage.cost
    )
}

/// What the planes spent in the last `hours`, by plane and by model, and chat's time to first
/// reply (`inspect_system`'s economics): the read model's economics, the same the board counts.
pub fn spending(reads: &ReadCache, paths: &Paths, hours: i64) -> String {
    let now = chrono::Utc::now().timestamp_millis();
    let spent = match Economics::over(reads, paths, now - hours * 3_600_000, now + 1) {
        Ok(value) => value,
        Err(error) => return format!("Could not read audit data: {error}"),
    };
    let mut text = format!("## Spending over the last {hours} hour(s)\nBy plane:");
    for plane in Plane::ALL {
        if let Some(tally) = spent.planes.get(&plane) {
            let _ = write!(text, "\n{}", spent_line(plane.title(), tally));
        }
    }
    if spent.planes.is_empty() {
        text.push_str("\n(nothing spent)");
    } else {
        let _ = write!(text, "\n{}", spent_line("All planes", &spent.total));
    }
    text.push_str("\n\nBy model:");
    for (name, tally) in &spent.models {
        let _ = write!(text, "\n{}", spent_line(name, tally));
    }
    let ttft = &spent.first_reply_ms;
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
    let lookups = &spent.lookup_ms;
    if let (Some(median), Some(max)) = (lookups.get(lookups.len() / 2), lookups.last()) {
        let _ = write!(
            text,
            "\nChat's lookups (to first word): median {median} ms, slowest {max} ms, over {} lookup(s)",
            lookups.len()
        );
    }
    text
}

/// Recent requests through the planes, or the one a turn, an activation, or a task is in, in
/// depth: the read model's causal traces (decision D121), the same the board draws.
fn traces(sources: &Sources, id: Option<&str>, hours: i64) -> String {
    let since = chrono::Utc::now().timestamp_millis() - hours * 3_600_000;
    let described = crate::read_model::traces::describe(&sources.reads, &sources.paths, id, since, 15);
    match (id, described) {
        (Some(_), Ok(text)) => text,
        (None, Ok(text)) => format!("## Recent requests, newest first (last {hours} hour(s))\n{text}"),
        (_, Err(error)) => error,
    }
}

/// The models and thinking levels in use, prompts the user changed, devices and their coding
/// agents, schedules, and the default runner.
fn config(sources: &Sources) -> String {
    // What a file that does not read sets is not known: said, never shown as the defaults (D156).
    let settings = match crate::config::Settings::load(&sources.paths, &sources.cwd) {
        Ok(settings) => settings,
        Err(error) => return format!("## Settings\n{error}: what they set is not known until it reads."),
    };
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
    let principal = &settings.principal;
    let goes_to = principal.runner_for(&settings.tasks).unwrap_or_else(|| "NyPi's own loop".into());
    let _ = write!(
        text,
        "\nThe Principal runs on: {goes_to} (principal.runner {}){}; when it fails: {}",
        principal.runner.name(),
        principal.acp_model.as_deref().map(|model| format!(", its model {model}")).unwrap_or_default(),
        match principal.fallback_to_native {
            true => format!(
                "NyPi's own loop takes over on principal.model, and the agent is left alone for {} s or longer",
                principal.fallback_cooldown_seconds
            ),
            false => "the activation fails (principal.fallbackToNative is off)".into(),
        }
    );
    // What it and each task run on now, beside what the settings say (decision D144).
    let _ = write!(text, "\nThe Principal now: {}", sources.principal.describe_runner(&settings));
    let carried: Vec<String> = sources
        .pool
        .views()
        .into_iter()
        .map(|view| format!("- {} ({}): {}", view.task, view.name, view.runs_on.as_deref().unwrap_or("not known yet")))
        .collect();
    if !carried.is_empty() {
        let _ = write!(text, "\nWhat the tasks in the pool run on:\n{}", carried.join("\n"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_model::Usage;

    #[test]
    fn spending_reads_as_cache_share() {
        let tally = Tally {
            calls: 1,
            usage: Usage {
                input_tokens: 100,
                cache_read_tokens: 300,
                output_tokens: 20,
                cost: 0.01,
                ..Usage::default()
            },
        };
        assert!(
            spent_line("Chat", &tally).contains("400 in (300 cached, 75% from cache"),
            "{}",
            spent_line("Chat", &tally)
        );
        let written = Tally { usage: Usage { cache_write_tokens: 400, ..tally.usage }, ..tally };
        assert!(spent_line("Chat", &written).contains("800 in (300 cached, 38% from cache, 400 written)"));
    }
}
