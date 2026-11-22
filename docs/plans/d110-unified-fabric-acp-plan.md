# NyPi Plan: Unified Device Fabric — Node-Hosted ACP Harnesses & Task-Scoped Fabric MCP Bridge (D110)

This plan builds on `main` (`f17d30ff`, post-`D109`). `D109` made coding agents over the Agent Client Protocol (`agy` by
default, or any agent under `tasks.acpAgents`) the default task worker on the Hub's own computer, running inside NyPi's
sandbox and approval gate. However, `D109` left two architectural asymmetries against NyPi's multi-device model (`D66`,
`D79`, `D80`, `D84`):

1. **Local-only ACP spawning**: `AcpWorker` spawns `agy` directly inside the Hub process and `TaskPool::route`
   hard-routes any task targeting a remote device (`brief.place.device.is_some()`) back to `WorkerRunner::Native`. A
   coding agent installed on a remote VPS or laptop (e.g. `agy` or `codex` on a paired `nypi node`) cannot be used.
2. **Single-machine silo for external harnesses**: `AcpWorker::open` sends `"mcpServers": []` in `session/new`. Even on
   the Hub's own computer, an ACP harness can only see local files and local shell; it cannot read files, run commands,
   or invoke device tools on other paired devices, nor read the Vault or perform brokered `cred://` HTTP requests. The
   user's devices do not appear as one unified fabric to third-party harnesses.

Following Principles **A1** (single shape of observability), **A4** (unforgeable evidence & traceability), **A6**
(parallelism across devices), **A7** (protocol compatibility), **B2** (delegate to specialized harnesses), **B6** (never
silent), and **D66** (one Hub brain, thin keyless Nodes, each device defends itself):

- **Make ACP harness hosting a first-class, symmetric `Node` capability.** Both the Hub's in-process local Node
  (`device::this_computer`) and every remote `nypi node` declare which ACP harnesses they host (`Report.harnesses`) and
  launch them inside **that device's own sandbox and `Protected` rules**, multiplexing ACP JSON-RPC lines over the
  existing Hub↔Node link (in-memory locally, pinned TLS 1.3 / Relay remotely). `nypi-node` keeps **zero** model,
  session, or provider dependencies so phone builds remain intact.
- **Project the entire device fabric into every ACP session via a Task-Scoped Fabric MCP Bridge.** In `session/new`,
  NyPi injects a per-session, minimal-privilege MCP server backed by the Hub's `Place`, `Inspector`, `Guardian`, and
  `LiveScrubber`. Any ACP harness on any device uses its fast native tools locally and reaches every other device (plus
  read-only Vault and `cred://` brokered `http_request`) through the injected `nypi_*` MCP tools — making all of the
  user's devices one unified execution plane without ever exposing `hub.sock`, model keys, or Vault write access.

Execute all sections below as one clean, well-tested commit (`D110`), updating `docs/architecture.md` (body §1–§4 and
decision `D110` in §5), `docs/devices.md`, `docs/roadmap.md`, `docs/overview.md`, `docs/usage.md`, and `AGENTS.md`, and
archiving `docs/d110-unified-fabric-acp-plan.md` into `docs/plans/d110-unified-fabric-acp-plan.md` in the same commit.

Strict hygiene rule (Decision D97): never include any personal domain, IP address, gateway name, username, or local home
path in code, tests, comments, or docs; use RFC 2606 names (`nypi.example.com`, `api.example.com`) and neutral
placeholders (`vps`, `laptop`, `/home/user`, `127.0.0.1`) only.

Every check must pass before committing:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (zero external network calls; faux providers, in-memory duplex streams, and loopback only)
- `./scripts/build-board.sh && cargo build` (if board proto/UI changed)

---

## 0. Empirical Verification Baseline (Live Probe of `agy 1.5.13` under macOS Seatbelt)

Before designing `D110`, `agy acp --stdio` (`v1.5.13`) was probed live inside NyPi's macOS `sandbox-exec` Seatbelt
profile (`(deny file-write* (subpath ...))` and `(deny network-outbound (remote unix-socket (subpath ".../run")))`).
These verified behaviors **must** be respected by the implementation:

1. **Both `stdio` and Streamable `http` `mcpServers` in `session/new` work end-to-end inside Seatbelt**:
   - `stdio` shape: `{ "name": "<server>", "command": "<exe>", "args": [...], "env": [{ "name": "...", "value": "..." }] }`
   - `http` shape: `{ "type": "http", "name": "<server>", "url": "http://127.0.0.1:<port>/mcp", "headers": [{ "name": "Authorization", "value": "Bearer <token>" }] }`
   - Loopback TCP (`127.0.0.1:<ephemeral_port>`) is permitted by both macOS Seatbelt (which only blocks Unix sockets in
     `run/`) and Linux `bwrap` (which shares the host network namespace; no `--unshare-net`).
2. **`initialize` does NOT advertise `mcpCapabilities` on `agy 1.5.13`**, even though both `stdio` and `http` MCP
   servers are fully supported. Do **not** gate MCP injection on `agentCapabilities.mcpCapabilities`; make transport
   configurable per agent (`mcpTransport: "http" | "stdio"`, defaulting to `"http"` for `agy` and `"stdio"` for generic
   `AcpAgentSettings::default()` since the ACP spec mandates `stdio` for all compliant agents).
3. **MCP handshake quirks observed on `agy 1.5.13`**:
   - Before `initialize`, `agy` sends `POST /mcp` (or stdio) with method `"server/discover"`. Returning standard JSON-RPC
     error `-32601 Method not found` makes it fall back cleanly to `"initialize"` (`protocolVersion: "2025-11-25"`),
     `"notifications/initialized"`, and `"tools/list"`.
   - For HTTP MCP, `agy` also sends unauthenticated `GET /.well-known/oauth-protected-resource/mcp` and
     `GET /.well-known/oauth-protected-resource`. Return `404 Not Found` (never `500`).
   - For JSON-RPC notifications (missing or null `id`, such as `notifications/initialized` and
     `notifications/roots/list_changed`), HTTP POST must return `202 Accepted` with an empty body.
4. **Double-approval hazard (CRITICAL)**:
   - `agy` emits `session/request_permission` (`kind: "other"`, `name: "mcp_<server>_<tool>"`, options `allow_once` /
     `reject_once`) **before** calling an injected MCP tool.
   - If `AcpWorker::ask` puts that permission request through `Inspector`+user AND the Hub's Fabric MCP handler ALSO puts
     the underlying `Place` call through `Inspector`+user, the user gets prompted twice for the same call.
   - Conversely, other ACP agents (or `agy` in `auto` mode) may invoke MCP tools *without* sending
     `session/request_permission`, so the **Hub's Fabric MCP handler MUST be the single authoritative, unbypassable
     gate** (Guard → Guardian → User Approval → target Node Guard & Sandbox).
   - Solution: give each session's injected MCP server an **unforgeable per-session nonce name** (e.g.
     `nypi_<8hex>`). In `AcpWorker::ask`, when a `session/request_permission` matches `mcp_<nonce_name>_*` or
     `mcp__<nonce_name>__*`, reply `allow_once` immediately and let the Hub's `FabricSession` perform the authoritative
     single approval when `tools/call` arrives milliseconds later.
5. **Empty `tool_call_update` output for MCP calls (CRITICAL evidence gap)**:
   - On `agy 1.5.13`, `session/update` (`tool_call_update`, `status: "completed"`) for an MCP tool contains **neither**
     `content` **nor** `rawOutput`. Without compensation, NyPi's session transcript and `evidence.rs` would only record
     `"Done."` instead of the real cross-device file content or command output.
   - Furthermore, `agy` injects an extra `"toolSummary"` field into ACP `tool_call.args`/`rawInput` that it strips before
     sending `tools/call.params.arguments` to the MCP server.
   - Solution: `FabricSession` records every completed `tools/call` (real scrubbed output, `is_error`, `duration_ms`,
     stripped tool name, target device, arguments) into a per-task `FabricCallLog` shared with `AcpWorker`. When
     `AcpWorker::end_tool` finishes a Fabric MCP tool call and `output_text(update)` is `None`, it pops the matching
     record from `FabricCallLog` (matching tool name + subset-matching arguments to ignore `toolSummary`), populates the
     real scrubbed output and `details` (`fabricTool`, `fabricDevice`), and runs the normal `[tN]` citation hook.

---

## 1. Unified Architecture

```mermaid
flowchart TB
    P["Principal (decides, assigns TaskBrief + Place + Runner, reviews dossier)"]

    subgraph Hub["Hub (Single Brain · Stores · Inspector + Guardian · Audit · Evidence)"]
        TP["TaskPool (routes by target Node's Report.harnesses)"]
        NW["Native Worker Loop<br/>(Hub-local model, cross-device atomic tools)"]
        AW["ACP Worker Loop (ExternalLoop)<br/>(Position-transparent: local or remote Node)"]
        FB["Task-Scoped FabricSession<br/>(Authoritative MCP Gate: Place::judged → Inspector/Guardian → Node → LiveScrubber)"]
        TP --> NW & AW
        AW <-->|"FabricCallLog (evidence backfill)"| FB
    end

    subgraph Nodes["Symmetric Node Layer (Zero model/session/provider code)"]
        LN["Local In-Process Node (Hub's machine)<br/>• Atomic tools + Sandbox<br/>• LocalHarnessHost + Loopback Fabric MCP"]
        RN["Remote Node (VPS / Laptop over TLS 1.3 / Relay)<br/>• Atomic tools + Sandbox<br/>• LocalHarnessHost + Loopback Fabric MCP"]
        PN["Phone Node (no harnesses)<br/>• Device-specific tools only"]
    end

    NW -- "ToNode::Call" --> LN & RN & PN
    AW <== "NodeAcpSession (AcpOpen / AcpSend / AcpRecv / AcpClose)" ==> LN & RN
    LN & RN -. "FabricRequest / FabricResponse (over existing Node link)" .-> FB
    FB -- "ToNode::Call (authorized cross-device execution)" --> LN & RN & PN
```

Core invariants:
1. **Symmetric local & remote ACP**: Local `agy` and remote VPS `agy` go through the exact same `NodeLink::open_acp`
   abstraction (`device::this_computer` registers `LocalHarnessHost` in both Hub and standalone `nypi node`).
2. **Device sovereignty**: Each device decides what harnesses it exposes and how to launch them from **its own**
   `~/.nypi/settings.json` (`tasks.agy`, `tasks.acpAgents`). The Hub never sends arbitrary executable paths or CLI flags
   to a Node.
3. **Zero model/session bloat in `nypi-node`**: `nypi-node` only hosts a generic `HarnessHost` trait, streams opaque
   JSON-RPC lines, and runs a tiny `127.0.0.1` HTTP/1.1 MCP forwarder using dependencies it already has (`tokio`, `ring`,
   `serde_json`).
4. **No `hub.sock` exposure, no secret leakage**: External harnesses never touch `~/.nypi/run/*`, never receive Hub
   provider API keys (`own_keys` stripped), never read `secrets.enc`, and cannot write `~/.nypi/vault` directly.
5. **Single authoritative gate & complete evidence**: Every local action of a remote harness is judged against that
   device's `CallTarget` (remote home + remote cwd) AND sandboxed by that device's OS sandbox; every cross-device Fabric
   MCP action is judged once by Hub `FabricSession` (`Inspector` + `Guardian` + User Approval) + target Node `Guard` +
   target OS sandbox, scrubbed with `LiveScrubber`, and backfilled into the task session and `Evidence Manifest`.

---

## 2. Wire Protocol Changes (`crates/nypi-node-proto`)

Keep `nypi-node-proto` serde-only with zero NyPi crate dependencies. Every new field on existing structs uses
`#[serde(default)]` for rolling-upgrade compatibility with older nodes.

### 2.1 `Report` and Harness Declarations (`crates/nypi-node-proto/src/lib.rs`)

Add:

```rust
/// A coding harness this node can start in its own sandbox (decision D110).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessDeclaration {
    /// Profile name (`agy`, or a key under `tasks.acpAgents` on that device).
    pub name: String,
    /// Protocol spoken; `"acp"` today.
    pub protocol: String,
    /// Whether the harness is enabled and its binary resolves on this device.
    #[serde(default)]
    pub available: bool,
}

/// How an ACP agent on a node connects to the node's local Fabric MCP endpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FabricTransport {
    #[default]
    Http,
    Stdio,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricError {
    pub code: i64,
    pub message: String,
}
```

Extend `Report`:

```rust
/// Coding harnesses this node can host (decision D110). Empty for phones and older nodes.
#[serde(default, skip_serializing_if = "Vec::is_empty")]
pub harnesses: Vec<HarnessDeclaration>,
```

### 2.2 Multiplexed ACP & Fabric Frames on `ToNode` / `FromNode`

Add to `ToNode`:
- `AcpOpen { id: String, agent: String, cwd: String, #[serde(default, skip_serializing_if = "Option::is_none")] task: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] fabric_server_name: Option<String>, #[serde(default)] fabric_transport: FabricTransport }`
- `AcpSend { id: String, line: String }`
- `AcpClose { id: String }`
- `FabricResponse { session_id: String, req_id: String, #[serde(default, skip_serializing_if = "Option::is_none")] result: Option<Value>, #[serde(default, skip_serializing_if = "Option::is_none")] error: Option<FabricError> }`

Add to `FromNode`:
- `AcpOpened { id: String, #[serde(default, skip_serializing_if = "Option::is_none")] mcp_server: Option<Value> }`
- `AcpOpenFailed { id: String, reason: String }`
- `AcpRecv { id: String, line: String }`
- `AcpClosed { id: String, #[serde(default, skip_serializing_if = "Option::is_none")] reason: Option<String>, #[serde(default, skip_serializing_if = "Option::is_none")] stderr_tail: Option<String> }`
- `FabricRequest { session_id: String, req_id: String, method: String, params: Value }`

Update `FromNode::id(&self)` and `FromNode::ends_call(&self)`:
- Keep `id()` and `ends_call()` scoped strictly to atomic `Call` events (`Started`, `Output`, `Finished`, `Refused`) so
  `Nodes::deliver` never mistakenly sends `ToNode::Ack` for ACP or Fabric frames. Add a helper
  `FromNode::acp_id(&self) -> Option<&str>` for clean demultiplexing.

Add round-trip serde unit tests in `nypi-node-proto` covering all new variants and backward compatibility when
`harnesses` is omitted.

---

## 3. Node Hosting & Loopback Fabric MCP Forwarder (`crates/nypi-node`)

Keep `crates/nypi-node/Cargo.toml` free of any new crates (no `hyper`, no `axum`, no model/session crates).

### 3.1 `HarnessHost` Trait and `NodeAcpSession` (`crates/nypi-node/src/harness.rs`)

Define:
- `AcpOpenRequest { session_id: String, agent: String, cwd: String, task: Option<String>, fabric_server_name: Option<String>, fabric_transport: FabricTransport }`
- `HarnessProcess { reader: Box<dyn AsyncRead + Send + Unpin>, writer: Box<dyn AsyncWrite + Send + Unpin>, stderr: Option<Box<dyn AsyncRead + Send + Unpin>>, killer: Box<dyn FnOnce() + Send> }` (or an owned guard struct whose `Drop` kills the spawned process group `kill(-pid, SIGKILL)`).
- `#[async_trait] pub trait HarnessHost: Send + Sync`:
  - `fn declarations(&self) -> Vec<HarnessDeclaration>;`
  - `async fn spawn(&self, agent: &str, cwd: &str, task: Option<&str>) -> Result<HarnessProcess, String>;`
  - `fn stdio_bridge_command(&self) -> Option<PathBuf>` (returns `std::env::current_exe().ok()` by default so `FabricTransport::Stdio` can point to `nypi mcp-bridge`).

Define the Hub-side handle returned by `NodeLink::open_acp`:
- `pub struct NodeAcpSession`:
  - `pub mcp_server: Option<Value>` — ready-to-inject ACP `McpServer` object for `session/new`
  - `pub rx_lines: mpsc::UnboundedReceiver<AcpIncoming>` where `enum AcpIncoming { Line(String), Closed { reason: Option<String>, stderr_tail: Option<String> } }`
  - `pub tx_lines: mpsc::UnboundedSender<String>`
  - `pub rx_fabric: mpsc::UnboundedReceiver<FabricIncoming>` where `struct FabricIncoming { pub req_id: String, pub method: String, pub params: Value }`
  - `pub tx_fabric: mpsc::UnboundedSender<(String, Option<Value>, Option<FabricError>)>`
  - `close: Option<Box<dyn FnOnce() + Send>>` invoked on `Drop` (sends `ToNode::AcpClose` / tears down local session).

Extend `NodeLink` with a default-implemented method:
```rust
async fn open_acp(&self, _req: AcpOpenRequest) -> Result<NodeAcpSession, String> {
    Err("this device does not host coding harnesses".into())
}
```
This keeps phone nodes and test mocks compiling with zero boilerplate.

### 3.2 Loopback HTTP/1.1 MCP Forwarder (`crates/nypi-node/src/fabric_mcp.rs`)

When `AcpOpenRequest.fabric_server_name` is `Some(server_name)`:
1. Generate a 32-byte cryptographically random hex token via `ring::rand::SystemRandom`.
2. Bind `tokio::net::TcpListener::bind("127.0.0.1:0")` — loopback only, ephemeral port, owned by the ACP session and
   aborted/dropped immediately when the ACP session closes.
3. Serve minimal HTTP/1.1 per connection (supporting `Content-Length` up to `MAX_FABRIC_BODY = 2 MiB`, `Connection: close`
   or keep-alive loop, header names case-insensitive):
   - `GET /.well-known/oauth-protected-resource*` → `404 Not Found` (unauthenticated, per empirical quirk #3).
   - `GET /mcp` → `405 Method Not Allowed`.
   - `POST /mcp`:
     - Verify `Authorization: Bearer <token>` using `ring::constant_time::verify_slices_are_equal`; reject mismatches
       with `401 Unauthorized`.
     - Parse JSON body; if missing/null `id` (notification), return `202 Accepted` with empty body.
     - Dispatch `method`:
       - `"initialize"` → return `200 OK` JSON-RPC result with `protocolVersion` echoed (fallback `"2025-11-25"`),
         `capabilities: { "tools": {} }`, `serverInfo: { "name": "nypi-fabric", "version": env!("CARGO_PKG_VERSION") }`,
         plus header `Mcp-Session-Id: <session_id>`.
       - `"ping"` → return `{}`.
       - `"tools/list"` or `"tools/call"` → allocate unique `req_id`, send `FabricRequest` to Hub (or in-process channel
         locally), await `FabricResponse` bounded by `FABRIC_CALL_TIMEOUT` (e.g. `approval.timeoutSeconds + 60s` or
         cancellable on session drop), return JSON-RPC `result` or `error`.
       - Any other method (including `"server/discover"`, per empirical quirk #2) → return JSON-RPC error
         `-32601 Method not found`.
4. Build `mcp_server: Value`:
   - `FabricTransport::Http`:
     ```json
     {
       "type": "http",
       "name": "<server_name>",
       "url": "http://127.0.0.1:<port>/mcp",
       "headers": [{ "name": "Authorization", "value": "Bearer <token>" }]
     }
     ```
   - `FabricTransport::Stdio`:
     ```json
     {
       "name": "<server_name>",
       "command": "<nypi_exe_path>",
       "args": ["mcp-bridge", "--url", "http://127.0.0.1:<port>/mcp"],
       "env": [{ "name": "NYPI_FABRIC_AUTH", "value": "<token>" }]
     }
     ```
     (Env var name `NYPI_FABRIC_AUTH` deliberately avoids `*_TOKEN` / `*_API_KEY` / `*_SECRET_KEY`.)

### 3.3 `Node` and `link::serve` Integration (`crates/nypi-node/src/lib.rs`, `crates/nypi-node/src/link.rs`)

- Add `harnesses: Option<Arc<dyn HarnessHost>>` and `acp_sessions: Mutex<HashMap<String, ActiveAcp>>` to `Node`, plus
  `Node::with_harnesses(mut self, host: Arc<dyn HarnessHost>) -> Self`.
- Include `harnesses: self.harnesses.as_ref().map(|h| h.declarations()).unwrap_or_default()` in `Node::report()`.
- Implement `NodeLink::open_acp` directly on `Node` (in-process local path: zero wire serialization for ACP lines, same
  `HarnessHost` + `fabric_mcp` loopback endpoint!).
- In `link::serve`:
  - `ToNode::AcpOpen { ... }`: spawn harness + loopback `fabric_mcp` (if requested), send `FromNode::AcpOpened` (or
    `AcpOpenFailed`), forward stdout lines as `FromNode::AcpRecv`, capture stderr tail (last 20 lines), and emit
    `FromNode::AcpClosed` on EOF/exit.
  - `ToNode::AcpSend { id, line }`: write `line + "\n"` to that session's stdin writer.
  - `ToNode::AcpClose { id }`: drop that session (killing its process group and stopping its loopback MCP listener).
  - `ToNode::FabricResponse { session_id, req_id, result, error }`: resolve the waiting oneshot inside `fabric_mcp`.
  - When a link drops and the lease expires (`cancel_all`), also close and kill all active ACP sessions so no orphaned
    `agy` process survives indefinitely on a disconnected VPS.
  - Also wait for active ACP sessions (or stop them cleanly) during `Node::update` (`self.running.is_empty() &&
    self.acp_sessions.is_empty()`).

---

## 4. Hub-Side Node Multiplexing (`crates/nypi-hub/src/nodes.rs`)

1. Forward `known.report.harnesses` into `nypi_core::place::DeviceInfo::harnesses` in `DeviceLookup::devices()`.
2. Add an `acp_sessions: Mutex<HashMap<String, RemoteAcpState>>` map on `RemoteNode` (holding pending open oneshot,
   `tx_lines`, and `tx_fabric` channels).
3. Handle `FromNode::AcpOpened`, `AcpOpenFailed`, `AcpRecv`, `AcpClosed`, and `FabricRequest` inside
   `RemoteNode::deliver`.
4. Implement `NodeLink::open_acp` on `RemoteNode` and `ByName`:
   - Send `ToNode::AcpOpen`, await `AcpOpened` / `AcpOpenFailed` (bounded by startup timeout or `gone.cancelled()`).
   - Spawn forwarding tasks for `tx_lines` → `ToNode::AcpSend` and `tx_fabric` → `ToNode::FabricResponse`.
   - On `self.gone.cancelled()` (link drop mid-task): immediately deliver `AcpIncoming::Closed { reason: Some("<device> disconnected during ACP session"), stderr_tail: None }` and close channels so the task settles cleanly as `Failed` rather than hanging silently (Principle B6). (Buffered reattach across transient reconnects is explicitly deferred to Phase 2.)
   - On `NodeAcpSession::drop`: send `ToNode::AcpClose { id }` and remove from `acp_sessions`.

---

## 5. Core Engine: Symmetric Hosting, Fabric Authority, Guard & Evidence (`crates/nypi-core`)

### 5.1 Settings (`crates/nypi-core/src/config.rs`)

1. Add to `AcpAgentSettings`:
   ```rust
   /// How this agent connects to NyPi's task-scoped Fabric MCP server (`http` or `stdio`).
   #[serde(default)]
   pub mcp_transport: nypi_node::proto::FabricTransport,
   ```
   - `AcpAgentSettings::agy()` sets `mcp_transport: FabricTransport::Http` (empirically verified on `agy 1.5.13`; zero
     extra subprocess).
   - `AcpAgentSettings::default()` sets `mcp_transport: FabricTransport::Stdio` (ACP spec mandatory baseline, safest
     default for arbitrary third-party agents in `tasks.acpAgents`).
2. Add `FabricSettings` under `TaskSettings`:
   ```rust
   #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
   #[serde(rename_all = "camelCase", default)]
   pub struct FabricSettings {
       /// Inject NyPi's task-scoped Fabric MCP server into ACP sessions (decision D110).
       pub enabled: bool,
       /// Expose cross-device tools (`nypi_devices`, `nypi_read`, `nypi_bash`, `nypi_on_device`, ...).
       pub allow_devices: bool,
       /// Expose read-only vault tools (`nypi_vault_search`, `nypi_vault_read`).
       pub allow_vault_read: bool,
       /// Expose brokered `nypi_http_request` (supports `cred://` handles without leaking values).
       pub allow_http_request: bool,
   }
   ```
   Defaults: all `true`.
3. Add `"tasks.fabric"` to `USER_ONLY_SETTINGS` so a project's `.nypi/settings.json` can never widen fabric access.

### 5.2 Symmetric `LocalHarnessHost` (`crates/nypi-core/src/device.rs`)

Implement `LocalHarnessHost` implementing `nypi_node::HarnessHost`:
- Reads **this machine's own** user settings (`Settings::load(&paths, &paths.home)`, never a project folder's settings)
  on `declarations()` and `spawn()` so adding/enabling an ACP agent or installing `agy` is picked up cleanly.
- `declarations()` returns a `HarnessDeclaration` for every entry in `settings.tasks.acp_agent_names()` (`agy` +
  `acpAgents`), with `available = profile.enabled && acp_worker::resolve_binary(&profile.binary).is_some()`.
- `spawn(agent, cwd, task)`:
  - Validates `profile.enabled` and resolves binary.
  - Builds `Protected::new(&paths, &settings.env_files)` and `Sandbox::detect(&settings.sandbox, &protected).in_folder(Path::new(cwd))`.
  - Strips `own_keys` (all provider env vars from `nypi_ai::auth`) and `NEVER_FLAGS` using `acp_worker::launch(...)`.
  - Spawns child via `acp::spawn(launch)` in process group `0` (`kill_on_drop(true)`) and returns `HarnessProcess` with
    process-group SIGKILL killer.
- Register `.with_harnesses(Arc::new(LocalHarnessHost::new(paths.clone())))` inside `device::this_computer(...)`.
- Also register the same `LocalHarnessHost` on Hub's local in-process `Place::local(...)` node so local `Place` and
  `nypi node` are 100% symmetric!

### 5.3 `Place` Extensions (`crates/nypi-core/src/place.rs`)

1. Add `pub harnesses: Vec<HarnessDeclaration>` to `DeviceInfo`.
2. Update `devices_section(this_computer, devices)` to list each device's available harnesses (e.g.
   `harnesses: agy, codex`) so Principal and workers see which devices can run which coding agents.
3. Add `Place::node_for(&self, device: Option<&str>) -> Result<(Arc<dyn NodeLink>, Option<CallTarget>), String>`:
   - Resolves `None` or `here_name` → local in-process Node (`self.here` or `self.node`) and `target = None`.
   - Resolves remote `Some(name)` → `self.devices.node(name)` and `target = Some(CallTarget { device: Some(name), home: report.identity.home, folder })`.
4. Add `Place::current_device_name(&self) -> String` (returns the device name of the current focus, or `here_name`).

### 5.4 Task-Scoped Fabric MCP Authority (`crates/nypi-core/src/fabric.rs` — NEW)

Create `crates/nypi-core/src/fabric.rs` implementing `FabricSession` and `FabricCallLog`:

1. **Tool surface (`tools/list`)**:
   - Always prefixed `nypi_*` so they never collide with a harness's built-in tool names, and every cross-device tool
     **requires** an explicit `device` parameter (preventing agents from routing local file reads through MCP when their
     own native tools are faster, while still allowing `device == current_device` if explicitly passed):
     - If `allow_devices`:
       - `nypi_devices`: lists all devices in the fabric (including this computer + all paired devices, OS, home folder,
         online state, available harnesses, and device-specific tools).
       - `nypi_read`, `nypi_write`, `nypi_edit`, `nypi_grep`, `nypi_find`, `nypi_ls`, `nypi_bash`: cross-device atomic
         tools (`device` required, optional `folder` defaulting to that device's home, plus the tool's standard schema
         parameters).
       - `nypi_on_device`: call a device-exclusive tool (`device`, `tool`, `arguments`, optional `folder`).
     - If `allow_vault_read` and vault exists:
       - `nypi_vault_search`, `nypi_vault_read` (reusing the read-only wrappers from `introspect.rs`; **never** write!).
     - If `allow_http_request`:
       - `nypi_http_request` (reusing `tools::http_request` with `cred://` brokered auth & per-host trust).
2. **Authoritative Single-Gate Execution (`tools/call`)**:
   - Strip optional extra fields if needed (none interfere with `Place` / tool schemas).
   - For device tools (`nypi_read`..`nypi_bash`, `nypi_on_device`):
     - Map `nypi_<tool>` → underlying NyPi tool name (`read`..`bash`, `on_device`).
     - Build `CallTarget` via `place.judged(tool_name, &arguments)` and run `inspector.before_tool_call(...)` (which
       runs target-seated `Guard` → `Guardian` → User Approval, tagged `[<agent>@<host_device> -> <target_device>]`!).
     - If blocked or denied, return MCP tool result `{ "content": [{ "type": "text", "text": reason }], "isError": true }`.
     - Otherwise execute through `Place` → target `Node` (which enforces target device's local `Guard` & OS sandbox).
   - For `nypi_vault_search` / `nypi_vault_read`: execute read-only `VaultStore` lookup, record audit event.
   - For `nypi_http_request`: run through `inspector.before_tool_call` (enforcing `approval.trustedCredentials` and
     `Guard`), execute brokered HTTP tool.
   - **Scrub every result** with `LiveScrubber` before returning over the tunnel.
   - **Record every completed call** in `Arc<Mutex<VecDeque<FabricCallRecord>>>`:
     ```rust
     pub struct FabricCallRecord {
         pub tool: String,             // e.g. "nypi_read", "nypi_bash"
         pub device: Option<String>,   // target device name
         pub arguments: Value,
         pub output: String,           // already scrubbed
         pub is_error: bool,
         pub duration_ms: u64,
     }
     ```
3. **Concurrency & Cancellation**:
   - Run a background pump task reading `rx_fabric` from `NodeAcpSession`, spawning each `tools/call` concurrently (bounded
     by the session's `CancellationToken` so aborting/cancelling the ACP task cancels in-flight cross-device calls on
     target nodes too!).

### 5.5 `AcpWorker`, `Inspector`, `Guardian`, and `Evidence` Updates

1. **`crates/nypi-core/src/acp_worker.rs`**:
   - Add to `AcpWorkerSetup`:
     - `pub target: Option<CallTarget>` — the device/home/cwd where the ACP agent itself runs (`None` for local Hub).
     - `pub mcp_servers: Vec<Value>` — passed to `session/new` as `"mcpServers": self.setup.mcp_servers`.
     - `pub fabric_server_name: Option<String>` — per-session unforgeable nonce server name (e.g. `nypi_a1b2c3d4`).
     - `pub fabric_log: Option<Arc<Mutex<VecDeque<FabricCallRecord>>>>`.
   - In `AcpWorker::ask`:
     - **Single-gate anti-double-approval**: check `is_fabric_tool(&tool, self.setup.fabric_server_name.as_deref())`,
       matching both `mcp_<server>_<tool>` (`agy` convention) and `mcp__<server>__<tool>` (Claude/standard MCP
       convention). If matched and `allow_once` option exists, respond `allow_once` immediately (no duplicate prompt;
       `FabricSession` enforces the authoritative `Inspector` + `Guardian` + User gate).
     - Pass `target: self.setup.target.clone()` in `ExternalApprovalRequest` so remote agents' own local tool calls are
       judged against the remote device's `CallTarget`.
   - In `AcpWorker::update`:
     - For Fabric MCP calls, skip `refused_unasked` (they are already enforced by `FabricSession`).
     - In `Translate::end_tool`: if `output_text(update)` is `None` and the call matches `fabric_server_name`, pop the
       matching `FabricCallRecord` from `fabric_log` (comparing stripped tool name and subset-matching arguments so
       agent-added keys like `toolSummary` do not break matching), use its real scrubbed `output` and `is_error`, and
       set `details` to `{ "acpKind": run.kind, "acpTitle": run.title, "agent": self.agent, "fabricTool": rec.tool, "fabricDevice": rec.device }`.
   - Keep `AcpWorker::check` (for `nypi acp check`) able to optionally verify Fabric MCP injection as well (a lightweight
     echo/list check when `--fabric` or `--full` is passed).

2. **`crates/nypi-core/src/guardian.rs` & `crates/nypi-core/src/inspector.rs`**:
   - Add `pub device: Option<String>` to `ApprovalOrigin::Acp { agent, task_id, device }` so tags display `[agy]` locally
     and `[agy@vps]` remotely.
   - Add `pub target: Option<CallTarget>` to `ExternalApprovalRequest`.
   - In `Inspector::approve_external`: when `request.target` is `Some(target)`, check `self.guard_for(target).check_external(...)` instead of the Hub-local `self.guard`!
   - Also pass the target device in `Inspector::refused_unasked_at(target, kind, arguments, locations)` for remote ACP
     unasked-call checks.
   - Add `mcp-bridge` to the `Guard` `nypi` subcommand deny regex in `crates/nypi-core/src/inspector.rs` (line 892) so
     no agent can invoke `nypi mcp-bridge` directly from a shell command.

3. **`crates/nypi-core/src/evidence.rs`**:
   - Inspect `details["fabricTool"]` (or stripped `nypi_*` suffix) in `changes_files`, `runs_commands`, and `checks`:
     - Changes: `nypi_write`, `nypi_edit`
     - Commands (change + check): `nypi_bash`, `nypi_on_device`
     - Checks: `nypi_read`, `nypi_grep`, `nypi_find`, `nypi_ls`, `nypi_devices`, `nypi_vault_search`, `nypi_vault_read`,
       `nypi_http_request`
   - Ensure `Step::call()` displays target device cleanly (e.g. `nypi_bash [vps] cargo test`) so the Principal's dossier
     clearly distinguishes local and cross-device steps.

### 5.6 Unified Task Pool & Runtime Routing (`crates/nypi-core/src/runtime/tasks.rs`, `crates/nypi-core/src/task_pool.rs`)

1. **`TaskPool::route()` (`crates/nypi-core/src/task_pool.rs`)**:
   - **Delete** the hard local-only check `if brief.place.as_ref().is_some_and(|place| place.device.is_some()) { return Ok(WorkerRunner::Native); }`.
   - Resolve target device:
     - Local (`place.device` is `None` or equals `this_computer`): check local settings + binary (or test `RuntimeOptions::acp` override), same as before.
     - Remote (`place.device == Some(dev)`): look up `dev` in `DeviceLookup::devices()`.
       - If connected AND `dev.harnesses` contains `name == agent && available == true`: route to `WorkerRunner::Acp(agent)` (on `dev`)!
       - If offline or harness missing/unavailable: return `Err(...)` if `explicit && !fallback_to_native`, else `warn_once` and fall back to `WorkerRunner::Native`.
2. **`Runtime::use_acp_agent(...)` (`crates/nypi-core/src/runtime/tasks.rs`)**:
   - Unify local and remote setup through `self.place.node_for(target_device)`!
   - When `self.made_from.acp` is `Some(test_connector)` (scripted unit tests), preserve direct injection for offline
     deterministic tests (optionally allowing tests to also supply a mock `NodeLink` to test the full Node+Fabric path).
   - Otherwise, create a `NodeAcpConnector` closure that calls `node_link.open_acp(AcpOpenRequest { ... })`, spawns the
     `FabricSession` pump over `rx_fabric` / `tx_fabric`, bridges `rx_lines` / `tx_lines` onto a `tokio::io::duplex`
     pair returned as `AcpConnection`, and passes `mcp_server` + `fabric_server_name` + `fabric_log` + `target` to
     `AcpWorker`!
   - For remote sessions, `cwd` passed to `AcpOpen` and `session/new` is the **remote folder** from `brief.place` (or
     that device's reported `home`, fallback `"/"`), NEVER the Hub's local working directory!

### 5.7 Prompts & Principal Tool Description (`crates/nypi-core/prompts/`, `prompt_book.rs`, `principal/tools.rs`)

1. **`crates/nypi-core/prompts/worker-agy-envelope.md`** & **`crates/nypi-core/src/prompt_book.rs`**:
   - Add `{{fabric_note}}` placeholder to `worker-agy-envelope.md` and register `"fabric_note"` in `PROMPTS` required
     placeholders in `prompt_book.rs` (remember D108 strict 1:1 placeholder validation!).
   - When Fabric MCP is active, render `fabric_note` explaining concisely:
     - Which device this agent is running on (`this computer (<name>)` or `device <name>`).
     - Use your own native file/shell tools for work on this device.
     - Use the injected `nypi_*` MCP tools (`nypi_devices`, `nypi_read`, `nypi_edit`, `nypi_bash`, `nypi_on_device`, and
       when enabled `nypi_vault_search`/`nypi_vault_read`/`nypi_http_request`) whenever the task touches another device
       or needs NyPi's vault / `cred://` credentials — and include the `<devices>` summary so the agent immediately knows
       every device in the fabric!
2. **`crates/nypi-core/src/principal/tools.rs`**:
   - Update `start_task`'s `runner` parameter description: explain that `auto` routes to the user's configured coding
     agent on **whichever online device** hosts that harness (falling back to `native` if the target device does not
     host it), and that ACP agents can reach other devices, read the Vault, and use `cred://` HTTP via the fabric
     bridge, while `native` remains needed for writing directly to goals/schedules/assets/vault or for devices without
     coding harnesses.

---

## 6. CLI & Observability (`crates/nypi-cli`)

1. **`nypi mcp-bridge --url <URL>`** (`crates/nypi-cli/src/mcp_bridge.rs` — NEW, hidden subcommand in `main.rs`):
   - Minimal stateless stdio-to-HTTP JSON-RPC relay for ACP agents configured with `mcpTransport: "stdio"`.
   - Validates `--url` is strictly `http://127.0.0.1:<port>/mcp` (refuses any non-loopback host!).
   - Reads Bearer token from `NYPI_FABRIC_AUTH` env var, forwards each stdin JSON line as an HTTP POST to `--url` with
     `Authorization: Bearer <token>`, and writes JSON responses (skipping `202 Accepted` empty bodies) to stdout.
2. **`nypi acp list` & `nypi acp check [--on <device>] [agent] [--full]`** (`crates/nypi-cli/src/acp.rs`, `main.rs`):
   - `nypi acp list` shows local configured ACP agents AND (when hub is reachable or devices register exists) remote
     devices' declared harnesses from `read_register(&paths)`.
   - `nypi acp check` adds a verification check line confirming Fabric MCP injection (`initialize` + `tools/list` on the
     loopback Fabric MCP endpoint). (Optional `--on <device>` checks a remote node's harness via hub or reports status.)
3. **`nypi devices`** (`crates/nypi-cli/src/machine.rs` / `main.rs`):
   - Display each device's declared `harnesses` (e.g., `harnesses: agy, codex`) alongside system, version, and tools.
4. **Board (optional lightweight polish)**:
   - Surface `harnesses: Vec<String>` on device summaries in `nypi-board-proto` + `crates/nypi-board-ui/src/api/types.ts`
     (keep Rust proto and TypeScript mirror strictly in lockstep; rebuild board with `./scripts/build-board.sh` if
     touched).

---

## 7. Test Plan (All Offline, Zero External Network Calls)

Add comprehensive automated tests across the workspace:

1. **`nypi-node-proto`**:
   - Serde round-trip for `HarnessDeclaration`, `FabricTransport`, `ToNode::Acp*` / `FabricResponse`,
     `FromNode::Acp*` / `FabricRequest`.
   - Backward compatibility: deserializing an older `Report` JSON without `harnesses` succeeds with `harnesses: []`.
2. **`nypi-node`**:
   - `fabric_mcp` unit tests against loopback `127.0.0.1:0`:
     - Wrong/missing Bearer token returns `401`.
     - `GET /.well-known/oauth-protected-resource/mcp` returns `404`.
     - `POST /mcp` with `"server/discover"` returns JSON-RPC `-32601`.
     - `POST /mcp` with `"initialize"` returns `200` + `Mcp-Session-Id`; notification returns `202`.
     - `POST /mcp` with `"tools/list"` and `"tools/call"` round-trips through `FabricRequest` / `FabricResponse`.
   - `link::serve` integration test over `tokio::io::duplex`: `AcpOpen` → `AcpOpened` (with `mcp_server`) → `AcpSend` /
     `AcpRecv` → `FabricRequest` / `FabricResponse` → `AcpClose` kills mock harness process cleanly; link drop past
     lease cleans up open ACP sessions.
3. **`nypi-core`**:
   - **Unified local + remote routing (`task_pool.rs`)**:
     - Remote device declaring `agy (available: true)` routes `brief.place = Focus { device: Some("vps"), folder: "/srv/app" }` to `WorkerRunner::Acp("agy")` with remote `cwd = "/srv/app"`, NOT Hub's local cwd.
     - Remote device without `agy` (or offline) falls back to `WorkerRunner::Native` with `warn_once`; explicit `runner: "agy"` with `fallbackToNative: false` returns a clear error.
   - **Fabric MCP end-to-end (`tests/fabric_acp.rs` — NEW)**:
     - Mock ACP agent on remote `Node` (`vps`) invokes injected `nypi_read` targeting `laptop` and `nypi_bash` targeting
       `laptop`:
       - Verify **single approval** (mock ACP agent sends `session/request_permission` for `mcp_<nonce>_nypi_bash`;
         `AcpWorker::ask` auto-responds `allow_once`; `FabricSession` triggers `Inspector` approval **exactly once**!).
       - Verify **anti-spoofing**: a `session/request_permission` for `mcp_other_server_nypi_bash` (wrong nonce) is NOT
         auto-allowed and goes through `Inspector::approve_external`.
       - Verify **no bypass**: mock ACP agent skips `session/request_permission` and calls `nypi_bash` directly over
         MCP; `FabricSession` still enforces `Guard` + `Inspector` approval!
       - Verify **secret scrubbing**: tool output containing a secret from `SecretStore` is scrubbed before reaching the
         ACP agent.
       - Verify **evidence backfill**: mock ACP agent emits `tool_call_update { status: "completed" }` with NO
         `content`/`rawOutput` and extra `"toolSummary"` in `rawInput`; verify session transcript and
         `evidence::build_manifest` contain the real scrubbed output, `[tN]` reference, target device, and unverified
         edit detection (`nypi_edit` without subsequent check triggers warning!).
       - Verify **remote `CallTarget` judging**: mock ACP agent on `vps` (`home = "/home/ubuntu"`) asks permission to
         edit `/home/ubuntu/.ssh/authorized_keys` — `Inspector::approve_external` blocks/judges it against `vps`'s home,
         even when Hub runs on `/Users/test`.
   - **PromptBook parity test**: existing placeholder tests pass with `{{fabric_note}}` in `worker-agy-envelope.md`.
   - **Guard test**: `nypi mcp-bridge --url ...` via `bash` is refused by `Guard`.
4. **`nypi-hub`**:
   - Loopback TLS integration test (`nodes.rs`): real `RemoteNode` over TLS carrying `AcpOpen` + `AcpSend`/`AcpRecv` +
     `FabricRequest`/`FabricResponse` + clean failure when link drops mid-turn.
5. **Manual live smoke test (post-build, outside `cargo test`)**:
   - Run `nypi acp check agy --full` locally to confirm `agy 1.5.13` passes initialize, Fabric MCP injection, prompt, and
     refused-write check inside Seatbelt.

---

## 8. Documentation & Archive Checklist (Same Commit)

1. **`docs/architecture.md`**:
   - Update §3.7 (`Place`), §3.5 (`Inspector` remote `CallTarget` + `mcp-bridge` guard), §4.2 (ACP workers via Nodes +
     Fabric MCP), and append **D110** to §5 Decision Log.
2. **`docs/devices.md`**:
   - Update §3 ("What lives where": Nodes also host locally configured coding harnesses in their own sandbox), §7
     ("Calls on a node": add ACP tunnel + Fabric MCP frames), §8 (`Report.harnesses` in the node register).
3. **`docs/roadmap.md`**:
   - Update M6 Step 6 ("specialists/harnesses on a node") and add D110 entry under V5/V6.
4. **`docs/overview.md`**:
   - Update Chinese summary to reflect symmetric Node-hosted ACP harnesses and the unified device fabric via Task-Scoped
     Fabric MCP.
5. **`docs/usage.md`**:
   - Document `tasks.fabric`, `mcpTransport`, configuring ACP harnesses on remote nodes, and `nypi acp list/check`.
6. **`AGENTS.md`**:
   - Update the ACP paragraph (D109 → D109/D110) noting symmetric Node hosting, `tasks.fabric` in `USER_ONLY_SETTINGS`,
     single-gate Fabric MCP authority, and `nypi-node` remaining free of model/session/provider code.
7. **Archive plan**: `git mv docs/d110-unified-fabric-acp-plan.md docs/plans/d110-unified-fabric-acp-plan.md` in the D110
   commit.
