//! Coding harnesses a node hosts (decision D110): an ACP agent (agy, or another the device's own
//! settings name) started in the device's own sandbox, its JSON-RPC lines carried between it and
//! the hub, and the task's Fabric MCP endpoint served on the device's loopback beside it. The node
//! knows nothing of what the lines mean: it starts what its host starts, passes lines, and hands
//! the endpoint's requests to the hub, which judges and carries them out. How a harness is started
//! (its program, flags, environment, sandbox) is the host's, read from the device's own settings;
//! the hub names a harness and a folder, never a program.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use nypi_node_proto::{FabricError, FabricTransport, HarnessDeclaration, McpServerConfig};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::fabric_mcp::FabricEndpoint;
use crate::lines::{Lines, Tail};
use crate::link::MAX_LINE;

/// The longest line taken from a harness: as JSON text (which holds no bare control character) it
/// at most doubles when it is put inside an `AcpRecv`, and with the session's id and the rest of
/// that message it is still a line a link carries (decision D134). Anything else that grows past
/// the link's limit is caught where the message is made (`link::carry_acp`), which says so. An
/// adapter in front of a harness (Codex's) reads and writes to the same limit, so nothing it
/// takes is refused here.
pub const HARNESS_LINE: usize = (MAX_LINE - (4 << 10)) / 2;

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

    /// Fill in sampled operational facts only when reporting to the fleet.
    fn describe_device(&self, _report: &mut nypi_node_proto::Report) {}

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

/// Hosted stdout applies backpressure before reading the next bounded line. Hub sessions
/// receive frames already ordered and acknowledged by their link register.
pub enum AcpInput {
    Hosted(mpsc::Receiver<AcpIncoming>),
    Registered(mpsc::UnboundedReceiver<AcpIncoming>),
    /// A registered stream whose hosting machine the hub authenticated at session open.
    Paired {
        key: String,
        input: mpsc::UnboundedReceiver<AcpIncoming>,
    },
}

impl AcpInput {
    /// The hub supplies the fingerprint out of band; the harness cannot write this field.
    pub fn peer_key(&self) -> Option<&str> {
        match self {
            Self::Paired { key, .. } => Some(key),
            _ => None,
        }
    }

    pub async fn recv(&mut self) -> Option<AcpIncoming> {
        match self {
            Self::Hosted(input) => input.recv().await,
            Self::Registered(input) | Self::Paired { input, .. } => input.recv().await,
        }
    }

    pub fn try_recv(&mut self) -> Result<AcpIncoming, mpsc::error::TryRecvError> {
        match self {
            Self::Hosted(input) => input.try_recv(),
            Self::Registered(input) | Self::Paired { input, .. } => input.try_recv(),
        }
    }
}

/// An ACP session on a node, as the hub holds it: lines both ways, the endpoint's requests and
/// their answers. Dropping it ends the session (the harness is stopped).
pub struct NodeAcpSession {
    /// The ACP `McpServer` for `session/new`, when the endpoint was asked for.
    pub mcp_server: Option<McpServerConfig>,
    pub rx_lines: AcpInput,
    pub tx_lines: mpsc::UnboundedSender<String>,
    pub rx_fabric: mpsc::UnboundedReceiver<FabricIncoming>,
    pub tx_fabric: mpsc::UnboundedSender<FabricReply>,
    close: Option<Box<dyn FnOnce() + Send>>,
}

impl NodeAcpSession {
    pub fn new(
        mcp_server: Option<McpServerConfig>,
        rx_lines: AcpInput,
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
    let tail = Tail::default();
    let mut tasks = Vec::new();
    let mut stderr_reader =
        stderr.map(|stderr| tokio_util::task::AbortOnDropHandle::new(tokio::spawn(tail.clone().keep(stderr))));
    let (to_hub, rx_lines) = mpsc::channel::<AcpIncoming>(1);
    let ended = tokio_util::sync::CancellationToken::new();
    {
        let (ended, to_hub) = (ended.clone(), to_hub.clone());
        let tail = tail.clone();
        tasks.push(tokio::spawn(async move {
            let mut lines = Lines::new(BufReader::new(reader), HARNESS_LINE);
            // A line longer than a link carries ends the session instead of filling memory.
            let reason = loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        if to_hub.send(AcpIncoming::Line(line)).await.is_err() {
                            return;
                        }
                    }
                    Ok(None) => break "the harness ended".to_string(),
                    Err(error) => break format!("the harness's output could not be read: {error}"),
                }
            };
            // Its stderr may still be arriving: a moment for the last lines.
            ended.cancel();
            if let Some(reader) = stderr_reader.as_mut() {
                let _ = tokio::time::timeout(std::time::Duration::from_millis(50), reader).await;
            }
            let text = tail.text();
            let stderr_tail = (!text.trim().is_empty()).then_some(text);
            let _ = to_hub.send(AcpIncoming::Closed { reason: Some(reason), stderr_tail }).await;
        }));
    }
    let (tx_lines, mut outgoing) = mpsc::unbounded_channel::<String>();
    tasks.push(tokio::spawn(async move {
        let mut writer = writer;
        while let Some(line) = tokio::select! { biased; _ = ended.cancelled() => None, line = outgoing.recv() => line }
        {
            if writer.write_all(line.as_bytes()).await.is_err()
                || writer.write_all(b"\n").await.is_err()
                || writer.flush().await.is_err()
            {
                // A partial write may have reached the process. Close the session without replay.
                let _ = to_hub
                    .send(AcpIncoming::Closed {
                        reason: Some("harness stdin closed during dispatch".into()),
                        stderr_tail: None,
                    })
                    .await;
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
    Ok(NodeAcpSession::new(mcp_server, AcpInput::Hosted(rx_lines), tx_lines, rx_fabric, tx_fabric, close))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A harness that says one line of `length` bytes and then keeps its pipes open.
    struct OneLine {
        length: usize,
    }

    #[async_trait]
    impl HarnessHost for OneLine {
        fn declarations(&self) -> Vec<HarnessDeclaration> {
            Vec::new()
        }

        async fn spawn(&self, _agent: &str, _cwd: &str, _task: Option<&str>) -> Result<HarnessProcess, String> {
            let (near, mut far) = tokio::io::duplex(1 << 16);
            // What grows the most of what JSON text holds.
            let line = "\"".repeat(self.length);
            tokio::spawn(async move {
                let _ = far.write_all(line.as_bytes()).await;
                let _ = far.write_all(b"\n").await;
                std::future::pending::<()>().await;
            });
            Ok(HarnessProcess {
                reader: Box::new(near),
                writer: Box::new(tokio::io::sink()),
                stderr: Some(Box::new(&b"why\n"[..])),
                killer: None,
            })
        }
    }

    async fn said(length: usize) -> AcpIncoming {
        let host: Arc<dyn HarnessHost> = Arc::new(OneLine { length });
        let request = AcpOpenRequest {
            session_id: "a-1".into(),
            agent: "one".into(),
            cwd: "/".into(),
            task: None,
            fabric_server_name: None,
            fabric_transport: None,
        };
        let mut session = host_session(&host, request).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(30), session.rx_lines.recv()).await.unwrap().unwrap()
    }

    /// The longest line taken from a harness is still one a link carries when every byte of it is
    /// escaped; a longer one ends the session, saying so, instead of growing (decision D134).
    #[tokio::test]
    async fn a_harness_line_always_fits_the_link_or_ends_the_session() {
        let AcpIncoming::Line(line) = said(HARNESS_LINE - 1).await else { panic!("taken") };
        assert!(crate::frame::fits(&nypi_node_proto::FromNode::AcpRecv { id: "a-1".repeat(200), line }));
        let AcpIncoming::Closed { reason, stderr_tail } = said(HARNESS_LINE).await else { panic!("ended") };
        assert!(reason.unwrap().contains("a line longer than"));
        assert_eq!(stderr_tail.as_deref(), Some("why"));
    }
}
