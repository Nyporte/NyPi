//! The hub's own commands (decision D96): those that work on the hub's stores. Typed on the hub
//! (or on a machine that is neither) they run here; on a personal node they are carried to the
//! hub, which parses the line as this program does and judges it on what was parsed (`carried`,
//! decision D125). The hub's first filter on the words is `nypi_hub::protocol::ADMIN_COMMANDS`,
//! the one table of them; `admin_tests.rs` holds it and `hub_use` to the same answer for every
//! command this program has.

use clap::Parser as _;
use nypi_core::config::Paths;

use crate::cli::{
    Cli, Command, CommonArgs, DevicesAction, GoalsCommand, MemoryCommand, PortraitCommand, ReviewCommand,
    ScheduleCommand, SecretsCommand, SpecialistsCommand, TasksCommand,
};
use crate::{
    client, eval, goals, machine, memory, notify, portrait, rate, reflections, review, scheduler, scorecard, secrets,
    settings_with_keys, specialists, tasks, trace, update,
};

/// The hub's own commands (decision D96): those that work on the hub's stores. They run here
/// when this machine is the hub (or neither); on a personal node they are carried to the hub,
/// and on an exec-only node they are refused. None when `cli` names none of them.
pub(crate) async fn route_hub_command(cli: &Cli, cwd: &std::path::Path) -> Option<anyhow::Result<i32>> {
    if !is_hub_command(cli) {
        return None;
    }
    let paths = Paths::discover();
    let node = nypi_mesh::instance::Instance::load(&paths).filter(|instance| !instance.is_hub());
    let argv = hub_argv();
    // The secret's handle as the command was parsed, never a word guessed from its position.
    let secret = match &cli.command {
        Some(Command::Secrets { action: SecretsCommand::Set { name } }) => Some(name.as_str()),
        _ => None,
    };
    let Some(node) = node.filter(|_| hub_use(cli) == HubUse::Carried) else {
        // `update --node` and `--all` need the daemon's register of nodes: asked of it.
        if matches!(&cli.command, Some(Command::Update { .. })) {
            return Some(client::hub_command_on_hub(&paths, argv).await);
        }
        return Some(hub_command(&paths, cwd, cli, Asking::Terminal, None).await);
    };
    if node.trust != nypi_mesh::pairing::Trust::Personal {
        eprintln!(
            "This machine was admitted as exec-only: nypi {} works on the hub's stores, from the hub or the user's own \
             machines.",
            argv.first().cloned().unwrap_or_default()
        );
        return Some(Ok(1));
    }
    // Carried as typed, so the hub judges the same words; a run's flags would only be refused
    // there, and running the command on this machine's own stores instead would mislead.
    let flags = run_flags(cli);
    if !flags.is_empty() {
        eprintln!("This command runs on the hub, and takes none of these: {}", flags.join(", "));
        return Some(Ok(2));
    }
    let input = match secret {
        Some(name) => match read_secret_here(name) {
            Ok(value) => Some(value),
            Err(error) => return Some(Err(error)),
        },
        None => None,
    };
    Some(client::hub_command_here(&paths, cli_rate_walk(cli), argv, input).await)
}

/// The value of a carried `secrets set`, read on this machine (decision D96).
fn read_secret_here(name: &str) -> anyhow::Result<String> {
    let handle = nypi_vault::secrets::Handle::parse(name).map_err(anyhow::Error::msg)?;
    let value = secrets::read_value(&handle)?;
    anyhow::ensure!(!value.is_empty(), "nothing was given; {handle} is unchanged");
    Ok(value)
}

/// The days a `nypi rate` walk-through covers, when that is what `cli` asks for.
fn cli_rate_walk(cli: &Cli) -> Option<i64> {
    match &cli.command {
        Some(Command::Rate { task: None, days, .. }) => Some(*days),
        _ => None,
    }
}

/// The words after `nypi`, as typed. A carried command has no flag before its name (`run_flags`),
/// so these are the command's own words; the hub parses and judges them again.
fn hub_argv() -> Vec<String> {
    std::env::args().skip(1).collect()
}

/// Whether `cli` is one of the commands `hub_command` runs.
fn is_hub_command(cli: &Cli) -> bool {
    hub_use(cli) != HubUse::None
}

/// What a parsed command is to the hub's commands (decision D96).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HubUse {
    /// Not one of them: it runs in `run` as any other command.
    None,
    /// Run by `hub_command` on the machine it is typed on only: it starts a run of its own, or
    /// works on that machine rather than the stores.
    HereOnly,
    /// Run by `hub_command`, and for one of the user's own machines on the hub.
    Carried,
}

/// How `cli`'s command is used, judged on the parsed command, never on words by position: a
/// flag put anywhere cannot change which subcommand is judged (decision D96). Every variant is
/// named with every field, so a new command or subcommand is not carried until it is put here.
pub(crate) fn hub_use(cli: &Cli) -> HubUse {
    use HubUse::{Carried, HereOnly, None as Not};
    let Some(command) = &cli.command else { return Not };
    match command {
        Command::Trace { id: _, days: _ }
        | Command::Rate { task: _, verdict: _, note: _, days: _ }
        | Command::Scorecard { weeks: _, as_json: _ }
        | Command::Reflections { limit: _ }
        | Command::Notices { all: _ } => Carried,
        Command::Memory {
            action:
                None
                | Some(
                    MemoryCommand::Search { query: _, limit: _, explain: _ }
                    | MemoryCommand::Add { text: _, tags: _, kind: _ }
                    | MemoryCommand::Forget { id: _ }
                    | MemoryCommand::Reembed,
                ),
        } => Carried,
        // This machine's own embedding model.
        Command::Memory { action: Some(MemoryCommand::Model) } => Not,
        Command::Review { action: None } => Carried,
        // Asked of the Principal of the hub it is typed on (`dispatch.rs`), never carried.
        Command::Review { action: Some(ReviewCommand::Run { why: _ }) } => Not,
        Command::Schedule {
            action:
                None
                | Some(
                    ScheduleCommand::Add {
                        at: _,
                        every: _,
                        daily: _,
                        weekdays: _,
                        when_file: _,
                        when_command: _,
                        changes: _,
                        repeat: _,
                        notify: _,
                        prompt: _,
                    }
                    | ScheduleCommand::Cancel { id: _ },
                ),
            all: _,
        } => Carried,
        Command::Schedule { action: Some(ScheduleCommand::Tick), all: _ } => HereOnly,
        Command::Eval { list: true, scenarios: _, as_json: _, three_planes: _, principal_model: _, suite: _ } => {
            Carried
        }
        Command::Eval { list: false, .. } => Not,
        Command::Secrets {
            action: SecretsCommand::Set { name: _ } | SecretsCommand::List | SecretsCommand::Rm { name: _ },
        } => Carried,
        Command::Portrait {
            action: None | Some(PortraitCommand::Show { id: _ } | PortraitCommand::Forget { id: _ }),
        } => Carried,
        Command::Specialists {
            action: None | Some(SpecialistsCommand::Show { name: _ } | SpecialistsCommand::New { name: _, from: _ }),
        } => Carried,
        Command::Specialists { action: Some(SpecialistsCommand::Run { name: _, task: _ }) } => HereOnly,
        Command::Devices {
            action:
                None
                | Some(
                    DevicesAction::Pending
                    | DevicesAction::Admit { code: _, exec_only: _ }
                    | DevicesAction::Refuse { code: _ }
                    | DevicesAction::Remove { name: _ }
                    | DevicesAction::Invite { name: _, exec_only: _, expires: _ },
                ),
        } => Carried,
        Command::Tasks {
            action: None | Some(TasksCommand::Show { id: _ } | TasksCommand::Cancel { id: _ }),
            all: _,
        } => Carried,
        Command::Tasks { action: Some(TasksCommand::Resume { id: _ }), all: _ } => Not,
        Command::Goals {
            action:
                None
                | Some(
                    GoalsCommand::Add { text: _, term: _, next: _, due: _, dir: _ }
                    | GoalsCommand::Done { id: _ }
                    | GoalsCommand::Reopen { id: _ },
                ),
        } => Carried,
        Command::Goals { action: Some(GoalsCommand::Review) } => Not,
        // Another machine's update goes through the hub's register of nodes (decision D98); a
        // development build's unsigned manifest is taken by hand only.
        Command::Update {
            action: None,
            node,
            all,
            allow_unsigned: false,
            check: _,
            version: _,
            yes: _,
            include_relay: _,
        } if node.is_some() || *all => Carried,
        Command::Update { .. } => Not,
        Command::Telegram
        | Command::Rpc
        | Command::Models { filter: _ }
        | Command::Sessions
        | Command::Notify { action: _ }
        | Command::McpBridge { url: _ }
        | Command::Acp { action: _ }
        | Command::Watchdog
        | Command::Send { text: _, no_wait: _ }
        | Command::Attach
        | Command::Hub { action: _ }
        | Command::Node { action: _ }
        | Command::Relay { action: _ }
        | Command::Status
        | Command::Supervisor
        | Command::Trust { action: _ }
        | Command::Board { local: _, port: _, new_token: _, link: _ } => Not,
    }
}

/// The flags of a run (and a prompt) given with `cli`: none of them means anything to the hub's
/// commands, so a carried command with one is refused rather than guessed at.
fn run_flags(cli: &Cli) -> Vec<&'static str> {
    let Cli { command, prompt, print, json, mode, common } = cli;
    let CommonArgs {
        model,
        thinking,
        models,
        tools,
        continue_session,
        session,
        no_session,
        hide_thinking,
        chat_model,
        no_chat,
        tui,
        no_tui,
        unattended,
        standalone,
        on,
        at,
    } = common;
    // clap hands `schedule add --at` to the global `--at` as well, under the same name.
    let schedules_own_at = matches!(
        command,
        Some(Command::Schedule { action: Some(ScheduleCommand::Add { at: own, .. }), .. }) if own == at
    );
    [
        ("a prompt", !prompt.is_empty()),
        ("--print", *print),
        ("--json", *json),
        ("--mode", mode.is_some()),
        ("--model", model.is_some()),
        ("--thinking", thinking.is_some()),
        ("--models", models.is_some()),
        ("--tools", tools.is_some()),
        ("--continue", *continue_session),
        ("--session", session.is_some()),
        ("--no-session", *no_session),
        ("--hide-thinking", *hide_thinking),
        ("--chat-model", chat_model.is_some()),
        ("--no-chat", *no_chat),
        ("--tui", *tui),
        ("--no-tui", *no_tui),
        ("--unattended", *unattended),
        ("--standalone", *standalone),
        ("--on", on.is_some()),
        ("--at", at.is_some() && !schedules_own_at),
    ]
    .into_iter()
    .filter_map(|(flag, given)| given.then_some(flag))
    .collect()
}

/// Whether the hub may run `cli` for one of the user's own machines (decision D96): the check
/// that counts, made on the command as parsed. `input` says whether a value read on that machine
/// came with it. `nypi_hub::protocol::admin_allowed` only turns away what is plainly not one.
pub(crate) fn carried(cli: &Cli, input: bool) -> Result<(), String> {
    match hub_use(cli) {
        HubUse::Carried => {}
        HubUse::HereOnly => return Err("this command runs on the machine it is typed on, not from another".into()),
        HubUse::None => return Err("not one of the hub's commands".into()),
    }
    let flags = run_flags(cli);
    if !flags.is_empty() {
        return Err(format!("the hub's commands take none of these: {}", flags.join(", ")));
    }
    let needs_input = matches!(&cli.command, Some(Command::Secrets { action: SecretsCommand::Set { .. } }));
    if needs_input && !input {
        return Err("`secrets set` sends the value it read on that machine; the hub reads nothing itself".into());
    }
    Ok(())
}

/// Where a hub command takes what it would ask a terminal for (the value of `secrets set`).
enum Asking {
    /// Typed on this machine: it may read its own terminal.
    Terminal,
    /// Run for another machine, inside the hub: what that machine read and sent, if anything.
    /// Never the hub's own stdin, which is nobody's terminal.
    Carried(Option<String>),
}

/// Run one of the hub's commands with the NyPi home `paths`: in a terminal on the hub, or for a
/// personal machine, its text kept (`nypi_hub::output`), and its errors through `errln!` so
/// they are kept too.
async fn hub_command(
    paths: &Paths,
    cwd: &std::path::Path,
    cli: &Cli,
    asking: Asking,
    nodes: Option<&nypi_hub::nodes::Nodes>,
) -> anyhow::Result<i32> {
    match &cli.command {
        // Run in the daemon, which holds the register of nodes (decision D98).
        Some(Command::Update { node: Some(name), version, .. }) => {
            let nodes = nodes.ok_or_else(|| anyhow::anyhow!("the hub is not running"))?;
            let said = update::update_node(nodes, name, version.clone()).await?;
            nypi_hub::outln!("{name}: {said}");
            return Ok(0);
        }
        Some(Command::Update { all: true, version, include_relay, .. }) => {
            let nodes = nodes.ok_or_else(|| anyhow::anyhow!("the hub is not running"))?;
            return update::update_all(paths, nodes, version.clone(), *include_relay).await;
        }
        Some(Command::Trace { id, days }) => {
            return trace::run(paths, id.as_deref(), *days);
        }
        Some(Command::Tasks { action: None, all }) => return tasks::list(paths, *all),
        Some(Command::Tasks { action: Some(TasksCommand::Show { id }), .. }) => {
            return tasks::show(paths, id);
        }
        Some(Command::Tasks { action: Some(TasksCommand::Cancel { id }), .. }) => {
            return tasks::cancel(paths, id);
        }
        Some(Command::Rate { task, verdict, note, days }) => {
            let paths = paths.clone();
            return match (task, verdict) {
                (None, _) => rate::review(&paths, *days),
                (Some(task), Some(verdict)) => rate::rate(&paths, task, verdict, &note.join(" ")),
                (Some(task), None) => {
                    nypi_hub::errln!(
                        "Say how it was: nypi rate {task} <verdict> [note]   ({})",
                        nypi_core::ledger::Verdict::choices()
                    );
                    Ok(1)
                }
            };
        }
        Some(Command::Scorecard { weeks, as_json }) => {
            let paths = paths.clone();
            let settings = nypi_core::config::Settings::load(&paths, cwd)?;
            return scorecard::run(&paths, &settings, *weeks, *as_json);
        }
        Some(Command::Memory { action }) => {
            let paths = paths.clone();
            // The embedding key, if any, lives in the env files.
            let settings = settings_with_keys(&paths, cwd)?;
            return match action {
                None => memory::list(&paths, &settings, 20),
                Some(MemoryCommand::Search { query, limit, explain }) => {
                    memory::search(&paths, &settings, &query.join(" "), *limit, *explain).await
                }
                Some(MemoryCommand::Add { text, tags, kind }) => {
                    memory::add(&paths, &settings, &text.join(" "), tags.clone(), kind).await
                }
                Some(MemoryCommand::Forget { id }) => memory::forget(&paths, id),
                Some(MemoryCommand::Reembed) => memory::reembed(&paths, &settings).await,
                // This machine's own embedding model: run in `run`, never for another machine.
                Some(MemoryCommand::Model) => anyhow::bail!("`nypi memory model` is about this machine"),
            };
        }
        Some(Command::Review { action: None }) => {
            let paths = paths.clone();
            let settings = nypi_core::config::Settings::load(&paths, cwd)?;
            return review::status(&paths, &settings);
        }
        Some(Command::Schedule { action, all }) => {
            let paths = paths.clone();
            return match action {
                None => scheduler::list(&paths, *all),
                Some(ScheduleCommand::Add {
                    at,
                    every,
                    daily,
                    weekdays,
                    when_file,
                    when_command,
                    changes,
                    repeat,
                    notify,
                    prompt,
                }) => scheduler::add(
                    &paths,
                    cwd,
                    scheduler::AddArgs {
                        at: at.clone(),
                        every: *every,
                        daily: daily.clone(),
                        weekdays: weekdays.clone(),
                        when_file: when_file.clone(),
                        when_command: when_command.clone(),
                        changes: *changes,
                        notify: notify.clone(),
                        prompt: prompt.clone(),
                        repeat: *repeat,
                    },
                ),
                Some(ScheduleCommand::Cancel { id }) => scheduler::cancel(&paths, id),
                Some(ScheduleCommand::Tick) => {
                    let settings = settings_with_keys(&paths, cwd)?;
                    let notifier = notify::Notifier::from_settings(&settings, &paths, cwd, true);
                    scheduler::tick(&paths, notifier).await
                }
            };
        }
        Some(Command::Eval { list: true, .. }) => return eval::list(),
        Some(Command::Secrets { action }) => {
            let paths = paths.clone();
            return match action {
                SecretsCommand::Set { name } => match asking {
                    // Read on the personal machine that asked, and sent over its link (D96).
                    Asking::Carried(Some(value)) => secrets::set_value(&paths, name, &value),
                    Asking::Carried(None) => {
                        anyhow::bail!("`secrets set` sends the value it read on that machine; the hub reads nothing")
                    }
                    Asking::Terminal => secrets::set(&paths, name),
                },
                SecretsCommand::List => secrets::list(&paths),
                SecretsCommand::Rm { name } => secrets::remove(&paths, name),
            };
        }
        Some(Command::Portrait { action }) => {
            let paths = paths.clone();
            return match action {
                None => portrait::list(&paths),
                Some(PortraitCommand::Show { id }) => portrait::show(&paths, id),
                Some(PortraitCommand::Forget { id }) => portrait::forget(&paths, id),
            };
        }
        Some(Command::Reflections { limit }) => {
            return reflections::list(paths, *limit);
        }
        Some(Command::Goals { action }) => {
            let paths = paths.clone();
            match action {
                None => return goals::show(&paths),
                Some(GoalsCommand::Add { text, term, next, due, dir }) => {
                    return goals::add(&paths, term, &text.join(" "), next.clone(), due.clone(), dir.clone());
                }
                Some(GoalsCommand::Done { id }) => return goals::set_done(&paths, id, true),
                Some(GoalsCommand::Reopen { id }) => return goals::set_done(&paths, id, false),
                // A review is a normal run; it continues below.
                Some(GoalsCommand::Review) => {}
            }
        }
        Some(Command::Specialists { action }) => {
            let paths = paths.clone();
            return match action {
                None => specialists::list(&paths, cwd),
                Some(SpecialistsCommand::Show { name }) => specialists::show(&paths, cwd, name),
                Some(SpecialistsCommand::New { name, from }) => specialists::new(&paths, name, from),
                Some(SpecialistsCommand::Run { name, task }) => {
                    specialists::run(&paths, cwd, name, &task.join(" "), cli.json).await
                }
            };
        }
        Some(Command::Devices { action }) => {
            let paths = paths.clone();
            return match action {
                None => machine::devices(&paths),
                Some(DevicesAction::Pending) => machine::pending(&paths),
                Some(DevicesAction::Admit { code, exec_only }) => machine::answer(&paths, code, Some(*exec_only)),
                Some(DevicesAction::Refuse { code }) => machine::answer(&paths, code, None),
                Some(DevicesAction::Remove { name }) => machine::remove(&paths, name).await,
                Some(DevicesAction::Invite { name, exec_only, expires }) => {
                    machine::invite(&paths, name, *exec_only, expires)
                }
            };
        }
        Some(Command::Notices { all }) => return notify::list(paths, *all),
        _ => {}
    }
    anyhow::bail!("not one of the hub's commands")
}

/// How the hub this program starts runs its commands for the user (decision D96): handed to it,
/// not set for the whole process (decision D128).
pub(crate) fn for_hub() -> nypi_hub::protocol::Admin {
    nypi_hub::protocol::Admin::new(admin_runner())
}

/// How the hub runs a command for a personal machine (decision D96): parsed as this program
/// parses its own command line, judged on what was parsed (`carried`), and run by `hub_command`
/// with the hub's home, its text kept.
pub(crate) fn admin_runner() -> nypi_hub::protocol::AdminRunner {
    std::sync::Arc::new(|paths, argv, input, context| {
        Box::pin(async move {
            let cli = match Cli::try_parse_from(std::iter::once("nypi".to_string()).chain(argv)) {
                Ok(cli) => cli,
                Err(error) => return (error.to_string(), 2),
            };
            if let Err(why) = carried(&cli, input.is_some()) {
                return (format!("{why}\n"), 2);
            }
            let cwd = dirs::home_dir().unwrap_or_else(|| paths.home.clone());
            let asking = Asking::Carried(input.map(|hidden| hidden.0));
            let nodes = context.nodes;
            let (result, mut text) =
                nypi_hub::output::capture(hub_command(&paths, &cwd, &cli, asking, nodes.as_deref())).await;
            match result {
                Ok(code) => (text, code),
                Err(error) => {
                    text.push_str(&format!("Error: {error:#}\n"));
                    (text, 1)
                }
            }
        })
    })
}
