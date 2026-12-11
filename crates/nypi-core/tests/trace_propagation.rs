//! The causal trace a user's request begins is written by every plane it passes through
//! (decision D121), with scripted models: the user's turn, the lookup that follows it, the
//! Principal's activation it signals, the task that activation starts, the review of the task
//! (or, for a `direct` task, its delivery), and the turn that tells the user all carry the
//! turn's id, and the read model puts them in one trace by those ids alone.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_ai::{Context, Message, text_of};
use nypi_core::chat::{self, ChatOptions, ModuleEvent, TurnRecord};
use nypi_core::config::Paths;
use nypi_core::ledger::{Ledger, TaskRecord};
use nypi_core::principal::{ActivationEvent, DecisionJournal, activation_lines, read_activation};
use nypi_core::read_model::ReadCache;
use nypi_core::read_model::traces::{Graph, Node, Store, TraceOrigin};
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use serde_json::json;

fn runtime(home: &std::path::Path, work: &std::path::Path, worker: &FauxProvider) -> Runtime {
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(worker.stream_fn()),
        session: SessionMode::New,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    runtime
}

fn said(message: &Message) -> Option<String> {
    match message {
        Message::User(user) => Some(text_of(&user.content)),
        _ => None,
    }
}

fn first_said(ctx: &Context) -> String {
    let opening = ctx.messages.iter().find_map(said).unwrap_or_default();
    nypi_core::principal::activation_text(&opening).to_string()
}

fn last_said(ctx: &Context) -> String {
    ctx.messages.iter().rev().find_map(said).unwrap_or_default()
}

/// Chat that promises a lookup, has the lookup hand the request up, and phrases what the
/// Principal sends as its headline.
fn chat_model() -> FauxProvider {
    FauxProvider::answering(|ctx| {
        let said = last_said(ctx);
        Some(if said.contains("[The Principal asks you") {
            let mut after_opening = said.lines().skip_while(|line| !line.starts_with("[The Principal asks you"));
            FauxResponse::text(after_opening.nth(1).unwrap_or("Done."))
        } else if ctx.tools.is_empty() {
            FauxResponse::text("Let me look first.\n[[LOOKUP]]")
        } else {
            FauxResponse::text("Nothing counts them yet; handing it on.\n\n[[PRINCIPAL]]")
        })
    })
}

/// A Principal that starts a task with `review` for the user's request and, reviewing it, has
/// chat tell the user.
fn principal_model(review: &'static str) -> FauxProvider {
    FauxProvider::answering(move |ctx| {
        let opened = first_said(ctx);
        Some(if matches!(ctx.messages.last(), Some(Message::ToolResult(_))) {
            FauxResponse::text("Handled.")
        } else if opened.starts_with("[A task settled") {
            FauxResponse::tool_call(
                "p2",
                "stimulate_chat",
                json!({ "kind": "result", "headline": "The files are counted", "must_convey": ["Three files."] }),
            )
        } else {
            FauxResponse::tool_call(
                "p1",
                "start_task",
                json!({ "instruction": "Count the files in the folder.", "workspace": false, "review_policy": review }),
            )
        })
    })
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(20), "{what} never happened");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

struct Run {
    _dirs: (tempfile::TempDir, tempfile::TempDir),
    paths: Paths,
    turns: Vec<TurnRecord>,
    task: TaskRecord,
}

/// The user asks; the run is over once chat told them and the Principal wrote `decisions` lines.
async fn ask(review: &'static str, decisions: usize) -> Run {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let settings = json!({ "sandbox": "off", "chat": { "review": "always" }, "memory": { "embeddings": [] } });
    std::fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let worker = FauxProvider::answering(|_| Some(FauxResponse::text("Three files.")));
    let (chat_model, principal_model) = (chat_model(), principal_model(review));
    let options = ChatOptions {
        model: Some("faux/faux-1".into()),
        stream_fn: Some(chat_model.stream_fn()),
        principal_stream_fn: Some(principal_model.stream_fn()),
        reads: None,
    };
    let (chat, mut events) = chat::start(runtime(home.path(), work.path(), &worker), options).unwrap();
    chat.say("How many files are in the folder?");
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("in time").expect("open");
        if let ModuleEvent::Replied { stimulus: true, .. } = event {
            break;
        }
    }
    until("the Principal's lines", || DecisionJournal::new(&paths).load().len() >= decisions).await;
    until("the stimulus turn's record", || {
        chat::read_turns(&paths).iter().any(|turn| turn.origin == "principalStimulus")
    })
    .await;
    let turns = chat::read_turns(&paths);
    let task = Ledger::new(paths.ledger()).load().into_values().next().expect("the task");
    Run { _dirs: (home, work), paths, turns, task }
}

fn turn<'a>(run: &'a Run, origin: &str) -> &'a TurnRecord {
    run.turns.iter().find(|turn| turn.origin == origin).unwrap_or_else(|| panic!("no {origin} turn: {:?}", run.turns))
}

/// Every record the planes wrote for the request names the user's turn as its trace.
fn every_record_names(run: &Run, trace: &str) {
    for turn in &run.turns {
        assert_eq!(turn.trace_id.as_deref(), Some(trace), "{} {}", turn.origin, turn.turn_id);
    }
    let lines = activation_lines(&run.paths);
    assert!(!lines.is_empty());
    for line in &lines {
        assert_eq!(line.trace_id.as_deref(), Some(trace), "{line:?}");
        let created = read_activation(&run.paths, &line.id).into_iter().next();
        assert!(
            matches!(&created, Some(ActivationEvent::Created { trace_id: Some(id), .. }) if id == trace),
            "{created:?}"
        );
    }
    for decision in DecisionJournal::new(&run.paths).load() {
        assert_eq!(decision.trace_id.as_deref(), Some(trace), "{decision:?}");
    }
    assert_eq!(run.task.trace_id.as_deref(), Some(trace), "the ledger keeps the task's trace");
    // What the audit log keeps of the task names it, its round, and the trace (decision D135),
    // and what it keeps of the other planes does not.
    let records = audit_of(&run.paths);
    assert!(records.iter().any(|record| record["source"] == "agent"));
    for record in &records {
        match record["source"].as_str().unwrap() {
            "agent" => assert_eq!(
                (&record["taskId"], &record["round"], &record["traceId"]),
                (&json!(run.task.id), &json!(0), &json!(trace)),
                "{record}"
            ),
            "chat" | "principal" => assert!(record.get("taskId").is_none(), "{record}"),
            _ => {}
        }
    }
}

fn audit_of(paths: &Paths) -> Vec<serde_json::Value> {
    let mut lines = Vec::new();
    for file in std::fs::read_dir(paths.audit()).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        lines.extend(text.lines().map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()));
    }
    lines
}

/// Chat speaks on the conversation's thread while the conversation's own worker runs a task: what
/// the user says to chat, the message that joins its answer included, is not recorded as that
/// task's; what is handed to the worker is (decision D135).
#[tokio::test]
async fn what_the_user_says_to_chat_is_not_recorded_as_the_running_tasks() {
    use nypi_core::pulse::{Delivery, PulseSource};
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let held = FauxResponse { steps: vec![FauxStep::Hold(Arc::default())], ..FauxResponse::text("") };
    let worker = FauxProvider::new(vec![held]);
    let handle: Arc<OnceLock<chat::ChatHandle>> = Arc::default();
    let chat_model = FauxProvider::answering({
        let handle = handle.clone();
        move |ctx| {
            if last_said(ctx).starts_with("hello") {
                handle.get().unwrap().say("and good morning");
            }
            Some(FauxResponse::text("Good morning."))
        }
    });
    let options = ChatOptions {
        model: Some("faux/faux-1".into()),
        stream_fn: Some(chat_model.stream_fn()),
        principal_stream_fn: Some(FauxProvider::new(vec![]).stream_fn()),
        reads: None,
    };
    let (chat, mut events) = chat::start(runtime(home.path(), work.path(), &worker), options).unwrap();
    handle.set(chat.clone()).ok().unwrap();
    chat.pool().own().start("count the files", PulseSource::module("test"), None).unwrap();
    until("the worker's request", || !worker.requests().is_empty()).await;
    chat.say("hello");
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("in time").expect("open");
        if matches!(event, ModuleEvent::Replied { .. }) {
            break;
        }
    }
    chat.pool().instruct(None, "count the folders too", Delivery::Steer, PulseSource::user("test"), None).unwrap();

    let task = Ledger::new(paths.ledger()).load().into_values().next().unwrap();
    let records = audit_of(&paths);
    let said = |text: &str| {
        let is = |r: &&serde_json::Value| r["source"] == "pulse" && r["payload"]["payload"]["text"] == text;
        records.iter().find(is).unwrap_or_else(|| panic!("no pulse says {text:?}"))
    };
    for text in ["hello", "and good morning", "Good morning."] {
        assert!(said(text).get("taskId").is_none(), "{}", said(text));
        assert_eq!(said(text)["cause"], json!(task.pulse), "published while the task runs");
    }
    assert_eq!(said("and good morning")["payload"]["payload"]["delivery"], "steer");
    let steer = said("count the folders too");
    assert_eq!((&steer["taskId"], &steer["round"]), (&json!(task.id), &json!(0)), "{steer}");
    chat.pool().own().abort();
}

/// A reviewed task: userSay → chatLookup → the user's activation → the task → its review →
/// the stimulus turn, one trace by the ids each wrote; the read model reads it so, and reads it
/// again from what it kept.
#[tokio::test]
async fn a_users_request_carries_its_trace_through_a_review_and_back() {
    let run = ask("immediate", 2).await;
    let said = turn(&run, "userSay");
    let trace = said.turn_id.as_str();
    every_record_names(&run, trace);
    let lookup = turn(&run, "chatLookup");
    assert_eq!(lookup.parent_turn_id.as_deref(), Some(trace));
    assert_eq!(lookup.signals_fired.len(), 1, "the lookup handed it up");
    let user_activation = &lookup.signals_fired[0].activation_id;
    assert_eq!(run.task.spawned_by_activation.as_ref(), Some(user_activation));
    let told = turn(&run, "principalStimulus");
    let stimulus = told.stimulus.as_ref().unwrap();
    assert_eq!((stimulus.trace_id.as_deref(), stimulus.direct.as_deref()), (Some(trace), None));
    let review = &stimulus.activation;
    assert_ne!(review, user_activation, "the review is an activation of its own");

    let now = chrono::Utc::now().timestamp_millis();
    let reads = ReadCache::new();
    let store = Store::open(&reads, &run.paths, now, now - 3_600_000);
    for id in [trace, lookup.turn_id.as_str(), user_activation, &run.task.id.0, review, told.turn_id.as_str()] {
        assert_eq!(store.trace_of(id).as_deref(), Some(trace), "{id}");
    }
    let graph = Graph::new(&store, now - 3_600_000);
    let root = store.node_of(trace).unwrap();
    assert_eq!(graph.roots, std::slice::from_ref(&root), "one trace");
    let members = graph.members(&root);
    assert_eq!(members.len(), 6, "{members:?}");
    assert!(members.contains(&Node::Task(run.task.id.0.clone())) && members.contains(&Node::Act(review.clone())));
    assert_eq!(store.origin(&root), TraceOrigin::User);

    // `inspect_system` and `nypi trace` say the same, and a second look reads nothing again.
    let text =
        nypi_core::read_model::traces::describe(&reads, &run.paths, Some(&run.task.id.0), now - 3_600_000, 1).unwrap();
    assert!(text.starts_with(&format!("### Trace {trace} (user; chat → principal → worker)")), "{text}");
    assert!(text.contains("review: accepted"), "{text}");
    let first = nypi_core::evidence::task_steps(&reads, &run.paths, &run.task.id);
    let before = reads.stats();
    let again = nypi_core::read_model::traces::describe(&reads, &run.paths, Some(review), now - 3_600_000, 1).unwrap();
    assert_eq!(again, text, "the trace any member names is the same trace");
    let second = nypi_core::evidence::task_steps(&reads, &run.paths, &run.task.id);
    assert_eq!(first.map(|s| s.steps.clone()), second.map(|s| s.steps.clone()));
    let after = reads.stats();
    assert_eq!(after.audit_bytes_read, before.audit_bytes_read, "the audit log was not read again");
    assert_eq!(after.files_parsed, before.files_parsed, "nor the task's session, nor any activation");
    assert!(after.files_shared > before.files_shared);
}

/// A `direct` task's answer: delivered without a review, the stimulus says it is a delivery and
/// whose, the journal's line is under that delivery's id, and the read model hangs the turn under
/// its task by those ids, with no time window and no headline to match.
#[tokio::test]
async fn a_direct_delivery_is_linked_to_its_task_by_ids() {
    let run = ask("direct", 2).await;
    let trace = turn(&run, "userSay").turn_id.clone();
    every_record_names(&run, &trace);
    let told = turn(&run, "principalStimulus");
    let stimulus = told.stimulus.as_ref().unwrap();
    let delivery = stimulus.direct.clone().expect("marked as a delivery");
    assert_eq!(stimulus.task_ids, std::slice::from_ref(&run.task.id.0));
    let decisions = DecisionJournal::new(&run.paths).load();
    let line = decisions.iter().position(|d| d.activation_id == delivery).expect("the delivery's line");
    assert_eq!(decisions[line].disposition, "delivered_direct");

    let now = chrono::Utc::now().timestamp_millis();
    let reads = ReadCache::new();
    let store = Store::open(&reads, &run.paths, now, now - 3_600_000);
    let index = store.turn_index[&told.turn_id];
    let linked = &store.delivered[&index];
    assert_eq!((linked.task.as_str(), linked.line), (run.task.id.0.as_str(), Some(line)));
    assert_eq!(store.parent(&Node::Turn(index)), Some(Node::Task(run.task.id.0.clone())));
    assert_eq!(store.trace_of(&told.turn_id).as_deref(), Some(trace.as_str()));
}
