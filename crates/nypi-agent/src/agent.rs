//! The agent turn loop (port of Pi's agent-loop.ts) and the handle used to steer, queue
//! follow-ups, interrupt the tool calls under way, and abort while a run is in progress. The
//! loop is NyPi's own model's alone; a loop run elsewhere (an ACP coding agent) drives the same
//! handle and reports the same events from `nypi-core` (decision D129).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use nypi_ai::{
    AssistantMessage, Context, Message, Model, StopReason, StreamEvent, StreamFn, StreamOptions, ThinkingLevel,
    ToolCall, ToolResultMessage, now_ms,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::events::{AgentEvent, EventSink};
use crate::focus::Focus;
use crate::tool::{ExecutionMode, Tool, ToolContext, ToolGate, ToolObserver, ToolOutput};
use crate::validate::validate_arguments;

/// Everything that shapes a provider request and tool execution.
#[derive(Clone)]
pub struct AgentConfig {
    pub model: Model,
    pub thinking: ThinkingLevel,
    pub system_prompt: String,
    pub tools: Vec<Arc<dyn Tool>>,
    /// Judge each call before it runs, in order; the first refusal stands (decision D129).
    pub gates: Vec<Arc<dyn ToolGate>>,
    /// Follow each call the gates let through, in order: the first sees the result first.
    pub observers: Vec<Arc<dyn ToolObserver>>,
    /// Prepares each turn after the first (compaction mid-run).
    pub turn_hooks: Option<Arc<dyn TurnHooks>>,
    pub stream_fn: StreamFn,
    pub api_key: Option<String>,
    pub tool_execution: ExecutionMode,
    pub max_tokens: Option<u64>,
    pub temperature: Option<f64>,
    pub session_id: Option<String>,
}

/// What a turn hook changes before the next request (Pi's `AgentLoopTurnUpdate`).
#[derive(Debug, Default)]
pub struct TurnUpdate {
    /// A transcript to continue with in place of the current one, such as a compacted one.
    pub transcript: Option<Vec<Message>>,
    /// Messages added to the run before queued ones, such as a system prompt update.
    pub messages: Vec<Message>,
}

/// Runs between turns, before the next request (Pi's `prepareNextTurn`).
#[async_trait::async_trait]
pub trait TurnHooks: Send + Sync {
    /// What to change before the next turn; `cancel` is the run's abort.
    async fn before_next_turn(
        &self,
        config: &AgentConfig,
        messages: &[Message],
        cancel: &CancellationToken,
    ) -> TurnUpdate;
}

/// How many queued messages one drain point takes, named as in Pi's settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueueMode {
    All,
    #[default]
    OneAtATime,
}

/// Thread-safe FIFO of user messages waiting for a drain point.
#[derive(Clone, Default)]
pub struct MessageQueue {
    ready: Arc<tokio::sync::Notify>,
    inner: Arc<Mutex<VecDeque<Message>>>,
    /// Shared by every clone, so a front end can change it while a run drains the queue.
    mode: Arc<Mutex<QueueMode>>,
}

impl MessageQueue {
    pub fn new(mode: QueueMode) -> Self {
        MessageQueue { ready: Arc::default(), inner: Arc::default(), mode: Arc::new(Mutex::new(mode)) }
    }

    pub fn mode(&self) -> QueueMode {
        *self.mode.lock().unwrap()
    }

    pub fn set_mode(&self, mode: QueueMode) {
        *self.mode.lock().unwrap() = mode;
    }

    pub fn push(&self, message: Message) {
        self.inner.lock().unwrap().push_back(message);
        self.ready.notify_one();
    }

    /// Put back what a drain took and the run did not get to, before whatever came since.
    pub fn put_back(&self, messages: Vec<Message>) {
        let mut queue = self.inner.lock().unwrap();
        for message in messages.into_iter().rev() {
            queue.push_front(message);
        }
        self.ready.notify_one();
    }

    /// Wait for steering without periodically waking an idle driver. The consumer drains it.
    pub async fn ready(&self) {
        while self.is_empty() {
            self.ready.notified().await;
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Take the messages this drain point is allowed to inject.
    pub fn drain(&self) -> Vec<Message> {
        let mode = self.mode();
        let mut queue = self.inner.lock().unwrap();
        match mode {
            QueueMode::All => queue.drain(..).collect(),
            QueueMode::OneAtATime => queue.pop_front().into_iter().collect(),
        }
    }

    pub fn take_all(&self) -> Vec<Message> {
        self.inner.lock().unwrap().drain(..).collect()
    }
}

/// What one run works within (decision D129): its abort scope, begun by whoever prepares the
/// run (`AgentHandle::begin_scope`) and kept from that preparation (a compaction) through every
/// request and retry of it, and where it works, which every tool call and gate of it is told.
#[derive(Clone, Debug, Default)]
pub struct RunScope {
    pub cancel: CancellationToken,
    pub focus: Option<Focus>,
}

/// Cloneable control surface for a running agent: the in-process loop's, or that of a loop run
/// elsewhere (an ACP coding agent, decision D109), which drives the same handle.
#[derive(Clone)]
pub struct AgentHandle {
    pub steering: MessageQueue,
    pub follow_up: MessageQueue,
    /// The abort scope of the run under way or being prepared.
    cancel: Arc<Mutex<CancellationToken>>,
    /// The tool calls being carried out now: a child of the run's scope, so an abort stops them
    /// too, while stopping them alone leaves the run going. One for all the calls open at once.
    tool_batch: Arc<Mutex<Option<CancellationToken>>>,
    running: Arc<AtomicBool>,
}

impl Default for AgentHandle {
    fn default() -> Self {
        AgentHandle {
            steering: MessageQueue::new(QueueMode::OneAtATime),
            follow_up: MessageQueue::new(QueueMode::OneAtATime),
            cancel: Arc::new(Mutex::new(CancellationToken::new())),
            tool_batch: Arc::default(),
            running: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl AgentHandle {
    /// Inject `message` after the current turn's tool calls finish.
    pub fn steer(&self, message: Message) {
        self.steering.push(message);
    }

    /// Process `message` once the agent would otherwise stop.
    pub fn follow_up(&self, message: Message) {
        self.follow_up.push(message);
    }

    /// Cancel the scope under way: the request, the tools, and whatever prepares or follows them.
    pub fn abort(&self) {
        self.cancel.lock().unwrap().cancel();
    }

    /// Begin a new abort scope, for a run and what prepares it, or for a job between runs (a
    /// compaction, the user's own command): what `abort` cancels from now on.
    pub fn begin_scope(&self) -> CancellationToken {
        self.use_scope(CancellationToken::new())
    }

    /// Install the token reserved at worker admission, including a cancellation while queued.
    pub fn use_scope(&self, token: CancellationToken) -> CancellationToken {
        *self.cancel.lock().unwrap() = token.clone();
        token
    }

    /// The current abort scope, already cancelled when the user aborted since it began.
    pub fn scope(&self) -> CancellationToken {
        self.cancel.lock().unwrap().clone()
    }

    /// The token the tool calls carried out now run under: the open one when calls are already
    /// running, else a new child of `scope`. Ended with `end_tools`.
    pub fn begin_tools(&self, scope: &CancellationToken) -> CancellationToken {
        let mut batch = self.tool_batch.lock().unwrap();
        match batch.as_ref() {
            Some(open) if !open.is_cancelled() => open.clone(),
            _ => {
                let token = scope.child_token();
                *batch = Some(token.clone());
                token
            }
        }
    }

    /// No tool call is running any more.
    pub fn end_tools(&self) {
        *self.tool_batch.lock().unwrap() = None;
    }

    /// Stop only the tool calls being carried out now; the run goes on with their (aborted)
    /// results and takes up what was steered meanwhile on its next turn. False when no tool
    /// call was running.
    pub fn interrupt_tool(&self) -> bool {
        match self.tool_batch.lock().unwrap().as_ref() {
            Some(batch) if !batch.is_cancelled() => {
                batch.cancel();
                true
            }
            _ => false,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Say whether a run is under way, for a loop that drives this handle itself.
    pub fn set_running(&self, running: bool) {
        self.running.store(running, Ordering::SeqCst);
    }

    /// Remove and return every queued message (used to hand them back after an abort).
    pub fn take_queued(&self) -> Vec<Message> {
        let mut all = self.steering.take_all();
        all.extend(self.follow_up.take_all());
        all
    }
}

/// Clears the handle's `running` flag when a run ends, however it ends (dropped included).
struct RunningGuard(AgentHandle);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.set_running(false);
    }
}

/// Ends the tool batch a turn opened, however the turn ends. When the turn's future is dropped
/// before its calls settled, the batch is cancelled too, so what the calls started (a spawned
/// command, a node's call) is told to stop instead of running on under a token nobody holds.
struct ToolBatchGuard {
    handle: AgentHandle,
    batch: CancellationToken,
    settled: bool,
}

impl ToolBatchGuard {
    fn settle(mut self) {
        self.settled = true;
    }
}

impl Drop for ToolBatchGuard {
    fn drop(&mut self) {
        if !self.settled {
            self.batch.cancel();
        }
        self.handle.end_tools();
    }
}

/// The in-process turn loop: a model's requests and the tool calls of its replies.
pub struct Agent {
    pub config: AgentConfig,
    /// Conversation transcript sent to the model.
    pub messages: Vec<Message>,
    handle: AgentHandle,
}

impl Agent {
    pub fn new(config: AgentConfig, messages: Vec<Message>) -> Self {
        Agent { config, messages, handle: AgentHandle::default() }
    }

    pub fn handle(&self) -> AgentHandle {
        self.handle.clone()
    }

    /// Run with new prompt messages within `scope`. Returns every message this run added.
    pub async fn prompt(&mut self, prompts: Vec<Message>, scope: &RunScope, sink: &EventSink) -> Vec<Message> {
        self.run(prompts, scope, sink).await
    }

    /// Run from the current transcript (for retries). The last message must not be an assistant message.
    pub async fn continue_run(&mut self, scope: &RunScope, sink: &EventSink) -> Vec<Message> {
        self.run(Vec::new(), scope, sink).await
    }

    async fn run(&mut self, prompts: Vec<Message>, scope: &RunScope, sink: &EventSink) -> Vec<Message> {
        self.handle.set_running(true);
        // Dropping this future mid-run (its caller cancelled) must not leave the handle saying a
        // run is under way: a later run, an abort, or a steer would read a stale flag.
        let _running = RunningGuard(self.handle.clone());
        let mut new_messages = Vec::new();
        emit(sink, AgentEvent::AgentStart);
        emit(sink, AgentEvent::TurnStart);
        for message in prompts {
            self.append(message, &mut new_messages, sink);
        }
        self.run_loop(&mut new_messages, scope, sink).await;
        drop(_running);
        emit(sink, AgentEvent::AgentEnd { new_messages: new_messages.clone() });
        new_messages
    }

    async fn run_loop(&mut self, new_messages: &mut Vec<Message>, scope: &RunScope, sink: &EventSink) {
        let cancel = &scope.cancel;
        // The user may have typed while the run was being set up.
        let mut pending = self.handle.steering.drain();
        let mut first_turn = true;
        loop {
            let mut has_more_tool_calls = true;
            while has_more_tool_calls || !pending.is_empty() {
                if !first_turn {
                    let update = match self.config.turn_hooks.clone() {
                        Some(hooks) => hooks.before_next_turn(&self.config, &self.messages, cancel).await,
                        None => TurnUpdate::default(),
                    };
                    if let Some(transcript) = update.transcript {
                        self.messages = transcript;
                    }
                    // Stopped while it was being prepared: no turn is taken, and what the user had
                    // typed goes back to the queue, where whoever stopped the run takes it from
                    // (`take_queued`), rather than into a turn that never was.
                    if cancel.is_cancelled() {
                        self.handle.steering.put_back(pending);
                        return self.end_stopped(new_messages, sink);
                    }
                    // Preparing can take a while (compaction): pick up what the user typed meanwhile.
                    if pending.is_empty() {
                        pending = self.handle.steering.drain();
                    }
                    pending.splice(0..0, update.messages);
                    emit(sink, AgentEvent::TurnStart);
                }
                first_turn = false;
                for message in pending.drain(..) {
                    self.append(message, new_messages, sink);
                }

                self.declare_tool_changes(new_messages, sink);
                let assistant = self.stream_response(cancel, sink).await;
                self.messages.push(Message::Assistant(assistant.clone()));
                new_messages.push(Message::Assistant(assistant.clone()));
                if matches!(assistant.stop_reason, StopReason::Error | StopReason::Aborted) {
                    emit(sink, AgentEvent::TurnEnd { message: assistant, tool_results: vec![] });
                    return;
                }

                let calls = assistant.tool_calls();
                let mut tool_results = Vec::new();
                has_more_tool_calls = false;
                if !calls.is_empty() {
                    let (results, terminate) = if assistant.stop_reason == StopReason::Length {
                        (self.fail_truncated_calls(&calls, sink), false)
                    } else {
                        let batch = self.handle.begin_tools(cancel);
                        let guard =
                            ToolBatchGuard { handle: self.handle.clone(), batch: batch.clone(), settled: false };
                        let batch = RunScope { cancel: batch, focus: scope.focus.clone() };
                        let executed = self.execute_tool_calls(&calls, &batch, sink).await;
                        guard.settle();
                        executed
                    };
                    has_more_tool_calls = !terminate;
                    for result in results {
                        self.messages.push(Message::ToolResult(result.clone()));
                        new_messages.push(Message::ToolResult(result.clone()));
                        tool_results.push(result);
                    }
                }
                emit(sink, AgentEvent::TurnEnd { message: assistant, tool_results });
                if cancel.is_cancelled() {
                    return self.end_stopped(new_messages, sink);
                }
                pending = self.handle.steering.drain();
            }
            let follow_ups = self.handle.follow_up.drain();
            if follow_ups.is_empty() {
                return;
            }
            pending = follow_ups;
        }
    }

    /// End a run stopped between two requests with the aborted reply a request would have ended
    /// with (as Pi's loop does): it is what everything after the run knows a stop by, and a run
    /// left on its tool calls' reply would be read as one that finished (decision D134).
    fn end_stopped(&mut self, new_messages: &mut Vec<Message>, sink: &EventSink) {
        emit(sink, AgentEvent::TurnStart);
        let model = &self.config.model;
        let reply = AssistantMessage::empty(model.api.as_str(), &model.provider, &model.id);
        let reply = finish_without_stream(reply, StopReason::Aborted, "Request aborted", sink);
        self.messages.push(Message::Assistant(reply.clone()));
        new_messages.push(Message::Assistant(reply.clone()));
        emit(sink, AgentEvent::TurnEnd { message: reply, tool_results: vec![] });
    }

    /// Declare tool set changes to the model, as Pi's agent loop does: when the transcript carries
    /// its own tools (a leading system message), the difference between what it declares and
    /// what can run now becomes a system message, so replay always yields the current tools and
    /// the request's head stays unchanged (decision D40).
    fn declare_tool_changes(&mut self, new_messages: &mut Vec<Message>, sink: &EventSink) {
        if !nypi_ai::transcript::has_leading_system(&self.messages) {
            return;
        }
        let declared = nypi_ai::transcript::current_tools(&self.messages);
        let runnable: Vec<_> = self.config.tools.iter().map(|t| t.definition()).collect();
        let (tools_added, tools_removed) = nypi_ai::transcript::tool_changes(&declared, &runnable);
        if tools_added.is_empty() && tools_removed.is_empty() {
            return;
        }
        let update =
            nypi_ai::SystemMessage { tools_added, tools_removed, timestamp: nypi_ai::now_ms(), ..Default::default() };
        self.append(Message::System(update), new_messages, sink);
    }

    fn append(&mut self, message: Message, new_messages: &mut Vec<Message>, sink: &EventSink) {
        emit(sink, AgentEvent::MessageStart { message: message.clone() });
        emit(sink, AgentEvent::MessageEnd { message: message.clone() });
        self.messages.push(message.clone());
        new_messages.push(message);
    }

    async fn stream_response(&self, cancel: &CancellationToken, sink: &EventSink) -> AssistantMessage {
        let model = &self.config.model;
        let partial = AssistantMessage::empty(model.api.as_str(), &model.provider, &model.id);
        if cancel.is_cancelled() {
            return finish_without_stream(partial, StopReason::Aborted, "Request aborted", sink);
        }
        let ctx = Context {
            system_prompt: self.config.system_prompt.clone(),
            messages: self.messages.clone(),
            tools: self.config.tools.iter().map(|t| t.definition()).collect(),
        };
        let opts = StreamOptions {
            api_key: self.config.api_key.clone(),
            max_tokens: self.config.max_tokens,
            temperature: self.config.temperature,
            thinking: self.config.thinking,
            cancel: cancel.clone(),
            session_id: self.config.session_id.clone(),
        };
        let mut events = (self.config.stream_fn)(model, &ctx, &opts);
        let mut started = false;
        while let Some(event) = events.recv().await {
            match event {
                StreamEvent::Start => {
                    started = true;
                    emit(sink, AgentEvent::MessageStart { message: Message::Assistant(partial.clone()) });
                }
                StreamEvent::Done { message } => {
                    if !started {
                        emit(sink, AgentEvent::MessageStart { message: Message::Assistant(partial.clone()) });
                    }
                    emit(sink, AgentEvent::MessageEnd { message: Message::Assistant(message.clone()) });
                    return message;
                }
                other => emit(sink, AgentEvent::MessageUpdate { event: other }),
            }
        }
        finish_without_stream(partial, StopReason::Error, "Provider stream closed without a final message", sink)
    }

    /// A `length` stop may have cut tool arguments short, so none of the calls are safe to run.
    fn fail_truncated_calls(&self, calls: &[ToolCall], sink: &EventSink) -> Vec<ToolResultMessage> {
        calls
            .iter()
            .map(|call| {
                emit_start(call, sink);
                let output = ToolOutput::error(format!(
                    "Tool call \"{}\" was not executed: the response hit the output token limit, so its arguments may be truncated. Re-issue the tool call with complete arguments.",
                    call.name
                ));
                emit_end(call, &output, None, sink);
                let result = tool_result_message(call, output, None);
                emit_message(&result, sink);
                result
            })
            .collect()
    }

    /// Execute one assistant message's tool calls within `batch` (the tool calls' own scope).
    /// Returns results in source order and whether the run ends here (`batch_terminates`).
    async fn execute_tool_calls(
        &self,
        calls: &[ToolCall],
        batch: &RunScope,
        sink: &EventSink,
    ) -> (Vec<ToolResultMessage>, bool) {
        let cancel = &batch.cancel;
        let sequential = self.config.tool_execution == ExecutionMode::Sequential
            || calls.iter().any(|call| {
                self.config.find_tool(&call.name).is_some_and(|t| t.execution_mode() == ExecutionMode::Sequential)
            });
        let run = |call: &ToolCall| {
            let call = call.clone();
            async move {
                match self.config.prepare(&call, batch).await {
                    Prepared::Immediate(output) => {
                        emit_end(&call, &output, None, sink);
                        (call, output, None)
                    }
                    Prepared::Ready { tool, arguments } => {
                        let observers = self.config.observers.clone();
                        run_prepared(tool, arguments, call, observers, batch.clone(), sink.clone()).await
                    }
                }
            }
        };
        let mut outcomes: Vec<(ToolCall, ToolOutput, Option<u64>)> = Vec::new();
        if sequential {
            for call in calls {
                emit_start(call, sink);
                outcomes.push(run(call).await);
                if cancel.is_cancelled() {
                    // Every call of the reply gets its result, as in the parallel branch: the
                    // ones not reached were aborted.
                    for call in &calls[outcomes.len()..] {
                        emit_start(call, sink);
                        let output = ToolOutput::error("Operation aborted");
                        emit_end(call, &output, None, sink);
                        outcomes.push((call.clone(), output, None));
                    }
                    break;
                }
            }
        } else {
            // Each call is prepared and run on its own, side by side: a call whose gate waits for
            // the user's approval holds up nothing but itself.
            for call in calls {
                emit_start(call, sink);
            }
            outcomes = futures::future::join_all(calls.iter().map(run)).await;
        }
        let terminate = batch_terminates(outcomes.iter().map(|(_, output, _)| output));
        let results = outcomes
            .into_iter()
            .map(|(call, output, duration)| {
                let result = tool_result_message(&call, output, duration);
                emit_message(&result, sink);
                result
            })
            .collect();
        (results, terminate)
    }
}

impl AgentConfig {
    /// Carry out one call of these tools for a loop run elsewhere (an ACP agent that reaches them
    /// over MCP): prepared, validated, judged by the gates, and followed by the observers exactly as
    /// a call of the in-process loop's. The events are the caller's to report.
    pub async fn carry_out(&self, call: &ToolCall, scope: &RunScope) -> ToolOutput {
        let (unheard, _) = tokio::sync::mpsc::unbounded_channel();
        match self.prepare(call, scope).await {
            Prepared::Immediate(output) => output,
            Prepared::Ready { tool, arguments } => {
                let observers = self.observers.clone();
                run_prepared(tool, arguments, call.clone(), observers, scope.clone(), unheard).await.1
            }
        }
    }

    fn find_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.iter().find(|t| t.definition().name == name).cloned()
    }

    /// Resolve the tool, validate arguments, and ask the gates.
    async fn prepare(&self, call: &ToolCall, batch: &RunScope) -> Prepared {
        let cancel = &batch.cancel;
        let Some(tool) = self.find_tool(&call.name) else {
            return Prepared::Immediate(ToolOutput::error(format!("Tool {} not found", call.name)));
        };
        if let Some(error) = &call.arguments_error {
            return Prepared::Immediate(ToolOutput::error(error.clone()));
        }
        let mut arguments = tool.prepare_arguments(call.arguments.clone());
        if let Err(error) = validate_arguments(&tool.definition().parameters, &mut arguments) {
            return Prepared::Immediate(ToolOutput::error(error));
        }
        for gate in &self.gates {
            // A gate may wait on a person (approval), so an abort must not wait for it.
            let verdict = tokio::select! {
                verdict = gate.check(call, &arguments, batch.focus.as_ref()) => verdict,
                _ = cancel.cancelled() => return Prepared::Immediate(ToolOutput::error("Operation aborted")),
            };
            if let Some(block) = verdict {
                let mut output = ToolOutput::error(block.reason);
                output.terminate = block.terminate;
                return Prepared::Immediate(output);
            }
        }
        if cancel.is_cancelled() {
            return Prepared::Immediate(ToolOutput::error("Operation aborted"));
        }
        Prepared::Ready { tool, arguments }
    }
}

enum Prepared {
    Immediate(ToolOutput),
    Ready { tool: Arc<dyn Tool>, arguments: Value },
}

const ABORT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

async fn run_prepared(
    tool: Arc<dyn Tool>,
    arguments: Value,
    call: ToolCall,
    observers: Vec<Arc<dyn ToolObserver>>,
    batch: RunScope,
    sink: EventSink,
) -> (ToolCall, ToolOutput, Option<u64>) {
    for observer in &observers {
        observer.started(&call, &arguments).await;
    }
    let cancel = batch.cancel;
    let started = Instant::now();
    let mut ctx = ToolContext::new(call.id.clone(), call.name.clone(), cancel.clone(), sink.clone());
    ctx.focus = batch.focus;
    let into_output = |result: anyhow::Result<ToolOutput>| match result {
        Ok(output) => output,
        Err(error) => ToolOutput::error(format!("{error:#}")),
    };
    let execution = tool.execute(arguments.clone(), ctx);
    tokio::pin!(execution);
    let mut output = tokio::select! {
        result = &mut execution => into_output(result),
        // Tools get a grace period to clean up (kill processes) before being dropped.
        _ = cancel.cancelled() => match tokio::time::timeout(ABORT_GRACE, &mut execution).await {
            Ok(result) => into_output(result),
            Err(_) => ToolOutput::error("Operation aborted"),
        },
    };
    let duration = started.elapsed().as_millis() as u64;
    for observer in &observers {
        output = observer.finished(&call, &arguments, output).await;
    }
    emit_end(&call, &output, Some(duration), &sink);
    (call, output, Some(duration))
}

fn finish_without_stream(
    mut message: AssistantMessage,
    stop_reason: StopReason,
    error: &str,
    sink: &EventSink,
) -> AssistantMessage {
    message.stop_reason = stop_reason;
    message.error_message = Some(error.to_string());
    emit(sink, AgentEvent::MessageStart { message: Message::Assistant(message.clone()) });
    emit(sink, AgentEvent::MessageEnd { message: Message::Assistant(message.clone()) });
    message
}

/// Whether a batch of tool results ends the run without another model call: when every result
/// asks to (a hook's block that terminates is an error and still ends it), or when one that
/// succeeded asks to and none of the batch failed (decision D113). A failed sibling keeps the run
/// going, so the model can see the failure and recover.
fn batch_terminates<'a>(outputs: impl Iterator<Item = &'a ToolOutput> + Clone) -> bool {
    let mut outputs = outputs.peekable();
    if outputs.peek().is_none() {
        return false;
    }
    let all = outputs.clone().all(|output| output.terminate);
    let clean = outputs.clone().all(|output| !output.is_error);
    all || (clean && outputs.any(|output| output.terminate))
}

fn tool_result_message(call: &ToolCall, output: ToolOutput, duration_ms: Option<u64>) -> ToolResultMessage {
    ToolResultMessage {
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        content: output.content,
        details: output.details,
        is_error: output.is_error,
        timestamp: now_ms(),
        duration_ms,
    }
}

fn emit(sink: &EventSink, event: AgentEvent) {
    let _ = sink.send(event);
}

fn emit_start(call: &ToolCall, sink: &EventSink) {
    emit(
        sink,
        AgentEvent::ToolExecutionStart {
            call_id: call.id.clone(),
            tool_name: call.name.clone(),
            arguments: call.arguments.clone(),
        },
    );
}

fn emit_end(call: &ToolCall, output: &ToolOutput, duration_ms: Option<u64>, sink: &EventSink) {
    emit(
        sink,
        AgentEvent::ToolExecutionEnd {
            call_id: call.id.clone(),
            tool_name: call.name.clone(),
            output: output.clone(),
            duration_ms,
        },
    );
}

fn emit_message(result: &ToolResultMessage, sink: &EventSink) {
    let message = Message::ToolResult(result.clone());
    emit(sink, AgentEvent::MessageStart { message: message.clone() });
    emit(sink, AgentEvent::MessageEnd { message });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(is_error: bool, terminate: bool) -> ToolOutput {
        let mut output = if is_error { ToolOutput::error("failed") } else { ToolOutput::text("ok") };
        output.terminate = terminate;
        output
    }

    #[test]
    fn a_batch_ends_the_run_only_when_nothing_in_it_failed() {
        let ends = |batch: &[ToolOutput]| batch_terminates(batch.iter());
        assert!(!ends(&[]));
        assert!(!ends(&[output(false, false)]));
        assert!(ends(&[output(false, true)]));
        assert!(ends(&[output(false, false), output(false, true)]), "a write, then the end");
        assert!(!ends(&[output(true, false), output(false, true)]), "a failed sibling keeps it going");
        assert!(ends(&[output(true, true)]), "a hook's terminating block still ends it");
        assert!(ends(&[output(true, true), output(false, true)]));
        assert!(!ends(&[output(true, true), output(false, false)]));
    }
}
