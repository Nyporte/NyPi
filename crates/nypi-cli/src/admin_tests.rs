//! The hub's commands from another machine (decision D96), over loopback with three NyPi homes:
//! a personal node's `goals`, `tasks`, and `secrets set` act on the hub's stores (the secret
//! works for `http_request` there and shows up in no output or log); an exec-only node is
//! refused; a command outside the allowlist, or one that would start a run, is refused, however
//! a flag is put among its words.

use std::time::Duration;

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_core::config::Paths;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use nypi_mesh::pairing::{self, Trust, Way};
use nypi_vault::secrets::{Handle, SecretStore};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A receiving terminal whose complete output can be inspected after the command returns.
async fn carried(
    paths: &Paths,
    reach: &nypi_mesh::reach::Reach,
    argv: Vec<String>,
    input: Option<String>,
) -> anyhow::Result<(String, i32)> {
    let mut bytes = Vec::new();
    let code = crate::client::admin(paths, reach, argv, input, &mut bytes).await?;
    Ok((String::from_utf8(bytes)?, code))
}

const SECRET: &str = "sk-carried-0123456789abcdef";

fn runtime(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider) -> Runtime {
    Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap()
}

/// A machine joined to the hub at `address` with an invite, as `trust`.
async fn machine(hub: &Paths, address: &str, name: &str, trust: Trust) -> (tempfile::TempDir, Paths) {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(paths.settings(), r#"{ "envFiles": [], "entry": "http://127.0.0.1:9" }"#).unwrap();
    let code = pairing::invite(hub, name, trust, chrono::Duration::hours(1)).unwrap();
    let ways = [Way::Direct(address.to_string())];
    let joined = pairing::join(&paths, &ways, name, Some(&code), &format!("i-{name}"), |_| {}).await.unwrap();
    nypi_mesh::instance::Instance {
        mode: nypi_mesh::instance::Mode::Node,
        release: None,
        name: joined.name,
        instance_id: format!("i-{name}"),
        epoch: joined.epoch,
        epoch_proof: None,
        hub_fingerprint: joined.hub_fingerprint,
        trust: joined.trust,
        direct: vec![address.to_string()],
        down: false,
    }
    .save(&paths)
    .unwrap();
    (home, paths)
}

/// Answers one request and says what its `Authorization` header was.
async fn echo_once() -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let seen = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = vec![0u8; 8192];
        let n = stream.read(&mut request).await.unwrap();
        let request = String::from_utf8_lossy(&request[..n]).into_owned();
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await;
        request
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase().starts_with("authorization:").then(|| line[14..].trim().to_string())
            })
            .unwrap_or_default()
    });
    (address, seen)
}

#[tokio::test]
async fn the_hubs_commands_run_on_the_hub_from_a_personal_machine_only() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let hub = Paths { home: home.path().to_path_buf() };
    let settings =
        json!({ "sandbox": "off", "envFiles": [], "approval": { "trustedCredentials": { "shop": ["127.0.0.1"] } } });
    std::fs::write(hub.settings(), settings.to_string()).unwrap();
    nypi_mesh::instance::Instance::new_hub(&hub, "mini").unwrap().save(&hub).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let nodes = nypi_hub::nodes::Nodes::open(&hub);
    let shutdown = tokio_util::sync::CancellationToken::new();
    let idle = FauxProvider::new(vec![]);
    tokio::spawn(nypi_hub::daemon::serve_hub(
        runtime(home.path(), work.path(), &idle),
        tokio::net::UnixListener::bind(home.path().join("d.sock")).unwrap(),
        shutdown.clone(),
        None,
        Some(nodes),
        nypi_hub::daemon::Network {
            admin: crate::admin::for_hub(),
            ..nypi_hub::daemon::Network::direct_only(Some(listener))
        },
    ));
    let (_laptop_home, laptop) = machine(&hub, &address, "laptop", Trust::Personal).await;
    let (_vps_home, vps) = machine(&hub, &address, "vps", Trust::ExecOnly).await;
    let reach = nypi_mesh::reach::Reach { lan: None, direct_wait: Duration::from_millis(500) };
    let words = |text: &str| text.split_whitespace().map(str::to_string).collect::<Vec<_>>();

    // Only this personal terminal can confirm that it displayed the hub's outstanding notice.
    let outbox = nypi_core::outbox::Outbox::new(hub.outbox());
    let id = outbox.queue(nypi_core::inspector::AlertLevel::Notice, "scheduler", "Pending reminder", None).unwrap();
    let mut closed: &mut [u8] = &mut [];
    assert!(crate::client::admin(&laptop, &reach, words("notices"), None, &mut closed).await.is_err());
    assert!(outbox.notice(&id).unwrap().seen_by.is_none());
    let (shown, code) = carried(&laptop, &reach, words("notices"), None).await.unwrap();
    assert_eq!(code, 0);
    assert!(shown.contains("Pending reminder"));
    assert_eq!(outbox.notice(&id).unwrap().seen_by.as_deref(), Some("nypi notices"));
    assert!(!carried(&laptop, &reach, words("notices"), None).await.unwrap().0.contains("Pending reminder"));

    // A conversation on a different machine reads the hub's outbox. Closing after its first offer proves no display.
    let first = outbox.queue(nypi_core::inspector::AlertLevel::Notice, "scheduler", "First on hub", None).unwrap();
    let next = outbox.queue(nypi_core::inspector::AlertLevel::Notice, "scheduler", "Next on hub", None).unwrap();
    async fn offer(link: &mut nypi_hub::link::Link) -> String {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let record = link.next().await.unwrap().expect("a notice from the hub");
                if let nypi_hub_proto::FromHub::MissedNotice(notice) = record.body {
                    return notice.id;
                }
            }
        })
        .await
        .unwrap()
    }
    let request = |cmd| nypi_hub_proto::Request::new(None, cmd);
    let read = request(nypi_hub_proto::Command::ReadMissedNotices);
    let mut closed = nypi_hub::link::Link::paired(&laptop, None, true).await.unwrap().unwrap();
    closed.send(&read).await.unwrap();
    assert_eq!(offer(&mut closed).await, first);
    drop(closed);
    assert!(outbox.notice(&first).unwrap().seen_by.is_none());
    let mut reopened = nypi_hub::link::Link::paired(&laptop, None, true).await.unwrap().unwrap();
    reopened.send(&read).await.unwrap();
    assert_eq!(offer(&mut reopened).await, first);
    reopened.send(&request(nypi_hub_proto::Command::NoticeDisplayed { notice: first.clone() })).await.unwrap();
    assert_eq!(offer(&mut reopened).await, next);
    assert_eq!(outbox.notice(&first).unwrap().seen_by.as_deref(), Some("terminal"));
    assert!(outbox.notice(&next).unwrap().seen_by.is_none());
    assert!(!laptop.outbox().exists());
    drop(reopened);

    // Goals and tasks act on the hub's stores.
    let (said, code) = carried(&laptop, &reach, words("goals add ship the site --term medium"), None).await.unwrap();
    assert_eq!(code, 0, "{said}");
    let (goals, code) = carried(&laptop, &reach, words("goals"), None).await.unwrap();
    assert_eq!(code, 0);
    assert!(goals.contains("ship the site"), "{goals}");
    let hub_goals = std::fs::read_to_string(nypi_core::goals::goals_path(&hub.home)).unwrap_or_default();
    assert!(hub_goals.contains("ship the site"), "kept on the hub: {hub_goals}");
    assert!(!nypi_core::goals::goals_path(&laptop.home).exists(), "and not on the laptop");
    let (_, code) = carried(&laptop, &reach, words("tasks"), None).await.unwrap();
    assert_eq!(code, 0);

    // A secret read on the laptop is stored on the hub, and works there; its value is in no
    // output or log.
    let (said, code) = carried(&laptop, &reach, words("secrets set shop/key"), Some(SECRET.into())).await.unwrap();
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("Stored cred://shop/key") && !said.contains(SECRET), "{said}");
    let handle = Handle::parse("shop/key").unwrap();
    assert_eq!(SecretStore::open(&hub.home).unwrap().get(&handle).unwrap().unwrap().expose(), SECRET);
    assert!(!laptop.secrets().exists(), "nothing stored on the laptop");
    let (listed, _) = carried(&laptop, &reach, words("secrets list"), None).await.unwrap();
    assert!(listed.contains("cred://shop/key") && !listed.contains(SECRET), "{listed}");
    let (server, seen) = echo_once().await;
    let faux = FauxProvider::new(vec![
        FauxResponse::tool_call(
            "h1",
            "http_request",
            json!({ "url": format!("http://{server}/orders"), "auth": { "type": "bearer", "cred": "cred://shop/key" } }),
        ),
        FauxResponse::text("Done: asked the shop."),
    ]);
    let mut on_hub = runtime(home.path(), work.path(), &faux);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = on_hub.prompt("check the orders", &tx).await.unwrap();
    assert_eq!(seen.await.unwrap(), format!("Bearer {SECRET}"), "used by http_request on the hub");
    assert!(!serde_json::to_string(&outcome.new_messages).unwrap().contains(SECRET));
    for folder in ["logs", "audit", "run", "devices"] {
        let mut text = String::new();
        for entry in walk(&hub.home.join(folder)) {
            text.push_str(&String::from_utf8_lossy(&std::fs::read(entry).unwrap_or_default()));
        }
        assert!(!text.contains(SECRET), "the value in the hub's {folder}");
    }

    // An exec-only machine is refused, by the hub too; and so is what is not on the allowlist,
    // or would start a run.
    let refused = carried(&vps, &reach, words("tasks"), None).await.unwrap_err();
    assert!(format!("{refused:#}").contains("exec-only"), "{refused:#}");
    let refused = carried(&vps, &reach, words("update --all"), None).await.unwrap_err();
    assert!(format!("{refused:#}").contains("exec-only"), "a fleet update from an exec-only machine: {refused:#}");
    let (said, code) = carried(&laptop, &reach, words("update"), None).await.unwrap();
    assert_eq!(code, 2, "{said}");
    let (said, code) = carried(&laptop, &reach, words("hub here"), None).await.unwrap();
    assert_eq!(code, 2);
    assert!(said.contains("not one of the hub's commands"), "{said}");
    let (said, code) = carried(&laptop, &reach, words("goals review"), None).await.unwrap();
    assert_eq!(code, 2, "{said}");
    let (said, code) = carried(&laptop, &reach, words("secrets set shop/other"), None).await.unwrap();
    assert_eq!(code, 2, "a value read here, or nothing: {said}");
    shutdown.cancel();
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[test]
fn the_allowlist_names_the_hubs_commands() {
    let words = |text: &str| text.split_whitespace().map(str::to_string).collect::<Vec<_>>();
    let allowed = nypi_hub::protocol::admin_allowed;
    assert!(allowed(&words("tasks"), false).is_ok());
    assert!(allowed(&words("devices pending"), false).is_ok());
    assert!(allowed(&words("eval --list"), false).is_ok());
    assert!(allowed(&words("eval"), false).is_err(), "a benchmark run stays here");
    assert!(allowed(&words("status"), false).is_err());
    assert!(allowed(&words("specialists run x"), false).is_err());
    assert!(allowed(&words("secrets set a/b"), true).is_ok());
    assert!(allowed(&words("update --node vps --version v0.4.1"), false).is_ok());
    assert!(allowed(&words("update --all"), false).is_ok());
    assert!(allowed(&words("update"), false).is_err(), "plain update is about the machine it is typed on");
    assert!(allowed(&words("update --check"), false).is_err());
    // The review by its name, and by the one it had before (decision D149): the same answer.
    for name in ["review", "dmn"] {
        assert!(allowed(&words(name), false).is_ok(), "{name}");
        assert!(
            allowed(&words(&format!("{name} run")), false).is_err(),
            "{name} run is asked of the hub it is typed on"
        );
    }
}

/// Every command this program has is in exactly one place of the hub's table, and the table names
/// nothing this program has not: a new command cannot be forgotten there. A name a command had
/// before is an alias of it here and an older name in the hub's table, never a command of its own.
#[test]
fn every_command_is_carried_or_not() {
    use clap::CommandFactory as _;
    use nypi_hub::protocol::{ADMIN_COMMANDS, NOT_CARRIED, OLDER_NAMES, command_named};
    let program = crate::cli::Cli::command();
    for command in program.get_subcommands() {
        for alias in command.get_all_aliases() {
            assert_eq!(command_named(alias), command.get_name(), "the hub's table does not know nypi {alias}");
        }
    }
    for (older, now) in OLDER_NAMES {
        let command = program.find_subcommand(now).unwrap_or_else(|| panic!("nypi {now} is not a command"));
        assert!(command.get_all_aliases().any(|alias| alias == *older), "nypi {older} does not reach nypi {now}");
        assert!(command.get_visible_aliases().next().is_none(), "nypi {now} is shown under one name");
        assert!(program.get_subcommands().all(|command| command.get_name() != *older), "nypi {older} is its own");
    }
    assert_eq!(command_named("review"), "review");
    let mut known = std::collections::BTreeSet::new();
    for command in program.get_subcommands() {
        let name = command.get_name();
        let carried = ADMIN_COMMANDS.iter().filter(|entry| **entry == name).count();
        let not = NOT_CARRIED.iter().filter(|entry| **entry == (name, "")).count();
        assert_eq!(carried + not, 1, "nypi {name}: in ADMIN_COMMANDS or NOT_CARRIED, once");
        known.insert((name, ""));
        known.extend(command.get_subcommands().map(|sub| (name, sub.get_name())));
    }
    for name in ADMIN_COMMANDS {
        assert!(known.contains(&(*name, "")), "ADMIN_COMMANDS names nypi {name}, which is not a command");
    }
    for (index, entry) in NOT_CARRIED.iter().enumerate() {
        let (name, sub) = entry;
        assert!(known.contains(entry), "NOT_CARRIED names nypi {name} {sub}, which is not a command");
        assert!(!NOT_CARRIED[..index].contains(entry), "NOT_CARRIED names nypi {name} {sub} twice");
        assert!(sub.is_empty() || ADMIN_COMMANDS.contains(name), "nypi {name} is not carried, nor any part of it");
    }
}

/// The table and the judgement on the parsed command (`hub_use`) say the same of every command
/// and subcommand. Each is tried with what it needs at least; a new one needs a line here.
#[test]
fn the_table_and_the_parsed_judgement_agree() {
    use clap::{CommandFactory as _, Parser as _};
    use nypi_hub::protocol::{ADMIN_COMMANDS, NOT_CARRIED};
    // What a line needs to parse, or to be the form of the command that is carried.
    let needs = |name: &str, sub: &str| match (name, sub) {
        ("eval", _) => "--list",
        ("update", "") => "--all",
        ("update", "sign") => "manifest.json --key key",
        ("schedule", "add") => "--every 60 --prompt x",
        ("goals", "add") => "x --term medium",
        ("mcp-bridge", _) => "http://127.0.0.1:9",
        ("devices", "admit" | "refuse") => "123456",
        ("devices", "remove" | "invite")
        | ("goals", "done" | "reopen")
        | ("memory", "add" | "search" | "forget")
        | ("portrait", "show" | "forget")
        | ("schedule", "cancel")
        | ("secrets", "set" | "rm")
        | ("send", _)
        | ("specialists", "show" | "new" | "run")
        | ("tasks", "show" | "resume" | "cancel") => "a/b",
        _ => "",
    };
    let mut tried = 0;
    for command in crate::cli::Cli::command().get_subcommands() {
        let name = command.get_name();
        let alone = (!command.is_subcommand_required_set()).then_some("");
        for sub in alone.into_iter().chain(command.get_subcommands().map(|sub| sub.get_name())) {
            let line = format!("nypi {name} {sub} {}", needs(name, sub));
            let Ok(cli) = crate::cli::Cli::try_parse_from(line.split_whitespace()) else {
                // Nothing of a command that is not carried is: its own subcommands need no line.
                assert!(!ADMIN_COMMANDS.contains(&name), "{line} does not parse: say what it needs");
                continue;
            };
            let table = ADMIN_COMMANDS.contains(&name) && !NOT_CARRIED.contains(&(name, sub));
            let parsed = crate::admin::hub_use(&cli) == crate::admin::HubUse::Carried;
            assert_eq!(table, parsed, "{line}: the table says carried={table}, hub_use {parsed}");
            tried += 1;
        }
    }
    assert!(tried > 50, "only {tried} lines were tried");
}

/// The command line `words` as this program parses it, judged as the hub judges a carried
/// command; a line it cannot parse is refused too.
fn judged(words: &[&str], input: bool) -> Result<(), String> {
    use clap::Parser as _;
    let cli = crate::cli::Cli::try_parse_from(std::iter::once("nypi").chain(words.iter().copied()))
        .map_err(|error| format!("unparsed: {error}"))?;
    crate::admin::carried(&cli, input)
}

/// Decision D151: `rate` and `scorecard` name no command any more. Typed on this machine they are
/// words for Lucia, as any words after `nypi` are (docs/usage.md says so); with one of their old
/// flags they are no command line at all.
#[test]
fn a_retired_command_is_words_like_any_others() {
    use clap::Parser as _;
    for words in [&["rate", "t-1", "good"][..], &["scorecard"], &["hello", "there"]] {
        let cli = crate::cli::Cli::try_parse_from(std::iter::once("nypi").chain(words.iter().copied())).unwrap();
        assert!(cli.command.is_none(), "nypi {} names a command", words.join(" "));
        assert_eq!(cli.prompt, words, "the words are the prompt");
    }
    for words in [&["scorecard", "--weeks", "2"][..], &["rate", "--days", "7"]] {
        assert!(
            crate::cli::Cli::try_parse_from(std::iter::once("nypi").chain(words.iter().copied())).is_err(),
            "nypi {} parsed",
            words.join(" ")
        );
    }
}

/// Decision D96: what the hub runs for another machine is judged on the parsed command, so a
/// run's flag put anywhere (before the command, between its words, after them) cannot carry a
/// subcommand that starts a run, works on the hub's own machine, or reads the hub's stdin.
#[test]
fn a_flag_anywhere_carries_nothing_the_allowlist_leaves_out() {
    let smuggled: &[(&[&str], bool)] = &[
        (&["specialists", "--no-session", "run", "x", "do", "it"], false),
        (&["specialists", "run", "--no-session", "x", "do", "it"], false),
        (&["--no-session", "specialists", "run", "x"], false),
        (&["specialists", "--model", "faux/faux-1", "detect"], false),
        (&["schedule", "--no-session", "add", "--every", "60", "--notify", "hi"], false),
        (&["schedule", "list", "--no-session"], false),
        (&["secrets", "--no-session", "set", "a/b"], false),
        (&["secrets", "set", "--no-session", "a/b"], false),
        (&["secrets", "--no-session", "set", "a/b"], true),
        (&["secrets", "set", "a/b"], false),
        (&["goals", "--tui", "review"], false),
        (&["goals", "review"], false),
        (&["dmn", "--no-session", "run"], false),
        (&["review", "--no-tui", "run"], false),
        (&["review", "run"], false),
        (&["tasks", "--all", "resume", "t-1"], false),
        (&["tasks", "resume", "t-1", "--all"], false),
        (&["memory", "--chat-model", "faux/faux-1", "model"], false),
        (&["eval", "--model", "faux/faux-1"], false),
        (&["eval", "--scenario", "x"], false),
        (&["update"], false),
        (&["update", "--check"], false),
        (&["update", "--node", "vps", "--allow-unsigned"], false),
        (&["update", "rollback", "--all"], false),
        (&["tasks", "--no-session"], false),
        (&["tasks", "--on", "laptop"], false),
        (&["schedule", "add", "--at", "2026-12-01 09:00", "--notify", "hi", "--on", "laptop"], false),
        (&["tasks", "--at", "/tmp"], false),
        (&["--unattended", "goals"], false),
        (&["notices", "--all", "-m", "faux/faux-1"], false),
        // Retired with the scorecard (decision D151): no command of the hub's now.
        (&["rate", "t-1", "good"], false),
        (&["rate", "--days", "7"], false),
        (&["scorecard", "--json"], false),
        (&["hub", "here"], false),
        (&["status"], false),
        (&["send", "hello"], false),
        (&["hello", "there"], false),
    ];
    for (words, input) in smuggled {
        assert!(judged(words, *input).is_err(), "carried: nypi {}", words.join(" "));
    }

    let allowed: &[(&[&str], bool)] = &[
        (&["tasks"], false),
        (&["tasks", "--all"], false),
        (&["tasks", "show", "t-1"], false),
        (&["tasks", "cancel", "t-1"], false),
        (&["goals"], false),
        (&["goals", "add", "ship", "the", "site", "--term", "medium"], false),
        (&["goals", "done", "g-1"], false),
        (&["schedule"], false),
        (&["schedule", "--all"], false),
        (&["schedule", "add", "--at", "2026-12-01 09:00", "--notify", "hi"], false),
        (&["schedule", "add", "--every", "60", "--prompt", "check the backups"], false),
        (&["schedule", "cancel", "s-1"], false),
        (&["secrets", "set", "a/b"], true),
        (&["secrets", "list"], false),
        (&["secrets", "rm", "a/b"], false),
        (&["memory"], false),
        (&["memory", "search", "the", "site", "--limit", "3"], false),
        (&["review"], false),
        (&["dmn"], false),
        (&["portrait"], false),
        (&["specialists"], false),
        (&["specialists", "new", "x", "--from", "codex"], false),
        (&["reflections", "--limit", "3"], false),
        (&["notices", "--all"], false),
        (&["trace"], false),
        (&["eval", "--list"], false),
        (&["devices", "admit", "123456", "--exec-only"], false),
        (&["update", "--node", "vps", "--version", "v0.4.1"], false),
        (&["update", "--all"], false),
    ];
    for (words, input) in allowed {
        assert_eq!(judged(words, *input), Ok(()), "refused: nypi {}", words.join(" "));
        // The hub's first filter lets each through to that judgement.
        let argv: Vec<String> = words.iter().map(|word| word.to_string()).collect();
        assert!(nypi_hub::protocol::admin_allowed(&argv, *input).is_ok(), "filtered: nypi {}", words.join(" "));
    }
}

/// The hub's runner itself refuses a smuggled command before anything of it runs: no stdin is
/// read, no secret is stored, no run starts; its refusal is the text sent back, with code 2.
#[tokio::test]
async fn the_hubs_runner_refuses_a_smuggled_command_before_it_runs() {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(paths.settings(), r#"{ "envFiles": [] }"#).unwrap();
    let runner = crate::admin::admin_runner();
    let words = |text: &str| text.split_whitespace().map(str::to_string).collect::<Vec<_>>();
    for line in [
        "secrets --no-session set a/b",
        "secrets set a/b",
        "review --no-session run",
        "specialists --no-session run x do it",
        "goals --no-tui review",
        "tasks --all resume t-1",
        // As a node whose program is older than decision D151 still sends them.
        "rate t-1 good",
        "scorecard --weeks 2",
    ] {
        let context = nypi_hub::protocol::AdminContext::default();
        let (said, code) = runner(paths.clone(), words(line), None, context).await;
        assert_eq!(code, 2, "nypi {line}: {said}");
        assert!(!said.is_empty(), "nypi {line} says why");
    }
    assert!(!paths.secrets().exists() && !paths.secrets_key().exists(), "nothing was stored");
    assert!(!paths.ledger().exists(), "no run started");

    // What is allowed still runs, and its errors come back in its text.
    let context = nypi_hub::protocol::AdminContext::default();
    let (said, code) = runner(paths.clone(), words("tasks show t-1"), None, context).await;
    assert_eq!(code, 1, "{said}");
    assert!(said.contains("No task t-1 in the ledger"), "the error is kept: {said}");
    let hidden = Some(nypi_hub::protocol::Hidden(SECRET.into()));
    let context = nypi_hub::protocol::AdminContext::default();
    let (said, code) = runner(paths.clone(), words("secrets set shop/key"), hidden, context).await;
    assert_eq!(code, 0, "{said}");
    assert!(!said.contains(SECRET));
}
