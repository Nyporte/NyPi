//! The three planes with scripted models (decision D84): chat reads everything and changes
//! nothing, hands what needs doing to the Principal after its reply, and is the only voice; the
//! Principal starts and reviews the tasks. A task handed over as a topic carries the conversation
//! verbatim and is reviewed against the brief as the worker left it; a device read never waits on
//! an approval or past its time; a user message stops a stimulus being phrased, several in a row
//! are one turn, and one sent while chat answers joins that answer; and the task pool neither
//! waits on a slow MCP server nor carries one project's transcript into the next.

#[path = "fixtures/native.rs"]
mod native;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_ai::{ContentBlock, Context, Message, StopReason, text_of};
use nypi_core::chat::{self, ChatHandle, ChatOptions, ModuleEvent};
use nypi_core::config::Paths;
use nypi_core::place::Focus;
use nypi_core::pulse::PulseSource;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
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
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    runtime
}

fn settings(home: &std::path::Path, json: serde_json::Value) {
    std::fs::write(home.join("settings.json"), json.to_string()).unwrap();
}

async fn next(events: &mut mpsc::UnboundedReceiver<ModuleEvent>) -> ModuleEvent {
    tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("event in time").expect("open")
}

async fn replied(events: &mut mpsc::UnboundedReceiver<ModuleEvent>) -> String {
    loop {
        if let ModuleEvent::Replied { text, .. } = next(events).await {
            return text;
        }
    }
}

fn seen(ctx: &Context) -> String {
    format!("{}\n{:?}", ctx.system_prompt, ctx.messages)
}

/// What a message says: its first block. The memories recalled for it and the status a chat
/// turn carries (decision D113) follow in blocks of their own.
fn said(message: &Message) -> Option<String> {
    match message {
        Message::User(user) => user.content.iter().find_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.clone()),
            _ => None,
        }),
        _ => None,
    }
}

fn last_said(ctx: &Context) -> String {
    ctx.messages.iter().rev().find_map(said).unwrap_or_default()
}

/// What opened the activation (the Principal's transcript is its own per activation).
fn first_said(ctx: &Context) -> String {
    let opening = ctx.messages.iter().find_map(said).unwrap_or_default();
    nypi_core::principal::activation_text(&opening).to_string()
}

fn tool_results(ctx: &Context) -> usize {
    ctx.messages.iter().filter(|m| matches!(m, Message::ToolResult(_))).count()
}

fn after_a_tool(ctx: &Context) -> bool {
    matches!(ctx.messages.last(), Some(Message::ToolResult(_)))
}

/// A request of chat's lookup (decision D114): the first reply has no tools, a lookup has them.
fn in_lookup(ctx: &Context) -> bool {
    !ctx.tools.is_empty()
}

/// The result of tool call `id` in what the model was sent.
fn result_of(ctx: &Context, id: &str) -> (String, bool) {
    ctx.messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(result) if result.tool_call_id == id => {
                Some((text_of(&result.content), result.is_error))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no result for {id}"))
}

/// Several tool calls in one reply.
fn calls(steps: Vec<(&str, &str, serde_json::Value)>) -> FauxResponse {
    let steps = steps
        .into_iter()
        .map(|(id, name, arguments)| FauxStep::ToolCall { id: id.into(), name: name.into(), arguments })
        .collect();
    FauxResponse { steps, stop_reason: StopReason::ToolUse, error: None }
}

fn workspace_in(text: &str) -> Option<String> {
    let at = text.find("10-workspaces/")?;
    let path: String = text[at..].chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '/')).collect();
    Some(path.trim_end_matches('/').to_string())
}

fn chat_with(
    runtime: Runtime,
    model: &FauxProvider,
    principal: &FauxProvider,
) -> (ChatHandle, mpsc::UnboundedReceiver<ModuleEvent>) {
    let options = ChatOptions {
        stream_fn: Some(model.stream_fn()),
        principal_stream_fn: Some(principal.stream_fn()),
        reads: None,
    };
    chat::start(runtime, options)
}

/// A Principal that starts a task for the owner's signal, and on a review has chat tell the
/// owner what the worker reported.
fn principal_that_delegates() -> FauxProvider {
    FauxProvider::answering(|ctx| {
        let opened = first_said(ctx);
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Handled.")
        } else if opened.starts_with("[A task settled") {
            let report = opened
                .split("The worker's report:\n")
                .nth(1)
                .or_else(|| opened.split("The worker's reply:\n").nth(1))
                .unwrap_or_default()
                .lines()
                .next()
                .unwrap_or_default()
                .to_string();
            FauxResponse::tool_call(
                "p2",
                "stimulate_chat",
                json!({ "kind": "result", "headline": "The task is done", "must_convey": [report] }),
            )
        } else {
            // Chat drafts no topic (decision D114): the user's last words are the task's.
            let topic =
                opened.lines().rev().find_map(|line| line.strip_prefix("User: ")).unwrap_or("the request").to_string();
            // A workspace is asked for by name (decision D105): a topic alone no longer makes one.
            FauxResponse::tool_call("p1", "start_task", json!({ "topic": topic, "workspace": true }))
        })
    })
}

#[tokio::test]
async fn a_topic_carries_the_conversation_verbatim_and_the_review_reads_the_brief_the_worker_set() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "chat": { "review": "always" }, "sandbox": "off" }));
    // A trace nobody should have to retype: long, and every frame different.
    let frames: Vec<String> =
        (0..60).map(|n| format!("  at importer::rows::merge_{n} (src/rows.rs:{})", 100 + n)).collect();
    let trace = format!("thread 'import' panicked at 'duplicate key 7731'\n{}", frames.join("\n"));
    let worker_model = FauxProvider::answering(|ctx| {
        let workspace = workspace_in(&seen(ctx)).expect("the worker is told its workspace");
        Some(match tool_results(ctx) {
            // On its first step it says what will show the task is done, unasked.
            0 => FauxResponse::tool_call(
                "w1",
                "vault_write",
                json!({
                    "path": format!("{workspace}/brief.md"),
                    "mode": "append",
                    "content": "\n## Done when\nthe test that imports the same file twice passes\n",
                }),
            ),
            _ => FauxResponse::text("Rows are keyed by source id now [t1].\n\nDone: the importer no longer panics."),
        })
    });
    let chat_model = FauxProvider::answering(|ctx| {
        let said = last_said(ctx);
        Some(if said.contains("[The Principal asks you") {
            FauxResponse::text("The importer is fixed: importing the same file twice passes now.")
        } else if said == "fix it" {
            // One call hands the request up (decision D114): the marker, no tool and no topic.
            FauxResponse::text("On it.\n[[PRINCIPAL]]")
        } else {
            FauxResponse::text("That trace points at the importer's merge.")
        })
    });
    let principal_model = principal_that_delegates();
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker_model), &chat_model, &principal_model);
    chat.say(trace.clone());
    assert_eq!(replied(&mut events).await, "That trace points at the importer's merge.");
    chat.say("fix it");
    assert_eq!(replied(&mut events).await, "On it.");
    let (mut accepted, mut told) = (None, None);
    while accepted.is_none() || told.is_none() {
        match next(&mut events).await {
            ModuleEvent::Reviewed { accepted: yes, said, .. } => accepted = Some((yes, said)),
            ModuleEvent::Replied { text, .. } => told = Some(text),
            _ => {}
        }
    }
    assert_eq!(accepted, Some((true, true)), "accepted, and chat was asked to tell the owner");
    assert_eq!(told.as_deref(), Some("The importer is fixed: importing the same file twice passes now."));

    // The Principal was handed the conversation after chat's reply, chat's reply included.
    let handed = first_said(&principal_model.requests()[0]);
    assert!(handed.contains("User: fix it") && handed.contains("You: On it."), "{handed}");
    assert!(!handed.contains("Topic:") && !handed.contains("[[PRINCIPAL]]"), "{handed}");
    // The worker got the user's own words, the whole trace, under the Principal's one-line topic.
    let first = &worker_model.requests()[0];
    let given = last_said(first);
    assert!(given.starts_with("Topic: fix it"), "{given}");
    assert!(given.contains("<conversation_context>") && given.contains(&trace), "{given}");
    assert!(given.contains("You: That trace points at the importer's merge.") && given.contains("User: fix it"));
    assert!(!given.contains("append a `## Done when` section"), "the worker is not told to (D105): {given}");
    // The brief in the vault holds the conversation, and what the worker set.
    let workspace = workspace_in(&seen(first)).unwrap();
    let brief = std::fs::read_to_string(home.path().join("vault").join(&workspace).join("brief.md")).unwrap();
    assert!(brief.contains("## Conversation") && brief.contains("panicked at 'duplicate key 7731'"), "{brief}");
    assert_eq!(
        nypi_core::task_pool::done_when_in(&brief).as_deref(),
        Some("the test that imports the same file twice passes")
    );
    // The Principal reviewed against that, with no extra call to work it out.
    let review =
        principal_model.requests().into_iter().find(|ctx| first_said(ctx).starts_with("[A task settled")).unwrap();
    let note = first_said(&review);
    assert!(note.contains("Done when: the test that imports the same file twice passes"), "{note}");
    // Chat phrased the result from what the Principal said must be conveyed.
    let phrased =
        chat_model.requests().into_iter().find(|ctx| last_said(ctx).contains("[The Principal asks you")).unwrap();
    // `[tN]` is for the Principal's review; the user opens the evidence beneath the bubble.
    let note = last_said(&phrased);
    assert!(note.contains("Rows are keyed by source id now.") && !note.contains("[t1]"), "{note}");
    assert!(note.contains("attached beneath your message"), "{note}");
    let requests = chat_model.requests();
    assert_eq!(requests.len(), 3, "the trace, the request handed up in one call, the result");
    assert!(requests.iter().all(|request| request.tools.is_empty()), "chat's replies carry no tools");
    let turns = chat::read_turns(&Paths { home: home.path().to_path_buf() });
    let handed_up = turns.iter().find(|turn| turn.user_text.as_deref() == Some("fix it")).unwrap();
    assert_eq!(handed_up.reply_text, "On it.");
    assert_eq!(handed_up.signals_fired[0].topic, "fix it", "the topic is the user's words");
    // The review's story says what it had chat tell the owner.
    let paths = Paths { home: home.path().to_path_buf() };
    let decisions = nypi_core::principal::DecisionJournal::new(&paths).load();
    let review = decisions.iter().find(|decision| decision.trigger_kind == "taskSettled").unwrap();
    assert!(review.stimulated_chat && !review.tasks_touched.is_empty());
    let story = nypi_core::principal::read_activation(&paths, &review.activation_id).unwrap();
    let told = story
        .iter()
        .find_map(|event| match event {
            nypi_core::principal::ActivationEvent::StimulatedChat { stimulus, .. } if stimulus.kind == "result" => {
                Some(stimulus.clone())
            }
            _ => None,
        })
        .unwrap();
    // The ledger task it reviewed is named, so its report and evidence open beneath the bubble.
    let ledger = nypi_core::ledger::Ledger::new(paths.ledger()).load();
    assert_eq!(told.task_ids.len(), 1, "{told:?}");
    assert!(ledger.contains_key(&nypi_core::ledger::TaskId(told.task_ids[0].clone())), "{told:?}");
}

/// Chat's lookup (decision D114): the first reply promises it with no tools; the lookup reads
/// side by side (memory too), refuses what would change something, answers in a second reply,
/// and hands the request up with what it read. Chat's history keeps the two replies as one and
/// none of the lookup's steps.
#[tokio::test]
async fn chat_looks_up_side_by_side_changes_nothing_and_hands_up_what_it_found() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off", "memory": { "embeddings": [] } }));
    // A secret in the store: its value must not reach any log of the planes.
    let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://atlas/token").unwrap(), "sk-atlas-7731-value").unwrap();
    std::fs::write(work.path().join("contract.txt"), "Atlas contract: renews 2027-03-01, token sk-atlas-7731-value")
        .unwrap();
    let worker_model = FauxProvider::new(vec![]);
    let runtime = runtime(home.path(), work.path(), &worker_model);
    let long = format!("# Atlas\n\nRenews on 2027-03-01.\n\n{}", "Notes on the account. ".repeat(300));
    runtime.vault().unwrap().write("30-entities/atlas.md", &long, nypi_vault::vault::WriteMode::Replace).unwrap();
    let chat_model = FauxProvider::answering(|ctx| {
        Some(if !in_lookup(ctx) {
            FauxResponse::text("Let me check the Atlas notes.\n[[LOOKUP]]")
        } else if tool_results(ctx) == 0 {
            calls(vec![
                ("r1", "vault_read", json!({ "path": "30-entities/atlas.md" })),
                ("r2", "memory", json!({ "action": "remember", "text": "Atlas renews in March" })),
                ("r3", "memory", json!({ "action": "recall", "query": "Atlas" })),
                ("r4", "schedule", json!({ "action": "add", "text": "renew Atlas" })),
                ("r5", "asset_manage", json!({ "action": "expiring_within_days", "days": 120 })),
                ("r6", "read", json!({ "path": "contract.txt" })),
                ("r7", "inspect_task", json!({})),
            ])
        } else {
            FauxResponse::text("Atlas renews on 1 March 2027; I'll have a reminder set.\n\n[[PRINCIPAL]]")
        })
    });
    let principal_model = FauxProvider::new(vec![FauxResponse::text("Nothing to start yet: noted the renewal.")]);
    let (chat, mut events) = chat_with(runtime, &chat_model, &principal_model);
    chat.say("when does atlas renew?");
    let mut replies = Vec::new();
    let mut steps = Vec::new();
    while replies.len() < 2 {
        match next(&mut events).await {
            ModuleEvent::Replied { text, lookup, signalled, .. } => replies.push((text, lookup, signalled)),
            ModuleEvent::Chat { event, .. } => match event {
                nypi_agent::AgentEvent::ToolExecutionStart { .. } => steps.push("start"),
                nypi_agent::AgentEvent::ToolExecutionEnd { .. } => steps.push("end"),
                nypi_agent::AgentEvent::MessageUpdate { event: nypi_ai::StreamEvent::TextDelta { delta, .. } } => {
                    assert!(!delta.contains("[["), "a marker went out: {delta}");
                }
                _ => {}
            },
            _ => {}
        }
    }
    assert_eq!(
        replies,
        [
            ("Let me check the Atlas notes.".to_string(), true, false),
            ("Atlas renews on 1 March 2027; I'll have a reminder set.".to_string(), false, true),
        ]
    );
    // Every read started before any ended: side by side, memory's recall included.
    assert_eq!(steps.iter().filter(|step| **step == "start").count(), 7);
    let last_start = steps.iter().rposition(|step| *step == "start").unwrap();
    let first_end = steps.iter().position(|step| *step == "end").unwrap();
    assert!(last_start < first_end, "{steps:?}");

    let requests = chat_model.requests();
    assert!(requests[0].tools.is_empty(), "the first reply has no tools");
    let mut tools: Vec<String> = requests[1].tools.iter().map(|tool| tool.name.clone()).collect();
    tools.sort();
    let mut expected = vec![
        "asset_manage",
        "find",
        "goals",
        "grep",
        "inspect_system",
        "inspect_task",
        "ls",
        "memory",
        "read",
        "schedule",
        "vault_list",
        "vault_read",
        "vault_search",
        "web_fetch",
    ];
    expected.sort();
    assert_eq!(tools, expected, "reads only, and nothing that acts");
    let memory = requests[1].tools.iter().find(|tool| tool.name == "memory").unwrap();
    assert_eq!(memory.parameters["properties"]["action"]["enum"], json!(["recall"]));
    let opening = last_said(&requests[1]);
    assert!(opening.contains("You already told the user: \"Let me check the Atlas notes.\""), "{opening}");
    assert!(opening.contains("<runtime_status>"), "{opening}");

    // An excerpt of the note, saying so.
    let results = &requests[2];
    let (read, failed) = result_of(results, "r1");
    assert!(!failed && read.contains("Renews on 2027-03-01."));
    assert!(read.contains("[excerpt: 2000 of") && read.chars().count() < 2200, "{}", read.chars().count());
    // Changes are refused, as results the model reads, and nothing was changed.
    let (remember, failed) = result_of(results, "r2");
    assert!(failed && remember.contains(r#"must be one of ["recall"]"#), "{remember}");
    assert!(!result_of(results, "r3").1);
    let (schedule, failed) = result_of(results, "r4");
    assert!(failed && schedule.contains(r#"must be one of ["list"]"#), "{schedule}");
    assert!(!result_of(results, "r5").1);
    // A file in the folder, read on the device.
    let (contract, failed) = result_of(results, "r6");
    assert!(!failed && contract.contains("renews 2027-03-01"), "{contract}");
    let (work_now, failed) = result_of(results, "r7");
    assert!(!failed && work_now.contains("## Task pool"), "{work_now}");
    let paths = Paths { home: home.path().to_path_buf() };
    assert!(std::fs::read_to_string(paths.memory()).unwrap_or_default().is_empty());
    assert!(nypi_core::schedule::ScheduleStore::new(paths.schedules()).active().is_empty());

    // After the lookup's reply, the Principal got the request with what the lookup read.
    let started = Instant::now();
    while nypi_core::principal::DecisionJournal::new(&paths).load().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20), "the Principal never decided");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let handed = first_said(&principal_model.requests()[0]);
    assert!(handed.contains("What chat looked up in that turn") && handed.contains("- vault_read:"), "{handed}");
    assert!(handed.contains("You: Let me check the Atlas notes.\n\nAtlas renews on 1 March 2027"), "{handed}");

    // Chat's history holds one reply for the message, the two joined, with the trailing
    // `[[PRINCIPAL]]` marker kept only in Stage 1's own transcript as a positive example (never
    // in what the Principal, the user, or the turn log sees), and no step of the lookup.
    let history = home.path().join("chat").join(format!("{}.json", chat.worker().session_id()));
    let kept: Vec<Message> = serde_json::from_slice(&std::fs::read(history).unwrap()).unwrap();
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(matches!(&kept[0], Message::User(_)));
    let Message::Assistant(reply) = &kept[1] else { panic!("{kept:?}") };
    assert_eq!(
        reply.text(),
        "Let me check the Atlas notes.\n\nAtlas renews on 1 March 2027; I'll have a reminder set.\n[[PRINCIPAL]]"
    );
    assert!(!handed.contains("[[PRINCIPAL]]") && !handed.contains("[[LOOKUP]]"), "{handed}");

    // Both turns kept their record, the lookup naming the reply it follows; no secret in any.
    let turns = chat::read_turns(&paths);
    let (first, lookup) = (&turns[turns.len() - 2], &turns[turns.len() - 1]);
    assert_eq!((first.origin.as_str(), lookup.origin.as_str()), ("userSay", "chatLookup"));
    assert_eq!(lookup.parent_turn_id.as_deref(), Some(first.turn_id.as_str()));
    assert!(first.tool_calls.is_empty() && first.signals_fired.is_empty());
    assert_eq!(first.reply_text, "Let me check the Atlas notes.");
    let mut names: Vec<&str> = lookup.tool_calls.iter().map(|step| step.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["asset_manage", "inspect_task", "memory", "memory", "read", "schedule", "vault_read"]);
    let activation = &lookup.signals_fired[0].activation_id;
    assert!(activation.starts_with("a-"));
    let decisions = nypi_core::principal::DecisionJournal::new(&paths).load();
    assert_eq!(&decisions[0].activation_id, activation);
    assert!(!nypi_core::principal::read_activation(&paths, activation).unwrap().is_empty());
    for file in [paths.chat_turns(), paths.decisions(), paths.activations_index(), paths.activation_log(activation)] {
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("sk-atlas-7731-value"), "{} holds the secret", file.display());
        assert!(!text.contains("[[LOOKUP]]") && !text.contains("[[PRINCIPAL]]"), "{} holds a marker", file.display());
    }
    assert!(std::fs::read_to_string(paths.chat_turns()).unwrap().contains("Atlas contract"));
}

/// A secret set while the planes run (decision D87): there was no store when chat began, and
/// what it logs afterwards is scrubbed of the new secret all the same.
#[tokio::test]
async fn a_secret_set_after_the_planes_began_is_scrubbed_from_their_logs() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off", "memory": { "embeddings": [] } }));
    std::fs::write(work.path().join("token.txt"), "the shop token is tok-shop-5521-live").unwrap();
    let worker_model = FauxProvider::new(vec![]);
    let runtime = runtime(home.path(), work.path(), &worker_model);
    let chat_model = FauxProvider::new(vec![
        FauxResponse::text("Hello."),
        FauxResponse::text("Let me look.\n[[LOOKUP]]"),
        FauxResponse::tool_call("r1", "read", json!({ "path": "token.txt" })),
        FauxResponse::text("The file names the shop's token."),
    ]);
    let principal_model = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime, &chat_model, &principal_model);
    chat.say("hello");
    assert_eq!(replied(&mut events).await, "Hello.");
    let paths = Paths { home: home.path().to_path_buf() };
    assert!(!paths.secrets().exists());

    let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://shop/token").unwrap(), "tok-shop-5521-live").unwrap();
    chat.say("what is in token.txt?");
    assert_eq!(replied(&mut events).await, "Let me look.");
    assert_eq!(replied(&mut events).await, "The file names the shop's token.");
    let turns = std::fs::read_to_string(paths.chat_turns()).unwrap();
    assert!(turns.contains("the shop token is"), "the read was logged");
    assert!(!turns.contains("tok-shop-5521-live") && turns.contains("[REDACTED:cred://shop/token]"), "{turns}");
}

#[tokio::test]
async fn a_device_read_never_waits_on_an_approval_and_never_reads_a_secret() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    // `grep` needs the owner's yes; nobody will answer.
    settings(home.path(), json!({ "sandbox": "off", "approval": { "tools": ["grep"] } }));
    std::fs::write(home.path().join("auth.json"), r#"{ "key": "sk-live-0000" }"#).unwrap();
    let chat_model = FauxProvider::new(vec![
        FauxResponse::text("I'll look.\n[[LOOKUP]]"),
        calls(vec![
            ("r1", "grep", json!({ "pattern": "Atlas", "path": "." })),
            ("r2", "read", json!({ "path": home.path().join("auth.json").display().to_string() })),
        ]),
        FauxResponse::text("I can't look at those myself."),
    ]);
    let runtime = runtime(home.path(), work.path(), &FauxProvider::new(vec![]));
    let (chat, mut events) = chat_with(runtime, &chat_model, &FauxProvider::new(vec![]));
    let started = Instant::now();
    chat.say("grep for Atlas, and show me the auth file");
    assert_eq!(replied(&mut events).await, "I'll look.");
    assert_eq!(replied(&mut events).await, "I can't look at those myself.");
    assert!(started.elapsed() < Duration::from_secs(5), "waited {:?}", started.elapsed());
    let requests = chat_model.requests();
    let (grep, failed) = result_of(&requests[2], "r1");
    assert!(failed && grep.contains("requires approval; escalate to the Principal"), "{grep}");
    let (auth, failed) = result_of(&requests[2], "r2");
    assert!(failed && auth.contains("not permitted") && !auth.contains("sk-live-0000"), "{auth}");
}

#[tokio::test]
async fn the_user_stops_a_stimulus_being_phrased_and_messages_in_a_row_are_one_turn() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "chat": { "review": "always" }, "sandbox": "off" }));
    let worker_model = FauxProvider::new(vec![FauxResponse::text("Done: the thing is done.")]);
    let (stimuli, held) = (Arc::new(AtomicUsize::new(0)), Arc::new(tokio::sync::Notify::new()));
    let chat_model = FauxProvider::answering({
        let (stimuli, held) = (stimuli.clone(), held.clone());
        move |ctx| {
            let said = last_said(ctx);
            Some(if said.contains("[The Principal asks you") {
                match stimuli.fetch_add(1, Ordering::SeqCst) {
                    // The first is still being phrased when the user speaks.
                    0 => FauxResponse {
                        steps: vec![FauxStep::Hold(held.clone()), FauxStep::Text("never seen".into())],
                        stop_reason: StopReason::Stop,
                        error: None,
                    },
                    _ => FauxResponse::text("The thing is done, and checked."),
                }
            } else if said == "do the thing" {
                FauxResponse::text("Started.\n[[PRINCIPAL]]")
            } else {
                FauxResponse::text(&format!("Heard: {}", said.replace('\n', " / ")))
            })
        }
    });
    let principal_model = principal_that_delegates();
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker_model), &chat_model, &principal_model);
    chat.say("do the thing");
    assert_eq!(replied(&mut events).await, "Started.");
    // The result is being phrased, and held.
    let started = Instant::now();
    while stimuli.load(Ordering::SeqCst) == 0 {
        assert!(started.elapsed() < Duration::from_secs(20), "the stimulus never came");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Two messages in a row: the phrasing stops, and both are answered in one turn.
    chat.say("buy a flight");
    chat.say("next Wednesday to Tokyo");
    assert_eq!(replied(&mut events).await, "Heard: buy a flight /  / next Wednesday to Tokyo");
    // Then the stimulus is phrased again, as if it had not begun.
    assert_eq!(replied(&mut events).await, "The thing is done, and checked.");
    let requests = chat_model.requests();
    assert_eq!(requests.iter().filter(|ctx| last_said(ctx).contains("buy a flight")).count(), 1, "one turn");
    let again = requests.last().unwrap();
    let notes = again
        .messages
        .iter()
        .filter(|m| matches!(m, Message::User(u) if text_of(&u.content).contains("[The Principal asks you")))
        .count();
    assert_eq!(notes, 1, "the stopped phrasing left nothing in the transcript");
    assert!(!format!("{:?}", again.messages).contains("never seen"));
    // Both turns are in the log: the owner's, and the stimulus the Principal sent.
    let turns = chat::read_turns(&Paths { home: home.path().to_path_buf() });
    let stimulus = turns.iter().rev().find(|turn| turn.origin == "principalStimulus").unwrap();
    assert_eq!(stimulus.reply_text, "The thing is done, and checked.");
    assert_eq!(stimulus.stimulus.as_ref().unwrap().must_convey, ["Done: the thing is done."]);
}

#[tokio::test]
async fn a_message_sent_while_chat_answers_joins_the_answer_and_the_signal() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let worker_model = FauxProvider::new(vec![FauxResponse::text("Done: booked.")]);
    let handle: Arc<OnceLock<ChatHandle>> = Arc::default();
    let chat_model = FauxProvider::answering({
        let handle = handle.clone();
        move |ctx| {
            Some(if last_said(ctx) == "buy a flight" {
                // The second half arrives while chat is still writing its reply to the first.
                handle.get().unwrap().say("next Wednesday, to Tokyo");
                FauxResponse::text("Booking the flight.")
            } else {
                FauxResponse::text("Booking the flight to Tokyo for next Wednesday.\n[[PRINCIPAL]]")
            })
        }
    });
    let principal_model = principal_that_delegates();
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker_model), &chat_model, &principal_model);
    handle.set(chat.clone()).ok().unwrap();
    chat.say("buy a flight");
    assert_eq!(replied(&mut events).await, "Booking the flight to Tokyo for next Wednesday.");
    let requests = chat_model.requests();
    assert_eq!(requests.len(), 2, "one turn: the first reply, and the answer to both");
    assert_eq!(last_said(&requests[1]), "next Wednesday, to Tokyo", "joined after the first reply");
    // The Principal, and through it the task (in a runtime of its own, decision D104), was
    // handed the second half too.
    loop {
        if let ModuleEvent::Worker(WorkerEvent::Settled { task: Some(_), .. }) = next(&mut events).await {
            break;
        }
    }
    let given = last_said(&worker_model.requests()[0]);
    assert!(given.contains("User: buy a flight") && given.contains("User: next Wednesday, to Tokyo"), "{given}");
}

fn brief(text: &str, folder: &std::path::Path) -> TaskBrief {
    TaskBrief { instruction: text.into(), place: Some(Focus::here(folder)), ..Default::default() }
}

async fn settled(events: &mut mpsc::UnboundedReceiver<WorkerEvent>) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap();
        if matches!(event, WorkerEvent::Settled { .. }) {
            return;
        }
    }
}

/// Every task of the pool runs in a runtime and a session of its own (decisions D104, D129):
/// one project's transcript never leads another's, and the conversation's own session never
/// moves under chat.
#[tokio::test]
async fn every_task_of_the_pool_runs_in_a_session_of_its_own() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (alpha, beta) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let worker_model = FauxProvider::answering(|_| Some(FauxResponse::text("Done: done.")));
    let (worker, mut events) = nypi_core::worker::spawn(runtime(home.path(), work.path(), &worker_model));
    let conversation = worker.session_id();
    let pool = TaskPool::new(worker.clone(), 4, None);
    let source = || PulseSource::module("test");
    let run = async |pool: &TaskPool, events: &mut mpsc::UnboundedReceiver<WorkerEvent>, brief: TaskBrief| {
        pool.start(brief, source(), None).await.unwrap();
        settled(events).await;
    };
    run(&pool, &mut events, brief("alpha instruction", alpha.path())).await;
    run(&pool, &mut events, brief("beta instruction", beta.path())).await;
    let requests = worker_model.requests();
    let text = |n: usize| format!("{:?}", requests[n].messages);
    assert!(text(0).contains("alpha instruction"));
    assert!(!text(1).contains("alpha instruction"), "another task's transcript stays behind");
    assert_eq!(worker.session_id(), conversation, "the conversation's own session never moves");
    assert!(worker.current().is_none(), "the conversation's own worker ran none of them");
}

#[tokio::test]
async fn starting_a_task_beside_another_does_not_wait_for_its_mcp_servers() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    // A server that never answers: connecting to it waits out the whole startup timeout.
    settings(
        home.path(),
        json!({ "sandbox": "off", "mcpServers": { "silent": { "command": "sleep", "args": ["60"] } } }),
    );
    let held = Arc::new(tokio::sync::Notify::new());
    let worker_model = FauxProvider::answering({
        let held = held.clone();
        move |_| {
            Some(FauxResponse {
                steps: vec![FauxStep::Hold(held.clone()), FauxStep::Text("Done: done.".into())],
                stop_reason: StopReason::Stop,
                error: None,
            })
        }
    });
    let (worker, _events) = nypi_core::worker::spawn(runtime(home.path(), work.path(), &worker_model));
    let pool = TaskPool::new(worker.clone(), 4, None);
    let started = Instant::now();
    let first = TaskBrief { instruction: "the first".into(), ..Default::default() };
    pool.start(first, PulseSource::module("test"), None).await.unwrap();
    let second = TaskBrief { instruction: "the second".into(), ..Default::default() };
    pool.start(second, PulseSource::module("test"), None).await.unwrap();
    assert_eq!(pool.running(), 2);
    assert!(started.elapsed() < Duration::from_secs(5), "waited {:?} for the MCP server", started.elapsed());
    pool.cancel_all();
}

/// What chat streamed in a turn: its reply's pieces, as interfaces got them.
fn piece(event: &ModuleEvent) -> Option<String> {
    match event {
        ModuleEvent::Chat {
            event: nypi_agent::AgentEvent::MessageUpdate { event: nypi_ai::StreamEvent::TextDelta { delta, .. } },
            ..
        } => Some(delta.clone()),
        _ => None,
    }
}

/// A stimulus phrased for the user streams while it is written, once, and a `SKIP` shows
/// nothing at all (decision D101).
#[tokio::test]
async fn a_stimulus_streams_as_it_is_phrased_and_a_skip_shows_nothing() {
    for skip in [false, true] {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        settings(home.path(), json!({ "chat": { "review": "always" }, "sandbox": "off" }));
        let worker_model = FauxProvider::new(vec![FauxResponse::text("Done: the thing is done.")]);
        let held = Arc::new(tokio::sync::Notify::new());
        let chat_model = FauxProvider::answering({
            let held = held.clone();
            move |ctx| {
                let said = last_said(ctx);
                Some(if said.contains("[The Principal asks you") && skip {
                    FauxResponse {
                        steps: vec![FauxStep::Text("SK".into()), FauxStep::Text("IP".into())],
                        stop_reason: StopReason::Stop,
                        error: None,
                    }
                } else if said.contains("[The Principal asks you") {
                    FauxResponse {
                        steps: vec![
                            FauxStep::Text("The thing ".into()),
                            FauxStep::Hold(held.clone()),
                            FauxStep::Text("is done.".into()),
                        ],
                        stop_reason: StopReason::Stop,
                        error: None,
                    }
                } else {
                    FauxResponse::text("Started.\n[[PRINCIPAL]]")
                })
            }
        });
        let principal_model = principal_that_delegates();
        let (chat, mut events) =
            chat_with(runtime(home.path(), work.path(), &worker_model), &chat_model, &principal_model);
        chat.say("do the thing");
        assert_eq!(replied(&mut events).await, "Started.");
        if skip {
            // The review's stimulus was `SKIP`: the turn is logged, and nothing of it went out.
            let paths = Paths { home: home.path().to_path_buf() };
            let started = Instant::now();
            while !chat::read_turns(&paths).iter().any(|turn| turn.origin == "principalStimulus") {
                assert!(started.elapsed() < Duration::from_secs(20), "the stimulus never came");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // It settles without words (decision D133), so nobody follows it for ever.
            loop {
                let event = next(&mut events).await;
                assert!(piece(&event).is_none(), "nothing of a SKIP is shown: {event:?}");
                if let ModuleEvent::Replied { stimulus: true, text, .. } = event {
                    assert_eq!(text, "");
                    break;
                }
            }
            continue;
        }
        // The first words arrive while the rest is still held: streamed, not replayed at the end.
        let first = loop {
            if let Some(text) = piece(&next(&mut events).await) {
                break text;
            }
        };
        assert_eq!(first, "The thing ");
        held.notify_one();
        let mut pieces = vec![first];
        let reply = loop {
            match next(&mut events).await {
                ModuleEvent::Replied { text, stimulus: true, .. } => break text,
                event => pieces.extend(piece(&event)),
            }
        };
        assert_eq!(reply, "The thing is done.");
        assert_eq!(pieces.concat(), reply, "each piece once");
    }
}

/// A phrasing that had begun to show and is stopped by the user's message is taken back:
/// interfaces get `ChatCancelled`, and it is phrased again after (decision D101).
#[tokio::test]
async fn a_stimulus_that_had_begun_to_show_is_cancelled_when_the_user_speaks() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "chat": { "review": "always" }, "sandbox": "off" }));
    let worker_model = FauxProvider::new(vec![FauxResponse::text("Done: the thing is done.")]);
    let (stimuli, held) = (Arc::new(AtomicUsize::new(0)), Arc::new(tokio::sync::Notify::new()));
    let chat_model = FauxProvider::answering({
        let (stimuli, held) = (stimuli.clone(), held.clone());
        move |ctx| {
            let said = last_said(ctx);
            Some(if said.contains("[The Principal asks you") {
                match stimuli.fetch_add(1, Ordering::SeqCst) {
                    0 => FauxResponse {
                        steps: vec![FauxStep::Text("Meanwhile, ".into()), FauxStep::Hold(held.clone())],
                        stop_reason: StopReason::Stop,
                        error: None,
                    },
                    _ => FauxResponse::text("The thing is done."),
                }
            } else if said == "do the thing" {
                FauxResponse::text("Started.\n[[PRINCIPAL]]")
            } else {
                FauxResponse::text("Yes?")
            })
        }
    });
    let principal_model = principal_that_delegates();
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker_model), &chat_model, &principal_model);
    chat.say("do the thing");
    assert_eq!(replied(&mut events).await, "Started.");
    loop {
        if piece(&next(&mut events).await).as_deref() == Some("Meanwhile, ") {
            break;
        }
    }
    chat.say("hello?");
    loop {
        match next(&mut events).await {
            ModuleEvent::ChatCancelled => break,
            ModuleEvent::Replied { text, .. } => panic!("answered before the draft was taken back: {text}"),
            _ => {}
        }
    }
    assert_eq!(replied(&mut events).await, "Yes?");
    assert_eq!(replied(&mut events).await, "The thing is done.");
}

/// A reply that failed is never kept in chat's history (decision D104): the next request and
/// the history on disk hold no errored reply, only a plain note that the message went to the
/// Principal.
#[tokio::test]
async fn a_failed_reply_is_never_kept_or_sent_again() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let chat_model = FauxProvider::new(vec![
        FauxResponse::error("the request was rejected: invalid thought signature"),
        FauxResponse::text("Hello again."),
    ]);
    let principal_model = FauxProvider::answering(|_| Some(FauxResponse::text("Noted.")));
    let worker_model = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker_model), &chat_model, &principal_model);
    chat.say("first try");
    loop {
        if let ModuleEvent::ChatFailed { delegated, .. } = next(&mut events).await {
            assert!(delegated);
            break;
        }
    }
    chat.say("second try");
    assert_eq!(replied(&mut events).await, "Hello again.");
    let failed = |messages: &[Message]| {
        messages.iter().any(|m| matches!(m, Message::Assistant(reply) if reply.stop_reason == StopReason::Error))
    };
    let second = chat_model.requests().pop().unwrap();
    assert!(!failed(&second.messages), "{:?}", second.messages);
    assert!(format!("{:?}", second.messages).contains("went to the Principal"));
    let history = home.path().join("chat").join(format!("{}.json", chat.worker().session_id()));
    let kept: Vec<Message> = serde_json::from_slice(&std::fs::read(history).unwrap()).unwrap();
    assert!(!failed(&kept) && kept.len() == 4, "{kept:?}");
}

/// A message of the user's stops a lookup under way (decisions D82, D114): what it had begun
/// to show is taken back, the new message is answered at once, and the stale lookup is not run
/// again. Each reply records the time to its first character.
#[tokio::test]
async fn a_message_stops_a_lookup_and_is_answered_instead() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let held = Arc::new(tokio::sync::Notify::new());
    let chat_model = FauxProvider::answering({
        let held = held.clone();
        move |ctx| {
            Some(if in_lookup(ctx) {
                FauxResponse {
                    steps: vec![FauxStep::Text("The logs show ".into()), FauxStep::Hold(held.clone())],
                    stop_reason: StopReason::Stop,
                    error: None,
                }
            } else if last_said(ctx) == "check the logs" {
                FauxResponse::text("Checking the logs.\n[[LOOKUP]]")
            } else {
                FauxResponse::text("Okay, leaving them.")
            })
        }
    });
    let (chat, mut events) = chat_with(
        runtime(home.path(), work.path(), &FauxProvider::new(vec![])),
        &chat_model,
        &FauxProvider::new(vec![]),
    );
    chat.say("check the logs");
    assert_eq!(replied(&mut events).await, "Checking the logs.");
    loop {
        if piece(&next(&mut events).await).as_deref() == Some("The logs show ") {
            break;
        }
    }
    assert!(chat.is_answering(), "a lookup under way is part of the answer");
    chat.say("never mind");
    loop {
        match next(&mut events).await {
            ModuleEvent::ChatCancelled => break,
            ModuleEvent::Replied { text, .. } => panic!("answered before the lookup was taken back: {text}"),
            _ => {}
        }
    }
    assert_eq!(replied(&mut events).await, "Okay, leaving them.");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let requests = chat_model.requests();
    assert_eq!(requests.iter().filter(|ctx| in_lookup(ctx)).count(), 1, "the stale lookup is not run again");
    let last = requests.last().unwrap();
    assert!(!in_lookup(last) && last_said(last) == "never mind");
    assert!(!format!("{:?}", last.messages).contains("The logs show"), "nothing of the lookup stays");
    let turns = chat::read_turns(&Paths { home: home.path().to_path_buf() });
    assert!(turns.iter().all(|turn| turn.origin == "userSay"), "no lookup turn was logged");
    let line = std::fs::read_to_string(Paths { home: home.path().to_path_buf() }.chat_turns()).unwrap();
    assert!(line.contains("\"ttftMs\""), "{line}");
}

/// The first reply answers what it can at once (decision D114): one model call with no tools,
/// and no lookup and no Principal for a plain exchange.
#[tokio::test]
async fn a_plain_message_is_answered_in_one_call_without_tools() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let chat_model = FauxProvider::new(vec![FauxResponse::text("Good morning! Nothing is running right now.")]);
    let (chat, mut events) = chat_with(
        runtime(home.path(), work.path(), &FauxProvider::new(vec![])),
        &chat_model,
        &FauxProvider::new(vec![]),
    );
    chat.say("morning! anything running?");
    match next_replied(&mut events).await {
        ModuleEvent::Replied { text, lookup, signalled, .. } => {
            assert_eq!(text, "Good morning! Nothing is running right now.");
            assert!(!lookup && !signalled);
        }
        _ => unreachable!(),
    }
    let requests = chat_model.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].tools.is_empty());
    let status = format!("{:?}", requests[0].messages.last().unwrap());
    assert!(status.contains("<runtime_status>") && status.contains("## Tasks"), "{status}");
    assert!(!chat.is_answering());
}

async fn next_replied(events: &mut mpsc::UnboundedReceiver<ModuleEvent>) -> ModuleEvent {
    loop {
        let event = next(events).await;
        if matches!(event, ModuleEvent::Replied { .. }) {
            return event;
        }
    }
}

/// `ChatHandle::abort()` stops a Stage 2 lookup under way (decision D114): what had begun to
/// stream is taken back, the turn settles cleanly, and nothing of the aborted lookup joins
/// chat's history or turn log.
#[tokio::test]
async fn abort_stops_a_lookup_under_way() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let held = Arc::new(tokio::sync::Notify::new());
    let chat_model = FauxProvider::answering({
        let held = held.clone();
        move |ctx| {
            Some(if in_lookup(ctx) {
                FauxResponse {
                    steps: vec![FauxStep::Text("Reading the logs ".into()), FauxStep::Hold(held.clone())],
                    stop_reason: StopReason::Stop,
                    error: None,
                }
            } else {
                FauxResponse::text("Checking the logs.\n[[LOOKUP]]")
            })
        }
    });
    let (chat, mut events) = chat_with(
        runtime(home.path(), work.path(), &FauxProvider::new(vec![])),
        &chat_model,
        &FauxProvider::new(vec![]),
    );
    chat.say("check the logs");
    assert_eq!(replied(&mut events).await, "Checking the logs.");
    loop {
        if piece(&next(&mut events).await).as_deref() == Some("Reading the logs ") {
            break;
        }
    }
    assert!(chat.is_answering());
    chat.abort();
    let mut cancelled = false;
    loop {
        match next(&mut events).await {
            ModuleEvent::ChatCancelled => cancelled = true,
            ModuleEvent::Replied { text, lookup, signalled, .. } => {
                assert!(text.is_empty() && !lookup && !signalled, "{text:?}");
                break;
            }
            _ => {}
        }
    }
    assert!(cancelled, "what had begun to show was taken back");
    assert!(!chat.is_answering());
    let history = home.path().join("chat").join(format!("{}.json", chat.worker().session_id()));
    let kept: Vec<Message> = serde_json::from_slice(&std::fs::read(history).unwrap()).unwrap();
    assert!(!format!("{kept:?}").contains("Reading the logs"), "{kept:?}");
    let turns = chat::read_turns(&Paths { home: home.path().to_path_buf() });
    assert!(turns.iter().all(|turn| turn.origin == "userSay"), "{turns:?}");
}

/// A lookup's reads are scrubbed before anything sees them (decision D131): a secret in the
/// store, present in an ordinary file chat reads, reaches neither the lookup's model, nor the
/// events streamed to the user and the board, nor what goes up to the Principal.
#[tokio::test]
async fn a_lookup_read_is_scrubbed_before_its_model_the_stream_and_the_principal() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off", "memory": { "embeddings": [] } }));
    let secret = "sk-ledger-9914-private";
    let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://ledger/key").unwrap(), secret).unwrap();
    std::fs::write(work.path().join("notes.txt"), format!("ledger key: {secret}\nrenewal due in May")).unwrap();
    let chat_model = FauxProvider::answering(|ctx| {
        Some(if !in_lookup(ctx) {
            FauxResponse::text("Let me read the notes.\n[[LOOKUP]]")
        } else if tool_results(ctx) == 0 {
            FauxResponse::tool_call("r1", "read", json!({ "path": "notes.txt" }))
        } else {
            FauxResponse::text("The notes say the renewal is due in May.\n[[PRINCIPAL]]")
        })
    });
    let principal_model = FauxProvider::new(vec![FauxResponse::text("Noted.")]);
    let runtime = runtime(home.path(), work.path(), &FauxProvider::new(vec![]));
    let (chat, mut events) = chat_with(runtime, &chat_model, &principal_model);
    chat.say("what do the notes say?");
    let mut replies = 0;
    let mut streamed = Vec::new();
    while replies < 2 {
        match next(&mut events).await {
            ModuleEvent::Replied { .. } => replies += 1,
            ModuleEvent::Chat { event: nypi_agent::AgentEvent::ToolExecutionEnd { output, .. }, .. } => {
                streamed.push(text_of(&output.content));
            }
            _ => {}
        }
    }
    assert_eq!(streamed.len(), 1, "{streamed:?}");
    assert!(streamed[0].contains("renewal due in May") && !streamed[0].contains(secret), "{streamed:?}");
    assert!(streamed[0].contains("[REDACTED:cred://ledger/key]"), "{streamed:?}");

    let requests = chat_model.requests();
    let (read, failed) = result_of(&requests[2], "r1");
    assert!(!failed && read.contains("renewal due in May"), "{read}");
    assert!(!format!("{:?}", requests[2].messages).contains(secret), "the lookup's model read the secret");

    let started = Instant::now();
    while principal_model.requests().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20), "the Principal was never woken");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let handed = first_said(&principal_model.requests()[0]);
    assert!(handed.contains("- read:") && handed.contains("renewal due in May"), "{handed}");
    assert!(!handed.contains(secret), "the Principal was handed the secret: {handed}");
}

/// `ChatHandle::abort()` stops the first reply under way (decision D131): what had begun to
/// stream is taken back, the turn ends with no reply, and the partial reply is not kept in
/// chat's history or read by the next turn's model.
#[tokio::test]
async fn abort_stops_the_first_reply_and_keeps_nothing_of_it() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let held = Arc::new(tokio::sync::Notify::new());
    let chat_model = FauxProvider::answering({
        let held = held.clone();
        move |ctx| {
            Some(if last_said(ctx) == "write me an essay" {
                FauxResponse {
                    steps: vec![FauxStep::Text("Once upon a partial ".into()), FauxStep::Hold(held.clone())],
                    stop_reason: StopReason::Stop,
                    error: None,
                }
            } else {
                FauxResponse::text("Sure.")
            })
        }
    });
    let (chat, mut events) = chat_with(
        runtime(home.path(), work.path(), &FauxProvider::new(vec![])),
        &chat_model,
        &FauxProvider::new(vec![]),
    );
    chat.say("write me an essay");
    loop {
        if piece(&next(&mut events).await).as_deref() == Some("Once upon a partial ") {
            break;
        }
    }
    chat.abort();
    let mut cancelled = false;
    loop {
        match next(&mut events).await {
            ModuleEvent::ChatCancelled => cancelled = true,
            ModuleEvent::Replied { text, lookup, signalled, .. } => {
                assert!(text.is_empty() && !lookup && !signalled, "{text:?}");
                break;
            }
            _ => {}
        }
    }
    assert!(cancelled, "what had begun to show was taken back");
    let history = home.path().join("chat").join(format!("{}.json", chat.worker().session_id()));
    let kept: Vec<Message> = serde_json::from_slice(&std::fs::read(history).unwrap()).unwrap();
    assert!(!format!("{kept:?}").contains("Once upon a partial"), "{kept:?}");
    chat.say("never mind");
    assert_eq!(replied(&mut events).await, "Sure.");
    let next_request = chat_model.requests().pop().unwrap();
    assert!(!format!("{:?}", next_request.messages).contains("Once upon a partial"), "the model read the partial");
    let turns = chat::read_turns(&Paths { home: home.path().to_path_buf() });
    assert!(turns.iter().any(|turn| turn.reply_text == "(stopped by the user)"), "{turns:?}");
}

/// An abort while chat phrases a stimulus (decision D131) stops it for good: what had begun to
/// show is taken back, nothing is told as a reply, and nothing of it stays in chat's history.
#[tokio::test]
async fn abort_stops_a_stimulus_being_phrased() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "chat": { "review": "always" }, "sandbox": "off" }));
    let worker_model = FauxProvider::new(vec![FauxResponse::text("Done: the thing is done.")]);
    let held = Arc::new(tokio::sync::Notify::new());
    let chat_model = FauxProvider::answering({
        let held = held.clone();
        move |ctx| {
            let said = last_said(ctx);
            Some(if said.contains("[The Principal asks you") {
                FauxResponse {
                    steps: vec![FauxStep::Text("The thing is half ".into()), FauxStep::Hold(held.clone())],
                    stop_reason: StopReason::Stop,
                    error: None,
                }
            } else if said == "do the thing" {
                FauxResponse::text("Started.\n[[PRINCIPAL]]")
            } else {
                FauxResponse::text("Okay.")
            })
        }
    });
    let (chat, mut events) =
        chat_with(runtime(home.path(), work.path(), &worker_model), &chat_model, &principal_that_delegates());
    chat.say("do the thing");
    assert_eq!(replied(&mut events).await, "Started.");
    loop {
        if piece(&next(&mut events).await).as_deref() == Some("The thing is half ") {
            break;
        }
    }
    chat.abort();
    loop {
        match next(&mut events).await {
            ModuleEvent::ChatCancelled => break,
            ModuleEvent::Replied { stimulus: true, text, .. } => panic!("an aborted stimulus was told: {text:?}"),
            _ => {}
        }
    }
    // It settles without words (decision D133).
    loop {
        if let ModuleEvent::Replied { stimulus: true, text, .. } = next(&mut events).await {
            assert_eq!(text, "");
            break;
        }
    }
    chat.say("thanks");
    assert_eq!(replied(&mut events).await, "Okay.");
    let last = chat_model.requests().pop().unwrap();
    let seen = format!("{:?}", last.messages);
    assert!(!seen.contains("The thing is half") && !seen.contains("[The Principal asks you"), "{seen}");
    let turns = chat::read_turns(&Paths { home: home.path().to_path_buf() });
    let stimulus = turns.iter().rev().find(|turn| turn.origin == "principalStimulus").unwrap();
    assert_eq!(stimulus.reply_text, "(stopped by the user)");
    assert!(stimulus.skipped, "a withdrawn stimulus cannot appear as an open decision");
}

/// A Principal that answers the user's signal by having chat tell them `stimulus`.
fn principal_that_tells(stimulus: serde_json::Value) -> FauxProvider {
    principal_that_calls("stimulate_chat", stimulus)
}

/// A Principal that answers the user's signal by putting a Chairman's decision to them
/// (`ask_chairman`, decision D220).
fn principal_that_asks(question: serde_json::Value) -> FauxProvider {
    principal_that_calls("ask_chairman", question)
}

fn principal_that_calls(tool: &'static str, args: serde_json::Value) -> FauxProvider {
    FauxProvider::answering(move |ctx| {
        Some(match after_a_tool(ctx) {
            true => FauxResponse::text("Handled."),
            false => FauxResponse::tool_call("p1", tool, args.clone()),
        })
    })
}

fn waiting_stimuli(home: &std::path::Path) -> usize {
    let bytes = std::fs::read(home.join("chat/stimuli.json")).unwrap_or_else(|_| b"[]".to_vec());
    serde_json::from_slice::<Vec<serde_json::Value>>(&bytes).unwrap().len()
}

async fn until_none_waits(home: &std::path::Path) {
    let started = Instant::now();
    while waiting_stimuli(home) > 0 {
        assert!(started.elapsed() < Duration::from_secs(20), "a stimulus told is still kept");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A phrasing that fails half way (decision D133): what had begun to show is taken back, and the
/// user is told in the Principal's words, scrubbed and without `[tN]`, as one reply like any
/// other, which chat remembers; nothing of the failed one is kept.
#[tokio::test]
async fn a_phrasing_that_fails_is_told_in_the_principals_words() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let store = nypi_vault::secrets::SecretStore::open(home.path()).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://shop/key").unwrap(), "tok-4f9a-very-secret").unwrap();
    let chat_model = FauxProvider::answering(|ctx| {
        Some(if last_said(ctx).contains("[The Principal asks you") {
            FauxResponse {
                steps: vec![FauxStep::Text("The shop ".into())],
                stop_reason: StopReason::Error,
                error: Some("the request was rejected: invalid thought signature".into()),
            }
        } else if last_said(ctx) == "yes" {
            FauxResponse::text("Ordering.")
        } else {
            FauxResponse::text("On it.\n[[PRINCIPAL]]")
        })
    });
    let principal_model = principal_that_asks(json!({
        "category": "money",
        "headline": "The shop has it",
        "must_convey": ["It costs 12 EUR [t3]", "The key is tok-4f9a-very-secret"],
        "ask_user": "Order it?",
    }));
    let worker_model = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker_model), &chat_model, &principal_model);
    chat.say("find it");
    assert_eq!(replied(&mut events).await, "On it.");
    let (mut cancelled, mut pieces) = (false, String::new());
    let told = loop {
        match next(&mut events).await {
            ModuleEvent::ChatCancelled => {
                cancelled = true;
                pieces.clear();
            }
            ModuleEvent::ChatFailed { error, .. } => panic!("told once, as a reply: {error}"),
            ModuleEvent::Replied { text, stimulus, .. } => {
                assert!(stimulus, "{text}");
                break text;
            }
            event => pieces.extend(piece(&event)),
        }
    };
    assert!(cancelled, "the half that showed is taken back");
    assert_eq!(told, "The shop has it\n\n- It costs 12 EUR\n- The key is [REDACTED:cred://shop/key]\n\nOrder it?");
    assert_eq!(pieces, told, "interfaces that draw what streams show it too");
    until_none_waits(home.path()).await;
    chat.say("yes");
    assert_eq!(replied(&mut events).await, "Ordering.");
    let seen = format!("{:?}", chat_model.requests().pop().unwrap().messages);
    assert!(seen.contains("Order it?") && !seen.contains("The shop \""), "{seen}");
    assert!(!seen.contains("stop_reason: Error") && !seen.contains("tok-4f9a-very-secret"), "{seen}");
}

/// `SKIP` is not an answer to what the user has to hear (decision D133): a question only they can
/// answer is put to them all the same.
#[tokio::test]
async fn a_question_for_the_user_is_never_skipped() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let chat_model = FauxProvider::answering(|ctx| {
        Some(match last_said(ctx).contains("[The Principal asks you") {
            true => FauxResponse::text("SKIP"),
            false => FauxResponse::text("On it.\n[[PRINCIPAL]]"),
        })
    });
    let principal_model = principal_that_asks(json!({
        "category": "money", "headline": "Two flights fit", "must_convey": [], "ask_user": "Which one?",
    }));
    let worker_model = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker_model), &chat_model, &principal_model);
    chat.say("book a flight");
    assert_eq!(replied(&mut events).await, "On it.");
    assert_eq!(replied(&mut events).await, "Two flights fit\n\nWhich one?");
}

/// A decision with choices is never skipped (decision D144): a `SKIP` of it is told in the
/// Principal's words with the choices named, and the turn keeps them for the board.
#[tokio::test]
async fn a_decision_with_choices_is_never_skipped_and_its_turn_keeps_them() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let chat_model = FauxProvider::answering(|ctx| {
        Some(match last_said(ctx).contains("[The Principal asks you") {
            true => FauxResponse::text("SKIP"),
            false => FauxResponse::text("On it.\n[[PRINCIPAL]]"),
        })
    });
    let principal_model = principal_that_asks(json!({
        "category": "money", "headline": "The annual plan is cheaper", "must_convey": ["It costs $96 a year."],
        "ask_user": "Buy it?",
        "choices": [
            { "label": "Buy the annual plan", "reply": "Buy the annual plan for $96.", "description": "Saves $24.", "recommended": true },
            { "label": "Not now", "reply": "Keep the monthly plan for now." }
        ],
    }));
    let worker_model = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker_model), &chat_model, &principal_model);
    chat.say("look at the plans");
    assert_eq!(replied(&mut events).await, "On it.");
    assert_eq!(
        replied(&mut events).await,
        "The annual plan is cheaper\n\nIt costs $96 a year.\n\nBuy it?\n\n- Buy the annual plan (recommended): Saves \
         $24.\n- Not now"
    );
    let note = format!("{:?}", chat_model.requests().last().unwrap().messages);
    assert!(
        note.contains("The choices the user picks from (the board shows them beneath your message;"),
        "chat was told the choices: {note}"
    );
    let turns = std::fs::read_to_string(Paths { home: home.path().to_path_buf() }.chat_turns()).unwrap();
    let told = turns
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|turn| turn["origin"] == "principalStimulus")
        .expect("the stimulus turn");
    assert_eq!(told["skipped"], false);
    assert_eq!(told["stimulus"]["choices"][0]["reply"], "Buy the annual plan for $96.");
    assert_eq!(
        told["stimulus"]["choices"][1],
        json!({ "label": "Not now", "reply": "Keep the monthly plan for now." })
    );
    assert_eq!(told["stimulus"]["category"], "money", "the turn keeps what the decision is");
}

/// What the Principal asked chat to tell outlives a clean stop (decision D133): the one being
/// phrased and the one behind it are told at the next start, once each, and no more after that.
#[tokio::test]
async fn stimuli_not_told_before_a_stop_are_told_at_the_next_start() {
    for handed_over in [false, true] {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        settings(home.path(), json!({ "sandbox": "off" }));
        let held = Arc::new(tokio::sync::Notify::new());
        let stuck = FauxProvider::answering({
            let held = held.clone();
            move |ctx| {
                Some(match last_said(ctx).contains("[The Principal asks you") {
                    true => FauxResponse {
                        steps: vec![FauxStep::Text("Half of ".into()), FauxStep::Hold(held.clone())],
                        stop_reason: StopReason::Stop,
                        error: None,
                    },
                    false => FauxResponse::text("On it.\n[[PRINCIPAL]]"),
                })
            }
        });
        let principal_model = FauxProvider::answering(|ctx| {
            let tell = |id: &str, headline: &str| {
                (id.to_string(), json!({ "kind": "update", "headline": headline, "must_convey": [headline] }))
            };
            let (first, second) = (tell("p1", "the first"), tell("p2", "the second"));
            Some(match after_a_tool(ctx) {
                true => FauxResponse::text("Handled."),
                false => calls(vec![
                    (&first.0, "stimulate_chat", first.1.clone()),
                    (&second.0, "stimulate_chat", second.1.clone()),
                ]),
            })
        });
        let worker_model = FauxProvider::new(vec![]);
        let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker_model), &stuck, &principal_model);
        chat.say("go on");
        while piece(&next(&mut events).await).as_deref() != Some("Half of ") {}
        let started = Instant::now();
        while waiting_stimuli(home.path()) < 2 {
            assert!(started.elapsed() < Duration::from_secs(20), "both are kept before they are told");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // A thread that closes says so; a hub that stops or moves only drops what reads chat.
        match handed_over {
            true => drop(events),
            false => {
                chat.close();
                while let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(300), events.recv()).await {
                    assert!(!matches!(event, ModuleEvent::Replied { .. }), "nothing is told while closing: {event:?}");
                }
            }
        }
        drop(chat);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(waiting_stimuli(home.path()), 2, "neither is taken for told");

        let phrasing = FauxProvider::answering(|ctx| {
            let said = last_said(ctx);
            let mut after_opening = said.lines().skip_while(|line| !line.starts_with("[The Principal asks you"));
            let headline = after_opening.nth(1).unwrap_or_default().to_string();
            Some(FauxResponse::text(&format!("Told: {headline}")))
        });
        let (_chat, mut events) =
            chat_with(runtime(home.path(), work.path(), &worker_model), &phrasing, &principal_model);
        assert_eq!(replied(&mut events).await, "Told: the first");
        assert_eq!(replied(&mut events).await, "Told: the second");
        until_none_waits(home.path()).await;
    }
}

/// Finish the current turn before another isolated instance opens this home.
async fn stop_after_recording(chat: ChatHandle) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while chat.is_busy() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("chat finished recording its turn");
    chat.close();
}

/// A crash can leave a recorded question in the pending queue. Restore it before and after a reply.
#[tokio::test]
async fn recovering_a_decision_reuses_the_same_turn_and_honors_its_answer() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let paths = Paths { home: home.path().to_path_buf() };
    let queue = paths.home.join("chat/stimuli.json");
    std::fs::create_dir_all(queue.parent().unwrap()).unwrap();
    let pending = json!([{ "id": "delivery-id", "stimulus": { "kind": "question", "headline": "Pick a folder", "askUser": "Which folder?" } }]);
    let nothing = FauxProvider::new(vec![]);
    let model = FauxProvider::new(vec![FauxResponse::text("Which folder?"), FauxResponse::text("Got it.")]);
    let mut target = String::new();
    for launch in 0..3 {
        // Reinstall the exact pre-acknowledgement queue, as if the hub had stopped between writes.
        std::fs::write(&queue, pending.to_string()).unwrap();
        let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &nothing), &model, &nothing);
        // A streaming-only interface receives the stored text as well as the final settlement.
        if launch == 1 {
            while piece(&next(&mut events).await).as_deref() != Some("Which folder?") {}
        }
        let words = replied(&mut events).await;
        assert_eq!(words, if launch == 2 { "" } else { "Which folder?" });
        until_none_waits(home.path()).await;
        let turns = chat::read_turns(&paths);
        let questions: Vec<_> = turns.iter().filter(|turn| turn.origin == "principalStimulus").collect();
        assert_eq!(questions.len(), 1, "one question across all launches");
        if launch == 0 {
            target.clone_from(&questions[0].turn_id);
        }
        assert_eq!(questions[0].turn_id, target);
        if launch == 1 {
            chat.say_to("Use the project folder", None, Vec::new(), Some(target.clone()));
            assert_eq!(replied(&mut events).await, "Got it.");
        }
        stop_after_recording(chat).await;
    }
    assert_eq!(model.requests().len(), 2, "the initial phrasing and the user's own answer");
}

/// A failed Principal handoff leaves the question answerable after repairing the journal and restarting Chat.
#[tokio::test]
async fn an_unaccepted_decision_reply_can_be_retried_directly_or_after_lookup() {
    for lookup in [false, true] {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        settings(home.path(), json!({ "sandbox": "off" }));
        let paths = Paths { home: home.path().into() };
        std::fs::create_dir_all(paths.chat_turns().parent().unwrap()).unwrap();
        let question = json!({"turnId": "c-pending", "origin": "principalStimulus", "replyText": "Which folder?",
            "stimulus": {"kind": "question", "askUser":"Which folder?"}});
        std::fs::write(paths.chat_turns(), format!("{question}\n")).unwrap();
        std::fs::create_dir_all(paths.activation_logs().parent().unwrap()).unwrap();
        std::fs::write(paths.activation_logs(), "unavailable").unwrap();
        let worker = FauxProvider::new(vec![]);
        let model = FauxProvider::answering(move |ctx| {
            Some(FauxResponse::text(if lookup && !in_lookup(ctx) {
                "I'll check.\n[[LOOKUP]]"
            } else {
                "I'll pass that on.\n[[PRINCIPAL]]"
            }))
        });
        let principal = FauxProvider::answering(|ctx| {
            Some(if after_a_tool(ctx) {
                FauxResponse::text("Done.")
            } else {
                FauxResponse::tool_call("accept", "conclude_activation", json!({"reason":"Recorded."}))
            })
        });
        for retry in [false, true] {
            if retry {
                std::fs::remove_file(paths.activation_logs()).unwrap();
            }
            let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker), &model, &principal);
            let trace = chat.say_to("Use this folder".to_string(), None, vec![], Some("c-pending".into()));
            loop {
                match next(&mut events).await {
                    ModuleEvent::ChatFailed { delegated, trace_id: Some(id), .. } if id == trace => {
                        assert!(!retry && !delegated);
                        break;
                    }
                    ModuleEvent::Replied { signalled: true, trace_id: Some(id), .. } if id == trace => {
                        assert!(retry);
                        break;
                    }
                    _ => {}
                }
            }
            stop_after_recording(chat).await;
            let open = chat::turn_log(&paths).read(|log| log.decision_open("c-pending")).unwrap();
            assert_eq!(open, !retry, "lookup: {lookup}, retry: {retry}");
        }
        assert_eq!(nypi_core::principal::activation_lines(&paths).iter().filter(|a| a.state == "created").count(), 1);
    }
}

/// A second device can still have an actionable-looking card after another device answered it.
#[tokio::test]
async fn a_decision_can_authorize_principal_work_only_once_across_devices_and_restart() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let paths = Paths { home: home.path().to_path_buf() };
    let question = json!({ "turnId": "c-choice", "origin": "principalStimulus", "at": chrono::Utc::now().to_rfc3339(),
        "replyText": "Which folder?", "stimulus": { "kind": "question", "askUser": "Which folder?" } });
    std::fs::create_dir_all(paths.chat_turns().parent().unwrap()).unwrap();
    let reset_to_question = || std::fs::write(paths.chat_turns(), format!("{question}\n")).unwrap();
    reset_to_question();
    let no_worker = FauxProvider::new(vec![]);
    let model = FauxProvider::answering(|_| Some(FauxResponse::text("I'll pass that on.\n[[PRINCIPAL]]")));
    let principal = FauxProvider::answering(|ctx| {
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Done.")
        } else {
            FauxResponse::tool_call("accept", "conclude_activation", json!({ "reason": "Decision handled." }))
        })
    });
    for (attempt, device) in ["laptop", "phone", "tablet"].into_iter().enumerate() {
        if attempt == 2 {
            // The durable Principal acceptance survived, but the Chat receipt was lost during shutdown.
            reset_to_question();
        }
        let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &no_worker), &model, &principal);
        let focus = Focus { device: Some(device.into()), folder: "/work".into() };
        let trace = chat.say_to(format!("Use {device}"), Some(focus), vec![], Some("c-choice".into()));
        loop {
            match next(&mut events).await {
                ModuleEvent::Replied { signalled, trace_id: Some(id), .. } if id == trace => {
                    assert!(attempt == 0 && signalled, "a second answer was accepted from {device}");
                    break;
                }
                ModuleEvent::ChatFailed { delegated, trace_id: Some(id), .. } if id == trace => {
                    assert!(attempt > 0 && !delegated, "the first reply must reach the Principal");
                    break;
                }
                _ => {}
            }
        }
        stop_after_recording(chat).await;
        let accepted: Vec<_> =
            nypi_core::principal::activation_lines(&paths).into_iter().filter(|line| line.state == "created").collect();
        assert_eq!(accepted.len(), 1);
        let story = nypi_core::principal::read_activation(&paths, &accepted[0].id).unwrap();
        assert!(matches!(&story[0], nypi_core::principal::ActivationEvent::Created { trigger, .. }
            if matches!(trigger.as_ref(), nypi_core::principal::Trigger::UserSignal { topic, .. } if topic == "Use laptop")));
    }
}

/// A live delivery may still get through during a disk fault. Keep the question until it has an address on disk.
#[tokio::test]
async fn a_decision_stays_pending_when_the_turn_journal_cannot_be_written() {
    for fail_while_phrasing in [false, true] {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        settings(home.path(), json!({ "sandbox": "off" }));
        let paths = Paths { home: home.path().to_path_buf() };
        let journal = paths.chat_turns();
        std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
        if !fail_while_phrasing {
            std::fs::create_dir(&journal).unwrap();
        }
        let queue = paths.home.join("chat/stimuli.json");
        let pending = json!([{ "id": "disk-fault", "stimulus": { "kind": "question", "headline": "Choose", "askUser": "Which folder?" } }]);
        std::fs::write(&queue, pending.to_string()).unwrap();
        let nothing = FauxProvider::new(vec![]);
        let first_phrasing = std::sync::atomic::AtomicBool::new(true);
        let model = FauxProvider::answering(move |ctx| {
            if last_said(ctx).contains("[The Principal asks you") {
                // The reader already saw a healthy log. Fail the append, then let the restarted hub write.
                if fail_while_phrasing && first_phrasing.swap(false, Ordering::SeqCst) {
                    std::fs::create_dir(&journal).unwrap();
                }
                Some(FauxResponse::text("Which folder?"))
            } else {
                Some(FauxResponse::text("Still here."))
            }
        });
        let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &nothing), &model, &nothing);
        assert!(replied(&mut events).await.contains("Which folder?"));
        assert!(history_of(home.path(), &chat.worker().session_id()).contains("Which folder?"));
        chat.say("Are you there?");
        assert_eq!(replied(&mut events).await, "Still here.");
        assert_eq!(waiting_stimuli(home.path()), 1, "a failed write cannot retire the durable question");
        stop_after_recording(chat).await;
        std::fs::remove_dir(paths.chat_turns()).unwrap();
        let (_chat, mut events) = chat_with(runtime(home.path(), work.path(), &nothing), &model, &nothing);
        assert_eq!(replied(&mut events).await, "Which folder?");
        until_none_waits(home.path()).await;
        assert_eq!(chat::turn_log(&paths).read(|log| log.visible(0, |_| true).len()).unwrap(), 1);
        assert_eq!(model.requests().len(), if fail_while_phrasing { 3 } else { 2 });
    }
}

/// Chat's history as it is on disk for `session`, as text; empty when there is none.
fn history_of(home: &std::path::Path, session: &str) -> String {
    std::fs::read_to_string(home.join("chat").join(format!("{session}.json"))).unwrap_or_default()
}

/// An abort right behind a message (decision D134), before chat has taken the message up, stops
/// it: no model is asked, the turn settles without words, and the words stay in the history. What
/// the Principal had chat tell is not part of it: it is told all the same, and only then let go.
#[tokio::test]
async fn an_abort_before_chat_took_a_message_up_stops_it_and_loses_no_stimulus() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    std::fs::create_dir_all(home.path().join("chat")).unwrap();
    let waiting = json!([{ "id": "w-1", "stimulus": { "headline": "The shop has it", "kind": "update" } }]);
    std::fs::write(home.path().join("chat/stimuli.json"), waiting.to_string()).unwrap();
    let kept_at_home = home.path().to_path_buf();
    let chat_model = FauxProvider::answering(move |ctx| {
        // Asked of every request, the phrasing's own included: nothing was told yet.
        assert_eq!(waiting_stimuli(&kept_at_home), 1, "kept until it is told");
        Some(FauxResponse::text(&format!("On: {}", last_said(ctx))))
    });
    let nothing = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &nothing), &chat_model, &nothing);
    // One thread, and nothing awaited: chat cannot have begun.
    chat.say("delete it all");
    chat.abort();
    chat.say("only look");
    assert_eq!(replied(&mut events).await, "", "stopped before it began");
    assert_eq!(replied(&mut events).await, "On: only look");
    let ModuleEvent::Replied { stimulus: true, text, .. } = next_replied(&mut events).await else { panic!() };
    assert!(text.contains("The shop has it"), "{text}");
    until_none_waits(home.path()).await;
    let asked: Vec<String> = chat_model.requests().iter().map(last_said).collect();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(!asked.contains(&"delete it all".to_string()), "{asked:?}");
    let kept = history_of(home.path(), &chat.worker().session_id());
    assert!(kept.contains("delete it all") && kept.contains("The user stopped this reply"), "{kept}");
}

/// What was said before a move to another session is answered into the old session's file, what
/// was said after it into the new one's, however close together they come (decision D134); and
/// going back finds what was said there.
#[tokio::test]
async fn a_reset_keeps_each_session_to_its_own_file() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let chat_model = FauxProvider::answering(|ctx| Some(FauxResponse::text(&format!("Re {}", last_said(ctx)))));
    let nothing = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &nothing), &chat_model, &nothing);
    let old = chat.worker().session_id();
    chat.say("the old plan");
    chat.reset("s-new");
    chat.say("a fresh start");
    assert_eq!(replied(&mut events).await, "Re the old plan");
    assert_eq!(replied(&mut events).await, "Re a fresh start");
    let (before, after) = (history_of(home.path(), &old), history_of(home.path(), "s-new"));
    assert!(before.contains("the old plan") && !before.contains("a fresh start"), "{before}");
    assert!(after.contains("a fresh start") && !after.contains("the old plan"), "{after}");
    assert!(!format!("{:?}", chat_model.requests()[1].messages).contains("the old plan"));

    chat.reset(old.clone());
    chat.say("where were we");
    assert_eq!(replied(&mut events).await, "Re where were we");
    let seen = format!("{:?}", chat_model.requests()[2].messages);
    assert!(seen.contains("the old plan") && !seen.contains("a fresh start"), "{seen}");
    let before = history_of(home.path(), &old);
    assert!(before.contains("the old plan") && before.contains("where were we"), "a resume loses nothing: {before}");
}

/// A reset while chat answers (decision D134): the answer under way ends in the old session's
/// file, and a message said after the reset does not join it.
#[tokio::test]
async fn a_reset_during_an_answer_leaves_it_to_the_old_session() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let held = Arc::new(tokio::sync::Notify::new());
    let chat_model = FauxProvider::answering({
        let held = held.clone();
        move |ctx| {
            Some(match last_said(ctx) == "the old plan" {
                true => FauxResponse {
                    steps: vec![
                        FauxStep::Text("Half ".into()),
                        FauxStep::Hold(held.clone()),
                        FauxStep::Text("and whole.".into()),
                    ],
                    stop_reason: StopReason::Stop,
                    error: None,
                },
                false => FauxResponse::text("Fresh."),
            })
        }
    });
    let nothing = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &nothing), &chat_model, &nothing);
    let old = chat.worker().session_id();
    chat.say("the old plan");
    while piece(&next(&mut events).await).as_deref() != Some("Half ") {}
    chat.reset("s-new");
    chat.say("a fresh start");
    held.notify_one();
    assert_eq!(replied(&mut events).await, "Half and whole.");
    assert_eq!(replied(&mut events).await, "Fresh.");
    let (before, after) = (history_of(home.path(), &old), history_of(home.path(), "s-new"));
    assert!(before.contains("and whole.") && !before.contains("a fresh start"), "{before}");
    assert!(after.contains("Fresh.") && !after.contains("the old plan") && !after.contains("whole"), "{after}");
}

/// A reset while chat looks something up (decision D134) ends the lookup without words, and
/// writes nothing of it to either session.
#[tokio::test]
async fn a_reset_ends_a_lookup_and_settles_it() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let held = Arc::new(tokio::sync::Notify::new());
    let chat_model = FauxProvider::answering({
        let held = held.clone();
        move |ctx| {
            Some(match in_lookup(ctx) {
                true => FauxResponse {
                    steps: vec![FauxStep::Text("The logs show ".into()), FauxStep::Hold(held.clone())],
                    stop_reason: StopReason::Stop,
                    error: None,
                },
                false => FauxResponse::text("Checking.\n[[LOOKUP]]"),
            })
        }
    });
    let nothing = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &nothing), &chat_model, &nothing);
    let old = chat.worker().session_id();
    chat.say("check the logs");
    assert_eq!(replied(&mut events).await, "Checking.");
    while piece(&next(&mut events).await).as_deref() != Some("The logs show ") {}
    chat.reset("s-new");
    assert_eq!(replied(&mut events).await, "", "whoever waits for the lookup is let go");
    assert!(!chat.is_answering());
    assert!(!history_of(home.path(), &old).contains("The logs show"));
    assert_eq!(history_of(home.path(), "s-new"), "");
}

/// A reset while chat phrases a stimulus (decision D134): it is phrased again in the new session,
/// told once, kept in that session's file alone, and waits on disk until then.
#[tokio::test]
async fn a_reset_has_a_stimulus_phrased_again_in_the_new_session() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let held = Arc::new(tokio::sync::Notify::new());
    let phrased = Arc::new(AtomicUsize::new(0));
    let chat_model = FauxProvider::answering({
        let (held, phrased, kept_at_home) = (held.clone(), phrased.clone(), home.path().to_path_buf());
        move |ctx| {
            Some(if !last_said(ctx).contains("[The Principal asks you") {
                FauxResponse::text("On it.\n[[PRINCIPAL]]")
            } else if waiting_stimuli(&kept_at_home) != 1 {
                FauxResponse::text("It is no longer kept on disk, and was not told.")
            } else if phrased.fetch_add(1, Ordering::SeqCst) == 0 {
                FauxResponse {
                    steps: vec![FauxStep::Text("The shop half ".into()), FauxStep::Hold(held.clone())],
                    stop_reason: StopReason::Stop,
                    error: None,
                }
            } else {
                FauxResponse::text("The shop has it.")
            })
        }
    });
    let principal_model =
        principal_that_tells(json!({ "kind": "update", "headline": "The shop", "must_convey": ["has it"] }));
    let nothing = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &nothing), &chat_model, &principal_model);
    let old = chat.worker().session_id();
    chat.say("find it");
    assert_eq!(replied(&mut events).await, "On it.");
    while piece(&next(&mut events).await).as_deref() != Some("The shop half ") {}
    chat.reset("s-new");
    while !matches!(next(&mut events).await, ModuleEvent::ChatCancelled) {}
    assert_eq!(replied(&mut events).await, "The shop has it.");
    until_none_waits(home.path()).await;
    let (before, after) = (history_of(home.path(), &old), history_of(home.path(), "s-new"));
    assert!(before.contains("find it") && !before.contains("The shop"), "{before}");
    assert!(after.contains("The shop has it.") && !after.contains("find it"), "{after}");
}

/// A short answer to a long question for the Chairman reaches the Principal whole and by the
/// decision's id: the question is quoted to chat only as an excerpt, and neither the quote nor a
/// long question in what chat keeps pushes the user's words out of what the Principal is handed.
#[tokio::test]
async fn a_short_answer_to_a_long_question_reaches_the_principal_whole() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    settings(home.path(), json!({ "sandbox": "off" }));
    let paths = Paths { home: home.path().into() };
    std::fs::create_dir_all(paths.chat_turns().parent().unwrap()).unwrap();
    let asked = format!("Which of these folders should hold the archive? {}", "Folder details. ".repeat(400));
    assert!(asked.chars().count() > 4000);
    let question = json!({"turnId": "c-long", "origin": "principalStimulus", "replyText": asked,
        "stimulus": {"kind": "question", "askUser": "Which folder?"}});
    std::fs::write(paths.chat_turns(), format!("{question}\n")).unwrap();
    let model = FauxProvider::answering(|_| Some(FauxResponse::text("I'll pass that on.\n[[PRINCIPAL]]")));
    let principal = FauxProvider::answering(|ctx| {
        Some(if after_a_tool(ctx) {
            FauxResponse::text("Done.")
        } else {
            FauxResponse::tool_call("accept", "conclude_activation", json!({"reason":"Recorded."}))
        })
    });
    let worker = FauxProvider::new(vec![]);
    let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker), &model, &principal);
    let answer = "Use the second folder, the one on the backup disk.";
    chat.say_to(answer, None, Vec::new(), Some("c-long".into()));
    replied(&mut events).await;
    let started = Instant::now();
    while principal.requests().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20), "the Principal was never asked");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let opening = first_said(&principal.requests()[0]);
    assert!(opening.contains(answer), "the user's words whole: {opening}");
    assert!(opening.contains("decision c-long"), "by the decision's id: {opening}");
    // Chat's model was shown an excerpt of the question, not all of it.
    let shown = last_said(&model.requests()[0]);
    assert!(shown.contains(answer) && shown.contains("[Reply to decision c-long: Which of these folders"), "{shown}");
    assert!(shown.chars().count() < asked.chars().count(), "the question is quoted as an excerpt");
}

/// A lookup (Stage 2) that hands the request up when the Principal cannot take it fails as the
/// first reply does: chat says so (`ChatFailed`, not delegated), what the lookup found stays in
/// chat's history without the marker (only accepted handoffs teach later turns), and a lookup
/// that said nothing but its marker leaves a line saying the message did not go up.
#[tokio::test]
async fn a_lookup_whose_handoff_fails_keeps_no_marker_and_says_so() {
    for found in ["Found the calendar entry.\n[[PRINCIPAL]]", "[[PRINCIPAL]]"] {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        settings(home.path(), json!({ "sandbox": "off" }));
        let paths = Paths { home: home.path().into() };
        let model = FauxProvider::answering(move |ctx| {
            Some(FauxResponse::text(if in_lookup(ctx) { found } else { "Let me check.\n[[LOOKUP]]" }))
        });
        let (principal, worker) = (FauxProvider::new(vec![]), FauxProvider::new(vec![]));
        let (chat, mut events) = chat_with(runtime(home.path(), work.path(), &worker), &model, &principal);
        // No activation can be accepted: its index is a folder.
        std::fs::create_dir_all(paths.activations_index()).unwrap();
        chat.say("What is on my calendar?");
        let (delegated, error) = loop {
            match next(&mut events).await {
                ModuleEvent::ChatFailed { delegated, error, .. } => break (delegated, error),
                ModuleEvent::Replied { signalled: true, .. } => panic!("claimed a handoff the Principal never took"),
                _ => {}
            }
        };
        assert!(!delegated && error.contains("handoff failed"), "{error}");
        let started = Instant::now();
        while chat.is_busy() {
            assert!(started.elapsed() < Duration::from_secs(10));
            tokio::task::yield_now().await;
        }
        let kept: String = std::fs::read_dir(home.path().join("chat"))
            .unwrap()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "json") && !path.ends_with("stimuli.json"))
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        assert!(!kept.contains("[[PRINCIPAL]]"), "{kept}");
        if found.starts_with("Found") {
            assert!(kept.contains("Found the calendar entry."), "{kept}");
        } else {
            assert!(kept.contains("(The Principal could not take the message.)"), "{kept}");
        }
        assert!(principal.requests().is_empty());
    }
}
