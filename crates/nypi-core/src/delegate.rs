//! The `delegate` tool (principle B2, docs/architecture.md §4.5): the agent hands a task to a
//! specialist and gets its report back, to review before reporting it. Each delegation is a
//! child task in the ledger. A specialist runs as a nested runtime, a thread of its own on the
//! hub's pulse bus, whose approval requests go to the same person as the delegating agent's.
//! Specialists cannot delegate further, so delegation is one level deep.
//!
//! A delegation is one call that waits for the report (decision D129). Work that should run
//! beside other work, or several ways to one answer at once, is the Principal's to start as
//! tasks of the pool, where it is tracked, steered, and reviewed; a task the Principal starts may
//! itself be a specialist's (`TaskBrief::specialist`). A delegation works where the delegating
//! run does: at the run's focus, on another device too, through the same tools.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nypi_agent::{AgentEvent, Tool, ToolContext, ToolOutput};
use nypi_ai::{Model, StreamFn, ToolDefinition};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::Paths;
use crate::inspector::{Alert, Inspector, call_summary};
use crate::ledger::TaskId;
use crate::pulse::PulseBus;
use crate::runtime::{Job, RunRequest, Runtime, RuntimeEvent};
use crate::specialist::Specialist;
use crate::status::{RunStatus, StatusKind};

/// Tool calls listed in the report, newest last.
const ACTIVITY_LINES: usize = 12;

pub struct DelegateTool {
    pub(crate) paths: Paths,
    pub(crate) cwd: PathBuf,
    /// The roster, shared with the runtime, which reloads it when the folder's profiles change.
    pub(crate) specialists: Arc<std::sync::RwLock<Vec<Specialist>>>,
    /// The delegating runtime's current task: the parent of each delegation.
    pub(crate) task: Arc<Mutex<Option<TaskId>>>,
    pub(crate) inspector: Arc<Inspector>,
    /// Passed on to native specialists (tests use a scripted stream).
    pub(crate) stream_fn: Option<StreamFn>,
    pub(crate) extra_model: Option<Model>,
    /// The model a specialist without one of its own works on: the delegating runtime's.
    pub(crate) model: String,
    /// The delegating thread's handle on the hub's bus.
    pub(crate) bus: PulseBus,
    /// The delegating runtime's place, when it is routed: a delegation works at its run's focus.
    pub(crate) place: Option<Arc<crate::place::Place>>,
    /// What the delegating runtime stands on, handed to the specialist's as `beside` hands it
    /// to a task's: the models it knows (one catalog, not a second read of it), the settings
    /// files as they are now, the coding harnesses this computer hosts, and the hub's flag for
    /// a move.
    pub(crate) registry: nypi_ai::ModelRegistry,
    pub(crate) live_settings: Arc<crate::live_settings::LiveSettings>,
    pub(crate) harness_host: Option<Arc<dyn nypi_node::HarnessHost>>,
    pub(crate) handing_over: Arc<Mutex<crate::runtime::HandingOver>>,
    /// The specialist's runtime goes with the call: its reflections are the delegating one's to
    /// wait for and tell (decision D134).
    pub(crate) reflections: crate::reflection::Reflections,
}

#[async_trait]
impl Tool for DelegateTool {
    fn definition(&self) -> ToolDefinition {
        let specialists = self.specialists.read().unwrap();
        let names: Vec<&str> = specialists.iter().map(|s| s.name.as_str()).collect();
        let roster: Vec<String> =
            specialists.iter().map(|s| format!("{}: {}", s.name, s.profile.description)).collect();
        let properties = json!({
            "specialist": { "type": "string", "enum": names },
            "task": { "type": "string", "description": "Complete, self-contained instruction" },
            "cwd": { "type": "string", "description": "Working directory for the specialist (default: yours)" }
        });
        ToolDefinition {
            name: "delegate".into(),
            description: format!(
                "Hand a task to a specialist and wait for its report. Professional work in a specialist's domain goes to that specialist. It does not see this \
                 conversation: give a complete, self-contained task with the goal, constraints, files, and what done \
                 means. You stay accountable: review its report before you report it. A small change you already \
                 understand (about 20 lines or fewer in one or two files, nothing left to design or investigate) is \
                 faster done yourself: a delegation takes minutes. Specialists: {}",
                roster.join("; ")
            ),
            parameters: json!({ "type": "object", "properties": properties }),
        }
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let name = args["specialist"].as_str().unwrap_or_default();
        let task = args["task"].as_str().map(str::trim).unwrap_or_default();
        let work = match self.work(name, task, &args, ctx.focus.clone()) {
            Ok(work) => work,
            Err(error) => return Ok(ToolOutput::error(error)),
        };
        let mut activity: Vec<String> = Vec::new();
        Ok(match work.run(&ctx.cancel, &ctx, &mut activity).await {
            Ok(report) => render(name, &report, &activity),
            Err(error) => ToolOutput::error(format!("Delegation to {name} failed: {error:#}")),
        })
    }
}

impl DelegateTool {
    /// One delegation of `task` to the specialist `name`, ready to run where the delegating run
    /// works (at `focus`), or why it cannot be.
    fn work(&self, name: &str, task: &str, args: &Value, focus: Option<crate::place::Focus>) -> Result<Work, String> {
        let found = self.specialists.read().unwrap().iter().find(|s| s.name == name).cloned();
        let Some(specialist) = found else {
            let specialists = self.specialists.read().unwrap();
            let names: Vec<&str> = specialists.iter().map(|s| s.name.as_str()).collect();
            return Err(format!("No specialist named {name:?}. Available: {}", names.join(", ")));
        };
        if task.is_empty() {
            return Err("`task` must be a complete instruction for the specialist".into());
        }
        let focus = self.place.as_ref().and_then(|place| place.focus_of(focus));
        // Where the run works, when that is a folder of this computer other than the runtime's own.
        let here = match &focus {
            Some(crate::place::Focus { device: None, folder }) => PathBuf::from(folder),
            _ => self.cwd.clone(),
        };
        let cwd = match args["cwd"].as_str().filter(|c| !c.trim().is_empty()) {
            // Resolved as the guard resolved it, then followed through symlinks, so the
            // specialist starts in the folder that was checked.
            Some(dir) => crate::protected::real_path(&crate::tools::resolve_path(&here, dir)),
            None => here,
        };
        if !cwd.is_dir() {
            return Err(format!("{} is not a directory", cwd.display()));
        }
        Ok(Work {
            paths: self.paths.clone(),
            specialist,
            cwd,
            task: task.to_string(),
            parent: self.task.lock().unwrap().clone(),
            inspector: self.inspector.clone(),
            stream_fn: self.stream_fn.clone(),
            extra_model: self.extra_model.clone(),
            model: self.model.clone(),
            bus: self.bus.clone(),
            devices: self.place.as_ref().and_then(|place| place.lookup()),
            focus,
            registry: self.registry.clone(),
            live_settings: self.live_settings.clone(),
            harness_host: self.harness_host.clone(),
            handing_over: self.handing_over.lock().unwrap().clone(),
            reflections: self.reflections.clone(),
        })
    }
}

/// One delegation, with everything it needs to run apart from the call that started it.
struct Work {
    paths: Paths,
    specialist: Specialist,
    cwd: PathBuf,
    task: String,
    parent: Option<TaskId>,
    inspector: Arc<Inspector>,
    stream_fn: Option<StreamFn>,
    extra_model: Option<Model>,
    model: String,
    bus: PulseBus,
    /// How the delegating run reaches the hub's devices, and where it works (decision D83).
    devices: Option<Arc<dyn crate::place::DeviceLookup>>,
    focus: Option<crate::place::Focus>,
    registry: nypi_ai::ModelRegistry,
    live_settings: Arc<crate::live_settings::LiveSettings>,
    harness_host: Option<Arc<dyn nypi_node::HarnessHost>>,
    handing_over: crate::runtime::HandingOver,
    reflections: crate::reflection::Reflections,
}

struct Report {
    task: TaskId,
    status: RunStatus,
    answer: String,
    /// The specialist's own citations, already renamed (`[analyst:t2] read notes.md`).
    sources: Vec<String>,
}

impl Work {
    /// Run the specialist to its report. `ctx` is the waiting call, shown the progress.
    async fn run(
        &self,
        cancel: &CancellationToken,
        ctx: &ToolContext,
        activity: &mut Vec<String>,
    ) -> anyhow::Result<Report> {
        let specialist = &self.specialist;
        let mut options = specialist.native_options(&self.cwd, self.parent.clone())?;
        options.model = options.model.or_else(|| Some(self.model.clone()));
        options.paths = Some(self.paths.clone());
        options.stream_fn = self.stream_fn.clone();
        options.extra_model = self.extra_model.clone();
        // A thread of its own on the hub's bus, so its pulses are in the same sequence as everyone's.
        options.pulses = Some(self.bus.root().scoped(&format!("delegate:{}", self.cwd.display())));
        // It works where the delegating run works, on another device too, through the same tools.
        options.devices = self.devices.clone();
        options.registry = Some(self.registry.clone());
        options.live_settings = Some(self.live_settings.clone());
        options.harness_host = self.harness_host.clone();
        options.handing_over = Some(self.handing_over.clone());
        options.reflections = Some(self.reflections.clone());
        let mut runtime = Runtime::new(options)?;
        runtime.set_task_owner(&specialist.name);
        runtime.set_channel("delegate");
        // The person who answers the delegating agent's approvals answers the specialist's too.
        if let Some(approver) = self.inspector.approver() {
            runtime.inspector().set_approver(approver);
        }
        let mut alerts = runtime.take_alerts();
        let (tx, mut rx) = mpsc::unbounded_channel::<RuntimeEvent>();
        let handle = runtime.handle();
        // It works where the delegating run works (decision D83).
        let (job, request) =
            (Job::Prompt(self.task.clone()), RunRequest { focus: self.focus.clone(), ..Default::default() });
        let run = runtime.run_job(&job, request, &tx);
        tokio::pin!(run);
        let mut aborted = false;
        let outcome = loop {
            tokio::select! {
                outcome = &mut run => break outcome,
                Some(event) = rx.recv() => {
                    match &event {
                        RuntimeEvent::Agent { event: AgentEvent::ToolExecutionStart { tool_name, arguments, .. } } => {
                            let line = format!("{tool_name} {}", call_summary(tool_name, arguments));
                            progress(ctx, &specialist.name, &line, activity);
                        }
                        RuntimeEvent::Agent { event: AgentEvent::ToolExecutionEnd { output, .. } } if output.is_error => {
                            if let Some(last) = activity.last_mut() {
                                last.push_str(" (failed)");
                            }
                        }
                        _ => {}
                    }
                }
                Some(alert) = recv(&mut alerts) => {
                    self.inspector.alert(Alert::new(alert.level, format!("{}: {}", specialist.name, alert.message)));
                }
                _ = cancel.cancelled(), if !aborted => {
                    aborted = true;
                    handle.abort();
                }
            }
        }?;
        let id = outcome.task.clone().unwrap_or_else(|| TaskId("-".into()));
        let scrubber = crate::shared::live_scrubber(&self.paths.home);
        if let Err(error) = specialist.record_experience(&id, &outcome.status, &scrubber) {
            self.inspector.alert(Alert::new(
                crate::inspector::AlertLevel::Warning,
                format!("{}: could not update the experience log: {error}", specialist.name),
            ));
        }
        // Its references are its own session's; renamed, they cannot pass for the delegating agent's.
        let sources = outcome
            .citations
            .cited
            .iter()
            .filter_map(|c| match c {
                crate::citations::Citation::Tool { source } => Some(format!(
                    "[{}:{}] {} {}{}",
                    specialist.name,
                    source.reference,
                    source.tool,
                    source
                        .summary
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(120)
                        .collect::<String>(),
                    if source.is_error { " (failed)" } else { "" }
                )),
                _ => None,
            })
            .collect();
        let answer = crate::citations::namespace(&outcome.answer, &specialist.name);
        Ok(Report { task: id, status: outcome.status, answer, sources })
    }
}

async fn recv(alerts: &mut Option<mpsc::UnboundedReceiver<Alert>>) -> Option<Alert> {
    match alerts {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Show the specialist's tool calls as the delegate call's partial output, and keep them for the report.
fn progress(ctx: &ToolContext, specialist: &str, line: &str, activity: &mut Vec<String>) {
    let line: String = line.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect();
    ctx.update(ToolOutput::text(format!("{specialist}: {line}")));
    activity.push(line);
}

fn render(name: &str, report: &Report, activity: &[String]) -> ToolOutput {
    let mut output = ToolOutput::text(render_text(name, report, activity)).with_details(json!({
        "specialist": name,
        "task": report.task,
        "status": report.status,
    }));
    output.is_error = report.status.kind == StatusKind::Failed;
    output
}

fn render_text(name: &str, report: &Report, activity: &[String]) -> String {
    let mut text = format!("Specialist {name} finished task {}: {}", report.task, report.status);
    if report.status.synthesized {
        text.push_str(" (NyPi derived this status; the specialist gave none)");
    }
    if !activity.is_empty() {
        let shown = &activity[activity.len().saturating_sub(ACTIVITY_LINES)..];
        text.push_str(&format!("\nActivity ({} tool calls, latest {}):", activity.len(), shown.len()));
        for line in shown {
            text.push_str(&format!("\n- {line}"));
        }
    }
    text.push_str(&format!("\n\n--- Report from {name} ---\n{}\n--- End of report ---", report.answer.trim()));
    if !report.sources.is_empty() {
        text.push_str(&format!("\nSources cited by {name} (cite them as written):"));
        for source in &report.sources {
            text.push_str(&format!("\n- {source}"));
        }
    }
    text.push_str(
        "\n\nReview this before you report it: check the claims you can verify yourself (read changed files, rerun \
         tests or commands), and tell the user what you checked.",
    );
    text
}
