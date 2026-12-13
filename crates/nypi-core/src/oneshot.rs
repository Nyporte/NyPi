//! One tool-free model call that answers with JSON (reflection, portrait, Thinking): the reply
//! text, or the provider's error, never a panic. Transient errors are retried (decision D43).

use anyhow::bail;
use nypi_ai::retry::{RetryPolicy, retry_assistant_call};
use nypi_ai::{Context, Message, Model, StopReason, StreamFn, StreamOptions, ThinkingLevel};
use tokio_util::sync::CancellationToken;

/// Model calls outside the three execution planes that use a configured provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelService {
    Reflection,
    Portrait,
    Observer,
    Guardian,
    Compaction,
}

impl ModelService {
    /// Names used in the runtime's economics inspection.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Reflection => "Reflection",
            Self::Portrait => "Portrait",
            Self::Observer => "Thinking Observer",
            Self::Guardian => "Guardian",
            Self::Compaction => "Compaction",
        }
    }
}

/// One provider request, optionally metered by the runtime that initiated it. Direct library
/// callers can still provide a stream alone. The retry policy invokes this once per attempt.
pub struct ModelCall<'a> {
    stream: &'a StreamFn,
    meter: Option<crate::inspector::ServiceMeter<'a>>,
    permitted: Option<&'a (dyn Fn() -> bool + Sync)>,
}

impl<'a> From<&'a StreamFn> for ModelCall<'a> {
    fn from(stream: &'a StreamFn) -> Self {
        Self { stream, meter: None, permitted: None }
    }
}

impl<'a> ModelCall<'a> {
    pub(crate) fn with_meter(stream: &'a StreamFn, meter: Option<crate::inspector::ServiceMeter<'a>>) -> Self {
        Self { stream, meter, permitted: None }
    }

    /// Check the initiating role's current authority immediately before each provider submission.
    pub(crate) fn while_permitted(mut self, allow: &'a (dyn Fn() -> bool + Sync)) -> Self {
        self.permitted = Some(allow);
        self
    }

    /// Record just the provider identity, usage and outcome, including a failed response.
    pub(crate) async fn attempt(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> nypi_ai::AssistantMessage {
        if self.permitted.is_some_and(|allow| !allow()) {
            // The retry authority receives a terminal local result. No provider received a call.
            return nypi_ai::AssistantMessage {
                stop_reason: StopReason::Error,
                error_message: Some("permission for this model request was withdrawn".into()),
                ..nypi_ai::AssistantMessage::empty(model.api.as_str(), &model.provider, &model.id)
            };
        }
        let start = std::time::Instant::now();
        let reply = nypi_ai::complete(self.stream, model, context, options).await;
        if let Some(meter) = &self.meter {
            meter.received(model, &reply, start.elapsed());
        }
        reply
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn complete<'a>(
    model: &Model,
    stream_fn: impl Into<ModelCall<'a>>,
    api_key: Option<String>,
    system_prompt: &str,
    prompt: String,
    thinking: ThinkingLevel,
    retry: &RetryPolicy,
    cancel: CancellationToken,
) -> anyhow::Result<String> {
    let ctx =
        Context { system_prompt: system_prompt.into(), messages: vec![Message::user_text(prompt)], tools: vec![] };
    let opts = StreamOptions {
        api_key,
        // Reasoning tokens count against the limit, so a thinking call gets more room.
        max_tokens: Some(if thinking == ThinkingLevel::Off { 2000 } else { 16_000 }.min(model.max_tokens.max(1024))),
        thinking,
        cancel: cancel.clone(),
        ..Default::default()
    };
    // No retry notices: nobody waits on these calls, and the caller records a final failure.
    let call = stream_fn.into();
    let message = retry_assistant_call(|| call.attempt(model, &ctx, &opts), retry, &cancel, |_| {}).await;
    if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
        bail!("{}", message.error_message.unwrap_or_else(|| "unknown error".into()));
    }
    Ok(message.text())
}

/// The JSON object in a reply, fenced or not.
pub fn json_object(reply: &str) -> Option<&str> {
    let (start, end) = (reply.find('{')?, reply.rfind('}')?);
    (start <= end).then(|| &reply[start..=end])
}
