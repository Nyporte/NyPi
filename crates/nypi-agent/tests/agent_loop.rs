//! Agent loop behavior against the faux provider.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nypi_agent::{
    Agent, AgentConfig, AgentEvent, Block, ExecutionMode, Focus, RunScope, Tool, ToolContext, ToolGate, ToolObserver,
    ToolOutput,
};
use nypi_ai::providers::faux::{FauxProvider, FauxResponse, FauxStep, faux_model};
use nypi_ai::{Message, StopReason, ThinkingLevel, ToolCall, ToolDefinition, text_of};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// Echoes `text` after sleeping `delay_ms`.
struct Echo;

#[async_trait]
impl Tool for Echo {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "echo".into(),
            description: "Echo text".into(),
            parameters: json!({
                "type": "object",
                "required": ["text"],
                "properties": { "text": { "type": "string" }, "delay_ms": { "type": "integer" } }
            }),
        }
    }

    async fn execute(&self, arguments: Value, _ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let delay = arguments["delay_ms"].as_u64().unwrap_or(0);
        tokio::time::sleep(Duration::from_millis(delay)).await;
        Ok(ToolOutput::text(arguments["text"].as_str().unwrap_or_default()))
    }
}

struct BlockAll;

#[async_trait]
impl ToolGate for BlockAll {
    async fn check(&self, _call: &ToolCall, _arguments: &Value, _focus: Option<&Focus>) -> Option<Block> {
        Some(Block { reason: "blocked by policy".into(), terminate: false })
    }
}

/// A run's scope, begun as a runtime begins it: what the agent's handle aborts.
fn scope(agent: &Agent) -> RunScope {
    RunScope { cancel: agent.handle().begin_scope(), focus: None }
}

fn agent(faux: &FauxProvider, gates: Vec<Arc<dyn ToolGate>>) -> Agent {
    agent_with(faux, gates, Vec::new())
}

fn agent_with(faux: &FauxProvider, gates: Vec<Arc<dyn ToolGate>>, observers: Vec<Arc<dyn ToolObserver>>) -> Agent {
    Agent::new(
        AgentConfig {
            model: faux_model(),
            thinking: ThinkingLevel::Off,
            system_prompt: "test".into(),
            tools: vec![Arc::new(Echo)],
            gates,
            observers,
            turn_hooks: None,
            stream_fn: faux.stream_fn(),
            api_key: None,
            tool_execution: ExecutionMode::Parallel,
            max_tokens: None,
            temperature: None,
            session_id: None,
        },
        vec![],
    )
}

fn calls(steps: Vec<(&str, Value)>) -> FauxResponse {
    FauxResponse {
        steps: steps
            .into_iter()
            .map(|(id, arguments)| FauxStep::ToolCall { id: id.into(), name: "echo".into(), arguments })
            .collect(),
        stop_reason: StopReason::ToolUse,
        error: None,
    }
}

fn tool_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some(text_of(&r.content)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn tool_round_trip_then_final_answer() {
    let faux = FauxProvider::new(vec![calls(vec![("c1", json!({ "text": "hi" }))]), FauxResponse::text("done")]);
    let mut agent = agent(&faux, vec![]);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let added = agent.prompt(vec![Message::user_text("go")], &scope(&agent), &tx).await;
    let roles: Vec<&str> = added.iter().map(Message::role).collect();
    assert_eq!(roles, ["user", "assistant", "toolResult", "assistant"]);
    assert_eq!(tool_texts(&added), ["hi"]);
    // The second request saw the tool result.
    assert_eq!(faux.requests()[1].messages.len(), 3);
    drop(tx);
    let mut kinds = Vec::new();
    while let Some(event) = rx.recv().await {
        kinds.push(match event {
            AgentEvent::AgentStart => "agent_start",
            AgentEvent::TurnStart => "turn_start",
            AgentEvent::TurnEnd { .. } => "turn_end",
            AgentEvent::AgentEnd { .. } => "agent_end",
            _ => continue,
        });
    }
    assert_eq!(kinds, ["agent_start", "turn_start", "turn_end", "turn_start", "turn_end", "agent_end"]);
}

#[tokio::test]
async fn parallel_results_keep_source_order() {
    let faux = FauxProvider::new(vec![
        calls(vec![("slow", json!({ "text": "slow", "delay_ms": 80 })), ("fast", json!({ "text": "fast" }))]),
        FauxResponse::text("ok"),
    ]);
    let mut agent = agent(&faux, vec![]);
    let (tx, _rx) = mpsc::unbounded_channel();
    let started = std::time::Instant::now();
    let added = agent.prompt(vec![Message::user_text("go")], &scope(&agent), &tx).await;
    assert_eq!(tool_texts(&added), ["slow", "fast"]);
    assert!(started.elapsed() < Duration::from_millis(500));
}

#[tokio::test]
async fn invalid_arguments_and_blocked_calls_become_error_results() {
    let faux = FauxProvider::new(vec![calls(vec![("c1", json!({}))]), FauxResponse::text("ok")]);
    let mut agent1 = agent(&faux, vec![]);
    let (tx, _rx) = mpsc::unbounded_channel();
    let added = agent1.prompt(vec![Message::user_text("go")], &scope(&agent1), &tx).await;
    assert!(tool_texts(&added)[0].contains("text: missing required property"));

    let faux = FauxProvider::new(vec![calls(vec![("c1", json!({ "text": "x" }))]), FauxResponse::text("ok")]);
    let mut agent2 = agent(&faux, vec![Arc::new(BlockAll)]);
    let added = agent2.prompt(vec![Message::user_text("go")], &scope(&agent2), &tx).await;
    assert_eq!(tool_texts(&added), ["blocked by policy"]);
}

#[tokio::test]
async fn steering_is_injected_before_the_next_request_and_follow_up_after_stop() {
    let faux = FauxProvider::new(vec![
        calls(vec![("c1", json!({ "text": "a", "delay_ms": 50 }))]),
        FauxResponse::text("after steer"),
        FauxResponse::text("after follow-up"),
    ]);
    let mut agent = agent(&faux, vec![]);
    let handle = agent.handle();
    handle.steer(Message::user_text("STEER"));
    handle.follow_up(Message::user_text("FOLLOW"));
    let (tx, _rx) = mpsc::unbounded_channel();
    let added = agent.prompt(vec![Message::user_text("go")], &scope(&agent), &tx).await;
    let users: Vec<String> = added
        .iter()
        .filter_map(|m| match m {
            Message::User(u) => Some(text_of(&u.content)),
            _ => None,
        })
        .collect();
    assert_eq!(users, ["go", "STEER", "FOLLOW"]);
    assert_eq!(faux.requests().len(), 3);
    assert!(!handle.is_running());
}

#[tokio::test]
async fn length_stop_fails_tool_calls_and_error_ends_run() {
    let mut truncated = calls(vec![("c1", json!({ "text": "x" }))]);
    truncated.stop_reason = StopReason::Length;
    let faux = FauxProvider::new(vec![truncated, FauxResponse::error("boom")]);
    let mut agent = agent(&faux, vec![]);
    let (tx, _rx) = mpsc::unbounded_channel();
    let added = agent.prompt(vec![Message::user_text("go")], &scope(&agent), &tx).await;
    assert!(tool_texts(&added)[0].contains("output token limit"));
    let Some(Message::Assistant(last)) = added.last() else { panic!() };
    assert_eq!(last.stop_reason, StopReason::Error);
    assert_eq!(last.error_message.as_deref(), Some("boom"));
}

#[tokio::test]
async fn abort_cancels_running_tools_after_the_grace_period() {
    let faux = FauxProvider::new(vec![calls(vec![("c1", json!({ "text": "x", "delay_ms": 5000 }))])]);
    let mut agent = agent(&faux, vec![]);
    let handle = agent.handle();
    let (tx, _rx) = mpsc::unbounded_channel();
    let aborter = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        handle.abort();
    });
    let started = std::time::Instant::now();
    let added = agent.prompt(vec![Message::user_text("go")], &scope(&agent), &tx).await;
    aborter.await.unwrap();
    // Echo ignores cancellation, so it is dropped after the 2 s grace period instead of running 5 s.
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(tool_texts(&added), ["Operation aborted"]);
}

/// Interrupting the tool under way stops only it: the run goes on, with the steered message
/// on its next turn, and an abort still reaches everything.
#[tokio::test]
async fn interrupting_the_running_tool_keeps_the_run_and_takes_up_the_steer() {
    let faux = FauxProvider::new(vec![
        calls(vec![("c1", json!({ "text": "x", "delay_ms": 30_000 }))]),
        FauxResponse::text("switched course"),
    ]);
    let mut agent = agent(&faux, vec![]);
    let handle = agent.handle();
    assert!(!handle.interrupt_tool(), "nothing to interrupt before a tool runs");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let steering = tokio::spawn({
        let handle = handle.clone();
        async move {
            while let Some(event) = rx.recv().await {
                if matches!(event, AgentEvent::ToolExecutionStart { .. }) {
                    handle.steer(Message::user_text("STOP WAITING"));
                    return handle.interrupt_tool();
                }
            }
            false
        }
    });
    let started = std::time::Instant::now();
    let added = agent.prompt(vec![Message::user_text("go")], &scope(&agent), &tx).await;
    assert!(steering.await.unwrap(), "a running tool was interrupted");
    assert!(started.elapsed() < Duration::from_secs(4), "took {:?}", started.elapsed());
    assert_eq!(tool_texts(&added), ["Operation aborted"]);
    let Some(Message::Assistant(last)) = added.last() else { panic!() };
    assert_eq!((last.stop_reason, last.text()), (StopReason::Stop, "switched course".to_string()));
    let second = &faux.requests()[1];
    assert!(matches!(second.messages.last(), Some(Message::User(u)) if text_of(&u.content) == "STOP WAITING"));
    assert!(!handle.interrupt_tool(), "nothing runs after the batch");
}

#[tokio::test]
async fn a_tool_added_mid_session_is_declared_as_a_change() {
    let faux = FauxProvider::new(vec![FauxResponse::text("one"), FauxResponse::text("two")]);
    let mut agent = agent(&faux, vec![]);
    agent.config.tools = vec![];
    // A transcript that declares its own (empty) tool set.
    agent.messages.push(Message::System(nypi_ai::SystemMessage { content: "test".into(), ..Default::default() }));
    let (tx, _rx) = mpsc::unbounded_channel();
    agent.prompt(vec![Message::user_text("a")], &scope(&agent), &tx).await;
    assert!(!agent.messages.iter().skip(1).any(|m| matches!(m, Message::System(_))), "no change, no message");

    agent.config.tools = vec![Arc::new(Echo)];
    let added = agent.prompt(vec![Message::user_text("b")], &scope(&agent), &tx).await;
    let Some(Message::System(update)) = added.iter().find(|m| matches!(m, Message::System(_))) else {
        panic!("a tool declaration: {added:?}")
    };
    assert_eq!(update.tools_added[0].name, "echo");
    let requests = faux.requests();
    let head = &requests[1].messages[0];
    assert!(matches!(head, Message::System(s) if s.tools_added.is_empty()), "the head is not rewritten");
    assert_eq!(nypi_ai::transcript::current_tools(&requests[1].messages)[0].name, "echo");
}

/// Holds the call named `wait` until the call named `go` has finished, as a person answering an
/// approval only after they have seen the other call's result would.
struct WaitForOther(Arc<tokio::sync::Notify>);

#[async_trait]
impl ToolGate for WaitForOther {
    async fn check(&self, call: &ToolCall, _arguments: &Value, _focus: Option<&Focus>) -> Option<Block> {
        if call.id == "wait" {
            tokio::time::timeout(Duration::from_secs(5), self.0.notified()).await.ok()?;
        }
        None
    }
}

#[async_trait]
impl ToolObserver for WaitForOther {
    async fn finished(&self, call: &ToolCall, _arguments: &Value, output: ToolOutput) -> ToolOutput {
        if call.id == "go" {
            self.0.notify_one();
        }
        output
    }
}

#[tokio::test]
async fn a_call_waiting_for_approval_holds_up_none_of_the_others() {
    let faux = FauxProvider::new(vec![
        calls(vec![("wait", json!({ "text": "pushed" })), ("go", json!({ "text": "read" }))]),
        FauxResponse::text("ok"),
    ]);
    let waiting = Arc::new(WaitForOther(Arc::default()));
    let mut agent = agent_with(&faux, vec![waiting.clone()], vec![waiting]);
    let (tx, _rx) = mpsc::unbounded_channel();
    let started = std::time::Instant::now();
    let added = agent.prompt(vec![Message::user_text("go")], &scope(&agent), &tx).await;
    // Had the second call waited for the first one's answer, the first would have timed out.
    assert_eq!(tool_texts(&added), ["pushed", "read"], "results keep the reply's order");
    assert!(started.elapsed() < Duration::from_secs(4));
}

/// Tells which folder its call was made for, as its context said.
struct Where;

#[async_trait]
impl Tool for Where {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "where".into(),
            description: "Where the run works".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }

    async fn execute(&self, _arguments: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::text(ctx.focus.map(|focus| focus.to_string()).unwrap_or_else(|| "own".into())))
    }
}

/// Keeps the focus each call was judged at.
#[derive(Default)]
struct Seen(std::sync::Mutex<Vec<Option<Focus>>>);

#[async_trait]
impl ToolGate for Seen {
    async fn check(&self, _call: &ToolCall, _arguments: &Value, focus: Option<&Focus>) -> Option<Block> {
        self.0.lock().unwrap().push(focus.cloned());
        None
    }
}

/// Where a run works reaches its gates and its tools with each call, and the next run of the same
/// agent works where it is told, never where the last one did (decision D129).
#[tokio::test]
async fn each_run_carries_its_own_focus_to_gates_and_tools() {
    let call = |id: &str| FauxResponse {
        steps: vec![FauxStep::ToolCall { id: id.into(), name: "where".into(), arguments: json!({}) }],
        stop_reason: StopReason::ToolUse,
        error: None,
    };
    let faux = FauxProvider::new(vec![call("a"), FauxResponse::text("ok"), call("b"), FauxResponse::text("ok")]);
    let seen = Arc::new(Seen::default());
    let mut agent = agent(&faux, vec![seen.clone()]);
    agent.config.tools = vec![Arc::new(Where)];
    let (tx, _rx) = mpsc::unbounded_channel();
    let site = Focus { device: Some("mini".into()), folder: "/srv/site".into() };
    let scoped = RunScope { cancel: agent.handle().begin_scope(), focus: Some(site.clone()) };
    let added = agent.prompt(vec![Message::user_text("one")], &scoped, &tx).await;
    assert_eq!(tool_texts(&added), ["/srv/site on mini"]);
    let added = agent.prompt(vec![Message::user_text("two")], &scope(&agent), &tx).await;
    assert_eq!(tool_texts(&added), ["own"]);
    assert_eq!(*seen.0.lock().unwrap(), [Some(site), None]);
}

/// Calls open at once share one token: `interrupt_tool` stops them all, and a second call that
/// starts while one runs never replaces the first's (decision D129).
#[test]
fn calls_open_at_once_share_one_token() {
    let handle = nypi_agent::AgentHandle::default();
    let scope = handle.begin_scope();
    let first = handle.begin_tools(&scope);
    let second = handle.begin_tools(&scope);
    assert!(handle.interrupt_tool());
    assert!(first.is_cancelled() && second.is_cancelled());
    assert!(!scope.is_cancelled(), "the run goes on");
    handle.end_tools();
    assert!(!handle.interrupt_tool());
    let third = handle.begin_tools(&scope);
    handle.abort();
    assert!(third.is_cancelled(), "an abort reaches the calls");
}

/// Hands its call's token out, then waits until it is cancelled.
struct Hold(tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<tokio_util::sync::CancellationToken>>>);

#[async_trait]
impl Tool for Hold {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "hold".into(),
            description: "Wait until cancelled".into(),
            parameters: json!({ "type": "object", "properties": {} }),
        }
    }

    async fn execute(&self, _arguments: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        if let Some(tx) = self.0.lock().await.take() {
            let _ = tx.send(ctx.cancel.clone());
        }
        ctx.cancel.cancelled().await;
        Ok(ToolOutput::text("stopped"))
    }
}

/// A run whose future is dropped mid-call (its caller gave up on it) leaves no run marked as
/// under way and no tool batch open, cancels the calls it started, and the next run goes on.
#[tokio::test]
async fn dropping_a_run_mid_call_leaves_no_stale_state() {
    let faux = FauxProvider::new(vec![
        FauxResponse {
            steps: vec![FauxStep::ToolCall { id: "c1".into(), name: "hold".into(), arguments: json!({}) }],
            stop_reason: StopReason::ToolUse,
            error: None,
        },
        FauxResponse::text("second run"),
    ]);
    let (token_tx, token_rx) = tokio::sync::oneshot::channel();
    let mut agent = agent(&faux, vec![]);
    agent.config.tools = vec![Arc::new(Hold(tokio::sync::Mutex::new(Some(token_tx))))];
    let handle = agent.handle();
    let (tx, _rx) = mpsc::unbounded_channel();
    let run_scope = scope(&agent);
    let call_token = {
        let run = agent.prompt(vec![Message::user_text("go")], &run_scope, &tx);
        tokio::pin!(run);
        tokio::select! {
            _ = &mut run => panic!("the held call never ends by itself"),
            token = token_rx => token.unwrap(),
        }
    };
    assert!(call_token.is_cancelled(), "the dropped run's calls are told to stop");
    assert!(!handle.is_running(), "no run is under way after the drop");
    assert!(!handle.interrupt_tool(), "no tool batch is left open");
    assert!(!run_scope.cancel.is_cancelled(), "only the batch was cancelled, not the scope");

    let added = agent.prompt(vec![Message::user_text("again")], &scope(&agent), &tx).await;
    let Some(Message::Assistant(last)) = added.last() else { panic!() };
    assert_eq!(last.text(), "second run");
    assert!(!handle.is_running());
}

/// Stops the run while its next turn is being prepared.
struct StopWhilePreparing(nypi_agent::AgentHandle);

#[async_trait]
impl nypi_agent::TurnHooks for StopWhilePreparing {
    async fn before_next_turn(
        &self,
        _config: &AgentConfig,
        _messages: &[Message],
        _cancel: &tokio_util::sync::CancellationToken,
    ) -> nypi_agent::TurnUpdate {
        self.0.abort();
        nypi_agent::TurnUpdate { messages: vec![Message::user_text("a section changed")], ..Default::default() }
    }
}

/// A stop during the preparation of the next turn begins no request, and what the user had
/// steered meanwhile is still in the queue for whoever stopped the run.
#[tokio::test]
async fn a_stop_while_the_next_turn_is_prepared_sends_nothing_and_loses_no_message() {
    let faux = FauxProvider::new(vec![calls(vec![("c1", json!({ "text": "a" }))]), FauxResponse::text("never")]);
    let mut agent = agent(&faux, vec![]);
    let handle = agent.handle();
    agent.config.turn_hooks = Some(Arc::new(StopWhilePreparing(handle.clone())));
    handle.steer(Message::user_text("first"));
    handle.steer(Message::user_text("second"));
    handle.steer(Message::user_text("third"));
    let (tx, _rx) = mpsc::unbounded_channel();
    let added = agent.prompt(vec![Message::user_text("go")], &scope(&agent), &tx).await;
    assert_eq!(faux.requests().len(), 1);
    assert!(matches!(added.last(), Some(Message::Assistant(reply)) if reply.stop_reason == StopReason::Aborted));
    let left: Vec<String> = handle
        .take_queued()
        .iter()
        .map(|message| match message {
            Message::User(user) => text_of(&user.content),
            other => other.role().to_string(),
        })
        .collect();
    assert_eq!(left, ["second", "third"], "in their order; the first went with the first request");
}

/// A run stopped while its tools were running ends as a stopped one, not on their call.
#[tokio::test]
async fn a_stop_during_the_tools_ends_the_run_as_stopped() {
    let faux = FauxProvider::new(vec![calls(vec![("c1", json!({ "text": "x", "delay_ms": 20 }))])]);
    let mut agent = agent(&faux, vec![]);
    let handle = agent.handle();
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if matches!(event, AgentEvent::ToolExecutionStart { .. }) {
                handle.abort();
            }
        }
    });
    let added = agent.prompt(vec![Message::user_text("go")], &scope(&agent), &tx).await;
    assert!(matches!(added.last(), Some(Message::Assistant(reply)) if reply.stop_reason == StopReason::Aborted));
    assert_eq!(faux.requests().len(), 1);
}
