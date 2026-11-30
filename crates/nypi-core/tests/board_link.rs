//! The board link is one connection per process (decision D80): every runtime in it reports on
//! a channel of its own, and what the owner does on the board reaches the runtime it is for.

use std::time::Duration;

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_core::board_link::{Framed, LinkDown, LinkUp};
use nypi_core::config::Paths;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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

#[tokio::test]
async fn every_runtime_of_a_process_reports_on_one_connection() {
    let (home, first_folder, second_folder) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.board_socket().parent().unwrap()).unwrap();
    let board = tokio::net::UnixListener::bind(paths.board_socket()).unwrap();
    let faux =
        FauxProvider::new(vec![FauxResponse::tool_call("t1", "bash", json!({ "command": "git push origin main" }))]);

    let mut first = runtime(home.path(), first_folder.path(), &faux);
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), board.accept()).await.unwrap().unwrap();
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut next = async || -> Framed<LinkUp> {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let hello = next().await;
    let LinkUp::Hello { cwd, .. } = &hello.message else { panic!("a hello first: {hello:?}") };
    assert_eq!(cwd, &first_folder.path().display().to_string());

    // A second runtime of the same process is a second channel, not a second connection.
    let second = runtime(home.path(), second_folder.path(), &faux);
    let other = next().await;
    let LinkUp::Hello { cwd, .. } = &other.message else { panic!("the second runtime's hello: {other:?}") };
    assert_eq!(cwd, &second_folder.path().display().to_string());
    assert_ne!(other.ch, hello.ch);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), board.accept()).await.is_err(),
        "no second connection was made"
    );

    // What the board says on a channel reaches that runtime: the first one's approval is
    // answered there, and the run goes on.
    let _approvals = first.enable_approvals();
    let (sink, _events) = mpsc::unbounded_channel();
    faux.push(FauxResponse::text("Blocked: the push was not approved."));
    let running = tokio::spawn(async move { first.prompt("push it", &sink).await.unwrap() });
    let asked = loop {
        let framed = next().await;
        if let LinkUp::ApprovalWaiting { id, summary, .. } = &framed.message {
            assert_eq!((framed.ch.as_str(), summary.as_str()), (hello.ch.as_str(), "git push origin main"));
            break id.clone();
        }
    };
    let answer =
        Framed { ch: hello.ch.clone(), message: LinkDown::Answer { id: asked, approved: false, reason: None } };
    write.write_all(format!("{}\n", serde_json::to_string(&answer).unwrap()).as_bytes()).await.unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(20), running).await.unwrap().unwrap();
    assert_eq!(outcome.status.kind, nypi_core::status::StatusKind::Blocked);

    // A runtime that ends says so on its channel, and the connection stays for the others: the
    // first went with its run above, the second goes now.
    drop(second);
    let mut gone = Vec::new();
    while gone.len() < 2 {
        let framed = next().await;
        if matches!(framed.message, LinkUp::Bye) {
            gone.push(framed.ch);
        }
    }
    assert_eq!(gone, [hello.ch.clone(), other.ch.clone()]);
}

/// Chat says what it is doing while its turn is in flight (decision D88): its steps and the
/// text it writes go up the process's link as plane progress, and `idle` when the turn ends.
#[tokio::test]
async fn a_chat_turn_in_flight_is_reported_to_the_board() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.board_socket().parent().unwrap()).unwrap();
    let board = tokio::net::UnixListener::bind(paths.board_socket()).unwrap();
    let worker = FauxProvider::new(vec![]);
    let runtime = runtime(home.path(), work.path(), &worker);
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), board.accept()).await.unwrap().unwrap();
    let (read, _write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let chat_model = FauxProvider::new(vec![FauxResponse::text("Good morning to you.")]);
    let principal_model = FauxProvider::new(vec![]);
    let options = nypi_core::chat::ChatOptions {
        model: Some("faux/faux-1".into()),
        stream_fn: Some(chat_model.stream_fn()),
        principal_stream_fn: Some(principal_model.stream_fn()),
        reads: None,
    };
    let (chat, _events) = nypi_core::chat::start(runtime, options).unwrap();
    // The link says hello first; then the turn.
    let mut steps: Vec<(String, String)> = Vec::new();
    let (mut flights, mut written, mut ended) = (Vec::new(), String::new(), None);
    let mut said = false;
    while steps.last().is_none_or(|(step, _)| step != "idle") {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap().unwrap();
        let framed: Framed<LinkUp> = serde_json::from_str(&line).unwrap();
        match framed.message {
            LinkUp::Hello { .. } if !said => {
                said = true;
                chat.say("good morning");
            }
            LinkUp::Plane { plane, step, tail, .. } if plane == "chat" => steps.push((step, tail)),
            LinkUp::Flight { flight, whole } if flight.plane == "chat" => flights.push((flight, whole)),
            LinkUp::FlightDelta { plane, delta, thinking: false, .. } if plane == "chat" => written.push_str(&delta),
            LinkUp::FlightEnd { plane, cancelled, .. } if plane == "chat" => ended = Some(cancelled),
            _ => {}
        }
    }
    assert!(steps.iter().any(|(step, tail)| step == "Writing" && tail.contains("Good morning")), "{steps:?}");
    assert_eq!(steps.last().unwrap().0, "idle");
    // And all it wrote, piece by piece, after the flight began (decision D101).
    assert_eq!(flights.len(), 1, "{flights:?}");
    let (flight, whole) = &flights[0];
    assert!(!whole && flight.origin == "the user" && flight.model == "faux-1", "{flight:?}");
    assert_eq!(format!("{}{written}", flight.text), "Good morning to you.");
    assert_eq!(ended, Some(false));
}

/// A viewer who begins to watch a run in the middle of a reply is sent the reply as far as it
/// was written, whole (decision D101).
#[tokio::test]
async fn watching_a_run_mid_reply_is_told_the_reply_so_far() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.board_socket().parent().unwrap()).unwrap();
    let board = tokio::net::UnixListener::bind(paths.board_socket()).unwrap();
    let held = std::sync::Arc::new(tokio::sync::Notify::new());
    let faux = FauxProvider::new(vec![FauxResponse {
        steps: vec![
            nypi_ai::providers::faux::FauxStep::Thinking("Look first.".into()),
            nypi_ai::providers::faux::FauxStep::Text("Half of ".into()),
            nypi_ai::providers::faux::FauxStep::Hold(held.clone()),
            nypi_ai::providers::faux::FauxStep::Text("the reply.".into()),
        ],
        stop_reason: nypi_ai::StopReason::Stop,
        error: None,
    }]);
    let mut runtime = runtime(home.path(), work.path(), &faux);
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), board.accept()).await.unwrap().unwrap();
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut next = async || -> Framed<LinkUp> {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let hello = next().await;
    let (sink, _events) = mpsc::unbounded_channel();
    let running = tokio::spawn(async move { runtime.prompt("write it", &sink).await.unwrap() });
    // Unwatched, only the first piece of each kind comes up; once it does, a viewer arrives.
    loop {
        if let LinkUp::Event { event } = next().await.message
            && event["event"]["event"]["type"] == "text_delta"
        {
            break;
        }
    }
    let watch = Framed { ch: hello.ch.clone(), message: LinkDown::Watch { deltas: true } };
    write.write_all(format!("{}\n", serde_json::to_string(&watch).unwrap()).as_bytes()).await.unwrap();
    let flight = loop {
        if let LinkUp::Flight { flight, whole: true } = next().await.message {
            break flight;
        }
    };
    assert_eq!(
        (flight.plane.as_str(), flight.thinking.as_str(), flight.text.as_str()),
        ("worker", "Look first.", "Half of ")
    );
    held.notify_one();
    tokio::time::timeout(Duration::from_secs(20), running).await.unwrap().unwrap();
}

/// Decision D104: the board says whether anyone has its live stream open, on whichever channel,
/// and the process keeps it where the hub reads it; a board that goes away shows nobody anything.
#[tokio::test]
async fn the_process_hears_whether_anyone_watches_the_board() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.board_socket().parent().unwrap()).unwrap();
    let board = tokio::net::UnixListener::bind(paths.board_socket()).unwrap();
    let faux = FauxProvider::new(vec![]);
    let runtime = runtime(home.path(), work.path(), &faux);
    let link = runtime.board_link().expect("a link inside a Tokio runtime");
    let flag = link.viewers();
    assert!(!link.viewed(), "no board yet");

    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), board.accept()).await.unwrap().unwrap();
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap().unwrap();
    let hello: Framed<LinkUp> = serde_json::from_str(&line).unwrap();
    assert!(matches!(hello.message, LinkUp::Hello { .. }), "{hello:?}");
    let until = async |wanted: bool| {
        for _ in 0..500 {
            if link.viewed() == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("viewed never became {wanted}");
    };
    let say = |ch: &str, present: bool| {
        let framed = Framed { ch: ch.to_string(), message: LinkDown::Viewers { present } };
        format!("{}\n", serde_json::to_string(&framed).unwrap())
    };
    write.write_all(say(&hello.ch, true).as_bytes()).await.unwrap();
    until(true).await;
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed), "the shared flag is the same");
    write.write_all(say("", false).as_bytes()).await.unwrap();
    until(false).await;
    write.write_all(say(&hello.ch, true).as_bytes()).await.unwrap();
    until(true).await;

    drop((write, lines));
    until(false).await;
    assert!(!flag.load(std::sync::atomic::Ordering::Relaxed));
}

/// Decision D107: a running command's output reaches the board while it runs, and the board can
/// cut short just that call: the run goes on to its next turn instead of waiting it out.
#[tokio::test]
async fn the_board_sees_a_commands_output_and_can_interrupt_only_that_call() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.board_socket().parent().unwrap()).unwrap();
    std::fs::write(paths.settings(), r#"{ "sandbox": "off" }"#).unwrap();
    let board = tokio::net::UnixListener::bind(paths.board_socket()).unwrap();
    let faux = FauxProvider::new(vec![
        FauxResponse::tool_call("t1", "bash", json!({ "command": "echo first-line; echo second-line; sleep 30" })),
        FauxResponse::text("Done: stopped waiting."),
    ]);
    let mut runtime = runtime(home.path(), work.path(), &faux);
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), board.accept()).await.unwrap().unwrap();
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut next = async || -> Framed<LinkUp> {
        let line = tokio::time::timeout(Duration::from_secs(15), lines.next_line()).await.unwrap().unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let hello = next().await;
    let watch = Framed { ch: hello.ch.clone(), message: LinkDown::Watch { deltas: true } };
    write.write_all(format!("{}\n", serde_json::to_string(&watch).unwrap()).as_bytes()).await.unwrap();
    let (sink, _events) = mpsc::unbounded_channel();
    let started = std::time::Instant::now();
    let running = tokio::spawn(async move { runtime.prompt("wait for it", &sink).await.unwrap() });
    loop {
        if let LinkUp::Event { event } = next().await.message
            && event["event"]["type"] == "tool_execution_update"
            && event["event"]["partial"].to_string().contains("second-line")
        {
            break;
        }
    }
    let interrupt = Framed { ch: hello.ch.clone(), message: LinkDown::InterruptTool };
    write.write_all(format!("{}\n", serde_json::to_string(&interrupt).unwrap()).as_bytes()).await.unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(20), running).await.unwrap().unwrap();
    assert!(started.elapsed() < Duration::from_secs(25), "the call was cut short, not waited out");
    assert_eq!(outcome.status.kind, nypi_core::status::StatusKind::Done);
    assert_eq!(faux.requests().len(), 2, "the run went on to its next turn");
}

/// Decision D122: a plane's record is hinted to the board of the home it was written in, on the
/// process's one connection and on no runtime's channel, and the hint is the only thing sent: the
/// record itself stays on disk. A record of another home is not hinted to this board.
#[tokio::test]
async fn a_written_record_is_hinted_to_its_homes_board_only() {
    use nypi_core::board_link::{CommittedLog, committed};
    let (home, other, work) =
        (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::create_dir_all(paths.board_socket().parent().unwrap()).unwrap();
    let board = tokio::net::UnixListener::bind(paths.board_socket()).unwrap();
    // Before anything links, a hint has nowhere to go and costs nothing.
    committed(&paths.chat_turns(), CommittedLog::ChatTurn, Vec::new());

    let faux = FauxProvider::new(Vec::new());
    let _runtime = runtime(home.path(), work.path(), &faux);
    let (stream, _) = tokio::time::timeout(Duration::from_secs(5), board.accept()).await.unwrap().unwrap();
    let mut lines = BufReader::new(stream).lines();
    let mut next = async || -> Framed<LinkUp> {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    };
    assert!(matches!(next().await.message, LinkUp::Hello { .. }));

    let elsewhere = Paths { home: other.path().to_path_buf() };
    committed(&elsewhere.ledger(), CommittedLog::Ledger, vec!["t-other".into()]);
    committed(&paths.activation_log("a-1"), CommittedLog::Activation, vec!["a-1".into()]);
    let hint = next().await;
    assert_eq!(hint.ch, "", "the process's, not a runtime's");
    let LinkUp::LogCommitted { log, ids } = &hint.message else { panic!("the hint: {hint:?}") };
    assert_eq!((*log, ids.as_slice()), (CommittedLog::Activation, ["a-1".to_string()].as_slice()));
    let wire = serde_json::to_value(&hint).unwrap();
    assert_eq!(wire, json!({ "op": "logCommitted", "log": "activation", "ids": ["a-1"] }));
}
