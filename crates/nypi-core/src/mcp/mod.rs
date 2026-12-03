//! Model Context Protocol client: starts or connects to configured servers (stdio, Streamable
//! HTTP, or the legacy HTTP+SSE transport), lists their tools and resources, and exposes each as an agent tool named
//! `mcp__<server>__<tool>` (principle A7). Prompt templates become `/mcp:<server>:<prompt>`
//! commands. Servers that announce list changes are re-listed before the next prompt. Over HTTP,
//! an expired session is re-initialized and the request retried, and the server-to-client GET
//! stream stays open, reconnecting as Pi's transport does.
//!
//! Here are the client and the protocol it speaks; `transport` is how a server is reached,
//! `tools` what it offers the agent (decision D134).

mod tools;
mod transport;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, oneshot};

use crate::sandbox::Sandbox;
pub use tools::{
    McpConnections, McpResourceTool, McpServer, McpTool, connect_all, parse_prompt_arguments, server_tools,
};
use transport::{
    HttpFailure, HttpTransport, LegacyTransport, StdioTransport, Transport, is_transient, needs_new_session,
};

const PROTOCOL_VERSION: &str = "2025-06-18";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(600);
/// The most pages of one list that are read, and how long the whole of it may take.
const MAX_PAGES: usize = 32;
const LIST_TIMEOUT: Duration = Duration::from_secs(60);
/// How long telling a server that a request was given up may take.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(2);
/// A read-only request that failed transiently is tried once more after this.
const RETRY_DELAY: Duration = Duration::from_millis(250);

/// One entry of `settings.mcpServers` (the format Claude Desktop and Cursor use). A `url`
/// selects the Streamable HTTP transport; otherwise `command` is started over stdio. Values in
/// `env` and `headers` may reference secrets as `${NAME}`, resolved like API keys.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<String>,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub disabled: bool,
    /// For a `url`: `http` (Streamable HTTP only), `sse` (the legacy HTTP+SSE transport only),
    /// or unset to try Streamable HTTP and fall back to legacy SSE.
    pub transport: Option<String>,
}

/// Methods that change nothing on the server, so a transient failure can be retried; a tool
/// call cannot, since it may have run.
fn read_only(method: &str) -> bool {
    matches!(
        method,
        "ping"
            | "tools/list"
            | "prompts/list"
            | "prompts/get"
            | "resources/list"
            | "resources/read"
            | "resources/templates/list"
    )
}

/// A connected MCP server.
pub struct McpClient {
    pub name: String,
    transport: Transport,
    next_id: AtomicU64,
    capabilities: std::sync::Mutex<Value>,
    tools_changed: AtomicBool,
    prompts_changed: AtomicBool,
    /// Counts handshakes, so concurrent requests that saw the same expired session start one
    /// new session, not one each.
    generation: AtomicU64,
    reinit: Mutex<()>,
    /// The server-to-client stream (Streamable HTTP) or the legacy event stream.
    background: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for McpClient {
    fn drop(&mut self) {
        if let Some(task) = self.background.lock().unwrap().take() {
            task.abort();
        }
    }
}

/// A prompt template a server offers, run as `/mcp:<server>:<name> [arguments]`.
#[derive(Clone, Debug, Serialize)]
pub struct McpPrompt {
    pub server: String,
    pub name: String,
    pub description: String,
    pub arguments: Vec<McpPromptArgument>,
}

#[derive(Clone, Debug, Serialize)]
pub struct McpPromptArgument {
    pub name: String,
    pub description: String,
    pub required: bool,
}

/// One JSON-RPC message from a server.
enum Inbound {
    Response { id: u64, result: Result<Value, String> },
    Request { id: Value, method: String },
    Notification { method: String },
    Other,
}

fn classify(message: &Value) -> Inbound {
    let method = message.get("method").and_then(Value::as_str).map(str::to_string);
    match (message.get("id"), method) {
        (Some(id), Some(method)) => Inbound::Request { id: id.clone(), method },
        (None, Some(method)) => Inbound::Notification { method },
        (Some(id), None) => match id.as_u64() {
            Some(id) => Inbound::Response {
                id,
                result: match message.get("error") {
                    Some(error) => Err(error["message"].as_str().unwrap_or("MCP error").to_string()),
                    None => Ok(message["result"].clone()),
                },
            },
            None => Inbound::Other,
        },
        _ => Inbound::Other,
    }
}

impl McpClient {
    /// Start or reach the server and complete the `initialize` handshake. A URL is tried as
    /// Streamable HTTP first; a server that refuses the POST with 400, 404, or 405 is tried as
    /// a legacy HTTP+SSE server, as the spec's backwards compatibility asks.
    /// A stdio server is started inside `sandbox`.
    pub async fn connect(name: &str, config: &McpServerConfig, sandbox: &Sandbox) -> anyhow::Result<Arc<Self>> {
        let Some(url) = &config.url else {
            let (stdio, reading) = StdioTransport::start(name, config, sandbox)?;
            let client = Arc::new(McpClient::new(name, Transport::Stdio(stdio)));
            tokio::spawn(reading.run(Arc::downgrade(&client)));
            let program = &config.command;
            client.handshake().await.with_context(|| format!("MCP server {name} ({program}) did not initialize"))?;
            return Ok(client);
        };
        if config.transport.as_deref() == Some("sse") {
            return McpClient::connect_legacy(name, url, config).await;
        }
        let client = Arc::new(McpClient::new(name, Transport::Http(HttpTransport::new(url, config)?)));
        match client.handshake().await {
            Ok(()) => Ok(client),
            Err(error)
                if config.transport.is_none()
                    && matches!(
                        error.downcast_ref::<HttpFailure>(),
                        Some(HttpFailure::Status(status, _)) if matches!(status.as_u16(), 400 | 404 | 405)
                    ) =>
            {
                McpClient::connect_legacy(name, url, config)
                    .await
                    .with_context(|| format!("MCP server {name} refused Streamable HTTP ({error}) and legacy SSE"))
            }
            Err(error) => Err(error.context(format!("MCP server {name} did not initialize"))),
        }
    }

    async fn connect_legacy(name: &str, url: &str, config: &McpServerConfig) -> anyhow::Result<Arc<Self>> {
        let client = Arc::new(McpClient::new(name, Transport::Legacy(LegacyTransport::new(url, config)?)));
        client.open_legacy_stream().await?;
        client.handshake().await.with_context(|| format!("MCP server {name} did not initialize (legacy SSE)"))?;
        Ok(client)
    }

    fn new(name: &str, transport: Transport) -> Self {
        McpClient {
            name: name.to_string(),
            transport,
            next_id: AtomicU64::new(1),
            capabilities: std::sync::Mutex::new(Value::Null),
            tools_changed: AtomicBool::new(false),
            prompts_changed: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            reinit: Mutex::new(()),
            background: std::sync::Mutex::new(None),
        }
    }

    /// `initialize` and `notifications/initialized`; on Streamable HTTP, then open the
    /// server-to-client stream, which the spec allows only once the session is initialized.
    async fn handshake(self: &Arc<Self>) -> anyhow::Result<()> {
        let result = self
            .request_once(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "nypi", "version": env!("CARGO_PKG_VERSION") }
                }),
                STARTUP_TIMEOUT,
            )
            .await?;
        if let Transport::Http(http) = &self.transport {
            let version = result["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION).to_string();
            *http.protocol.lock().unwrap() = Some(version);
        }
        *self.capabilities.lock().unwrap() = result["capabilities"].clone();
        let told = self.notify("notifications/initialized", json!({}));
        tokio::time::timeout(STARTUP_TIMEOUT, told).await.context("the server did not take `initialized`")??;
        self.generation.fetch_add(1, Ordering::SeqCst);
        if matches!(self.transport, Transport::Http(_)) {
            let task = tokio::spawn(transport::get_stream(Arc::downgrade(self)));
            if let Some(old) = self.background.lock().unwrap().replace(task) {
                old.abort();
            }
        }
        Ok(())
    }

    /// A new session after the old one expired (or the legacy stream dropped). One handshake
    /// per expiry, however many requests noticed it.
    async fn reinitialize(self: &Arc<Self>, seen: u64) -> anyhow::Result<()> {
        let _one = self.reinit.lock().await;
        if self.generation.load(Ordering::SeqCst) != seen {
            return Ok(());
        }
        match &self.transport {
            Transport::Http(http) => {
                *http.session.lock().unwrap() = None;
                *http.protocol.lock().unwrap() = None;
            }
            Transport::Legacy(_) => self.open_legacy_stream().await?,
            Transport::Stdio(_) => bail!("MCP server {} exited", self.name),
        }
        self.handshake().await.with_context(|| format!("MCP server {} did not start a new session", self.name))
    }

    /// Open the legacy event stream and wait for its `endpoint` event.
    async fn open_legacy_stream(self: &Arc<Self>) -> anyhow::Result<()> {
        let Transport::Legacy(legacy) = &self.transport else { return Ok(()) };
        let (reading, announced) = legacy.open(Arc::downgrade(self)).await?;
        if let Some(old) = self.background.lock().unwrap().replace(reading) {
            old.abort();
        }
        match tokio::time::timeout(STARTUP_TIMEOUT, announced).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(why))) => bail!("MCP server {}: {why}", self.name),
            _ => bail!("MCP server {} sent no endpoint event", self.name),
        }
    }

    /// Whether the server announced a changed tool list since the last call.
    pub fn take_tools_changed(&self) -> bool {
        self.tools_changed.swap(false, Ordering::SeqCst)
    }

    /// Whether the server announced a changed prompt list since the last call.
    pub fn take_prompts_changed(&self) -> bool {
        self.prompts_changed.swap(false, Ordering::SeqCst)
    }

    /// The server's prompt templates; empty when it offers none.
    pub async fn list_prompts(self: &Arc<Self>) -> anyhow::Result<Vec<McpPrompt>> {
        if !self.has_capability("prompts") {
            return Ok(Vec::new());
        }
        let (prompts, _) = self.list_all("prompts/list", "prompts", MAX_PAGES).await?;
        Ok(prompts
            .iter()
            .map(|p| McpPrompt {
                server: self.name.clone(),
                name: p["name"].as_str().unwrap_or_default().to_string(),
                description: p["description"].as_str().unwrap_or_default().to_string(),
                arguments: p["arguments"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| McpPromptArgument {
                        name: a["name"].as_str().unwrap_or_default().to_string(),
                        description: a["description"].as_str().unwrap_or_default().to_string(),
                        required: a["required"].as_bool().unwrap_or(false),
                    })
                    .collect(),
            })
            .collect())
    }

    /// Render a prompt into the text of one user message.
    pub async fn get_prompt(
        self: &Arc<Self>,
        name: &str,
        arguments: &BTreeMap<String, String>,
    ) -> anyhow::Result<String> {
        let result =
            self.request("prompts/get", json!({ "name": name, "arguments": arguments }), STARTUP_TIMEOUT).await?;
        let parts: Vec<String> = result["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|message| {
                let content = &message["content"];
                let text = match content["type"].as_str() {
                    Some("text") => content["text"].as_str().unwrap_or_default().to_string(),
                    Some("resource") => content["resource"]["text"].as_str().unwrap_or_default().to_string(),
                    Some(other) => format!("[{other} content omitted]"),
                    None => String::new(),
                };
                // The prompt arrives as one user message, so other roles are labeled inline.
                match message["role"].as_str() {
                    Some("user") | None => text,
                    Some(role) => format!("[{role}] {text}"),
                }
            })
            .filter(|t| !t.is_empty())
            .collect();
        if parts.is_empty() {
            bail!("MCP prompt {name} returned no text");
        }
        Ok(parts.join("\n\n"))
    }

    fn has_capability(&self, name: &str) -> bool {
        self.capabilities.lock().unwrap().get(name).is_some_and(|v| !v.is_null())
    }

    /// All tools the server offers (follows pagination).
    pub async fn list_tools(self: &Arc<Self>) -> anyhow::Result<Vec<Value>> {
        self.list_all("tools/list", "tools", MAX_PAGES).await.map(|(items, _)| items)
    }

    /// Items of a paginated list method, and whether more pages were left unread. A server cannot
    /// keep this going: the pages and the time for all of them are bounded, and a cursor that
    /// comes a second time is the end (decision D134).
    async fn list_all(
        self: &Arc<Self>,
        method: &str,
        key: &str,
        max_pages: usize,
    ) -> anyhow::Result<(Vec<Value>, bool)> {
        let pages = async {
            let mut items = Vec::new();
            let mut cursor: Option<String> = None;
            let mut seen = HashSet::new();
            for _ in 0..max_pages.min(MAX_PAGES) {
                let params = match &cursor {
                    Some(cursor) => json!({ "cursor": cursor }),
                    None => json!({}),
                };
                let page = self.request(method, params, STARTUP_TIMEOUT).await?;
                items.extend(page[key].as_array().cloned().unwrap_or_default());
                match page["nextCursor"].as_str() {
                    Some(next) if !next.is_empty() && seen.insert(next.to_string()) => cursor = Some(next.to_string()),
                    _ => return Ok((items, false)),
                }
            }
            Ok((items, true))
        };
        match tokio::time::timeout(LIST_TIMEOUT, pages).await {
            Ok(listed) => listed,
            Err(_) => bail!("MCP {method} did not end within {}s", LIST_TIMEOUT.as_secs()),
        }
    }

    /// A request, recovering as Pi does: on an expired session (the server did not run it), once
    /// more on a new session; a read-only request, once more after a transient failure.
    pub async fn request(self: &Arc<Self>, method: &str, params: Value, timeout: Duration) -> anyhow::Result<Value> {
        let generation = self.generation.load(Ordering::SeqCst);
        match self.request_once(method, params.clone(), timeout).await {
            Err(error) if needs_new_session(&error) => {
                self.reinitialize(generation).await?;
                self.request_once(method, params, timeout).await
            }
            Err(error) if read_only(method) && is_transient(&error) => {
                tokio::time::sleep(RETRY_DELAY).await;
                self.request_once(method, params, timeout).await
            }
            result => result,
        }
    }

    async fn request_once(self: &Arc<Self>, method: &str, params: Value, timeout: Duration) -> anyhow::Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        // `initialize` must not be cancelled (the specification says so): it only leaves the list.
        let given_up = (method != "initialize").then_some("the caller gave up");
        let mut waiting = InFlight { client: self, id, given_up };
        let exchange = async {
            match &self.transport {
                Transport::Stdio(stdio) => {
                    let answer = waiting.answer();
                    self.send(message).await?;
                    stdio.answer(answer, &self.name).await
                }
                Transport::Legacy(legacy) => {
                    if !legacy.open.load(Ordering::SeqCst) {
                        return Err(HttpFailure::StreamClosed.into());
                    }
                    let answer = waiting.answer();
                    self.send(message).await?;
                    match answer.await {
                        Ok(result) => result.map_err(|e| anyhow!(e)),
                        Err(_) => Err(HttpFailure::StreamClosed.into()),
                    }
                }
                Transport::Http(http) => http.exchange(self, id, &message).await,
            }
        };
        match tokio::time::timeout(timeout, exchange).await {
            Ok(result) => {
                waiting.given_up = None;
                result
            }
            Err(_) => {
                waiting.given_up = waiting.given_up.map(|_| "timeout");
                bail!("MCP {method} timed out after {}s", timeout.as_secs())
            }
        }
    }

    /// Act on a server message. Returns the result when it is the response to `expected`.
    async fn handle_inbound(&self, message: &Value, expected: Option<u64>) -> Option<Result<Value, String>> {
        match classify(message) {
            Inbound::Response { id, result } if Some(id) == expected => return Some(result),
            Inbound::Request { id, method } => {
                let reply = match method.as_str() {
                    "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    "roots/list" => json!({ "jsonrpc": "2.0", "id": id, "result": { "roots": [] } }),
                    _ => json!({
                        "jsonrpc": "2.0", "id": id,
                        "error": { "code": -32601, "message": "Method not supported by NyPi" }
                    }),
                };
                let _ = self.send(reply).await;
            }
            Inbound::Notification { method } if method == "notifications/tools/list_changed" => {
                self.tools_changed.store(true, Ordering::SeqCst);
            }
            Inbound::Notification { method } if method == "notifications/prompts/list_changed" => {
                self.prompts_changed.store(true, Ordering::SeqCst);
            }
            _ => {}
        }
        None
    }

    async fn notify(&self, method: &str, params: Value) -> anyhow::Result<()> {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params })).await
    }

    /// Send a message that expects no response (notifications, replies to server requests).
    async fn send(&self, message: Value) -> anyhow::Result<()> {
        match &self.transport {
            Transport::Stdio(stdio) => stdio.send(&message).await.with_context(|| format!("MCP server {}", self.name)),
            Transport::Http(http) => http.post(&message).await.map(drop),
            Transport::Legacy(legacy) => legacy.post(&message).await,
        }
    }
}

/// A request between being sent and being answered. However it ends, nothing waits for it
/// afterwards; one that timed out, or whose caller was dropped (a stopped tool call), is also
/// cancelled at the server, which would otherwise work on for nobody (decision D134).
struct InFlight<'a> {
    client: &'a Arc<McpClient>,
    id: u64,
    /// Why the server is told to stop; None once there is nothing to stop.
    given_up: Option<&'static str>,
}

impl InFlight<'_> {
    /// List the request, before it is sent: where its answer will come.
    fn answer(&self) -> oneshot::Receiver<Result<Value, String>> {
        let (sender, answer) = oneshot::channel();
        if let Some(pending) = self.client.transport.pending() {
            pending.lock().unwrap().insert(self.id, sender);
        }
        answer
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Some(pending) = self.client.transport.pending() {
            pending.lock().unwrap().remove(&self.id);
        }
        let (Some(reason), Ok(runtime)) = (self.given_up, tokio::runtime::Handle::try_current()) else { return };
        let (client, id) = (self.client.clone(), self.id);
        // Bounded, since it holds the client (and so the server) for as long as it takes.
        runtime.spawn(async move {
            let told = client.notify("notifications/cancelled", json!({ "requestId": id, "reason": reason }));
            let _ = tokio::time::timeout(CANCEL_TIMEOUT, told).await;
        });
    }
}

#[cfg(test)]
mod tests;
