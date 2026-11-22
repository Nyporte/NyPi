//! A client of the Agent Client Protocol (ACP): JSON-RPC 2.0, one message per line, over a
//! child's stdin and stdout (decision D109). It speaks to `agy acp --stdio` in use and to an
//! in-memory stream in the tests, so the protocol is tested with no program installed.
//!
//! The reader never waits on the caller: a response completes the request that asked for it,
//! and what the other side sends of its own (a `session/update`, a `session/request_permission`)
//! goes to a channel at once. A request the other side makes is answered by whoever takes it from
//! there, so an approval that waits on the user leaves the reader free to take a cancel or more
//! updates meanwhile. Nothing the other side sends can make it panic: a line that is not JSON
//! is skipped, and when the stream ends every request still waiting is answered with an error
//! that carries the last lines the program wrote to stderr.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

/// Lines of the program's stderr kept for the error that says why it stopped.
const STDERR_LINES: usize = 20;

/// The two ends of a connection, and the program behind them when there is one.
pub struct AcpConnection {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    /// Killed when the connection's client is dropped.
    pub child: Option<tokio::process::Child>,
    /// The program's stderr, read into a short tail.
    pub stderr: Option<Box<dyn AsyncRead + Send + Unpin>>,
    /// MCP servers that come with the connection, for `session/new` (decision D110): the task's
    /// Fabric server, which the agent's node serves.
    pub mcp_servers: Vec<serde_json::Value>,
}

/// How a connection for a task is made: by starting `agy acp`, or (in tests) in memory.
pub type AcpConnector = Arc<dyn Fn(AcpLaunch) -> BoxFuture<'static, Result<AcpConnection, String>> + Send + Sync>;

/// What starting the program needs.
#[derive(Clone, Debug)]
pub struct AcpLaunch {
    /// The command as it is run, already inside NyPi's sandbox and with a cleaned environment.
    pub program: std::ffi::OsString,
    pub args: Vec<std::ffi::OsString>,
    pub env: Vec<(String, String)>,
    pub env_clear: Vec<String>,
    pub cwd: PathBuf,
}

/// Start the program a launch names, with its pipes as the connection. Its own process group,
/// so stopping it stops what it started.
pub fn spawn(launch: AcpLaunch) -> BoxFuture<'static, Result<AcpConnection, String>> {
    Box::pin(async move {
        let mut command = tokio::process::Command::new(&launch.program);
        command
            .args(&launch.args)
            .current_dir(&launch.cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        for name in &launch.env_clear {
            command.env_remove(name);
        }
        for (name, value) in &launch.env {
            command.env(name, value);
        }
        let mut child = command.spawn().map_err(|error| format!("could not start {:?}: {error}", launch.program))?;
        let reader = child.stdout.take().ok_or("the program has no stdout")?;
        let writer = child.stdin.take().ok_or("the program has no stdin")?;
        let stderr = child.stderr.take().map(|stderr| Box::new(stderr) as Box<dyn AsyncRead + Send + Unpin>);
        Ok(AcpConnection {
            reader: Box::new(reader),
            writer: Box::new(writer),
            child: Some(child),
            stderr,
            mcp_servers: Vec::new(),
        })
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

type Waiting = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// A live connection. Dropping it ends the program.
pub struct AcpClient {
    out: mpsc::UnboundedSender<String>,
    waiting: Waiting,
    next: AtomicU64,
    /// The stream ended: nothing more will answer.
    closed: Arc<AtomicBool>,
    stderr: Arc<Mutex<VecDeque<String>>>,
    /// The program, killed on drop (and its process group with it).
    child: Mutex<Option<tokio::process::Child>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl AcpClient {
    /// Begin speaking over `connection`; what the other side sends of its own arrives on the
    /// returned receiver, which closes when the connection ends.
    pub fn start(connection: AcpConnection) -> (AcpClient, mpsc::UnboundedReceiver<Incoming>) {
        let (out, mut lines) = mpsc::unbounded_channel::<String>();
        let (incoming, receiver) = mpsc::unbounded_channel();
        let waiting: Waiting = Arc::default();
        let stderr: Arc<Mutex<VecDeque<String>>> = Arc::default();
        let mut tasks = Vec::new();
        let mut writer = connection.writer;
        tasks.push(tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                if writer.write_all(line.as_bytes()).await.is_err()
                    || writer.write_all(b"\n").await.is_err()
                    || writer.flush().await.is_err()
                {
                    break;
                }
            }
        }));
        if let Some(err) = connection.stderr {
            let tail = stderr.clone();
            tasks.push(tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut tail = tail.lock().unwrap();
                    tail.push_back(line);
                    while tail.len() > STDERR_LINES {
                        tail.pop_front();
                    }
                }
            }));
        }
        let closed = Arc::new(AtomicBool::new(false));
        let (pending, tail, ended_flag) = (waiting.clone(), stderr.clone(), closed.clone());
        let reader = connection.reader;
        tasks.push(tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                dispatch(message, &pending, &incoming);
            }
            // The stream ended: nothing more will answer.
            ended_flag.store(true, Ordering::SeqCst);
            let why = ended(&tail);
            for (_, sender) in pending.lock().unwrap().drain() {
                let _ = sender.send(Err(why.clone()));
            }
        }));
        let client = AcpClient {
            out,
            waiting,
            next: AtomicU64::new(1),
            closed,
            stderr,
            child: Mutex::new(connection.child),
            tasks,
        };
        (client, receiver)
    }

    /// Send a request and wait for its result, or for the error it got.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (sender, answer) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id, sender);
        let line = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string();
        // Checked after the request is listed: a stream that ends from here on answers it.
        if self.closed.load(Ordering::SeqCst) || self.out.send(line).is_err() {
            self.waiting.lock().unwrap().remove(&id);
            return Err(ended(&self.stderr));
        }
        answer.await.unwrap_or_else(|_| Err(ended(&self.stderr)))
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

    /// The last lines the program wrote to stderr.
    pub fn stderr_tail(&self) -> String {
        self.stderr.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n")
    }

    /// Whether the program is still running (always true for a connection without one).
    pub fn is_alive(&self) -> bool {
        match self.child.lock().unwrap().as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)) && !self.closed.load(Ordering::SeqCst),
            None => !self.closed.load(Ordering::SeqCst) && !self.out.is_closed(),
        }
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Some(mut child) = self.child.lock().unwrap().take() {
            // The program and whatever it started (it leads its own process group).
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                // SAFETY: plain syscall; a negative pid names the process group made by
                // `process_group(0)` when it was spawned.
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                }
            }
            let _ = child.start_kill();
        }
    }
}

fn dispatch(message: Value, waiting: &Waiting, incoming: &mpsc::UnboundedSender<Incoming>) {
    let method = message.get("method").and_then(Value::as_str).map(str::to_string);
    let id = message.get("id").filter(|id| !id.is_null()).cloned();
    match (method, id) {
        (Some(method), Some(id)) => {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            let _ = incoming.send(Incoming::Request { id, method, params });
        }
        (Some(method), None) => {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            let _ = incoming.send(Incoming::Notification { method, params });
        }
        (None, Some(id)) => {
            let Some(id) = id.as_u64() else { return };
            let Some(sender) = waiting.lock().unwrap().remove(&id) else { return };
            let answer = match (message.get("result"), message.get("error")) {
                (_, Some(error)) => Err(error
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| error.to_string())),
                (Some(result), None) => Ok(result.clone()),
                (None, None) => Ok(Value::Null),
            };
            let _ = sender.send(answer);
        }
        (None, None) => {}
    }
}

fn ended(stderr: &Mutex<VecDeque<String>>) -> String {
    let tail = stderr.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
    if tail.trim().is_empty() {
        "the agent's connection closed".to_string()
    } else {
        format!("the agent's connection closed; it last wrote:\n{tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn requests_are_matched_and_what_comes_unasked_is_passed_on() {
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let (our_read, our_write) = tokio::io::split(ours);
        let connection = AcpConnection {
            reader: Box::new(our_read),
            writer: Box::new(our_write),
            child: None,
            stderr: None,
            mcp_servers: Vec::new(),
        };
        let (client, mut incoming) = AcpClient::start(connection);
        let (their_read, mut their_write) = tokio::io::split(theirs);
        let server = tokio::spawn(async move {
            let mut lines = BufReader::new(their_read).lines();
            let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(request["method"], "initialize");
            let id = request["id"].clone();
            // Unasked traffic first, then a broken line, then the answer.
            for line in [
                json!({"jsonrpc":"2.0","method":"session/update","params":{"x":1}}).to_string(),
                "not json".to_string(),
                json!({"jsonrpc":"2.0","id":"7","method":"session/request_permission","params":{}}).to_string(),
                json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":1}}).to_string(),
            ] {
                their_write.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            }
            let reply: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(reply, json!({"jsonrpc":"2.0","id":"7","result":{"ok":true}}));
            drop(their_write);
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
    }
}
