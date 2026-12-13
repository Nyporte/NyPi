//! What a hub and a node say to each other (docs/devices.md sections 7 and 8, decision D66).
//! The hub sends calls; the node carries them out on its device and answers with what happened.
//! When it connects, a node declares its tools and says what it is, and the hub offers the
//! model exactly those tools for a thread at that place. Only data lives here, so both ends,
//! and a phone's app, can depend on it without each other.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A tool a node offers: what the model is told about it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDeclaration {
    pub name: String,
    pub description: String,
    /// JSON Schema of its arguments.
    pub parameters: Value,
    /// Its calls must not run beside other calls of the same reply.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sequential: bool,
}

/// One piece of what a call produced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Block {
    Text {
        text: String,
    },
    Image {
        /// Base64-encoded bytes.
        data: String,
        mime_type: String,
    },
}

/// What a call came to, or has produced so far.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CallResult {
    /// For the model.
    pub content: Vec<Block>,
    /// For logs and interfaces; the model does not see it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    pub is_error: bool,
    /// A hint that the run may stop after this batch of calls.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub terminate: bool,
}

impl CallResult {
    pub fn text(text: impl Into<String>) -> Self {
        CallResult { content: vec![Block::Text { text: text.into() }], ..Default::default() }
    }

    pub fn error(text: impl Into<String>) -> Self {
        CallResult { is_error: true, ..CallResult::text(text) }
    }
}

/// One call for a node to carry out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    /// Only a final result is consumed. Older clients receive progress by default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quiet: bool,
    /// New for every call: a node carries out an id once and never again.
    pub id: String,
    /// The ledger task it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub tool: String,
    pub arguments: Value,
    /// The folder of the thread it comes from, on the node's device.
    pub folder: String,
}

/// The hub's epoch, signed by the hub's own key (decision D133): what shows a hub that was replaced
/// that another holds its key at a higher epoch. Made and checked in `nypi-mesh` (`epoch.rs`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpochProof {
    pub epoch: u64,
    /// The hub key's public half, and its signature, in base64.
    pub public_key: String,
    pub signature: String,
}

/// From the hub to a node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToNode {
    Call(Call),
    Cancel {
        id: String,
    },
    /// Are you there? A node answers `pong`; a link that stays silent is taken as lost.
    Ping,
    /// The hub has the last word on this call: the node may forget it (its journal keeps it
    /// until then, and hands it over again on every new link).
    Ack {
        id: String,
    },
    /// What does `folder` on your device say about how to work in it (decision D80)? A node
    /// answers `place_context` with the same id. Reading only: nothing is carried out.
    ReadPlaceContext {
        id: String,
        folder: String,
    },
    /// Where the hub can be reached directly now, and its epoch (decision D94): sent when the
    /// list changes. A node keeps it for its next connect; it carries out nothing.
    Hub {
        epoch: u64,
        direct: Vec<String>,
        /// The hub key's signature of `epoch` (decision D133), which the node keeps to show a hub
        /// that was replaced. An older hub sends none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<EpochProof>,
    },
    /// Update this machine's NyPi (decision D98): to `version`, or the latest release. The node
    /// lets its calls finish, checks the release itself against its own release key, answers
    /// `updated`, then starts again on the new version.
    Update {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    /// Start the coding harness `agent` (one the node's own settings name) in `cwd` on the
    /// device, for an ACP session `id` (decision D110). The hub names the harness only; how it is
    /// started is the device's. With `fabric_server_name`, the node also serves the task's
    /// Fabric MCP endpoint on its loopback and says how the harness reaches it.
    AcpOpen {
        /// This hub understands sequenced deliveries and acknowledges them.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replay: bool,
        id: String,
        agent: String,
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fabric_server_name: Option<String>,
        /// How the harness reaches the endpoint; None: as the device's own profile says (D111).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fabric_transport: Option<FabricTransport>,
    },
    /// One line of ACP JSON-RPC for the harness's stdin.
    AcpSend {
        /// Counts stdin frames handed to this session. Older hubs leave this zero.
        #[serde(default)]
        sequence: u64,
        id: String,
        line: String,
    },
    /// The hub took this numbered harness frame, including a duplicate after reconnect.
    AcpAck {
        id: String,
        sequence: u64,
    },
    /// Check that a retained session still exists on this device after a link replacement.
    AcpResume {
        id: String,
        sent: u64,
    },
    /// End the session: the harness and its endpoint are stopped.
    AcpClose {
        id: String,
    },
    /// The hub's answer to a `fabric_request` of session `session_id`.
    FabricResponse {
        session_id: String,
        req_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FabricError>,
    },
}

/// A coding harness a node can start in its own sandbox (decision D110).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessDeclaration {
    /// Additional facts when the machine takes a fleet sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<HarnessProfile>,
    /// The profile's name: `agy`, `codex`, or a name under `tasks.acpAgents` on that device.
    pub name: String,
    /// The protocol it speaks: `acp`.
    pub protocol: String,
    /// It is turned on and its program is found on the device.
    #[serde(default)]
    pub available: bool,
    /// How it reaches a Fabric endpoint, as the device's own profile says (decision D111).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_transport: Option<FabricTransport>,
}

/// A refusal reported by the harness itself. The hub carries this independently of login.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HarnessUnavailable {
    Quota,
    RateLimited,
    SignedOut,
}

impl std::fmt::Display for HarnessUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Quota => "quota exhausted",
            Self::RateLimited => "rate limited",
            Self::SignedOut => "sign-in required",
        })
    }
}

/// A machine's own profile and the result of its last explicit sign-in and message check.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HarnessProfile {
    pub installed: bool,
    pub enabled: bool,
    pub model: Option<String>,
    pub thinking: Option<String>,
    /// Whether this machine, when acting as a hub, permits native after this named worker.
    pub fallback: bool,
    pub checked_at: Option<String>,
    /// Timestamp of the last conclusive account check; an unrelated diagnostic can be newer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_checked_at: Option<String>,
    #[serde(default)]
    pub signed_in: Option<bool>,
    pub unavailable: Option<HarnessUnavailable>,
    pub passed: Option<bool>,
}

impl HarnessProfile {
    /// Older nodes supplied one timestamp when their diagnostic reached the account.
    pub fn account_time(&self) -> Option<&str> {
        if let Some(at) = self.account_checked_at.as_deref() {
            return Some(at);
        }
        if self.unavailable.is_some() || self.signed_in.is_some() || self.passed == Some(true) {
            return self.checked_at.as_deref();
        }
        None
    }
}

/// How a harness on a node reaches the task's Fabric MCP endpoint on that node's loopback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FabricTransport {
    /// Streamable HTTP, straight to the endpoint.
    #[default]
    Http,
    /// A command (`nypi mcp-bridge`) that relays stdio to the endpoint.
    Stdio,
}

/// How a harness reaches the task's Fabric MCP endpoint: an ACP `McpServer`, in exactly the
/// shape `session/new` takes it. Only the two shapes a node serves are here: an HTTP server
/// (`"type": "http"`) and a command over stdio, ACP's default, which has no `type`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpServerConfig {
    /// Streamable HTTP, with the session's token in a header.
    Http {
        #[serde(rename = "type")]
        kind: HttpKind,
        name: String,
        url: String,
        headers: Vec<NamedValue>,
    },
    /// A command (`nypi mcp-bridge`) the harness starts, with the token in its environment.
    Stdio { name: String, command: String, args: Vec<String>, env: Vec<NamedValue> },
}

/// The `type` of an HTTP `McpServer`: always `"http"`, so that a server without it is read as
/// a stdio one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HttpKind {
    #[default]
    #[serde(rename = "http")]
    Http,
}

impl McpServerConfig {
    /// As JSON, for an ACP request built as a `Value`.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("an McpServerConfig is strings only")
    }
}

/// An HTTP header of an HTTP `McpServer`, or a variable of a stdio one's environment. Its value
/// carries the session's token, so `Debug` leaves it out.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedValue {
    pub name: String,
    pub value: String,
}

impl std::fmt::Debug for NamedValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NamedValue").field("name", &self.name).field("value", &"<hidden>").finish()
    }
}

/// A JSON-RPC error for a Fabric MCP request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricError {
    pub code: i64,
    pub message: String,
}

/// One context file of a folder (an `AGENTS.md` on the way down to it), as its device reads it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextText {
    pub path: String,
    pub content: String,
}

/// A skill a folder offers, by name; its text stays on the device until it is read there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillNote {
    pub name: String,
    pub description: String,
    /// Where its file is on the device, to be read there (decision D83).
    #[serde(default)]
    pub path: String,
}

/// A specialist a folder defines, as the device declares it (decision D83). A hub uses a
/// native one (a model and instructions, working through the hub's tools at the device) and
/// never runs an external one's command: that would be a program written on one device run on
/// another.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpecialistNote {
    pub name: String,
    pub description: String,
    /// `native` or `external`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    pub instructions: String,
}

/// What a folder on a device says about how to work in it. The device decides what of this
/// it gives: a folder's own settings only where its owner trusted the folder there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaceContext {
    pub context_files: Vec<ContextText>,
    /// The folder's own NyPi settings, when the folder is trusted on its device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trusted_settings: Option<serde_json::Value>,
    pub skills: Vec<SkillNote>,
    /// The names of the specialists the folder defines.
    pub specialists: Vec<String>,
    /// And what each is (decision D83).
    pub specialist_profiles: Vec<SpecialistNote>,
}

/// From a node to the hub: who it is, and what became of each call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromNode {
    /// The first thing a node says on a link, and again whenever what it offers changes.
    Hello {
        report: Report,
    },
    Pong,
    Started {
        id: String,
    },
    /// What the call has produced so far, as it is produced.
    Output {
        id: String,
        partial: CallResult,
    },
    Finished {
        id: String,
        result: CallResult,
    },
    /// The node will not carry it out, by its own device's rules or because it has seen the id.
    Refused {
        id: String,
        reason: String,
    },
    /// The answer to `read_place_context`.
    PlaceContext {
        id: String,
        context: PlaceContext,
    },
    /// The answer to `update`: whether the new version is in place, and what was done.
    Updated {
        id: String,
        ok: bool,
        message: String,
    },
    /// The harness of session `id` started; `mcp_server` is the ACP `McpServer` that reaches its
    /// Fabric MCP endpoint, for `session/new`.
    AcpOpened {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mcp_server: Option<McpServerConfig>,
    },
    AcpOpenFailed {
        id: String,
        reason: String,
    },
    /// One line the harness wrote on its stdout.
    AcpRecv {
        id: String,
        line: String,
    },
    /// A retained JSON-RPC frame. The hub consumes each sequence once per session.
    AcpDelivery {
        id: String,
        sequence: u64,
        line: String,
    },
    /// The harness ended, with the last of what it wrote to stderr.
    AcpClosed {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stderr_tail: Option<String>,
    },
    /// A `tools/list` or `tools/call` the harness made of the task's Fabric MCP endpoint, for the
    /// hub to judge and carry out; answered with `fabric_response`.
    FabricRequest {
        session_id: String,
        req_id: String,
        method: String,
        params: Value,
    },
}

impl FromNode {
    /// The call this is about, when it is about one.
    pub fn id(&self) -> Option<&str> {
        match self {
            FromNode::Started { id }
            | FromNode::Output { id, .. }
            | FromNode::Finished { id, .. }
            | FromNode::Refused { id, .. } => Some(id),
            // An answer to a question, or a word of an ACP session: not a word on a call.
            FromNode::Hello { .. }
            | FromNode::Pong
            | FromNode::PlaceContext { .. }
            | FromNode::Updated { .. }
            | FromNode::AcpOpened { .. }
            | FromNode::AcpOpenFailed { .. }
            | FromNode::AcpDelivery { .. }
            | FromNode::AcpRecv { .. }
            | FromNode::AcpClosed { .. }
            | FromNode::FabricRequest { .. } => None,
        }
    }

    /// The ACP session this is about, when it is about one.
    pub fn acp_id(&self) -> Option<&str> {
        match self {
            FromNode::AcpOpened { id, .. }
            | FromNode::AcpOpenFailed { id, .. }
            | FromNode::AcpDelivery { id, .. }
            | FromNode::AcpRecv { id, .. }
            | FromNode::AcpClosed { id, .. } => Some(id),
            FromNode::FabricRequest { session_id, .. } => Some(session_id),
            _ => None,
        }
    }

    /// Whether this is the last word on its call.
    pub fn ends_call(&self) -> bool {
        matches!(self, FromNode::Finished { .. } | FromNode::Refused { .. })
    }
}

/// What kind of device a node is on: it decides what the node can offer at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Computer,
    Android,
    Iphone,
}

/// Who a node is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    /// The device's name, as the owner knows it.
    pub name: String,
    pub kind: DeviceKind,
    /// Its operating system.
    pub system: String,
    /// The NyPi version the node was built from.
    #[serde(default)]
    pub version: String,
    /// The user's home folder on the device, where `~` points and its shell and security
    /// setup lives; the hub asks before a call changes those, as it does at home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
}

/// Sampled with a link heartbeat, never on a tool call. Older nodes omit the sample.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MachineHealth {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_one: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_memory: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_disk: Option<u64>,
}

/// Only the node's own user settings describe how it runs tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePolicy {
    pub approval: DeviceApproval,
    pub sandbox: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeviceApproval {
    Off,
    Risky,
    All,
}

/// What a node tells the hub when it connects, and again when it changes: the hub's register of
/// nodes (devices.md section 8) is the last report of each.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<Box<MachineHealth>>,
    /// Operational policy read on the device that executes its calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<DevicePolicy>,
    pub identity: Identity,
    pub tools: Vec<ToolDeclaration>,
    /// The calls it is carrying out now.
    #[serde(default)]
    pub running: Vec<String>,
    /// The machine runs the relay too: a fleet update leaves it alone unless asked (D98).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relay: bool,
    /// The coding harnesses this node can host (decision D110). None for phones and older nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harnesses: Vec<HarnessDeclaration>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn calls_and_what_comes_back_keep_their_wire_shape() {
        let call = ToNode::Call(Call {
            quiet: false,
            id: "c-1".into(),
            task: Some("t-9".into()),
            tool: "bash".into(),
            arguments: json!({ "command": "ls" }),
            folder: "/Users/x/site".into(),
        });
        let wire = serde_json::to_value(&call).unwrap();
        assert_eq!(
            wire,
            json!({ "type": "call", "id": "c-1", "task": "t-9", "tool": "bash",
                    "arguments": { "command": "ls" }, "folder": "/Users/x/site" })
        );
        assert_eq!(serde_json::from_value::<ToNode>(wire).unwrap(), call);
        assert_eq!(
            serde_json::to_value(ToNode::Cancel { id: "c-1".into() }).unwrap(),
            json!({ "type": "cancel", "id": "c-1" })
        );

        let finished = FromNode::Finished { id: "c-1".into(), result: CallResult::text("a.txt") };
        assert_eq!(
            serde_json::to_value(&finished).unwrap(),
            json!({ "type": "finished", "id": "c-1",
                    "result": { "content": [{ "type": "text", "text": "a.txt" }], "isError": false } })
        );
        let refused = json!({ "type": "refused", "id": "c-2", "reason": "the phone is locked" });
        let refused: FromNode = serde_json::from_value(refused).unwrap();
        assert_eq!((refused.id(), refused.ends_call()), (Some("c-2"), true));
        assert_eq!(serde_json::to_value(ToNode::Ping).unwrap(), json!({ "type": "ping" }));
        assert_eq!(serde_json::from_value::<FromNode>(json!({ "type": "pong" })).unwrap().id(), None);
        // What an older node leaves out reads as its default.
        let bare: CallResult = serde_json::from_value(json!({ "content": [] })).unwrap();
        assert_eq!(bare, CallResult::default());
    }

    #[test]
    fn a_node_declares_what_it_is_and_what_it_can_do() {
        let report = Report {
            health: None,
            policy: None,
            relay: false,
            identity: Identity {
                name: "laptop".into(),
                kind: DeviceKind::Computer,
                system: "macos".into(),
                version: "0.1.0".into(),
                home: None,
            },
            tools: vec![ToolDeclaration {
                name: "read".into(),
                description: "Read a file".into(),
                parameters: json!({ "type": "object" }),
                sequential: false,
            }],
            running: vec![],
            harnesses: vec![],
        };
        let wire = serde_json::to_value(&report).unwrap();
        assert_eq!(wire["identity"]["kind"], "computer");
        assert!(wire.get("harnesses").is_none(), "an older hub sees nothing new");
        assert_eq!(
            wire["tools"][0],
            json!({ "name": "read", "description": "Read a file", "parameters": { "type": "object" } })
        );
        assert_eq!(serde_json::from_value::<Report>(wire).unwrap(), report);
    }

    #[test]
    fn acp_sessions_and_fabric_requests_keep_their_wire_shape() {
        let open = ToNode::AcpOpen {
            replay: false,
            id: "a-1".into(),
            agent: "agy".into(),
            cwd: "/srv/app".into(),
            task: Some("t-1".into()),
            fabric_server_name: Some("nypi_0a1b2c3d".into()),
            fabric_transport: Some(FabricTransport::Http),
        };
        let wire = serde_json::to_value(&open).unwrap();
        assert_eq!(
            wire,
            json!({ "type": "acp_open", "id": "a-1", "agent": "agy", "cwd": "/srv/app", "task": "t-1",
                    "fabric_server_name": "nypi_0a1b2c3d", "fabric_transport": "http" })
        );
        assert_eq!(serde_json::from_value::<ToNode>(wire).unwrap(), open);
        // An older hub's open, without the fabric, reads with its defaults.
        let bare: ToNode =
            serde_json::from_value(json!({ "type": "acp_open", "id": "a-2", "agent": "agy", "cwd": "/" })).unwrap();
        assert!(matches!(bare, ToNode::AcpOpen { fabric_server_name: None, fabric_transport: None, .. }));
        for message in [
            ToNode::AcpSend { sequence: 1, id: "a-1".into(), line: "{}".into() },
            ToNode::AcpClose { id: "a-1".into() },
            ToNode::FabricResponse {
                session_id: "a-1".into(),
                req_id: "r-1".into(),
                result: Some(json!({ "tools": [] })),
                error: None,
            },
            ToNode::FabricResponse {
                session_id: "a-1".into(),
                req_id: "r-2".into(),
                result: None,
                error: Some(FabricError { code: -32601, message: "Method not found".into() }),
            },
        ] {
            let wire = serde_json::to_value(&message).unwrap();
            assert_eq!(serde_json::from_value::<ToNode>(wire).unwrap(), message);
        }
        for message in [
            FromNode::AcpOpened {
                id: "a-1".into(),
                mcp_server: Some(McpServerConfig::Http {
                    kind: HttpKind::Http,
                    name: "nypi_0a1b2c3d".into(),
                    url: "http://127.0.0.1:4100/mcp".into(),
                    headers: vec![],
                }),
            },
            FromNode::AcpOpenFailed { id: "a-1".into(), reason: "agy is not installed".into() },
            FromNode::AcpRecv { id: "a-1".into(), line: "{}".into() },
            FromNode::AcpClosed { id: "a-1".into(), reason: Some("exited".into()), stderr_tail: None },
            FromNode::FabricRequest {
                session_id: "a-1".into(),
                req_id: "r-1".into(),
                method: "tools/list".into(),
                params: json!({}),
            },
        ] {
            let wire = serde_json::to_value(&message).unwrap();
            let back = serde_json::from_value::<FromNode>(wire).unwrap();
            assert_eq!(back, message);
            // Never taken for a word on a call, so the hub never acknowledges it as one.
            assert_eq!((back.id(), back.ends_call(), back.acp_id()), (None, false, Some("a-1")));
        }
        assert_eq!(serde_json::to_value(FabricTransport::Stdio).unwrap(), json!("stdio"));
    }

    /// The ACP `McpServer` a node hands back keeps the shape the node wrote as plain JSON before
    /// it was typed, so an older hub or node on the other end reads it as it always did.
    #[test]
    fn a_fabric_mcp_server_keeps_acps_wire_shape() {
        let http = McpServerConfig::Http {
            kind: HttpKind::Http,
            name: "nypi_0a1b2c3d".into(),
            url: "http://127.0.0.1:4100/mcp".into(),
            headers: vec![NamedValue { name: "Authorization".into(), value: "Bearer t0k3n".into() }],
        };
        let http_wire = json!({
            "type": "http",
            "name": "nypi_0a1b2c3d",
            "url": "http://127.0.0.1:4100/mcp",
            "headers": [{ "name": "Authorization", "value": "Bearer t0k3n" }],
        });
        let stdio = McpServerConfig::Stdio {
            name: "nypi_0a1b2c3d".into(),
            command: "/usr/local/bin/nypi".into(),
            args: vec!["mcp-bridge".into(), "--url".into(), "http://127.0.0.1:4100/mcp".into()],
            env: vec![NamedValue { name: "NYPI_FABRIC_AUTH".into(), value: "t0k3n".into() }],
        };
        let stdio_wire = json!({
            "name": "nypi_0a1b2c3d",
            "command": "/usr/local/bin/nypi",
            "args": ["mcp-bridge", "--url", "http://127.0.0.1:4100/mcp"],
            "env": [{ "name": "NYPI_FABRIC_AUTH", "value": "t0k3n" }],
        });
        for (server, wire) in [(http, http_wire), (stdio, stdio_wire)] {
            assert_eq!(serde_json::to_value(&server).unwrap(), wire);
            assert_eq!(server.to_value(), wire);
            assert_eq!(serde_json::from_value::<McpServerConfig>(wire.clone()).unwrap(), server);
            // Inside the message, as an older node sent it.
            let opened = json!({ "type": "acp_opened", "id": "a-1", "mcp_server": wire });
            let read = serde_json::from_value::<FromNode>(opened.clone()).unwrap();
            assert_eq!(read, FromNode::AcpOpened { id: "a-1".into(), mcp_server: Some(server.clone()) });
            assert_eq!(serde_json::to_value(&read).unwrap(), opened);
            assert!(!format!("{server:?}").contains("t0k3n"), "the token stays out of Debug");
        }
        let bare = serde_json::from_value::<FromNode>(json!({ "type": "acp_opened", "id": "a-2" })).unwrap();
        assert_eq!(bare, FromNode::AcpOpened { id: "a-2".into(), mcp_server: None });
        assert_eq!(serde_json::to_value(&bare).unwrap(), json!({ "type": "acp_opened", "id": "a-2" }));
        // Another `type` is not taken for either shape.
        let sse = json!({ "type": "sse", "name": "x", "url": "http://127.0.0.1:1/sse", "headers": [] });
        assert!(serde_json::from_value::<McpServerConfig>(sse).is_err());
    }

    #[test]
    fn a_report_from_an_older_node_reads_with_no_harnesses() {
        let older = json!({
            "identity": { "name": "vps", "kind": "computer", "system": "linux", "version": "0.3.0" },
            "tools": [], "running": []
        });
        let report: Report = serde_json::from_value(older).unwrap();
        assert!(report.harnesses.is_empty());
        let declared = HarnessDeclaration {
            profile: None,
            name: "agy".into(),
            protocol: "acp".into(),
            available: true,
            mcp_transport: None,
        };
        let report = Report { harnesses: vec![declared.clone()], ..report };
        let wire = serde_json::to_value(&report).unwrap();
        assert_eq!(wire["harnesses"], json!([{ "name": "agy", "protocol": "acp", "available": true }]));
        assert_eq!(serde_json::from_value::<Report>(wire).unwrap().harnesses, [declared]);
    }
}
