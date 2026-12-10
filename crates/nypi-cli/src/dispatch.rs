//! Where a parsed command line runs: a command of this machine's own at once, one of the hub's
//! through `admin.rs`, a person's words through the hub they reach (the daemon here, or the hub
//! this machine is a node of, decision D128), and else a runtime made in this process, with a hub
//! of its own for a conversation.

use std::io::{IsTerminal, Read};

use anyhow::Context as _;
use nypi_ai::ThinkingLevel;
use nypi_core::config::Paths;
use nypi_core::runtime::{Job, Runtime, RuntimeOptions, SessionMode};

use crate::cli::{
    AcpCommand, Cli, Command, DmnCommand, GoalsCommand, HubAction, MemoryCommand, NodeAction, NotifyCommand,
    RelayAction, TasksCommand, TrustCommand, UpdateAction,
};
use crate::run_once::print_mode;
use crate::{
    acp, admin, board, client, commands, daemon, dmn, eval, jobs, machine, mcp_bridge, memory, node, notify, rpc,
    settings_with_keys, supervisor, tasks, telegram, trust, tui, unattended, update, watchdog,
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
        // With the daemon running Telegram as a channel there is no bridge to start: say how to pair.
        Some(Command::Telegram) if let Some(help) = telegram::pairing_help(&Paths::discover()) => {
            println!("{help}");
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
        Some(Command::Notify { action: NotifyCommand::Test { text } }) => {
            let paths = Paths::discover();
            // Env files hold webhook secrets and the bot token.
            let settings = settings_with_keys(&paths, &cwd)?;
            let text = if text.is_empty() { "This is a test notice from NyPi.".to_string() } else { text.join(" ") };
            return Ok(notify::test(&settings, &paths, &cwd, &text).await);
        }
        Some(Command::Watchdog) => {
            let paths = Paths::discover();
            let settings = settings_with_keys(&paths, &cwd)?;
            let notifier = notify::Notifier::from_settings(&settings, &paths, &cwd, true);
            let round = watchdog::run_once(&paths, &settings.watchdog, &nypi_core::awake::AwakeClock::default()).await;
            if round.reports.is_empty() {
                println!("Nothing needs attention (or another NyPi process is checking right now).");
            }
            // The round has already acted on what it found (a task marked stalled or failed is
            // not found again), so printing alone would lose it when cron runs this.
            let shown_in = std::io::stdout().is_terminal().then_some("the terminal");
            for (level, message) in round.reports {
                println!("{message}");
                let notice = notify::Notice { source: "watchdog", level, text: &message, task: None, shown_in };
                notify::post(&paths, notifier.as_ref(), notice).await;
            }
            notify::flush(&paths, notifier.as_ref()).await;
            // A task taken up again runs here, and the command returns when it has ended.
            let jobs = jobs::Jobs::here(&paths, nypi_core::pulse::PulseBus::new());
            round.orders.into_iter().for_each(|order| jobs.take(order));
            jobs.wait().await;
            return Ok(0);
        }
        Some(Command::Supervisor) => return supervisor::run(&Paths::discover(), &cwd).await,
        Some(Command::Status) => return machine::status(&Paths::discover()).await,
        Some(Command::Hub { action: HubAction::Up { entry, name } }) => {
            return machine::hub_up(&Paths::discover(), entry.as_deref(), name.as_deref()).await;
        }
        Some(Command::Hub { action: HubAction::Down }) => return machine::down(&Paths::discover(), "hub"),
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
            let settings = nypi_core::config::Settings::load(&paths, &paths.home).unwrap_or_default();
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
            let settings = nypi_core::config::Settings::load(&paths, &cwd).unwrap_or_default();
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
    // Resuming runs in the task's own session and directory, whatever this shell's are.
    let resume = match &cli.command {
        Some(Command::Tasks { action: Some(TasksCommand::Resume { id }), .. }) => {
            Some(tasks::resumable(&Paths::discover(), id)?)
        }
        _ => None,
    };
    let cwd = resume.as_ref().map(|task| task.cwd.clone()).unwrap_or(cwd);

    // With the daemon running, this process is an interface of it, not another Lucia (decision
    // D66): a terminal attaches to its folder's thread, and what a schedule or a review has to
    // say is handed to the daemon. Only what needs a runtime of its own stays here.
    let paths = Paths::discover();
    // A person's own message, as opposed to a job a helper process runs or `--json` prints.
    let mut way = match cli.command.is_none() && !cli.json {
        true => {
            Some(Way::of(&cli, &nypi_core::config::Settings::load(&paths, &cwd).unwrap_or_default(), &paths, &cwd)?)
        }
        false => None,
    };
    if cli.common.on.is_some() && cli.common.standalone {
        anyhow::bail!("--on works through the hub, which holds the conversation while the device's node does the work");
    }
    if !cli.common.standalone
        && client::hub_running(&paths)
        && let Some(code) = through_the_daemon(&cli, &paths, resume.as_ref()).await?
    {
        return Ok(code);
    }
    // A person's own words go to the hub's conversation wherever this machine reaches it: the hub
    // here, or the hub this machine is a personal node of (decisions D93, D128); an exec-only
    // node cannot talk to it. Only what needs a runtime of its own stays here, and a session of
    // this terminal's own is what `--standalone` gives.
    if !cli.common.standalone
        && let Some(talk) = way.take()
    {
        match talk_through_a_hub(&cli, &paths, &cwd, talk).await? {
            Ok(code) => return Ok(code),
            Err(talk) => way = Some(talk),
        }
    }

    let common = &cli.common;
    let session = if let Some(task) = &resume {
        SessionMode::Open(task.session_path.clone().expect("resumable tasks have a session file"))
    } else if common.no_session {
        SessionMode::Ephemeral
    } else if let Some(path) = &common.session {
        SessionMode::Open(path.clone())
    } else if matches!(cli.command, Some(Command::Telegram | Command::Hub { action: HubAction::Run })) {
        // The hub's one conversation, whichever folder the daemon was started in (decision D79).
        SessionMode::Primary
    } else if common.continue_session {
        SessionMode::Continue
    } else {
        SessionMode::New
    };
    let thinking = match &common.thinking {
        Some(text) => Some(ThinkingLevel::parse(text).with_context(|| format!("Unknown thinking level: {text}"))?),
        None => None,
    };
    // The daemon's conversation reaches every device whose node connects to this hub, and works
    // where each message's sender is; a terminal's own runtime has the one place it was started in.
    let hub_here = matches!(cli.command, Some(Command::Telegram | Command::Hub { action: HubAction::Run }));
    let nodes = hub_here.then(|| nypi_hub::nodes::Nodes::starting(&Paths::discover()));
    // The hub serves the board in its own process (decision D127), started before the
    // conversation's runtime so that runtime, and every one after it, reports to it.
    // Never beside a hub already running here: that one serves its own.
    // This process is the daemon from here: its log starts now, so the board's own lines
    // (where it serves, why it could not start) are kept (decision D132).
    let hosted_board = (hub_here && !client::hub_running(&paths))
        .then(|| {
            nypi_hub::daemon::start_logging();
            board::in_hub(&paths)
        })
        .flatten();
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd,
        model: common.model.clone(),
        thinking,
        models: common.models.clone(),
        tools: common.tools.clone(),
        session,
        // Every conversation is told what else is being worked on, the daemon's and a
        // terminal's own alike: the ledger is shared, and reading it is cheap.
        active_tasks: true,
        devices: nodes.clone().map(|nodes| nodes as std::sync::Arc<dyn nypi_core::place::DeviceLookup>),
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

    if matches!(cli.command, Some(Command::Telegram)) {
        // Telegram is a channel of the hub; with no daemon running, this becomes the daemon.
        match telegram::api::bot_token(&paths, &runtime.settings) {
            Ok(Some(_)) => {}
            Ok(None) => anyhow::bail!(
                "No bot token. Create a bot with @BotFather, then store its token with `nypi secrets set \
                 channels/telegram` and set channels.telegram.botTokenSecret to cred://channels/telegram (or add \
                 TELEGRAM_BOT_TOKEN=<token> to ~/.env)"
            ),
            Err(why) => anyhow::bail!("Telegram cannot start: {why}"),
        }
        if client::hub_running(&paths) {
            anyhow::bail!(
                "The hub is running without its Telegram channel (channels.telegram.enabled is off, or the bot did not \
                 answer). See {}",
                daemon::log_path(&paths).display()
            );
        }
        println!("Telegram is a channel of the hub. Starting the hub here; Ctrl-C stops it.");
        println!("To pair a chat, run this in another terminal: nypi telegram");
        return daemon::run(runtime, true, nodes.expect("made for the hub"), hosted_board, admin::for_hub()).await;
    }
    if matches!(cli.command, Some(Command::Hub { action: HubAction::Run })) {
        return daemon::run(runtime, false, nodes.expect("made for the hub"), hosted_board, admin::for_hub()).await;
    }
    if let Some(task) = resume {
        return print_mode(&mut runtime, Job::Resume(task.id), cli.json).await;
    }
    if let Some(Command::Dmn { action: Some(DmnCommand::Run { why }) }) = &cli.command {
        let why = match why.as_str() {
            "idle" => nypi_core::dmn::Why::Idle,
            "interval" => nypi_core::dmn::Why::Interval,
            _ => nypi_core::dmn::Why::Manual,
        };
        return dmn::run(runtime, why, cli.json).await;
    }
    if matches!(cli.command, Some(Command::Goals { action: Some(GoalsCommand::Review) })) {
        runtime.set_channel("goals");
        // A review usually runs from cron or launchd; its result always goes out.
        runtime.settings.notify.after_seconds = 0;
        let text = nypi_core::prompt_book::PromptBook::new(&runtime.paths).get("goal-review");
        let job = Job::Sourced { text, source: nypi_core::pulse::PulseSource::module("goals"), cause: None };
        return print_mode(&mut runtime, job, cli.json).await;
    }
    if matches!(cli.command, Some(Command::Rpc)) {
        rpc::run(runtime).await?;
        return Ok(0);
    }
    let Some(way) = way else {
        // `--json`: every event of this process's own run, as lines.
        let prompt = print_prompt(&cli.prompt.join(" "))?;
        return print_mode(&mut runtime, Job::Prompt(prompt), true).await;
    };

    // No daemon (or a session of its own was asked for): the hub runs in this process, on the
    // runtime these options made, and the same interface talks to it (decision D67, part 2).
    // A chat model asked for on the command line must exist; one in the settings that does not
    // is warned about and left out, as the daemon does, rather than stopping the terminal.
    if let Some(model) = &common.chat_model
        && runtime.registry.find(model).is_none()
    {
        anyhow::bail!("The chat model {model} is not a known model (nypi models lists them)");
    }
    let chat = common.chat_model.clone().or_else(|| runtime.settings.chat.model.clone()).filter(|_| !common.no_chat);
    let chat = chat.filter(|model| {
        let known = runtime.registry.find(model).is_some();
        if !known {
            eprintln!("warning: chat.model {model} is not a known model; this conversation runs without a chat module");
        }
        known
    });
    runtime.settings.chat.model = chat;
    let link = client::Link::local(runtime, way.answers()).await?;
    way.talk(link, &paths, !common.hide_thinking).await
}

/// How a person's message is taken and answered: one printed answer, the full-screen UI, or the
/// line-based terminal. The same three over a link to the daemon and over one to a hub of this
/// process.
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

/// Why this invocation needs a runtime of its own even though the daemon runs, if it does.
fn needs_own_runtime(cli: &Cli, settings: &nypi_core::config::Settings) -> Option<&'static str> {
    let common = &cli.common;
    // `--mode text` is the conversation as it always is; `json` and `rpc` print this process's own.
    if cli.json || cli.mode.as_deref().is_some_and(|mode| mode != "text") {
        Some("--json and --mode print this process's own events")
    } else if common.model.is_some() || common.thinking.is_some() || common.models.is_some() || common.tools.is_some() {
        Some("a model, thinking level, or tool set of its own was asked for")
    } else if common.session.is_some() || common.no_session || common.continue_session {
        Some("a particular session was asked for")
    } else if common.chat_model.is_some() || (settings.chat.model.is_some() && common.no_chat) {
        Some("a chat model of its own, or none, was asked for")
    } else {
        None
    }
}

/// Do this invocation's work through the running daemon. None when it has to run here.
async fn through_the_daemon(
    cli: &Cli,
    paths: &Paths,
    resume: Option<&nypi_core::ledger::TaskRecord>,
) -> anyhow::Result<Option<i32>> {
    match &cli.command {
        Some(Command::Goals { action: Some(GoalsCommand::Review) }) => {
            let source = serde_json::to_value(nypi_core::pulse::PulseSource::module("goals"))?;
            let review = nypi_core::prompt_book::PromptBook::new(paths).get("goal-review");
            let taken = client::deliver(paths, None, &review, &source, "goals").await?;
            if taken {
                println!("The goal review was handed to the hub; its result reaches you as a notice.");
            }
            Ok(taken.then_some(0))
        }
        // A thread that opens resumes what its conversation's last process left. When the task
        // belongs to another conversation in that folder, it is resumed here as before.
        Some(Command::Tasks { action: Some(TasksCommand::Resume { .. }), .. }) => {
            let Some(task) = resume else { return Ok(None) };
            let session = client::thread_session(paths, &task.cwd, task.remote.as_ref()).await?;
            if let Some(remote) = &task.remote
                && session.as_deref() != Some(task.session_id.as_str())
            {
                // Only the daemon reaches a device; this computer's tools must not take it up.
                anyhow::bail!("task {} works at {remote}; the hub resumes it while that device is connected", task.id);
            }
            if session.as_deref() != Some(task.session_id.as_str()) {
                return Ok(None);
            }
            println!("Task {} belongs to the hub's conversation in {}; it resumes it.", task.id, task.cwd.display());
            Ok(Some(0))
        }
        _ => Ok(None),
    }
}

/// A person's words through the hub's conversation, wherever this machine reaches it (decision
/// D128): the hub here first, else the hub this machine is a personal node of. `--on` names a
/// folder on a device the hub reaches. The way back when it has to run here instead.
async fn talk_through_a_hub(
    cli: &Cli,
    paths: &Paths,
    cwd: &std::path::Path,
    talk: Way,
) -> anyhow::Result<Result<i32, Way>> {
    let settings = nypi_core::config::Settings::load(paths, cwd).unwrap_or_default();
    if let Some(why) = needs_own_runtime(cli, &settings) {
        if cli.common.on.is_some() {
            anyhow::bail!("--on works through the hub, but {why}");
        }
        if client::hub_running(paths) && std::io::stderr().is_terminal() {
            eprintln!("[the hub is running, but {why}: this is a separate session]");
        }
        return Ok(Err(talk));
    }
    // A conversation at another device: the hub holds it, and that device's node does the work.
    let focus = match &cli.common.on {
        Some(device) => {
            let folder = cli.common.at.clone().unwrap_or_else(|| cwd.display().to_string());
            nypi_hub_proto::AmbientFocus { device: Some(device.clone()), cwd: folder.into() }
        }
        None => nypi_hub_proto::AmbientFocus { device: None, cwd: cwd.to_path_buf() },
    };
    match client::Link::reach(paths, Some(&focus), talk.answers()).await {
        Ok(Some(link)) => talk.talk(link, paths, !cli.common.hide_thinking).await.map(Ok),
        Ok(None) if cli.common.on.is_some() => anyhow::bail!(
            "--on works through the hub, which holds the conversation while the device's node does the work. \
             Start it with nypi hub up (or nypi hub run)."
        ),
        Ok(None) => Ok(Err(talk)),
        Err(error) if error.to_string().contains("exec-only") => anyhow::bail!("{error:#}"),
        Err(error) if client::hub_running(paths) => Err(error),
        Err(error) => anyhow::bail!(
            "this machine is a node of a hub, which cannot be reached now: {error:#}\n(nypi --standalone runs a \
             session here instead)"
        ),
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
