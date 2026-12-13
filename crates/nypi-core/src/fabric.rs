//! The task-scoped Fabric MCP server (decision D110): what an ACP agent on any device is given in
//! `session/new` to reach the rest of the user's devices, the vault (reading only), and brokered
//! `cred://` requests. Its endpoint runs on the agent's own device (`nypi_node::fabric_mcp`); its
//! requests come here, to the hub, which is the one gate every call passes, whether the agent
//! asked permission first or not: each `nypi_*` call is the runtime's own tool (the routed device
//! tools, `on_device`, `vault_search`, `vault_read`, `http_request`), judged by the Inspector as a
//! worker's call is (`Place::judged`, the guard, the approval reviewer, the user) and tagged with
//! who asks, carried out by the target device's node under its own guard and sandbox, and
//! scrubbed before it goes back. Every finished call is kept in the session's `FabricCallLog`, so
//! the task's evidence holds what really came back even when the agent reports nothing of it.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use nypi_agent::{Tool, ToolContext};
use nypi_ai::{ToolCall, text_of};
use nypi_node::proto::FabricError;
use nypi_node::{FabricIncoming, FabricReply};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::FabricSettings;
use crate::guardian::ApprovalOrigin;
use crate::inspector::Inspector;
use crate::place::{DEVICE_TOOLS, Place};

/// One call carried out through the fabric, as the task's evidence records it.
#[derive(Clone, Debug, PartialEq)]
pub struct FabricCallRecord {
    /// The tool as the agent called it: `nypi_read`, `nypi_bash`.
    pub tool: String,
    /// The device it was carried out on.
    pub device: Option<String>,
    /// Scrubbed, as the output is.
    pub arguments: Value,
    pub output: String,
    pub is_error: bool,
    pub duration_ms: u64,
}

/// The calls of one session, oldest first, until the agent's own report of each takes them.
pub type FabricCallLog = Arc<Mutex<VecDeque<FabricCallRecord>>>;

/// Calls kept at most, should an agent never report some.
const LOG_LIMIT: usize = 256;

/// The name prefix of every tool the fabric offers.
pub const PREFIX: &str = "nypi_";

/// The fabric tool a name means, when it is one of the session's server named `server`: the
/// name with the agent's MCP prefix taken off (`mcp_<server>_nypi_read`, `mcp__<server>__nypi_read`).
pub fn fabric_tool<'a>(name: &'a str, server: &str) -> Option<&'a str> {
    crate::acp_worker::mcp_call::eager(name, server).filter(|tool| tool.starts_with(PREFIX))
}

/// The fabric tool a call is of, and the arguments that tool is given, when it is one of the
/// session's server named `server`, written either way an agent writes it (decision D140): by an
/// eager name (`fabric_tool`, its input the tool's arguments), or through agy's lazy wrapper
/// (`call_mcp_tool` with `{ "ServerName": server, "ToolName": "nypi_...", "Arguments": {...} }`).
/// `input` is the call's input as the agent last reported it. A wrapper naming any other server,
/// or a tool that is not the fabric's, is no fabric call.
pub fn fabric_call(name: &str, input: &Value, server: &str) -> Option<(String, Value)> {
    crate::acp_worker::mcp_call::of_server(name, input, server).filter(|(tool, _)| tool.starts_with(PREFIX))
}

/// What the session offers and how it reaches it.
pub struct FabricSetup<'a> {
    /// The same native admission as the worker's own ACP permissions.
    pub native_admitted: bool,
    pub settings: FabricSettings,
    /// The runtime's tools, of which the fabric offers some.
    pub tools: &'a [Arc<dyn Tool>],
    pub place: Arc<Place>,
    pub inspector: Arc<Inspector>,
    /// Who asks: the agent, the device it runs on, and the runtime's task as it is at each call.
    pub agent: String,
    pub device: Option<String>,
    pub task: Arc<std::sync::Mutex<Option<crate::ledger::TaskId>>>,
    pub home: std::path::PathBuf,
    pub log: FabricCallLog,
    /// Where the task works (decision D129): its calls are carried out and judged from there.
    pub focus: Option<crate::place::Focus>,
}

pub struct FabricSession {
    native_admitted: bool,
    pub(crate) dispatched: std::sync::atomic::AtomicBool,
    /// By the name the agent calls: the runtime's tool, and whether it takes a device.
    tools: BTreeMap<String, (Arc<dyn Tool>, bool)>,
    devices: bool,
    place: Arc<Place>,
    inspector: Arc<Inspector>,
    agent: String,
    device: Option<String>,
    task: Arc<std::sync::Mutex<Option<crate::ledger::TaskId>>>,
    scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
    log: FabricCallLog,
    focus: Option<crate::place::Focus>,
    /// The agent's turn under way: cancelled when the turn is stopped or a call interrupted, so
    /// calls still waiting for an answer or under way on any device are withdrawn. Each turn has
    /// its own; the session outlives them (decision D111).
    turn_cancel: Mutex<CancellationToken>,
}

impl FabricSession {
    pub fn new(setup: FabricSetup<'_>) -> FabricSession {
        let settings = setup.settings;
        let by_name = |name: &str| setup.tools.iter().find(|tool| tool.definition().name == name).cloned();
        let mut tools = BTreeMap::new();
        let devices = settings.allow_devices && setup.place.is_routed();
        if devices {
            for name in DEVICE_TOOLS.iter().copied().chain([crate::place::ON_DEVICE]) {
                if let Some(tool) = by_name(name) {
                    tools.insert(format!("{PREFIX}{name}"), (tool, true));
                }
            }
        }
        if settings.allow_vault_read {
            for name in ["vault_search", "vault_read"] {
                if let Some(tool) = by_name(name) {
                    tools.insert(format!("{PREFIX}{name}"), (tool, false));
                }
            }
        }
        if settings.allow_http_request
            && let Some(tool) = by_name("http_request")
        {
            tools.insert(format!("{PREFIX}http_request"), (tool, false));
        }
        FabricSession {
            native_admitted: setup.native_admitted,
            dispatched: Default::default(),
            tools,
            devices,
            place: setup.place,
            inspector: setup.inspector,
            agent: setup.agent,
            device: setup.device,
            task: setup.task,
            scrubber: crate::shared::live_scrubber(&setup.home),
            log: setup.log,
            focus: setup.focus,
            turn_cancel: Mutex::new(CancellationToken::new()),
        }
    }

    /// Who asks, now: the task is the runtime's current one.
    fn origin(&self) -> ApprovalOrigin {
        let task_id = self.task.lock().unwrap().as_ref().map(|task| task.0.clone()).unwrap_or_default();
        ApprovalOrigin::Acp {
            native_admitted: self.native_admitted,
            agent: self.agent.clone(),
            task_id,
            device: self.device.clone(),
        }
    }

    /// A turn of the agent begins: its calls are withdrawn by `cancel_turn`.
    pub fn begin_turn(&self) {
        *self.turn_cancel.lock().unwrap() = CancellationToken::new();
    }

    /// The turn was stopped or a call interrupted: what its calls wait for, and what they run on
    /// any device, is withdrawn.
    pub fn cancel_turn(&self) {
        self.turn_cancel.lock().unwrap().cancel();
    }

    /// Whether it offers anything at all.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty() && !self.devices
    }

    /// The tools' names, for the agent's brief.
    pub fn tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.keys().cloned().collect();
        if self.devices {
            names.insert(0, format!("{PREFIX}devices"));
        }
        names
    }

    /// Answer one connection's requests until it ends (`conn` is cancelled when it does): a
    /// session may be served again on a later connection, after the agent reconnected.
    pub fn serve(
        self: Arc<Self>,
        mut requests: mpsc::UnboundedReceiver<FabricIncoming>,
        replies: mpsc::UnboundedSender<FabricReply>,
        conn: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let request = tokio::select! {
                    request = requests.recv() => match request { Some(request) => request, None => break },
                    _ = conn.cancelled() => break,
                };
                // Calls run side by side: one waiting on an approval holds up no other.
                let (session, replies, conn) = (self.clone(), replies.clone(), conn.clone());
                tokio::spawn(async move {
                    let FabricIncoming { req_id, method, params } = request;
                    let answer = session.answer(&method, &params, &conn).await;
                    let (result, error) = match answer {
                        Ok(result) => (Some(result), None),
                        Err(error) => (None, Some(error)),
                    };
                    let _ = replies.send((req_id, result, error));
                });
            }
            // The connection is over: its calls still under way are withdrawn.
            conn.cancel();
        })
    }

    pub async fn answer(&self, method: &str, params: &Value, conn: &CancellationToken) -> Result<Value, FabricError> {
        match method {
            "tools/list" => Ok(json!({ "tools": self.list() })),
            "tools/call" => {
                self.dispatched.store(true, std::sync::atomic::Ordering::SeqCst);
                let name = params["name"].as_str().unwrap_or_default();
                let arguments = match params.get("arguments") {
                    Some(Value::Object(map)) => Value::Object(map.clone()),
                    _ => json!({}),
                };
                Ok(self.call(name, arguments, conn).await)
            }
            other => Err(FabricError { code: -32601, message: format!("Method not found: {other}") }),
        }
    }

    fn list(&self) -> Vec<Value> {
        let mut listed = Vec::new();
        if self.devices {
            listed.push(json!({
                "name": format!("{PREFIX}devices"),
                "description": "List the user's devices that NyPi links: this computer and every paired one, with its \
                                system, home folder, whether it is connected, the coding agents it hosts, and the tools \
                                only it offers. Use the names with the other nypi_ tools.",
                "inputSchema": { "type": "object", "properties": {} },
            }));
        }
        for (name, (tool, takes_device)) in &self.tools {
            let definition = tool.definition();
            let mut schema = definition.parameters.clone();
            if *takes_device {
                require_device(&mut schema);
                // `nypi_on_device` declares its folder already.
                if name != &format!("{PREFIX}{}", crate::place::ON_DEVICE)
                    && let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut)
                {
                    properties.insert(
                        "folder".into(),
                        json!({ "type": "string", "description": "Working folder on that device (default: the user's home there)." }),
                    );
                }
            }
            let description = if *takes_device {
                format!(
                    "{} Runs on the device named by `device` (from nypi_devices), under that device's own rules; \
                     NyPi may ask the user first.",
                    definition.description
                )
            } else {
                definition.description.clone()
            };
            listed.push(json!({ "name": name, "description": description, "inputSchema": schema }));
        }
        listed
    }

    /// Carry out one call through the hub's gate: an MCP tool result, an error the agent reads
    /// when it is refused or fails.
    async fn call(&self, name: &str, mut arguments: Value, conn: &CancellationToken) -> Value {
        let started = Instant::now();
        if self.devices && name == format!("{PREFIX}devices") {
            let text = self.devices_text();
            self.keep(name, None, &arguments, &text, false, started);
            return result(&text, false);
        }
        let Some((tool, takes_device)) = self.tools.get(name).cloned() else {
            return result(&format!("{name} is not a tool of this NyPi fabric session"), true);
        };
        let underlying = name.trim_start_matches(PREFIX).to_string();
        // Where the call goes is the place's to read (decision D133), as the gate and the tool do.
        let device = self.place.device_named(&underlying, &arguments);
        if takes_device && device.is_none() {
            return result(&format!("{name} needs `device`: the device to run on, from {PREFIX}devices"), true);
        }
        // Keys an agent adds that the tool does not take (a summary of the call) are let go.
        if let Some(map) = arguments.as_object_mut() {
            map.remove("toolSummary");
        }
        let id = format!("f-{}", uuid::Uuid::now_v7().simple());
        let prepared = tool.prepare_arguments(arguments.clone());
        let call =
            ToolCall { id: id.clone(), name: underlying.clone(), arguments: prepared.clone(), arguments_error: None };
        let origin = self.origin();
        self.inspector.record(
            "fabric",
            json!({ "call": { "id": id, "tool": name, "device": device, "origin": origin, "summary": crate::inspector::call_summary(&underlying, &prepared) } }),
        );
        // Withdrawn when its connection ends or its turn is stopped.
        let turn = self.turn_cancel.lock().unwrap().clone();
        let stopped = || {
            let (conn, turn) = (conn.clone(), turn.clone());
            async move {
                tokio::select! {
                    _ = conn.cancelled() => {}
                    _ = turn.cancelled() => {}
                }
            }
        };
        // Stopped while it waits for an answer: the question is closed everywhere (dropping the
        // wait closes it), and the call does not run.
        let judged = tokio::select! {
            block = self.inspector.before_tool_call_as(&origin, &call, &prepared, self.focus.as_ref()) => Some(block),
            _ = stopped() => None,
        };
        let (text, is_error) = match judged {
            None => ("Operation aborted".to_string(), true),
            Some(Some(block)) => (block.reason, true),
            Some(None) => {
                let cancel = CancellationToken::new();
                let mut context = ToolContext::with_progress(id.clone(), underlying.clone(), cancel.clone(), None);
                context.focus = self.focus.clone();
                let running = tool.execute(prepared, context);
                tokio::pin!(running);
                // Stopped while it runs: the tool is told, and withdraws the call on its device;
                // its end is still awaited, so the device's word on it is not lost.
                let output = tokio::select! {
                    output = &mut running => output,
                    _ = stopped() => {
                        cancel.cancel();
                        running.await
                    }
                };
                match output {
                    Ok(output) => (text_of(&output.content), output.is_error),
                    Err(error) => (format!("{error:#}"), true),
                }
            }
        };
        let text = self.scrubber.scrub(&text);
        self.keep(name, device, &arguments, &text, is_error, started);
        self.inspector.record("fabric", json!({ "result": { "id": id, "isError": is_error } }));
        result(&text, is_error)
    }

    fn keep(
        &self,
        tool: &str,
        device: Option<String>,
        arguments: &Value,
        output: &str,
        is_error: bool,
        started: Instant,
    ) {
        // Scrubbed as the agent's own report of the call is, which `take_record` finds it by.
        let mut arguments = arguments.clone();
        self.scrubber.scrub_value(&mut arguments);
        let mut log = self.log.lock().unwrap();
        log.push_back(FabricCallRecord {
            tool: tool.to_string(),
            device,
            arguments,
            output: output.to_string(),
            is_error,
            duration_ms: started.elapsed().as_millis() as u64,
        });
        while log.len() > LOG_LIMIT {
            log.pop_front();
        }
    }

    pub fn devices_text(&self) -> String {
        let here = self.place.here_name().unwrap_or_else(|| "this computer".into());
        let mut lines = vec![format!("- {here}: the computer NyPi's hub runs on")];
        for device in self.place.devices() {
            let state = if device.connected { "connected" } else { "not connected" };
            let home = device.home.map(|home| format!(", home {home}")).unwrap_or_default();
            let hosts: Vec<String> = device
                .harnesses
                .iter()
                .filter(|harness| harness.available)
                .map(|harness| harness.name.clone())
                .collect();
            let hosts = if hosts.is_empty() { String::new() } else { format!(", coding agents: {}", hosts.join(", ")) };
            let own: Vec<String> = device
                .tools
                .iter()
                .filter(|tool| !DEVICE_TOOLS.contains(&tool.name.as_str()))
                .map(|tool| tool.name.clone())
                .collect();
            let own = if own.is_empty() {
                String::new()
            } else {
                format!(", its own tools (nypi_on_device): {}", own.join(", "))
            };
            lines.push(format!("- {} ({}, {}): {state}{home}{hosts}{own}", device.name, device.kind, device.system));
        }
        lines.join("\n")
    }
}

fn result(text: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

/// Make `device` a required argument of a routed tool's schema.
fn require_device(schema: &mut Value) {
    let Some(object) = schema.as_object_mut() else { return };
    let properties = object.entry("properties").or_insert_with(|| json!({}));
    if let Some(properties) = properties.as_object_mut() {
        properties.insert(
            "device".into(),
            json!({ "type": "string", "description": "The device to run on: a name from nypi_devices. Relative paths start at the user's home there, so give absolute paths." }),
        );
    }
    let required = object.entry("required").or_insert_with(|| json!([]));
    if let Some(required) = required.as_array_mut()
        && !required.iter().any(|name| name == "device")
    {
        required.push(json!("device"));
    }
}

/// The record a fabric call reported by the agent stands for: the oldest of `tool` whose
/// arguments are all among what the agent says it passed (an agent may add keys of its own).
pub fn take_record(log: &FabricCallLog, tool: &str, reported: &Value) -> Option<FabricCallRecord> {
    let mut log = log.lock().unwrap();
    let at = log.iter().position(|record| record.tool == tool && within(&record.arguments, reported))?;
    log.remove(at)
}

fn within(sent: &Value, reported: &Value) -> bool {
    match (sent, reported) {
        (Value::Object(sent), Value::Object(reported)) => {
            sent.iter().all(|(key, value)| key == "toolSummary" || reported.get(key) == Some(value))
        }
        (sent, reported) => sent == reported || reported.is_null(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_sessions_server_names_a_fabric_tool() {
        assert_eq!(fabric_tool("mcp_nypi_0a1b2c3d_nypi_bash", "nypi_0a1b2c3d"), Some("nypi_bash"));
        assert_eq!(fabric_tool("mcp__nypi_0a1b2c3d__nypi_read", "nypi_0a1b2c3d"), Some("nypi_read"));
        assert_eq!(fabric_tool("mcp_other_server_nypi_bash", "nypi_0a1b2c3d"), None);
        assert_eq!(fabric_tool("mcp_nypi_0a1b2c3d_rm", "nypi_0a1b2c3d"), None);
        assert_eq!(fabric_tool("run_command", "nypi_0a1b2c3d"), None);
    }

    /// agy 1.5.26 calls every MCP tool through one wrapper (decision D140): a fabric call is
    /// told by the wrapper's server and tool, and carries the tool's arguments inside it.
    #[test]
    fn a_lazy_call_is_a_fabric_call_only_for_this_sessions_server() {
        let server = "nypi_0a1b2c3d";
        let arguments = json!({ "device": "vps", "command": "cargo test" });
        let eager = fabric_call("mcp_nypi_0a1b2c3d_nypi_bash", &arguments, server);
        assert_eq!(eager, Some(("nypi_bash".into(), arguments.clone())));
        let lazy = json!({ "ServerName": server, "ToolName": "nypi_bash", "Arguments": arguments });
        assert_eq!(fabric_call("call_mcp_tool", &lazy, server), Some(("nypi_bash".into(), arguments.clone())));
        let camel = json!({ "serverName": server, "toolName": "nypi_bash", "arguments": arguments });
        assert_eq!(fabric_call("call_mcp_tool", &camel, server), Some(("nypi_bash".into(), arguments.clone())));
        for other in [
            json!({ "ServerName": "github", "ToolName": "nypi_bash", "Arguments": arguments }),
            json!({ "ServerName": "nypi_ffffffff", "ToolName": "nypi_bash", "Arguments": arguments }),
            json!({ "ServerName": server, "ToolName": "rm", "Arguments": arguments }),
            json!({ "ServerName": server }),
            json!({ "title": "MCP Tool nypi_bash" }),
        ] {
            assert_eq!(fabric_call("call_mcp_tool", &other, server), None, "{other}");
        }
        assert_eq!(fabric_call("run_command", &lazy, server), None, "only the wrapper is read as one");
    }

    #[test]
    fn a_reported_call_finds_its_record_despite_keys_the_agent_added() {
        let log: FabricCallLog = Arc::default();
        for (tool, path) in [("nypi_read", "/a"), ("nypi_read", "/b")] {
            log.lock().unwrap().push_back(FabricCallRecord {
                tool: tool.into(),
                device: Some("laptop".into()),
                arguments: json!({ "device": "laptop", "path": path }),
                output: format!("content of {path}"),
                is_error: false,
                duration_ms: 1,
            });
        }
        let reported = json!({ "device": "laptop", "path": "/b", "toolSummary": "Read b" });
        assert_eq!(take_record(&log, "nypi_read", &reported).unwrap().output, "content of /b");
        assert!(take_record(&log, "nypi_bash", &reported).is_none());
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_device_tool_requires_its_device() {
        let mut schema =
            json!({ "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] });
        require_device(&mut schema);
        assert_eq!(schema["required"], json!(["path", "device"]));
        assert!(schema["properties"]["device"].is_object());
    }
}
