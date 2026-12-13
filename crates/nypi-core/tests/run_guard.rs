//! A run that does not come to its end (decision D134): dropped by its caller, cut off with its
//! process, or panicked. The runtime is as it was before it, nothing watches or beats for it any
//! more, its task stands right in the ledger, and whoever waits for it hears. Faux provider only.

use std::sync::Arc;
use std::time::Duration;

use nypi_ai::ThinkingLevel;
use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_core::config::Paths;
use nypi_core::ledger::{Ledger, TaskRecord, TaskState};
use nypi_core::place::Focus;
use nypi_core::pulse::PulseSource;
use nypi_core::runtime::{HandingOver, Job, RunRequest, RunThinking, Runtime, RuntimeOptions, SessionMode};
use nypi_core::task_pool::{TaskBrief, TaskPool};
use nypi_core::worker::{self, WorkerEvent};
use serde_json::json;
use tokio::sync::mpsc;

/// A model that can think, so a run's level of thinking shows.
fn options(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider) -> RuntimeOptions {
    let mut model = faux_model();
    model.reasoning = true;
    RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(model),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::New,
        ..Default::default()
    }
}

fn held() -> FauxResponse {
    FauxResponse {
        steps: vec![FauxStep::Text("Working".into()), FauxStep::Hold(Arc::default())],
        ..FauxResponse::text("")
    }
}

fn only_task(home: &std::path::Path) -> TaskRecord {
    let tasks = Ledger::new(Paths { home: home.to_path_buf() }.ledger()).load();
    assert_eq!(tasks.len(), 1);
    tasks.into_values().next().unwrap()
}

/// Run `request` until the model is asked, then let go of it.
async fn drop_half_way(runtime: &mut Runtime, faux: &FauxProvider, request: RunRequest) {
    let (tx, _rx) = mpsc::unbounded_channel();
    let asked = faux.requests().len();
    let job = Job::Prompt("count the files".into());
    let run = runtime.run_job(&job, request, &tx);
    tokio::select! {
        _ = run => panic!("the model never answers"),
        _ = async {
            while faux.requests().len() == asked {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        } => {}
    }
}

#[tokio::test]
async fn a_dropped_run_leaves_the_runtime_as_it_was_and_its_task_failed() {
    let (home, work, other) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    // A watch left behind would stop the next run 0.6 s later.
    std::fs::write(home.path().join("settings.json"), r#"{ "stuckMinutes": 0.01, "sandbox": "off" }"#).unwrap();
    let faux = FauxProvider::new(vec![held(), FauxResponse::text("Done: counted.")]);
    let mut runtime = Runtime::new(options(home.path(), work.path(), &faux)).unwrap();
    let thinking = runtime.thinking();
    let level = if thinking == ThinkingLevel::High { ThinkingLevel::Low } else { ThinkingLevel::High };
    let request = RunRequest {
        thinking: Some(RunThinking::Set(level)),
        focus: Some(Focus::here(other.path())),
        workspace: Some("10-workspaces/x".into()),
        ..Default::default()
    };
    drop_half_way(&mut runtime, &faux, request).await;

    assert_eq!((runtime.thinking(), runtime.focus(), runtime.workspace()), (thinking, None, None));
    assert_eq!((runtime.inspector().task_context(), runtime.inspector().cause()), (String::new(), None));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let task = only_task(home.path());
    assert_eq!(task.state, TaskState::Failed);
    assert!(task.note.contains("given up"), "{}", task.note);

    let mut alerts = runtime.take_alerts().unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let said = std::iter::from_fn(|| alerts.try_recv().ok()).map(|alert| alert.message).collect::<Vec<_>>().join("\n");
    assert!(!said.contains("no progress"), "{said}");
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = runtime.prompt("again", &tx).await.unwrap();
    assert_eq!(outcome.status.text, "counted.");
}

/// A hub that hands over cuts its runs off where they are: the hub that takes over must find them
/// running, not failed.
#[tokio::test]
async fn a_run_dropped_for_a_move_stays_to_be_resumed() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![held()]);
    let moving = HandingOver::default();
    let mut options = options(home.path(), work.path(), &faux);
    options.handing_over = Some(moving.clone());
    let mut runtime = Runtime::new(options).unwrap();
    moving.set(true);
    drop_half_way(&mut runtime, &faux, RunRequest::default()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(only_task(home.path()).state, TaskState::Running);
}

/// So must the next start of a hub that stopped with a run in it.
#[test]
fn a_run_cut_off_with_its_process_stays_to_be_resumed() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let faux = FauxProvider::new(vec![held()]);
    for flavor in [tokio::runtime::Builder::new_current_thread(), tokio::runtime::Builder::new_multi_thread()] {
        let _ = std::fs::remove_dir_all(home.path().join("tasks"));
        let mut flavor = flavor;
        let process = flavor.enable_all().build().unwrap();
        let asked = faux.requests().len();
        faux.push(held());
        process.block_on(async {
            let mut runtime = Runtime::new(options(home.path(), work.path(), &faux)).unwrap();
            tokio::spawn(async move {
                let (tx, _rx) = mpsc::unbounded_channel();
                runtime.prompt("count the files", &tx).await.unwrap();
            });
            while faux.requests().len() == asked {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        drop(process);
        let tasks = Ledger::new(Paths { home: home.path().to_path_buf() }.ledger()).load();
        assert!(!tasks.is_empty());
        assert!(tasks.values().all(|task| task.state == TaskState::Running), "{tasks:?}");
    }
}

async fn settled(events: &mut mpsc::UnboundedReceiver<WorkerEvent>) -> WorkerEvent {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), events.recv()).await.expect("settled").unwrap();
        if matches!(event, WorkerEvent::Settled { .. }) {
            return event;
        }
    }
}

#[tokio::test]
async fn a_run_that_panics_fails_its_task_frees_its_slot_and_leaves_the_worker_working() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(home.path().join("settings.json"), r#"{"tasks":{"runnerOrder":["native"]}}"#).unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let faux = FauxProvider::answering(move |_| {
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            panic!("a fault in the run");
        }
        Some(FauxResponse::text("Done: counted."))
    });
    let runtime = Runtime::new(options(home.path(), work.path(), &faux)).unwrap();
    let (own, mut events) = worker::spawn(runtime);
    let pool = TaskPool::new(own.clone(), 1, None);
    let brief = TaskBrief { instruction: "count the files".into(), ..Default::default() };
    let started = pool.start(brief, PulseSource::module("test"), None).await.unwrap();
    let WorkerEvent::Settled { task, outcome, .. } = settled(&mut events).await else { unreachable!() };
    assert_eq!(task, Some(started.task.clone()));
    assert!(outcome.as_ref().unwrap_err().contains("a fault in the run"), "{outcome:?}");
    let record = Ledger::new(Paths { home: home.path().to_path_buf() }.ledger()).get(&started.task).unwrap();
    assert_eq!(record.state, TaskState::Failed);
    assert!(pool.settled(&started.task, &outcome).is_some());
    assert_eq!(pool.running(), 0, "its slot is free");

    // The same worker takes the next round, and a job that panics ends alone.
    pool.continue_task(&started.task.0, "count again", 2, PulseSource::module("test"), None).await.unwrap();
    let WorkerEvent::Settled { outcome, .. } = settled(&mut events).await else { unreachable!() };
    assert_eq!(outcome.unwrap().status.text, "counted.");
    assert!(own.with::<()>(|_| Box::pin(async { panic!("a fault in a job") })).await.is_none());
    assert!(!own.abort(), "nothing runs");
    assert!(own.with(|runtime| Box::pin(async move { runtime.session_id() })).await.is_some());
}

/// A task no worker could be made for leaves no workspace in the vault.
#[tokio::test]
async fn a_task_that_cannot_start_leaves_no_workspace() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    // Enable the native specialist so the invalid model tests admission cleanup.
    nypi_core::config::Settings::save_global(&paths, &["tasks", "runnerOrder"], json!(["native"])).unwrap();
    let dir = nypi_core::specialist::create(&paths, "analyst").unwrap();
    std::fs::write(dir.join("profile.json"), r#"{ "description": "numbers", "model": "none/such-model" }"#).unwrap();
    let faux = FauxProvider::answering(|_| Some(FauxResponse::text("Done: counted.")));
    let runtime = Runtime::new(options(home.path(), work.path(), &faux)).unwrap();
    let vault = runtime.vault().cloned().expect("a vault");
    let (own, _events) = worker::spawn(runtime);
    let pool = TaskPool::new(own, 2, Some(vault.clone()));
    let workspaces = || std::fs::read_dir(paths.vault().join("10-workspaces")).map_or(0, |dir| dir.count());
    let brief = |specialist: Option<&str>| TaskBrief {
        instruction: "check the numbers".into(),
        workspace: Some(true),
        specialist: specialist.map(str::to_string),
        ..Default::default()
    };
    let before = workspaces();
    let error = pool.start(brief(Some("analyst")), PulseSource::module("test"), None).await.unwrap_err();
    assert!(error.contains("runtime") || error.contains("model"), "{error}");
    assert_eq!((workspaces(), pool.running()), (before, 0));
    let started = pool.start(brief(None), PulseSource::module("test"), None).await.unwrap();
    assert!(started.workspace.is_some() && workspaces() == before + 1);
}

/// What was learned from a pool task is told by the conversation's runtime, after the task's own
/// runtime is gone.
#[tokio::test]
async fn the_reflection_on_a_pool_task_is_harvested_by_the_conversation() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(
        home.path().join("settings.json"),
        r#"{"tasks":{"runnerOrder":["native"]},"reflection": {"mode": "always"}}"#,
    )
    .unwrap();
    let faux = FauxProvider::new(vec![
        FauxResponse::text("Done: counted."),
        FauxResponse::text(&json!({ "lessons": ["Count twice."], "skill_proposals": [] }).to_string()),
    ]);
    let runtime = Runtime::new(options(home.path(), work.path(), &faux)).unwrap();
    let (own, mut events) = worker::spawn(runtime);
    let pool = TaskPool::new(own.clone(), 1, None);
    let brief = TaskBrief { instruction: "count the files".into(), ..Default::default() };
    let started = pool.start(brief, PulseSource::module("test"), None).await.unwrap();
    let WorkerEvent::Settled { outcome, .. } = settled(&mut events).await else { unreachable!() };
    pool.settled(&started.task, &outcome);
    pool.release(&started.task.0, 0);
    let said = own.with(|runtime| Box::pin(runtime.wait_reflections(Duration::from_secs(10)))).await.unwrap();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("1 lesson(s)"), "{said:?}");
}
