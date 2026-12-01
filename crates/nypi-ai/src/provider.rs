//! Provider dispatch, request options, and the HTTP plumbing shared by adapters.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::{Stream, StreamExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::event::{EventReceiver, StreamEvent, send_error};
use crate::models::{Api, Model, ThinkingLevel};
use crate::providers::{anthropic, bedrock, google, openai, responses};
use crate::types::{AssistantMessage, Context, StopReason};

/// Per-request options. `Debug` is written by hand so the key never reaches a log.
#[derive(Clone, Default)]
pub struct StreamOptions {
    pub api_key: Option<String>,
    pub max_tokens: Option<u64>,
    pub temperature: Option<f64>,
    pub thinking: ThinkingLevel,
    pub cancel: CancellationToken,
    /// Stable id for provider-side session affinity and caching.
    pub session_id: Option<String>,
}

impl std::fmt::Debug for StreamOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamOptions")
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("max_tokens", &self.max_tokens)
            .field("temperature", &self.temperature)
            .field("thinking", &self.thinking)
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

/// A function that starts one streamed model request. The agent loop is generic over it so
/// tests can inject scripted responses.
pub type StreamFn = Arc<dyn Fn(&Model, &Context, &StreamOptions) -> EventReceiver + Send + Sync>;

/// The real network-backed stream function.
pub fn default_stream_fn() -> StreamFn {
    Arc::new(stream)
}

/// The output limit a request to `model` asks for: `max_tokens` when set, else the model's own
/// limit for the APIs whose adapters always send one (Anthropic, Claude on Bedrock). None means
/// the server's default applies, whatever it is.
pub fn requested_max_tokens(model: &Model, max_tokens: Option<u64>) -> Option<u64> {
    match model.api {
        Api::AnthropicMessages => Some(max_tokens.unwrap_or(model.max_tokens)),
        Api::BedrockConverseStream => max_tokens.or(bedrock::is_claude(model).then_some(model.max_tokens)),
        _ => max_tokens,
    }
}

/// Run one request to its final message: the `Done` message, or an error when the stream ends
/// without one.
pub async fn complete(stream_fn: &StreamFn, model: &Model, ctx: &Context, opts: &StreamOptions) -> AssistantMessage {
    let mut events = stream_fn(model, ctx, opts);
    while let Some(event) = events.recv().await {
        if let StreamEvent::Done { message } = event {
            return message;
        }
    }
    AssistantMessage {
        stop_reason: StopReason::Error,
        error_message: Some("The stream ended without a reply".into()),
        ..AssistantMessage::empty(model.api.as_str(), &model.provider, &model.id)
    }
}

/// Start a streamed request for `model`. Never fails out of band: errors arrive as the final
/// `Done` message with `StopReason::Error`. Must be called inside a tokio runtime.
pub fn stream(model: &Model, ctx: &Context, opts: &StreamOptions) -> EventReceiver {
    let (tx, rx) = mpsc::unbounded_channel();
    let (model, ctx, opts) = (model.clone(), ctx.clone(), opts.clone());
    match model.api {
        Api::AnthropicMessages => {
            tokio::spawn(anthropic::run(model, ctx, opts, tx));
        }
        Api::OpenAiCompletions => {
            tokio::spawn(openai::run(model, ctx, opts, tx));
        }
        Api::OpenAiResponses => {
            tokio::spawn(responses::run(model, ctx, opts, tx));
        }
        Api::GoogleGenerativeAi => {
            tokio::spawn(google::run(model, ctx, opts, tx));
        }
        Api::BedrockConverseStream => {
            tokio::spawn(bedrock::run(model, ctx, opts, tx));
        }
        Api::Faux => {
            send_error(&model, tx, StopReason::Error, "faux models only work with a faux stream function".into())
        }
    }
    rx
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            // Connections are kept for ten minutes between messages (the default dropped them
            // after 90 s, and the next message paid for a new TLS handshake), and kept alive.
            .pool_idle_timeout(Duration::from_secs(600))
            .tcp_keepalive(Duration::from_secs(30))
            .user_agent(concat!("nypi/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("HTTP client builds")
    })
}

/// The servers this process asked for a model lately: when each was last used, and when a
/// connection to it was last opened ahead of a request (decision D120). A server unused for
/// `WARM_FOR` is let go (decision D124); only the latest is ever warmed (decision D126).
type Origins = std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, Option<std::time::Instant>)>>;

/// How long after its last request a server is kept warm.
const WARM_FOR: Duration = Duration::from_secs(1800);

fn origins() -> &'static Origins {
    static ORIGINS: OnceLock<Origins> = OnceLock::new();
    ORIGINS.get_or_init(Default::default)
}

fn origin_of(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    Some(match parsed.port() {
        Some(port) => format!("{}://{host}:{port}/", parsed.scheme()),
        None => format!("{}://{host}/", parsed.scheme()),
    })
}

/// Have a connection open to the server the last model request went to, if that was in the
/// last half hour, so the next request does not wait for a TLS handshake: called while the user
/// is typing (decision D120), when the reply most likely goes where the last one did. Only that
/// one server (decision D126): every other one this process ever asked (a task's model, one
/// tried once) is left alone. A bare HEAD to the server's root, with no key; at most once in
/// 20 s. Does nothing outside a tokio runtime.
pub fn warm() {
    let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
    let now = std::time::Instant::now();
    let due = {
        let mut origins = origins().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        origins.retain(|_, (used, _)| now.duration_since(*used) < WARM_FOR);
        let latest = origins.iter_mut().max_by_key(|(_, (used, _))| *used);
        match latest {
            Some((origin, (_, warmed))) if warmed.is_none_or(|at| now.duration_since(at) > Duration::from_secs(20)) => {
                *warmed = Some(now);
                Some(origin.clone())
            }
            _ => None,
        }
    };
    if let Some(origin) = due {
        handle.spawn(async move {
            let _ = client().head(origin).timeout(Duration::from_secs(10)).send().await;
        });
    }
}

/// Why a request produced no usable response.
pub(crate) enum RequestFailure {
    Aborted,
    Failed(String),
}

impl RequestFailure {
    pub(crate) fn into_parts(self) -> (StopReason, String) {
        match self {
            RequestFailure::Aborted => (StopReason::Aborted, "Request aborted".into()),
            RequestFailure::Failed(message) => (StopReason::Error, message),
        }
    }
}

/// POST `body` to `url` with `headers`, once. Nothing is retried here (decision D126): the one
/// retry layer (`retry.rs`, Pi's `retryAssistantCall`, and the runtime's `RetryState` on the same
/// rule) decides on every failure, a connection that failed included, where the user sees each
/// retry and can stop it, and where quota and billing errors are known not to be worth a wait. A
/// status the server answered with is returned with the wait it asked for (`Retry-After`, or
/// `retry-after-ms`), in the one form `retry::server_wait_ms` reads back.
pub(crate) async fn post_json(
    url: &str,
    headers: &[(String, String)],
    body: &serde_json::Value,
    cancel: &CancellationToken,
) -> Result<reqwest::Response, RequestFailure> {
    if let Some(origin) = origin_of(url) {
        let now = std::time::Instant::now();
        let mut origins = origins().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        origins.retain(|_, (used, _)| now.duration_since(*used) < WARM_FOR);
        origins.entry(origin).or_insert((now, None)).0 = now;
    }
    let mut request = client().post(url).json(body);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let outcome = tokio::select! {
        _ = cancel.cancelled() => return Err(RequestFailure::Aborted),
        result = request.send() => result,
    };
    match outcome {
        Ok(response) if response.status().is_success() => Ok(response),
        Ok(response) => {
            let status = response.status().as_u16();
            let wait = server_wait(response.headers());
            let body = tokio::select! {
                _ = cancel.cancelled() => return Err(RequestFailure::Aborted),
                body = response.text() => body.unwrap_or_default(),
            };
            Err(RequestFailure::Failed(crate::retry::http_failure(status, wait, &truncate(&body, 2000))))
        }
        Err(error) => Err(RequestFailure::Failed(format!("Request failed: {error}"))),
    }
}

/// The wait a server asked for before the next request, in milliseconds: `retry-after-ms`
/// (OpenAI's), else `Retry-After` in seconds or as an HTTP date (Pi's `getRetryDelayMs`).
fn server_wait(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).map(str::trim);
    if let Some(ms) = header("retry-after-ms").and_then(|value| value.parse::<f64>().ok()).filter(|ms| *ms >= 0.0) {
        return Some(ms.ceil() as u64);
    }
    let value = header("retry-after")?;
    if let Ok(seconds) = value.parse::<f64>() {
        return (seconds >= 0.0).then(|| (seconds * 1000.0).ceil() as u64);
    }
    let at = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    Some(u64::try_from((at.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_milliseconds()).unwrap_or(0))
}

/// A body chunk, or why there are no more.
pub(crate) enum Chunk {
    Data(bytes::Bytes),
    End,
    Aborted,
    Failed(String),
}

/// A stream that sends nothing for this long is treated as dead so a run can never hang silently.
const IDLE_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) async fn next_chunk(
    body: &mut (impl Stream<Item = reqwest::Result<bytes::Bytes>> + Unpin),
    cancel: &CancellationToken,
) -> Chunk {
    tokio::select! {
        _ = cancel.cancelled() => Chunk::Aborted,
        next = tokio::time::timeout(IDLE_TIMEOUT, body.next()) => match next {
            Err(_) => Chunk::Failed(format!("Stream stalled: no data for {}s", IDLE_TIMEOUT.as_secs())),
            Ok(None) => Chunk::End,
            Ok(Some(Ok(bytes))) => Chunk::Data(bytes),
            Ok(Some(Err(error))) => Chunk::Failed(format!("Stream error: {error}")),
        },
    }
}

pub(crate) fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}
