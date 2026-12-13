//! A run that ends `Continuing` is held to its word (principle B6, decision D59), with the faux
//! provider: it goes on when told its turn is over, it may wait only on a schedule it set, and a
//! promise repeated without either becomes Blocked, so the user hears instead of waiting.

#[path = "fixtures/native.rs"]
mod native;

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_ai::{Message, text_of};
use nypi_core::config::Paths;
use nypi_core::ledger::{LedgerEvent, TaskState, now};
use nypi_core::prompt_book::PromptBook;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use nypi_core::schedule::ScheduleStore;
use nypi_core::status::{StatusKind, continue_nudge};
use serde_json::json;
use tokio::sync::mpsc;

fn runtime(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider, session: SessionMode) -> Runtime {
    native::enable(home, &["tasks"]);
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

/// What a run that promised to go on is told, as `home`'s prompts say it.
fn nudge(home: &std::path::Path) -> String {
    continue_nudge(&PromptBook::new(&Paths { home: home.to_path_buf() }), true)
}

fn user_texts(faux: &FauxProvider, request: usize) -> Vec<String> {
    faux.requests()[request]
        .messages
        .iter()
        .filter_map(|m| match m {
            Message::User(u) => Some(text_of(&u.content)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_promise_with_no_way_back_is_told_to_go_on_and_then_does() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![
        FauxResponse::text("I looked at half of the logs.\n\nContinuing: I will read the rest next."),
        FauxResponse::text("Read the rest: two errors, both timeouts.\n\nDone: all logs read."),
    ]);
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Ephemeral);
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = runtime.prompt("read the logs", &tx).await.unwrap();

    assert_eq!((outcome.status.kind, outcome.status.synthesized), (StatusKind::Done, false));
    assert!(outcome.answer.contains("half of the logs") && outcome.answer.contains("two errors"), "{}", outcome.answer);
    assert!(outcome.wake.is_empty());
    assert_eq!(faux.requests().len(), 2);
    assert_eq!(user_texts(&faux, 1).last().unwrap(), &nudge(home.path()), "the agent has the schedule tool");
    let task = runtime.ledger().get(&outcome.task.unwrap()).unwrap();
    assert_eq!(task.state, TaskState::Done, "one task, ended by the work, not by the promise");
}

#[tokio::test]
async fn a_promise_stands_when_a_schedule_set_in_the_run_brings_the_agent_back() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let schedule = json!({
        "action": "add",
        "trigger": { "kind": "at", "at": "2099-01-01 09:00" },
        "then": "prompt",
        "text": "Check whether the build finished and report."
    });
    let faux = FauxProvider::new(vec![
        FauxResponse::tool_call("s1", "schedule", schedule),
        FauxResponse::text("The build is running.\n\nContinuing: I set a schedule and will report when it fires."),
    ]);
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Ephemeral);
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = runtime.prompt("start the build and tell me how it went", &tx).await.unwrap();

    assert_eq!(outcome.status.kind, StatusKind::Continuing);
    assert_eq!(faux.requests().len(), 2, "no nudge: the promise has a way back");
    let scheduled: Vec<String> = ScheduleStore::new(Paths { home: home.path().to_path_buf() }.schedules())
        .active()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(outcome.wake, scheduled);
    let task = runtime.ledger().get(&outcome.task.unwrap()).unwrap();
    assert_eq!((task.state, &task.wake), (TaskState::Waiting, &scheduled));
    assert!(task.note.starts_with("Continuing:"), "{}", task.note);
    assert!(runtime.interrupted_tasks().is_empty(), "a waiting task is not a cut-off one");
}

#[tokio::test]
async fn a_promise_repeated_without_acting_becomes_blocked() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let stuck = "Continuing: waiting for the deploy to finish.";
    let faux = FauxProvider::new((0..4).map(|_| FauxResponse::text(stuck)).collect());
    let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Ephemeral);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let outcome = runtime.prompt("deploy", &tx).await.unwrap();

    assert_eq!(faux.requests().len(), 4, "the first reply and three nudges (maxContinuations)");
    assert_eq!((outcome.status.kind, outcome.status.synthesized), (StatusKind::Blocked, true));
    assert!(outcome.status.text.contains("waiting for the deploy to finish"), "{}", outcome.status.text);
    let task = runtime.ledger().get(&outcome.task.unwrap()).unwrap();
    assert_eq!(task.state, TaskState::BlockedOnUser, "it waits for the user, who is told, not for nothing");
    let mut warned = false;
    while let Ok(event) = rx.try_recv() {
        let line = serde_json::to_string(&event).unwrap();
        warned |= line.contains("\"alert\"") && line.contains("neither went on nor scheduled");
    }
    assert!(warned, "the front end gets an alert");
}

#[tokio::test]
async fn the_word_is_taken_as_given_when_the_rule_is_off_and_a_resume_then_holds_it() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(home.path().join("settings.json"), r#"{ "maxContinuations": 0 }"#).unwrap();
    let faux = FauxProvider::new(vec![FauxResponse::text("Started.\n\nContinuing: the import is running.")]);
    let mut first = runtime(home.path(), work.path(), &faux, SessionMode::New);
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = first.prompt("import the data", &tx).await.unwrap();
    assert_eq!(outcome.status.kind, StatusKind::Continuing);
    assert_eq!(faux.requests().len(), 1);
    let (id, session) = (outcome.task.unwrap(), first.session_path());
    assert_eq!(first.ledger().get(&id).unwrap().state, TaskState::Running);

    // Its process dies; the watchdog's background resume opens the session again, rule on.
    let dead_pid = i32::MAX as u32 - 11;
    first.ledger().append(&LedgerEvent::Resumed { task: id.clone(), at: now(), pid: dead_pid, pulse: None }).unwrap();
    drop(first);
    std::fs::remove_file(home.path().join("settings.json")).unwrap();
    let faux = FauxProvider::new(vec![FauxResponse::text("The import finished: 1,204 rows.\n\nDone: imported.")]);
    let mut second = runtime(home.path(), work.path(), &faux, SessionMode::Open(session));
    let outcome = second.resume_task(&id, &tx).await.unwrap();

    assert_eq!(outcome.status.kind, StatusKind::Done);
    assert_eq!(user_texts(&faux, 0).last().unwrap(), &nudge(home.path()), "the resume asks it to go on");
    assert_eq!(second.ledger().get(&id).unwrap().state, TaskState::Done);
}

/// Pause delivery of one scripted reply. The first rendezvous proves that the worker is inside
/// its run; the second releases it after the other task has committed its changes.
fn pause_reply(runtime: &mut Runtime, which: usize) -> std::sync::Arc<tokio::sync::Barrier> {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let sync = gate.clone();
    let requests = AtomicUsize::new(0);
    let stream = runtime.agent.config.stream_fn.clone();
    runtime.agent.config.stream_fn = Arc::new(move |model, context, options| {
        let mut source = stream(model, context, options);
        if requests.fetch_add(1, Ordering::Relaxed) != which {
            return source;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let sync = sync.clone();
        tokio::spawn(async move {
            sync.wait().await;
            sync.wait().await;
            while let Some(event) = source.recv().await {
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
        rx
    });
    gate
}

/// An overdue one-shot keeps tests independent of the clock and the scheduler's interval.
fn follow_up(action: &str) -> FauxResponse {
    FauxResponse::tool_call(
        "add",
        "schedule",
        json!({
            "action": "add", "trigger": {"kind": "at", "at": "2000-01-01T00:00:00Z"},
            "then": action, "text": "Check the result."
        }),
    )
}

#[tokio::test]
async fn a_concurrent_worker_cannot_claim_its_siblings_schedule() {
    use nypi_core::watchdog::{Finding, check_waiting};
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    std::fs::write(paths.settings(), r#"{ "maxContinuations": 0 }"#).unwrap();
    let store = ScheduleStore::new(paths.schedules());
    let promise = FauxResponse::text("Continuing: waiting for the result.");
    let mut a = runtime(home.path(), home.path(), &FauxProvider::new(vec![promise.clone()]), SessionMode::Ephemeral);
    let mut b = runtime(
        home.path(),
        home.path(),
        &FauxProvider::new(vec![follow_up("prompt"), promise]),
        SessionMode::Ephemeral,
    );
    let gate = pause_reply(&mut a, 0);
    let (sink, _rx) = mpsc::unbounded_channel();
    let (a, b) = tokio::join!(a.prompt("Observe.", &sink), async {
        gate.wait().await;
        let outcome = b.prompt("Schedule a follow-up.", &sink).await;
        gate.wait().await;
        outcome
    });
    let (a, b) = (a.unwrap(), b.unwrap());
    let ledger = nypi_core::ledger::Ledger::new(paths.ledger());
    let (observer, creator) = (ledger.get(&a.task.unwrap()).unwrap(), ledger.get(&b.task.unwrap()).unwrap());
    assert_eq!(a.status.kind, StatusKind::Continuing);
    assert!(a.wake.is_empty() && observer.wake.is_empty());
    assert_eq!(observer.state, TaskState::Running);
    let firing = store.due(chrono::Utc::now(), &mut Default::default()).await.pop().unwrap();
    let id = &firing.schedule.id;
    assert_eq!(creator.wake, std::slice::from_ref(id));
    let number = store.record_fired(&firing).unwrap().unwrap();
    assert_eq!(check_waiting(&creator, &store.load_all()), None);
    store.accept(id, number).unwrap();
    assert_eq!(check_waiting(&creator, &store.load_all()), Some(Finding::Continued { schedule: id.clone() }));
    assert_eq!(check_waiting(&observer, &store.load_all()), None);
}

#[tokio::test]
async fn settling_after_its_schedule_fired_or_was_cancelled() {
    use nypi_core::runtime::{Job, RunRequest};
    use nypi_core::schedule::ScheduleEvent;
    use nypi_core::watchdog::{Finding, check_waiting};
    for (action, cancel, accept) in
        [("prompt", false, false), ("prompt", false, true), ("prompt", true, false), ("notify", false, true)]
    {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().into() };
        std::fs::write(paths.settings(), r#"{ "maxContinuations": 0 }"#).unwrap();
        let store = ScheduleStore::new(paths.schedules());
        let promise = FauxResponse::text("Continuing: checking the result.");
        let faux = FauxProvider::new(vec![follow_up(action), promise.clone(), promise]);
        let mut worker = runtime(home.path(), home.path(), &faux, SessionMode::Ephemeral);
        let gate = pause_reply(&mut worker, 1);
        let (sink, _rx) = mpsc::unbounded_channel();
        let (outcome, id) = tokio::join!(worker.prompt("Check back.", &sink), async {
            gate.wait().await;
            let firing = store.due(chrono::Utc::now(), &mut Default::default()).await.pop().unwrap();
            let id = firing.schedule.id.clone();
            if cancel {
                store.append(&ScheduleEvent::Cancelled { id: id.clone(), at: now(), by: "user".into() }).unwrap();
                assert_eq!(store.record_fired(&firing).unwrap(), None, "cancellation beat the due scan");
            } else {
                let number = store.record_fired(&firing).unwrap().unwrap();
                if accept {
                    store.accept(&id, number).unwrap();
                }
            }
            gate.wait().await;
            id
        });
        let outcome = outcome.unwrap();
        let task = outcome.task.unwrap();
        let record = worker.ledger().get(&task).unwrap();
        if action == "notify" || cancel {
            assert!(outcome.wake.is_empty());
            assert_eq!(record.state, TaskState::Running);
        } else {
            assert_eq!(outcome.wake, std::slice::from_ref(&id));
            assert_eq!(record.state, TaskState::Waiting);
            assert_eq!(
                check_waiting(&record, &store.load_all()),
                accept.then_some(Finding::Continued { schedule: id })
            );
        }
        // The same task, sent back for another round, owns none of the first round's adds.
        let request = RunRequest { task: Some(task), round: 1, ..Default::default() };
        let again = worker.run_job(&Job::Prompt("Check again.".into()), request, &sink).await.unwrap();
        assert!(again.wake.is_empty());
    }
}

/// A run on a workspace whose dossier turn (decision D87) promises to go on: with no way back
/// set during the run, the promise is unkept and the round settles Blocked with an alert, never
/// Running until the watchdog stalls it; a dossier turn that set a schedule waits on it.
#[tokio::test]
async fn a_promise_made_in_the_dossier_turn_is_held_to_its_word() {
    use nypi_core::runtime::{Job, RunRequest};
    for schedules in [false, true] {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("settings.json"), r#"{ "tasks": { "requireReport": "always" } }"#).unwrap();
        let schedule = json!({
            "action": "add",
            "trigger": { "kind": "at", "at": "2099-01-01 09:00" },
            "then": "prompt",
            "text": "Write the report once the build is done."
        });
        let mut replies = vec![FauxResponse::text("Built it.\n\nDone: the build passes.")];
        if schedules {
            replies.push(FauxResponse::tool_call("s1", "schedule", schedule));
        }
        replies.push(FauxResponse::text("Continuing: I will write the report later."));
        let faux = FauxProvider::new(replies);
        let mut runtime = runtime(home.path(), work.path(), &faux, SessionMode::Ephemeral);
        let request = RunRequest { workspace: Some("10-workspaces/260101-build".into()), ..Default::default() };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outcome = runtime.run_job(&Job::Prompt("build it".into()), request, &tx).await.unwrap();
        let reported = faux.requests().iter().any(|ctx| {
            ctx.messages.iter().any(|m| matches!(m, Message::User(u) if text_of(&u.content).contains("report.md")))
        });
        assert!(reported, "the dossier turn was asked for");
        let task = runtime.ledger().get(&outcome.task.unwrap()).unwrap();
        if schedules {
            assert_eq!(outcome.status.kind, StatusKind::Continuing);
            assert_eq!((task.state, task.wake.len()), (TaskState::Waiting, 1), "it waits on its schedule");
            continue;
        }
        assert_eq!((outcome.status.kind, outcome.status.synthesized), (StatusKind::Blocked, true));
        assert!(outcome.status.text.contains("write the report later"), "{}", outcome.status.text);
        assert_eq!(task.state, TaskState::BlockedOnUser, "never left Running with nothing to wake it");
        let mut warned = false;
        while let Ok(event) = rx.try_recv() {
            let line = serde_json::to_string(&event).unwrap();
            warned |= line.contains("\"alert\"") && line.contains("neither went on nor scheduled");
        }
        assert!(warned, "the front end gets an alert");
    }
}
