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
            Chunk::Data(bytes) => match parser.push(&bytes) {
                Ok(events) => (events, false),
                Err(error) => return Err(RequestFailure::Failed(format!("Stream error: {error}"))),
            },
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

/// The longest tool call id the strict APIs take.
const TOOL_ID: usize = 64;

/// A tool call id the strict APIs take (`^[a-zA-Z0-9_-]{1,64}$`: Anthropic, Bedrock, Gemini 3):
/// ids made by other providers may hold anything. One that is fine stays as it is. One that had
/// to be changed ends in a hash of the whole (decision D134): the Responses API's ids run to
/// hundreds of characters with a common start, and two calls cut to the same 64 would be refused,
/// or one given the other's result. Said from the id alone, so a call and its result always
/// agree, and so do two requests.
pub(crate) fn safe_tool_id(id: &str) -> String {
    if id.is_empty() {
        return "tool_call".to_string();
    }
    let safe = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if id.len() <= TOOL_ID && id.chars().all(safe) { id.to_string() } else { hashed_tool_id(id) }
}

/// The start of `id` made safe, then a hash of the whole of it.
pub(crate) fn hashed_tool_id(id: &str) -> String {
    let hash = short_hash(id);
    let safe = |c: char| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' };
    let start: String = id.chars().map(safe).take(TOOL_ID - 1 - hash.len()).collect();
    format!("{start}_{hash}")
}

/// Pi's `shortHash` (utils/hash.ts), kept identical so ids match what Pi would send. At most 14
/// characters.
pub(crate) fn short_hash(text: &str) -> String {
    let (mut h1, mut h2): (u32, u32) = (0xdeadbeef, 0x41c6ce57);
    for unit in text.encode_utf16() {
        let ch = u32::from(unit);
        h1 = (h1 ^ ch).wrapping_mul(2654435761);
        h2 = (h2 ^ ch).wrapping_mul(1597334677);
    }
    h1 = (h1 ^ (h1 >> 16)).wrapping_mul(2246822507) ^ (h2 ^ (h2 >> 13)).wrapping_mul(3266489909);
    h2 = (h2 ^ (h2 >> 16)).wrapping_mul(2246822507) ^ (h1 ^ (h1 >> 13)).wrapping_mul(3266489909);
    format!("{}{}", radix36(h2), radix36(h1))
}

fn radix36(mut n: u32) -> String {
    if n == 0 {
        return "0".into();
    }
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    while n > 0 {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).expect("ascii digits")
}

/// The temperature to send, unless the catalog says `model` refuses one (`supportsTemperature:
/// false`): the same rule for every adapter.
pub(crate) fn temperature(model: &Model, opts: &StreamOptions) -> Option<f64> {
    opts.temperature.filter(|_| model.compat.supports_temperature != Some(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ids that differ only past the 64th character, or only in what is made safe, stay apart,
    /// and each is the same every time it is said.
    #[test]
    fn distinct_tool_ids_never_become_one() {
        let long = "call_".to_string() + &"x".repeat(400);
        let ids = [
            format!("{long}1"),
            format!("{long}2"),
            "x".repeat(64),
            "x".repeat(65),
            "a|b".into(),
            "a_b".into(),
            "a:b".into(),
            "\u{4f60}|x".into(),
        ];
        let said: std::collections::HashSet<String> = ids.iter().map(|id| safe_tool_id(id)).collect();
        assert_eq!(said.len(), ids.len());
        for id in &said {
            assert!(id.len() <= TOOL_ID && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
            assert_eq!(&safe_tool_id(id), id, "safe already");
        }
        assert!(ids.iter().all(|id| said.contains(&safe_tool_id(id))));
    }

    #[test]
    fn tool_ids_are_made_safe_and_temperature_follows_the_catalog() {
        assert_eq!(safe_tool_id("call_1-a"), "call_1-a", "a safe id stays as it is");
        assert!(safe_tool_id("call_1|fc_2").starts_with("call_1_fc_2_"));
        assert_eq!(safe_tool_id(""), "tool_call");
        assert_eq!(safe_tool_id(&"x".repeat(80)).len(), 64);
        let mut model = crate::providers::faux::faux_model();
        let opts = StreamOptions { temperature: Some(0.3), ..Default::default() };
        assert_eq!(temperature(&model, &opts), Some(0.3));
        model.compat.supports_temperature = Some(false);
        assert_eq!(temperature(&model, &opts), None);
    }
}
