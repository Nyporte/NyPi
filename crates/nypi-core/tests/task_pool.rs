//! Principal, observer, worker (decisions D78, D84), with scripted models that answer by what
//! they are asked: a task with a brief gets a workspace that stays in the worker's view; a
//! second task works beside the first; the observer of a run's course steers it once and is
//! otherwise silent; and the Principal sends a report that falls short back before the user
//! hears of it. Chat, in front, only hands the owner's message up and phrases what comes down.

#[path = "fixtures/native.rs"]
mod native;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_ai::{Context, Message, StopReason, text_of};
use nypi_core::chat::{self, ChatOptions, ModuleEvent};
use nypi_core::config::Paths;
use nypi_core::pulse::PulseSource;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use nypi_core::status::StatusKind;
use nypi_core::task_pool::{TaskBrief, TaskPool};
use nypi_core::worker::WorkerEvent;
use serde_json::json;
use tokio::sync::mpsc;

fn runtime(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider) -> Runtime {
    native::enable(home, &["principal", "tasks"]);
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    runtime
}

async fn next(events: &mut mpsc::UnboundedReceiver<ModuleEvent>) -> ModuleEvent {
    tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event in time").expect("open")
}

/// Everything a request holds, as text: the prompt, its sections, and every message.
fn seen(ctx: &Context) -> String {
    format!("{}\n{:?}", ctx.system_prompt, ctx.messages)
}

/// The text of the last message a user (or the harness, as the user) said.
fn last_said(ctx: &Context) -> String {
    ctx.messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::User(user) => Some(text_of(&user.content)),
            _ => None,
        })
        .unwrap_or_default()
}

/// What opened a Principal's activation.
fn first_said(ctx: &Context) -> String {
    let opening = ctx
        .messages
        .iter()
        .find_map(|m| match m {
            Message::User(user) => Some(text_of(&user.content)),
            _ => None,
        })
        .unwrap_or_default();
    nypi_core::principal::activation_text(&opening).to_string()
}

/// Chat that hands every message up, says "On it.", and tells the owner the first fact of what
/// the Principal sends down.
fn relaying_chat() -> FauxProvider {
    FauxProvider::answering(|ctx| {
        let said = last_said(ctx);
        Some(if said.contains("[The Principal asks you") {
            let fact = said.split("What they must hear:\n- ").nth(1).and_then(|rest| rest.lines().next());
            FauxResponse::text(fact.unwrap_or("Something happened."))
        } else {
            FauxResponse::text("On it.\n[[PRINCIPAL]]")
        })
    })
}

fn chat_options(chat: &FauxProvider, principal: &FauxProvider) -> ChatOptions {
    ChatOptions { stream_fn: Some(chat.stream_fn()), principal_stream_fn: Some(principal.stream_fn()), reads: None }
}

fn tool_results(ctx: &Context) -> usize {
    ctx.messages.iter().filter(|m| matches!(m, Message::ToolResult(_))).count()
}

/// Whether the request's last message is a tool's result: the model is mid-turn.
fn after_a_tool(ctx: &Context) -> bool {
    matches!(ctx.messages.last(), Some(Message::ToolResult(_)))
}

fn workspace_in(text: &str) -> Option<String> {
    let at = text.find("10-workspaces/")?;
    let path: String = text[at..].chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '/')).collect();
    Some(path.trim_end_matches('/').to_string())
}

#[tokio::test]
async fn a_task_with_a_brief_gets_a_workspace_that_stays_in_view() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let worker_model = FauxProvider::answering(|ctx| {
        let workspace = workspace_in(&seen(ctx)).expect("the worker is told its workspace");
        Some(match tool_results(ctx) {
            0 => FauxResponse::tool_call(
                "w1",
                "vault_write",
                json!({
                    "path": format!("{workspace}/findings.md"),
                    "mode": "append",
                    "content": "- Falsified: the duplicate rows do not come from the retry storm.\n",
                }),
            ),
            _ => {
                FauxResponse::text("The importer keys rows by source id now [t1].\n\nDone: the importer is idempotent.")
            }
        })
    });
    let principal_model = FauxProvider::answering(|ctx| {
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Started it.")
        } else {
            FauxResponse::tool_call(
                "c1",
                "start_task",
                json!({
                    "title": "Idempotent importer",
                    "instruction": "Make the nightly importer idempotent: running it twice must not duplicate rows.",
                    "done_when": "the reproduction test that runs the import twice passes",
                    "bounds": "do not touch the production database",
                }),
            )
        })
    });
    let runtime = runtime(home.path(), work.path(), &worker_model);
    let (chat, mut events) = chat::start(runtime, chat_options(&relaying_chat(), &principal_model));
    chat.say("The importer duplicates rows when it runs twice. Fix it.");
    // The Principal's task runs in a runtime of its own beside the conversation's (D104).
    let (task, outcome) = loop {
        if let ModuleEvent::Worker(WorkerEvent::Settled { task: Some(task), outcome, .. }) = next(&mut events).await {
            break (task, outcome.unwrap());
        }
    };
    assert_eq!(outcome.status.kind, StatusKind::Done);

    // The activation's story names the task its `start_task` call began, by the id the tool
    // gave in its result (decision D150): nobody reads it out of the reply's words.
    let paths = Paths { home: home.path().to_path_buf() };
    let started = Instant::now();
    let began = loop {
        let named = nypi_core::principal::activation_lines(&paths).iter().find_map(|line| {
            nypi_core::principal::read_activation(&paths, &line.id).unwrap().into_iter().find_map(|event| match event {
                nypi_core::principal::ActivationEvent::ToolResult { tool, task, output, .. }
                    if tool == "start_task" =>
                {
                    Some((task, output))
                }
                _ => None,
            })
        });
        match named {
            Some(named) => break named,
            None if started.elapsed() > Duration::from_secs(10) => panic!("the story holds no start_task result"),
            None => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    };
    assert_eq!(began.0.as_deref(), Some(task.0.as_str()), "{began:?}");
    assert!(began.1.starts_with(&format!("Started task {task}")), "the words still say it to the model: {began:?}");

    // The workspace is in the vault, with the brief as the principal wrote it.
    let workspaces = home.path().join("vault/10-workspaces");
    let folder = std::fs::read_dir(&workspaces).unwrap().next().unwrap().unwrap().path();
    assert!(folder.file_name().unwrap().to_string_lossy().ends_with("-idempotent-importer"), "{folder:?}");
    let brief = std::fs::read_to_string(folder.join("brief.md")).unwrap();
    assert!(brief.contains("## Done when\nthe reproduction test that runs the import twice passes"), "{brief}");
    assert!(brief.contains("## Stop before\ndo not touch the production database"));
    let findings = std::fs::read_to_string(folder.join("findings.md")).unwrap();
    assert!(findings.contains("Falsified: the duplicate rows do not come from the retry storm."));

    // The worker was given the contract, and saw the workspace pinned in its prompt: the brief
    // from the first turn, and what it wrote to findings.md from the turn after it wrote it.
    let requests = worker_model.requests();
    let first = seen(&requests[0]);
    assert!(first.contains("Done when: the reproduction test that runs the import twice passes"), "{first}");
    assert!(first.contains("<task_workspace>") && first.contains("## brief.md") && first.contains("## findings.md"));
    assert!(!first.contains("retry storm"));
    assert!(seen(&requests[1]).contains("Falsified: the duplicate rows do not come from the retry storm."));
    assert!(chat.pool().views().is_empty(), "without a review the task is through when it settles");
}

#[tokio::test]
async fn a_second_task_works_beside_the_first_up_to_the_limit() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(home.path().join("settings.json"), r#"{ "tasks": { "maxConcurrent": 2 }, "sandbox": "off" }"#)
        .unwrap();
    let worker_model = FauxProvider::answering(|ctx| {
        let task = seen(ctx);
        Some(if task.contains("the slow one") {
            match tool_results(ctx) {
                0 => FauxResponse::tool_call("s1", "bash", json!({ "command": "sleep 1.5; echo slow" })),
                _ => FauxResponse::text("Done: the slow one is through."),
            }
        } else {
            FauxResponse::text("Done: the quick one is through.")
        })
    });
    // One activation starts three tasks: the first two get a runtime each beside the
    // conversation's (the Principal's tasks always do, decision D104), the third is over the limit.
    let principal_model = FauxProvider::answering(|ctx| {
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Started what fits.")
        } else {
            FauxResponse {
                steps: ["Do the slow one.", "Do the quick one.", "Do a third one."]
                    .iter()
                    .enumerate()
                    .map(|(n, task)| FauxStep::ToolCall {
                        id: format!("c{n}"),
                        name: "start_task".into(),
                        arguments: json!({ "instruction": format!("{task} (the {} one)", ["slow", "quick", "third"][n]) }),
                    })
                    .collect(),
                stop_reason: StopReason::ToolUse,
                error: None,
            }
        })
    });
    let runtime = runtime(home.path(), work.path(), &worker_model);
    let (chat, mut events) = chat::start(runtime, chat_options(&relaying_chat(), &principal_model));
    chat.say("Three things, please.");
    let mut order = Vec::new();
    while order.len() < 3 {
        match next(&mut events).await {
            ModuleEvent::Worker(WorkerEvent::Settled { task: None, .. }) => {
                panic!("a task of the Principal's ran in the conversation's own worker")
            }
            ModuleEvent::Worker(WorkerEvent::Settled { task: Some(task), outcome, .. }) => {
                assert!(task.0.starts_with("t-"));
                order.push(outcome.unwrap().status.text);
            }
            _ => {}
        }
    }
    assert_eq!(
        order,
        ["the quick one is through.", "the quick one is through.", "the slow one is through."],
        "the queued round takes the first released slot"
    );
    // Each ran as a task of its own in the ledger, in a session of its own.
    let tasks = nypi_core::ledger::Ledger::new(Paths { home: home.path().to_path_buf() }.ledger()).load();
    assert_eq!(tasks.len(), 3);
    let sessions: std::collections::BTreeSet<&str> = tasks.values().map(|task| task.session_id.as_str()).collect();
    assert_eq!(sessions.len(), 3);
}

#[tokio::test]
async fn the_observer_steers_a_run_in_a_rut_and_is_silent_otherwise() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let settings = json!({ "thinking": { "enabled": true, "workerCadenceTurns": 2 }, "sandbox": "off" });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    let looks = Arc::new(AtomicUsize::new(0));
    let model = FauxProvider::answering({
        let looks = looks.clone();
        move |ctx| {
            // The observer's question, told from the worker's by its system prompt.
            if ctx.system_prompt.contains("watches a working agent's course") {
                let look = looks.fetch_add(1, Ordering::SeqCst);
                let asked = last_said(ctx);
                assert!(asked.contains("curl -sf http://127.0.0.1:9/feed -> FAILED"), "the digest: {asked}");
                return Some(FauxResponse::text(&match look {
                    0 => json!({
                        "assessment": "It keeps fetching the same dead endpoint.",
                        "steer": "The endpoint has refused twice. Read the cached copy in feed.json instead of fetching again."
                    })
                    .to_string(),
                    _ => json!({ "assessment": "It changed course.", "steer": "" }).to_string(),
                }));
            }
            let noted = seen(ctx).contains("[Metacognitive note]");
            Some(match (noted, tool_results(ctx)) {
                (true, _) if !seen(ctx).contains("cat feed.json") => {
                    FauxResponse::tool_call("r1", "bash", json!({ "command": "cat feed.json" }))
                }
                (true, _) => {
                    FauxResponse::text("The feed has 3 items [t9].\n\nDone: read the feed from its cached copy.")
                }
                (false, n) if n < 40 => FauxResponse::tool_call(
                    &format!("f{n}"),
                    "bash",
                    json!({ "command": "curl -sf http://127.0.0.1:9/feed" }),
                ),
                _ => FauxResponse::text("Failed: the endpoint never answered."),
            })
        }
    });
    std::fs::write(work.path().join("feed.json"), r#"{"items":[1,2,3]}"#).unwrap();
    let mut runtime = runtime(home.path(), work.path(), &model);
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = runtime.prompt("How many items are in the feed?", &tx).await.unwrap();
    assert_eq!(outcome.status.kind, StatusKind::Done, "{}", outcome.answer);
    assert!(outcome.answer.contains("cached copy"));

    // One steer, read by the worker as a note that is not the user's; a sound course gets none.
    let notes: Vec<String> = outcome
        .new_messages
        .iter()
        .filter_map(|m| match m {
            Message::User(user) if text_of(&user.content).starts_with("[Metacognitive note]") => {
                Some(text_of(&user.content))
            }
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("not the user speaking") && notes[0].contains("feed.json"));
    assert!(looks.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn the_principal_sends_a_shallow_report_back_before_the_user_hears_of_it() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let settings = json!({ "chat": { "model": "faux/faux-1", "review": "always" }, "sandbox": "off" });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    let worker_model = FauxProvider::answering(|ctx| {
        let sent_back = seen(ctx).contains("[Review of your report on this task");
        Some(match (sent_back, after_a_tool(ctx)) {
            // The first report claims Done with nothing run.
            (false, _) => FauxResponse::text("I changed the parser.\n\nDone: the bug is fixed."),
            (true, false) => {
                FauxResponse::tool_call("t1", "bash", json!({ "command": "echo 'test result: ok. 12 passed'" }))
            }
            (true, true) => {
                FauxResponse::text("The suite passes [t1].\n\nDone: the fix is verified by the test suite.")
            }
        })
    });
    let principal_model = FauxProvider::answering(|ctx| {
        let opened = first_said(ctx);
        Some(if opened.starts_with("[A task settled") {
            let task = opened
                .split("Task: ")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or_default()
                .to_string();
            match (opened.contains("Sent back so far: 0 time(s)"), after_a_tool(ctx)) {
                (true, false) => FauxResponse::tool_call(
                    "c2",
                    "continue_task",
                    json!({ "task_id": task, "critique": "Nothing was run. Run the test suite and cite its result." }),
                ),
                (false, false) => FauxResponse::tool_call(
                    "c3",
                    "stimulate_chat",
                    json!({
                        "kind": "result",
                        "headline": "The parser is fixed",
                        "must_convey": ["The parser bug is fixed, and the test suite passes."],
                    }),
                ),
                (_, true) => FauxResponse::text("Reviewed."),
            }
        } else if after_a_tool(ctx) {
            FauxResponse::text("Started it.")
        } else {
            FauxResponse::tool_call(
                "c1",
                "start_task",
                json!({ "instruction": "Fix the date parser bug.", "done_when": "the test suite passes" }),
            )
        })
    });
    let runtime = runtime(home.path(), work.path(), &worker_model);
    let (chat, mut events) = chat::start(runtime, chat_options(&relaying_chat(), &principal_model));
    chat.say("The date parser is broken, fix it.");

    let (mut replies, mut verdicts, mut settled) = (Vec::new(), Vec::new(), 0);
    while verdicts.len() < 2 || replies.len() < 2 {
        match next(&mut events).await {
            ModuleEvent::Replied { text, .. } => replies.push(text),
            ModuleEvent::Reviewed { accepted, said, round, .. } => verdicts.push((accepted, said, round)),
            ModuleEvent::Worker(WorkerEvent::Settled { task: Some(_), .. }) => settled += 1,
            _ => {}
        }
    }
    // Sent back once, in silence; then accepted, and told in chat's voice.
    assert_eq!(verdicts, [(false, false, 1), (true, true, 1)]);
    assert_eq!(settled, 2, "the worker ran twice");
    assert_eq!(
        replies,
        ["On it.", "The parser bug is fixed, and the test suite passes."],
        "the user never saw the shallow report"
    );
    // The review was shown the brief and what the harness could verify of the report.
    let first_review =
        principal_model.requests().iter().map(first_said).find(|said| said.starts_with("[A task settled")).unwrap();
    assert!(first_review.contains("Done when: the test suite passes"), "{first_review}");
    assert!(first_review.contains("Status the worker reported: Done: the bug is fixed."));
    assert!(first_review.contains("The report cites no tool result."), "{first_review}");
    // The worker kept its context for the second round, in the same runtime beside the
    // conversation's; one task, under one id, sent back once (decision D129).
    let tasks = nypi_core::ledger::Ledger::new(Paths { home: home.path().to_path_buf() }.ledger()).load();
    assert_eq!(tasks.len(), 1);
    let task = tasks.values().next().unwrap();
    assert_eq!((task.round, task.state), (1, nypi_core::ledger::TaskState::Done));
    assert!(chat.pool().views().is_empty(), "accepted, the task leaves the pool");
}

/// The worker's dossier (decision D87): a task with a workspace that reports Done without a
/// report.md is sent back once to write one; the review reads report.md, with the manifest the
/// harness drew from the session beside it (the cited call, and the file change nothing
/// checked), and the Principal reads a step in full with inspect_task_evidence.
#[tokio::test]
async fn a_task_ends_with_its_report_and_the_review_sees_the_manifest_beside_it() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let settings = json!({
        "chat": { "model": "faux/faux-1", "review": "always" },
        "tasks": { "requireReport": "always" },
        "sandbox": "off",
    });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    let worker_model = FauxProvider::answering(|ctx| {
        let workspace = workspace_in(&seen(ctx)).expect("the worker is told its workspace");
        let nudged = last_said(ctx).starts_with("[NyPi harness] Before this task settles");
        Some(match (nudged, after_a_tool(ctx)) {
            (false, false) => {
                FauxResponse::tool_call("w1", "write", json!({ "path": "notes.txt", "content": "renews 2027-03-01" }))
            }
            (false, true) => FauxResponse::text("Wrote notes.txt [t1].\n\nDone: the note is written."),
            (true, false) => FauxResponse::tool_call(
                "w2",
                "vault_write",
                json!({
                    "path": format!("{workspace}/report.md"),
                    "content": "# Report\n\n## Contract Check\n- notes.txt holds the renewal date [t1]\n\n## Key Findings & \
                                Deliverables\n- notes.txt [t1]\n\n## Falsified Paths & Residual Risks\n- none\n",
                }),
            ),
            (true, true) => FauxResponse::text("Report written.\n\nDone: the note is written [t1]."),
        })
    });
    let principal_model = FauxProvider::answering(|ctx| {
        let opened = first_said(ctx);
        Some(if opened.starts_with("[A task settled") {
            let task =
                opened.split("Task: ").nth(1).and_then(|rest| rest.split_whitespace().next()).unwrap_or_default();
            match tool_results(ctx) {
                0 => FauxResponse::tool_call("p2", "inspect_task_evidence", json!({ "task_id": task, "refs": ["t1"] })),
                1 => FauxResponse::tool_call(
                    "p3",
                    "stimulate_chat",
                    json!({ "kind": "result", "headline": "Noted", "must_convey": ["The renewal date is in notes.txt."] }),
                ),
                _ => FauxResponse::text("Reviewed."),
            }
        } else if after_a_tool(ctx) {
            FauxResponse::text("Started it.")
        } else {
            FauxResponse::tool_call(
                "p1",
                "start_task",
                json!({ "instruction": "Write the renewal date to notes.txt.", "done_when": "notes.txt holds it" }),
            )
        })
    });
    native::enable(home.path(), &["principal", "tasks"]);
    let runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(Paths { home: home.path().to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(worker_model.stream_fn()),
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap();
    let (chat, mut events) = chat::start(runtime, chat_options(&relaying_chat(), &principal_model));
    chat.say("Note down when Atlas renews.");
    loop {
        if let ModuleEvent::Reviewed { accepted, .. } = next(&mut events).await {
            assert!(accepted);
            break;
        }
    }
    let nudges =
        worker_model.requests().iter().filter(|ctx| last_said(ctx).contains("Before this task settles")).count();
    assert_eq!(nudges, 2, "asked once, and the vault_write it answered with");
    let review =
        principal_model.requests().iter().map(first_said).find(|said| said.starts_with("[A task settled")).unwrap();
    assert!(review.contains("The worker's report:\n# Report\n\n## Contract Check"), "{review}");
    assert!(
        review.contains("## Harness Evidence Manifest") && review.contains("- [t1] write notes.txt · ok"),
        "{review}"
    );
    assert!(review.contains("WARNING: the task changed a file ([t1] write"), "{review}");
    let inspected = principal_model
        .requests()
        .iter()
        .find_map(|ctx| match ctx.messages.last() {
            Some(Message::ToolResult(result)) if result.tool_name == "inspect_task_evidence" => {
                Some(text_of(&result.content))
            }
            _ => None,
        })
        .unwrap();
    assert!(inspected.contains("## [t1] write · ok") && inspected.contains("renews 2027-03-01"), "{inspected}");
    let decisions = nypi_core::principal::DecisionJournal::new(&Paths { home: home.path().to_path_buf() }).load();
    assert!(decisions.iter().any(|d| d.disposition.contains("stimulated_chat")), "{decisions:?}");
}

/// Settlements that go together are reviewed together (decision D87): a `batch_unless_failed`
/// task that settles Done while its sibling for the same goal still works waits for it, and the
/// two come to the Principal as one review.
#[tokio::test]
async fn sibling_tasks_for_one_goal_are_reviewed_in_one_pass() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let settings = json!({ "chat": { "model": "faux/faux-1", "review": "always" }, "sandbox": "off" });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    std::fs::write(home.path().join("goals.md"), "## Short term\n- [ ] Launch the shop <!-- g-5a0b01 -->\n").unwrap();
    let release = Arc::new(tokio::sync::Notify::new());
    let worker_model = FauxProvider::answering({
        let release = release.clone();
        move |ctx| {
            Some(if seen(ctx).contains("Topic: price the products") {
                FauxResponse::text("Priced.\n\nDone: the prices are set.")
            } else {
                // The sibling works until the test lets it finish.
                FauxResponse {
                    steps: vec![
                        FauxStep::Hold(release.clone()),
                        FauxStep::Text("Shipped.\n\nDone: shipping is set.".into()),
                    ],
                    stop_reason: StopReason::Stop,
                    error: None,
                }
            })
        }
    });
    let batch = |topic: &str| json!({ "topic": topic, "goal": "g-5a0b01", "review_policy": "batch_unless_failed" });
    let principal_model = FauxProvider::answering(move |ctx| {
        let opened = first_said(ctx);
        Some(if opened.starts_with("[2 tasks settled that go together") {
            if after_a_tool(ctx) {
                FauxResponse::text("Both reviewed.")
            } else {
                FauxResponse::tool_call(
                    "p3",
                    "stimulate_chat",
                    json!({ "kind": "result", "headline": "Shop", "must_convey": ["Prices and shipping are set."] }),
                )
            }
        } else if opened.starts_with("[A task settled") {
            FauxResponse::text("Reviewed alone, which should not happen.")
        } else {
            match tool_results(ctx) {
                0 => FauxResponse::tool_call("p1", "start_task", batch("set up shipping")),
                1 => FauxResponse::tool_call("p2", "start_task", batch("price the products")),
                _ => FauxResponse::text("Started both."),
            }
        })
    });
    let runtime = runtime(home.path(), work.path(), &worker_model);
    let (chat, mut events) = chat::start(runtime, chat_options(&relaying_chat(), &principal_model));
    chat.say("Get the shop ready.");
    // The pricing settles first, while shipping still works: it is held, not reviewed.
    let mut settled = 0;
    while settled < 1 {
        if let ModuleEvent::Worker(WorkerEvent::Settled { .. }) = next(&mut events).await {
            settled += 1
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !principal_model
            .requests()
            .iter()
            .any(|ctx| first_said(ctx).contains("tasks settled") || first_said(ctx).starts_with("[A task settled")),
        "the Done waits for its sibling"
    );
    release.notify_one();
    let mut reviewed = Vec::new();
    while reviewed.len() < 2 {
        if let ModuleEvent::Reviewed { task, accepted, said, .. } = next(&mut events).await {
            reviewed.push((task, accepted, said));
        }
    }
    assert!(reviewed.iter().all(|(_, accepted, said)| *accepted && *said), "{reviewed:?}");
    let paths = Paths { home: home.path().to_path_buf() };
    let decisions = nypi_core::principal::DecisionJournal::new(&paths).load();
    let review = decisions.iter().find(|d| d.trigger_kind == "taskSettledBatch").expect("one review of both");
    assert_eq!(review.tasks_touched.len(), 2, "{review:?}");
    assert!(!decisions.iter().any(|d| d.trigger_kind == "taskSettled"), "{decisions:?}");
    // What chat was told of the review names both tasks' ledger ids, so both reports open
    // beneath it (decision D114), the one that joined the batch as well as the one that led it.
    let told_of_shop = || {
        std::fs::read_to_string(paths.chat_turns())
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|turn| turn["stimulus"]["headline"] == "Shop")
    };
    let mut told = told_of_shop();
    for _ in 0..100 {
        if told.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        told = told_of_shop();
    }
    let told = told.expect("chat was told of the review");
    let ids = told["stimulus"]["taskIds"].as_array().cloned().unwrap_or_default();
    assert_eq!(ids.len(), 2, "{told}");
    assert!(ids.iter().all(|id| id.as_str().is_some_and(|id| id.starts_with("t-"))), "{ids:?}");
}

/// A sibling that fails is reviewed at once and takes the Done held for it along (decision
/// D159): with the default hold of fifteen minutes, the pricing that settled Done is reviewed
/// with the shipping that failed, while the third sibling still works, not when the hold runs out.
#[tokio::test]
async fn a_failed_sibling_takes_the_held_done_along_at_once() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let settings = json!({ "chat": { "model": "faux/faux-1", "review": "always" }, "sandbox": "off" });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    std::fs::write(home.path().join("goals.md"), "## Short term\n- [ ] Launch the shop <!-- g-5a0b01 -->\n").unwrap();
    let (shipping, photos) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
    let worker_model = FauxProvider::answering({
        let (shipping, photos) = (shipping.clone(), photos.clone());
        move |ctx| {
            let said = seen(ctx);
            let (hold, end) = if said.contains("Topic: price the products") {
                return Some(FauxResponse::text("Priced.\n\nDone: the prices are set."));
            } else if said.contains("Topic: set up shipping") {
                (shipping.clone(), "The carrier refused the account.\n\nFailed: no carrier.")
            } else {
                (photos.clone(), "Shot.\n\nDone: the photos are taken.")
            };
            Some(FauxResponse {
                steps: vec![FauxStep::Hold(hold), FauxStep::Text(end.into())],
                stop_reason: StopReason::Stop,
                error: None,
            })
        }
    });
    let batch = |topic: &str| json!({ "topic": topic, "goal": "g-5a0b01", "review_policy": "batch_unless_failed" });
    let principal_model = FauxProvider::answering(move |ctx| {
        let opened = first_said(ctx);
        Some(if opened.starts_with("[2 tasks settled that go together") || opened.starts_with("[A task settled") {
            if after_a_tool(ctx) {
                FauxResponse::text("Reviewed.")
            } else {
                FauxResponse::tool_call(
                    "p9",
                    "conclude_activation",
                    json!({ "disposition": "noted_only", "reason": "reviewed" }),
                )
            }
        } else {
            match tool_results(ctx) {
                0 => FauxResponse::tool_call("p1", "start_task", batch("set up shipping")),
                1 => FauxResponse::tool_call("p2", "start_task", batch("take the photos")),
                2 => FauxResponse::tool_call("p3", "start_task", batch("price the products")),
                _ => FauxResponse::text("Started all three."),
            }
        })
    });
    let runtime = runtime(home.path(), work.path(), &worker_model);
    let (chat, mut events) = chat::start(runtime, chat_options(&relaying_chat(), &principal_model));
    chat.say("Get the shop ready.");
    // The pricing settles Done while both siblings work: it is held.
    loop {
        if let ModuleEvent::Worker(WorkerEvent::Settled { task: Some(_), .. }) = next(&mut events).await {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!principal_model.requests().iter().any(|ctx| first_said(ctx).contains("settled")), "the Done is held");
    // Shipping fails: its review takes the pricing along, while the photos still work.
    shipping.notify_one();
    let mut reviewed = Vec::new();
    while reviewed.len() < 2 {
        if let ModuleEvent::Reviewed { task, .. } = next(&mut events).await {
            reviewed.push(task);
        }
    }
    let paths = Paths { home: home.path().to_path_buf() };
    let decisions = nypi_core::principal::DecisionJournal::new(&paths).load();
    let review = decisions.iter().find(|d| d.trigger_kind == "taskSettledBatch").expect("one review of both");
    assert_eq!(review.tasks_touched.len(), 2, "{review:?}");
    photos.notify_one();
}

/// A batch waits past its hold while a sibling is still getting on (decision D104): with a
/// one-second hold, a Done whose sibling for the same goal works on for longer is still
/// reviewed with it, once, rather than alone when the hold runs out.
#[tokio::test]
async fn a_batch_waits_longer_while_a_sibling_is_getting_on() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let settings = json!({
        "chat": { "model": "faux/faux-1", "review": "always" },
        "tasks": { "batchHoldSeconds": 1 },
        "sandbox": "off",
    });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    std::fs::write(home.path().join("goals.md"), "## Short term\n- [ ] Launch the shop <!-- g-5a0b01 -->\n").unwrap();
    let release = Arc::new(tokio::sync::Notify::new());
    let worker_model = FauxProvider::answering({
        let release = release.clone();
        move |ctx| {
            Some(if seen(ctx).contains("Topic: price the products") {
                FauxResponse::text("Done: the prices are set.")
            } else {
                FauxResponse {
                    steps: vec![FauxStep::Hold(release.clone()), FauxStep::Text("Done: shipping is set.".into())],
                    stop_reason: StopReason::Stop,
                    error: None,
                }
            })
        }
    });
    let batch = |topic: &str| json!({ "topic": topic, "goal": "g-5a0b01", "review_policy": "batch_unless_failed" });
    let principal_model = FauxProvider::answering(move |ctx| {
        let opened = first_said(ctx);
        Some(if opened.starts_with("[2 tasks settled that go together") || opened.starts_with("[A task settled") {
            if after_a_tool(ctx) {
                FauxResponse::text("Reviewed.")
            } else {
                FauxResponse::tool_call(
                    "p3",
                    "stimulate_chat",
                    json!({ "kind": "result", "headline": "Shop", "must_convey": ["The shop is set."] }),
                )
            }
        } else {
            match tool_results(ctx) {
                0 => FauxResponse::tool_call("p1", "start_task", batch("set up shipping")),
                1 => FauxResponse::tool_call("p2", "start_task", batch("price the products")),
                _ => FauxResponse::text("Started both."),
            }
        })
    });
    let runtime = runtime(home.path(), work.path(), &worker_model);
    let (chat, mut events) = chat::start(runtime, chat_options(&relaying_chat(), &principal_model));
    chat.say("Get the shop ready.");
    loop {
        if let ModuleEvent::Worker(WorkerEvent::Settled { task: Some(_), .. }) = next(&mut events).await {
            break;
        }
    }
    // Well past the one-second hold, the sibling that began a moment ago still works.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(
        !principal_model.requests().iter().any(|ctx| first_said(ctx).contains("settled")),
        "the Done still waits for its sibling"
    );
    release.notify_one();
    let mut reviewed = 0;
    while reviewed < 2 {
        if let ModuleEvent::Reviewed { .. } = next(&mut events).await {
            reviewed += 1;
        }
    }
    let decisions = nypi_core::principal::DecisionJournal::new(&Paths { home: home.path().to_path_buf() }).load();
    assert!(decisions.iter().any(|d| d.trigger_kind == "taskSettledBatch"), "{decisions:?}");
    assert!(!decisions.iter().any(|d| d.trigger_kind == "taskSettled"), "{decisions:?}");
}

/// A task naming a native specialist runs on that specialist's runtime even when
/// `tasks.defaultRunner` is an ACP agent (decision D129); naming both a specialist and an ACP
/// runner is refused.
#[tokio::test]
async fn a_specialist_task_runs_natively_even_when_default_runner_is_acp() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    nypi_core::specialist::create(&paths, "analyst").unwrap();
    let settings = json!({
        "tasks": { "runnerOrder": ["agy", "native"] },
        "sandbox": "off",
    });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();

    let worker_model = FauxProvider::answering(|ctx| {
        assert!(ctx.system_prompt.contains("## Specialist: analyst"), "{}", ctx.system_prompt);
        Some(FauxResponse::text("Done: numbers verified by analyst."))
    });
    let acp: nypi_core::acp::AcpConnector =
        Arc::new(|_| Box::pin(async { panic!("ACP must not be invoked for a specialist task") }));
    let mut rt = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(paths.clone()),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(worker_model.stream_fn()),
        acp: Some(acp),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap();
    rt.set_channel("test");
    let (worker, mut events) = nypi_core::worker::spawn(rt);
    let pool = nypi_core::task_pool::TaskPool::new(worker, 2, None);

    let conflicting = nypi_core::task_pool::TaskBrief {
        instruction: "Check the numbers.".into(),
        specialist: Some("analyst".into()),
        runner: nypi_core::config::WorkerRunner::Acp("agy".into()),
        ..Default::default()
    };
    let rejected = pool.start(conflicting, nypi_core::pulse::PulseSource::module("principal"), None).await.unwrap_err();
    assert!(rejected.contains("specialist") && rejected.contains("agy"), "{rejected}");

    let brief = nypi_core::task_pool::TaskBrief {
        instruction: "Check the numbers.".into(),
        specialist: Some("analyst".into()),
        ..Default::default()
    };
    let started = pool.start(brief, nypi_core::pulse::PulseSource::module("principal"), None).await.unwrap();
    assert_eq!(started.runner, nypi_core::config::WorkerRunner::Native);

    let settled = loop {
        match tokio::time::timeout(Duration::from_secs(10), events.recv()).await.unwrap().unwrap() {
            WorkerEvent::Settled { task: Some(task), outcome, .. } if task == started.task => break outcome.unwrap(),
            _ => {}
        }
    };
    assert_eq!(settled.status.kind, StatusKind::Done);
    assert!(settled.answer.contains("numbers verified by analyst"));
}

/// A task whose run settles the moment it starts is still known to the pool when its settlement
/// comes (decision D131), so its review is never lost and its `tasks.maxConcurrent` slot is given back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_that_settles_at_once_is_reviewed_and_frees_its_slot() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(home.path().join("settings.json"), r#"{ "sandbox": "off" }"#).unwrap();
    let model = FauxProvider::answering(|_| Some(FauxResponse::text("Done: done.")));
    native::enable(home.path(), &["principal", "tasks"]);
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(Paths { home: home.path().to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(model.stream_fn()),
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    let (worker, mut events) = nypi_core::worker::spawn(runtime);
    // One slot: a task whose settlement were lost would hold it, and the next start be refused.
    let pool = TaskPool::new(worker, 1, None);
    let (reviewed_tx, mut reviewed) = tokio::sync::mpsc::unbounded_channel();
    // Settlements are taken as they come, beside the starts, as chat's loop takes them.
    tokio::spawn({
        let pool = pool.clone();
        async move {
            while let Some(event) = events.recv().await {
                if let WorkerEvent::Settled { task: Some(task), outcome, .. } = event {
                    let review = pool.settled(&task, &outcome);
                    if let Some(review) = &review {
                        pool.release(&review.task.0, review.round);
                    }
                    let _ = reviewed_tx.send((task, review.is_some()));
                }
            }
        }
    });
    for round in 0..25 {
        let brief = TaskBrief { instruction: format!("task {round}"), ..Default::default() };
        let started = pool.start(brief, PulseSource::module("test"), None).await.unwrap();
        let (task, known) =
            tokio::time::timeout(Duration::from_secs(20), reviewed.recv()).await.expect("settled in time").unwrap();
        assert_eq!(task, started.task);
        assert!(known, "round {round}: the settlement found no task in the pool");
        let since = Instant::now();
        while pool.running() > 0 {
            assert!(since.elapsed() < Duration::from_secs(5), "round {round}: the slot was never freed");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// What a round reported is set aside before the next one starts (decision D135), so a round that
/// writes no report has none, the index holds no note that is gone, and a file already under the
/// name is never written over. A send-back that cannot start puts everything back.
#[tokio::test]
async fn a_sent_back_tasks_old_report_is_set_aside_before_its_next_round() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let seen_there: Arc<std::sync::Mutex<Vec<bool>>> = Arc::default();
    let vault_dir = home.path().join("vault");
    let model = FauxProvider::answering({
        let seen_there = seen_there.clone();
        move |ctx| {
            let workspace = workspace_in(&seen(ctx)).expect("a workspace");
            seen_there.lock().unwrap().push(vault_dir.join(&workspace).join("report.md").exists());
            Some(FauxResponse::text("Done: counted."))
        }
    });
    let runtime = runtime(home.path(), work.path(), &model);
    let vault = runtime.vault().cloned().unwrap();
    let (own, mut events) = nypi_core::worker::spawn(runtime);
    let pool = TaskPool::new(own, 2, Some(vault.clone()));
    let mut settle = async |pool: &TaskPool| loop {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap();
        if let WorkerEvent::Settled { task: Some(task), outcome, .. } = event {
            return pool.settled(&task, &outcome).unwrap();
        }
    };
    let brief = TaskBrief { instruction: "Count the zebras".into(), workspace: Some(true), ..Default::default() };
    let started = pool.start(brief, PulseSource::module("test"), None).await.unwrap();
    let (task, workspace) = (started.task.0, started.workspace.unwrap());
    let note = |name: &str| format!("{workspace}/{name}");
    let back = |max| pool.continue_task(&task, "Which zebras?", max, PulseSource::module("test"), None);
    let replace = nypi_vault::vault::WriteMode::Replace;
    settle(&pool).await;

    // Refused: nothing is moved.
    vault.write(&note("report.md"), "Zebras of the first round.", replace).unwrap();
    assert!(back(0).await.is_err());
    assert!(vault.read(&note("report.md")).is_ok());

    vault.write(&note("report.round-0.md"), "Someone's own file.", replace).unwrap();
    assert_eq!(back(2).await.unwrap().0, 1);
    assert!(back(2).await.unwrap_err().contains("still working"));
    settle(&pool).await;
    assert_eq!(*seen_there.lock().unwrap(), [false, false], "gone before the round began");
    assert!(vault.read(&note("report.md")).is_err(), "a round that wrote none has none");
    assert_eq!(vault.read(&note("report.round-0.md")).unwrap(), "Someone's own file.");
    assert!(vault.read(&note("report.round-0-2.md")).unwrap().contains("the first round"));
    let hits = vault.search_now("zebras", 10).unwrap();
    assert!(hits.iter().all(|(hit, ..)| hit.path != note("report.md")), "{hits:?}");
    let told = last_said(model.requests().last().unwrap());
    assert!(told.contains(&format!("your last report is now {}", note("report.round-0-2.md"))), "{told}");
}
