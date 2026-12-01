//! What the runtimes of the hub's process report to the board it hosts (decision D127): each
//! runtime joins the home's desk, its approvals and flights reach the board in the process, and
//! what the user does on the board reaches the runtime it is for.

use std::time::Duration;

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_core::board_link::{Desk, FlightReport, Report, RunStep};
use nypi_core::config::Paths;
use nypi_core::flight::{FlightChange, FlightOrigin, Plane};
use nypi_core::inspector::ApprovalEvent;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use serde_json::json;
use tokio::sync::mpsc;

fn runtime(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider) -> Runtime {
    Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap()
}

async fn next(reports: &mut mpsc::Receiver<Report>) -> Report {
    tokio::time::timeout(Duration::from_secs(10), reports.recv()).await.expect("a report in time").expect("open")
}

/// Every runtime of the process joins the home's desk as a run of its own; an approval of one
/// is answered from the board through that run's control, and the run goes on.
#[tokio::test]
async fn every_runtime_joins_and_the_board_answers_its_approvals() {
    let (home, first_folder, second_folder) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (_desk, mut reports) = Desk::open(home.path()).unwrap();
    let faux =
        FauxProvider::new(vec![FauxResponse::tool_call("t1", "bash", json!({ "command": "git push origin main" }))]);
    let mut first = runtime(home.path(), first_folder.path(), &faux);
    let Report::Joined { run: one, card, control } = next(&mut reports).await else { panic!("a join first") };
    assert_eq!(card.cwd, first_folder.path().display().to_string());
    let second = runtime(home.path(), second_folder.path(), &faux);
    let Report::Joined { run: two, card, .. } = next(&mut reports).await else { panic!("the second's join") };
    assert_eq!(card.cwd, second_folder.path().display().to_string());
    assert_ne!(one, two);

    let _approvals = first.enable_approvals();
    let (sink, _events) = mpsc::unbounded_channel();
    faux.push(FauxResponse::text("Blocked: the push was not approved."));
    let running = tokio::spawn(async move { first.prompt("push it", &sink).await.unwrap() });
    let asked = loop {
        if let Report::Approval { run, event: ApprovalEvent::Waiting { id, summary, .. } } = next(&mut reports).await {
            assert_eq!((run, summary.as_str()), (one, "git push origin main"));
            break id;
        }
    };
    assert!(control.upgrade().unwrap().answer(&asked, false, None));
    let outcome = tokio::time::timeout(Duration::from_secs(20), running).await.unwrap().unwrap();
    assert_eq!(outcome.status.kind, nypi_core::status::StatusKind::Blocked);

    drop(second);
    let mut gone = Vec::new();
    while gone.len() < 2 {
        if let Report::Left { run } = next(&mut reports).await {
            gone.push(run);
        }
    }
    assert_eq!(gone, [one, two]);
}

/// Chat's turn is a flight the board is told whole as it begins, with what it is about (D127):
/// the user's words, and the turn's id minted before it began, which its record carries too.
#[tokio::test]
async fn a_chat_turn_is_a_flight_with_its_turn_id() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (_desk, mut reports) = Desk::open(home.path()).unwrap();
    let worker = FauxProvider::new(vec![]);
    let runtime = runtime(home.path(), work.path(), &worker);
    let chat_model = FauxProvider::new(vec![FauxResponse::text("Good morning to you.")]);
    let principal_model = FauxProvider::new(vec![]);
    let options = nypi_core::chat::ChatOptions {
        model: Some("faux/faux-1".into()),
        stream_fn: Some(chat_model.stream_fn()),
        principal_stream_fn: Some(principal_model.stream_fn()),
        reads: None,
    };
    let (chat, _events) = nypi_core::chat::start(runtime, options).unwrap();
    chat.say("good morning");
    let (mut began, mut written, mut ended) = (None, String::new(), None);
    while ended.is_none() {
        match next(&mut reports).await {
            Report::Flight(FlightReport::Began(flight)) if flight.meta.key.plane == Plane::Chat => {
                written = flight.text.clone();
                began = Some(flight);
            }
            Report::Flight(FlightReport::Changed { key, change: FlightChange::Delta { thinking: false, text } })
                if key.plane == Plane::Chat =>
            {
                written.push_str(&text)
            }
            Report::Flight(FlightReport::Ended { key, cancelled }) if key.plane == Plane::Chat => {
                ended = Some(cancelled)
            }
            _ => {}
        }
    }
    let flight = began.expect("the flight began");
    assert_eq!((flight.meta.origin.as_str(), flight.meta.model.as_str()), ("the user", "faux-1"));
    assert_eq!(flight.meta.origin_kind, FlightOrigin::UserSay);
    let turn = flight.meta.turn_id.clone().expect("a turn id before the turn");
    assert_eq!(flight.meta.trace_id.as_deref(), Some(turn.as_str()), "the user's turn begins its own trace");
    assert_eq!(written, "Good morning to you.");
    assert_eq!(ended, Some(false));
    let paths = Paths { home: home.path().to_path_buf() };
    for _ in 0..100 {
        if std::fs::read_to_string(paths.chat_turns()).is_ok_and(|turns| turns.contains(&turn)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the turn's record carries the flight's turn id");
}

/// A run's flight is reported from its start, structured like chat's (decision D127), its card's
/// step follows it, and the tool call under way can be cut short from the board.
#[tokio::test]
async fn a_runs_flight_and_step_reach_the_board_and_its_tool_can_be_interrupted() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (_desk, mut reports) = Desk::open(home.path()).unwrap();
    let held = std::sync::Arc::new(tokio::sync::Notify::new());
    let faux = FauxProvider::new(vec![FauxResponse {
        steps: vec![
            FauxStep::Thinking("Look first.".into()),
            FauxStep::Text("Half of ".into()),
            FauxStep::Hold(held.clone()),
            FauxStep::Text("the reply.".into()),
        ],
        stop_reason: nypi_ai::StopReason::Stop,
        error: None,
    }]);
    let mut runtime = runtime(home.path(), work.path(), &faux);
    let Report::Joined { run, control, .. } = next(&mut reports).await else { panic!("a join first") };
    let (sink, _events) = mpsc::unbounded_channel();
    let running = tokio::spawn(async move { runtime.prompt("write it", &sink).await.unwrap() });
    let (mut flight, mut steps) = (None, Vec::new());
    let mut text = String::new();
    while text != "Half of " {
        match next(&mut reports).await {
            Report::Flight(FlightReport::Began(began)) => flight = Some(began),
            Report::Flight(FlightReport::Changed {
                change: FlightChange::Delta { thinking: false, text: piece },
                ..
            }) => text.push_str(&piece),
            Report::Run { run: from, state } if from == run => steps.push(state.step),
            _ => {}
        }
    }
    let flight = flight.expect("the run's flight began with it");
    assert_eq!((flight.meta.key.plane, flight.meta.key.id.clone()), (Plane::Worker, format!("r{run}")));
    assert!(steps.contains(&RunStep::Thinking) && steps.contains(&RunStep::Writing), "{steps:?}");
    // Nothing runs a tool here: cutting short the call under way is harmless and the run goes on.
    control.upgrade().unwrap().interrupt_tool();
    held.notify_one();
    tokio::time::timeout(Duration::from_secs(20), running).await.unwrap().unwrap();
    loop {
        if let Report::Flight(FlightReport::Ended { key, cancelled: false }) = next(&mut reports).await {
            assert_eq!(key.id, format!("r{run}"));
            break;
        }
    }
}
