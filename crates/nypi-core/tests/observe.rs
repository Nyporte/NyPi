//! What chat's lookups read of NyPi itself (decision D114): `inspect_task` and `inspect_system`
//! through a real lookup with scripted models, every view of each, and a secret set in the store
//! never reaching chat from an activation's log, a report, or an alert.

use std::time::Duration;

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_ai::{Context, Message, StopReason, text_of};
use nypi_core::chat::{self, ChatOptions, ModuleEvent};
use nypi_core::config::Paths;
use nypi_core::inspector::{Alert, AlertLevel};
use nypi_core::ledger::{Ledger, LedgerEvent, TaskId, TaskState};
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use serde_json::json;

const SECRET: &str = "sk-ops-4411-value";

fn result_of(ctx: &Context, id: &str) -> String {
    ctx.messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(result) if result.tool_call_id == id => {
                assert!(!result.is_error, "{id}: {}", text_of(&result.content));
                Some(text_of(&result.content))
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no result for {id}"))
}

/// A home with a task in the ledger, its workspace's notes, an activation's story, and a
/// decision, each holding the secret somewhere.
fn seeded(home: &std::path::Path, work: &std::path::Path) -> Paths {
    let paths = Paths { home: home.to_path_buf() };
    std::fs::write(home.join("settings.json"), r#"{ "sandbox": "off", "memory": { "embeddings": [] } }"#).unwrap();
    let store = nypi_vault::secrets::SecretStore::open(home).unwrap();
    store.set(&nypi_vault::secrets::Handle::parse("cred://ops/key").unwrap(), SECRET).unwrap();
    let ledger = Ledger::new(paths.ledger());
    let task = TaskId("t-0b5e11aa".into());
    let at = chrono::Utc::now().to_rfc3339();
    ledger
        .append(&LedgerEvent::Created {
            task: task.clone(),
            at: at.clone(),
            goal: "Check the backup of the shop".into(),
            prompt: "Check the backup of the shop".into(),
            owner: "worker".into(),
            origin: "principal".into(),
            parent: None,
            session_id: "s-1".into(),
            session_path: None,
            cwd: work.to_path_buf(),
            remote: None,
            pid: 1,
            pulse: None,
        })
        .unwrap();
    ledger
        .append(&LedgerEvent::Workspace {
            task: task.clone(),
            at: at.clone(),
            workspace: "10-workspaces/backup".into(),
        })
        .unwrap();
    ledger
        .append(&LedgerEvent::State {
            task: task.clone(),
            at: at.clone(),
            state: TaskState::Done,
            note: "Done: the backup ran at 03:00.".into(),
        })
        .unwrap();
    // A task whose process is gone: nothing wrote that it ended.
    let cut_off = TaskId("t-0dead0aa".into());
    ledger
        .append(&LedgerEvent::Created {
            task: cut_off.clone(),
            at: at.clone(),
            goal: "Move the photos".into(),
            prompt: "Move the photos".into(),
            owner: "worker".into(),
            origin: "principal".into(),
            parent: None,
            session_id: "s-2".into(),
            session_path: None,
            cwd: work.to_path_buf(),
            remote: None,
            pid: i32::MAX as u32 - 9,
            pulse: None,
        })
        .unwrap();
    ledger
        .append(&LedgerEvent::State { task: cut_off, at: at.clone(), state: TaskState::Running, note: String::new() })
        .unwrap();
    let workspace = paths.vault().join("10-workspaces/backup");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("report.md"), format!("The backup ran; it used the key {SECRET}.\n")).unwrap();
    std::fs::write(workspace.join("findings.md"), "- The backup job runs nightly.\n").unwrap();
    let story = [
        json!({ "event": "created", "at": at, "priority": "P1",
                "topic": "Review the backup",
                "trigger": { "kind": "idle", "why": "quiet", "digest": "" } }),
        json!({ "event": "toolResult", "at": at, "tool": "inspect_task_evidence", "callId": "x1",
                "arguments": {}, "output": format!("the log shows {SECRET}"), "durationMs": 5, "isError": false }),
        json!({ "event": "finished", "at": at, "summary": "Reviewed the backup.", "tokens": 10, "cost": 0.0 }),
    ];
    std::fs::create_dir_all(paths.activation_log("a-seed").parent().unwrap()).unwrap();
    let lines: Vec<String> = story.iter().map(|event| event.to_string()).collect();
    std::fs::write(paths.activation_log("a-seed"), lines.join("\n") + "\n").unwrap();
    std::fs::create_dir_all(paths.activations_index().parent().unwrap()).unwrap();
    std::fs::write(
        paths.activations_index(),
        format!(
            "{}\n",
            json!({ "id": "a-seed", "at": at, "state": "finished", "kind": "idle", "topic": "Review the backup",
                    "summary": "Reviewed the backup." })
        ),
    )
    .unwrap();
    paths
}

/// Every view of both tools, read in one step of a lookup, scrubbed.
#[tokio::test]
async fn chats_lookup_reads_nypi_itself_and_never_a_secret() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = seeded(home.path(), work.path());
    let runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(paths.clone()),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(FauxProvider::new(vec![]).stream_fn()),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap();
    runtime.inspector().alert(Alert::new(AlertLevel::Warning, format!("A call echoed {SECRET} back")));
    let calls = vec![
        ("o1", "inspect_task", json!({})),
        ("o2", "inspect_task", json!({ "task_id": "t-0b5e11aa" })),
        ("o3", "inspect_task", json!({ "task_id": "t-0b5e11aa", "section": "report" })),
        ("o4", "inspect_task", json!({ "task_id": "t-0b5e11aa", "section": "findings" })),
        ("o5", "inspect_task", json!({ "task_id": "t-0b5e11aa", "section": "evidence" })),
        ("o6", "inspect_task", json!({ "task_id": "t-0b5e11aa", "section": "steps" })),
        ("o7", "inspect_system", json!({ "view": "activation" })),
        ("o8", "inspect_system", json!({ "view": "activation", "id": "a-seed" })),
        ("o9", "inspect_system", json!({ "view": "health" })),
        ("o10", "inspect_system", json!({ "view": "economics", "hours": 48 })),
        ("o11", "inspect_system", json!({ "view": "traces" })),
        ("o12", "inspect_system", json!({ "view": "config" })),
        ("o13", "inspect_task", json!({ "task_id": "t-0dead0aa" })),
        ("o14", "inspect_task", json!({ "task_id": "t-0dead0aa", "section": "report" })),
    ];
    let steps: Vec<FauxStep> = calls
        .iter()
        .map(|(id, name, arguments)| FauxStep::ToolCall {
            id: (*id).into(),
            name: (*name).into(),
            arguments: arguments.clone(),
        })
        .collect();
    let chat_model = FauxProvider::answering(move |ctx| {
        Some(if ctx.tools.is_empty() {
            FauxResponse::text("Let me look at the backup task.\n[[LOOKUP]]")
        } else if matches!(ctx.messages.last(), Some(Message::ToolResult(_))) {
            FauxResponse::text("The backup ran at 03:00.")
        } else {
            FauxResponse { steps: steps.clone(), stop_reason: StopReason::ToolUse, error: None }
        })
    });
    let options = ChatOptions {
        stream_fn: Some(chat_model.stream_fn()),
        principal_stream_fn: Some(FauxProvider::new(vec![]).stream_fn()),
        reads: None,
    };
    let (chat, mut events) = chat::start(runtime, options);
    chat.say("did the backup task work?");
    let mut replies = 0;
    while replies < 2 {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap();
        replies += usize::from(matches!(event, ModuleEvent::Replied { .. }));
    }
    let requests = chat_model.requests();
    let read = requests.last().unwrap();
    let all: String = calls.iter().map(|(id, ..)| result_of(read, id)).collect::<Vec<_>>().join("\n");
    assert!(!all.contains(SECRET), "a secret reached chat");

    assert!(result_of(read, "o1").contains("## Recent tasks") && result_of(read, "o1").contains("t-0b5e11aa"));
    // A task is said to be as it stands, not as its last line left it (decision D135).
    assert!(result_of(read, "o1").contains("- t-0dead0aa interrupted "), "{}", result_of(read, "o1"));
    assert!(result_of(read, "o13").contains("State: interrupted"), "{}", result_of(read, "o13"));
    assert!(result_of(read, "o14").contains("has no report yet (interrupted)"), "{}", result_of(read, "o14"));
    let summary = result_of(read, "o2");
    assert!(summary.contains("State: done") || summary.contains("State: Done"), "{summary}");
    // The pool holds none of the ledger's older tasks: no section for what one does now, and
    // not the pool's sentence for a task it does not know (decision D150).
    assert!(!summary.contains("## Now") && !summary.contains("No task"), "{summary}");
    assert!(summary.contains("10-workspaces/backup") && summary.contains("the backup ran at 03:00"), "{summary}");
    let report = result_of(read, "o3");
    assert!(report.contains("## report.md") && report.contains("[REDACTED:cred://ops/key]"), "{report}");
    assert!(result_of(read, "o4").contains("runs nightly"));
    assert!(result_of(read, "o5").contains("Harness Evidence Manifest"));
    assert!(result_of(read, "o6").contains("cannot be read"));
    let activations = result_of(read, "o7");
    assert!(activations.contains("## Recent activations") && activations.contains("a-seed"), "{activations}");
    let story = result_of(read, "o8");
    assert!(story.contains("## Activation a-seed") && story.contains("[REDACTED:cred://ops/key]"), "{story}");
    let health = result_of(read, "o9");
    assert!(health.contains("Approvals waiting: none") && health.contains("A call echoed"), "{health}");
    assert!(health.contains("[REDACTED:cred://ops/key]"), "{health}");
    assert!(
        health.contains("Tasks interrupted, stalled, blocked, or failed: \n- t-0dead0aa interrupted: Move the photos"),
        "{health}"
    );
    assert!(health.contains("The Principal runs on: agy, no failure"), "{health}");
    let economics = result_of(read, "o10");
    assert!(economics.contains("## Spending over the last 48 hour(s)"), "{economics}");
    assert!(economics.contains("Chat's time to first reply"), "{economics}");
    let traces = result_of(read, "o11");
    assert!(traces.contains("did the backup task work?"), "{traces}");
    let config = result_of(read, "o12");
    assert!(config.contains("Looking things up (chat.lookupModel)") && config.contains("## Devices"), "{config}");
    // Inspection reports both effective policies. The default does not include a native fallback.
    for route in ["Tasks go to: agy", "The Principal runs on: agy"] {
        assert!(config.lines().any(|line| line == route), "{config}");
    }
}

/// `inspect_system(view: "economics")` keeps Stage 1 first-reply TTFT separate from Stage 2
/// lookup latency, and `health` honors its `hours` window for alerts.
#[tokio::test]
async fn economics_separates_first_reply_ttft_from_lookup_latency() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(
        home.path().join("settings.json"),
        r#"{ "sandbox": "off", "principal":{"runnerOrder":["native"]}, "memory": { "embeddings": [] } }"#,
    )
    .unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    std::fs::create_dir_all(paths.chat_turns().parent().unwrap()).unwrap();
    let turns = [
        json!({ "turnId": "c-1", "at": now, "origin": "userSay", "userText": "hi", "replyText": "Checking.",
                "ttftMs": 320, "durationMs": 450 }),
        json!({ "turnId": "c-2", "at": now, "origin": "chatLookup", "parentTurnId": "c-1", "replyText": "All clear.",
                "ttftMs": 3800, "durationMs": 4100 }),
    ];
    let lines: Vec<String> = turns.iter().map(|t| t.to_string()).collect();
    std::fs::write(paths.chat_turns(), lines.join("\n") + "\n").unwrap();
    let runtime = Runtime::new(RuntimeOptions {
        cwd: work.path().to_path_buf(),
        paths: Some(paths.clone()),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(FauxProvider::new(vec![]).stream_fn()),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap();
    let chat_model = FauxProvider::answering(|ctx| {
        Some(if ctx.tools.is_empty() {
            FauxResponse::text("Checking stats.\n[[LOOKUP]]")
        } else if matches!(ctx.messages.last(), Some(Message::ToolResult(_))) {
            FauxResponse::text("Checked.")
        } else {
            FauxResponse::tool_call("e1", "inspect_system", json!({ "view": "economics", "hours": 24 }))
        })
    });
    let options = ChatOptions {
        stream_fn: Some(chat_model.stream_fn()),
        principal_stream_fn: Some(FauxProvider::new(vec![]).stream_fn()),
        reads: None,
    };
    let (chat, mut events) = chat::start(runtime, options);
    chat.say("how fast are replies?");
    let mut replies = 0;
    while replies < 2 {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap();
        replies += usize::from(matches!(event, ModuleEvent::Replied { .. }));
    }
    let economics = result_of(chat_model.requests().last().unwrap(), "e1");
    assert!(economics.contains("Chat's time to first reply: median 320 ms, slowest 320 ms"), "{economics}");
    assert!(economics.contains("Chat's lookups (to first word): median 3800 ms, slowest 3800 ms"), "{economics}");
}
