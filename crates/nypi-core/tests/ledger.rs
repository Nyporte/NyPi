//! The task ledger with the faux provider: runs become tasks, tool intents are recorded, and a
//! task a dead process left is resumed, with the call it cut off answered as interrupted.

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_ai::{AssistantMessage, ContentBlock, Message, StopReason, text_of};
use nypi_core::config::Paths;
use nypi_core::ledger::{Ledger, LedgerEvent, RESTART_LIMIT, TaskState, new_task_id, now};
use nypi_core::runtime::{Job, RunRequest, Runtime, RuntimeOptions, SessionMode};
use nypi_core::session::SessionStore;
use nypi_core::task_pool::ReviewPolicy;
use serde_json::json;
use tokio::sync::mpsc;

/// A pid no process can have, standing for one that crashed.
const DEAD_PID: u32 = i32::MAX as u32 - 7;

fn runtime(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider, session: SessionMode) -> Runtime {
    Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session,
        ..Default::default()
    })
    .unwrap()
}

#[tokio::test]
async fn a_run_is_a_task_with_its_tool_calls_recorded() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![
        FauxResponse::tool_call("t1", "bash", json!({ "command": "echo hi" })),
        FauxResponse::text("It printed hi.\n\nDone: ran the command."),
    ]);
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Ephemeral);
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = runtime.prompt("run echo", &tx).await.unwrap();
    let id = outcome.task.expect("the run has a task");
    let task = runtime.ledger().get(&id).unwrap();
    assert_eq!((task.state, task.goal.as_str(), task.attempts), (TaskState::Done, "run echo", 1));
    assert!(task.open_tools.is_empty());
    assert_eq!(task.pulse, Some(outcome.pulse));
    let ledger = std::fs::read_to_string(Paths { home: home.path().to_path_buf() }.ledger()).unwrap();
    let kinds: Vec<String> = ledger
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["event"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(kinds, ["created", "titled", "state", "toolStarted", "toolFinished", "state"]);
    assert_eq!(task.title(), "Run echo");
    assert!(runtime.interrupted_tasks().is_empty());
}

/// A session where the agent was mid-way through a tool call, and the ledger lines its dead
/// process wrote: the task, its running state, and the call's intent.
fn crashed_session(
    home: &std::path::Path,
    work: &std::path::Path,
    prompt: &str,
    in_session: bool,
) -> (std::path::PathBuf, nypi_core::ledger::TaskId) {
    let paths = Paths { home: home.to_path_buf() };
    let mut session = SessionStore::create(&paths.sessions(), work);
    session.append_model_change("faux", "faux-1").unwrap();
    if in_session {
        session.append_message(Message::user_text(prompt)).unwrap();
        let mut assistant = AssistantMessage::empty("faux", "faux", "faux-1");
        assistant.stop_reason = StopReason::ToolUse;
        assistant.content = vec![
            ContentBlock::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: json!({ "command": "make deploy" }),
                arguments_error: None,
                thought_signature: None,
            },
            ContentBlock::ToolCall {
                id: "c2".into(),
                name: "ls".into(),
                arguments: json!({}),
                arguments_error: None,
                thought_signature: None,
            },
        ];
        session.append_message(Message::Assistant(assistant)).unwrap();
    }
    let ledger = Ledger::new(paths.ledger());
    let task = new_task_id();
    ledger
        .append(&LedgerEvent::Created {
            task: task.clone(),
            at: now(),
            goal: prompt.into(),
            prompt: prompt.into(),
            owner: "lucia".into(),
            origin: "cli".into(),
            parent: None,
            session_id: session.header.id.clone(),
            session_path: Some(session.path.clone()),
            cwd: work.to_path_buf(),
            remote: None,
            pid: DEAD_PID,
            pulse: None,
        })
        .unwrap();
    ledger
        .append(&LedgerEvent::State { task: task.clone(), at: now(), state: TaskState::Running, note: String::new() })
        .unwrap();
    ledger
        .append(&LedgerEvent::ToolStarted {
            task: task.clone(),
            at: now(),
            call_id: "c1".into(),
            tool: "bash".into(),
            summary: "make deploy".into(),
        })
        .unwrap();
    (session.path.clone(), task)
}

#[tokio::test]
async fn an_interrupted_task_resumes_without_rerunning_the_cut_off_call() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (path, id) = crashed_session(home.path(), work.path(), "deploy the site", true);
    let faux = FauxProvider::new(vec![FauxResponse::text("The deploy was cut off; I checked it.\n\nDone: verified.")]);
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Open(path));
    let interrupted = runtime.interrupted_tasks();
    assert_eq!(interrupted.iter().map(|t| &t.id).collect::<Vec<_>>(), [&id]);

    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = runtime.resume_task(&id, &tx).await.unwrap();
    assert_eq!(outcome.task.as_ref(), Some(&id));
    let request = &faux.requests()[0];
    let results: Vec<(String, String)> = request
        .messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some((r.tool_call_id.clone(), text_of(&r.content))),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 2, "no tool ran again; both calls got a result");
    assert!(results[0].0 == "c1" && results[0].1.starts_with("Interrupted:"), "{results:?}");
    assert!(results[1].0 == "c2" && results[1].1.starts_with("Not run:"), "{results:?}");
    let task = runtime.ledger().get(&id).unwrap();
    assert_eq!((task.state, task.attempts), (TaskState::Done, 2));
    assert!(runtime.interrupted_tasks().is_empty());
}

#[tokio::test]
async fn a_prompt_the_session_never_saw_is_sent_again_and_crash_loops_end() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (path, id) = crashed_session(home.path(), work.path(), "summarize the logs", false);
    let faux = FauxProvider::new(vec![FauxResponse::text("Summary.\n\nDone: summarized.")]);
    let mut first = runtime(home.path(), work.path(), &faux, SessionMode::Open(path.clone()));
    let (tx, _rx) = mpsc::unbounded_channel();
    first.resume_task(&id, &tx).await.unwrap();
    let last = faux.requests()[0].messages.last().cloned().unwrap();
    assert!(matches!(last, Message::User(u) if text_of(&u.content) == "summarize the logs"));

    let (path, id) = crashed_session(home.path(), work.path(), "crash me", true);
    let ledger = Ledger::new(Paths { home: home.path().to_path_buf() }.ledger());
    for _ in 1..RESTART_LIMIT {
        ledger.append(&LedgerEvent::Resumed { task: id.clone(), at: now(), pid: DEAD_PID, pulse: None }).unwrap();
    }
    let faux = FauxProvider::new(vec![]);
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Open(path));
    let error = runtime.resume_task(&id, &tx).await.unwrap_err();
    assert!(format!("{error}").contains("restart limit"), "{error}");
    assert_eq!(ledger.get(&id).unwrap().state, TaskState::Failed);
    assert!(faux.requests().is_empty(), "a task past the limit makes no request");
}

fn audit_of(home: &std::path::Path) -> Vec<serde_json::Value> {
    let files = std::fs::read_dir(Paths { home: home.to_path_buf() }.audit()).unwrap();
    let mut lines = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        lines.extend(text.lines().map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()));
    }
    lines
}

/// Every round and every resume of a task leaves its pulse with the task, and each record of a
/// run names the round it was of (decision D135); between runs nothing is named.
#[tokio::test]
async fn each_round_and_resume_is_named_in_the_record_and_the_audit_log() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let reply = |text: &str| FauxResponse::text(text);
    let faux = FauxProvider::new(vec![reply("Done: counted."), reply("Done: again.")]);
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::New);
    let (tx, _rx) = mpsc::unbounded_channel();
    let id = new_task_id();
    for round in 0..2 {
        let request = RunRequest {
            task: Some(id.clone()),
            round,
            trace_id: Some("c-1".into()),
            review_policy: ReviewPolicy::Direct,
            ..Default::default()
        };
        runtime.run_job(&Job::Prompt(format!("count, round {round}")), request, &tx).await.unwrap();
    }
    runtime.inspector().record("harness", json!({ "between": "runs" }));
    // The process dies in its second round, and another takes the task up.
    let ledger = runtime.ledger();
    let lost = [
        LedgerEvent::Resumed { task: id.clone(), at: now(), pid: DEAD_PID, pulse: None },
        LedgerEvent::State { task: id.clone(), at: now(), state: TaskState::Running, note: String::new() },
    ];
    ledger.append_all(&lost).unwrap();
    runtime.resume_task(&id, &tx).await.unwrap();

    let task = runtime.ledger().get(&id).unwrap();
    assert_eq!((task.state, task.round, task.attempt()), (TaskState::Done, 1, 3));
    assert_eq!(task.review_policy, ReviewPolicy::Direct, "kept through a round and a resume");
    assert_eq!(task.pulses.len(), 3, "{:?}", task.pulses);
    assert_eq!(task.pulse.as_ref(), Some(&task.pulses[1]), "the round's, not the resume's");

    let records = audit_of(home.path());
    let caused = |n: usize| {
        let cause = json!(task.pulses[n]);
        records.iter().filter(|r| r["cause"] == cause).cloned().collect::<Vec<_>>()
    };
    for (n, round) in [(0, 0), (1, 1), (2, 1)] {
        let of_run = caused(n);
        assert!(of_run.iter().any(|r| r["source"] == "harness"));
        // The resumed run found its reply complete: it took no turn, and published nothing.
        assert!(n == 2 || of_run.iter().any(|r| r["source"] == "pulse"));
        for record in of_run {
            assert_eq!(
                (&record["taskId"], &record["round"], &record["traceId"]),
                (&json!(id), &json!(round), &json!("c-1")),
                "{record}"
            );
        }
    }
    let resumed = records.iter().find(|r| r["payload"].get("taskResumed").is_some()).unwrap();
    assert_eq!((&resumed["taskId"], &resumed["payload"]["attempt"]), (&json!(id), &json!(3)));
    let between = records.iter().find(|r| r["payload"].get("between").is_some()).unwrap();
    assert!(between.get("taskId").is_none() && between.get("cause").is_none());
}

/// A resume whose ledger line cannot be written begins nothing.
#[tokio::test]
async fn a_resume_that_cannot_be_recorded_leaves_no_run_half_open() {
    use std::os::unix::fs::PermissionsExt;
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (path, id) = crashed_session(home.path(), work.path(), "deploy the site", true);
    let faux = FauxProvider::new(vec![]);
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Open(path));
    let ledger = Paths { home: home.path().to_path_buf() }.ledger();
    let mode = |mode| std::fs::set_permissions(&ledger, PermissionsExt::from_mode(mode)).unwrap();
    mode(0o400);
    let (tx, _rx) = mpsc::unbounded_channel();
    let failed = runtime.resume_task(&id, &tx).await;
    mode(0o600);
    assert!(failed.is_err() && faux.requests().is_empty());
    assert_eq!((runtime.inspector().cause(), runtime.inspector().task_context()), (None, String::new()));
    let task = runtime.ledger().get(&id).unwrap();
    assert_eq!((task.attempts, task.pulses.len()), (1, 0));
    assert!(task.is_interrupted(), "and stays to be resumed");
    assert!(audit_of(home.path()).iter().all(|record| record.get("taskId").is_none()));
}

/// A campaign task a dead process left (decisions D78, D85): resumed, it is on its workspace and
/// its goal again, so its plan and its notes are pinned in the prompt as before the crash.
#[tokio::test]
async fn a_resumed_campaign_task_still_sees_its_plan_and_workspace() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.vault().join("10-projects/shop")).unwrap();
    std::fs::write(
        paths.vault().join("10-projects/shop/plan.md"),
        "# Shop\n\n## Workstreams & Milestones\n- [~] the checkout page\n",
    )
    .unwrap();
    std::fs::create_dir_all(paths.vault().join("10-workspaces/261119-checkout")).unwrap();
    std::fs::write(
        paths.vault().join("10-workspaces/261119-checkout/brief.md"),
        "# Checkout\n\n## Done when\nit pays\n",
    )
    .unwrap();
    std::fs::write(paths.goals(), "## Short term\n- [ ] Launch the shop · vault: 10-projects/shop <!-- g-5a0b01 -->\n")
        .unwrap();
    let (path, id) = crashed_session(home.path(), work.path(), "build the checkout", true);
    let ledger = Ledger::new(paths.ledger());
    ledger
        .append(&LedgerEvent::Workspace {
            task: id.clone(),
            at: now(),
            workspace: "10-workspaces/261119-checkout".into(),
        })
        .unwrap();
    ledger
        .append(&LedgerEvent::Campaign {
            task: id.clone(),
            at: now(),
            goal: Some("g-5a0b01".into()),
            activation: Some("a-1".into()),
            trace_id: Some("c-1".into()),
            review_policy: Default::default(),
        })
        .unwrap();
    let faux = FauxProvider::new(vec![FauxResponse::text("Checked the page.\n\nDone: verified.")]);
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Open(path));
    let (tx, _rx) = mpsc::unbounded_channel();
    runtime.resume_task(&id, &tx).await.unwrap();

    let prompt = &faux.requests()[0].system_prompt;
    let (plan_at, workspace_at) = (prompt.rfind("<project_plan>"), prompt.rfind("<task_workspace>"));
    assert!(plan_at.is_some() && workspace_at.is_some(), "{prompt}");
    assert!(plan_at < workspace_at && prompt.contains("- [~] the checkout page") && prompt.contains("it pays"));
    let record = runtime.ledger().get(&id).unwrap();
    assert_eq!((record.goal_id.as_deref(), record.spawned_by_activation.as_deref()), (Some("g-5a0b01"), Some("a-1")));
    assert_eq!(record.trace_id.as_deref(), Some("c-1"), "a resumed task keeps the trace it is of");
    // What the resumed run was given is its own: nothing of it is left for the next run (D129).
    assert_eq!((runtime.workspace(), runtime.focus()), (None, None));
}

/// What the approval reviewer is told the task is (decision D131): the run's own prompt while it
/// runs, a resumed run's too, and nothing once a run is over, so a later approval asked outside
/// any run is never judged against an old task.
#[tokio::test]
async fn the_reviewers_task_context_is_the_runs_own_and_cleared_after() {
    use std::sync::{Arc, Mutex, OnceLock};
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (path, id) = crashed_session(home.path(), work.path(), "deploy the site", true);
    let inspector: Arc<OnceLock<Arc<nypi_core::inspector::Inspector>>> = Arc::default();
    let during: Arc<Mutex<Vec<String>>> = Arc::default();
    let faux = FauxProvider::answering({
        let (inspector, during) = (inspector.clone(), during.clone());
        move |_| {
            during.lock().unwrap().push(inspector.get().unwrap().task_context());
            Some(FauxResponse::text("Checked.\n\nDone: verified."))
        }
    });
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Open(path));
    inspector.set(runtime.inspector()).ok().unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    runtime.resume_task(&id, &tx).await.unwrap();
    assert_eq!(runtime.inspector().task_context(), "", "kept after the resumed run");
    runtime.prompt("count the files", &tx).await.unwrap();
    assert_eq!(runtime.inspector().task_context(), "", "kept after the run");
    assert_eq!(*during.lock().unwrap(), ["deploy the site", "count the files"]);
}

/// A failure in the acceptance write must precede even the first provider request. The same
/// runtime can take a real run after the disk is repaired.
#[tokio::test]
async fn a_failed_ledger_acceptance_runs_no_model_or_tool() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![
        FauxResponse::tool_call("one", "write", json!({"path": "receipt", "content": "executed"})),
        FauxResponse::text("Done: written."),
    ]);
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Ephemeral);
    let log = runtime.paths.ledger();
    std::fs::create_dir_all(&log).unwrap();
    let (tx, _) = mpsc::unbounded_channel();
    let failure = runtime.prompt("write the receipt", &tx).await.expect_err("ledger refused");
    assert!(failure.downcast_ref::<std::io::Error>().is_some());
    assert!(faux.requests().is_empty());
    assert!(!work.path().join("receipt").exists());
    std::fs::remove_dir(log).unwrap();
    assert!(runtime.prompt("write the receipt", &tx).await.unwrap().task.is_some());
    assert_eq!(std::fs::read_to_string(work.path().join("receipt")).unwrap(), "executed");
}
