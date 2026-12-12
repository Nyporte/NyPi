//! Where a parsed command line runs: a command of this machine's own at once, one of the hub's
//! through `admin.rs`, and a person's words through the home's one hub (decision D153): the hub
//! running here, the hub this machine is a personal node of (decision D128), or, where neither
//! is, a hub this terminal holds while it is open. What is no conversation (`nypi rpc`, `--json`,
//! a task resumed by name) runs in a runtime of this process, the worker alone, which writes none
//! of the planes' files.

use std::io::{IsTerminal, Read};

use anyhow::Context as _;
use nypi_ai::ThinkingLevel;
use nypi_core::config::{KeptSettings, Paths};
use nypi_core::runtime::{Job, Runtime, RuntimeOptions, SessionMode};

use crate::cli::{
    AcpCommand, Cli, Command, GoalsCommand, HubAction, MemoryCommand, NodeAction, NotifyCommand, RelayAction,
    ReviewCommand, TasksCommand, TrustCommand, UpdateAction,
};
use crate::run_once::print_mode;
use crate::{
    acp, admin, board, client, commands, daemon, eval, machine, mcp_bridge, memory, node, notify, review, rpc,
    settings_with_keys, supervisor, tasks, trust, tui, unattended, update, warn,
};

/// Run what the command line asked for, and give the process its exit code.
pub(crate) async fn run(cli: Cli) -> anyhow::Result<i32> {
    let cwd = std::env::current_dir()?;
    let mut cli = cli;
    match cli.mode.as_deref() {
        None | Some("text") => {}
        Some("json") => cli.json = true,
        Some("rpc") => cli.command = Some(Command::Rpc),
        Some(other) => anyhow::bail!("Unknown mode: {other} (expected text, json, or rpc)"),
    }
    if let Some(result) = admin::route_hub_command(&cli, &cwd).await {
        return result;
    }
    match &cli.command {
        Some(Command::Memory { action: Some(MemoryCommand::Model) }) => {
            let paths = Paths::discover();
            let settings = nypi_core::config::Settings::load(&paths, &cwd)?;
            return memory::model_status(&paths, &settings);
        }
        Some(Command::McpBridge { url }) => return mcp_bridge::run(url).await,
        Some(Command::Acp { action }) => {
            let paths = Paths::discover();
            return match action {
                None | Some(AcpCommand::List) => acp::list(&paths, &cwd).map(|_| 0),
                Some(AcpCommand::Check { agent, full }) => {
                    acp::check(&paths, &cwd, agent.clone(), *full).await.map(|_| 0)
                }
            };
        }
        Some(Command::Models { filter }) => {
            let registry = nypi_ai::ModelRegistry::load(&Paths::discover().models())?;
            commands::print_models(&registry, filter.as_deref(), usize::MAX);
            return Ok(0);
        }
        Some(Command::Sessions) => {
            commands::print_sessions(&Paths::discover(), &cwd, 50);
            return Ok(0);
        }
        Some(Command::Board { link: true, .. }) => return nypi_board::print_link(&Paths::discover()),
        Some(Command::Board { local, port, new_token, .. }) => {
            let paths = Paths::discover();
            // Asked plainly while one runs (the hub's, D127): open it, rather than fail to take its
            // port (D102).
            if port.is_none()
                && !*new_token
                && !*local
                && let Some(serving) = nypi_board::running(&paths)
            {
                return nypi_board::open_running(&paths, &serving);
            }
            let port = port.unwrap_or(nypi_board::DEFAULT_PORT);
            return nypi_board::run(&paths, board::host(), *local, port, *new_token).await;
        }
        Some(Command::Eval { scenarios, as_json, three_planes, principal_model, suite, .. }) => {
            let options = eval::Options {
                model: cli.common.model.clone(),
                three_planes: *three_planes,
                chat_model: cli.common.chat_model.clone(),
                principal_model: principal_model.clone(),
                suite: suite.clone(),
            };
            return eval::run(&Paths::discover(), scenarios, options, *as_json).await;
        }
        Some(Command::WechatLogin) => {
            nypi_hub::channels::wechat::login(&Paths::discover()).await?;
            return Ok(0);
        }
        Some(Command::Notify { action: NotifyCommand::Test { text } }) => {
            let paths = Paths::discover();
            // Env files hold webhook secrets and the bot token.
            let settings = settings_with_keys(&paths, &cwd)?;
            let text = if text.is_empty() { "This is a test notice from NyPi.".to_string() } else { text.join(" ") };
            return Ok(notify::test(&settings, &paths, &cwd, &text).await);
        }
        Some(Command::Supervisor) => return supervisor::run(&Paths::discover(), &cwd).await,
        Some(Command::Status) => return machine::status(&Paths::discover()).await,
        Some(Command::Hub { action: HubAction::Up { entry, name } }) => {
            return machine::hub_up(&Paths::discover(), entry.as_deref(), name.as_deref()).await;
        }
        Some(Command::Hub { action: HubAction::Down }) => return machine::down(&Paths::discover(), "hub"),
        Some(Command::Hub { action: HubAction::Run }) => return hub_run(&cli, cwd).await,
        Some(Command::Hub { action: HubAction::Here { force, yes } }) => {
            return machine::hub_here(&Paths::discover(), *force, *yes).await;
        }
        Some(Command::Node { action: NodeAction::Up { name, code, entry } }) => {
            let paths = Paths::discover();
            return machine::node_up(&paths, name.as_deref(), code.as_deref(), entry.as_deref()).await;
        }
        Some(Command::Node { action: NodeAction::Run }) => return node::run(&Paths::discover()).await,
        Some(Command::Node { action: NodeAction::Down }) => return machine::down(&Paths::discover(), "node"),
        Some(Command::Node { action: NodeAction::Leave }) => return machine::node_leave(&Paths::discover()).await,
        Some(Command::Relay { action: RelayAction::Up { hub_key, listen } }) => {
            return machine::relay_up(&Paths::discover(), hub_key.as_deref(), listen.as_deref()).await;
        }
        Some(Command::Relay { action: RelayAction::Run }) => {
            let paths = Paths::discover();
            let settings = KeptSettings::home(&paths).now(warn);
            return nypi_mesh::relay::run(&paths, nypi_hub::mesh::relay(&settings.relay)).await;
        }
        Some(Command::Relay { action: RelayAction::Down }) => return machine::relay_down(&Paths::discover()),
        Some(Command::Update { action: Some(UpdateAction::Keygen { out }), .. }) => {
            let public = update::keygen(out)?;
            println!("The private key is in {} (owner-only; keep it out of every repository).", out.display());
            println!("Build releases with: NYPI_RELEASE_PUBKEY={public}");
            return Ok(0);
        }
        Some(Command::Update { action: Some(UpdateAction::Sign { manifest, key }), .. }) => {
            let signed = update::sign(manifest, key.as_deref())?;
            println!("Wrote {}", signed.display());
            return Ok(0);
        }
        Some(Command::Update { action: Some(UpdateAction::Rollback), .. }) => {
            let paths = Paths::discover();
            let back = update::rollback(&paths).await?;
            let back = if back.is_empty() { "the previous version".to_string() } else { format!("v{back}") };
            println!("Rolled back to {back}.");
            supervisor::restart_rolled_back(&paths)?;
            return Ok(0);
        }
        Some(Command::Update { node: None, all: false, check, version, yes, allow_unsigned, .. }) => {
            return machine::update_here(&Paths::discover(), *check, version.clone(), *yes, *allow_unsigned).await;
        }
        Some(Command::Send { text, no_wait }) => {
            let Some(link) = client::to_daemon(&Paths::discover(), false).await? else { return Ok(1) };
            return client::send(link, &text.join(" "), !*no_wait).await;
        }
        Some(Command::Attach) => {
            let paths = Paths::discover();
            let Some(link) = client::to_daemon(&paths, true).await? else { return Ok(1) };
            // The full-screen UI when asked for (`--tui`, or `"tui": true`), as plain `nypi` gives.
            let settings = KeptSettings::new(&paths, &cwd).now(warn);
            let at_terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
            let way = match (cli.common.tui || settings.tui) && !cli.common.no_tui && at_terminal {
                true => Way::FullScreen(None),
                false => Way::Terminal(None),
            };
            return way.talk(link, &paths, !cli.common.hide_thinking).await;
        }
        Some(Command::Trust { action }) => {
            let paths = Paths::discover();
            return match action {
                None => trust::status(&paths, &cwd),
                Some(TrustCommand::Yes) => trust::decide(&paths, &cwd, "yes"),
                Some(TrustCommand::Parent) => trust::decide(&paths, &cwd, "parent"),
                Some(TrustCommand::No) => trust::decide(&paths, &cwd, "no"),
                Some(TrustCommand::Forget) => trust::decide(&paths, &cwd, "forget"),
            };
        }
        _ => {}
    }
    let paths = Paths::discover();
    // A Global Duty Review is the Principal's alone, and the Principal is the hub's (decisions
    // D149, D153): where no hub runs none runs, and whoever asked is told what it needs.
    if let Some(asked) = review_asked(&cli) {
        return match review::asked(&paths, asked).await? {
            Some(code) => Ok(code),
            None => anyhow::bail!(review::no_principal()),
        };
    }
    if cli.common.on.is_some() && (cli.command.is_some() || cli.json) {
        anyhow::bail!(
            "--on works through the hub's conversation, which holds it while the device's node does the work"
        );
    }
    match &cli.command {
        Some(Command::Tasks { action: Some(TasksCommand::Resume { id }), .. }) => resume(&cli, &paths, id).await,
        Some(Command::Rpc) => {
            rpc::run(runtime_for(&cli, cwd, session_of(&cli.common), None).await?).await?;
            Ok(0)
        }
        // `--json`: every event of this process's own run, as lines.
        None if cli.json => {
            let prompt = print_prompt(&cli.prompt.join(" "))?;
            let mut runtime = runtime_for(&cli, cwd, session_of(&cli.common), None).await?;
            print_mode(&mut runtime, Job::Prompt(prompt), true).await
        }
        None => converse(&cli, &paths, &cwd).await,
        Some(_) => anyhow::bail!("nothing runs for this command with these flags (nypi help lists them)"),
    }
}

/// `nypi hub run`: this process is the home's hub until it is stopped (decision D153).
async fn hub_run(cli: &Cli, cwd: std::path::PathBuf) -> anyhow::Result<i32> {
    let paths = Paths::discover();
    // The hub's socket first: nothing of a second hub (its board, its runtime) starts beside one
    // that runs.
    let listener = daemon::claim(&paths)?;
    // The conversation reaches every device whose node connects to this hub, and works where
    // each message's sender is.
    let nodes = nypi_hub::nodes::Nodes::starting(&paths);
    // This process is the daemon from here: its log starts now, so the board's own lines (where
    // it serves, why it could not start) are kept (decision D132). The hub serves the board in
    // its own process (decision D127), started before the conversation's runtime so that
    // runtime, and every one after it, reports to it.
    nypi_hub::daemon::start_logging();
    let hosted_board = board::in_hub(&paths);
    let devices = nodes.clone() as std::sync::Arc<dyn nypi_core::place::DeviceLookup>;
    // The hub's one conversation, whichever folder it was started in (decision D79).
    let runtime = runtime_for(cli, cwd, SessionMode::Primary, Some(devices)).await?;
    daemon::run(listener, runtime, nodes, hosted_board, admin::for_hub()).await
}

/// `nypi tasks resume`: the hub's conversation takes up its own task; another runs here, in its
/// own session and folder, printed as it goes.
async fn resume(cli: &Cli, paths: &Paths, id: &str) -> anyhow::Result<i32> {
    let task = tasks::resumable(paths, id)?;
    if client::hub_session(paths).await?.as_deref() == Some(task.session_id.as_str()) {
        println!("Task {} belongs to the hub's conversation; the hub resumes it.", task.id);
        return Ok(0);
    }
    if let Some(remote) = &task.remote {
        // Only the hub reaches a device; this computer's tools must not take it up.
        anyhow::bail!("task {} works at {remote}; the hub resumes it while that device is connected", task.id);
    }
    let session = task.session_path.clone().expect("resumable tasks have a session file");
    let mut runtime = runtime_for(cli, task.cwd.clone(), SessionMode::Open(session), None).await?;
    print_mode(&mut runtime, Job::Resume(task.id), cli.json).await
}

/// A runtime of this process at `cwd`, on the run's own flags, its MCP servers connected.
async fn runtime_for(
    cli: &Cli,
    cwd: std::path::PathBuf,
    session: SessionMode,
    devices: Option<std::sync::Arc<dyn nypi_core::place::DeviceLookup>>,
) -> anyhow::Result<Runtime> {
    let common = &cli.common;
    let thinking = match &common.thinking {
        Some(text) => Some(ThinkingLevel::parse(text).with_context(|| format!("Unknown thinking level: {text}"))?),
        None => None,
    };
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd,
        model: common.model.clone(),
        thinking,
        models: common.models.clone(),
        tools: common.tools.clone(),
        session,
        // Every runtime is told what else is being worked on: the ledger is shared, and reading
        // it is cheap.
        active_tasks: true,
        devices,
        ..Default::default()
    })?;
    for error in runtime.connect_mcp().await {
        eprintln!("warning: {error}");
    }
    // Startup alerts were printed above; interfaces only need alerts raised from here on.
    if let Some(mut alerts) = runtime.take_alerts() {
        while alerts.try_recv().is_ok() {}
        runtime.restore_alerts(alerts);
    }
    Ok(runtime)
}

/// The session a run of this process's own opens (`nypi rpc`, `--json`), as Pi's flags ask.
fn session_of(common: &crate::cli::CommonArgs) -> SessionMode {
    if common.no_session {
        SessionMode::Ephemeral
    } else if let Some(path) = &common.session {
        SessionMode::Open(path.clone())
    } else if common.continue_session {
        SessionMode::Continue
    } else {
        SessionMode::New
    }
}

/// A person's words, through the home's one hub (decisions D66, D128, D153): the hub running
/// here, else the hub this machine is a personal node of, else one this terminal holds while it
/// is open. The flags that choose a runtime choose the one this terminal holds; a hub that runs
/// already keeps its own, so with one they are refused. `--on` names a folder on a device the hub
/// reaches.
async fn converse(cli: &Cli, paths: &Paths, cwd: &std::path::Path) -> anyhow::Result<i32> {
    let settings = KeptSettings::new(paths, cwd).now(warn);
    let way = Way::of(cli, &settings, paths, cwd)?;
    let show_thinking = !cli.common.hide_thinking;
    // A conversation at another device: the hub holds it, and that device's node does the work.
    let focus = match &cli.common.on {
        Some(device) => {
            let folder = cli.common.at.clone().unwrap_or_else(|| cwd.display().to_string());
            nypi_hub_proto::AmbientFocus { device: Some(device.clone()), cwd: folder.into() }
        }
        None => nypi_hub_proto::AmbientFocus { device: None, cwd: cwd.to_path_buf() },
    };
    let reached = client::Link::reach(paths, Some(&focus), way.answers()).await;
    match reached {
        Ok(Some(link)) => {
            let flags = runtime_flags(&cli.common);
            if !flags.is_empty() {
                // The conversation goes on as it was; the hub's runtime is not this terminal's.
                drop(link.leave().await);
                anyhow::bail!(
                    "the hub is running, and its conversation is the one there is: {} would choose a runtime of this \
                     terminal's own. Its models are the settings' (nypi models, the board's Settings); --json and \
                     nypi rpc run on these flags, the worker alone.",
                    flags.join(", ")
                );
            }
            way.talk(link, paths, show_thinking).await
        }
        Ok(None) if cli.common.on.is_some() => anyhow::bail!(
            "--on works through the hub, which holds the conversation while the device's node does the work. \
             Start it with nypi hub up (or nypi hub run)."
        ),
        Ok(None) => host(cli, paths, cwd, way).await,
        Err(error) => Err(error),
    }
}

/// No hub runs here, and this machine is no node of one: this terminal holds the home's hub for
/// as long as it is open (decision D153), on the runtime its flags choose, in the hub's one
/// conversation unless a session was named. Another hub that took the home meanwhile is talked to
/// instead.
async fn host(cli: &Cli, paths: &Paths, cwd: &std::path::Path, way: Way) -> anyhow::Result<i32> {
    let common = &cli.common;
    let session = match (&common.session, common.no_session) {
        (_, true) => SessionMode::Ephemeral,
        (Some(path), false) => SessionMode::Open(path.clone()),
        // `-c` too: the hub's conversation is the one that goes on.
        (None, false) => SessionMode::Primary,
    };
    let mut runtime = runtime_for(cli, cwd.to_path_buf(), session, None).await?;
    // A chat model asked for on the command line must exist; one the settings name that NyPi does
    // not know is said by chat's first turn, which runs on the work's model, as in the daemon.
    if let Some(model) = &common.chat_model {
        if runtime.registry.find(model).is_none() {
            anyhow::bail!("The chat model {model} is not a known model (nypi models lists them)");
        }
        runtime.settings.chat.model = Some(model.clone());
    }
    let link = match client::Link::hosted(runtime, way.answers(), admin::for_hub()).await {
        Ok(link) => link,
        Err(error) => match client::Link::hub(paths, Some(cwd), way.answers()).await? {
            Some(link) => link,
            None => return Err(error),
        },
    };
    way.talk(link, paths, !common.hide_thinking).await
}

/// How a person's message is taken and answered: one printed answer, the full-screen UI, or the
/// line-based terminal. The same three over a link to the daemon and over one to the hub this
/// terminal holds.
enum Way {
    Print(String),
    FullScreen(Option<String>),
    Terminal(Option<String>),
}

impl Way {
    /// Decide from the invocation. A person at a terminal is asked once whether this folder's
    /// own configuration may load; every other way of starting leaves it out until they decide
    /// (decision D61).
    fn of(
        cli: &Cli,
        settings: &nypi_core::config::Settings,
        paths: &Paths,
        cwd: &std::path::Path,
    ) -> anyhow::Result<Way> {
        let prompt = cli.prompt.join(" ");
        if cli.print {
            return Ok(Way::Print(print_prompt(&prompt)?));
        }
        let at_terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        if at_terminal && !unattended() {
            trust::ask(paths, cwd)?;
        }
        let first = (!prompt.is_empty()).then_some(prompt);
        let full_screen = (cli.common.tui || settings.tui) && !cli.common.no_tui && at_terminal;
        Ok(if full_screen { Way::FullScreen(first) } else { Way::Terminal(first) })
    }

    /// Whether somebody there can answer an approval.
    fn answers(&self) -> bool {
        !matches!(self, Way::Print(_))
    }

    async fn talk(self, link: client::Link, paths: &Paths, show_thinking: bool) -> anyhow::Result<i32> {
        match self {
            Way::Print(prompt) => client::send(link, &prompt, true).await,
            Way::FullScreen(first) => tui::run(link, paths, first, show_thinking).await,
            Way::Terminal(first) => client::attach(link, paths, first, show_thinking).await,
        }
    }
}

/// The flags given that choose a runtime of this terminal's own: its model, thinking level, tools,
/// session, or chat model. `-c` is none of them, as the hub's conversation is the one that goes on.
fn runtime_flags(common: &crate::cli::CommonArgs) -> Vec<&'static str> {
    [
        (common.model.is_some(), "--model"),
        (common.thinking.is_some(), "--thinking"),
        (common.models.is_some(), "--models"),
        (common.tools.is_some(), "--tools"),
        (common.session.is_some(), "--session"),
        (common.no_session, "--no-session"),
        (common.chat_model.is_some(), "--chat-model"),
    ]
    .into_iter()
    .filter_map(|(given, flag)| given.then_some(flag))
    .collect()
}

/// The Global Duty Review this invocation asks for by hand, when it does (decision D145):
/// `nypi review run`, or `nypi goals review` for the goals first.
fn review_asked(cli: &Cli) -> Option<review::Review> {
    match &cli.command {
        Some(Command::Review { action: Some(ReviewCommand::Run) }) => Some(review::Review::Whole),
        Some(Command::Goals { action: Some(GoalsCommand::Review) }) => Some(review::Review::GoalsFirst),
        _ => None,
    }
}

/// The prompt of a print run: the arguments, with piped stdin appended.
fn print_prompt(arguments: &str) -> anyhow::Result<String> {
    let mut prompt = arguments.to_string();
    if !std::io::stdin().is_terminal()
        && let Some(input) = read_piped_stdin()
        && !input.trim().is_empty()
    {
        prompt = if prompt.is_empty() { input } else { format!("{prompt}\n\n{input}") };
    }
    if prompt.trim().is_empty() {
        anyhow::bail!("--print needs a prompt");
    }
    Ok(prompt)
}

/// Read piped stdin, unless nothing arrives quickly: callers such as schedulers and agent
/// harnesses often leave stdin as an open pipe that never closes, which must not hang the run.
fn read_piped_stdin() -> Option<String> {
    // First message: whether any data arrived; second: everything read until EOF.
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut first = [0u8; 8192];
        let n = stdin.read(&mut first).unwrap_or(0);
        let _ = tx.send(first[..n].to_vec());
        if n > 0 {
            let mut rest = Vec::new();
            let _ = stdin.read_to_end(&mut rest);
            let _ = tx.send(rest);
        }
    });
    let mut bytes = rx.recv_timeout(std::time::Duration::from_millis(300)).ok()?;
    if bytes.is_empty() {
        return None;
    }
    // Data is flowing, so wait for the producer to finish.
    bytes.extend(rx.recv().unwrap_or_default());
    Some(String::from_utf8_lossy(&bytes).into_owned())
}
