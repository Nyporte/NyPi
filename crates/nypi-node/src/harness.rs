//! Coding harnesses a node hosts (decision D110): an ACP agent (agy, or another the device's own
//! settings name) started in the device's own sandbox, its JSON-RPC lines carried between it and
//! the hub, and the task's Fabric MCP endpoint served on the device's loopback beside it. The node
//! knows nothing of what the lines mean: it starts what its host starts, passes lines, and hands
//! the endpoint's requests to the hub, which judges and carries them out. How a harness is started
//! (its program, flags, environment, sandbox) is the host's, read from the device's own settings;
//! the hub names a harness and a folder, never a program.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nypi_node_proto::{FabricError, FabricTransport, HarnessDeclaration, McpServerConfig};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::fabric_mcp::FabricEndpoint;
use crate::link::{MAX_LINE, read_line};

/// Lines of a harness's stderr kept for why it ended.
const STDERR_LINES: usize = 20;
/// The most of one stderr line taken as a line of its own.
const STDERR_LINE: u64 = 4 << 10;

/// What the hub asks a node to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpOpenRequest {
    /// The session's id, the same on both ends.
    pub session_id: String,
    /// The harness, by its name in the device's settings.
    pub agent: String,
    /// The folder on the device it works in.
    pub cwd: String,
    pub task: Option<String>,
    /// Serve the task's Fabric MCP endpoint under this name (a fresh nonce per session).
    pub fabric_server_name: Option<String>,
    /// None: as the device's own profile for the harness says (`HarnessHost::mcp_transport`).
    pub fabric_transport: Option<FabricTransport>,
}

/// A started harness: its stdio, and what stops it (its whole process group). Dropping it stops it.
pub struct HarnessProcess {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    pub stderr: Option<Box<dyn AsyncRead + Send + Unpin>>,
    pub killer: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for HarnessProcess {
    fn drop(&mut self) {
        if let Some(kill) = self.killer.take() {
            kill();
        }
    }
}

/// How a device starts its coding harnesses.
#[async_trait]
pub trait HarnessHost: Send + Sync {
    /// The harnesses the device's own settings name, and whether each can start now.
    fn declarations(&self) -> Vec<HarnessDeclaration>;

    /// Start `agent` in `cwd`, inside the device's sandbox.
    async fn spawn(&self, agent: &str, cwd: &str, task: Option<&str>) -> Result<HarnessProcess, String>;

    /// The program a harness with `FabricTransport::Stdio` runs to reach the endpoint
    /// (`<it> mcp-bridge --url ...`): this program, by default.
    fn stdio_bridge_command(&self) -> Option<PathBuf> {
        std::env::current_exe().ok()
    }

    /// How `agent` reaches a Fabric endpoint on this device, by its own settings: stdio, which
    /// every ACP agent supports, unless the device says otherwise (decision D111).
    fn mcp_transport(&self, _agent: &str) -> FabricTransport {
        FabricTransport::Stdio
    }
}

/// What a session's harness said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcpIncoming {
    Line(String),
    Closed { reason: Option<String>, stderr_tail: Option<String> },
}

/// A request the harness made of the task's Fabric MCP endpoint.
#[derive(Clone, Debug, PartialEq)]
pub struct FabricIncoming {
    pub req_id: String,
    pub method: String,
    pub params: Value,
}

/// The answer to a `FabricIncoming`, by its `req_id`.
pub type FabricReply = (String, Option<Value>, Option<FabricError>);

/// An ACP session on a node, as the hub holds it: lines both ways, the endpoint's requests and
/// their answers. Dropping it ends the session (the harness is stopped).
pub struct NodeAcpSession {
    /// The ACP `McpServer` for `session/new`, when the endpoint was asked for.
    pub mcp_server: Option<McpServerConfig>,
    pub rx_lines: mpsc::UnboundedReceiver<AcpIncoming>,
    pub tx_lines: mpsc::UnboundedSender<String>,
    pub rx_fabric: mpsc::UnboundedReceiver<FabricIncoming>,
    pub tx_fabric: mpsc::UnboundedSender<FabricReply>,
    close: Option<Box<dyn FnOnce() + Send>>,
}

impl NodeAcpSession {
    pub fn new(
        mcp_server: Option<McpServerConfig>,
        rx_lines: mpsc::UnboundedReceiver<AcpIncoming>,
        tx_lines: mpsc::UnboundedSender<String>,
        rx_fabric: mpsc::UnboundedReceiver<FabricIncoming>,
        tx_fabric: mpsc::UnboundedSender<FabricReply>,
        close: Box<dyn FnOnce() + Send>,
    ) -> NodeAcpSession {
        NodeAcpSession { mcp_server, rx_lines, tx_lines, rx_fabric, tx_fabric, close: Some(close) }
    }
}

impl Drop for NodeAcpSession {
    fn drop(&mut self) {
        if let Some(close) = self.close.take() {
            close();
        }
    }
}

/// Start a harness with `host` and serve its endpoint, as a session on this device: what the
/// node in the hub's process gives the hub directly, and what `link::serve` carries over a link.
pub(crate) async fn host_session(
    host: &Arc<dyn HarnessHost>,
    request: AcpOpenRequest,
) -> Result<NodeAcpSession, String> {
    let process = host.spawn(&request.agent, &request.cwd, request.task.as_deref()).await?;
    let (fabric_to_hub, rx_fabric) = mpsc::unbounded_channel::<FabricIncoming>();
    let (tx_fabric, mut replies) = mpsc::unbounded_channel::<FabricReply>();
    let endpoint = match &request.fabric_server_name {
        Some(name) => {
            let endpoint = FabricEndpoint::start(&request.session_id, fabric_to_hub)
                .await
                .map_err(|error| format!("the task's Fabric endpoint could not start: {error}"))?;
            let bridge = host.stdio_bridge_command();
            let transport = request.fabric_transport.unwrap_or_else(|| host.mcp_transport(&request.agent));
            Some((endpoint.mcp_server(name, transport, bridge.as_deref()), Arc::new(endpoint)))
        }
        None => None,
    };
    let mcp_server = endpoint.as_ref().map(|(server, _)| server.clone());
    let endpoint = endpoint.map(|(_, endpoint)| endpoint);

    // Its parts are taken over here; what stops it moves into the session's close.
    let mut process = process;
    let reader = std::mem::replace(&mut process.reader, Box::new(tokio::io::empty()));
    let writer = std::mem::replace(&mut process.writer, Box::new(tokio::io::sink()));
    let (stderr, killer) = (process.stderr.take(), process.killer.take());
    drop(process);
    let killer = Arc::new(Mutex::new(killer));
    let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
    let mut tasks = Vec::new();
    if let Some(stderr) = stderr {
        let tail = tail.clone();
        tasks.push(tokio::spawn(async move {
            let mut stderr = BufReader::new(stderr);
            let mut line = Vec::new();
            // Read to its end whatever it holds (a long line comes in pieces): a harness whose
            // stderr nobody reads stops at its next write.
            while matches!((&mut stderr).take(STDERR_LINE).read_until(b'\n', &mut line).await, Ok(read) if read > 0) {
                let text = String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']).to_string();
                line.clear();
                let mut tail = tail.lock().unwrap();
                tail.push_back(text);
                while tail.len() > STDERR_LINES {
                    tail.pop_front();
                }
            }
        }));
    }
    let (to_hub, rx_lines) = mpsc::unbounded_channel::<AcpIncoming>();
    {
        let tail = tail.clone();
        tasks.push(tokio::spawn(async move {
            let mut lines = BufReader::new(reader);
            // A line longer than a link carries ends the session instead of filling memory.
            let reason = loop {
                match read_line(&mut lines, MAX_LINE).await {
                    Ok(Some(line)) => {
                        if to_hub.send(AcpIncoming::Line(line)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => break "the harness ended".to_string(),
                    Err(error) => break format!("the harness's output could not be read: {error}"),
                }
            };
            // Its stderr may still be arriving: a moment for the last lines.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let text = tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
            let stderr_tail = (!text.trim().is_empty()).then_some(text);
            let _ = to_hub.send(AcpIncoming::Closed { reason: Some(reason), stderr_tail });
        }));
    }
    let (tx_lines, mut outgoing) = mpsc::unbounded_channel::<String>();
    tasks.push(tokio::spawn(async move {
        let mut writer = writer;
        while let Some(line) = outgoing.recv().await {
            if writer.write_all(line.as_bytes()).await.is_err()
                || writer.write_all(b"\n").await.is_err()
                || writer.flush().await.is_err()
            {
                break;
            }
        }
    }));
    if let Some(endpoint) = endpoint.clone() {
        tasks.push(tokio::spawn(async move {
            while let Some((req_id, result, error)) = replies.recv().await {
                endpoint.respond(&req_id, result, error);
            }
        }));
    }
    let close = Box::new(move || {
        for task in tasks {
            task.abort();
        }
        drop(endpoint);
        if let Some(kill) = killer.lock().unwrap().take() {
            kill();
        }
    });
    Ok(NodeAcpSession::new(mcp_server, rx_lines, tx_lines, rx_fabric, tx_fabric, close))
}
