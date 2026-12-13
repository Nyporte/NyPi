//! The task's Fabric MCP endpoint on a device's loopback (decision D110): a minimal HTTP/1.1
//! server on `127.0.0.1` and a port of its own, for one ACP session, that takes an MCP client's
//! JSON-RPC and hands `tools/list` and `tools/call` to the hub, which judges and carries them out.
//! It answers what MCP clients send besides as they expect (as probed on agy 1.5.13): the OAuth
//! discovery `GET`s with 404, `server/discover` and any other unknown method with -32601, a
//! notification with 202 and no body. Every `POST` must carry the session's bearer token, a random
//! 256-bit value compared in constant time; the endpoint ends with its session. No HTTP crate:
//! `nypi-node` stays light enough for a phone.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nypi_node_proto::{FabricError, FabricTransport, HttpKind, McpServerConfig, NamedValue};
use ring::hmac;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::accept::accepted;
use crate::harness::FabricIncoming;
use crate::lines::read_line;

/// The largest request body taken.
pub const MAX_FABRIC_BODY: usize = 2 << 20;
/// The largest request head (request line and headers) taken.
const MAX_HEAD: usize = 16 << 10;
/// How long a `tools/call` waits for the hub: long enough for the user to answer an approval.
pub const FABRIC_CALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The JSON-RPC code of a Fabric request that ended without the hub's answer (the server's own
/// range, as "the session ended" uses).
pub const NO_ANSWER: i64 = -32000;

/// A request that never left this device: no link to the hub was up, or the link refused it. The
/// hub never saw it, so nothing ran, and the harness may ask again.
pub(crate) fn not_sent() -> FabricError {
    FabricError {
        code: NO_ANSWER,
        message: "the request was not sent: this device has no link to the hub right now, so nothing ran; \
                  try again shortly"
            .into(),
    }
}

/// A request whose link to the hub ended before its answer came (decision D161: an uncertain
/// effect is said as uncertain). The hub may have run it, or never seen it, and it is not sent
/// again: an older hub does not tell a repeated request from a new one, and a tool that writes
/// must not run twice. An answer that still comes later is dropped (`FabricEndpoint::respond`).
pub(crate) fn outcome_unknown() -> FabricError {
    FabricError {
        code: NO_ANSWER,
        message: "the link to the hub dropped before the answer came: whether the request ran is unknown, and it \
                  was not sent again; check its effects before repeating it"
            .into(),
    }
}

/// How long a kept-alive connection may sit without sending a whole request (its head and body)
/// before it is closed: an idle or stalled client does not hold a task for the session's life.
const IDLE: Duration = Duration::from_secs(120);
/// How long an answer may take to be written to a client that does not read it.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// The most connections served at once; one past them waits until another ends. An agent's calls
/// run side by side, each on a connection of its own for as long as the user takes to answer.
const MAX_CONNECTIONS: usize = 64;
/// The MCP protocol version answered when the client names none.
const DEFAULT_PROTOCOL: &str = "2025-11-25";
/// The environment variable a stdio bridge reads the token from: not named like a key or token,
/// so a sandbox's scrubbing of such variables leaves it for the bridge.
pub const AUTH_ENV: &str = "NYPI_FABRIC_AUTH";

type Waiting = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, FabricError>>>>>;

/// One session's endpoint. Dropping it stops it.
pub struct FabricEndpoint {
    pub url: String,
    token: String,
    waiting: Waiting,
    /// Ends the listener and every connection it took: an idle one at once, one in the middle of
    /// a request once it has answered it.
    stop: CancellationToken,
}

impl Drop for FabricEndpoint {
    fn drop(&mut self) {
        self.stop.cancel();
        // Whoever still waits is answered: the session is over.
        for (_, waiter) in self.waiting.lock().unwrap().drain() {
            let _ = waiter.send(Err(FabricError { code: -32000, message: "the session ended".into() }));
        }
    }
}

impl FabricEndpoint {
    /// Serve session `session_id`'s endpoint; its `tools/list` and `tools/call` go to `requests`.
    pub async fn start(
        session_id: &str,
        requests: mpsc::UnboundedSender<FabricIncoming>,
    ) -> std::io::Result<FabricEndpoint> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let token = random_hex(32).map_err(|_| std::io::Error::other("no randomness for the endpoint's token"))?;
        let rng = ring::rand::SystemRandom::new();
        let key = hmac::Key::generate(hmac::HMAC_SHA256, &rng).map_err(|_| std::io::Error::other("no randomness"))?;
        let expected = hmac::sign(&key, token.as_bytes());
        let stop = CancellationToken::new();
        let state = Arc::new(State {
            session_id: session_id.to_string(),
            key,
            expected: expected.as_ref().to_vec(),
            requests,
            waiting: Waiting::default(),
            next: AtomicU64::new(1),
            stop: stop.child_token(),
        });
        let waiting = state.waiting.clone();
        tokio::spawn(serve(listener, state));
        Ok(FabricEndpoint { url: format!("http://127.0.0.1:{port}/mcp"), token, waiting, stop })
    }

    /// Answer request `req_id` with the hub's result or error. A request already answered (its
    /// link was lost, or it timed out) is no longer waited on, and a late answer to it is dropped.
    pub fn respond(&self, req_id: &str, result: Option<Value>, error: Option<FabricError>) {
        if let Some(waiter) = self.waiting.lock().unwrap().remove(req_id) {
            let answer = match (result, error) {
                (_, Some(error)) => Err(error),
                (Some(result), None) => Ok(result),
                (None, None) => Ok(json!({})),
            };
            let _ = waiter.send(answer);
        }
    }

    /// The ACP `McpServer` that reaches this endpoint under `name`: over HTTP with the token in a
    /// header, or through `bridge mcp-bridge` with the token in its environment.
    pub fn mcp_server(&self, name: &str, transport: FabricTransport, bridge: Option<&Path>) -> McpServerConfig {
        match (transport, bridge) {
            (FabricTransport::Stdio, Some(bridge)) => McpServerConfig::Stdio {
                name: name.to_string(),
                command: bridge.display().to_string(),
                args: vec!["mcp-bridge".into(), "--url".into(), self.url.clone()],
                env: vec![NamedValue { name: AUTH_ENV.into(), value: self.token.clone() }],
            },
            _ => McpServerConfig::Http {
                kind: HttpKind::Http,
                name: name.to_string(),
                url: self.url.clone(),
                headers: vec![NamedValue { name: "Authorization".into(), value: format!("Bearer {}", self.token) }],
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn token(&self) -> &str {
        &self.token
    }
}

struct State {
    session_id: String,
    key: hmac::Key,
    expected: Vec<u8>,
    requests: mpsc::UnboundedSender<FabricIncoming>,
    waiting: Waiting,
    next: AtomicU64,
    /// Cancelled when the endpoint is dropped.
    stop: CancellationToken,
}

fn random_hex(bytes: usize) -> Result<String, ring::error::Unspecified> {
    use ring::rand::SecureRandom;
    let mut buffer = vec![0u8; bytes];
    ring::rand::SystemRandom::new().fill(&mut buffer)?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// A short random hex name part, such as a session's server name nonce. A permission request
/// naming it is answered without asking the user, so it must not be guessable: with no
/// randomness from the system there is no safe nonce, and this panics rather than fall back to
/// a predictable one.
pub fn nonce(bytes: usize) -> String {
    random_hex(bytes).expect("the system gave no random bytes for a nonce")
}

/// One HTTP response.
struct Reply {
    status: &'static str,
    body: Option<Value>,
    session: Option<String>,
}

impl Reply {
    fn status(status: &'static str) -> Reply {
        Reply { status, body: None, session: None }
    }

    fn json(body: Value) -> Reply {
        Reply { status: "200 OK", body: Some(body), session: None }
    }
}

/// Take connections until the endpoint ends, at most `MAX_CONNECTIONS` at once, then let those in
/// the middle of a request answer it.
async fn serve(listener: TcpListener, state: Arc<State>) {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let room = connections.len() < MAX_CONNECTIONS;
        let stream = tokio::select! {
            biased;
            _ = state.stop.cancelled() => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => continue,
            (stream, _) = accepted(|| listener.accept()), if room => stream,
        };
        let state = state.clone();
        connections.spawn(async move {
            let _ = serve_connection(stream, &state).await;
        });
    }
    drop(listener);
    while connections.join_next().await.is_some() {}
}

async fn serve_connection(stream: TcpStream, state: &State) -> std::io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    loop {
        // A whole request within `IDLE`, unless the endpoint ends first.
        let request = tokio::select! {
            biased;
            _ = state.stop.cancelled() => return Ok(()),
            request = tokio::time::timeout(IDLE, read_request(&mut reader)) => match request {
                Ok(request) => request,
                Err(_) => return Ok(()),
            },
        };
        let (method, path, headers, body) = match request {
            Ok(Request::Ready { method, path, headers, body }) => (method, path, headers, body),
            Ok(Request::Ended) => return Ok(()),
            Ok(Request::Refused(status)) => return send_timed(&mut write, Reply::status(status), true).await,
            Err(error) => return Err(error),
        };
        let close = header(&headers, "connection").is_some_and(|v| v.eq_ignore_ascii_case("close"));
        let reply = handle(state, &method, &path, &headers, &body).await;
        // Once the endpoint has ended, its last answer is the connection's last.
        let close = close || state.stop.is_cancelled();
        send_timed(&mut write, reply, close).await?;
        if close {
            return Ok(());
        }
    }
}

/// `send`, given up on when the client does not read it in time.
async fn send_timed<W: tokio::io::AsyncWrite + Unpin>(write: &mut W, reply: Reply, close: bool) -> std::io::Result<()> {
    tokio::time::timeout(WRITE_TIMEOUT, send(write, reply, close))
        .await
        .unwrap_or_else(|_| Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the client did not read")))
}

/// One request as read from a connection.
enum Request {
    Ready {
        method: String,
        path: String,
        headers: Headers,
        body: Vec<u8>,
    },
    /// The client closed the connection.
    Ended,
    /// The request is answered with this status and the connection closed.
    Refused(&'static str),
}

async fn read_request<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<Request> {
    let (method, path, headers) = match read_head(&mut *reader).await {
        Ok(Some(head)) => head,
        Ok(None) => return Ok(Request::Ended),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            return Ok(Request::Refused("431 Request Header Fields Too Large"));
        }
        Err(error) => return Err(error),
    };
    let chunked = header(&headers, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let body = if chunked {
        match read_chunked(&mut *reader).await {
            Ok(body) => body,
            Err(Framing::TooLarge) => return Ok(Request::Refused("413 Payload Too Large")),
            Err(Framing::Malformed) => return Ok(Request::Refused("400 Bad Request")),
            Err(Framing::Io(error)) => return Err(error),
        }
    } else {
        let length: usize = header(&headers, "content-length").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        if length > MAX_FABRIC_BODY {
            return Ok(Request::Refused("413 Payload Too Large"));
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).await?;
        body
    };
    Ok(Request::Ready { method, path, headers, body })
}

type Headers = Vec<(String, String)>;

fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
}

/// What ends a line of a request, left off by `read_line` and counted towards its limit.
const LINE_END: usize = 2;

async fn read_head<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Option<(String, String, Headers)>> {
    let Some(first) = read_line(reader, MAX_HEAD).await? else { return Ok(None) };
    let mut size = first.len() + LINE_END;
    let mut parts = first.split_whitespace();
    let (method, path) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
    let mut headers = Vec::new();
    loop {
        let Some(line) = read_line(reader, MAX_HEAD.saturating_sub(size)).await? else { return Ok(None) };
        size += line.len() + LINE_END;
        if size > MAX_HEAD {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "a request head too long"));
        }
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    Ok(Some((method, path, headers)))
}

/// Why a chunked body was not taken.
enum Framing {
    TooLarge,
    Malformed,
    Io(std::io::Error),
}

/// A `Transfer-Encoding: chunked` body (RFC 9112 section 7.1), decoded: no more than
/// `MAX_FABRIC_BODY` bytes in all, each size line and trailer line bounded.
async fn read_chunked<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Result<Vec<u8>, Framing> {
    const SIZE_LINE: usize = 1024;
    let io = Framing::Io;
    let mut body = Vec::new();
    loop {
        let line = match read_line(reader, SIZE_LINE).await {
            Ok(Some(line)) => line,
            Ok(None) => return Err(Framing::Malformed),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => return Err(Framing::Malformed),
            Err(error) => return Err(io(error)),
        };
        // The size, before any extension (`;name=value`).
        let size = line.split(';').next().unwrap_or_default().trim();
        let Ok(size) = usize::from_str_radix(size, 16) else { return Err(Framing::Malformed) };
        if size == 0 {
            break;
        }
        if body.len().saturating_add(size) > MAX_FABRIC_BODY {
            return Err(Framing::TooLarge);
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..]).await.map_err(io)?;
        let mut end = [0u8; 2];
        reader.read_exact(&mut end).await.map_err(io)?;
        if &end != b"\r\n" {
            return Err(Framing::Malformed);
        }
    }
    // Trailer lines, up to the empty one.
    let mut trailers = 0;
    loop {
        let line = match read_line(reader, MAX_HEAD).await {
            Ok(Some(line)) => line,
            Ok(None) => return Err(Framing::Malformed),
            Err(_) => return Err(Framing::Malformed),
        };
        trailers += line.len() + LINE_END;
        if trailers > MAX_HEAD {
            return Err(Framing::Malformed);
        }
        if line.is_empty() {
            return Ok(body);
        }
    }
}

async fn send<W: tokio::io::AsyncWrite + Unpin>(write: &mut W, reply: Reply, close: bool) -> std::io::Result<()> {
    let body = reply.body.map(|body| body.to_string()).unwrap_or_default();
    let mut head = format!("HTTP/1.1 {}\r\nContent-Length: {}\r\n", reply.status, body.len());
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    if let Some(session) = reply.session {
        head.push_str(&format!("Mcp-Session-Id: {session}\r\n"));
    }
    head.push_str(if close { "Connection: close\r\n\r\n" } else { "Connection: keep-alive\r\n\r\n" });
    write.write_all(head.as_bytes()).await?;
    write.write_all(body.as_bytes()).await?;
    write.flush().await
}

async fn handle(state: &State, method: &str, path: &str, headers: &Headers, body: &[u8]) -> Reply {
    let route = path.split('?').next().unwrap_or_default();
    match (method, route) {
        // OAuth discovery: there is none, and saying so lets the client go on with the bearer.
        ("GET", route) if route.starts_with("/.well-known/oauth-protected-resource") => Reply::status("404 Not Found"),
        ("GET", "/mcp") => Reply::status("405 Method Not Allowed"),
        ("POST", "/mcp") => {
            if !authorized(state, header(headers, "authorization")) {
                return Reply::status("401 Unauthorized");
            }
            let Ok(message) = serde_json::from_slice::<Value>(body) else {
                return Reply::json(rpc_error(Value::Null, -32700, "Parse error"));
            };
            rpc(state, message).await
        }
        _ => Reply::status("404 Not Found"),
    }
}

fn authorized(state: &State, given: Option<&str>) -> bool {
    let Some(token) = given.and_then(|value| value.strip_prefix("Bearer ").or_else(|| value.strip_prefix("bearer ")))
    else {
        return false;
    };
    hmac::verify(&state.key, token.trim().as_bytes(), &state.expected).is_ok()
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

async fn rpc(state: &State, message: Value) -> Reply {
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    if id.is_null() {
        // A notification (`notifications/initialized`, ...): taken, never answered.
        return Reply::status("202 Accepted");
    }
    let method = message["method"].as_str().unwrap_or_default();
    match method {
        "initialize" => {
            let version = message["params"]["protocolVersion"].as_str().unwrap_or(DEFAULT_PROTOCOL);
            let result = json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "nypi-fabric", "version": env!("CARGO_PKG_VERSION") },
            });
            Reply {
                status: "200 OK",
                body: Some(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
                session: Some(state.session_id.clone()),
            }
        }
        "ping" => Reply::json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" | "tools/call" => {
            let req_id = format!("r-{}", state.next.fetch_add(1, Ordering::SeqCst));
            let (sender, answer) = oneshot::channel();
            state.waiting.lock().unwrap().insert(req_id.clone(), sender);
            let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
            let request = FabricIncoming { req_id: req_id.clone(), method: method.to_string(), params };
            if state.requests.send(request).is_err() {
                state.waiting.lock().unwrap().remove(&req_id);
                return Reply::json(rpc_error(id, -32000, "the session ended"));
            }
            // The endpoint's end answers whoever waits; one that registered as it ended is
            // answered by the cancellation instead of waiting out the timeout.
            let answered = tokio::select! {
                answered = tokio::time::timeout(FABRIC_CALL_TIMEOUT, answer) => answered,
                _ = state.stop.cancelled() => return Reply::json(rpc_error(id, -32000, "the session ended")),
            };
            state.waiting.lock().unwrap().remove(&req_id);
            match answered {
                Ok(Ok(Ok(result))) => Reply::json(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
                Ok(Ok(Err(error))) => Reply::json(rpc_error(id, error.code, &error.message)),
                Ok(Err(_)) => Reply::json(rpc_error(id, -32000, "the session ended")),
                Err(_) => Reply::json(rpc_error(id, -32000, "no answer in time")),
            }
        }
        // `server/discover` and anything else: the client falls back to `initialize`.
        _ => Reply::json(rpc_error(id, -32601, "Method not found")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    /// One request over a fresh connection: the status line, the headers' text, and the body.
    async fn request(
        url: &str,
        method: &str,
        path: &str,
        auth: Option<&str>,
        body: Option<Value>,
    ) -> (String, String, String) {
        let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
        let mut stream = TcpStream::connect(address).await.unwrap();
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        let auth = auth.map(|token| format!("Authorization: Bearer {token}\r\n")).unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.lines().next().unwrap().to_string();
        (status, head.to_string(), body.to_string())
    }

    #[tokio::test]
    async fn the_endpoint_answers_as_mcp_clients_expect_and_only_with_its_token() {
        let (requests, mut asked) = mpsc::unbounded_channel();
        let endpoint = Arc::new(FabricEndpoint::start("a-1", requests).await.unwrap());
        assert!(endpoint.url.starts_with("http://127.0.0.1:") && endpoint.url.ends_with("/mcp"));
        let token = endpoint.token().to_string();
        assert_eq!(token.len(), 64);
        let url = endpoint.url.clone();

        let call =
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } });
        let (status, _, _) = request(&url, "POST", "/mcp", None, Some(call.clone())).await;
        assert_eq!(status, "HTTP/1.1 401 Unauthorized");
        let (status, _, _) = request(&url, "POST", "/mcp", Some("wrong"), Some(call.clone())).await;
        assert_eq!(status, "HTTP/1.1 401 Unauthorized");
        let (status, _, _) = request(&url, "GET", "/.well-known/oauth-protected-resource/mcp", None, None).await;
        assert_eq!(status, "HTTP/1.1 404 Not Found");
        let (status, _, _) = request(&url, "GET", "/.well-known/oauth-protected-resource", None, None).await;
        assert_eq!(status, "HTTP/1.1 404 Not Found");
        let (status, _, _) = request(&url, "GET", "/mcp", None, None).await;
        assert_eq!(status, "HTTP/1.1 405 Method Not Allowed");

        let discover = json!({ "jsonrpc": "2.0", "id": 0, "method": "server/discover" });
        let (_, _, body) = request(&url, "POST", "/mcp", Some(&token), Some(discover)).await;
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["error"]["code"], -32601);
        let (status, head, body) = request(&url, "POST", "/mcp", Some(&token), Some(call)).await;
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert!(head.contains("Mcp-Session-Id: a-1"), "{head}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(body["result"]["serverInfo"]["name"], "nypi-fabric");
        let initialized = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        let (status, _, body) = request(&url, "POST", "/mcp", Some(&token), Some(initialized)).await;
        assert_eq!((status.as_str(), body.as_str()), ("HTTP/1.1 202 Accepted", ""));

        // tools/list and tools/call go to the hub and come back.
        let answering = tokio::spawn({
            let endpoint = endpoint.clone();
            async move {
                for _ in 0..2 {
                    let request = asked.recv().await.unwrap();
                    match request.method.as_str() {
                        "tools/list" => {
                            endpoint.respond(&request.req_id, Some(json!({ "tools": [{ "name": "nypi_read" }] })), None)
                        }
                        _ => {
                            assert_eq!(request.params["name"], "nypi_read");
                            endpoint.respond(
                                &request.req_id,
                                None,
                                Some(FabricError { code: -32602, message: "no device".into() }),
                            )
                        }
                    }
                }
            }
        });
        let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" });
        let (_, _, body) = request(&url, "POST", "/mcp", Some(&token), Some(list)).await;
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["result"]["tools"][0]["name"], "nypi_read");
        let call = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "nypi_read", "arguments": {} } });
        let (_, _, body) = request(&url, "POST", "/mcp", Some(&token), Some(call)).await;
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["error"]["message"], "no device");
        answering.await.unwrap();

        // The very JSON `session/new` took when this was built as a `Value`.
        let server = endpoint.mcp_server("nypi_0a1b2c3d", FabricTransport::Http, None).to_value();
        assert_eq!(
            server,
            json!({ "type": "http", "name": "nypi_0a1b2c3d", "url": url,
                    "headers": [{ "name": "Authorization", "value": format!("Bearer {token}") }] })
        );
        let bridged = endpoint
            .mcp_server("nypi_0a1b2c3d", FabricTransport::Stdio, Some(Path::new("/usr/local/bin/nypi")))
            .to_value();
        assert_eq!(
            bridged,
            json!({ "name": "nypi_0a1b2c3d", "command": "/usr/local/bin/nypi",
                    "args": ["mcp-bridge", "--url", url], "env": [{ "name": AUTH_ENV, "value": token }] })
        );
        assert!(bridged.get("type").is_none(), "stdio is the protocol's default shape");
        // Stdio with no program to run falls back to HTTP.
        assert_eq!(endpoint.mcp_server("nypi_0a1b2c3d", FabricTransport::Stdio, None).to_value(), server);
    }

    #[tokio::test]
    async fn a_request_still_waiting_is_answered_when_the_session_ends() {
        let (requests, mut asked) = mpsc::unbounded_channel();
        let endpoint = FabricEndpoint::start("a-2", requests).await.unwrap();
        let (url, token) = (endpoint.url.clone(), endpoint.token().to_string());
        let pending = tokio::spawn(async move {
            let call = json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": { "name": "nypi_bash" } });
            request(&url, "POST", "/mcp", Some(&token), Some(call)).await
        });
        assert_eq!(asked.recv().await.unwrap().method, "tools/call");
        drop(endpoint);
        let (_, _, body) = pending.await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["error"]["message"], "the session ended");
    }

    /// A connection kept alive with no request in it ends with its endpoint, not with the
    /// process: dropping the endpoint closes it.
    #[tokio::test]
    async fn an_idle_connection_ends_with_its_endpoint() {
        let (requests, _asked) = mpsc::unbounded_channel();
        let endpoint = FabricEndpoint::start("a-4", requests).await.unwrap();
        let address = endpoint.url.trim_start_matches("http://").split('/').next().unwrap().to_string();
        let mut stream = TcpStream::connect(address).await.unwrap();
        // A request that keeps the connection open, answered; then nothing more is sent.
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let head = format!(
            "POST /mcp HTTP/1.1\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n",
            endpoint.token(),
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
        let mut first = vec![0u8; 512];
        let read = stream.read(&mut first).await.unwrap();
        assert!(String::from_utf8_lossy(&first[..read]).contains("keep-alive"));
        drop(endpoint);
        let mut rest = Vec::new();
        let ended = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut rest)).await;
        assert!(ended.is_ok(), "the connection was closed when the endpoint ended");
    }

    /// Connections past the limit wait for one to end, and are then answered (decision D134).
    #[tokio::test]
    async fn connections_past_the_limit_wait_for_one_to_end() {
        let (requests, _asked) = mpsc::unbounded_channel();
        let endpoint = FabricEndpoint::start("a-5", requests).await.unwrap();
        let address = endpoint.url.trim_start_matches("http://").split('/').next().unwrap().to_string();
        let mut idle = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            idle.push(TcpStream::connect(&address).await.unwrap());
        }
        let mut asked = Box::pin(request(&endpoint.url, "GET", "/mcp", None, None));
        let early = tokio::time::timeout(Duration::from_millis(200), &mut asked).await;
        assert!(early.is_err(), "not taken beside the others");
        idle.pop();
        let answered = tokio::time::timeout(Duration::from_secs(5), asked).await.expect("taken once there was room");
        assert!(answered.0.contains("405"), "{}", answered.0);
    }

    /// One raw request over a fresh connection: the whole answer.
    async fn raw(url: &str, request: Vec<u8>) -> String {
        let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(&request).await.unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer).await;
        answer
    }

    #[tokio::test]
    async fn a_chunked_body_is_taken_and_framing_beyond_the_limits_is_refused() {
        let (requests, mut asked) = mpsc::unbounded_channel();
        let endpoint = Arc::new(FabricEndpoint::start("a-3", requests).await.unwrap());
        let (url, token) = (endpoint.url.clone(), endpoint.token().to_string());
        let head = |extra: &str| {
            format!(
                "POST /mcp HTTP/1.1\r\nAuthorization: Bearer {token}\r\nTransfer-Encoding: chunked\r\n{extra}Connection: close\r\n\r\n"
            )
        };

        // Several chunks, an extension, and a trailer: one request.
        let body = r#"{"jsonrpc":"2.0","id":5,"method":"tools/list"}"#;
        let (a, b) = body.split_at(20);
        let mut request = head("").into_bytes();
        request.extend(
            format!("{:x};note=1\r\n{a}\r\n{:x}\r\n{b}\r\n0\r\nX-Trailer: yes\r\n\r\n", a.len(), b.len()).into_bytes(),
        );
        let answering = tokio::spawn({
            let endpoint = endpoint.clone();
            async move {
                let request = asked.recv().await.unwrap();
                endpoint.respond(&request.req_id, Some(json!({ "tools": [] })), None);
            }
        });
        let answer = raw(&url, request).await;
        assert!(answer.starts_with("HTTP/1.1 200 OK") && answer.contains("\"tools\""), "{answer}");
        answering.await.unwrap();

        // More than the endpoint takes, in chunks: refused before it is read.
        let mut request = head("").into_bytes();
        request.extend(format!("{:x}\r\n", MAX_FABRIC_BODY + 1).into_bytes());
        assert!(raw(&url, request).await.starts_with("HTTP/1.1 413"));
        // A chunk size that is not one, and a chunk without its line end.
        let mut request = head("").into_bytes();
        request.extend(b"zz\r\nhello\r\n0\r\n\r\n");
        assert!(raw(&url, request).await.starts_with("HTTP/1.1 400"));
        let mut request = head("").into_bytes();
        request.extend(b"5\r\nhelloXX0\r\n\r\n");
        assert!(raw(&url, request).await.starts_with("HTTP/1.1 400"));
        // A request line longer than a head may be.
        let long = format!("POST /{} HTTP/1.1\r\n\r\n", "a".repeat(MAX_HEAD + 10));
        assert!(raw(&url, long.into_bytes()).await.starts_with("HTTP/1.1 431"));
    }
}
