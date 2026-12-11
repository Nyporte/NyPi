//! `nypi`: the NyPi command-line agent. What it takes is `cli.rs`, the hub's own commands are
//! `admin.rs`, and where everything else runs is `dispatch.rs`; here the process starts and ends.

mod acp;
mod admin;
#[cfg(test)]
mod admin_tests;
mod board;
mod cli;
mod client;
mod conversation;
mod dispatch;
mod eval;
mod goals;
mod machine;
mod mcp_bridge;
mod memory;
mod node;
mod portrait;
mod reflections;
mod release;
mod render;
mod review;
mod run_once;
mod secrets;
mod specialists;
mod supervisor;
mod tasks;
mod trace;
mod trust;
mod tui;
mod update;
#[cfg(test)]
mod update_tests;

use clap::Parser as _;
use nypi_core::config::Paths;
// The hub's modules, named here as the rest of this crate names them.

use nypi_hub::{commands, daemon, notify, rpc, scheduler, watchdog};

/// Set once at startup when nobody is watching this process (`--unattended`).
static UNATTENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn unattended() -> bool {
    UNATTENDED.load(std::sync::atomic::Ordering::Relaxed)
}

fn main() -> anyhow::Result<()> {
    let cli = cli::Cli::parse();
    UNATTENDED.store(cli.common.unattended, std::sync::atomic::Ordering::Relaxed);
    // Best effort: a home that cannot be made or closed is reported by the first write to it.
    let _ = Paths::discover().secure_home();
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let result = runtime.block_on(dispatch::run(cli));
    if let (true, Err(error)) = (unattended(), &result) {
        runtime.block_on(report_unattended_failure(error));
    }
    std::process::exit(result?);
}

/// The settings at `cwd`, with the env files they name read (decision D76): what a command
/// that sends a notice or calls a model needs first. One place, so no command forgets the keys.
pub(crate) fn settings_with_keys(paths: &Paths, cwd: &std::path::Path) -> anyhow::Result<nypi_core::config::Settings> {
    let settings = nypi_core::config::Settings::load(paths, cwd)?;
    settings.use_env_files(paths);
    Ok(settings)
}

/// What a command that goes on when the settings do not read says of them (decision D156), as
/// `KeptSettings::now` words it.
pub(crate) fn warn(why: &str) {
    nypi_hub::errln!("warning: {why}");
}

/// An unattended run that could not start or finish has nobody to read its error (principle
/// B6): it goes to the outbox and the channels, with whatever settings can still be read.
async fn report_unattended_failure(error: &anyhow::Error) {
    let paths = Paths::discover();
    let cwd = std::env::current_dir().unwrap_or_else(|_| paths.home.clone());
    let settings = nypi_core::config::KeptSettings::new(&paths, &cwd).now(warn);
    settings.use_env_files(&paths);
    // The arguments name a task or a schedule by id; a prompt is never among them.
    let what: Vec<String> = std::env::args().skip(1).filter(|a| a != "--unattended").collect();
    let text = format!("Failed: a background run could not finish (nypi {}): {error:#}.", what.join(" "));
    let notifier = notify::Notifier::from_settings(&settings, &paths, &cwd, true);
    let level = nypi_core::inspector::AlertLevel::Error;
    let notice = notify::Notice { source: "run", level, text: &text, task: None, shown_in: None };
    notify::post(&paths, notifier.as_ref(), notice).await;
}
