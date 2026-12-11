//! RPC mode: other programs drive NyPi with JSONL commands on stdin and read responses and
//! events on stdout (principle A7). Command and response records follow Pi's RPC mode; event
//! payloads are NyPi's `AgentEvent`s, plus `approval_request` and a status on `agent_settled`
//! (docs/architecture.md, decision D16). The protocol itself is the hub's shell (`shell`,
//! decision D123), here with the worker alone behind it; this is its stdio, where each line is
//! read into its command once (decision D155).

use std::io::{BufRead, Read, Write};

use nypi_core::runtime::Runtime;
use nypi_hub_proto::Request;
use tokio::sync::mpsc;

use crate::link::MAX_RECORD;
use crate::records::{FromHub, Outgoing};

/// Room for a `get_tree` record of a session hundreds of thousands of entries long.
const WRITER_STACK: usize = 256 << 20;

/// Read commands from stdin and write records to stdout until stdin closes.
pub async fn run(runtime: Runtime) -> anyhow::Result<()> {
    let (out, mut records) = mpsc::unbounded_channel::<Outgoing>();
    // Writing and freeing a record recurse through it, and a `get_tree` record nests as deep as
    // the session is long, so the writer gets a stack that holds very long sessions.
    let writer = std::thread::Builder::new().name("rpc-writer".into()).stack_size(WRITER_STACK).spawn(move || {
        let stdout = std::io::stdout();
        while let Some(record) = records.blocking_recv() {
            let mut lock = stdout.lock();
            // One record per line; stdout carries nothing else in this mode.
            if writeln!(lock, "{}", record.line()).and_then(|_| lock.flush()).is_err() {
                return;
            }
        }
    })?;
    serve(runtime, spawn_line_reader(out.clone()), out).await;
    let _ = tokio::task::spawn_blocking(move || writer.join()).await;
    Ok(())
}

/// The protocol loop, separated from stdio so tests can drive it.
pub async fn serve(runtime: Runtime, commands: mpsc::UnboundedReceiver<Request>, out: mpsc::UnboundedSender<Outgoing>) {
    crate::shell::worker_only::serve(runtime, commands, out, "rpc", Vec::new()).await;
}

/// Stdin's commands, for `serve`: a line that is not one is answered on `out`, as not read.
fn spawn_line_reader(out: mpsc::UnboundedSender<Outgoing>) -> mpsc::UnboundedReceiver<Request> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        read_lines(std::io::stdin().lock(), MAX_RECORD, |line| hand_over(&line, &tx, &out));
    });
    rx
}

/// Hand over the command `line` says, or answer that it says none. False once nobody takes either.
fn hand_over(line: &str, commands: &mpsc::UnboundedSender<Request>, out: &mpsc::UnboundedSender<Outgoing>) -> bool {
    match Request::read(line) {
        Ok(request) => commands.send(request).is_ok(),
        Err(refused) => out.send(FromHub::Response(refused).into()).is_ok(),
    }
}

/// Hand `take` each line of `input`, split on LF only: Unicode line separators are valid inside
/// JSON strings. A line longer than `limit` is read past without being kept (decision D134), and a
/// word saying so goes in its place: it is no command, so it is answered as any line that does not
/// read, and the next line is taken as usual. Ends when `take` says no more.
fn read_lines(mut input: impl BufRead, limit: usize, mut take: impl FnMut(String) -> bool) {
    loop {
        let mut line = Vec::new();
        match (&mut input).take(limit as u64 + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.len() > limit {
            let ended = line.last() == Some(&b'\n');
            line = format!("<a line longer than {limit} bytes, left out>").into_bytes();
            if !ended && input.skip_until(b'\n').is_err() {
                return;
            }
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        if !line.is_empty() && !take(String::from_utf8_lossy(&line).into_owned()) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
    use nypi_ai::{Message, text_of};
    use nypi_core::config::Paths;
    use nypi_core::runtime::{RuntimeOptions, SessionMode};
    use serde_json::{Value, json};

    /// A line past the limit costs itself: it is answered as a line that cannot be parsed, none of
    /// it is kept, and the commands after it are taken (decision D134).
    #[test]
    fn a_line_past_the_limit_costs_only_itself() {
        let mut lines = Vec::new();
        let input = format!("{{\"a\":1}}\r\n\n{}\n{{\"b\":2}}\n{}", "x".repeat(1000), "y".repeat(1000));
        read_lines(input.as_bytes(), 64, |line| {
            lines.push(line);
            true
        });
        let left_out = "<a line longer than 64 bytes, left out>";
        assert_eq!(lines, ["{\"a\":1}", left_out, "{\"b\":2}", left_out]);
        assert!(serde_json::from_str::<Value>(left_out).is_err());
    }

    /// One byte over with its newline, the line has been read whole: the next one is not skipped.
    #[test]
    fn a_line_one_byte_past_the_limit_takes_no_other_with_it() {
        let mut lines = Vec::new();
        read_lines(format!("{}\nnext\n", "x".repeat(64)).as_bytes(), 64, |line| {
            lines.push(line);
            true
        });
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[1], "next");
    }

    async fn next_of(records: &mut mpsc::UnboundedReceiver<Value>, kind: &str) -> Value {
        loop {
            let record = tokio::time::timeout(std::time::Duration::from_secs(5), records.recv())
                .await
                .expect("record in time")
                .expect("stream open");
            if record["type"] == kind {
                return record;
            }
        }
    }

    fn faux_runtime(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider) -> Runtime {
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
    async fn session_controls_save_settings_and_report_stats() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("settings.json"), r#"{ "enforceStatusLine": false }"#).unwrap();
        let faux = FauxProvider::new(vec![FauxResponse::text("Hello.")]);
        let (commands, input) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let server = tokio::spawn(serve(faux_runtime(home.path(), work.path(), &faux), input, out));
        let send = |v: Value| commands.send(crate::shell::request_of(v)).unwrap();

        send(json!({ "type": "set_auto_retry", "enabled": false }));
        send(json!({ "type": "set_auto_compaction", "enabled": false }));
        send(json!({ "type": "set_steering_mode", "mode": "all" }));
        send(json!({ "type": "set_follow_up_mode", "mode": "sideways" }));
        for _ in 0..3 {
            assert_eq!(next_of(&mut records, "response").await["success"], true);
        }
        assert_eq!(next_of(&mut records, "response").await["success"], false, "an unknown mode is refused");
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(home.path().join("settings.json")).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({
                "enforceStatusLine": false,
                "retry": { "enabled": false },
                "compaction": { "enabled": false },
                "steeringMode": "all",
            })
        );
        send(json!({ "type": "get_state" }));
        let state = next_of(&mut records, "response").await;
        assert_eq!(
            (state["data"]["steeringMode"].clone(), state["data"]["autoCompactionEnabled"].clone()),
            (json!("all"), json!(false))
        );
        send(json!({ "type": "cycle_thinking_level" }));
        assert_eq!(next_of(&mut records, "response").await["data"], Value::Null, "the faux model has no reasoning");

        send(json!({ "type": "prompt", "message": "hi" }));
        next_of(&mut records, "agent_settled").await;
        send(json!({ "type": "get_session_stats" }));
        let stats = next_of(&mut records, "response").await["data"].clone();
        assert_eq!((stats["userMessages"].clone(), stats["assistantMessages"].clone()), (json!(1), json!(1)));
        assert_eq!((stats["tokens"]["input"].clone(), stats["tokens"]["output"].clone()), (json!(10), json!(5)));
        assert_eq!(stats["contextUsage"]["contextWindow"], 100_000);
        assert!(stats["contextUsage"]["tokens"].as_u64().is_some(), "{stats}");

        let mut other = nypi_core::session::SessionStore::create(&home.path().join("sessions"), work.path());
        other.append_message(Message::user_text("from another session")).unwrap();
        send(json!({ "type": "switch_session", "sessionPath": other.path }));
        assert_eq!(next_of(&mut records, "response").await["data"]["cancelled"], false);
        send(json!({ "type": "get_state" }));
        assert_eq!(next_of(&mut records, "response").await["data"]["sessionId"], json!(other.header.id));
        send(json!({ "type": "get_last_assistant_text" }));
        assert_eq!(
            next_of(&mut records, "response").await["data"]["text"],
            Value::Null,
            "the other session's transcript"
        );
        drop(commands);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn the_session_tree_can_be_read_forked_cloned_and_named() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("settings.json"), r#"{ "enforceStatusLine": false }"#).unwrap();
        let faux = FauxProvider::new(vec![FauxResponse::text("One."), FauxResponse::text("Two.")]);
        let (commands, input) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let server = tokio::spawn(serve(faux_runtime(home.path(), work.path(), &faux), input, out));
        let send = |v: Value| commands.send(crate::shell::request_of(v)).unwrap();
        for prompt in ["first", "second"] {
            send(json!({ "type": "prompt", "message": prompt }));
            next_of(&mut records, "agent_settled").await;
        }

        send(json!({ "type": "get_fork_messages" }));
        let forks = next_of(&mut records, "response").await["data"]["messages"].clone();
        assert_eq!((forks[0]["text"].clone(), forks[1]["text"].clone()), (json!("first"), json!("second")));
        send(json!({ "type": "get_tree" }));
        let tree = next_of(&mut records, "response").await["data"].clone();
        assert!(tree["leafId"].is_string() && tree["tree"][0]["entry"]["id"].is_string(), "{tree}");
        send(json!({ "type": "get_entries", "since": "no-such-entry" }));
        assert_eq!(next_of(&mut records, "response").await["error"], "Entry not found: no-such-entry");

        send(json!({ "type": "fork", "entryId": forks[1]["entryId"] }));
        assert_eq!(next_of(&mut records, "response").await["data"], json!({ "text": "second", "cancelled": false }));
        send(json!({ "type": "get_messages" }));
        let texts: Vec<String> = next_of(&mut records, "response").await["data"]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "user")
            .map(|m| m["content"][0]["text"].as_str().unwrap_or_default().to_string())
            .collect();
        assert_eq!(texts, ["first"], "the fork continues from before the chosen message");

        send(json!({ "type": "set_session_name", "name": "Trip" }));
        send(json!({ "type": "clone" }));
        send(json!({ "type": "set_session_name", "name": "  " }));
        assert_eq!(next_of(&mut records, "response").await["success"], true);
        assert_eq!(next_of(&mut records, "response").await["data"]["cancelled"], false);
        assert_eq!(next_of(&mut records, "response").await["error"], "Session name cannot be empty");
        send(json!({ "type": "get_state" }));
        assert_eq!(next_of(&mut records, "response").await["data"]["sessionName"], "Trip", "the clone keeps the name");
        drop(commands);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn user_bash_output_reaches_the_model_unless_excluded() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("settings.json"), r#"{ "enforceStatusLine": false }"#).unwrap();
        let faux = FauxProvider::new(vec![FauxResponse::text("Seen.")]);
        let (commands, input) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let server = tokio::spawn(serve(faux_runtime(home.path(), work.path(), &faux), input, out));
        let send = |v: Value| commands.send(crate::shell::request_of(v)).unwrap();

        send(json!({ "type": "bash", "command": "echo visible; exit 3" }));
        let result = next_of(&mut records, "response").await["data"].clone();
        assert_eq!((result["output"].clone(), result["exitCode"].clone()), (json!("visible"), json!(3)));
        send(json!({ "type": "bash", "command": "echo hidden", "excludeFromContext": true }));
        next_of(&mut records, "response").await;
        send(json!({ "type": "bash", "command": r"printf '\033[32mgreen\033[0m\r\n'", "excludeFromContext": true }));
        assert_eq!(next_of(&mut records, "response").await["data"]["output"], "green", "colors and CR are cleaned");
        send(json!({ "type": "prompt", "message": "what did I run?" }));
        next_of(&mut records, "agent_settled").await;

        let sent: Vec<String> = faux.requests()[0]
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::User(u) => Some(text_of(&u.content)),
                _ => None,
            })
            .collect();
        assert_eq!(sent[0], "Ran `echo visible; exit 3`\n```\nvisible\n```\n\nCommand exited with code 3");
        assert!(!sent.iter().any(|t| t.contains("hidden")), "{sent:?}");
        drop(commands);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn abort_bash_stops_the_command() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let faux = FauxProvider::new(vec![]);
        let (commands, input) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let server = tokio::spawn(serve(faux_runtime(home.path(), work.path(), &faux), input, out));
        commands.send(crate::shell::request_of(json!({ "id": "b", "type": "bash", "command": "sleep 30" }))).unwrap();
        commands.send(crate::shell::request_of(json!({ "id": "a", "type": "abort_bash" }))).unwrap();
        let started = std::time::Instant::now();
        assert_eq!(next_of(&mut records, "response").await["command"], "abort_bash");
        let result = next_of(&mut records, "response").await;
        assert_eq!((result["command"].clone(), result["data"]["cancelled"].clone()), (json!("bash"), json!(true)));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        drop(commands);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn abort_retry_ends_only_the_wait() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(home.path().join("settings.json"), r#"{ "retry": { "baseDelayMs": 60000 } }"#).unwrap();
        let faux = FauxProvider::new(vec![FauxResponse::error("Request failed: error sending request for url (x)")]);
        let (commands, input) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let server = tokio::spawn(serve(faux_runtime(home.path(), work.path(), &faux), input, out));
        commands.send(crate::shell::request_of(json!({ "type": "prompt", "message": "hi" }))).unwrap();
        next_of(&mut records, "auto_retry_start").await;
        commands.send(crate::shell::request_of(json!({ "id": "r", "type": "abort_retry" }))).unwrap();
        let end = next_of(&mut records, "auto_retry_end").await;
        assert_eq!((end["success"].clone(), end["finalError"].clone()), (json!(false), json!("Retry cancelled")));
        next_of(&mut records, "agent_settled").await;
        assert_eq!(faux.requests().len(), 1);
        drop(commands);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn typing_drafts_come_back_as_memory_hints() {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        nypi_core::memory::MemoryStore::new(paths.memory())
            .add(nypi_core::memory::NewMemory {
                text: "The user's dentist is Dr. Lin.".into(),
                tags: vec!["dentist".into()],
                importance: 0.7,
                ..Default::default()
            })
            .unwrap();
        let faux = FauxProvider::new(vec![]);
        let runtime = Runtime::new(RuntimeOptions {
            cwd: work.path().to_path_buf(),
            paths: Some(paths),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        let (commands, input) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let _server = tokio::spawn(serve(runtime, input, out));
        commands
            .send(crate::shell::request_of(json!({ "type": "typing", "text": "can you book the dentist?" })))
            .unwrap();
        let hint = next_of(&mut records, "memory_hint").await;
        assert_eq!(hint["memories"][0]["text"], "The user's dentist is Dr. Lin.", "{hint}");
    }

    #[tokio::test]
    async fn prompts_queue_approvals_and_state() {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let faux = FauxProvider::new(vec![
            FauxResponse::tool_call("t1", "bash", json!({ "command": "echo would git push" })),
            FauxResponse::text("Done: pushed."),
        ]);
        let runtime = Runtime::new(RuntimeOptions {
            cwd: work.path().to_path_buf(),
            paths: Some(Paths { home: home.path().to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        let (commands, input) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let server = tokio::spawn(serve(runtime, input, out.clone()));
        let send = |v: Value| commands.send(crate::shell::request_of(v)).unwrap();

        send(json!({ "id": 1, "type": "get_state" }));
        let state = next_of(&mut records, "response").await;
        assert_eq!((state["id"].clone(), state["data"]["isStreaming"].clone()), (json!(1), json!(false)));
        // A line that is no command is answered where it is read, never handed on.
        assert!(hand_over("not json", &commands, &out));
        assert_eq!(next_of(&mut records, "response").await["command"], "parse");

        send(json!({ "id": "p", "type": "prompt", "message": "push it" }));
        let accepted = next_of(&mut records, "response").await;
        assert_eq!(accepted["data"]["disposition"], "started");
        let request = next_of(&mut records, "approval_request").await;
        assert_eq!(request["summary"], "echo would git push");
        send(json!({ "id": "busy", "type": "prompt", "message": "another" }));
        let refused = next_of(&mut records, "response").await;
        assert_eq!((refused["id"].clone(), refused["success"].clone()), (json!("busy"), json!(false)));
        send(json!({ "type": "approval_response", "id": request["id"], "approved": true }));
        let end = next_of(&mut records, "tool_execution_end").await;
        assert_eq!(end["output"]["isError"], false);
        let settled = next_of(&mut records, "agent_settled").await;
        assert_eq!(settled["status"]["kind"], "done");
        assert_eq!(settled["answer"], "Done: pushed.");
        assert!(settled["task"].as_str().is_some_and(|task| task.starts_with("t-")), "{settled}");

        send(json!({ "id": 2, "type": "get_last_assistant_text" }));
        assert_eq!(next_of(&mut records, "response").await["data"]["text"], "Done: pushed.");
        send(json!({ "id": 3, "type": "steer", "message": "later" }));
        send(json!({ "id": 4, "type": "clear_queue" }));
        next_of(&mut records, "response").await;
        assert_eq!(next_of(&mut records, "response").await["data"]["steering"], json!(["later"]));
        send(json!({ "id": 5, "type": "no_such_command" }));
        assert_eq!(next_of(&mut records, "response").await["error"], "Unknown command: no_such_command");
        send(json!({ "id": 6, "type": "prompt", "message": "x", "source": { "type": "userInput", "channel": "cli" } }));
        let forged = next_of(&mut records, "response").await;
        assert_eq!(forged["error"], "a sourced prompt cannot claim to be the user's");
        drop(commands);
        server.await.unwrap();
    }

    /// Answered on the board, an approval is resolved on the hub's stream at once, under the
    /// id the board used, so no interface keeps showing (or answering) a question already gone.
    #[tokio::test]
    async fn an_approval_answered_on_the_board_is_resolved_for_every_interface() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let faux = FauxProvider::new(vec![
            FauxResponse::tool_call("t1", "bash", json!({ "command": "echo would git push" })),
            FauxResponse::text("Done: pushed."),
        ]);
        let runtime = faux_runtime(home.path(), work.path(), &faux);
        let inspector = runtime.inspector();
        let (board, mut shown) = mpsc::unbounded_channel();
        inspector.set_approval_listener(Some(board));
        let (commands, input) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let server = tokio::spawn(serve(runtime, input, out));
        commands.send(crate::shell::request_of(json!({ "type": "prompt", "message": "push it" }))).unwrap();
        let request = next_of(&mut records, "approval_request").await;
        let Some(nypi_core::inspector::ApprovalEvent::Waiting { id, .. }) = shown.recv().await else { panic!() };
        assert_eq!(request["id"], json!(id), "one id on the board and on the stream");
        assert_eq!(request["listened"], true);
        assert!(inspector.answer(&id, true, None));
        let resolved = next_of(&mut records, "approval_resolved").await;
        assert_eq!((resolved["id"].clone(), resolved["approved"].clone()), (json!(id), json!(true)));
        assert_eq!(next_of(&mut records, "agent_settled").await["answer"], "Done: pushed.");
        drop(commands);
        server.await.unwrap();
    }
}

#[cfg(test)]
mod sourced_tests {
    use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
    use nypi_ai::{Message, text_of};
    use nypi_core::config::Paths;
    use nypi_core::ledger::TaskState;
    use nypi_core::runtime::{RuntimeOptions, SessionMode};
    use serde_json::json;

    use super::*;
    use crate::shell::worker_only::serve as serve_as;

    #[tokio::test]
    async fn a_fired_schedule_waits_its_turn_and_is_a_task_of_its_own() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let faux = FauxProvider::new(vec![
            FauxResponse::tool_call("t1", "bash", json!({ "command": "echo would git push" })),
            FauxResponse::text("Pushed.\n\nDone: pushed."),
            FauxResponse::text("The build passed.\n\nDone: checked the build."),
        ]);
        let paths = Paths { home: home.path().to_path_buf() };
        let runtime = Runtime::new(RuntimeOptions {
            cwd: work.path().to_path_buf(),
            paths: Some(paths.clone()),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap();
        let ledger = nypi_core::ledger::Ledger::new(paths.ledger());
        let (commands, input) = mpsc::unbounded_channel();
        let (out, mut records) = crate::shell::wire();
        let server = tokio::spawn(serve_as(runtime, input, out, "hub", Vec::new()));
        use serde_json::Value;
        let send = |v: Value| commands.send(crate::shell::request_of(v)).unwrap();
        async fn next_of(records: &mut mpsc::UnboundedReceiver<Value>, kind: &str) -> Value {
            loop {
                let record = tokio::time::timeout(std::time::Duration::from_secs(20), records.recv())
                    .await
                    .unwrap_or_else(|_| panic!("no {kind} record"))
                    .expect("the loop ended");
                if record["type"] == kind {
                    return record;
                }
            }
        }

        // The user's run waits for an approval; a schedule fires meanwhile.
        send(json!({ "id": "u", "type": "prompt", "message": "push it" }));
        let asked = next_of(&mut records, "approval_request").await;
        let fired = json!({
            "id": "s", "type": "prompt", "message": "Check whether the build finished and report.",
            "source": { "type": "timer", "schedule": "s-1" }, "origin": "timer",
        });
        send(fired);
        let taken = next_of(&mut records, "response").await;
        assert_eq!((taken["id"].clone(), taken["data"]["disposition"].clone()), (json!("s"), json!("scheduled")));
        send(json!({ "type": "approval_response", "id": asked["id"], "approved": true }));
        let first = next_of(&mut records, "agent_settled").await;
        assert_eq!(first["status"]["text"], "pushed.", "the user's run was not steered by the schedule");
        let second = next_of(&mut records, "agent_settled").await;
        assert_eq!(second["status"]["text"], "checked the build.");

        let (user_task, timer_task) = (first["task"].as_str().unwrap(), second["task"].as_str().unwrap());
        assert_ne!(user_task, timer_task, "a task of its own");
        let tasks = ledger.load();
        let origin =
            |id: &str| tasks.values().find(|task| task.id.0 == id).map(|task| (task.origin.clone(), task.state));
        assert_eq!(origin(user_task), Some(("hub".into(), TaskState::Done)));
        assert_eq!(origin(timer_task), Some(("timer".into(), TaskState::Done)), "named for where it came from");
        // The schedule's words reached the model as their own prompt, after the user's run.
        let last = faux.requests().pop().unwrap();
        let said = last.messages.iter().rev().find_map(|message| match message {
            Message::User(user) => Some(text_of(&user.content)),
            _ => None,
        });
        assert_eq!(said.as_deref(), Some("Check whether the build finished and report."));
        drop(commands);
        server.await.unwrap();
    }
}
