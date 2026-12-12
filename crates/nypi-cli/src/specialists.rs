//! `nypi specialists`: list, show, create, and run specialists (nypi-core/src/specialist.rs).
//! A run is print mode under the specialist's profile. An agent CLI (Codex, Claude Code) is not
//! a specialist any more (decision D129): it is a coding agent under `tasks.acpAgents`.

use std::path::Path;

use anyhow::bail;
use nypi_core::config::Paths;
use nypi_core::runtime::{Job, Runtime, RuntimeOptions};
use nypi_core::specialist;

pub fn list(paths: &Paths, cwd: &Path) -> anyhow::Result<i32> {
    let (all, errors) = specialist::load_all(paths, cwd);
    if all.is_empty() {
        nypi_hub::outln!("No specialists yet. Create one, for example:\n  nypi specialists new analyst");
    }
    for s in &all {
        nypi_hub::outln!("{:<16} {:<8} {}", s.name, "native", s.profile.description);
    }
    for error in errors {
        nypi_hub::errln!("warning: {error}");
    }
    Ok(0)
}

pub fn show(paths: &Paths, cwd: &Path, name: &str) -> anyhow::Result<i32> {
    let s = specialist::find(paths, cwd, name)?;
    nypi_hub::outln!("{} ({})", s.name, s.dir.display());
    nypi_hub::outln!("{}", serde_json::to_string_pretty(&s.profile)?);
    nypi_hub::outln!("\n{}", s.briefing());
    Ok(0)
}

pub fn new(paths: &Paths, name: &str, from: &str) -> anyhow::Result<i32> {
    if from != "native" {
        bail!("There is no {from} specialist any more: {}", specialist::EXTERNAL_RETIRED);
    }
    let dir = specialist::create(paths, name)?;
    nypi_hub::outln!("Created {}. Edit profile.json and instructions.md there, then:", dir.display());
    nypi_hub::outln!("  nypi specialists run {name} \"<task>\"");
    Ok(0)
}

pub async fn run(paths: &Paths, cwd: &Path, name: &str, task: &str, json: bool) -> anyhow::Result<i32> {
    if task.trim().is_empty() {
        bail!("Give the specialist a task: nypi specialists run {name} \"<task>\"");
    }
    let s = specialist::find(paths, cwd, name)?;
    let options = RuntimeOptions { paths: Some(paths.clone()), ..s.native_options(cwd, None) };
    let mut runtime = Runtime::new(options)?;
    for error in runtime.connect_mcp().await {
        nypi_hub::errln!("warning: {error}");
    }
    runtime.set_task_owner(&s.name);
    runtime.set_channel("specialist");
    let (code, outcome) = crate::run_once::print_run(&mut runtime, Job::Prompt(task.to_string()), json).await?;
    if let Some(id) = &outcome.task
        && outcome.clean_done()
        && let Err(error) = s.record_experience(id, 0, &outcome.status, &nypi_core::shared::live_scrubber(&paths.home))
    {
        nypi_hub::errln!("warning: could not update the experience log: {error}");
    }
    Ok(code)
}
