# NyPi Plan: Unified Fabric Hardening, Seamless Link Switching, and Board Observability (D111)

This plan builds on `main` (`c4b0b7cd`, post-`D110`). A full code review of `D110` and the surrounding multi-device and
board paths uncovered four concrete reliability/concurrency bugs, three high-leverage performance and ergonomics gaps,
and an observability blindspot in the Mission Control board:

1. **Permanent `FabricSession` death on reconnect & uncancelled in-flight Fabric calls**: `FabricSession` shares one
   permanent `CancellationToken` across reconnects (`runtime/tasks.rs:47–61`, `444–446`), and cancelling or interrupting
   an ACP turn does not cancel in-flight cross-device Fabric calls or pending Fabric approvals. In addition,
   `FabricSession` snapshots `origin.task_id` by value instead of reading the shared `Arc<Mutex<Option<TaskId>>>`, so
   `continue_task` logs and approvals carry the previous round's task ID.
2. **Remote Node ACP process leaks & Relay→Direct link-switch disruption**:
   - `carry_acp` (`nypi-node/src/link.rs:176–195`) awaits `host_session` before inserting into `node.acp_sessions`, so
     an early `ToNode::AcpClose` during startup is dropped and leaks the spawned harness process.
   - When a paired node switches links (e.g. `D94`'s 1-minute Relay → Direct upgrade, `nypi-hub/src/nodes.rs:587–590`),
     the Hub cancels `earlier.gone`, which immediately kills the running remote ACP task and sends `ToNode::AcpClose`
     onto the dead old channel; meanwhile on the Node (`link.rs:159–162`), the new link bumps `generation`, so
     `cancel_all()` never runs and the old remote harness process + loopback MCP endpoint leak indefinitely.
3. **HTTP/1.1 `Transfer-Encoding: chunked` gap & `mcp-bridge` head-of-line blocking**: `fabric_mcp.rs` only parses
   `Content-Length` (and does not bound `read_head`'s first line before allocating), while `nypi mcp-bridge` awaits
   each stdin JSON-RPC line sequentially, blocking parallel tool calls and heartbeats behind approval waits.
4. **Wasted ACP worker startup & per-turn overhead**: `beside_acp` calls `spawn_beside`, which connects all of the
   user's configured Hub MCP servers (`runtime.connect_mcp().await`) before dequeuing `Command::Run` even though an ACP
   worker never uses `runtime.mcp`. Similarly, `Runtime::run_prompt` / `prompt_caused` still run `open_valve`,
   `remote_context`, and `refresh_system_prompt` for external ACP loops, and `LocalHarnessHost::spawn` reparses the
   1360-model catalog from disk on every launch just to gather provider env var names.
5. **Remote-owned `mcpTransport` & optional cross-device `folder`**: the Hub currently guesses a remote node's
   `mcpTransport` from Hub's own settings rather than the target device's profile, and cross-device `nypi_*` tools
   cannot specify a working `folder` (always starting at the remote home).
6. **Board visibility for D109 / D110**: `DeviceCard` omits declared coding harnesses, and `/api/telemetry` does not
   surface Guardian auto-approval/escalation or cross-device Fabric call counts even though `audit/*.jsonl` already
   records them.

Execute all sections below as one clean, well-tested commit (`D111`), updating `docs/architecture.md` (body where
behavior changed and decision `D111` in §5), `docs/devices.md`, `docs/roadmap.md`, `docs/overview.md`, and `AGENTS.md`,
and archiving `docs/d111-fabric-hardening-plan.md` into `docs/plans/d111-fabric-hardening-plan.md` in the same commit.

Strict hygiene rule (Decision D97): never include any personal domain, IP address, gateway name, username, or local home
path in code, tests, comments, or docs; use RFC 2606 names (`nypi.example.com`, `api.example.com`) and neutral
placeholders (`vps`, `laptop`, `/home/user`, `127.0.0.1`) only.

Every check must pass before committing:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (zero external network calls; faux providers, duplex streams, and loopback only)
- `(cd crates/nypi-board-ui && npm run typecheck && npm test)`
- `./scripts/build-board.sh && cargo build`

---

## 1. Fix `FabricSession` Reconnect Reuse, Per-Turn Cancellation, and Dynamic Task Origin

Traces to Principles A1, A4, A5, and B6.

### 1.1 Per-connection & per-turn cancellation (`crates/nypi-core/src/fabric.rs`, `crates/nypi-core/src/runtime/tasks.rs`, `crates/nypi-core/src/acp_worker.rs`)

1. Replace the single permanent `cancel: CancellationToken` on `FabricSession` with:
   - A per-connection `conn_cancel: CancellationToken` passed into
     `FabricSession::serve(self: Arc<Self>, requests, replies, conn_cancel: CancellationToken)`. When `bridge()` in
     `runtime/tasks.rs` exits, it cancels only that connection's `conn_cancel` (never poisoning `FabricSession` for a
     later `AcpWorker::connect()` reconnect!).
   - A replaceable per-turn `turn_cancel: Mutex<CancellationToken>` on `FabricSession` with two methods:
     - `pub fn begin_turn(&self)` — replaces `turn_cancel` with a fresh `CancellationToken::new()`.
     - `pub fn cancel_turn(&self)` — cancels the current `turn_cancel`, immediately aborting any in-flight cross-device
       `tools/call` or pending approval for that turn.
   - Inside `FabricSession::call`: derive a call-scoped child token cancelled whenever **either** `conn_cancel` OR the
     current `turn_cancel` fires (e.g. a small helper or `tokio::select!` on both tokens).
   - Select on that cancellation token around **both** `self.inspector.before_tool_call_as(...)` AND `tool.execute(...)`:
     if cancelled while waiting for a Guardian/user approval, dropping `before_tool_call_as` immediately closes the
     pending approval everywhere (TUI, Telegram, Board) via `Closing::drop` and returns MCP error `"Operation aborted"`.
2. In `AcpWorkerSetup` (`crates/nypi-core/src/acp_worker.rs`), pass `pub fabric_session: Option<Arc<FabricSession>>` (or
   callbacks) so `AcpWorker::prompt`:
   - Calls `fabric_session.begin_turn()` at the start of each `prompt(...)`;
   - Calls `fabric_session.cancel_turn()` in both the `turn.cancel.cancelled()` and `interrupt_tool` (`tool.cancelled()`)
     branches right alongside `client.notify("session/cancel", ...)`, and in cleanup after the turn loop exits.

### 1.2 Dynamic `ApprovalOrigin` across `continue_task` (`crates/nypi-core/src/fabric.rs`, `crates/nypi-core/src/runtime/tasks.rs`)

1. Change `FabricSetup` / `FabricSession` to hold:
   - `agent: String`
   - `device: Option<String>`
   - `task: Arc<Mutex<Option<TaskId>>>` (the same shared handle `Runtime` and `AcpWorker` already hold)
   and compute `fn origin(&self) -> ApprovalOrigin` dynamically per call (matching `AcpWorker::origin()`).
2. On `continue_task` (which starts a new ledger task ID in the same ACP session), every Fabric approval and audit record
   now reports the active round's `task_id` rather than round 0's.

---

## 2. Eliminate Remote Node ACP Leaks & Survive Link Switches Seamlessly

Traces to Principles A6, B6, and Decisions D74, D94, D110.

### 2.1 Close the `AcpOpen` / `AcpClose` startup race (`crates/nypi-node/src/lib.rs`, `crates/nypi-node/src/link.rs`)

1. Change `Node.acp_sessions: Mutex<HashMap<String, ActiveAcp>>` so `ActiveAcp` tracks two states:
   ```rust
   pub(crate) enum ActiveAcp {
       Opening {
           stop: CancellationToken,
       },
       Running {
           tx_lines: mpsc::UnboundedSender<String>,
           tx_fabric: mpsc::UnboundedSender<FabricReply>,
           stop: CancellationToken,
       },
   }
   ```
   with helper `fn stop(&self) -> &CancellationToken`.
2. In `carry_acp` (`crates/nypi-node/src/link.rs`):
   - Insert `ActiveAcp::Opening { stop: stop.clone() }` into `node.acp_sessions` **before** awaiting `host_session(...)`.
   - Race `host_session(&host, request)` against `stop.cancelled()` via `tokio::select! { biased; ... }`:
     - If `stop` fires before `host_session` finishes, remove `id`, emit `FromNode::AcpClosed`, and return (if
       `host_session` resolves concurrently, drop the returned `NodeAcpSession` immediately to kill its process group
       and loopback endpoint).
   - Once `host_session` succeeds, re-check `stop.is_cancelled()` under the lock; if still active, upgrade the entry to
     `ActiveAcp::Running { ... }` and send `FromNode::AcpOpened`; otherwise drop the session, remove `id`, and emit
     `FromNode::AcpClosed`.
3. Update `Node::cancel_all()` to cancel `stop` on every `ActiveAcp` (both `Opening` and `Running`).

### 2.2 Cross-link ACP table on `Nodes` + Relay→Direct continuity + Orphan reaping (`crates/nypi-hub/src/nodes.rs`)

1. Promote the ACP session map from per-link `RemoteNode` up to `Nodes`:
   - `Nodes` holds `acp: Arc<Mutex<HashMap<String, RemoteAcp>>>` (just like `waiting: Calls`!).
   - `RemoteAcp` stores `device: String`, `opened`, `lines`, and `fabric` channels.
2. In `Nodes::open_acp_on(device, request)` (called by `RemoteNode::open_acp` / `ByName::open_acp`):
   - Outgoing `ToNode::AcpSend` and `ToNode::FabricResponse` look up `nodes.get(&device)` on each message (using the
     **latest active link** for that device rather than a stale per-link channel!). If the device is briefly mid-switch
     (`get` is `None`), wait briefly for reconnection (polling or a `tokio::sync::Notify` triggered when `Nodes::link_until`
     inserts a new link for `device`) up to `ACP_RECONNECT_GRACE` (`Duration::from_secs(15).min(self.lease)`).
   - Link-loss watching: instead of killing the ACP session the instant an old link's `gone` cancels (which happens
     every minute on D94 Relay → Direct upgrades!), wait on a link-change watcher:
     - If a replacement link for `device` is already registered (Relay → Direct upgrade!) or reconnects within
       `ACP_RECONNECT_GRACE`, the ACP session **keeps running seamlessly** (since `nypi-node`'s `tell()` already sends
       frames on `node.current`!).
     - Only if `device` stays disconnected past `ACP_RECONNECT_GRACE` (or the hub is stopping / device is unpaired via
       `stop`), remove `id` from `nodes.acp` and deliver `AcpIncoming::Closed { reason: Some("<device> disconnected during the ACP session"), stderr_tail: None }`.
   - On `NodeAcpSession::drop`: remove `id` from `nodes.acp` and send `ToNode::AcpClose { id }` over `nodes.get(&device)`
     (the current live link, if any).
3. **Self-healing orphan reaper** in `Nodes::deliver_acp`:
   - Whenever `FromNode::AcpOpened { id, .. }`, `FromNode::AcpRecv { id, .. }`, or
     `FromNode::FabricRequest { session_id: id, .. }` arrives for an `id` that is **not** in `self.acp`, immediately
     send `ToNode::AcpClose { id }` back on the active link!
   - Guarantee: even if a device dropped past `ACP_RECONNECT_GRACE`, the Hub already failed the task, and the device
     reconnected 30 seconds later (before the node's 120s lease expired), the very next frame from the orphaned harness
     causes the Hub to reap it immediately instead of leaking it on the remote machine.

---

## 3. Harden `fabric_mcp.rs` HTTP Parsing & Make `nypi mcp-bridge` Concurrent

Traces to Principles A6 and A7.

### 3.1 Bounded header lines + `Transfer-Encoding: chunked` (`crates/nypi-node/src/fabric_mcp.rs`)

1. In `read_head`, bound every line read with `reader.take((MAX_HEAD - size) as u64 + 1)` (like `link::read_line`),
   returning `InvalidData` if the request line or total headers exceed `MAX_HEAD` before allocating unbounded memory.
2. In `serve_connection`:
   - Check whether `header(&headers, "transfer-encoding")` contains `"chunked"` (case-insensitive).
   - If chunked, decode RFC 9112 chunked body: read hex chunk-size line (stripping optional `;ext`), enforce cumulative
     decoded size `<= MAX_FABRIC_BODY` (return `413 Payload Too Large` and close on overflow; `400 Bad Request` and close
     on malformed framing), read exact chunk bytes + trailing `\r\n`, stop on `0` chunk and drain trailer lines up to the
     terminating empty line.
   - Otherwise read `Content-Length` bytes as before (still checking `length > MAX_FABRIC_BODY`).
3. Keep `nypi-node/Cargo.toml` completely free of new dependencies.

### 3.2 Concurrent stdio relay (`crates/nypi-cli/src/mcp_bridge.rs`)

1. Replace the sequential `while let Some(line) = lines.next_line().await? { post(...).await; }` loop with concurrent
   dispatch:
   - Spawn a dedicated writer task owning `tokio::io::stdout()` receiving lines from an `mpsc::UnboundedSender<String>`,
     guaranteeing non-interleaved NDJSON output.
   - For each non-empty stdin line, `tokio::spawn` the HTTP `post(&address, &token, &line)` task (tracking active tasks
     with a `JoinSet` or `Arc` counter) and forward each response / JSON-RPC error to the writer channel.
   - When stdin reaches EOF, wait briefly / join remaining in-flight tasks, drop the writer sender, and await the writer
     task so all pending answers flush cleanly before exit.
   - Result: parallel cross-device `tools/call` requests and `ping` / notifications over `stdio` MCP no longer block
     behind an approval wait.

---

## 4. Remove Wasted Startup & Per-Turn Work on ACP Workers

Traces to Principles A5 and B1/D105 (low latency, zero unnecessary ceremony).

1. **Skip Hub MCP connection on ACP runtimes** (`crates/nypi-core/src/task_pool.rs`):
   - Split `spawn_beside(&self, runtime: Runtime, task: &TaskId, connect_mcp: bool) -> WorkerHandle`.
   - `beside()` passes `connect_mcp = true` (native workers still connect configured MCP servers in the background).
   - `beside_acp()` passes `connect_mcp = false` (uses `crate::worker::spawn(runtime)` directly instead of
     `spawn_then(..., runtime.connect_mcp())`), eliminating useless MCP server subprocesses and startup blocking before
     `Command::Run`.
   - Remove the duplicate doc-comment line at `crates/nypi-core/src/task_pool.rs:524–525`.
2. **Skip unused native-prompt preparation on external loops** (`crates/nypi-core/src/runtime/run.rs`):
   - In `Runtime::prompt_caused`: skip `self.open_valve(&mut message, &text, &pulse).await` when
     `self.agent.is_external()` (the Principal already assembled `<briefing_pack>` into the task brief; skipping the
     valve avoids up to 250 ms of embedding work and stops raw memory blocks from being appended to the ACP envelope).
   - In `Runtime::run_prompt`: when `self.agent.is_external()` is true, skip `self.refresh_mcp_tools(sink).await`,
     `self.place.remote_context().await`, `self.apply_place_context()`, `self.refresh_system_prompt()`, and
     `self.compact_if_needed(...)` (already disabled, skipping the check avoids extra work). Keep `self.refresh_folder`,
     `self.refresh_live`, `self.ensure_observer`, and `self.sync_transcript`.
3. **Avoid reparsing the 1360-model catalog on every `LocalHarnessHost::spawn`** (`crates/nypi-core/src/device.rs`,
   `crates/nypi-ai/src/auth.rs`):
   - Export `pub const KNOWN_PROVIDER_ENV_VARS: &[&str]` (or `pub fn known_provider_env_vars() -> &'static [&'static str]`)
     in `crates/nypi-ai/src/auth.rs` matching `env_var_for`.
   - In `LocalHarnessHost`, compute `own_keys` from `known_provider_env_vars()` plus any custom `apiKeyEnv` entries in
     `~/.nypi/models.json` cached by `(path, mtime)` inside a `Mutex` on `LocalHarnessHost` instead of calling
     `ModelRegistry::load` (which deserializes the entire built-in 1360-model catalog) on every spawn.

---

## 5. Remote-Owned `mcpTransport` & Optional Cross-Device `folder`

Traces to Principles A2, A7, and Decision D110 (device sovereignty & unified fabric ergonomics).

### 5.1 Device-declared `mcpTransport` (`crates/nypi-node-proto`, `crates/nypi-node`, `crates/nypi-core`)

1. `crates/nypi-node-proto/src/lib.rs`:
   - Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub mcp_transport: Option<FabricTransport>` to
     `HarnessDeclaration`.
   - Change `ToNode::AcpOpen.fabric_transport` to
     `#[serde(default, skip_serializing_if = "Option::is_none")] pub fabric_transport: Option<FabricTransport>` (still
     deserializing `"http"` / `"stdio"` from existing callers cleanly, while `None` means "use this device's own
     profile `mcpTransport`").
2. `crates/nypi-node/src/harness.rs`:
   - Change `AcpOpenRequest.fabric_transport` to `Option<FabricTransport>`.
   - Add default method `fn mcp_transport(&self, _agent: &str) -> FabricTransport { FabricTransport::Stdio }` to
     `HarnessHost`.
   - In `host_session`, resolve `let transport = request.fabric_transport.unwrap_or_else(|| host.mcp_transport(&request.agent));`.
3. `crates/nypi-core/src/device.rs` & `crates/nypi-core/src/runtime/tasks.rs`:
   - In `LocalHarnessHost::declarations`, include `mcp_transport: Some(profile.mcp_transport)`; implement
     `LocalHarnessHost::mcp_transport(&self, agent)` reading that device's own `settings.tasks.acp_agent(agent)`.
   - In `Runtime::use_acp_agent`: for remote devices (`target.is_some()`), pass `fabric_transport: None` so the remote
     device's own settings govern `http` vs `stdio` (never Hub's local guess!). For local Hub runs (`target.is_none()`),
     pass `local.as_ref().map(|p| p.mcp_transport)` (which also falls back to `LocalHarnessHost::mcp_transport`).

### 5.2 Optional `folder` on Cross-Device Device Tools (`crates/nypi-core/src/place.rs`, `crates/nypi-core/src/fabric.rs`)

1. In `crates/nypi-core/src/place.rs`:
   - Add helper `take_folder(arguments: &mut Value) -> Option<String>` (trimmed, non-empty).
   - In `Place::judged`: when `arguments["device"]` is non-empty AND `arguments["folder"]` is non-empty (for both
     `DEVICE_TOOLS` and `ON_DEVICE`), override `target.folder = PathBuf::from(folder)` so `Inspector` judges relative
     paths and approval rules against that exact working folder!
   - In `AtPlace::prepare_arguments`: preserve `"folder"` (just as it preserves `"device"`) when `self.place.is_routed()`.
   - In `AtPlace::execute`: when `device` is present and `take_folder(&mut arguments)` returns `Some(folder)`, override
     `route.folder = folder` before `carry_out(...)` (note: `"folder"` is removed from `arguments` before calling the
     underlying tool, so `bash`/`grep`/`read` schemas remain clean and unmodified).
2. In `crates/nypi-core/src/fabric.rs`:
   - In `require_device(schema)` (for `nypi_read`..`nypi_bash`, skipping `nypi_on_device` which already declares
     `folder`), add optional property:
     ```json
     "folder": {
       "type": "string",
       "description": "Working folder on that device (default: the user's home there)."
     }
     ```

---

## 6. Board Observability for D109 / D110 (`crates/nypi-board-proto`, `crates/nypi-cli/src/board/`, `crates/nypi-board-ui`)

Keep everything read-only from existing disk state (`devices.json`, `audit/*.jsonl`), scrubbed through `Board::scrub`,
with strict Rust ↔ TypeScript type parity (`crates/nypi-board-ui/src/api/types.ts`).

### 6.1 Device Coding Harnesses on `DeviceCard`

1. `crates/nypi-board-proto/src/lib.rs`:
   - Add:
     ```rust
     #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
     #[serde(rename_all = "camelCase", default)]
     pub struct HarnessBadge {
         pub name: String,
         pub available: bool,
     }
     ```
   - Add `#[serde(default)] pub harnesses: Vec<HarnessBadge>` to `DeviceCard`.
2. `crates/nypi-cli/src/board/records.rs`:
   - Populate `harnesses` in `records::devices(...)` from `known.report.harnesses`.
3. `crates/nypi-board-ui/src/api/types.ts` & `crates/nypi-board-ui/src/views/health/Devices.tsx`:
   - Mirror `HarnessBadge` and `harnesses?: HarnessBadge[]` on `DeviceCard`.
   - In `Devices.tsx`, display each device's coding harnesses (e.g. `agy`, `codex`) as distinct subtle badges (accented
     when `available`, muted with `(unavailable)` title when not) alongside `paired` and `tools`.

### 6.2 Guardian & Fabric Reliability Counters in `/api/telemetry`

1. `crates/nypi-board-proto/src/telemetry.rs` & `crates/nypi-board-ui/src/api/types.ts`:
   - Add `#[serde(default)]` fields to `ReliabilityMetrics`:
     - `pub guardian_reviews: u32`
     - `pub guardian_auto_approved: u32`
     - `pub guardian_escalated: u32`
     - `pub fabric_calls: u32`
     - `pub fabric_errors: u32`
2. `crates/nypi-cli/src/board/telemetry.rs`:
   - While scanning audit logs in the telemetry window, tally:
     - `kind == "approval"` with `data["stage"] == "guardian"` → increment `guardian_reviews`, and
       `guardian_auto_approved` when `data["autoApproved"] == true` else `guardian_escalated`.
     - `kind == "fabric"` with `data["result"].is_object()` → increment `fabric_calls`, and `fabric_errors` when
       `data["result"]["isError"] == true`.
3. `crates/nypi-board-ui/src/views/health/` (where `ReliabilityMetrics` is rendered):
   - Show Guardian reviews (`auto-approved / escalated`) and cross-device Fabric calls (`calls · errors`) in the
     existing Reliability card cleanly without cluttering the layout (all CSP-safe Tailwind classes, zero inline
     `<style>`).

---

## 7. Test Plan (100% Offline, Zero External Network Calls)

1. **`nypi-core` (`tests/fabric_acp.rs` and unit tests)**:
   - **Reconnect test**: kill/drop the first mock ACP connection so `AcpWorker` reconnects on a second prompt; verify
     `tools/list` and `tools/call` succeed on the reconnected session (regression test for §1.1).
   - **Per-turn cancellation test**: start a slow Fabric `nypi_bash` (or a Fabric call waiting on user approval), cancel
     the ACP turn (`turn.cancel` or `interrupt_tool`), and verify the in-flight Fabric call / pending approval closes
     immediately even while the ACP session stays open.
   - **Dynamic `task_id` on `continue_task`**: verify round 2 Fabric approval carries the continuation's new `task_id`.
   - **Cross-device optional `folder`**: verify `nypi_read({ device: "laptop", folder: "/tmp/proj", path: "a.txt" })`
     executes in `/tmp/proj` AND `Inspector` judges against `/tmp/proj`.
   - **ACP skips Hub MCP & valve**: verify an ACP worker runtime with a configured dummy Hub MCP server does NOT
     connect it during `beside_acp`.
2. **`nypi-node`**:
   - **`AcpOpen` / `AcpClose` startup race test** (`link.rs`): slow mock `HarnessHost::spawn`, send `ToNode::AcpClose`
     before `spawn` completes, assert zero leaked processes (`killed == 1`) and `acp_sessions.is_empty()`.
   - **`fabric_mcp.rs` chunked encoding + head-size limit tests**: valid multi-chunk `Transfer-Encoding: chunked`
     `POST /mcp`, oversized chunked payload → `413`, malformed chunk → `400`, oversized first request line rejected
     cleanly.
3. **`nypi-hub` (`nodes.rs`)**:
   - **Relay → Direct link replacement continuity test**: start a remote ACP session on `vps`, open a second link for
     `vps` (replacing the first link as D94 does), and verify the running ACP session continues exchanging `AcpSend` /
     `AcpRecv` and `FabricRequest` / `FabricResponse` seamlessly over the new link!
   - **Orphan reaper test**: deliver an `AcpRecv` or `FabricRequest` for an unknown `session_id` on a live link and
     verify the Hub immediately sends `ToNode::AcpClose { id }` back to the node.
4. **`nypi-cli`**:
   - **`mcp_bridge.rs` concurrency test**: feed two JSON-RPC lines to `mcp-bridge` against a local loopback server where
     request 1 blocks until request 2 arrives; verify request 2 returns immediately without waiting for request 1!
   - **Board tests (`board/records.rs`, `board/telemetry.rs`, `nypi-board-ui`)**: verify `DeviceCard.harnesses` and
     `ReliabilityMetrics` Guardian/Fabric counts serialize and render cleanly; run `npm run typecheck && npm test`.

---

## 8. Documentation & Archive Checklist (Same Commit)

1. **`docs/architecture.md`**: update §3.7 / §4.2 as needed and append **D111** to §5 Decision Log.
2. **`docs/devices.md`**: note that ACP sessions survive paired link replacement (Relay → Direct) within the reconnect
   grace window and that orphaned sessions are reaped on unknown frames, and that each node declares its harness
   `mcpTransport`.
3. **`docs/roadmap.md`**: add `D111` row and keep future follow-ups (External Specialist → ACP consolidation, ACP
   `session/load` crash resume, live two-machine physical testing & real-model eval baseline) tracked clearly.
4. **`docs/overview.md`**: brief update in Chinese covering D111 hardening and board visibility.
5. **`AGENTS.md`**: update D109/D110 note if any invariant changed (e.g. `D109–D111`, link-switch continuity,
   per-turn Fabric cancellation).
6. **Archive plan**: `git mv docs/d111-fabric-hardening-plan.md docs/plans/d111-fabric-hardening-plan.md` when
   committing `D111`.
