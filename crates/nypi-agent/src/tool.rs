//! Tool trait, tool results, and the two roles around a call (decision D129): gates, which may
//! refuse it before it runs (the Inspector's guard and approvals), and observers, which follow
//! the calls that ran (the ledger's record, the `[tN]` reference, scrubbing).

use async_trait::async_trait;
use nypi_ai::{ContentBlock, ToolCall, ToolDefinition};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::events::{AgentEvent, EventSink};
use crate::focus::Focus;

/// Whether a tool may run concurrently with the other calls of the same assistant message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    Parallel,
    Sequential,
}

/// Result (or partial result) of a tool execution.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolOutput {
    /// Model-facing content.
    pub content: Vec<ContentBlock>,
    /// Structured data for logs and UI; not sent to the model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    pub is_error: bool,
    /// Ask to end the run after this batch, without another model call (decision D113). It ends
    /// the run when every result of the batch asks to, or when one that succeeded asks to and
    /// none of the batch failed: a failed sibling keeps the run going, so the model sees it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub terminate: bool,
}

impl ToolOutput {
    pub fn text(text: impl Into<String>) -> Self {
        ToolOutput { content: vec![ContentBlock::text(text)], ..Default::default() }
    }

    pub fn error(text: impl Into<String>) -> Self {
        ToolOutput { content: vec![ContentBlock::text(text)], is_error: true, ..Default::default() }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    /// An error result for a call that was stopped because it ran over its time. `text` is what
    /// the model reads; that it ran over is a fact in `details` (`ran_over`), for whoever logs
    /// the call, so nobody looks for it in the words.
    pub fn timed_out(text: impl Into<String>) -> Self {
        ToolOutput::error(text).with_details(serde_json::json!({ "timedOut": true }))
    }

    /// Whether the call was stopped for running over its time, as `timed_out` marks it.
    pub fn ran_over(&self) -> bool {
        self.details.as_ref().and_then(|details| details.get("timedOut")).and_then(Value::as_bool).unwrap_or(false)
    }
}

/// Per-call context handed to `Tool::execute`.
#[derive(Clone)]
pub struct ToolContext {
    pub call_id: String,
    pub tool_name: String,
    pub cancel: CancellationToken,
    /// How long the tool may wait on a slow helper (an embedding) before it answers with what it
    /// has; None leaves it to the tool. Set by the harness around a call (chat's lookups,
    /// decision D114), never from the model's arguments.
    pub wait_at_most: Option<std::time::Duration>,
    /// Where the run works, when the harness set it; None for the tool's own place.
    pub focus: Option<Focus>,
    progress: Option<std::sync::Arc<dyn Fn(ToolOutput) + Send + Sync>>,
}

impl ToolContext {
    pub fn new(call_id: String, tool_name: String, cancel: CancellationToken, sink: EventSink) -> Self {
        let (id, name) = (call_id.clone(), tool_name.clone());
        Self::with_progress(
            call_id,
            tool_name,
            cancel,
            Some(std::sync::Arc::new(move |partial| {
                let _ = sink.send(AgentEvent::ToolExecutionUpdate {
                    call_id: id.clone(),
                    tool_name: name.clone(),
                    partial,
                });
            })),
        )
    }

    /// A node forwards progress directly. Fabric requests only a final result.
    pub fn with_progress(
        call_id: String,
        tool_name: String,
        cancel: CancellationToken,
        progress: Option<std::sync::Arc<dyn Fn(ToolOutput) + Send + Sync>>,
    ) -> Self {
        Self { call_id, tool_name, cancel, wait_at_most: None, focus: None, progress }
    }

    /// A routed device call can suppress progress before it crosses the node link.
    pub fn observes_progress(&self) -> bool {
        self.progress.is_some()
    }

    /// Stream a partial result when the caller observes progress.
    pub fn update(&self, partial: ToolOutput) {
        if let Some(progress) = &self.progress {
            progress(partial);
        }
    }
}

/// An executable tool.
#[async_trait]
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;

    fn execution_mode(&self) -> ExecutionMode {
        ExecutionMode::Parallel
    }

    /// Compatibility shim run before validation, for models that send near-miss argument shapes.
    fn prepare_arguments(&self, arguments: Value) -> Value {
        arguments
    }

    /// Run the tool. Return `Err` (or an output with `is_error`) on failure.
    async fn execute(&self, arguments: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput>;
}

/// Why a call was refused by a gate.
#[derive(Clone, Debug)]
pub struct Block {
    pub reason: String,
    pub terminate: bool,
}

/// Decides whether a call may run, after its arguments were validated and before anything of it
/// happens. The Inspector is one: its guard, then the approval reviewer, then the user. A gate
/// may wait on a person; an abort of the run never waits for it.
#[async_trait]
pub trait ToolGate: Send + Sync {
    /// `Some` refuses the call; `focus` is where the run works.
    async fn check(&self, call: &ToolCall, arguments: &Value, focus: Option<&Focus>) -> Option<Block>;
}

/// Follows the calls the gates let through: it hears of each before it runs and may rewrite its
/// result after (the ledger's record, the `[tN]` reference, scrubbing). It never refuses one.
#[async_trait]
pub trait ToolObserver: Send + Sync {
    /// The call is about to run.
    async fn started(&self, _call: &ToolCall, _arguments: &Value) {}

    /// The call ran; what is returned is its result from now on.
    async fn finished(&self, _call: &ToolCall, _arguments: &Value, output: ToolOutput) -> ToolOutput {
        output
    }
}
