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

use nypi_node_proto::{FabricError, FabricTransport};
use ring::hmac;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};

use crate::harness::FabricIncoming;

/// The largest request body taken.
pub const MAX_FABRIC_BODY: usize = 2 << 20;
/// The largest request head (request line and headers) taken.
const MAX_HEAD: usize = 16 << 10;
/// How long a `tools/call` waits for the hub: long enough for the user to answer an approval.
pub const FABRIC_CALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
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
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FabricEndpoint {
    fn drop(&mut self) {
        self.task.abort();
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
        let state = Arc::new(State {
            session_id: session_id.to_string(),
            key,
            expected: expected.as_ref().to_vec(),
            requests,
            waiting: Waiting::default(),
            next: AtomicU64::new(1),
        });
        let waiting = state.waiting.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let state = state.clone();
                tokio::spawn(async move {
                    let _ = serve_connection(stream, &state).await;
                });
            }
        });
        Ok(FabricEndpoint { url: format!("http://127.0.0.1:{port}/mcp"), token, waiting, task })
    }

    /// Answer request `req_id` with the hub's result or error.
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
    pub fn mcp_server(&self, name: &str, transport: FabricTransport, bridge: Option<&Path>) -> Value {
        match (transport, bridge) {
            (FabricTransport::Stdio, Some(bridge)) => json!({
                "name": name,
                "command": bridge.display().to_string(),
                "args": ["mcp-bridge", "--url", self.url],
                "env": [{ "name": AUTH_ENV, "value": self.token }],
            }),
            _ => json!({
                "type": "http",
                "name": name,
                "url": self.url,
                "headers": [{ "name": "Authorization", "value": format!("Bearer {}", self.token) }],
            }),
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
}

fn random_hex(bytes: usize) -> Result<String, ring::error::Unspecified> {
    use ring::rand::SecureRandom;
    let mut buffer = vec![0u8; bytes];
    ring::rand::SystemRandom::new().fill(&mut buffer)?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// A short random hex name part, such as a session's server name nonce.
pub fn nonce(bytes: usize) -> String {
    random_hex(bytes).unwrap_or_else(|_| format!("{:x}", std::process::id()))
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

async fn serve_connection(stream: TcpStream, state: &State) -> std::io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    loop {
        let Some((method, path, headers)) = read_head(&mut reader).await? else { return Ok(()) };
        let length: usize = header(&headers, "content-length").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        if length > MAX_FABRIC_BODY {
            send(&mut write, Reply::status("413 Payload Too Large"), true).await?;
            return Ok(());
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).await?;
        let close = header(&headers, "connection").is_some_and(|v| v.eq_ignore_ascii_case("close"));
        let reply = handle(state, &method, &path, &headers, &body).await;
        send(&mut write, reply, close).await?;
        if close {
            return Ok(());
        }
    }
}

type Headers = Vec<(String, String)>;

fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
}

async fn read_head<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Option<(String, String, Headers)>> {
    let mut size = 0;
    let mut first = String::new();
    if reader.read_line(&mut first).await? == 0 {
        return Ok(None);
    }
    size += first.len();
    let mut parts = first.split_whitespace();
    let (method, path) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        size += line.len();
        if size > MAX_HEAD {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "a request head too long"));
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    Ok(Some((method, path, headers)))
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
            let answered = tokio::time::timeout(FABRIC_CALL_TIMEOUT, answer).await;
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

        let server = endpoint.mcp_server("nypi_0a1b2c3d", FabricTransport::Http, None);
        assert_eq!(server["type"], "http");
        assert_eq!(server["headers"][0]["value"], format!("Bearer {token}"));
        let bridged =
            endpoint.mcp_server("nypi_0a1b2c3d", FabricTransport::Stdio, Some(Path::new("/usr/local/bin/nypi")));
        assert_eq!(bridged["args"], json!(["mcp-bridge", "--url", url]));
        assert_eq!(bridged["env"][0], json!({ "name": AUTH_ENV, "value": token }));
        assert!(bridged.get("type").is_none(), "stdio is the protocol's default shape");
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
}
