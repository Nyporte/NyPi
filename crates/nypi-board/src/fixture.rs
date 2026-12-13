//! What the board's tests read: a NyPi home in a temporary folder, written line by line as the
//! planes write their logs, and the records in it. Shared by every module's tests, so a trace, its
//! telemetry, and its story are tested on the same home.

use std::io::Write;

use chrono::{DateTime, Utc};
use nypi_core::config::Paths;
use nypi_core::ledger::{TaskId, TaskRecord, TaskState};
use nypi_core::principal::{self, ActivationEvent, Settled, Trigger};
use nypi_core::read_model::Usage;
use serde_json::{Value, json};

pub struct Home {
    _dir: tempfile::TempDir,
    pub paths: Paths,
    pub now: DateTime<Utc>,
}

/// A task as the ledger keeps it; times are seconds before now.
#[derive(Default)]
pub struct TaskSpec<'a> {
    pub id: &'a str,
    pub goal: &'a str,
    pub created: i64,
    pub ended: Option<i64>,
    /// `done`, `failed`, `running`, ...
    pub state: &'a str,
    pub parent: Option<&'a str>,
    pub activation: Option<&'a str>,
    pub pulse: &'a str,
    pub session: &'a str,
    pub origin: &'a str,
}

pub fn usage(input: u64, read: u64, write: u64, output: u64, cost: f64) -> Usage {
    Usage { input_tokens: input, cache_read_tokens: read, cache_write_tokens: write, output_tokens: output, cost }
}

impl Home {
    pub fn new() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        Home { _dir: dir, paths, now: Utc::now() }
    }

    /// `secs` seconds before now, as the logs write times.
    pub fn ago(&self, secs: i64) -> String {
        (self.now - chrono::Duration::milliseconds(secs * 1000)).to_rfc3339()
    }

    pub fn append(&self, path: &std::path::Path, line: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
        writeln!(file, "{line}").unwrap();
    }

    pub fn turn(&self, turn: Value) {
        self.append(&self.paths.chat_turns(), &turn.to_string());
    }

    pub fn decision(&self, decision: Value) {
        self.append(&self.paths.decisions(), &decision.to_string());
    }

    /// An activation's log, and its lines in the index.
    pub fn activation(&self, id: &str, events: &[ActivationEvent]) {
        let lines: Vec<String> = events.iter().map(|event| serde_json::to_string(event).unwrap()).collect();
        self.activation_lines(id, &lines);
    }

    /// The same from lines as they are, for logs written before a field existed.
    pub fn activation_lines(&self, id: &str, lines: &[String]) {
        for line in lines {
            self.append(&self.paths.activation_log(id), line);
        }
        let events: Vec<Value> = lines.iter().map(|line| serde_json::from_str(line).unwrap()).collect();
        let created = &events[0];
        let kind = created["trigger"]["kind"].as_str().unwrap_or_default();
        let index = |state: &str, at: &Value| {
            json!({ "id": id, "at": at, "state": state, "priority": created["priority"], "kind": kind,
                "topic": created["topic"], "summary": "" })
            .to_string()
        };
        self.append(&self.paths.activations_index(), &index("created", &created["at"]));
        if let Some(end) = events.iter().find(|event| event["event"] == "finished") {
            self.append(&self.paths.activations_index(), &index("finished", &end["at"]));
        }
    }

    pub fn task(&self, task: TaskSpec) {
        let ledger = self.paths.ledger();
        let created = json!({ "event": "created", "task": task.id, "at": self.ago(task.created), "goal": task.goal,
            "prompt": task.goal, "owner": "lucia", "origin": if task.origin.is_empty() { "principal" } else { task.origin },
            "parent": task.parent, "sessionId": task.session, "sessionPath": null, "cwd": "/work", "pid": 0,
            "pulse": task.pulse });
        self.append(&ledger, &created.to_string());
        if let Some(activation) = task.activation {
            let campaign =
                json!({ "event": "campaign", "task": task.id, "at": self.ago(task.created), "activation": activation });
            self.append(&ledger, &campaign.to_string());
        }
        if let Some(ended) = task.ended {
            let state =
                json!({ "event": "state", "task": task.id, "at": self.ago(ended), "state": task.state, "note": "" });
            self.append(&ledger, &state.to_string());
        }
    }

    pub fn audit(&self, records: &[Value]) {
        let file = self.paths.audit().join(format!("{}.jsonl", self.now.format("%Y-%m-%d")));
        for record in records {
            self.append(&file, &record.to_string());
        }
    }

    /// One audit record.
    pub fn record(&self, ago: i64, source: &str, cause: &str, session: &str, payload: Value) -> Value {
        json!({ "ts": self.ago(ago), "session": session, "seq": ago, "source": source, "cause": cause, "payload": payload })
    }

    pub fn pulse(&self, ago: i64, id: &str, causation: Option<&str>, payload: Value) -> Value {
        json!({ "ts": self.ago(ago), "session": "", "seq": 0, "source": "pulse",
            "payload": { "id": id, "causation": causation, "payload": payload } })
    }

    /// A worker's model call that asks for tools `calls` (id, name, arguments).
    pub fn assistant(&self, ago: i64, cause: &str, session: &str, used: Usage, calls: &[(&str, &str, Value)]) -> Value {
        let mut content = vec![json!({ "type": "text", "text": "Working." })];
        for (id, name, arguments) in calls {
            content.push(json!({ "type": "toolCall", "id": id, "name": name, "arguments": arguments }));
        }
        let usage = json!({ "input": used.input_tokens, "cacheRead": used.cache_read_tokens,
            "cacheWrite": used.cache_write_tokens, "output": used.output_tokens, "cost": { "total": used.cost } });
        self.record(
            ago,
            "agent",
            cause,
            session,
            json!({ "type": "message_end", "message": {
            "role": "assistant", "provider": "faux", "model": "worker-1", "usage": usage,
            "stopReason": if calls.is_empty() { "stop" } else { "toolUse" }, "content": content } }),
        )
    }

    pub fn tool_result(&self, ago: i64, cause: &str, session: &str, call: &str, text: &str, error: bool) -> Value {
        self.record(ago, "agent", cause, session, json!({ "type": "message_end", "message": {
            "role": "toolResult", "toolCallId": call, "isError": error, "content": [ { "type": "text", "text": text } ] } }))
    }
}

pub fn created(home: &Home, ago: i64, priority: principal::Priority, topic: &str, trigger: Trigger) -> ActivationEvent {
    ActivationEvent::Created {
        at: home.ago(ago),
        priority,
        topic: topic.into(),
        trigger: Box::new(trigger),
        trace_id: None,
        cause: None,
    }
}

pub fn said(home: &Home, ago: i64, duration_ms: u64, used: Usage, calls: &[&str]) -> ActivationEvent {
    ActivationEvent::AssistantTurn {
        external: false,
        at: home.ago(ago),
        thinking: String::new(),
        text: "Deciding.".into(),
        tool_calls: calls.iter().map(|name| json!({ "name": name })).collect(),
        stop_reason: "stop".into(),
        model: "faux/principal-1".into(),
        duration_ms,
        input_tokens: used.input_tokens,
        cache_read_tokens: used.cache_read_tokens,
        cache_write_tokens: used.cache_write_tokens,
        output_tokens: used.output_tokens,
        cost: used.cost,
    }
}

pub fn tool(home: &Home, ago: i64, name: &str, arguments: Value, output: &str) -> ActivationEvent {
    ActivationEvent::ToolResult {
        at: home.ago(ago),
        tool: name.into(),
        call_id: format!("call-{name}-{ago}"),
        arguments,
        output: output.into(),
        duration_ms: 50,
        is_error: false,
        task: None,
    }
}

/// A `start_task` call that began `task`, as the Principal's log keeps one: the task by id
/// beside the reply (decision D150).
pub fn started(home: &Home, ago: i64, arguments: Value, task: &str, pulse: &str) -> ActivationEvent {
    let mut event = tool(home, ago, "start_task", arguments, &format!("Started task {task} (pulse {pulse})."));
    if let ActivationEvent::ToolResult { task: began, .. } = &mut event {
        *began = Some(task.to_string());
    }
    event
}

pub fn finished(home: &Home, ago: i64, summary: &str, cost: f64) -> ActivationEvent {
    ActivationEvent::Finished {
        at: home.ago(ago),
        summary: summary.into(),
        tokens: 0,
        cost,
        model: "faux/principal-1".into(),
        duration_ms: 0,
        input_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        output_tokens: 0,
    }
}

pub fn user_signal(topic: &str) -> Trigger {
    Trigger::user_signal(topic, "normal", String::new(), String::new(), None)
}

pub fn settled(task: &str) -> Trigger {
    Trigger::TaskSettled(Box::new(Settled {
        task: task.into(),
        ledger_task: None,
        round: 0,
        workspace: None,
        brief: Default::default(),
        status_kind: nypi_core::status::StatusKind::Done,
        status: "Done: it works".into(),
        answer: "It works.".into(),
        evidence: String::new(),
        review_attempts: 0,
    }))
}

/// The whole chain: the user's turn, the Principal's activation that starts a task, its
/// child task, the review, and the turn that tells the user. Returns nothing: the ids are
/// `c-1`, `a-p0`, `t-1`, `t-2`, `a-p1`, `c-2`. `secret` is written into its texts.
pub fn chain(home: &Home, secret: &str) {
    chain_through(home, secret, false);
}

/// The same chain, with the request handed up by chat's lookup (decision D114): `c-1`
/// promises it, `c-1l` (a `chatLookup` turn following `c-1`) reads and hands it up.
pub fn chain_through(home: &Home, secret: &str, lookup: bool) {
    use principal::Priority::{P0, P1};
    if lookup {
        home.turn(json!({ "turnId": "c-1", "at": home.ago(310), "origin": "userSay",
            "userText": format!("Run the tests, the key is {secret}"), "replyText": "Let me look first.",
            "tokens": 10, "cost": 0.0001, "model": "faux/chat-1", "durationMs": 1_000, "ttftMs": 400 }));
        home.turn(json!({ "turnId": "c-1l", "at": home.ago(300), "origin": "chatLookup", "parentTurnId": "c-1",
            "replyText": "Nothing runs them now; handing it on.",
            "signalsFired": [ { "topic": "Run the tests", "urgency": "normal", "activationId": "a-p0" } ],
            "toolCalls": [ { "name": "inspect_task", "arguments": {}, "durationMs": 5,
                "outputExcerpt": "## Task pool", "timedOut": false, "isError": false } ],
            "tokens": 100, "cost": 0.001, "model": "faux/chat-1", "durationMs": 9_000, "ttftMs": 800 }));
    } else {
        home.turn(json!({ "turnId": "c-1", "at": home.ago(300), "origin": "userSay",
            "userText": format!("Run the tests, the key is {secret}"), "replyText": "On it.",
            "signalsFired": [ { "topic": "Run the tests", "urgency": "normal", "activationId": "a-p0" } ],
            "toolCalls": [ { "name": "signal_principal", "arguments": { "topic": "Run the tests" }, "durationMs": 5,
                "outputExcerpt": "ok", "timedOut": false, "isError": false } ],
            "tokens": 100, "cost": 0.001, "model": "faux/chat-1", "durationMs": 10_000,
            "inputTokens": 40, "cacheReadTokens": 60, "cacheWriteTokens": 0, "outputTokens": 10 }));
    }
    home.activation(
        "a-p0",
        &[
            created(home, 305, P0, "Run the tests", user_signal("Run the tests")),
            ActivationEvent::Started { at: home.ago(305), guarded: false },
            said(home, 303, 1500, usage(200, 800, 50, 30, 0.01), &["start_task"]),
            started(home, 302, json!({ "instruction": "Run the tests" }), "t-1", "p-1"),
            finished(home, 301, &format!("Started the tests; {secret}"), 0.01),
        ],
    );
    home.task(TaskSpec {
        id: "t-1",
        goal: "Run the tests",
        created: 302,
        ended: Some(200),
        state: "done",
        activation: Some("a-p0"),
        pulse: "p-1",
        session: "s1",
        ..Default::default()
    });
    home.task(TaskSpec {
        id: "t-2",
        goal: "Check the flaky one",
        created: 290,
        ended: Some(250),
        state: "done",
        parent: Some("t-1"),
        pulse: "p-2",
        session: "s2",
        ..Default::default()
    });
    home.audit(&[
        home.pulse(302, "p-1", None, json!({ "kind": "userMessage", "text": "Run the tests" })),
        home.assistant(295, "p-1", "s1", usage(100, 300, 10, 20, 0.02), &[("w1", "bash", json!({ "command": "cargo test" }))]),
        home.pulse(293, "p-w1", Some("p-1"), json!({ "kind": "toolFinished", "callId": "w1", "durationMs": 1200, "isError": false })),
        home.tool_result(293, "p-1", "s1", "w1", &format!("test result: ok, {secret}"), false),
        home.record(292, "harness", "p-1", "s1", json!({ "retry": { "type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "errorMessage": "overloaded" } })),
        home.record(289, "harness", "p-1", "s1", json!({ "retry": { "type": "auto_retry_end", "attempt": 1, "success": true } })),
        home.pulse(290, "p-2", Some("p-1"), json!({ "kind": "delegated", "text": "Check the flaky one" })),
        home.assistant(270, "p-2", "s2", usage(50, 0, 0, 5, 0.005), &[]),
    ]);
    home.activation(
        "a-p1",
        &[
            created(home, 199, P1, "Task settled: Run the tests", settled("t-1")),
            ActivationEvent::Started { at: home.ago(199), guarded: false },
            said(home, 195, 1000, usage(100, 900, 0, 20, 0.004), &["stimulate_chat"]),
            ActivationEvent::StimulatedChat {
                at: home.ago(194),
                stimulus: principal::Stimulus {
                    activation: "a-p1".into(),
                    kind: "result".into(),
                    headline: "Tests pass".into(),
                    must_convey: vec!["All tests pass.".into()],
                    ..Default::default()
                },
            },
            finished(home, 193, "Accepted.", 0.004),
        ],
    );
    home.turn(json!({ "turnId": "c-2", "at": home.ago(180), "origin": "principalStimulus",
        "stimulus": { "activation": "a-p1", "kind": "result", "headline": "Tests pass", "mustConvey": ["All tests pass."] },
        "replyText": "All tests pass.", "tokens": 30, "cost": 0.0005, "model": "faux/chat-1", "durationMs": 2000,
        "inputTokens": 10, "cacheReadTokens": 90, "outputTokens": 8 }));
    home.decision(json!({ "seq": 1, "activationId": "a-p0", "at": home.ago(301), "triggerKind": "userSignal",
        "summary": "Started the tests", "tasksTouched": ["t-1"], "disposition": "tasks_touched", "cost": 0.01,
        "model": "faux/principal-1", "durationMs": 1500, "inputTokens": 200, "cacheReadTokens": 800,
        "cacheWriteTokens": 50, "outputTokens": 30 }));
    home.decision(json!({ "seq": 2, "activationId": "a-p1", "at": home.ago(193), "triggerKind": "taskSettled",
        "summary": "Accepted", "tasksTouched": ["t-1"], "stimulatedChat": true, "disposition": "stimulated_chat",
        "cost": 0.004, "model": "faux/principal-1", "durationMs": 1000, "inputTokens": 100, "cacheReadTokens": 900,
        "outputTokens": 20 }));
}

/// A ledger record with nothing special about it, begun by the pulse `pulse-<id>`.
pub fn task(id: &str, state: TaskState, parent: Option<&str>, session: &str) -> TaskRecord {
    TaskRecord {
        id: TaskId(id.into()),
        goal: format!("goal {id}"),
        prompt: "fix the build".into(),
        owner: "lucia".into(),
        origin: "tui".into(),
        parent: parent.map(|p| TaskId(p.into())),
        session_id: session.into(),
        session_path: None,
        cwd: "/tmp".into(),
        remote: None,
        pulse: Some(nypi_core::pulse::PulseId(format!("pulse-{id}"))),
        pulses: vec![nypi_core::pulse::PulseId(format!("pulse-{id}"))],
        created: "2026-11-05T10:00:00+00:00".into(),
        heartbeat_at: "2026-11-05T10:05:00+00:00".into(),
        state,
        note: "Which branch?".into(),
        pid: 0,
        attempts: 1,
        open_tools: vec![],
        interrupted_calls: vec![],
        dispatched_at: None,
        harness: None,
        session_round: None,
        dispatches: 0,
        wake: Vec::new(),
        created_schedules: Vec::new(),
        workspace: None,
        goal_id: None,
        spawned_by_activation: None,
        title: None,
        trace_id: None,
        round: 0,
        review_policy: Default::default(),
    }
}
