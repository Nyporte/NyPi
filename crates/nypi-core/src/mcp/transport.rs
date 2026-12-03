//! How an MCP server is reached: a program over stdio, Streamable HTTP, or the legacy HTTP+SSE
//! transport. Each is held to bounds (decision D134): the longest message taken from a server, the
//! waits a server may ask for, and, over HTTP, the origin the user configured, beyond which neither
//! a message nor a configured header (which may hold a secret) ever goes.

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use futures::StreamExt;
use nypi_ai::sse::SseParser;
use nypi_node::lines::Lines;
use reqwest::Url;
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{Inbound, McpClient, McpServerConfig, classify};
use crate::child::GroupChild;
use crate::sandbox::Sandbox;
use crate::tools::body::read_limited;

/// The longest message taken from a server: a call's result with a few images fits.
pub(super) const MAX_MESSAGE: usize = 32 << 20;
/// How much of a refusal's body is read for the error that quotes it.
const MAX_ERROR_BODY: usize = 2 << 10;

/// Reconnecting a dropped SSE stream (the GET stream, a broken response stream): exponential
/// backoff unless the server sent `retry`, as Pi does, within these two.
const RECONNECT_MIN: Duration = Duration::from_millis(50);
const RECONNECT_INITIAL: Duration = Duration::from_secs(1);
pub(super) const RECONNECT_MAX: Duration = Duration::from_secs(30);
const RECONNECT_TRIES: u32 = 5;

/// Requests waiting for their answer, by id.
pub(super) type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

pub(super) enum Transport {
    Stdio(StdioTransport),
    Http(HttpTransport),
    /// The 2024-11-05 HTTP+SSE transport: a GET stream that names a POST endpoint and carries
    /// every reply (decision D39).
    Legacy(LegacyTransport),
}

impl Transport {
    /// Where requests wait, when their answers come apart from the exchange that sent them.
    pub(super) fn pending(&self) -> Option<&Pending> {
        match self {
            Transport::Stdio(stdio) => Some(&stdio.pending),
            Transport::Legacy(legacy) => Some(&legacy.pending),
            Transport::Http(_) => None,
        }
    }
}

/// Why an HTTP exchange failed, so the client can decide to re-initialize or retry.
#[derive(Debug)]
pub(super) enum HttpFailure {
    /// 404 on a session the server no longer knows (it restarted, or the session timed out): it
    /// did not run the request.
    SessionExpired,
    Status(reqwest::StatusCode, String),
    /// The legacy stream closed, taking the session with it.
    StreamClosed,
}

impl std::fmt::Display for HttpFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpFailure::SessionExpired => write!(f, "the MCP session expired (HTTP 404)"),
            HttpFailure::Status(status, body) => write!(f, "HTTP {status}: {body}"),
            HttpFailure::StreamClosed => write!(f, "the MCP server closed its event stream"),
        }
    }
}

impl std::error::Error for HttpFailure {}

/// Network failures and overloaded or restarting servers, worth another attempt.
pub(super) fn is_transient(error: &anyhow::Error) -> bool {
    if let Some(HttpFailure::Status(status, _)) = error.downcast_ref::<HttpFailure>() {
        let code = status.as_u16();
        return code == 408 || code == 429 || (code >= 500 && code != 501);
    }
    error.chain().any(|cause| {
        cause.downcast_ref::<reqwest::Error>().is_some_and(|e| e.is_connect() || e.is_timeout() || e.is_request())
    })
}

pub(super) fn needs_new_session(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<HttpFailure>(), Some(HttpFailure::SessionExpired | HttpFailure::StreamClosed))
}

/// How long to wait before reconnecting. A server's own `retry` is a hint: it can neither park a
/// request for hours nor make the client hammer it.
pub(super) fn backoff(attempt: u32, server_ms: Option<u64>) -> Duration {
    match server_ms {
        Some(ms) => Duration::from_millis(ms).clamp(RECONNECT_MIN, RECONNECT_MAX),
        None => RECONNECT_INITIAL.saturating_mul(2u32.saturating_pow(attempt)).min(RECONNECT_MAX),
    }
}

fn is_event_stream(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"))
}

/// A server's events across the streams they come on: a stream that broke off leaves where to go
/// on from, and none of the event it was in the middle of.
#[derive(Default)]
struct Events {
    parser: SseParser,
    last_id: Option<String>,
    retry_ms: Option<u64>,
}

impl Events {
    fn broke_off(&mut self) {
        let parser = std::mem::take(&mut self.parser);
        self.last_id = parser.last_event_id().map(str::to_string).or(self.last_id.take());
        self.retry_ms = parser.retry_ms().or(self.retry_ms);
    }
}

/// A server started as a program, speaking one JSON message per line.
pub(super) struct StdioTransport {
    /// Lines for the program's stdin, each with where to say whether it was written. One task
    /// writes them, so a request dropped half way never leaves half a line behind.
    input: mpsc::UnboundedSender<(Vec<u8>, oneshot::Sender<std::io::Result<()>>)>,
    pending: Pending,
    /// Cancelled when the server's output ended: nothing it was asked is answered any more. A
    /// program the sandbox cannot start ends so too, since the sandbox itself did start.
    ended: CancellationToken,
    why_ended: Arc<OnceLock<String>>,
    /// Killed with everything it started (an `npx` or `uvx` wrapper's server) when this is dropped.
    _child: Arc<Mutex<GroupChild>>,
}

impl StdioTransport {
    /// Start a stdio server where every program the agent can start runs (decisions D62, D133):
    /// inside the tool sandbox, whoever configured it, so it writes nothing of NyPi's, reads none
    /// of its keys, and reaches none of its sockets. Its network and its own files are untouched.
    pub(super) fn start(name: &str, config: &McpServerConfig, sandbox: &Sandbox) -> anyhow::Result<(Self, Reading)> {
        let mut env = BTreeMap::new();
        for (key, value) in &config.env {
            env.insert(key.clone(), crate::config::expand_secrets(value).with_context(|| format!("env {key}"))?);
        }
        // A server gets the keys its own `env` names, and none of the ones NyPi was started with
        // (decision D76) but those `sandbox.allowEnv` lets every tool's program keep.
        let cwd = config.cwd.as_deref().map(crate::config::expand_home);
        let sandbox = cwd.as_deref().map_or_else(|| sandbox.clone(), |cwd| sandbox.in_folder(cwd));
        let mut command = tokio::process::Command::from(sandbox.command(&config.command));
        command.args(&config.args).envs(&env).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        if let Some(cwd) = &cwd {
            command.current_dir(cwd);
        }
        let mut child = GroupChild::spawn(&mut command)
            .with_context(|| format!("cannot start MCP server {name} ({})", config.command))?;
        let (stdin, stdout, _) = child.pipes();
        let (input, lines) = mpsc::unbounded_channel();
        tokio::spawn(write_lines(stdin.expect("piped stdin"), lines));
        let child = Arc::new(Mutex::new(child));
        let transport = StdioTransport {
            input,
            pending: Arc::default(),
            ended: CancellationToken::new(),
            why_ended: Arc::default(),
            _child: child.clone(),
        };
        let reading = Reading {
            stdout: stdout.expect("piped stdout"),
            pending: transport.pending.clone(),
            ended: transport.ended.clone(),
            why_ended: transport.why_ended.clone(),
            child: Arc::downgrade(&child),
        };
        Ok((transport, reading))
    }

    pub(super) async fn send(&self, message: &Value) -> anyhow::Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        let (written, result) = oneshot::channel();
        if self.input.send((line, written)).is_err() {
            bail!("it is not accepting input");
        }
        match result.await {
            Ok(result) => result.map_err(|error| anyhow!("it is not accepting input: {error}")),
            Err(_) => bail!("it is not accepting input"),
        }
    }

    /// Wait for the answer to a request that was sent.
    pub(super) async fn answer(
        &self,
        answer: oneshot::Receiver<Result<Value, String>>,
        name: &str,
    ) -> anyhow::Result<Value> {
        tokio::select! {
            biased;
            Ok(result) = answer => result.map_err(|error| anyhow!(error)),
            _ = self.ended.cancelled() => match self.why_ended.get() {
                Some(why) => bail!("MCP server {name} was stopped: {why}"),
                None => bail!("MCP server {name} exited"),
            },
        }
    }
}

async fn write_lines(
    mut stdin: ChildStdin,
    mut lines: mpsc::UnboundedReceiver<(Vec<u8>, oneshot::Sender<std::io::Result<()>>)>,
) {
    while let Some((line, written)) = lines.recv().await {
        let result = async {
            stdin.write_all(&line).await?;
            stdin.flush().await
        };
        let _ = written.send(result.await);
    }
}

/// What reads a started server's output.
pub(super) struct Reading {
    stdout: ChildStdout,
    pending: Pending,
    ended: CancellationToken,
    why_ended: Arc<OnceLock<String>>,
    child: Weak<Mutex<GroupChild>>,
}

impl Reading {
    /// Route responses to waiting requests, and everything else through `handle_inbound`, until
    /// the output ends. A server whose output can no longer be read (a line over `MAX_MESSAGE`)
    /// is stopped: it would otherwise block at its next write with nobody reading.
    pub(super) async fn run(self, client: Weak<McpClient>) {
        let _ended = self.ended.drop_guard();
        let mut lines = Lines::new(BufReader::new(self.stdout), MAX_MESSAGE);
        loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(error) => {
                    let _ = self.why_ended.set(format!("its output could not be read ({error})"));
                    break;
                }
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
            if let Inbound::Response { id, result } = classify(&message) {
                let sender = self.pending.lock().unwrap().remove(&id);
                if let Some(sender) = sender {
                    let _ = sender.send(result);
                }
                continue;
            }
            let Some(client) = client.upgrade() else { return };
            client.handle_inbound(&message, None).await;
        }
        if let Some(child) = self.child.upgrade() {
            child.lock().unwrap().stop();
        }
    }
}

/// The client requests to one configured server go through. A redirect is followed only within the
/// server's own origin: configured headers may hold secrets under any name, and reqwest takes only
/// the well-known ones off when the host changes (decision D134).
fn same_origin_client() -> anyhow::Result<reqwest::Client> {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        let asked = attempt.previous()[0].origin();
        if attempt.url().origin() != asked {
            let to = attempt.url().origin().ascii_serialization();
            return attempt.error(format!(
                "the server redirects to another origin ({to}), which is not followed; put that URL in the settings if \
                 it is the right one"
            ));
        }
        if attempt.previous().len() > 5 { attempt.error("too many redirects") } else { attempt.follow() }
    });
    // No overall timeout: an event stream stays open for the whole session.
    Ok(reqwest::Client::builder().connect_timeout(Duration::from_secs(15)).redirect(policy).build()?)
}

fn config_headers(config: &McpServerConfig) -> anyhow::Result<reqwest::header::HeaderMap> {
    let mut headers = reqwest::header::HeaderMap::new();
    for (key, value) in &config.headers {
        let value = crate::config::expand_secrets(value).with_context(|| format!("header {key}"))?;
        let name = reqwest::header::HeaderName::from_bytes(key.as_bytes())
            .with_context(|| format!("invalid header name {key}"))?;
        let mut value =
            reqwest::header::HeaderValue::from_str(&value).with_context(|| format!("invalid value for {key}"))?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    Ok(headers)
}

/// The start of a refusal's body, for the error that quotes it.
async fn error_body(response: reqwest::Response) -> String {
    let (body, _) = read_limited(response, MAX_ERROR_BODY).await.unwrap_or_default();
    String::from_utf8_lossy(&body).chars().take(300).collect()
}

pub(super) struct HttpTransport {
    client: reqwest::Client,
    url: String,
    headers: reqwest::header::HeaderMap,
    pub(super) session: Mutex<Option<String>>,
    pub(super) protocol: Mutex<Option<String>>,
}

impl HttpTransport {
    pub(super) fn new(url: &str, config: &McpServerConfig) -> anyhow::Result<Self> {
        Ok(HttpTransport {
            client: same_origin_client()?,
            url: url.to_string(),
            headers: config_headers(config)?,
            session: Mutex::new(None),
            protocol: Mutex::new(None),
        })
    }

    fn with_session(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request = request.headers(self.headers.clone());
        if let Some(session) = self.session.lock().unwrap().clone() {
            request = request.header("Mcp-Session-Id", session);
        }
        if let Some(version) = self.protocol.lock().unwrap().clone() {
            request = request.header("MCP-Protocol-Version", version);
        }
        request
    }

    async fn check(&self, response: reqwest::Response) -> anyhow::Result<reqwest::Response> {
        if let Some(session) = response.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            *self.session.lock().unwrap() = Some(session.to_string());
        }
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        if status == reqwest::StatusCode::NOT_FOUND && self.session.lock().unwrap().is_some() {
            return Err(HttpFailure::SessionExpired.into());
        }
        Err(HttpFailure::Status(status, error_body(response).await).into())
    }

    pub(super) async fn post(&self, message: &Value) -> anyhow::Result<reqwest::Response> {
        let request = self
            .with_session(self.client.post(&self.url))
            .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
            .json(message);
        let response = request.send().await.with_context(|| format!("cannot reach {}", self.url))?;
        self.check(response).await
    }

    /// Open a GET event stream, resuming after `last_id` when given. None when the server
    /// offers no such stream (405, or not an event stream).
    async fn get_stream(&self, last_id: Option<&str>) -> anyhow::Result<Option<reqwest::Response>> {
        let mut request =
            self.with_session(self.client.get(&self.url)).header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(id) = last_id {
            request = request.header("Last-Event-ID", id);
        }
        let response = request.send().await.with_context(|| format!("cannot reach {}", self.url))?;
        if response.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED {
            return Ok(None);
        }
        let response = self.check(response).await?;
        Ok(is_event_stream(&response).then_some(response))
    }

    /// POST one request; the reply is either a JSON body or an SSE stream that may carry server
    /// requests and notifications before the response. A stream that breaks before the response
    /// is resumed with GET and `Last-Event-ID` when the server numbered its events.
    pub(super) async fn exchange(&self, client: &McpClient, id: u64, message: &Value) -> anyhow::Result<Value> {
        let mut response = self.post(message).await?;
        if !is_event_stream(&response) {
            let (body, more) =
                read_limited(response, MAX_MESSAGE).await.context("the MCP server's answer broke off")?;
            if more {
                bail!("MCP server {} sent an answer longer than {} MB", client.name, MAX_MESSAGE >> 20);
            }
            let messages = match serde_json::from_slice(&body).context("MCP server sent invalid JSON")? {
                Value::Array(messages) => messages,
                single => vec![single],
            };
            for message in messages {
                if let Some(result) = client.handle_inbound(&message, Some(id)).await {
                    return result.map_err(|e| anyhow!(e));
                }
            }
            bail!("MCP server {} sent no response", client.name);
        }
        let mut events = Events::default();
        let mut attempt = 0;
        loop {
            let mut stream = response.bytes_stream();
            let mut received = false;
            while let Some(Ok(chunk)) = stream.next().await {
                let come = events.parser.push(&chunk).with_context(|| format!("MCP server {}", client.name))?;
                for event in come {
                    received = true;
                    let Ok(message) = serde_json::from_str::<Value>(&event.data) else { continue };
                    if let Some(result) = client.handle_inbound(&message, Some(id)).await {
                        return result.map_err(|e| anyhow!(e));
                    }
                }
            }
            events.broke_off();
            if events.last_id.is_none() {
                bail!("MCP server {} closed the stream without a response", client.name)
            }
            if received {
                attempt = 0;
            }
            if attempt >= RECONNECT_TRIES {
                bail!("MCP server {} kept dropping the response stream", client.name);
            }
            tokio::time::sleep(backoff(attempt, events.retry_ms)).await;
            attempt += 1;
            match self.get_stream(events.last_id.as_deref()).await? {
                Some(resumed) => response = resumed,
                None => bail!("MCP server {} closed the stream and cannot resume it", client.name),
            }
        }
    }
}

/// The Streamable HTTP server-to-client stream: notifications and requests the server sends
/// outside any request. Reconnects with backoff and `Last-Event-ID`; ends when the server offers
/// no stream, the session is gone, or the client is dropped.
pub(super) async fn get_stream(client: Weak<McpClient>) {
    let mut events = Events::default();
    let mut attempt = 0;
    loop {
        let Some(strong) = client.upgrade() else { return };
        let Transport::Http(http) = &strong.transport else { return };
        let opened = match http.get_stream(events.last_id.as_deref()).await {
            Ok(Some(response)) => Some(response),
            Ok(None) => return,
            Err(error) if is_transient(&error) => None,
            Err(_) => return,
        };
        drop(strong);
        if let Some(response) = opened {
            let started = Instant::now();
            let mut received = false;
            let mut stream = response.bytes_stream();
            while let Some(Ok(chunk)) = stream.next().await {
                // An event no one could hold would come again on every new stream.
                let Ok(come) = events.parser.push(&chunk) else { return };
                for event in come {
                    received = true;
                    if event.event.as_deref().is_some_and(|e| e != "message") || event.data.trim().is_empty() {
                        continue;
                    }
                    let Ok(message) = serde_json::from_str::<Value>(&event.data) else { continue };
                    let Some(strong) = client.upgrade() else { return };
                    strong.handle_inbound(&message, None).await;
                }
            }
            events.broke_off();
            // A stream that stayed up for a while counts as healthy, even if it was idle.
            if received || started.elapsed() > RECONNECT_MAX {
                attempt = 0;
            }
        }
        if attempt >= RECONNECT_TRIES {
            return;
        }
        tokio::time::sleep(backoff(attempt, events.retry_ms)).await;
        attempt += 1;
    }
}

pub(super) struct LegacyTransport {
    client: reqwest::Client,
    url: String,
    headers: reqwest::header::HeaderMap,
    /// Where messages are POSTed, announced by the stream's `endpoint` event.
    endpoint: Mutex<Option<Url>>,
    pending: Pending,
    /// The stream is open; when it drops, the session is gone with it.
    pub(super) open: AtomicBool,
}

impl LegacyTransport {
    pub(super) fn new(url: &str, config: &McpServerConfig) -> anyhow::Result<Self> {
        Ok(LegacyTransport {
            client: same_origin_client()?,
            url: url.to_string(),
            headers: config_headers(config)?,
            endpoint: Mutex::new(None),
            pending: Arc::default(),
            open: AtomicBool::new(false),
        })
    }

    pub(super) async fn post(&self, message: &Value) -> anyhow::Result<()> {
        let Some(endpoint) = self.endpoint.lock().unwrap().clone() else {
            return Err(HttpFailure::StreamClosed.into());
        };
        let response = self
            .client
            .post(endpoint.clone())
            .headers(self.headers.clone())
            .json(message)
            .send()
            .await
            .with_context(|| format!("cannot reach {endpoint}"))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        // The endpoint belongs to one stream; once the server forgets it, so is the session.
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(HttpFailure::StreamClosed.into());
        }
        Err(HttpFailure::Status(status, error_body(response).await).into())
    }

    /// Open the event stream; what reads it says when the `endpoint` event came, or why not.
    pub(super) async fn open(
        &self,
        client: Weak<McpClient>,
    ) -> anyhow::Result<(tokio::task::JoinHandle<()>, oneshot::Receiver<Result<(), String>>)> {
        *self.endpoint.lock().unwrap() = None;
        let response = self
            .client
            .get(&self.url)
            .headers(self.headers.clone())
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .send()
            .await
            .with_context(|| format!("cannot reach {}", self.url))?;
        if !response.status().is_success() || !is_event_stream(&response) {
            bail!("{} did not open an event stream (HTTP {})", self.url, response.status());
        }
        let (ready, announced) = oneshot::channel();
        self.open.store(true, Ordering::SeqCst);
        Ok((tokio::spawn(legacy_stream(response, client, ready)), announced))
    }
}

/// Where a legacy server wants its messages: only within the origin the stream came from, since
/// every message carries the configured headers (decision D134). The specification asks the same.
fn legacy_endpoint(stream: &Url, announced: &str) -> Result<Url, String> {
    let endpoint = stream
        .join(announced.trim())
        .map_err(|error| format!("the server announced an endpoint that is no URL ({error})"))?;
    if endpoint.origin() != stream.origin() {
        return Err(format!(
            "the server announced an endpoint at another origin ({}), which is refused",
            endpoint.origin().ascii_serialization()
        ));
    }
    Ok(endpoint)
}

/// The legacy transport's event stream: the `endpoint` event first, then every message.
/// Responses go to the waiting request; the rest through `handle_inbound`. When it ends, the
/// session ends with it: waiting requests fail, and the next one opens a new stream.
async fn legacy_stream(
    response: reqwest::Response,
    client: Weak<McpClient>,
    ready: oneshot::Sender<Result<(), String>>,
) {
    let mut ready = Some(ready);
    let mut parser = SseParser::default();
    let base = response.url().clone();
    let mut stream = response.bytes_stream();
    'stream: while let Some(Ok(chunk)) = stream.next().await {
        let Ok(events) = parser.push(&chunk) else { break };
        for event in events {
            let Some(strong) = client.upgrade() else { return };
            let Transport::Legacy(legacy) = &strong.transport else { return };
            if event.event.as_deref() == Some("endpoint") {
                let endpoint = legacy_endpoint(&base, &event.data);
                let refused = endpoint.is_err();
                let said = endpoint.map(|endpoint| *legacy.endpoint.lock().unwrap() = Some(endpoint));
                if let Some(ready) = ready.take() {
                    let _ = ready.send(said);
                }
                if refused {
                    *legacy.endpoint.lock().unwrap() = None;
                    break 'stream;
                }
                continue;
            }
            let Ok(message) = serde_json::from_str::<Value>(&event.data) else { continue };
            if let Inbound::Response { id, result } = classify(&message) {
                if let Some(sender) = legacy.pending.lock().unwrap().remove(&id) {
                    let _ = sender.send(result);
                }
                continue;
            }
            strong.handle_inbound(&message, None).await;
        }
    }
    if let Some(strong) = client.upgrade()
        && let Transport::Legacy(legacy) = &strong.transport
    {
        legacy.open.store(false, Ordering::SeqCst);
        legacy.pending.lock().unwrap().clear();
    }
}
