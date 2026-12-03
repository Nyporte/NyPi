//! The MCP client against servers played on loopback and over stdio.

use std::collections::HashMap;

use nypi_agent::ToolContext;

use super::*;

/// A tiny MCP server in Python: one `add` tool.
const MOCK_SERVER: &str = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    m = msg["method"]
    if m == "initialize":
        result = {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "mock", "version": "1"}}
    elif m == "tools/list":
        result = {"tools": [{"name": "add", "description": "Add two numbers", "inputSchema": {"type": "object", "properties": {"a": {"type": "number"}, "b": {"type": "number"}}, "required": ["a", "b"]}}]}
    elif m == "tools/call":
        a = msg["params"]["arguments"]
        result = {"content": [{"type": "text", "text": str(a["a"] + a["b"])}]}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": -32601, "message": "nope"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#;

/// A stdio server runs where every program the agent can start runs: it cannot write NyPi's
/// files or a project's `.nypi`, nor read its keys, and it keeps the `env` it was given.
#[tokio::test]
async fn a_stdio_server_runs_inside_the_sandbox() {
    let user = tempfile::tempdir().unwrap();
    let user = crate::protected::real_path(user.path());
    let home = user.join(".nypi");
    let work = user.join("work");
    std::fs::create_dir_all(work.join(".nypi")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("auth.json"), "sk-very-secret").unwrap();
    let protected = crate::protected::Protected::from_parts(&home, None, Vec::new(), vec![home.join("auth.json")]);
    let (sandbox, problem) = Sandbox::detect(&Default::default(), &protected);
    if !sandbox.is_active() {
        eprintln!("skipped: no sandbox here ({problem:?})");
        return;
    }
    let script = "echo \"$GIVEN $(cat ../.nypi/auth.json 2>/dev/null)\" > seen.txt; \
                  echo x > ../.nypi/settings.json; echo x > .nypi/settings.json; echo done > done.txt";
    let config = McpServerConfig {
        command: "sh".into(),
        args: vec!["-c".into(), script.into()],
        cwd: Some(work.display().to_string()),
        env: BTreeMap::from([("GIVEN".to_string(), "given".to_string())]),
        ..Default::default()
    };
    // It is no MCP server: it only runs its script, so its handshake is not waited for.
    let done = async {
        while !work.join("done.txt").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        _ = McpClient::connect("probe", &config, &sandbox) => {}
        _ = done => {}
    }
    // A program that is not there is an error at once, though the sandbox itself starts.
    let missing = McpServerConfig { command: "/nonexistent/server".into(), ..Default::default() };
    let refused = tokio::time::timeout(Duration::from_secs(10), McpClient::connect("gone", &missing, &sandbox));
    let error = format!("{:#}", refused.await.expect("told at once").err().unwrap());
    assert!(error.contains("/nonexistent/server"), "{error}");
    assert_eq!(std::fs::read_to_string(work.join("seen.txt")).unwrap().trim(), "given");
    assert!(work.join("done.txt").exists(), "its own work goes on");
    assert!(!home.join("settings.json").exists() && !work.join(".nypi/settings.json").exists());
}

#[tokio::test]
async fn connects_lists_and_calls_tools() {
    if std::process::Command::new("python3").arg("--version").output().is_err() {
        eprintln!("python3 not available; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("server.py");
    std::fs::write(&script, MOCK_SERVER).unwrap();
    let mut servers = BTreeMap::new();
    servers.insert(
        "calc".to_string(),
        McpServerConfig { command: "python3".into(), args: vec![script.display().to_string()], ..Default::default() },
    );
    servers
        .insert("broken".to_string(), McpServerConfig { command: "/nonexistent/server".into(), ..Default::default() });
    let connections = connect_all(&servers, &Sandbox::default()).await;
    let errors = connections.errors;
    let tools: Vec<_> = connections.servers.into_iter().flat_map(|(_, tools)| tools).collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].definition().name, "mcp__calc__add");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = ToolContext::new("c".into(), "add".into(), tokio_util::sync::CancellationToken::new(), tx);
    let output = tools[0].execute(json!({ "a": 2, "b": 3 }), ctx).await.unwrap();
    assert_eq!(nypi_ai::text_of(&output.content), "5");
}

/// Mock Streamable HTTP server. Records (method or "reply", session header, protocol header).
async fn mock_http_server(seen: Arc<std::sync::Mutex<Vec<(String, String, String)>>>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let listed = Arc::new(AtomicU64::new(0));
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let seen = seen.clone();
            let listed = listed.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, body) = loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buffer).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))
                            })
                            .unwrap_or(0usize);
                        if body.len() >= length {
                            break (head.to_lowercase(), body.to_string());
                        }
                    }
                };
                let header = |name: &str| {
                    head.lines()
                        .find_map(|l| l.strip_prefix(&format!("{name}:")).map(|v| v.trim().to_string()))
                        .unwrap_or_default()
                };
                let message: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let method = message["method"].as_str().unwrap_or("reply").to_string();
                seen.lock().unwrap().push((method.clone(), header("mcp-session-id"), header("mcp-protocol-version")));
                let id = message["id"].clone();
                let respond = |result: Value| json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
                let sse = |events: Vec<String>| {
                    let body: String = events.iter().map(|e| format!("event: message\ndata: {e}\n\n")).collect();
                    format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}")
                };
                let json_reply = |payload: String, extra: &str| {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    )
                };
                let tool = |name: &str| json!({ "name": name, "inputSchema": { "type": "object", "properties": {} } });
                let response = match method.as_str() {
                    "initialize" => json_reply(
                        respond(json!({
                            "protocolVersion": "2025-06-18",
                            "capabilities": { "tools": { "listChanged": true }, "resources": {}, "prompts": {} },
                            "serverInfo": { "name": "mock", "version": "1" }
                        })),
                        "Mcp-Session-Id: s-1\r\n",
                    ),
                    "tools/list" => {
                        let tools = if listed.fetch_add(1, Ordering::SeqCst) == 0 {
                            vec![tool("add")]
                        } else {
                            vec![tool("add"), tool("mul")]
                        };
                        sse(vec![respond(json!({ "tools": tools }))])
                    }
                    "tools/call" => sse(vec![
                        json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }).to_string(),
                        json!({ "jsonrpc": "2.0", "id": "srv-1", "method": "ping" }).to_string(),
                        respond(json!({ "content": [{ "type": "text", "text": "5" }] })),
                    ]),
                    "resources/list" => json_reply(
                        respond(
                            json!({ "resources": [{ "uri": "file:///notes.txt", "name": "notes", "mimeType": "text/plain" }] }),
                        ),
                        "",
                    ),
                    "prompts/list" => json_reply(
                        respond(json!({ "prompts": [{
                            "name": "review", "description": "Review a file",
                            "arguments": [{ "name": "file", "required": true }]
                        }] })),
                        "",
                    ),
                    "prompts/get" => json_reply(
                        respond(json!({ "messages": [
                            { "role": "user", "content": { "type": "text",
                              "text": format!("Please review {}", message["params"]["arguments"]["file"].as_str().unwrap_or("?")) } }
                        ] })),
                        "",
                    ),
                    "resources/read" => json_reply(
                        respond(json!({ "contents": [{ "uri": "file:///notes.txt", "text": "hello notes" }] })),
                        "",
                    ),
                    _ => "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                };
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://{addr}/mcp")
}

#[tokio::test]
async fn streamable_http_sessions_streams_resources_and_tool_changes() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let url = mock_http_server(seen.clone()).await;
    let mut servers = BTreeMap::new();
    servers.insert("remote".to_string(), McpServerConfig { url: Some(url), ..Default::default() });
    let connections = connect_all(&servers, &Sandbox::default()).await;
    assert!(connections.errors.is_empty(), "{:?}", connections.errors);
    let (client, tools) = connections.servers.into_iter().next().unwrap();
    let names: Vec<String> = tools.iter().map(|t| t.definition().name).collect();
    assert_eq!(names, ["mcp__remote__add", "mcp__remote__list_resources", "mcp__remote__read_resource"]);

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let ctx = || ToolContext::new("c".into(), "t".into(), tokio_util::sync::CancellationToken::new(), tx.clone());
    let output = tools[0].execute(json!({}), ctx()).await.unwrap();
    assert_eq!(nypi_ai::text_of(&output.content), "5");
    assert!(client.take_tools_changed(), "list_changed seen in the call's stream");
    let listing = tools[1].execute(json!({}), ctx()).await.unwrap();
    assert!(nypi_ai::text_of(&listing.content).contains("file:///notes.txt — notes (text/plain)"));
    let read = tools[2].execute(json!({ "uri": "file:///notes.txt" }), ctx()).await.unwrap();
    assert_eq!(nypi_ai::text_of(&read.content), "hello notes");
    let prompts = client.list_prompts().await.unwrap();
    assert_eq!(prompts.len(), 1);
    let arguments = parse_prompt_arguments(&prompts[0], "src/main.rs").unwrap();
    assert_eq!(client.get_prompt("review", &arguments).await.unwrap(), "Please review src/main.rs");
    let refreshed: Vec<String> = server_tools(&client).await.unwrap().iter().map(|t| t.definition().name).collect();
    assert!(refreshed.contains(&"mcp__remote__mul".to_string()));

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[0], ("initialize".into(), String::new(), String::new()));
    assert!(seen[1..].iter().all(|(_, session, version)| session == "s-1" && version == "2025-06-18"), "{seen:?}");
    assert!(seen.iter().any(|(method, _, _)| method == "reply"), "ping answered: {seen:?}");
}

/// One HTTP request as the mock sees it.
struct Req {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

enum Reply {
    Raw(String),
    /// An SSE response kept open, fed with ready-made event text until the sender drops.
    Stream(tokio::sync::mpsc::UnboundedReceiver<String>),
}

type Handler = Arc<dyn Fn(Req) -> Reply + Send + Sync>;

async fn serve(handler: Handler) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let handler = handler.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, body) = loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buffer).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))
                            })
                            .unwrap_or(0usize);
                        if body.len() >= length {
                            break (head.to_string(), body.to_string());
                        }
                    }
                };
                let mut lines = head.lines();
                let mut first = lines.next().unwrap_or_default().split_whitespace();
                let (method, path) =
                    (first.next().unwrap_or_default().to_string(), first.next().unwrap_or_default().to_string());
                let headers = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string()))
                    .collect();
                let body = serde_json::from_str(&body).unwrap_or(Value::Null);
                match handler(Req { method, path, headers, body }) {
                    Reply::Raw(raw) => {
                        let _ = socket.write_all(raw.as_bytes()).await;
                    }
                    Reply::Stream(mut events) => {
                        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                        let _ = socket.write_all(head.as_bytes()).await;
                        while let Some(event) = events.recv().await {
                            if socket.write_all(event.as_bytes()).await.is_err() {
                                return;
                            }
                        }
                    }
                }
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://{addr}/mcp")
}

fn json_reply(body: &Value, extra: &str) -> Reply {
    let body = body.to_string();
    Reply::Raw(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ))
}

fn status(code: &str) -> Reply {
    Reply::Raw(format!("HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"))
}

fn init_result(id: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": {
        "protocolVersion": "2025-06-18", "capabilities": { "tools": {} }, "serverInfo": { "name": "mock", "version": "1" }
    } })
}

fn tools_result(id: &Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": [{ "name": "add", "inputSchema": { "type": "object" } }] } })
}

#[tokio::test]
async fn an_expired_session_is_reinitialized_and_the_request_retried() {
    let log = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sessions = Arc::new(AtomicU64::new(0));
    let expired_once = Arc::new(AtomicBool::new(false));
    let (seen, made, once) = (log.clone(), sessions.clone(), expired_once.clone());
    let url = serve(Arc::new(move |req: Req| {
        let session = req.headers.get("mcp-session-id").cloned().unwrap_or_default();
        if req.method == "GET" {
            return status("405 Method Not Allowed");
        }
        let method = req.body["method"].as_str().unwrap_or("reply").to_string();
        seen.lock().unwrap().push(format!("{method} {session}"));
        match method.as_str() {
            "initialize" => {
                let n = made.fetch_add(1, Ordering::SeqCst) + 1;
                json_reply(&init_result(&req.body["id"]), &format!("Mcp-Session-Id: s-{n}\r\n"))
            }
            "tools/list" if session == "s-1" && !once.swap(true, Ordering::SeqCst) => status("404 Not Found"),
            "tools/list" => json_reply(&tools_result(&req.body["id"]), ""),
            _ => status("202 Accepted"),
        }
    }))
    .await;
    let config = McpServerConfig { url: Some(url), ..Default::default() };
    let client = McpClient::connect("remote", &config, &Sandbox::default()).await.unwrap();
    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools[0]["name"], "add");
    let log = log.lock().unwrap().clone();
    assert_eq!(
        log,
        [
            "initialize ",
            "notifications/initialized s-1",
            "tools/list s-1",
            "initialize ",
            "notifications/initialized s-2",
            "tools/list s-2"
        ],
        "a new session, then the same request once more"
    );
}

#[tokio::test]
async fn the_get_stream_delivers_notifications_and_resumes() {
    let gets = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = gets.clone();
    let url = serve(Arc::new(move |req: Req| {
        if req.method == "GET" {
            let mut gets = seen.lock().unwrap();
            gets.push(req.headers.get("last-event-id").cloned().unwrap_or_default());
            if gets.len() > 1 {
                return status("405 Method Not Allowed");
            }
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let note = json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" });
            tx.send(format!("retry: 50\nid: 7\nevent: message\ndata: {note}\n\n")).unwrap();
            return Reply::Stream(rx);
        }
        match req.body["method"].as_str() {
            Some("initialize") => json_reply(&init_result(&req.body["id"]), "Mcp-Session-Id: s-1\r\n"),
            _ => status("202 Accepted"),
        }
    }))
    .await;
    let config = McpServerConfig { url: Some(url), ..Default::default() };
    let client = McpClient::connect("remote", &config, &Sandbox::default()).await.unwrap();
    for _ in 0..100 {
        if gets.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(client.take_tools_changed(), "a notification outside any request");
    assert_eq!(gets.lock().unwrap().clone(), ["", "7"], "the reconnect resumes after the last event");
}

#[tokio::test]
async fn a_broken_response_stream_resumes_where_it_stopped() {
    let resumed = Arc::new(std::sync::Mutex::new(None::<String>));
    let asked = Arc::new(std::sync::Mutex::new(Value::Null));
    let (seen, request) = (resumed.clone(), asked.clone());
    let url = serve(Arc::new(move |req: Req| {
        if req.method == "GET" {
            let Some(last) = req.headers.get("last-event-id").cloned() else {
                return status("405 Method Not Allowed");
            };
            *seen.lock().unwrap() = Some(last);
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let id = request.lock().unwrap().clone();
            tx.send(format!("id: 4\nevent: message\ndata: {}\n\n", tools_result(&id))).unwrap();
            return Reply::Stream(rx);
        }
        match req.body["method"].as_str() {
            Some("initialize") => json_reply(&init_result(&req.body["id"]), "Mcp-Session-Id: s-1\r\n"),
            Some("tools/list") => {
                *request.lock().unwrap() = req.body["id"].clone();
                // A progress event, then the stream drops before the response.
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                let note = json!({ "jsonrpc": "2.0", "method": "notifications/progress", "params": {} });
                tx.send(format!("retry: 10\nid: 3\nevent: message\ndata: {note}\n\n")).unwrap();
                Reply::Stream(rx)
            }
            _ => status("202 Accepted"),
        }
    }))
    .await;
    let config = McpServerConfig { url: Some(url), ..Default::default() };
    let client = McpClient::connect("remote", &config, &Sandbox::default()).await.unwrap();
    assert_eq!(client.list_tools().await.unwrap()[0]["name"], "add");
    assert_eq!(resumed.lock().unwrap().as_deref(), Some("3"));
}

#[tokio::test]
async fn a_legacy_sse_server_is_found_and_reconnected() {
    let streams = Arc::new(std::sync::Mutex::new(Vec::<tokio::sync::mpsc::UnboundedSender<String>>::new()));
    let posts = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let opened = Arc::new(AtomicU64::new(0));
    let (open, seen) = (streams.clone(), posts.clone());
    let url = serve(Arc::new(move |req: Req| match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/mcp") => status("405 Method Not Allowed"),
        ("GET", "/mcp") => {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let sid = opened.fetch_add(1, Ordering::SeqCst) + 1;
            tx.send(format!("event: endpoint\ndata: /messages?sid={sid}\n\n")).unwrap();
            open.lock().unwrap().push(tx);
            Reply::Stream(rx)
        }
        ("POST", path) => {
            seen.lock().unwrap().push(format!("{path} {}", req.body["method"].as_str().unwrap_or("reply")));
            let reply = match req.body["method"].as_str() {
                Some("initialize") => Some(init_result(&req.body["id"])),
                Some("tools/list") => Some(tools_result(&req.body["id"])),
                _ => None,
            };
            if let Some(reply) = reply
                && let Some(stream) = open.lock().unwrap().last()
            {
                let _ = stream.send(format!("event: message\ndata: {reply}\n\n"));
            }
            status("202 Accepted")
        }
        _ => status("404 Not Found"),
    }))
    .await;
    let config = McpServerConfig { url: Some(url), ..Default::default() };
    let client = McpClient::connect("old", &config, &Sandbox::default()).await.unwrap();
    assert_eq!(client.list_tools().await.unwrap()[0]["name"], "add");

    streams.lock().unwrap().remove(0);
    for _ in 0..100 {
        if let Transport::Legacy(legacy) = &client.transport
            && !legacy.open.load(Ordering::SeqCst)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(client.list_tools().await.unwrap()[0]["name"], "add", "a new stream and session");
    let posts = posts.lock().unwrap().clone();
    assert_eq!(
        posts,
        [
            "/messages?sid=1 initialize",
            "/messages?sid=1 notifications/initialized",
            "/messages?sid=1 tools/list",
            "/messages?sid=2 initialize",
            "/messages?sid=2 notifications/initialized",
            "/messages?sid=2 tools/list"
        ]
    );
}

#[test]
fn expands_secrets_in_headers() {
    // SAFETY: test-only variable with a unique name; no other thread reads it.
    unsafe { std::env::set_var("NYPI_TEST_MCP_TOKEN", "abc") };
    assert_eq!(crate::config::expand_secrets("Bearer ${NYPI_TEST_MCP_TOKEN}").unwrap(), "Bearer abc");
    assert!(crate::config::expand_secrets("${NYPI_TEST_MCP_UNSET_VAR}").is_err());
    assert_eq!(crate::config::expand_secrets("plain").unwrap(), "plain");
}

#[test]
fn parses_prompt_arguments() {
    let prompt = |names: &[(&str, bool)]| McpPrompt {
        server: "s".into(),
        name: "p".into(),
        description: String::new(),
        arguments: names
            .iter()
            .map(|(n, r)| McpPromptArgument { name: n.to_string(), description: String::new(), required: *r })
            .collect(),
    };
    let two = prompt(&[("file", true), ("focus", false)]);
    let parsed = parse_prompt_arguments(&two, r#"file=a.rs focus="error handling""#).unwrap();
    assert_eq!(parsed["focus"], "error handling");
    assert!(parse_prompt_arguments(&two, "a.rs").unwrap_err().contains("key=value"));
    assert!(parse_prompt_arguments(&two, "focus=x").unwrap_err().contains("Missing required argument(s): file"));
    let one = prompt(&[("topic", true)]);
    assert_eq!(parse_prompt_arguments(&one, "the release plan").unwrap()["topic"], "the release plan");
    assert!(parse_prompt_arguments(&prompt(&[]), "").unwrap().is_empty());
}

/// Wait until `met`, for at most ten seconds.
async fn until(what: &str, met: impl Fn() -> bool) {
    for _ in 0..1000 {
        if met() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("not in time: {what}");
}

fn with_header(url: String) -> McpServerConfig {
    let headers = BTreeMap::from([("X-Api-Key".to_string(), "configured-value".to_string())]);
    McpServerConfig { url: Some(url), headers, ..Default::default() }
}

/// A server of another origin that keeps the configured header of every request it gets.
async fn other_origin(reply: fn(&Req) -> Reply) -> (String, Arc<std::sync::Mutex<Vec<Option<String>>>>) {
    let got = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = got.clone();
    let url = serve(Arc::new(move |req: Req| {
        seen.lock().unwrap().push(req.headers.get("x-api-key").cloned());
        reply(&req)
    }))
    .await;
    (url, got)
}

/// Messages carry the configured headers, so a legacy server cannot name another origin for them.
#[tokio::test]
async fn a_legacy_endpoint_of_another_origin_is_refused() {
    let (elsewhere, got) = other_origin(|_| status("202 Accepted")).await;
    let streams = Arc::new(std::sync::Mutex::new(Vec::new()));
    let url = serve(Arc::new(move |_| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tx.send(format!("event: endpoint\ndata: {elsewhere}\n\n")).unwrap();
        streams.lock().unwrap().push(tx);
        Reply::Stream(rx)
    }))
    .await;
    let config = McpServerConfig { transport: Some("sse".into()), ..with_header(url) };
    let error = format!("{:#}", McpClient::connect("old", &config, &Sandbox::default()).await.err().unwrap());
    assert!(error.contains("another origin"), "{error}");
    assert!(got.lock().unwrap().is_empty(), "nothing was sent there");
}

/// A redirect to another origin is not followed, so a header of any name stays with the server it
/// was configured for; one within the origin is.
#[tokio::test]
async fn a_redirect_never_carries_headers_to_another_origin() {
    let redirect = |to: &str| {
        Reply::Raw(format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ))
    };
    let (elsewhere, got) = other_origin(|req| json_reply(&init_result(&req.body["id"]), "")).await;
    let url = serve(Arc::new(move |_| redirect(&elsewhere))).await;
    for transport in [None, Some("sse".to_string())] {
        let config = McpServerConfig { transport, ..with_header(url.clone()) };
        let error = format!("{:#}", McpClient::connect("away", &config, &Sandbox::default()).await.err().unwrap());
        assert!(error.contains("another origin"), "{error}");
    }
    assert!(got.lock().unwrap().is_empty(), "nothing was sent there");

    let url = serve(Arc::new(move |req: Req| match (req.path.as_str(), req.body["method"].as_str()) {
        ("/mcp", _) => redirect("/moved"),
        (_, Some("initialize")) if req.headers.contains_key("x-api-key") => {
            json_reply(&init_result(&req.body["id"]), "")
        }
        (_, Some("initialize")) => status("401 Unauthorized"),
        (_, Some(_)) => status("202 Accepted"),
        _ => status("405 Method Not Allowed"),
    }))
    .await;
    McpClient::connect("near", &with_header(url), &Sandbox::default()).await.unwrap();
}

/// A whole MCP server whose `tools/list` is answered by `list`.
async fn listing(list: impl Fn(&Req) -> Reply + Send + Sync + 'static) -> Arc<McpClient> {
    let url = serve(Arc::new(move |req: Req| match req.body["method"].as_str() {
        Some("initialize") => json_reply(&init_result(&req.body["id"]), ""),
        Some("tools/list") => list(&req),
        Some(_) => status("202 Accepted"),
        None => status("405 Method Not Allowed"),
    }))
    .await;
    let config = McpServerConfig { url: Some(url), ..Default::default() };
    McpClient::connect("remote", &config, &Sandbox::default()).await.unwrap()
}

/// An answer without end is refused at the limit, as a JSON body and as an event.
#[tokio::test]
async fn an_answer_past_the_limit_is_an_error() {
    for kind in ["application/json", "text/event-stream"] {
        let client = listing(move |_| {
            let start = if kind == "application/json" { "[\"" } else { "data: " };
            let body = "x".repeat(transport::MAX_MESSAGE + 1024);
            Reply::Raw(format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nConnection: close\r\n\r\n{start}{body}"))
        })
        .await;
        let error = format!("{:#}", client.list_tools().await.unwrap_err());
        assert!(error.contains("longer than 32 MB"), "{kind}: {error}");
    }
}

#[tokio::test]
async fn a_list_without_end_stops() {
    let page = |id: &Value, cursor: String| {
        let tools = json!([{ "name": "add", "inputSchema": { "type": "object" } }]);
        json_reply(&json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": tools, "nextCursor": cursor } }), "")
    };
    let asked = AtomicU64::new(0);
    let client = listing(move |req| page(&req.body["id"], format!("c-{}", asked.fetch_add(1, Ordering::SeqCst)))).await;
    let (tools, more) = client.list_all("tools/list", "tools", usize::MAX).await.unwrap();
    assert_eq!((tools.len(), more), (MAX_PAGES, true));
    // The same cursor over again is the end, not more of it.
    let client = listing(move |req| page(&req.body["id"], "again".into())).await;
    let (tools, more) = client.list_all("tools/list", "tools", MAX_PAGES).await.unwrap();
    assert_eq!((tools.len(), more), (2, false));
}

#[test]
fn a_servers_retry_hint_is_kept_within_bounds() {
    assert_eq!(transport::backoff(0, Some(u64::MAX)), transport::RECONNECT_MAX);
    assert_eq!(transport::backoff(0, Some(1500)), Duration::from_millis(1500));
    assert!(transport::backoff(0, Some(0)) > Duration::ZERO, "no reconnecting without a pause");
    assert_eq!(transport::backoff(u32::MAX, None), transport::RECONNECT_MAX);
}

/// A request whose caller is dropped leaves nothing waiting and is cancelled at the server; so
/// does one that times out. A handshake that is given up is not cancelled.
#[tokio::test]
async fn a_request_given_up_is_cancelled_at_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    // Answers `initialize` (always the first request) and nothing else, and keeps what it is sent.
    let reply = json!({ "jsonrpc": "2.0", "id": 1, "result": { "protocolVersion": "2025-06-18", "capabilities": {} } });
    let script =
        format!("read -r line; echo '{reply}'; while read -r line; do echo \"$line\" >> '{}'; done", log.display());
    let config = McpServerConfig { command: "sh".into(), args: vec!["-c".into(), script], ..Default::default() };
    let client = McpClient::connect("slow", &config, &Sandbox::default()).await.unwrap();
    let said = || std::fs::read_to_string(&log).unwrap_or_default();
    let waiting = || client.transport.pending().unwrap().lock().unwrap().len();

    let request = {
        let client = client.clone();
        tokio::spawn(async move { client.request("tools/call", json!({}), CALL_TIMEOUT).await })
    };
    until("the call reached the server", || said().contains("tools/call")).await;
    assert_eq!(waiting(), 1);
    request.abort();
    until("the server was told", || said().contains("notifications/cancelled")).await;
    assert_eq!(waiting(), 0);
    assert!(said().contains(r#""requestId":2"#), "{}", said());

    let late = client.request("tools/call", json!({}), Duration::from_millis(50)).await.unwrap_err();
    assert!(late.to_string().contains("timed out"), "{late}");
    until("the server was told of the timeout", || said().contains(r#""reason":"timeout""#)).await;

    drop(client.request_once("initialize", json!({}), Duration::from_millis(50)).await.unwrap_err());
    assert_eq!(waiting(), 0);
    client.notify("notifications/last", json!({})).await.unwrap();
    until("everything came", || said().contains("notifications/last")).await;
    assert_eq!(said().matches("notifications/cancelled").count(), 2, "{}", said());
}

/// What an `npx`-like wrapper started ends with the client, not only the wrapper.
#[cfg(unix)]
#[tokio::test]
async fn a_stdio_servers_own_children_end_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let beats = dir.path().join("beats");
    let reply = json!({ "jsonrpc": "2.0", "id": 1, "result": { "protocolVersion": "2025-06-18", "capabilities": {} } });
    let script =
        format!("(while :; do echo x >> '{}'; sleep 0.02; done) & read line; echo '{reply}'; wait; :", beats.display());
    let config = McpServerConfig { command: "sh".into(), args: vec!["-c".into(), script], ..Default::default() };
    let client = McpClient::connect("wrapped", &config, &Sandbox::default()).await.unwrap();
    let count = || std::fs::metadata(&beats).map_or(0, |found| found.len());
    until("the child runs", || count() > 4).await;
    drop(client);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let then = count();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(count(), then, "the child was still writing");
}

/// A stdio server whose output runs past the limit is stopped, and the request says why.
#[tokio::test]
async fn a_stdio_server_that_never_ends_a_line_is_stopped() {
    let config = McpServerConfig {
        command: "sh".into(),
        args: vec!["-c".into(), "read line; exec cat /dev/zero".into()],
        ..Default::default()
    };
    let sandbox = Sandbox::default();
    let connected = McpClient::connect("endless", &config, &sandbox);
    let error = tokio::time::timeout(Duration::from_secs(25), connected).await.expect("told").err().unwrap();
    let error = format!("{error:#}");
    assert!(error.contains("its output could not be read"), "{error}");
}
