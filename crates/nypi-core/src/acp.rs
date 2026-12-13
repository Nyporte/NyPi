//! A client of the Agent Client Protocol (ACP): JSON-RPC 2.0, one message per line (decision
//! D109). It speaks over two channels of lines (decision D134): those of a session a node hosts,
//! here or on another device, passed on as they came, or an agent played in memory by the tests.
//! Where the lines are read from a program's pipe, they are bounded there (`nypi_node::lines`).
//!
//! The reader never waits on the caller: a response completes the request that asked for it,
//! and what the other side sends of its own (a `session/update`, a `session/request_permission`)
//! goes to a channel at once. A request the other side makes is answered by whoever takes it from
//! there, so an approval that waits on the user leaves the reader free to take a cancel or more
//! updates meanwhile. Nothing the other side sends can make it panic: a line that is not JSON
//! is skipped, and when the connection ends every request still waiting is answered with an error
//! that carries why it ended and the last lines the program wrote to stderr.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::future::BoxFuture;
use nypi_node::{AcpIncoming, HarnessProcess, NodeAcpSession, NodeLink};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio_util::task::AbortOnDropHandle;

/// The two ends of a connection, and what runs behind it.
pub struct AcpConnection {
    /// What the agent says, line by line, and last why it ended.
    pub incoming: nypi_node::AcpInput,
    /// What is said to it, each a line without its newline.
    pub outgoing: mpsc::UnboundedSender<String>,
    /// MCP servers that come with the connection, for `session/new` (decision D110): the task's
    /// Fabric server, which the agent's node serves.
    pub mcp_servers: Vec<Value>,
    /// What the connection holds up (a node's session, the Fabric's serving of it): dropped when
    /// the agent has ended or the client is dropped, whichever comes first.
    pub behind: Box<dyn Send>,
}

impl AcpConnection {
    /// The connection of a session a node hosts. `beside` ends with it.
    pub fn of_session(mut session: NodeAcpSession, beside: impl Send + 'static) -> AcpConnection {
        let incoming = std::mem::replace(&mut session.rx_lines, nypi_node::AcpInput::Hosted(mpsc::channel(1).1));
        AcpConnection {
            incoming,
            outgoing: session.tx_lines.clone(),
            mcp_servers: session.mcp_server.iter().map(nypi_node::proto::McpServerConfig::to_value).collect(),
            behind: Box::new((beside, session)),
        }
    }
}

/// How a connection for a task is made: by a node that starts the agent, or (in tests) in memory.
pub type AcpConnector = Arc<dyn Fn(AcpLaunch) -> BoxFuture<'static, Result<AcpConnection, String>> + Send + Sync>;

/// The only launch mode that can grant unsandboxed Codex execution is a worker's explicit skip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodexMode {
    Principal,
    Inspect,
    Skip,
}

/// What starting the program needs.
#[derive(Clone, Debug)]
pub struct AcpLaunch {
    pub codex: Option<CodexMode>,
    /// The command as it is run, already inside NyPi's sandbox and with a cleaned environment.
    pub program: std::ffi::OsString,
    pub args: Vec<std::ffi::OsString>,
    pub env: Vec<(String, String)>,
    pub env_clear: Vec<String>,
    pub cwd: PathBuf,
}

/// Start the program a launch names, for the node that hosts it. Its own process group, so
/// stopping it stops what it started.
pub fn spawn(launch: &AcpLaunch) -> Result<HarnessProcess, String> {
    let mut command = tokio::process::Command::new(&launch.program);
    command
        .args(&launch.args)
        .current_dir(&launch.cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for name in &launch.env_clear {
        command.env_remove(name);
    }
    for (name, value) in &launch.env {
        command.env(name, value);
    }
    let mut child = crate::child::GroupChild::spawn(&mut command)
        .map_err(|error| format!("could not start {:?}: {error}", launch.program))?;
    let (Some(writer), Some(reader), stderr) = child.pipes() else {
        return Err(format!("{:?} was started without its pipes", launch.program));
    };
    let process = HarnessProcess {
        reader: Box::new(reader) as Box<dyn AsyncRead + Send + Unpin>,
        writer: Box::new(writer) as Box<dyn AsyncWrite + Send + Unpin>,
        stderr: stderr.map(|stderr| Box::new(stderr) as Box<dyn AsyncRead + Send + Unpin>),
        killer: Some(Box::new(move || child.stop())),
    };
    Ok(match launch.codex {
        Some(mode) => crate::codex::adapt(process, mode),
        None => process,
    })
}

/// Start the program a launch names and connect to it, with no task and no device's settings
/// behind it (`nypi acp check`): hosted as a node hosts any, so its lines are read in one place.
pub fn connect(launch: AcpLaunch) -> BoxFuture<'static, Result<AcpConnection, String>> {
    struct Started(AcpLaunch);

    #[async_trait]
    impl nypi_node::HarnessHost for Started {
        fn declarations(&self) -> Vec<nypi_node::proto::HarnessDeclaration> {
            Vec::new()
        }

        async fn spawn(&self, _agent: &str, _cwd: &str, _task: Option<&str>) -> Result<HarnessProcess, String> {
            spawn(&self.0)
        }
    }

    Box::pin(async move {
        let request = nypi_node::AcpOpenRequest {
            session_id: format!("acp-{}", uuid::Uuid::now_v7().simple()),
            agent: launch.program.to_string_lossy().to_string(),
            cwd: launch.cwd.display().to_string(),
            task: None,
            fabric_server_name: None,
            fabric_transport: None,
        };
        let node = nypi_node::Node::this_computer().with_harnesses(Arc::new(Started(launch)));
        Ok(AcpConnection::of_session(node.open_acp(request).await?, ()))
    })
}

/// Something the other side sent of its own accord.
#[derive(Debug)]
pub enum Incoming {
    Notification {
        method: String,
        params: Value,
    },
    /// Answer it with `respond` or `respond_error`, using `id` as it came.
    Request {
        id: Value,
        method: String,
        params: Value,
    },
}

/// The reason the harness gave for ending a turn. Missing and vendor-specific values fail closed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TurnStop {
    EndTurn,
    Cancelled,
    MaxTokens,
    MaxTurnRequests,
    Other(String),
}
impl TurnStop {
    pub(crate) fn read(answer: &Value) -> Self {
        match answer["stopReason"].as_str().unwrap_or("<missing>") {
            "end_turn" => Self::EndTurn,
            "cancelled" => Self::Cancelled,
            "max_tokens" => Self::MaxTokens,
            "max_turn_requests" => Self::MaxTurnRequests,
            other => Self::Other(other.into()),
        }
    }
}

/// Why a request got no result: the agent's JSON-RPC error, with its code, or the end of the
/// connection, which has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestError {
    pub dispatch: Dispatch,
    pub code: Option<i64>,
    pub message: String,
}

/// Only a failure before the outgoing channel accepted the request permits a fresh dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatch {
    NotDispatched,
    DispatchedOutcomeUnknown,
    Answered,
}

impl RequestError {
    pub(crate) fn ended(message: String) -> RequestError {
        RequestError { dispatch: Dispatch::DispatchedOutcomeUnknown, code: None, message }
    }
}

type Waiting = Mutex<HashMap<u64, oneshot::Sender<Result<Value, RequestError>>>>;

/// What the client and its reader share.
struct Shared {
    waiting: Waiting,
    /// The connection ended: nothing more will answer.
    closed: AtomicBool,
    /// Why it ended, once it has.
    why: Mutex<Option<String>>,
    behind: Mutex<Option<Box<dyn Send>>>,
}

impl Shared {
    fn ended(&self) -> String {
        self.why.lock().unwrap().clone().unwrap_or_else(|| "the agent's connection closed".into())
    }

    /// Let go of what runs behind the connection, once.
    fn let_go(&self) {
        // Taken in a statement of its own: what it drops may take a while, and not under the lock.
        let behind = self.behind.lock().unwrap().take();
        drop(behind);
    }
}

/// A live connection. Dropping it ends the program.
pub struct AcpClient {
    out: mpsc::UnboundedSender<String>,
    next: AtomicU64,
    shared: Arc<Shared>,
    _reading: AbortOnDropHandle<()>,
}

/// A request nobody waits for any more is off the list, answered or not.
struct Asked<'a> {
    waiting: &'a Waiting,
    id: u64,
}

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        self.waiting.lock().unwrap().remove(&self.id);
    }
}

impl AcpClient {
    /// Begin speaking over `connection`; what the other side sends of its own arrives on the
    /// returned receiver, which closes when the connection ends.
    pub fn start(connection: AcpConnection) -> (AcpClient, mpsc::UnboundedReceiver<Incoming>) {
        let (incoming, receiver) = mpsc::unbounded_channel();
        let client = AcpClient::start_with(connection, move |message| {
            let _ = incoming.send(message);
        });
        (client, receiver)
    }

    /// The same, with what the other side sends of its own given to `take` as it is read, before
    /// anything after it: a session's updates are where they belong when its prompt is answered.
    /// `take` must not wait, and goes with the connection.
    pub fn start_with(connection: AcpConnection, mut take: impl FnMut(Incoming) + Send + 'static) -> AcpClient {
        let AcpConnection { incoming: mut lines, outgoing, mcp_servers: _, behind } = connection;
        let shared = Arc::new(Shared {
            waiting: Mutex::default(),
            closed: AtomicBool::new(false),
            why: Mutex::default(),
            behind: Mutex::new(Some(behind)),
        });
        let reader = shared.clone();
        let reading = tokio::spawn(async move {
            let why = loop {
                match lines.recv().await {
                    Some(AcpIncoming::Line(line)) => {
                        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                        dispatch(message, &reader.waiting, &mut take);
                    }
                    Some(AcpIncoming::Closed { reason, stderr_tail }) => break closed(reason, stderr_tail),
                    None => break closed(None, None),
                }
            };
            *reader.why.lock().unwrap() = Some(why.clone());
            reader.closed.store(true, Ordering::SeqCst);
            let waiting = std::mem::take(&mut *reader.waiting.lock().unwrap());
            for (_, sender) in waiting {
                let _ = sender.send(Err(RequestError::ended(why.clone())));
            }
            reader.let_go();
        });
        AcpClient { out: outgoing, next: AtomicU64::new(1), shared, _reading: AbortOnDropHandle::new(reading) }
    }

    /// Send a request and wait for its result, or for the error it got.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        self.request_with_code(method, params).await.map_err(|error| error.message)
    }

    /// The same, keeping the error's JSON-RPC code: what tells a refusal from a passing failure.
    pub async fn request_with_code(&self, method: &str, params: Value) -> Result<Value, RequestError> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (sender, answer) = oneshot::channel();
        self.shared.waiting.lock().unwrap().insert(id, sender);
        let _asked = Asked { waiting: &self.shared.waiting, id };
        let line = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string();
        // Checked after the request is listed: a connection that ends from here on answers it.
        if self.shared.closed.load(Ordering::SeqCst) || self.out.send(line).is_err() {
            return Err(RequestError { dispatch: Dispatch::NotDispatched, code: None, message: self.shared.ended() });
        }
        answer.await.unwrap_or_else(|_| Err(RequestError::ended(self.shared.ended())))
    }

    /// Send a request whose answer nobody needs (`session/close` of a session let go).
    pub fn request_unheard(&self, method: &str, params: Value) {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let _ = self.out.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string());
    }

    pub fn notify(&self, method: &str, params: Value) {
        let _ = self.out.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }).to_string());
    }

    pub fn respond(&self, id: Value, result: Value) {
        let _ = self.out.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string());
    }

    pub fn respond_error(&self, id: Value, code: i64, message: &str) {
        let line = json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
        let _ = self.out.send(line.to_string());
    }

    /// End a wedged transport and wake every request through the normal connection shutdown.
    pub(crate) fn terminate(&self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.shared.let_go();
    }

    /// Whether the agent is still there.
    pub fn is_alive(&self) -> bool {
        !self.shared.closed.load(Ordering::SeqCst) && !self.out.is_closed()
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        // Now, not when the aborted reader is next looked at: the program ends with the client.
        self.shared.let_go();
    }
}

fn dispatch(message: Value, waiting: &Waiting, take: &mut impl FnMut(Incoming)) {
    let method = message.get("method").and_then(Value::as_str).map(str::to_string);
    let id = message.get("id").filter(|id| !id.is_null()).cloned();
    match (method, id) {
        (Some(method), Some(id)) => {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            take(Incoming::Request { id, method, params });
        }
        (Some(method), None) => {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            take(Incoming::Notification { method, params });
        }
        (None, Some(id)) => {
            let Some(id) = id.as_u64() else { return };
            let Some(sender) = waiting.lock().unwrap().remove(&id) else { return };
            let answer = match (message.get("result"), message.get("error")) {
                (_, Some(error)) => Err(RequestError {
                    // A node adapter can have a reply from its local process while that process
                    // has lost the outcome from its provider. Neither plane may replay that turn.
                    dispatch: if error["data"]["nypiDispatch"] == "outcomeUnknown" {
                        Dispatch::DispatchedOutcomeUnknown
                    } else {
                        Dispatch::Answered
                    },
                    code: error.get("code").and_then(Value::as_i64),
                    message: error
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| error.to_string()),
                }),
                (Some(result), None) => Ok(result.clone()),
                (None, None) => Ok(Value::Null),
            };
            let _ = sender.send(answer);
        }
        (None, None) => {}
    }
}

/// Why the connection ended, with what the program last wrote.
fn closed(reason: Option<String>, stderr_tail: Option<String>) -> String {
    let said = |text: Option<String>| text.filter(|text| !text.trim().is_empty());
    let reason = said(reason).map(|reason| format!(" ({reason})")).unwrap_or_default();
    let tail = said(stderr_tail).map(|tail| format!("; it last wrote:\n{tail}")).unwrap_or_default();
    format!("the agent's connection closed{reason}{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection in memory, and the agent's two ends of it.
    fn in_memory(
        behind: Box<dyn Send>,
    ) -> (AcpConnection, mpsc::UnboundedSender<AcpIncoming>, mpsc::UnboundedReceiver<String>) {
        let (say, incoming) = mpsc::unbounded_channel();
        let (outgoing, heard) = mpsc::unbounded_channel();
        (
            AcpConnection {
                incoming: nypi_node::AcpInput::Registered(incoming),
                outgoing,
                mcp_servers: Vec::new(),
                behind,
            },
            say,
            heard,
        )
    }

    #[tokio::test]
    async fn requests_are_matched_and_what_comes_unasked_is_passed_on() {
        let (connection, say, mut heard) = in_memory(Box::new(()));
        let (client, mut incoming) = AcpClient::start(connection);
        let server = tokio::spawn(async move {
            let request: Value = serde_json::from_str(&heard.recv().await.unwrap()).unwrap();
            assert_eq!(request["method"], "initialize");
            let id = request["id"].clone();
            // Unasked traffic first, then a broken line, then the answer.
            for line in [
                json!({"jsonrpc":"2.0","method":"session/update","params":{"x":1}}).to_string(),
                "not json".to_string(),
                json!({"jsonrpc":"2.0","id":"7","method":"session/request_permission","params":{}}).to_string(),
                json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":1}}).to_string(),
            ] {
                say.send(AcpIncoming::Line(line)).unwrap();
            }
            let reply: Value = serde_json::from_str(&heard.recv().await.unwrap()).unwrap();
            assert_eq!(reply, json!({"jsonrpc":"2.0","id":"7","result":{"ok":true}}));
        });
        let result = client.request("initialize", json!({})).await.unwrap();
        assert_eq!(result["protocolVersion"], 1);
        assert!(
            matches!(incoming.recv().await, Some(Incoming::Notification { method, .. }) if method == "session/update")
        );
        let Some(Incoming::Request { id, method, .. }) = incoming.recv().await else { panic!("a request") };
        assert_eq!((id.clone(), method.as_str()), (json!("7"), "session/request_permission"));
        client.respond(id, json!({"ok": true}));
        server.await.unwrap();
        // The other side is gone: a request now fails rather than waiting for ever.
        assert!(client.request("session/new", json!({})).await.is_err());
        assert!(!client.is_alive());
    }

    /// Why an agent ended and what it last wrote reach the request that was waiting, and what
    /// ran behind the connection is let go at once.
    #[tokio::test]
    async fn the_end_of_the_agent_answers_what_waits_and_lets_go_of_what_is_behind() {
        let behind = Arc::new(());
        let (connection, say, mut heard) = in_memory(Box::new(behind.clone()));
        let (client, mut incoming) = AcpClient::start(connection);
        tokio::spawn(async move {
            heard.recv().await.unwrap();
            let (reason, stderr_tail) = (Some("the harness ended".into()), Some("not signed in".into()));
            say.send(AcpIncoming::Closed { reason, stderr_tail }).unwrap();
            // Held open: the word of the end is the end.
            let _ = heard.recv().await;
        });
        let error = client.request("session/new", json!({})).await.unwrap_err();
        assert!(error.contains("the harness ended") && error.ends_with("it last wrote:\nnot signed in"), "{error}");
        assert!(incoming.recv().await.is_none() && !client.is_alive());
        assert_eq!(Arc::strong_count(&behind), 1);
    }

    #[tokio::test]
    async fn a_client_let_go_and_a_request_given_up_leave_nothing() {
        let behind = Arc::new(());
        let (connection, _say, _heard) = in_memory(Box::new(behind.clone()));
        let (client, _incoming) = AcpClient::start(connection);
        let waited = tokio::time::timeout(std::time::Duration::from_millis(20), client.request("x", json!({}))).await;
        assert!(waited.is_err());
        assert!(client.shared.waiting.lock().unwrap().is_empty(), "a request given up is off the list");
        drop(client);
        assert_eq!(Arc::strong_count(&behind), 1, "at once, not when its reader is next polled");
    }

    /// A real program: its lines both ways, its stderr in the error, and its whole group ended.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_started_program_is_spoken_to_over_its_pipes() {
        let answer =
            r#"read line; echo '{"jsonrpc":"2.0","id":1,"result":{"ok":true}}'; read line; echo 'not signed in' >&2"#;
        let launch = AcpLaunch {
            codex: None,
            program: "sh".into(),
            args: vec!["-c".into(), answer.into()],
            env: vec![],
            env_clear: vec![],
            cwd: std::env::temp_dir(),
        };
        let (client, _incoming) = AcpClient::start(connect(launch).await.unwrap());
        assert_eq!(client.request("initialize", json!({})).await.unwrap()["ok"], true);
        let error = client.request("session/new", json!({})).await.unwrap_err();
        assert!(error.contains("not signed in"), "{error}");
    }
}
