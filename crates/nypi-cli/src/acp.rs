//! `nypi acp`: the coding agents that carry out tasks over the Agent Client Protocol (decision
//! D109). `list` shows them as the settings set them up; `check` starts one as a task would and
//! says whether it still works as NyPi uses it, which is worth running after the agent updates.

use std::path::Path;

use nypi_core::config::{Paths, Settings, WorkerRunner};

pub fn list(paths: &Paths, cwd: &Path) -> anyhow::Result<()> {
    let settings = Settings::load(paths, cwd)?;
    let tasks = &settings.tasks;
    // Show the same resolved order the task pool uses, including older single-runner settings.
    let order = tasks.order(&WorkerRunner::Auto).expect("auto selects the full order");
    println!("Tasks go to: {}", order.iter().map(WorkerRunner::name).collect::<Vec<_>>().join(" → "));
    for name in tasks.acp_agent_names() {
        let Some(agent) = tasks.acp_agent(&name) else { continue };
        let found = nypi_core::acp_worker::resolve_binary(&agent.binary)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "not found".into());
        let state = if agent.enabled { "on" } else { "off" };
        println!("  {name}: {state}, {} {} ({found})", agent.binary, agent.args.join(" "));
    }
    // What the hub's other devices host, as each last said (decision D110).
    let register = nypi_hub::nodes::read_register(paths);
    let remote: Vec<String> = register
        .values()
        .filter(|known| !known.report.harnesses.is_empty())
        .map(|known| {
            let hosts: Vec<String> = known
                .report
                .harnesses
                .iter()
                .map(|h| if h.available { h.name.clone() } else { format!("{} (cannot start)", h.name) })
                .collect();
            let state = if known.connected { "connected" } else { "away" };
            format!("  {} ({state}): {}", known.report.identity.name, hosts.join(", "))
        })
        .collect();
    if !remote.is_empty() {
        println!("On other devices:");
        for line in remote {
            println!("{line}");
        }
    }
    let fabric = &tasks.fabric;
    println!(
        "Fabric MCP: {}",
        if fabric.enabled {
            format!(
                "on (devices {}, vault reads {}, http requests {})",
                on(fabric.allow_devices),
                on(fabric.allow_vault_read),
                on(fabric.allow_http_request)
            )
        } else {
            "off".into()
        }
    );
    Ok(())
}

pub async fn check(paths: &Paths, cwd: &Path, agent: Option<String>, full: bool) -> anyhow::Result<()> {
    let settings = Settings::load(paths, cwd)?;
    let name = agent.unwrap_or_else(|| match &settings.tasks.default_executor() {
        WorkerRunner::Acp(agent) => agent.clone(),
        _ => "agy".into(),
    });
    let Some(profile) = settings.tasks.acp_agent(&name) else {
        anyhow::bail!("no ACP agent is named {name}; the agents: {}", settings.tasks.acp_agent_names().join(", "));
    };
    let checked = check_profile(paths, &settings, &name, profile, full).await;
    let report = match checked {
        Ok(report) => report,
        Err(error) => {
            nypi_core::acp_worker::HarnessCheck::record(paths, name, false, None)?;
            return Err(error);
        }
    };
    let failed = report.lines.iter().filter(|line| !line.ok).count();
    nypi_core::acp_worker::HarnessCheck::observed(
        paths,
        name.clone(),
        failed == 0,
        report.signed_in,
        report.unavailable,
    )?;
    let scrubber = nypi_core::shared::live_scrubber(&paths.home);
    for line in report.lines {
        println!("  {} {}", if line.ok { "ok  " } else { "FAIL" }, scrubber.scrub(&line.text));
    }
    if failed > 0 {
        anyhow::bail!("{failed} check(s) failed for {name}; see the harness status and executor order in Settings");
    }
    println!("{name} works as NyPi uses it.");
    Ok(())
}

async fn check_profile(
    paths: &Paths,
    settings: &Settings,
    name: &str,
    profile: &nypi_core::config::AcpAgentSettings,
    full: bool,
) -> anyhow::Result<nypi_core::acp_worker::CheckReport> {
    if !profile.enabled {
        anyhow::bail!("the coding harness {name} is disabled");
    }
    let protected = nypi_core::protected::Protected::new(paths, &settings.env_files);
    // In a folder of its own, so a check never touches the user's work.
    let scratch = tempfile::Builder::new().prefix("nypi-acp-check-").tempdir()?;
    let folder = scratch.path().to_path_buf();
    let (sandbox, _) = nypi_core::sandbox::Sandbox::detect(&settings.sandbox, &protected);
    let sandbox = sandbox.in_folder(&folder);
    let own_keys = nypi_core::device::LocalHarnessHost::new(paths.clone()).own_keys();
    let launch = nypi_core::acp_worker::launch(nypi_core::acp_worker::LaunchInputs {
        agent: name,
        settings: profile,
        sandbox: &sandbox,
        cwd: folder.clone(),
        role: nypi_core::acp_worker::LaunchRole::Check,
        own_keys: &own_keys,
        approval: settings.approval.mode,
        sandbox_mode: settings.sandbox.mode,
    })
    .await
    .map_err(|error| anyhow::anyhow!(error))?;
    println!("Checking {name} ({}){}", profile.binary, if full { ", with a refused write" } else { "" });
    let fabric = settings.tasks.fabric.enabled.then_some(profile.mcp_transport);
    Ok(nypi_core::acp_worker::check(name, launch, std::sync::Arc::new(nypi_core::acp::connect), full, fabric).await)
}

fn on(yes: bool) -> &'static str {
    if yes { "on" } else { "off" }
}
