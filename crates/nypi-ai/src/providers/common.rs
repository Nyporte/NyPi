//! What every adapter does the same way (decision D126): reading a server-sent event stream to
//! its end, failing a reply, refusing a request without a key, making a tool call id safe for
//! the strict APIs, and asking for a temperature only where the model takes one. Each adapter
//! keeps only what its wire says differently.

use reqwest::Response;
use tokio_util::sync::CancellationToken;

use crate::event::MessageBuilder;
use crate::models::Model;
use crate::provider::{Chunk, RequestFailure, StreamOptions, next_chunk};
use crate::sse::{SseEvent, SseParser};
use crate::types::StopReason;

/// What an adapter's handler says after one event.
pub(crate) enum Next {
    Continue,
    /// The reply is complete (or failed): finish it so.
    Finish(StopReason, Option<String>),
}

/// How a stream of events ended.
pub(crate) enum Ended {
    /// The handler finished the reply.
    Finished(StopReason, Option<String>),
    /// The body ended without the handler finishing it: the adapter decides from what it saw.
    BodyEnded,
}

/// Read `response`'s server-sent events in order, each handed to `on_event`, until the handler
/// finishes the reply, the body ends, or the stream fails, stalls, or is stopped.
pub(crate) async fn read_sse(
    response: Response,
    cancel: &CancellationToken,
    mut on_event: impl FnMut(SseEvent) -> Next,
) -> Result<Ended, RequestFailure> {
    let mut body = response.bytes_stream();
    let mut parser = SseParser::default();
    loop {
        let (events, ended) = match next_chunk(&mut body, cancel).await {
            Chunk::Data(bytes) => (parser.push(&bytes), false),
            Chunk::End => (parser.finish().into_iter().collect(), true),
            Chunk::Aborted => return Err(RequestFailure::Aborted),
            Chunk::Failed(message) => return Err(RequestFailure::Failed(message)),
        };
        for event in events {
            if let Next::Finish(stop, error) = on_event(event) {
                return Ok(Ended::Finished(stop, error));
            }
        }
        if ended {
            return Ok(Ended::BodyEnded);
        }
    }
}

/// Finish `builder` with why the request produced no usable response.
pub(crate) fn fail(builder: MessageBuilder, failure: RequestFailure) {
    let (stop, message) = failure.into_parts();
    builder.finish(stop, Some(message));
}

/// Finish `builder` because `model`'s provider has no key.
pub(crate) fn no_key(builder: MessageBuilder, model: &Model) {
    builder.finish(StopReason::Error, Some(format!("No API key for provider \"{}\"", model.provider)));
}

/// A tool call id the strict APIs take (`^[a-zA-Z0-9_-]{1,64}$`: Anthropic, Bedrock, Gemini 3):
/// ids made by other providers may hold anything.
pub(crate) fn safe_tool_id(id: &str) -> String {
    let cleaned: String =
        id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).take(64).collect();
    if cleaned.is_empty() { "tool_call".to_string() } else { cleaned }
}

/// The temperature to send, unless the catalog says `model` refuses one (`supportsTemperature:
/// false`): the same rule for every adapter.
pub(crate) fn temperature(model: &Model, opts: &StreamOptions) -> Option<f64> {
    opts.temperature.filter(|_| model.compat.supports_temperature != Some(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_ids_are_made_safe_and_temperature_follows_the_catalog() {
        assert_eq!(safe_tool_id("call_1|fc_2"), "call_1_fc_2");
        assert_eq!(safe_tool_id(""), "tool_call");
        assert_eq!(safe_tool_id(&"x".repeat(80)).len(), 64);
        let mut model = crate::providers::faux::faux_model();
        let opts = StreamOptions { temperature: Some(0.3), ..Default::default() };
        assert_eq!(temperature(&model, &opts), Some(0.3));
        model.compat.supports_temperature = Some(false);
        assert_eq!(temperature(&model, &opts), None);
    }
}
