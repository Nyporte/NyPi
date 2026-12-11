# NyPi Architecture

This document describes NyPi as it is built today: the crates, the kernel ported from Pi, and the hub with its three
planes. Every design traces to [principles.md](principles.md); what is planned is in [roadmap.md](roadmap.md), and
how each part came to be is in the decision log (§5). The multi-device design has its own document,
[devices.md](devices.md), and so does the board, [board.md](board.md). Upstream background is in
[pi-analysis.md](pi-analysis.md).

## 1. Language: Rust

NyPi is a Rust reimplementation of Pi, not a port of the Node runtime: Rust edition 2024 on Tokio, built as one
`nypi` binary with no runtime to install (decision D1). The deciding reasons: Pi's design is tagged unions (messages,
events, states, results), which `enum` and an exhaustive `match` check at compile time; an always-on process gains from
having no garbage collector and no data races; Tokio runs the pulses, the planes, concurrent tasks, and tool calls on
one runtime with structured cancellation; and the binary stays small, since every model, the embeddings of §4.4
included, is reached over an API (decision D112). The cost, slower development than Go, is accepted.

## 2. Repository layout

```
NyPi/
  Cargo.toml              the Rust workspace
  crates/
    nypi-ai/              message model, streaming events, provider adapters, retries, embeddings
    nypi-agent/           the turn loop, the tool trait, gates and observers, steering and follow-up queues, run scopes
    nypi-vault/           what NyPi keeps: episodic memory, the Markdown vault and its index, assets, secrets,
                          and the append-only logs, locks, and whole-file writes they rest on; the home's layout,
                          the run files, and the round lock every process uses; no model code
    nypi-mesh/            how machines find, join, and reach the hub, the relay behind the entry, and the hub's
                          state as it is copied and moves; no model, session, or tool (decision D130)
    nypi-core/            tools, sessions, compaction, prompts, skills, settings, the Inspector, the runtime, the planes
    nypi-hub/             the hub: the one conversation, jobs, channels, the protocol, notices, the register of
                          nodes, and its wiring of the mesh
    nypi-board/           the board service (decision D122): its HTTP API, live stream, actions, and the reads
                          of what the planes keep; served inside the hub's process (decision D127)
    nypi-cli/             the `nypi` binary: command line, terminal and full-screen interfaces, supervisor; it hands
                          the hub its board (`nypi_board::host`) and the board the page's files
    nypi-eval/            the offline benchmark: sixteen scenarios, on a worker alone or through the three planes
    nypi-hub-proto/       what an interface and the hub say to each other, every record typed, and what was asked
                          followed through them (`ExchangeTracker`); serde only
    nypi-node/            what carries out a hub's calls on one device; no model, session, or provider code
    nypi-node-proto/      what a hub and a node say to each other (serde only)
    nypi-board-proto/     the board's wire types (serde only)
    nypi-board-ui/        the board's page: a React + TypeScript app built with Vite (decision D107), not a
                          Cargo package
  apps/macos/             NyPi.app (decision D103): a thin Swift/AppKit shell around the `nypi` binary, with no
                          model, session, or tool: the workspace page in a window, the menu-bar item, and
                          native notifications; compiled with plain `swiftc`, no third-party code
  docs/                   this documentation (normative); docs/plans/ holds the completed stage plans
  scripts/                model catalog generator, board build, icon set, the macOS app's build, git hooks
../Pi/                    sibling checkout of upstream Pi (TypeScript): a read-only reference, not built (D18)
```

**Layering.** `nypi-ai` <- `nypi-agent` <- `nypi-vault` <- `nypi-core` <- `nypi-hub` <- `nypi-board` <- `nypi-cli`. A
crate never depends on one to its right. `nypi-mesh` (decision D130) sits beside `nypi-core`, below the hub: it
depends only on `nypi-vault` and `nypi-node` (with `nypi-node-proto`), never on `nypi-ai`, `nypi-agent`, `nypi-core`,
`nypi-hub-proto`, or anything above, and `nypi-hub`, `nypi-board`, and `nypi-cli` stand on it. What it uses of the
settings `nypi-core` reads is handed to it by the hub, in one place (`nypi_hub::mesh`: `MeshSettings` with the entry,
the env files, and the wait before a forced takeover; `RelayConfig` for the relay). `nypi-eval` sits beside `nypi-hub`: it depends on `nypi-core` and below, and
only `nypi-cli` depends on it. `nypi-board` (decision D122) depends on `nypi-hub` and below and on `nypi-board-proto`;
what only the program knows (the page's files, embedded by `nypi-cli/build.rs`, and the supervisor's liveness) it is
handed as a `Host`. The hub serves the board in its own process (decision D127) without depending on it: `nypi-hub`
names what it needs of a board as a trait (`board_host::HostedBoard`), `nypi-board` implements it (`Hosted`), and
`nypi-cli` makes one (`nypi_board::host`) and hands it to the hub, so no crate depends rightward. `nypi-hub-proto` is
used by `nypi-hub` and `nypi-cli` (which reads the hub's records with its types, decision D128; the board reaches them through `nypi-hub`) and depends on nothing of NyPi.
`nypi-node`'s Tokio is only what it uses (I/O, networking, timers, tasks), named in its own manifest (decision D126).
`nypi-vault` knows nothing of the runtime and depends on no other NyPi crate (decision D126): it makes no model call,
names an embedding source by its own `Embed` trait (which `nypi_core::embedding` implements over `nypi-ai`'s
sources), and leaves the tools that reach it to `nypi-core`. Since decision D130 it also defines what every process
of NyPi's stands on, so the runtime and the mesh name the same files: NyPi's home and where each file is in it
(`home::Paths`, with `real_path` and `lexical_path`), what a long-lived process says of itself in `run/`
(`process_status`), and the round lock (`round_lock`); `nypi-core` re-exports them (`config::Paths`,
`protected::real_path`, `process_status`, `ledger::process_alive`). `nypi-node` and `nypi-node-proto` depend on no model, session, or provider
code, so they build for a phone. The board's page reads `nypi-board-proto` through TypeScript declarations generated from it (`src/api/generated.ts`,
re-exported by `src/api/types.ts`; decision D123)
and reaches the board only through its API.

Notable module folders:

| Folder | What is in it |
|---|---|
| `nypi-core/src/runtime/` | The `Runtime` every run goes through: `mod.rs` (the type, its options, its `Driver`, the run under way and what a run changes for its own sake, the folder's configuration), `active.rs` (the run under way as a guard, decision D134), `assembly.rs` (how one is put together, decision D124: the harness every runtime stands on, then NyPi's own model or an ACP agent fitted on it, `Engine`), `preparation.rs` (the prompt's sources, the transcript's system message, the hook that prepares each turn), `compactor.rs` (compaction), `run.rs` (a prompt and its `RunRequest` become a run), `tasks.rs` (the ledger side, resuming, installing an ACP agent), `sessions.rs`, `controls.rs` (model and settings), `mcp.rs` |
| `nypi-core/src/config.rs`, `config/` | The settings (decision D136): `config.rs` (`Settings`, its loading, models and keys), `surfaces.rs` (the sections of the parts around a run: notices, channels, the hub, the relay, the board, updates, the scorecard), `project.rs` (what a trusted folder may set, here and on another device), `tests.rs`; how an embedding source is made from its setting is `embedding.rs`'s |
| `nypi-core/src/inspector/` | The Inspector (§3.5, decision D124): `mod.rs` (the facade and the one gate every call passes), `audit.rs` (the audit log's writer), `alerts.rs` (alerts and the newest kept), `judge.rs` (where a call is judged: the runtime's own place or the target it is routed to), `shell.rs` (what a shell command would run, decision D134), `guard.rs` (what never runs), `policy.rs` (what needs a yes, and whose), `approval.rs` (the reviewer and the user's question) |
| `nypi-core/src/mcp/` | MCP servers (decision D134): `mod.rs` (the client, its requests and lists), `transport.rs` (stdio, Streamable HTTP, legacy HTTP+SSE), `tools.rs` (a server's tools as NyPi's), `tests.rs` |
| `nypi-core/src/acp_worker/` | A coding agent as a task's driver (§4.2.4, decision D134): `mod.rs` (the session and its prompts), `translate.rs` (updates become the loop's events and messages; no waiting in it), `mcp_call.rs` (how an agent names a call of an MCP tool, eagerly or through agy's lazy `call_mcp_tool`, for the lockdown, the fabric, and the Inspector; decision D140), `launch.rs` (how one is started), `check.rs` (`nypi acp check`) |
| `nypi-core/src/chat/` | Chat (§4.2.2, decision D124): `mod.rs` (the handle and the loop that orders what comes in), `turn.rs` (the first reply, the lookup, a stimulus), `marker.rs` (the handoff markers and their streaming filter), `history.rs` (chat's own history, the line a harness note opens with, and the conversation handed up), `log.rs` (`chat/turns.jsonl`), `render.rs` (the system prompt, `<runtime_status>`, a stimulus as chat is told it), `state.rs` (what chat is doing, one state behind one lock, decision D129) |
| `nypi-core/src/principal/` | The Principal (§4.2.3): `mod.rs` (triggers, priorities, the handle), `runner.rs` (the queue, suspension, the four rings, dispositions), `acp.rs` (its turns in a coding agent: the warm program, a session for each activation, the MCP bridge to its tools; decision D137), `lockdown.rs` (which of an agent's calls may run), `fallback.rs` (what each activation runs on, the cooldown, the handover to NyPi's own loop), `tools.rs` (`stimulate_chat`, the pool's tools, `conclude_activation`, `inspect_task_evidence`), `journal.rs` (the decision journal, activation stories, the status file) |
| `nypi-core/src/read_model/` | The read model (decision D121, §4.12): `cache.rs` (`ReadCache`, what is kept between reads, owned by the reader), `audit.rs` (the audit log told apart by raw text; the scan of the workers' calls and the harness's notes), `usage.rs` (tokens as billed, the one cache hit rate), `economics.rs` (what each plane spent, and health), `activations.rs` (the Principal's activations as the board and the economics read them, decision D135), `traces.rs` (the causal graph across the planes), `story.rs` (a worker's task as steps, decision D135), `pulses.rs` (the chain behind a pulse) |
| `nypi-core/src/tools/` | The device tools (`read`, `write`, `edit`, `bash`, `grep`, `find`, `ls`), command tools, `http_request`, and Lucia's own tools (`memory`, `goals`, `schedule`, `self_prompt`, the six `vault_*` tools in `vault.rs`, `asset_manage` in `assets.rs`) |
| `nypi-vault/src/` | What NyPi keeps (§4.4, decision D126): `jsonl.rs` (the logs, their folds, `Position`, the per-file write locks), `atomic.rs` (whole-file writes, and a text replaced with the version before it kept), `shared.rs` (`SharedByKey`), `ranking.rs` (the one blend of words and meaning), `embed.rs` (the `Embed` trait and memory's calibration), `episodic.rs`, `vault.rs`, `index.rs`, `store.rs` (`VaultStore`), `assets.rs`, `secrets.rs`; and beneath every process (decision D130) `home.rs` (`Paths`, `real_path`, `lexical_path`), `process_status.rs` (the run files, `process_alive`), `round_lock.rs` |
| `nypi-ai/src/providers/` | One adapter per wire, each keeping only what its wire says differently; `common.rs` is what they share (reading an event stream, failing a reply, safe tool ids, the temperature rule; decision D126) |
| `nypi-core/prompts/` | Every built-in prompt as `<name>.md` (`chat.md`, `principal.md`, `worker.md`, rules, framing, passes, nudges; all registered in `prompt_book.rs`, decision D108) |
| `nypi-hub/src/shell/` | The protocol shell every thread speaks (decision D123): `mod.rs` (the one loop: lines, responses, approvals, alerts and hints, drafts, join answers, slash commands' outcome, the queue of sourced prompts; the `Planes` trait), `records.rs` (the records built from the runtime's values), `worker_only.rs` (the worker alone), `three_planes.rs` (chat, the Principal, and the workers); `rpc.rs` is its stdio |
| `nypi-hub/src/daemon/` | `mod.rs` (the socket, the process, the hub's service and what stops with it), `network.rs` (how machines and browsers reach the hub: the direct listeners and addresses, mDNS, the entry, browsers' requests; one task the service drops, decision D130), `primary.rs` (the one conversation), `threads.rs`, `pump.rs`, `local.rs`, `remote.rs` (what a machine's link may do), `door.rs` (how many unrecognized connections are served at once, decision D134), `entry.rs` (the hub at the relay), `handover.rs` (a move), `peer.rs`, `heartbeat.rs`; the tests in `tests.rs`, `network_tests.rs`, `handover_tests.rs` |
| `nypi-hub/src/nodes/` | The register of nodes (§4.9, decision D130): `mod.rs` (what is known of each device, which link each is on, `DeviceLookup`), `link.rs` (one node's link from its hello to its end, the node socket), `routing.rs` (calls, cancels, questions, and updates over the device's current link; a device by its name), `acp.rs` (ACP sessions and their Fabric requests), `tests/` |
| `nypi-node/src/` | The node (§4.9): `lib.rs`, `link.rs`, `journal.rs`, `frame.rs` (what it says, kept to a line), `lines.rs` (the one bounded line reader, decision D134), `accept.rs` (taking connections past a passing error), `harness.rs`, `fabric_mcp.rs`, `identity.rs` |
| `nypi-mesh/src/` | The mesh (§4.9, decision D130): `instance.rs` (what this machine is), `pairing.rs` (the register of peers, joining, links), `reach.rs` (how a node picks its way to the hub), `direct.rs` (the hub's direct addresses, port mapping), `epoch.rs` (proof of the hub's epoch, decision D133), `mdns.rs`, `ws.rs` (WebSocket), `relay.rs` (`nypi relay run`), `state.rs` and `standby.rs` (the hub's state, copied and moved), `owner_socket.rs` (the owner-only sockets in `run/`), `settings.rs` (`MeshSettings`); `nypi-hub/src/mesh.rs` hands it what it uses of the settings |
| `nypi-hub/src/channels/` | The `Channel` trait (`mod.rs`), Telegram (`telegram/mod.rs`, `telegram/api.rs`), and the inbound webhook (`webhook.rs`) |
| `nypi-board/src/` | The board service (decision D122): `lib.rs` (the service, `Host`; `host` and `Hosted`, the board inside the hub on a runtime of its own, decision D127; `run`, the board on its own with no hub), `hub.rs` (the live picture, from the desk's reports), `web.rs` (the API and the live stream), `feed.rs` (the traces that changed), `planes.rs` (chat, the Principal, the vault), `records.rs` (the inbox, the task tree, devices, raw events), `story.rs` (a task's page), `traces.rs` (a trace's spans), `telemetry.rs`, `brain.rs`, `settings.rs`, `failure.rs` (why a read gave nothing, as its status), `topology.rs` (the System map), `public.rs` (browsers through the entry); `fixture.rs` is the tests' |
| `nypi-core/src/` (board) | `board_link.rs` (the home's `Desk` and each runtime's `BoardLink`, `PlaneReporter`, `RunControl`, `committed`; decision D127), `flight.rs` (`FlightTracker`, the one reading of what a turn, an activation, or a task's run wrote, with its `FlightMeta`) |
| `nypi-cli/src/` | The program (decision D136): `main.rs` (the process starts and ends), `cli.rs` (what it takes), `dispatch.rs` (where a run goes: the hub, a hub of this process, or a runtime of its own), `admin.rs` (the hub's commands, here and for a personal machine), `supervisor.rs` (the services it keeps, as one `Managed` each) with `supervisor/service_manager.rs` (the LaunchAgent, the systemd unit, the links), `conversation.rs` and `client.rs` (the terminals' side of a thread) |
| `nypi-cli/src/tui/` | The full-screen interface: `app.rs` (state from records), `view.rs` (drawing), `input.rs` |

## 3. Kernel and coding layer

The kernel (`nypi-ai`, `nypi-agent`) is a faithful translation of Pi's `ai` and `agent` packages; the coding layer
(`nypi-core`) follows Pi's coding agent where it overlaps and adds NyPi's own parts.

### 3.1 Message model (`nypi-ai::types`)

```rust
enum Message { User(UserMessage), Assistant(AssistantMessage), ToolResult(ToolResultMessage), System(..) }
enum ContentBlock {
    Text{text, text_signature}, Thinking{thinking, signature, redacted},
    ToolCall{id, name, arguments, thought_signature}, Image{data, mime_type},
}
enum StopReason { Stop, Length, ToolUse, Error, Aborted }
```

Field names serialize in Pi's camelCase, so session files stay Pi-compatible. Signatures are opaque replay data under
Pi's names (`textSignature`, `thinkingSignature`, `thoughtSignature`): an Anthropic thinking signature, an OpenAI
Responses reasoning item or message id, a Gemini thought signature, or Bedrock's encrypted reasoning.

**The system prompt travels in the transcript** (decision D40, `nypi-ai/src/transcript.rs`, from Pi's
`utils/transcript.ts`). `Message::System` holds `content`, ordered named `sections` (`null` removes one), and
`toolsAdded`/`toolsRemoved`. A new session's first run records a leading system message with every prompt section
and every tool. Before later runs the runtime appends only the sections that changed, and before each request the
agent loop appends the difference between the tools the transcript declares and those that can run. Every adapter
then makes its request through one pipeline, `transcript::prepare` (decisions D104, D126):

- The leading prompt is the transcript's first system message as it was written, on every provider: the cached
  prefix is never rewritten by a findings note, a task list, or a portrait change. (Before D126 every model not
  verified to take mid-conversation system messages, which was every model in the catalog, folded the updates back
  into the head, so each section change broke the cache on Anthropic, both OpenAI APIs, and Bedrock.)
- The transcript is made safe to replay once (`transform::prepare_for_model`): failed replies dropped, thinking kept
  only for its own model, images replaced for a model without vision, an unanswered tool call closed.
- A later update goes where the wire takes it, never between a tool call and its results (it waits until they are
  in): in place, as a `system` (Chat Completions) or `developer` (Responses) message, only for a model whose catalog
  entry has `supportsMidConvoSystemMessages`; everywhere else (Anthropic Messages, Bedrock Converse, and Gemini, which
  have no system turn in the conversation, and every unverified model) as a user turn beginning `[System update]`,
  joined to the user turn there (after any tool results), so the roles still alternate. A change of tools alone
  carries no text and adds nothing.
- Tools always travel as the current set in the top-level field; Pi's in-place tool changes are not ported. Session
  files are untouched: Pi's v3 entries are written and read as before; only the wire changed.
- Compaction folds the summarized part's system messages into a new head.

### 3.2 Provider contract

```rust
trait Provider: Send + Sync {
    fn stream(&self, model: &Model, ctx: &Context, opts: &StreamOptions, cancel: CancellationToken)
        -> BoxStream<'static, StreamEvent>;
}
```

- **Never fails out of band.** Every failure is a final `StreamEvent::Done` whose message has
  `stop_reason = Error | Aborted` and an `error_message`.
- Events: `Start`, `TextDelta`, `ThinkingDelta`, `ToolCallStart`, `ToolCallDelta`, `ToolCallEnd`, `Done`, each delta
  with its content index. Unlike Pi, events do not carry the partial message (copying it per delta is costly);
  consumers that need it rebuild it with `MessageAccumulator`.
- Adapters, chosen by `model.api`:

| `api` | What it speaks |
|---|---|
| `anthropic-messages` | Messages API over SSE, thinking, prompt-cache breakpoints on the system prompt and last tool |
| `openai-completions` | Chat Completions over SSE; `base_url` makes it any OpenAI-compatible server |
| `openai-responses` | Stateless Responses API (`store: false`): reasoning items replayed verbatim, message ids and phases in `textSignature`, tool call ids `call_id\|item_id`, `prompt_cache_key` = session id |
| `google-generative-ai` | Gemini's REST stream, key in `x-goog-api-key`; thought signatures go back only to the same model; Gemini 3 gets `thinkingLevel`, 2.5 a token budget; `off` on a `thinkingLevel` model is its lowest level (`MINIMAL` without a catalog map) unless the catalog maps `off` (decision D113) |
| `bedrock-converse-stream` | Converse stream REST endpoint, SigV4-signed (or a Bedrock API key as bearer), AWS's binary event stream decoded and CRC-checked here; a Claude model thinks (adaptive or by budget) and takes a temperature as its `Compat` says, which the catalog gives it from the same model on Anthropic's API (`inherit_claude_compat`, decision D126) |
| `faux` | Scripted responses for tests (by order, or chosen from the request so several agents on one model are scripted each) |

- Every adapter sends through `provider::post_bytes` once (`post_json` serializes and hands it on; Bedrock signs and
  sends the same bytes, decision D134): cancellation, and nothing retried underneath, a
  connection that failed included, so the one retry layer (§3.6) sees and shows every attempt (a hidden retry below
  it multiplied each attempt by four, unseen). A status the server answered with comes back as `HTTP <status> (retry
  after <ms> ms): <body>`, the wait taken from `retry-after-ms` or `Retry-After` (seconds or an HTTP date), the one
  form `retry::server_wait_ms` reads. What the adapters do alike is theirs in common (`providers/common.rs`): reading
  an event stream to its end, failing a reply, refusing one without a key, a tool call id the strict APIs take, and the
  temperature rule (none for a model whose catalog says `supportsTemperature: false`; none while Claude thinks).
  Thinking budgets are Pi's one table (`ThinkingLevel::budget_tokens`, `Model::room_for_thinking`) for Anthropic and
  Bedrock alike. Streams stall out after 300 s, and so does the wait for a response's headers (decision D134). What a
  server sends is bounded: an error's body to 64 KB and 30 s, one SSE event to 32 MiB (`SseParser` fails the stream
  rather than grow). Provider keys are redacted from `Debug` output.
- What every wire needs alike is made once (decision D134). `transform::prepare_for_model` drops a tool result no call
  waits for, or a second one for the same call. A tool call id a strict API would refuse keeps its start and ends in a
  hash of the whole (`common::safe_tool_id`), so two ids never become one; an id that is safe already is sent as it
  is. `Usage::from_disjoint` and `Usage::from_inclusive_prompt` are the two ways a server counts a prompt (cached
  tokens beside the input, or within it). A full context window on Bedrock is an overflow error, as on Anthropic's
  API, so compaction runs. A reply of reasoning alone is replayed to Chat Completions servers with its reasoning and a
  placeholder text (Pi drops it; some servers refuse an empty message). `auth.rs` and `models.rs` tell a changed file
  by the one `Stamp` (`stamp.rs`).
- While the user types, the connection to the server the last reply came from is warmed (decision D120), that one
  server only, and only within half an hour of its last use (decision D126).
- The model catalog is generated from Pi's (`scripts/nypi-gen-models.py` writes `crates/nypi-ai/data/models.json`);
  user-defined models are added in settings, and the catalog merged with them is kept by the file's path,
  modification time, and size (at most four), so a settings read does not copy 1,360 models again. Keys come from
  environment variables (the process's own, then the home's env files) or `~/.nypi/auth.json`, through an
  `AuthSnapshot` that reads `auth.json` once for many models (again only when it changed): listing the catalog reads
  it once, not once per model. The env files are a home's (`auth::use_env_files`, from `Settings::use_env_files`),
  each read again when its modification time or size changes, so an edit takes effect at the next lookup and one home
  never sees another's values. `PROVIDER_ENV_VARS` is the one table of each provider's variable.
- Not ported from Pi: Vertex AI, Azure OpenAI, Mistral's API, Codex and Copilot sign-in, grammar tools, tool search,
  service tiers.

### 3.3 Agent loop (`nypi-agent`)

The same algorithm as Pi ([pi-analysis.md §3](pi-analysis.md#3-agent-the-turn-loop)):

- turns continue while there are tool calls or queued messages;
- steering is drained after each turn, follow-ups when the agent would otherwise stop (`steeringMode`,
  `followUpMode` set how many one drain takes);
- around each call (decision D129) are two roles, kept apart: **gates** (`ToolGate::check`, the Inspector) may refuse
  it before anything of it happens, and an abort never waits for one; **observers** (`ToolObserver`: the
  Inspector's scrubbing, the ledger's record, the `[tN]` reference) hear of each call the gates let through
  (`started`) and may rewrite its result (`finished`), in order;
- a run works within a `RunScope`: its abort scope, begun by whoever prepares the run (`AgentHandle::begin_scope`) and
  kept from that preparation (a compaction) through every request and retry of it, and its focus, which every tool
  call is told in its `ToolContext` and every gate is given, so two runs that share their tools never share where
  they work. The loop never replaces the handle's scope itself; the tool calls of one reply share one child token,
  which `interrupt_tool` cancels;
- tool calls run in parallel by default, in sequence when the config or a tool asks;
- a `length` stop fails every tool call in that message;
- a tool's result may end the run (`ToolOutput.terminate`): the loop stops after a batch when every result asks to (a
  gate's terminating block included), or when one that succeeded asks to and none of the batch failed, so a failed
  sibling is still shown to the model (decision D113). Steering still continues a run so ended;
- `TurnHooks::before_next_turn` runs before each turn after the first (Pi's `prepareNextTurn`): it may replace the
  transcript and add messages ahead of queued ones. The runtime's hook compacts when needed and brings the prompt's
  sections up to date;
- arguments are checked against the tool's JSON Schema with lossless coercions (`"5"` -> 5; a float outside 64-bit
  integers is refused for an `integer`);
- the loop is cancelled through a `CancellationToken`. A stop heard while the next turn is prepared, or while tools
  run, ends the run with an aborted reply: no request is sent, and drained messages go back to the steering queue
  (decision D134).

The loop emits `AgentEvent`s on one channel; the Inspector, the ledger, the board link (which hands the board typed
reports in the process, decision D127), and every interface consume the same stream (principle A1). The loop is NyPi's
own model's alone. An ACP coding agent's run (§4.2.4) is another driver of the same `AgentHandle`, transcript, and
observers, in `nypi-core` (`runtime::Driver`): it reports the same events, so nothing that follows a run can tell the
two apart. The Principal's activation in a coding agent (§4.2.3) makes its calls through `AgentConfig::carry_out`: one
call prepared, validated, judged by the gates, and followed by the observers exactly as the loop does its own.

```rust
#[async_trait] trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;           // name, description, JSON schema
    fn execution_mode(&self) -> ExecutionMode { Parallel }
    async fn execute(&self, call_id: &str, args: Value, ctx: ToolContext) -> ToolOutput;
}
```

Tools return errors as results the model reads; nothing a model sends can panic the harness.

### 3.4 Coding layer (`nypi-core`)

- **Device tools**: `read`, `write`, `edit`, `bash`, `grep`, `find`, `ls`, with Pi's limits (2,000 lines or 50 KB;
  `bash` keeps the tail and spills the full output to a temp file, kills the process group on abort). They hold a
  bounded amount of memory whatever they are pointed at (decision D133, `tools/files.rs`, `tools/output_log.rs`):
  only regular files are opened, told by the handle that was opened and never waited on (a pipe or a device is an
  error); `read` streams to the lines it was asked for and takes an image up to 10 MB, `edit` a file up to 10 MB,
  and `grep` passes over files past 64 MB and says so. `write` and `edit` write a draft beside the file and rename it,
  keeping its permissions; where a rename would lose the file's other names, owner, or attributes they change it in
  place. `bash` keeps the last 200 KB in memory and at most 64 MB in the temp file; it ends when its command does, its
  output read until it has been quiet for 100 ms or a second has passed, so a background process holding the pipe
  keeps no call waiting (its later writes to that output fail, and the result says to redirect them to a file); a call
  that is dropped kills its process group. Paths resolve as
  in Pi (decision D51): Unicode space variants become spaces and a leading `@` is dropped; when nothing is at the
  path, `read` also tries the forms macOS stores names in (a narrow no-break space before AM/PM, decomposed accents,
  a curly apostrophe). `edit` accepts its edits sent as a JSON string. These tools belong to a device and are called
  through the runtime's `Place` (§3.7).
- **What comes from outside is bounded as it is read** (decision D134). Lines (a link, a harness, an MCP server, an
  ACP agent, an interface) go through `nypi_node::lines`: `Lines` may be dropped half way and loses nothing, a line
  over its limit is an error before more than the limit is held, and `Tail` keeps the end of a program's stderr.
  Response bodies go through `tools/body.rs` (`read_limited`). A program kept running beside NyPi (an MCP server, a
  harness) is a `child::GroupChild`: a process group of its own, killed whole when it is dropped or found ended, so a
  wrapper's children never outlive it.
- **Sessions**: Pi's JSONL tree format (a header, then entries with `id`/`parentId`), under `~/.nypi/sessions/`: the
  hub's conversation in `sessions/primary/`, others as `sessions/<cwd-slug>/<timestamp>_<id>.jsonl`. The active branch
  is the path from root to leaf. Pi's `context_edit` entries omit or replace an earlier message in model context
  (newest edit wins; the message stays in the file); `session_info` names a session; entries NyPi cannot parse are
  kept as written; Pi's extra message kinds reach the model as Pi's `convertToLlm` turns them into user messages
  (decision D50). A fork or clone writes a new file holding one path of the tree with its parent named (decision D49).
  The file is written and read as NyPi's other logs are (decision D134, `nypi_vault::jsonl`): whole lines, synced, 0600,
  under the path's one write lock; a torn line costs itself alone, and what followed it hangs on the entry before it. A
  compaction's summary keeps the time of its compaction when a session is opened again, so the replies since then give
  the context's size. `session/tree.rs` holds reading and copying the tree.
  Trees are built without recursion, and the RPC writer runs on a 256 MB stack, since an unbranched session nests as
  deep as it is long. `export_html` writes a static page with no script (decision D53).
- **Compaction**: Pi's algorithm and checkpoint prompt. The threshold (`compaction.reserveTokens` 16,384,
  `keepRecentTokens` 20,000) is checked before a prompt, after it, and between turns (decision D45), so a long run of
  tool calls compacts before it overflows.
- **Context recovery** (decision D44): Pi's overflow detector (`nypi_ai::overflow`) recognizes an overflow from
  provider error wordings, from a completed reply whose input exceeds the window, and from an empty length stop with
  the window full; it also recognizes a reply cut below the output limit the request asked for. The runtime then takes
  the failed reply out of context with a `context_edit` entry, compacts, and continues once; a second failure raises
  an alert.
- **Thinking levels** (decision D46): as in Pi, a level the model's catalog entry does not map is clamped to the
  nearest accepted one (higher first); a model switch starts from `defaultThinking`, then clamps.
- **Skills**: the Agent Skills format (`SKILL.md` with `name` and `description`), loaded from `~/.nypi/skills`,
  `~/.agents/skills`, `~/.pi/agent/skills`, `skillPaths`, and a trusted folder's `.nypi/skills` and
  `.agents/skills`. Only the index goes into the prompt; the model reads a skill when it needs it.
- **Settings**: `~/.nypi/settings.json` (camelCase keys), with a trusted folder's `.nypi/settings.json` on top; the
  agent name (default `Lucia`), default model and thinking level (`medium`), and the settings of every part named
  below. `envFiles` (default `~/.env`) are read into a private lookup, never exported (decision D76). A file
  written before decision D100 may still hold a `daemon` section: its `enabled`, `cwd`, and `telegram` are read as
  `hub.enabled`, `hub.cwd`, and `channels.telegram.enabled` wherever the same file does not set those itself
  (`fold_daemon`, in `config.rs`). One written before decision D145 may still hold `dmn`, `autopilot`, and
  `goals.reviewEveryHours`: they are read as the one switch `globalReview.enabled` wherever the file does not set it
  (`fold_review`, §4.2.6), and their numbers are read by nothing.
- **Project trust** (decision D61, `trust.rs`, from Pi's `trust-manager.ts`). A folder's own configuration
  (`.nypi/settings.json`, `.nypi/specialists`, `.nypi/skills`, `.agents/skills`) can add programs as tools and start
  MCP servers, so it is read only from a folder the user trusts. Even then its `.nypi/settings.json` sets only what
  `PROJECT_SETTINGS` (`config/project.rs`, decision D125) names, an allowlist, so a setting added later stays the user's until
  it is put there: the model and thinking level (`defaultModel`, `defaultThinking`, `enabledModels`), how a run goes
  (`compaction`, `retry`, `steeringMode`, `followUpMode`, `maxContinuations`, `stuckMinutes`, `enforceStatusLine`),
  text for the agent (`skillPaths`, `appendSystemPrompt`), the programs the folder adds (`commandTools`,
  `mcpServers`), more approval questions (`approval.tools` and `approval.commands`, added to the user's lists, never
  in their place), and the task pool's shape (`tasks.maxConcurrent`, `maxReviewRounds`, `requireReport`,
  `batchHoldSeconds`). A command tool or MCP server with a name the user's settings already define, or one whose `env`
  or `headers` name `${NAME}` (which would be filled with one of the user's secrets), is left out. Everything else
  (the sandbox, approvals and the reviewer, trusted credentials, env files, memory and notice endpoints, the hub, the
  relay, the board, channels, updates, the entry, the task runner and coding agents, the planes) comes from the user's
  own settings only; what a folder tried to set is named in one warning when the runtime starts
  (`Settings::ignored_project`). `USER_ONLY_SETTINGS` lists what must never join the allowlist (`approval.mode`, the
  reviewer's limits, `tasks.agy`, `tasks.acpAgents`, `tasks.fabric`, who runs the Principal and what happens when that
  fails (`principal.runner`, `principal.fallbackToNative`, `principal.fallbackCooldownSeconds`, `principal.acpModel`;
  decision D137), the Global Duty Review's switch (`globalReview`, decision D145), and the rest), and a test keeps the two apart.
  `~/.nypi/trust.json` maps canonical paths to true, false, or `{trusted, settingsSha256}`; the nearest ancestor with
  a decision wins. The programs a folder's settings file names (`commandTools`, `mcpServers`) ask for more (decision
  D133): they start only when the user said yes to exactly that folder while the file was exactly what it is now. A
  yes pins the file's SHA-256; the file is read once, and the bytes that were shown, compared, and parsed are the same
  bytes (`ProjectFile`). A folder trusted through one above it, one trusted before D133, and one whose file changed (a
  `git pull`) keep everything else and leave their programs out, named in a warning that says to run `nypi trust yes`
  there (`Settings::unpinned_project`). The pin is of `settings.json`, not of the scripts it names. A terminal asks
  once at startup; every other way of starting leaves the configuration out with a warning naming what was left out.
  `nypi trust` shows and changes it (`yes`, `parent`, `no`, `forget`). A folder's trust, skills, and specialists are
  read again before each run of an open conversation; its other settings when the conversation opens again.
- **Command tools**: `commandTools` declares external programs as tools (`tools/command.rs`): a description, a JSON
  Schema, and an argv template where `{name}` takes argument `name`, with no shell, so an argument cannot start a
  second command. They share `bash`'s process handling and its sandbox, and are this computer's node's (§3.7): made
  for the folder each call works in, on this computer only.
- **MCP** (`mcp/`): stdio servers, Streamable HTTP (`url`), and the legacy HTTP+SSE transport (`"transport": "sse"`,
  or as a fallback when the initialize is refused with 400, 404, or 405). Tools appear as `mcp__<server>__<tool>`;
  servers with resources get `list_resources` and `read_resource`; prompt templates become `/mcp:<server>:<prompt>`
  commands. A `tools/list_changed` notice re-lists the server's tools before the next prompt. Recovery follows Pi's
  transport: a 404 on a known session starts a new session and retries once, a read-only request (never a tool call)
  is retried once after a transient failure, and the server-to-client GET stream reconnects with backoff (1 s doubling
  to 30 s, five tries) and `Last-Event-ID`. `${NAME}` in `env` and `headers` resolves through the private lookup. A
  runtime beside the conversation connects its servers in its own task, so a slow server never holds a task's start.
  There is no OAuth for remote servers. What a server may do is bounded (decision D134): a legacy `endpoint` must have
  the stream's own origin, and redirects are followed only within one origin, so `headers` never reach another; an
  answer is read up to 32 MB; a list has at most 32 pages, 30 s a page and 60 s in all, and a repeated cursor ends it;
  a `retry:` hint is held between 50 ms and 30 s. A request given up (dropped or timed out) leaves nothing waiting and
  is told to the server (`notifications/cancelled`, never for `initialize`).
- **What a process shares** (decision D124). Runtimes of one process share what is costly to hold twice by its key,
  and only while one of them holds it (`SharedByKey`, kept in `nypi-vault` and used as `nypi_core::shared`; weak
  entries swept as the table is used): the lock of a file being edited, the write lock of a log or a whole-file
  store (decision D126; the audit log's is one of them, decision D150), the open vault, and a home's board desk
  (decision D127). The folds of the
  append-only logs outlive their handles, since stores are made where they are used, but one nobody holds is let go
  when its log's folder is gone, and past 64 the least recently used go. Nothing else process-wide changes, apart from
  what lives only as long as its holder (a round lock, a daemon's channels, a hand-over in progress) and a few
  bounded notes (each home's env files and `auth.json` as last read, the four catalogs last merged with a user's
  models, the model servers used in the last half hour, the agents already warned about); the rest is immutable once
  made (compiled patterns, the built-in catalog, the release key, probes).

### 3.5 Inspector

The Inspector (`inspector/`) observes and enforces, and Lucia cannot change it: it lives in the harness, no tool
exposes it, and its files are among those no tool may write (principle A1). It is one facade over parts that each keep
their own state (decision D124): the audit writer, the alerts, the judge (the guard and approval policy of the
runtime's own place and of each target a call is routed to), and the approval gate (the reviewer and the user's
questions); every call passes them in one order in `mod.rs`.

**Audit log.** Every `AgentEvent` (user input, model output with thinking, each tool call and result, errors), every
pulse (§4.1), and every harness decision is appended to `~/.nypi/audit/<date>.jsonl` with session, turn, and time
(each record written in one call through `nypi_vault::jsonl::append_unsynced`: under the file's one write lock as
every log is, 0600 in a 0700 folder, and on a fresh line after a torn one, but not synced, since the busiest log
does not pay a sync for each record (decision D150). So runtimes beside each other never mix lines; a tool's partial
output is not recorded, its end is; decision D104). Each message is kept
once, as it ends (`message_end`: a model call with its tool calls, a tool's result with its output); a message's
start is not kept, and a tool's start and end, a turn's end, and a run's end keep only what they alone say (the
tool's name, timing, and whether it failed; how many results or messages), not copies of those messages (decision
D120, `inspector::audited`);
each record written during a run carries `cause`, the pulse that started it. A run's own records (the loop's, the
harness's, approvals, alerts, the fabric's, the board's actions, the observer's thinking, the pulses the run led to,
and the messages handed to it) also name `taskId`, `round`, and `traceId` as they are written (decision D135,
`Inspector::set_work`), so no reader works out from sessions and times which task a record was of; chat's, the
Principal's, and a channel's records, written through the same Inspector meanwhile, name none. No tool receives its
path.
The read model (`read_model/`, §4.12) reads it for `nypi trace`, `inspect_system`, the scorecard, and the board,
without touching it.

**What tools are kept away from** (decision D62, `protected.rs`). One definition, `Protected`, shared by the guard
and the sandbox:

- may not be written: NyPi's home (`~/.nypi`: audit log, ledger, outbox, prompts, settings, trust store, vault,
  specialists, the supervisor's binary, ...), any `.nypi` folder on any disk (in any letter case; before decision D133
  only those under the user's home), the user's own skill folders (`~/.agents/skills`, `~/.pi/agent/skills`), and the
  user's service folders on both systems (decision D99): `~/Library/LaunchAgents` and `~/.config/systemd/user`, with
  the supervisor's own plist and unit in them, so no tool plants a service that would run outside the sandbox at the
  next login (they may be read; on Linux the unit folder is made when missing, since bubblewrap keeps only what exists
  read-only); and NyPi.app (decision D103): `/Applications/NyPi.app`, `~/Applications/NyPi.app`, and the bundle the
  running `nypi` is in, whose `nypi` the supervisor runs outside every sandbox;
- may not be read either: `auth.json`, the env files, `run/` (tokens and sockets), `secrets.enc`, `secrets.key`, the
  machine keys (`hub-id.key`, `device-id.key`, and a D80 `interface-id.key` until it is forgotten), unused invite
  codes, join requests, a standby copy of the hub's state (`standby/`), a hub's state set aside (`diverged/`), and env
  files carried from the hub's machine (`env/`);
- `self.md` and the goals file change only through their versioned tools; the vault only through the `vault_*`
  tools, in process (§4.4).

**Guard.** The first thing the gate checks (`ToolGate::check`), blocking what is never acceptable: destructive `bash` patterns (`rm -rf /`,
`mkfs`, `dd of=/dev/`, fork bombs, `chmod -R 777 /`, writes to `~/.ssh`, ...), writes to what `Protected` names,
and commands that are the user's alone (`nypi trust`, `nypi supervisor`, `nypi hub`, `nypi node`, `nypi relay`,
`nypi devices`, `nypi send`, `nypi attach`, `nypi rate`, `nypi secrets`, `nypi pair`, `nypi update`), whatever path
`nypi` is run by and whatever global flags come before the subcommand (`~/.nypi/bin/nypi --mode text update`,
decision D99). A block is an error result the model reads
and an `Alert` the user sees (principle A3).

The guard and the policy read a command one way (decision D134, `inspector/shell.rs`): `shell::read` splits it as a
shell would (quotes, newlines, pipelines, subshells, `$(...)`, backticks, here-documents, wrappers such as `sudo` and
`env`, `sh -c`, git's own options and aliases) into the programs it runs, and the rules about deleting the root,
powering off, `nypi`'s own commands, and the policy's built-in risks judge those, not the text. So `/usr/bin/git -C x
push` is a push, `x=$(reboot)` powers off, and a commit message about either is neither. A command that nests too
deeply to be read is refused. It is a check of what is said plainly: a variable, or a file written first, still gets
past it, and the sandbox is what keeps files. Without a sandbox, `.nypi` and key files are found in any letter case and
through quotes.

- *Exact for tools that name a path* (decision D69). `write`, `edit`, `read`, `grep`, `find`, `ls`, and `delegate`'s
  `cwd` are resolved as the tool resolves them and then followed as the kernel does (`real_path`: component by
  component, symlinks replaced by their targets, `..` applied to the folder reached), so a dangling link, a leading
  space, or a curly apostrophe names the file it reaches. `grep` also passes over key files in a folder it searches.
- *The file tools check again where they open.* `read`, `write`, `edit`, `ls`, and `find` (the last two since decision
  D133, with a stop heard between entries, and `find` never going into a folder of keys) run in the harness's process,
  so each holds `Protected` itself, resolves its path once, and opens the resolved path: a link made meanwhile by a
  parallel `bash` call does not change which file is reached. A node on another device runs the same tools.

**Tool sandbox** (`sandbox.rs`). A shell can spell a path endlessly, so every subprocess the agent can start (`bash`,
command tools, a schedule's command condition, a stdio MCP server) goes through `Sandbox::command`, where the
operating system judges the file a call really reaches:

- *macOS*: `sandbox-exec` with a Seatbelt profile that allows everything except the writes and reads `Protected`
  forbids, and connecting to any socket in `run/`.
- *Linux* (decision D76): `bwrap` (bubblewrap), when installed and the kernel allows unprivileged namespaces (probed
  once): the system as it is, with NyPi's home, the skill folders, the protected files, and the `.nypi` folders at,
  above, and just below the working folder and in every trusted folder mounted read-only (real paths, decision D133),
  and the secrets and run folder masked. The program has a session of its own (`--new-session`), so it cannot type
  into NyPi's terminal, and `sandbox::kill_group` ends that session's group too. Bubblewrap covers only what exists
  when a command starts: a trusted folder with no `.nypi` yet gets an empty read-only one, and on Linux the guard
  also reads a command's text (`Sandbox::judges_every_path` is true for Seatbelt only). Not yet run on a real
  Linux kernel here.
- *Without a sandbox* (another system, or NyPi already inside one) the guard refuses a `bash` command that names
  NyPi's home or a `.nypi` folder beside anything that writes, and a warning says so at startup. `"sandbox": "off"`
  turns it off.
- *A clean environment* (decision D76). `Sandbox::scrub_env`, applied by `Sandbox::command` and before an external
  specialist or a stdio MCP server starts, removes the keys NyPi was started with: `AWS_SECRET_ACCESS_KEY`,
  `AWS_SESSION_TOKEN`, `GITHUB_TOKEN`, `GH_TOKEN`, `TELEGRAM_BOT_TOKEN`, `HF_TOKEN`, and every `*_API_KEY`,
  `*_SECRET_KEY`, `*_TOKEN`, and `*_SECRET` (decision D134; `NYPI_FABRIC_AUTH`, which a bridge reads, is named not to
  match), the variables the user's `models.json` and embedding endpoint name as `apiKeyEnv` (read at each start), and
  every key a provider reads (`auth::provider_env_vars` in `nypi-ai`, made from
  the one table of providers' variables, which with them names
  Bedrock's `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, and `AWS_BEARER_TOKEN_BEDROCK`; the same
  list is what `LocalHarnessHost::own_keys` keeps from a coding agent). Ordinary variables are untouched. What a subprocess should have is named:
  `sandbox.allowEnv`, a coding agent's `passEnv`, an MCP server's or command tool's `env`.
- *MCP servers* (decision D133). A stdio server runs inside the same sandbox whoever configured it: its network and its
  own files are untouched, and it writes nothing of NyPi's, reads none of its keys, and reaches none of its sockets.
  A server that starts a macOS sandbox of its own may fail there; the only way out is `"sandbox": "off"`.

**Approvals.** After the guard, a policy decides which calls need the user's yes. A match is a question, not a
refusal, so it covers routine but consequential actions: `git push`, history-discarding git commands, `sudo`,
`curl | sh`, publishing packages, acting on GitHub, killing processes, infrastructure changes, `DROP TABLE`,
installing background jobs, sending mail, copying to other machines, `rm -r` outside the working folder, and edits to
shell or SSH configuration. `approval.commands` (regexes) and `approval.tools` (globs such as `mcp__gmail__*`) add
rules; `approval.mode` is `risky` (default), `all`, or `off`. The guard also refuses `nypi acp` and `nypi mcp-bridge`
from the agent (decision D110).

- **Three stages, one gate** (decision D109). Every question, a NyPi worker's (`ToolGate::check`) and a coding
  agent's (`approve_external`, from ACP's `session/request_permission`, §4.2.4), goes through the same steps:
  1. **The guard** refuses what never runs (Layer 0), before anyone is asked; for an agent's request it judges the
     action by its ACP kind as the NyPi tool it is like (`Guard::check_external`: a command as `bash`, a change to a
     path as `write`, a read as `read`), every path and command string in it, judged where the agent runs: another
     device's home and folder, or the folder here it works in when that is not the runtime's own (decision D131), so
     its relative paths are its working directory's.
     For an agent's request, **NyPi's own policy and mode** come next (decision D140, `policy::external`), so an agent
     is asked about what a worker would be and no more. The policy reads the request as the guard does (its commands
     as `bash`, its paths as `read` or `write` by kind), with `approval.tools` matched against the agent's tool name
     and, for a lazy MCP call, the tool it calls, bare and as `mcp__<server>__<tool>` (a trusted folder's added tools
     too). Under `off` the request is answered yes at once. Under `risky` a rule that matches asks; otherwise a file
     action (`read`, `search`, `edit`, `delete`, `move`) whose paths it read, or an `execute` whose command it read,
     runs unasked, and what it cannot read (a tool on an MCP server, a `fetch`, any other kind, or a kind with no path
     or command) goes on to the reviewer with the agent's reason. Under `all` only a `read` or `search` whose paths it
     read runs unasked. A yes given here is recorded as `stage: "policy"` with the mode.
  2. **The approval reviewer** (`guardian.rs`) answers first: one tool-free call (`oneshot::complete`), bounded by
     `approval.guardian.timeoutSeconds` (20), shown the task the run was given (trusted; set when a run begins, a
     resumed one included, and cleared when it ends, decision D131), the run's last tool calls and the action itself
     (information, never instruction), all scrubbed. Its prompts are `guardian-system`,
     `guardian-policy`, and `guardian-review` in the prompt book; its model is the slot `approval.guardian.model`
     (fallback: the Planning model, then the Work model) with `approval.guardian.thinking`, read at every request.
     Only a clean JSON `{"decision","risk","reason"}` with `allow`, a risk at or under `maxAutoApproveRisk` (`low`;
     never above `medium`), and a reason lets the call run, recorded as `stage: "guardian"`, `autoApproved: true`;
     anything else (an escalation, a higher risk, an error, a timeout, a reply that is not the JSON asked for) goes to
     the user with the reviewer's reason. It never refuses on its own. On a scripted test model it is consulted only
     when a model is named for it.
     A question is one of two kinds (decision D134, `policy::Ask`): `Ask::Reviewer`, which the reviewer may answer,
     and `Ask::User`, which it is never shown. Using a credential for a host `approval.trustedCredentials` does not
     name is the user's alone, in every mode and by every road (a direct call, `on_device`, the fabric, an agent's own
     request, inside a lazy MCP call's `Arguments` too), since a request's text could talk a model round.
  3. **The user**, asked with who asks (`[nypi]`, `[agy]`), the policy's reason, the reviewer's, and the timeout.
  While a review or a question is open the run counts as waiting, not stuck (`Inspector::is_asking`).
- A request keeps the Inspector's id everywhere (decision D70): on the board, on the hub's stream, in every interface
  and channel. The Inspector takes the first answer from any of them (`Inspector::answer`) and, however the wait ends,
  closes it everywhere (`Approval::Closed`, `approval_resolved`). That is the only way a question leaves the
  shell, the hub's pump, Telegram, the terminal, or the TUI (decision D125): a run that settles does not clear them,
  since the tasks beside the conversation ask through the same approver and may still be waiting; only a user's own abort clears what a terminal or the TUI shows.
- Calls of one reply are prepared side by side (decision D73), so a call waiting for an answer holds up none of the
  others. Abort cancels the wait, and however a wait ends (an answer, the timeout, the asking run stopped) every
  interface is told it is closed. No one to ask, no answer within `approval.timeoutSeconds` (180, decision D109; the
  record says `timedOut` and a Warning is raised), or a denial: the call becomes an error result telling the model not
  to retry it unchanged, and an agent's request is answered `reject_once`.
- Credentials: `http_request` with a `cred://` handle is asked about whatever the mode, and of the user only, unless
  `approval.trustedCredentials` names that secret's scope for the request's host (§4.4).
- A call carried out elsewhere is judged for where it goes (§3.7).
- Chat's device reads are judged without asking (`Inspector::allowed_unasked`, §4.2.2).

### 3.6 Runs: retries, status, and the never-silent rule

The `Runtime` (`runtime/`) owns the agent, the session, the Inspector, compaction, and the ledger side of a run, and
emits `RuntimeEvent`s (agent events, alerts, compaction, retries). Messages are persisted at each `message_end`, so a
crash loses at most the message in flight.

**What one run is** (decision D129). A runtime holds what lasts from run to run; what one run is comes with it as a
typed `RunRequest`, given to `prompt_caused` or `run_job` and gone when the run ends: the task's id when its starter
named it, the send-back round, the task's title, workspace, goal, activation, and trace, where it works (`focus`), how
it sets its thinking level, and its origin in the ledger. The run under way (`RunState`) is what the turn hook, the
observer, and the prompt read while it runs; what a run changed of the runtime for its own sake (a trusted device
folder's skills, specialists, and settings, the request's thinking level) is put back when it ends. Nothing a run is
given is left for whichever run comes next, and there is no setter for it. The run's abort scope is begun with it and
covers its preparation (a compaction before the first request), its requests, retries, and nudges; an abort between
runs is the next job's own scope (`compact`, the user's `!command`). Its turns run on its `Driver`: NyPi's own loop on
a model, or an ACP coding agent (§4.2.4).

**A run that does not come to its end** (decision D134). The run under way is a guard (`runtime/active.rs`,
`ActiveRun`): however it goes, what it changed of the runtime is put back, and its heartbeat and stuck watch stop with
it. Its task is then `Failed` when it panicked or its caller let go of it, and stays `Running`, to be resumed, when the
hub hands over or the process stops with the run in it. A worker tells every run it took up as settled, a panic
included, so a pool task's slot is always free again, and it goes on with the next command. A task's workspace is made
only once its worker is there, and taken back (only what was written, unchanged) when the start fails. The reflections
of pool tasks and specialists are in the conversation's list, so they are harvested and waited for.

**Auto-retry** (decisions D42, D43; `nypi_ai::retry`, `retry.rs`). A reply that fails with a transient error
(overloaded, rate limits, 429/500/502/503/504/520/524, network and stream failures, Gemini's `MALFORMED_FUNCTION_CALL`
and `MALFORMED_RESPONSE`, plus the wording of NyPi's HTTP stack) is retried as Pi's `AgentSession` does: wait the
time the server asked for (`Retry-After`), else `retry.baseDelayMs * 2^(n-1)`, either capped at `retry.maxAgentDelayMs`,
drop the failed reply from the transcript (it stays in the session file), and continue, up to `retry.maxRetries`.
Quota and billing errors are never retried; a context overflow is left to compaction. One function decides
(`retry::retry_delay`, decision D126) for the runtime's `RetryState` and for `retry_assistant_call` alike, so a
one-shot call no longer retries an overflow, and nothing below it retries (§3.2). An overflow counts every prompt
token, cache reads and writes included. An abort cancels the wait; the
first reply that comes through resets the budget. Each retry is a `RuntimeEvent::Retry` (serialized as Pi's
`auto_retry_start`, `auto_retry_end`, ...), shown by every interface and recorded in the audit log. The same rules
retry chat's replies, compaction summaries (around the model call alone, as Pi's `completeSummarization`), and
one-shot calls (`oneshot.rs`: reflection, portrait, the observer), which show no notices.

**Run status** (principle B6, `status.rs`). Every `RunOutcome` carries a `RunStatus`: Done, Blocked, Failed, or
Continuing, with its text. `status::parse` reads it from the last lines of the reply (in English whatever the reply's
language; a table row is not a status line). A reply that ends normally without one is Done (decision D105): the
status is derived from the stop reason and marked `synthesized`, with no extra model turn and no warning. Only with
`enforceStatusLine` on (off by default) does such a reply get one fixed nudge (the `status-nudge` prompt) and a synthesized Done
raise a warning. A run that ended in an error, abort, or the token limit is derived the same way. The worker is asked
for a status line when it is Blocked, Failed, or Continuing; `Done:` is welcome on multi-step work and never forced.
`Blocked` is only for what the user alone can do (`worker-rules.md`, decision D146): spending money, credentials or
two-factor codes, proving identity, an action that cannot be undone, or a choice that is truly theirs. Local trouble
that can be undone or worked around is not that (uncommitted changes in the user's checkout, a refactor under way that
makes the task out of date, a stale temporary worktree or branch, an ordinary tool or build error): the worker works
around an error by another approach, and when its task no longer applies it removes a temporary worktree or branch it
made itself that holds no changes and reports what it found as `Done`, with the facts, for its principal to decide.

**Continuing needs a way back** (decision D59). A run that ends `Continuing` is over unless something brings the agent
back, so the status stands only when the run set a schedule that is still active; its task then goes to `Waiting` in
the ledger. Otherwise the runtime tells the agent its turn is over
(`status::continue_nudge`): finish now, set a schedule, or say Done, Blocked, or Failed. After `maxContinuations` (3)
such promises the run becomes a synthesized `Blocked` with an alert.

**Stuck runs** (decision D73). A run with no progress at all (no reply text, no tool call starting, ending, or writing
output; a tool repeating the same output does not count; waiting for an approval is not stuck) for `stuckMinutes` (30)
is stopped and ends `Failed`, saying why. Slow progress is the pump's stall notices (§4.8).

**Citations** (decision D27, `citations.rs`). A hook gives every executed tool result a reference, `[t7]`, numbered
across the session and put at the start of the result the model reads. The prompt asks the model to cite the results
its claims rest on, files as `path:line`, and pages by URL. After the run the harness resolves each reference to the
tool call behind it, a specialist's reference quoted in a delegation report (renamed `[analyst:t2]`), or nothing,
which is flagged as unverified; a run that used tools but cites none is flagged too. `RunOutcome.citations` goes to
the audit log, every interface's `Sources:` footer, and RPC's `agent_settled`.

### 3.7 Place: where a call is carried out

Reading a file, running a command, and editing are things a device does, so the agent does not hold those tools
itself: it holds what its place's node declares (`place.rs`, docs/devices.md). This computer is one node in each
runtime (`device::local_node`, decision D129; `nypi node` runs the same kind, `device::this_computer`): it offers the
device tools and the command tools it is given, makes each call's tool for the folder the call names
(`create_device_tools`, apart from Lucia's own `create_own_tools`), and judges it by this machine's guard for that
folder (made at most once per folder among the last 32). The runtime's own folder and any other folder here go to the
same node, so a call works the same wherever it is on this computer. Lucia's own tools (memory, schedules, goals,
delegation, the self-prompt, the vault, MCP tools) stay with the runtime.

- **Routed places** (decision D79). A runtime given the hub's devices (`RuntimeOptions::devices`, a `DeviceLookup`
  the hub's register implements) works at the focus of each run (`RunRequest::focus`, decision D129): a folder on this
  computer, or a folder on a paired device (`Focus { device, folder }`). The place holds no focus of its own: each call
  carries its run's in its `ToolContext`, and the Inspector judges it there, so chat's quick reads at the user's focus
  and a worker's task elsewhere never move each other. Its device tools also take an optional `device`, so one
  call can go to a second device (at the user's home there), and `on_device { device, tool, arguments, folder }` calls
  a tool only some device declares. The prompt's `<devices>` section lists each device with its kind, system, home,
  whether it is connected, and the tools only it has. Each tool works with a folder given per call.
- **Harnesses on the fabric** (decision D110). A node's `Report.harnesses` (the coding agents its device's own settings
  name, and whether each can start) reaches `DeviceInfo.harnesses` and the `<devices>` section; `Place::node_for`
  gives the node, the folder, and the `CallTarget` a harness for a run's focus runs at, and this computer's node hosts
  harnesses as `nypi node` does elsewhere.
- **Judged for where it goes.** The Inspector asks the place where a call would be carried out (`Place::judged`) and
  judges it with a guard and approval policy seated there, made once per target: the target folder for relative paths,
  and for a device its home and sensitive files, without following paths on this computer's disk. `on_device` is
  judged as the call it carries. One function reads where a call goes and what it carries, `Place::resolve` (decision
  D133): the judging, a routed tool, and `on_device` all take the device, the folder, the tool's trimmed name, and its
  arguments from it, so no spelling (`" bash "`) is judged as one call and carried out as another, through the fabric
  too; `approval.tools` matches the outer name and the inner one, the approval modes and the guard the inner. The node
  then applies its own rules too, and an approval question names the device.
- **A device's folder speaks for itself.** For a run focused on a device, the hub asks its node
  (`ToNode::ReadPlaceContext`) and gets `PlaceContext { context_files, trusted_settings, skills, specialists }`:
  the context files on the way down to the folder always, and the rest only where the folder is trusted on that
  device (decision D61, `nypi trust` run there). The run's prompt has that folder's context files beside the user's
  global file from the hub. From a trusted device folder (decisions D83, D91; `Runtime::apply_run`):
  - its skills join the skill index (read at the device);
  - its specialists join the roster (their experience kept under `~/.nypi/places/<device>/specialists/`) and work at
    the run's focus, on that device;
  - its `trusted_settings` apply through an allowlist: the thinking level (clamped to the model), compaction, retries,
    and tools added to the approval list. Never read from a device: the approval mode, env files, MCP servers, the
    sandbox, channels, the hub, the board, and command tools. What the run took is the run's: the hub's own values
    and roster come back when it ends (`restore_run`).
- **A focus on another folder of this computer** follows only that folder's context files; the conversation keeps
  the settings, skills, and specialists of the hub's own folder (`--standalone` in that folder loads all of it).
  The user's own `!command` runs in the focus folder, and is refused with the reason when the focus is on a device.

### 3.8 Interfaces

Every way a person talks to Lucia is an **interface** (decisions D66, D67; `nypi-cli/src/client.rs`, `conversation.rs`,
`nypi-hub/src/link.rs`): it holds a `Link`, sends what is typed as commands of the RPC protocol, and draws the
conversation's records. None holds a runtime or drives a run. The link goes to the hub's socket when the hub
runs (`Link::hub`); to a paired hub over the network when this device is paired as an interface
(`Link::paired`, §4.9); and otherwise to a hub this process runs for itself (`Link::local`: `daemon::Local`, one
thread reached over a pipe by the same `converse` code a socket connection gets). What every interface needs (asking
for approvals and passing them on, stall notices, long-run reports, resuming what was interrupted) is done once, by
the conversation's pump (§4.8).

- **Terminal**: plain `nypi`. Typed lines are messages, or steer a run under way; `/followup` queues one for after;
  Ctrl-C or `/abort` stops the run; a bare `y` or `n` answers a waiting question. Leaving the hub's conversation
  leaves her running; leaving a hub of one's own ends it after the last reflections. `nypi attach` is the same
  conversation on the hub from anywhere.
- **Full-screen UI**: `nypi --tui` (or `"tui": true`) draws the conversation, a task panel (the running task with its
  last tool calls, recent activity, the approval being asked), and an editor (ratatui, `tui/`). `app.rs` turns records
  into state without terminal I/O and `view.rs` draws it; both are tested with ratatui's test backend. Wrapping uses
  display width, so CJK text lays out correctly. It reports drafts with `typing` and shows recall as `memory_hint`.
- **Print**: `nypi -p` and `nypi send` give one message and print the result when the conversation settles: chat's
  answer when it answers alone, otherwise what the user is told after the work is reviewed. `--no-wait` returns once
  the message is taken.
- **JSON**: `nypi --json` runs one prompt in a runtime of this process and writes every `RuntimeEvent` as a line
  (`run_once.rs`, which the commands run by name also use: `nypi tasks resume` and `nypi specialists run`).
- **RPC**: `nypi rpc` (or `--mode rpc`) reads JSONL commands on stdin and writes responses and events on stdout
  (`nypi-hub/src/rpc.rs`, the stdio of the hub's protocol shell), following Pi's RPC mode command for command (prompting with `streamingBehavior`, steering,
  queues, models and thinking levels, compaction, retries, session stats and switching, the session tree, the user's
  `bash`, `export_html`; decisions D16, D48 to D53). Events are NyPi's `AgentEvent`s as JSON plus `alert`, compaction
  and retry events, `approval_request` (answered with `approval_response`), and `agent_settled` with the status,
  citations, and pulse id. While a run is active only queue, abort, state, and approval commands are taken. Toggles
  are saved to the global settings file. Not ported: extension UI requests, since NyPi loads no extensions (D4).
- **The board's page** watches and acts in a browser (§4.10), and in **NyPi.app** on a Mac (decision D103: the page in
  a window, a menu-bar item with what waits, native notifications whose buttons answer an approval or a join request
  through the board's actions, and a click that opens the page on that item); **Telegram** is a channel, not an
  interface (§4.8).

**What still runs a runtime of its own** (`needs_own_runtime` in `dispatch.rs`): `--standalone`, `--json` and `--mode`
other than `text`, a model, thinking level, tool set, or session given on the command line (`--session`,
`--no-session`, `-c`/`--continue`), and `--chat-model` or `--no-chat`. Everything else goes through the hub, here or
the one this machine is a personal node of. `--on <device> --at <folder>` works through the hub only.

**One command language** (decision D72, `nypi-hub/src/protocol.rs`). A command record becomes a typed `HubCommand`
once, where it arrives, and one protocol shell handles it (`nypi-hub/src/shell/`, decision D123), whatever runs
behind it: parsing a line and the response envelope (`data` only when there is some), the approvals waiting on the
user (shown and resolved under the Inspector's id), alerts and memory hints, drafts (`typing`, published as the
thread's front end), what is answered at once whatever runs (join answers, `/abort` and `/stop`, `/task`, and `/quit`,
decision D136), the commands that run beside the loop and what a slash or `!` command came to, what
reflections said, and the queue of prompts that are not the user's words. What differs is behind a `Planes` trait with
two kinds: the worker alone (`worker_only.rs`: between runs the runtime is the shell's; a job or the user's `bash`
owns it while it runs and hands it back, and the commands a run cannot take are refused in the run's words) and chat,
the Principal, and the workers (`three_planes.rs`: nothing waits, the runtime's commands and `bash` run on the worker
once it is idle, each where its sender's focus is); each says what stopping means to it, what works, and what a prompt
woke, and nothing else of those commands. Every `alert` record is made by `alert_record` and carries `at` (a
reader takes a missing one as empty), and a report held for review is let go at its verdict, whichever it is. One
test sends both kinds the shell's commands and requires the same answers. The runtime's own commands (models, thinking levels,
compaction, the session tree, statistics, export, queue modes) are one `RuntimeCommand::run`. What an interface says
beyond Pi's records is in `nypi-hub-proto` (decision D79): the `attach` line with its `AmbientFocus` (and, since
decision D122, `follows: false` for a connection that only speaks, the board's: it gets no records and no approvals
back and is not counted as somebody reading), a `focus` line that changes it, the greeting `daemon_hello` (agent, model, focus, session, busy, clients, open tasks as
`TaskSummary`), and the records a module adds (`"module": "chat"` or `"worker"`, `chat_settled`, `task_started`,
`user_said`, `task_reviewed`, `activation_queued`).

**Typed records** (decision D128). Every record the hub sends is a `nypi_hub_proto::Record`: the protocol's own
(`FromHub`: the greeting `daemon_hello` as `Hello`, `hub_refused` (an older hub's `daemon_refused` still reads),
`daemon_lagged`, `focused`, `peers_checked`, `admin_result`, `response` in Pi's envelope with `data` only when there
is some, `user_said`, `sourced_prompt`, `approval_request`, `approval_resolved`, `alert`, `memory_hint`, `reflection`,
`compaction_start`, `compaction_end`, `agent_settled` and `task_report` as `Settled`, `task_started`, `task_reviewed`,
`chat_settled`, `chat_cancelled`, `chat_failed`, `activation_queued`, `activation_finished`, `join_request`,
`join_resolved`), a run's own event as the run said it (`Event`, typed by the reader: the hub and the program read
it as `RunEvent`, the agent's event or a retry notice; a phone may read plain JSON), or one this version does not
know (`Unknown`, kept, never an error), with `module`, `lane`, and `trace_id` beside the record's own fields. A reader that does
not type a run's events reads them as `PlainEvent`, an object whose `type` is none of the protocol's own, so a
protocol record it cannot parse is still `Unknown`, never taken for a run's event (decision D132). The JSON on the wire
is what it always was, a record without a trace included. The shell builds records typed (`shell/records.rs`), the pump, the jobs, and the Telegram
channel match on them in the process, and each is serialized once, where it leaves for an interface
(`records::Outgoing`, whose line is made at most once however many read it). `link.rs` reads each line once into the same
types and says NyPi's own lines as `ToHub`. Nothing is turned into JSON and read back on the way (decision D150): a
prompt's `response` says how it was taken as a `Taken` (the `Disposition`, a handled prompt's output, the activation
a prompt handed to the Principal began), made typed by whoever answers, and an activation's end is made from the
Principal's decision field by field (`shell/records.rs`, `activation_finished`), the rest of the journal's entry
beside it, so the record an exchange ends on cannot fail to be made. A connection that only speaks is not subscribed
to the records at all.

**Whose a record is** (decision D136, `nypi-hub-proto/src/exchange.rs`). Several things go on in one conversation: what
each interface and channel asked, schedules, reviews, and the pool's tasks. The response to a command names the trace
its work carries, the one the planes log (§4.12), and so does every record of that work: `chat_settled`, `chat_failed`,
chat's own steps and retries, `activation_queued`, `activation_finished`, `task_started`, `agent_settled`,
`task_reviewed`, `task_report`, and a lane's events. One `ExchangeTracker` reads them for everybody who waits: the pump
(what a channel asked is the channel's to tell), Telegram (which chat a reply goes to, what `/stop` stops), the
terminals' `Conversation`, and `nypi send`. It says which exchanges a record is of and which are over with it. An
exchange is over when chat replied and handed nothing on, or when the Principal decided, every task of its trace
settled (and was reviewed or reported, where it is), and chat has nothing of it left to tell: `words` on
`chat_settled`, `task_reviewed`, and `activation_finished`, worked out under chat's one lock as the record is sent.
`activation_finished` also names the tasks at work of its trace (`tasks_working`, since it can come before a new task's
start does) and the trace a request went on in when it joined another activation (`joined_trace`). A message that joins
an answer under way shares its trace. Records with no trace (the worker alone, whose one run is whoever asked last; a
hub of before D136) are taken in order, and never for an exchange that has one. Records missed (`daemon_lagged`) give up
what was followed rather than wait for what may have come. The pool's tasks at work are its lanes, in the greeting
(`Hello::lanes`) and from their records; `Hello::busy` is the conversation's own run or any of them.

**One conversation state for both terminals** (decision D128, `nypi-cli/src/conversation.rs`). The line-based
terminal and the full-screen UI read the records through one `Conversation`: what was asked here and what the pool
works on (an `ExchangeTracker`), the conversation's own run, the
questions waiting here, whose words a record carries (one's own and a prompt nobody typed are not shown again), and
what a typed line asks (`typed`: `/approve [id] [why]`, `/deny`, `/abort`, `/followup`, `/admit`, `/refuse`, and a
bare `y` or `n`; in the full-screen editor any line that is not a command answers the question that waits). Join
requests are shown as they come (`join_request`) and their end said (`join_resolved`); `/admit` or `/refuse` with no
code answers the oldest one waiting (decision D132). One's own prompts are recognised by their trimmed text, at most
32 kept, an echo dropping every older one and a refused prompt taken off, so a prompt the hub never echoes holds
nothing up. The prompt is shown once nothing sent from here waits for its reply and no run of the conversation's own
is drawn (`ready`); a task of the pool, which may work for hours, does not withhold it. Ctrl-C and `/abort` stop
whatever works, the pool's tasks included, and Ctrl-C leaves only when there is nothing to stop (`idle`). The full-screen
UI's panel and `/task` show every task of the pool with what it does, also those that began before it attached
(decision D136). A join answer is the hub's at once even while a run holds the conversation, and a task of the pool says
its answer when nobody reviews it. `nypi send` prints what is of its own message only: what chat says on the way and
its task's steps on stderr, the reply, what chat tells of the work, or the report on stdout. Every way of reaching the conversation goes the same road (`Link::reach`): the hub's socket
when it runs here, else the hub this machine is a personal node of; `nypi send`, `nypi attach` (which opens the
full-screen UI when `--tui` or `"tui": true` asks), and `--on` take it like plain `nypi`. The settings a command
reads with their env files are `settings_with_keys`, one place.

## 4. Hub and cognitive architecture

The hub (`nypi-hub`) is the one place Lucia runs: it holds her conversation, carries out the work nobody asked for in
it, runs her channels, and tells the user what nobody was there to see. With a chat model set, the conversation is
three planes that do not share a role (decision D84): chat speaks, the Principal decides, the task pool's workers
act.

```
 interfaces (terminal, TUI, board, paired devices)       channels (Telegram, inbound webhook)
                    |  commands + ambient focus                      |  Port
                    v                                                v
 +-------------------------------- hub: the one conversation (PrimaryStream) ----------------------------+
 |  chat (fast model) --[[PRINCIPAL]]-----> Principal (strongest model) --start/steer/review--> task pool  |
 |    ^  reads stores, tasks, devices         |  stores: vault, goals, memory,        workers (runtimes)  |
 |    +----------- stimulate_chat ------------+  assets, schedules                     observer (Thinking) |
 |                                                                                                        |
 |  pulse bus  .  Inspector  .  ledger  .  scheduler  .  watchdog  .  jobs  .  pump  .  register of nodes  |
 +--------------------------------------------------------------------------------------------------------+
                    |  Call / FromNode                                   |  reports, in process
                    v                                                    v
          nodes (this computer, paired devices)                  board (hosted by the hub)
```

### 4.1 Pulses and schedules

All data and control flow between Lucia's modules goes through **pulses**: typed, causation-linked messages on one
bus (`pulse.rs`).

```rust
enum PulseSource { UserInput{channel}, UserTyping{channel}, Timer{schedule}, Condition{condition},
                   TaskEvent{task}, Dmn, Module{module} }
struct Pulse { id, thread: Option<String>, source, priority, at, causation: Option<PulseId>, payload }
```

- **One bus per hub** (decision D67, part 3). Each thread works through a handle scoped to it (`PulseBus::scoped`):
  what it publishes carries the thread's name, and its subscribers hear that thread's pulses only. The hub uses the
  root handle: what it publishes (a timer firing) belongs to no thread, and it hears every pulse. One sequence numbers
  them all, so a run names the hub's pulse that caused it across threads. A runtime ends its scope when dropped
  (`ThreadEnd`), and modules listening there stop.
- **IDs and priority.** IDs are `<random bus prefix>-<seq>`, unique across processes sharing the audit log. Priority
  follows from the source and cannot be chosen: user input and typing are `user`, a review run by hand where no
  Principal is (`Dmn`) is `background`, the rest `normal`.
- **Taps** see each pulse synchronously, in publish order, before any subscriber; the Inspector is the tap that writes
  it to the audit log (decision D17). **Subscribers** get their own inbox filtered by `PulseKind`, delivered highest
  priority first, FIFO within one. A full inbox (1,024) drops the oldest pulse of the lowest priority and counts it;
  user pulses are never dropped.
- **Kinds**: `userMessage` (delivery `prompt`, `steer`, or `followUp`), `delegated`, `reply`, `toolStarted`,
  `toolFinished`, `runSettled` (with status and answer), `alert`, `memoryValve`, `typing`, `memoryHint`,
  `triggered`, `turnCompleted`. Every run pulse's `causation` is the pulse that started the run. (`thought` and
  `reported`, which nothing listened to or nothing sends any more, were retired in decision D129; the audit log keeps
  older ones as written.)
- **Typing**: the TUI publishes `typing` when the user pauses 250 ms with a changed draft, and RPC clients send
  `{"type": "typing", "text": ...}`. The audit log records only the draft's length.
- **Tracing**: `nypi trace` lists recent pulses; `nypi trace <id>` prints the causal chain from the root, the pulses it
  caused, and the audit records written while it was the cause (`read_model/pulses.rs`, principle A4). Given a chat
  turn, an activation, or a task (`c-…`, `a-…`, `t-…`), it prints the causal trace through the planes that one is in,
  as the board and `inspect_system` read it (§4.12).

**Timers and conditions** (decision D36; `schedule.rs`, `nypi-hub/src/scheduler.rs`). Schedules live in
`~/.nypi/schedules/schedules.jsonl` (append-only, harness-written). A trigger is a time (`at`, `every`, `daily` with
optional weekdays, local time) or a condition (`fileChanged`: size and modification time; `command`: exit status and
a hash of the output, checked every few minutes, firing on success or on change). A condition records its first
observation without firing and fires once unless `repeat`; times missed while nothing ran fire once, late. A local
time the clock skips when it is set forward is the first instant after the gap, and when a schedule is due is read in
one place (`Schedule::due_at`), so what is shown of an overdue one is what the scheduler does (decision D136). The action
is `notify` (a notice) or `prompt` (work for the conversation, at the folder and device the schedule was set at; a
command condition set at a device is run on that device and left alone while it is away).

- The scheduler is a module of the hub: the hub or a terminal's own hub checks every 30 s behind a round lock
  (`run/scheduler.lock`), publishes `triggered` (source `timer` or `condition`), and records the firing before acting
  on it, so a crash can drop a firing but never repeat one. `nypi schedule tick` does one round for launchd or cron.
- The agent sets schedules with the `schedule` tool; a command condition passes the guard and approval policy as the
  `bash` call it will become. The tool steers toward the cheapest form (decision D41): text to wait for belongs in a
  command condition that tests for it, and a prompt on a trigger that can fire often gets a note that each firing is
  a model run. A schedule may carry the `goal` it serves (§4.6).
- A fired prompt is a sourced prompt, never the user's words: with chat in front it is the Principal's `P1`
  activation (§4.2.3), otherwise a task of its own under origin `timer`. The words around it are the prompt
  `scheduled-task`. That one started is a notice only without chat in front: with it, chat says what comes of it
  (decisions D85, D136).

**Round locks** (decision D83, `nypi_vault::round_lock`). Two hubs can run at once (a terminal with a session of its own beside
the hub), so the scheduler's and the watchdog's rounds each take a `RoundLock`: a POSIX record lock (`fcntl`), which
belongs to the process and is never inherited by a forked child, with the process noting its own held locks. A round
that finds the lock taken skips. The Principal that runs the Global Duty Review's clocks keeps one for its life
(`run/review.lock`, §4.2.6), so the two hubs never both review. Never `flock`, which a child forked during a round
keeps until it execs.

### 4.2 The hub and its three planes

#### 4.2.1 One conversation

The hub holds a single conversation, `PrimaryStream` (`daemon/primary.rs`, decision D79): one runtime opened when the
hub starts and held as long as it runs, its session in `~/.nypi/sessions/primary/`. Every interface attaches to it,
whichever folder or device it was opened at, and every record reaches every interface.

- **Ambient focus.** What an interface brings is where its user is, `AmbientFocus { device, cwd }`
  (`nypi-hub-proto`): the `attach` line names it (without one, the hub's own folder), the greeting repeats it, a
  `focus` line changes it, and the hub puts it on every command that asks for work (`prompt`, `steer`, `follow_up`,
  `bash`). A folder that does not exist, a device that is not connected, and a connection that says it is a node are
  refused. An interface that attaches with `follows: false` (decision D122, the board's one connection for what the
  user says on it) is heard like any, but nothing of the conversation comes back on it but the answers to its own
  lines, and it does not count as an interface attached: what nobody reads still goes through the outbox. The run works at the focus of the message that started it (§3.7), and the task's ledger record says where,
  so a resume or a fired schedule goes back there.
- **Threads.** A `Thread` (`daemon/threads.rs`) is one runtime put to work with its record stream and command stream,
  in one of three roles: the conversation (`Role::Conversation`), the one thread of a terminal's own hub
  (`Role::Local`), or a job nobody is talking to (`Role::Job`, §4.7). Every thread runs the protocol shell; behind it
  a conversation or local thread has the three planes when a known chat model is set, and the worker alone
  otherwise; a job always has the worker alone.
- **What else is going on.** `<active_tasks>` (`active_tasks.rs`) lists, from the ledger, what is worked on besides
  this run (a task beside it, a job a schedule started, a run in another program) with where each works, what it waits
  on, and its workspace, and what ended in the last six hours: eight lines at most.
- **Sourced prompts.** A prompt that is not the user's own words is a `prompt` command with a `source` (a pulse source)
  and an `origin`; one claiming to be the user is refused. It waits behind what runs and never steers the user's run.
- **Resuming.** The conversation resumes, when it opens, the tasks its session's last process left (through the
  worker when chat is in front).

#### 4.2.2 Chat: the only voice

Chat (`chat/`, prompts `prompts/chat.md` and `prompts/chat-lookup.md`) is the only module that speaks to the
user, live and, when nobody is attached, through the outbox and channels. It runs on `chat.model` (thinking
`chat.thinking`, default off), reads everything, and changes nothing.

- **Two stages** (decision D114). A user's message is answered first at once: the agent that replies has no tools
  at all, memories are recalled by words only (`MemoryValve::consider_now`: the local index and a draft's kept
  vector, never an embedding call; the recalls are counted afterwards, off the reply's path, as one write,
  decision D120), and the reply streams as it is written. While the user types, the model client opens its
  connection to the servers it used lately (`nypi_ai::warm`, from a `typing` command, which the board's message box
  sends on a pause through the `typing` action), so the reply does not wait for a TLS handshake (D120). Its last line may carry a marker, which
  code takes off before anything is shown, logged, or sent to the board or the Principal (`MarkerFilter` and
  `conversation_slice`: ordinary prose goes out in the piece it came in; only an ending that may still become a
  marker, a line break or `[[PRIN`, waits for the next piece). Stage 1's own private history keeps only a Principal
  handoff's trailing `[[PRINCIPAL]]` / `[[INTERRUPT]]` marker (and strips any tool calls or results) so past handoffs
  remain positive examples for the model instead of teaching it to omit markers: none (the answer is complete),
  `[[LOOKUP]]` (a read-only lookup follows as a second reply), or
  `[[PRINCIPAL]]` / `[[INTERRUPT]]` (the request goes to the Principal, `normal` or `interrupt`). A marker that is
  not on the reply's end is text. The lookup runs right after the reply, unless the user said something meanwhile,
  on an agent of its own (`chat.lookupModel` and `chat.lookupThinking`, chat's model and level without them, followed
  live, decision D106), with every read side by side (`ExecutionMode::Parallel`; the read-only wrappers are parallel
  even around the memory tool) and a cache-stable charter of its own; it is opened with the conversation, the current
  `<runtime_status>`, and what chat already said, and its answer streams as a second bubble. Only that answer joins
  chat's history, appended to the reply it follows, so the history stays one reply per message, in strict turns for
  every provider, with no tool call or result in it. A lookup that ends `[[PRINCIPAL]]` hands the request up with
  what it read; one that fails hands it up as it was said and says so (`chat_failed`, delegated). A user's message
  stops a lookup under way for good: what it had shown is taken back (`chat_cancelled`), and the new message is
  answered instead.
- **Its tools** (the lookup's). NyPi's own state (`observe.rs`, decision D114): `inspect_task` (without `task_id` the
  pool with each running command and its latest output, the ledger's ten newest tasks, the Principal's stack, and its
  five newest decisions; with one, a task's `summary`, `report`, `findings`, `evidence` manifest, or `steps`) and
  `inspect_system` (`activation`: the Principal's stack, recent activations and decisions, or one activation step by
  step; `health`: approvals waiting, recent alerts, tasks stalled, blocked, or failed, notices not yet seen, the idle
  passes' budget, and the audit log's retries, errors, approval reviews, and fabric calls; `economics`: tokens by
  cache use, cost, and chat's time to first reply, by plane and model; `traces`: recent requests through the planes,
  or one; `config`: every model slot and thinking level, the prompts the user changed, devices and their coding
  agents, schedules, and where tasks go). They read only what the planes keep, off the async threads, cut at 6,000
  characters and scrubbed through the `LiveScrubber`. Health, economics, and traces are the read model's (§4.12): the
  same counts and traces the board shows, read through the `ReadCache` the conversation holds. The read-only wrappers of the stores (`introspect.rs`, decision
  D82): `vault_search`, `vault_list`, `vault_read` (cut to 2,000 characters), `memory` (`recall` only),
  `asset_manage` (`list`, `get`, `expiring_within_days`), `schedule` (`list`), `goals` (`list`); a search here waits
  for its query's embedding at most 800 ms before it ranks by words. Each wrapper's `action` enum lists only what
  reads, and the wrapper refuses anything else again. The device reads `read`, `grep`, `find`, and `ls` go through
  the conversation's `Place` at the user's focus, which each call carries in its context (decision D129;
  `Runtime::device_read_tools` makes them whether or not the worker has them).
  `web_fetch` (decision D105) reads one public page or API for a quick lookup (weather, documentation, package
  data): GET over `https://` only, no credentials in the URL, every address the host resolves to public unicast
  (loopback, private, link-local and cloud metadata, carrier-grade NAT, documentation, multicast, and reserved
  ranges refused, IPv6 too, a mapped IPv4 judged by its IPv4; when a local TUN proxy returns a `198.18.0.0/15`
  Fake-IP for a domain name, public DNS-over-HTTPS first confirms its real A/AAAA records are public unicast), the
  checked addresses pinned for the connection so the name cannot be resolved again in between (the tool's one client
  has `PublicOnlyResolver` as its only DNS, asked for every new connection, and an address written in a URL is judged
  before each request; decision D134), no system proxy, at
  most three redirects each checked again, no cookies or auth, 3.5 s and 6,000 characters in chat (15 s and 24,000
  for a worker), at most 256 KB read, HTML reduced to text (`html.rs`; a script or style the cut left open is dropped),
  and the result scrubbed. In chat it never waits on an approval: a call the policy would ask about is refused at once.
  There is no tool upward: the marker is the way.
- **Device reads never wait.** A read is judged before it runs and never asked about (`Inspector::allowed_unasked`):
  the guard refuses a key file as for any agent, and a read the policy would put to the user is refused at once, as
  a refusal of its own kind (`inspector::Unasked::NeedsApproval`: "Reading this path requires approval; escalate to
  the Principal ..."). It is stopped after 1.5 s (its cancellation token tells a node to stop there too, and the
  model is told to say so and end with `[[PRINCIPAL]]` for a background scan) and shows at most 4,000 characters. A
  read or a `web_fetch` that ran over says so as a fact beside its words (`ToolOutput::timed_out`), which chat's turn
  log keeps as `timedOut`; neither that nor the refusal is told by matching what a result says (decision D150). A
  relative path starts at the user's focus: the call is
  carried out and judged there, its arguments as the model wrote them. The lookup's agent has no gate but the
  Inspector as its observer (decision D131): what every read returns is scrubbed before the lookup's model, the
  board's flight, or what goes up to the Principal sees it.
- **The user comes first** (decision D82). A message that arrives while chat answers is steered into that turn;
  messages that arrive together are one turn; a turn's end takes a message that came too late for it as the next turn,
  at the focus it was said from (decision D131). An abort of the first reply or of a stimulus being phrased ends that
  turn as stopped: nothing of the partial reply stays in chat's history (a plain note stands for the stopped reply),
  interfaces take back what they showed, and a stopped stimulus is not phrased again.
  A turn's abort scope is begun with the turn, under the lock that says it is under way (`Live`, decision D134), so a
  stop that comes before its first request is kept and no request is made; an abort also stops what was said before it
  and not taken up yet. `/new` and a resume reach chat as `ChatInput::Reset` with the session's id: chat's history and
  the session it belongs to change together, so what was said in one session is only ever written to its own
  `chat/<session>.json`; a lookup ends there, and a stimulus is phrased again in the new one.
  A message that arrives while chat phrases a stimulus (a turn the user does not see yet) stops that turn, is
  answered, and the stopped one runs again after. What chat is doing is one state behind one lock (`chat/state.rs`,
  decision D129): idle, answering (a message joins), a lookup promised or running (a message or an abort stops it),
  or phrasing a stimulus (a message or an abort stops it), with where the user was; a message, an abort, and a turn ending read
  and change it together, so they always agree.
- **What ran without the Principal.** What the conversation's own worker ran (a schedule's prompt, a resume) and a
  task settled with no review reach chat's context as a note of the result the user saw, handed over when the run
  settles (decision D129). A note the harness puts into chat's history (this one, or a stimulus to tell) opens with a
  line the harness writes, `[internal note: not the user speaking]` (`chat/history.rs`, decision D150). That line
  alone tells a note from the user's words when the conversation is handed up, whatever the `chat-stimulus` prompt,
  which the user may edit, says after it; a history an older version kept has the line put on its notes as it is read.
- **The hand-over follows the reply.** A request chat hands up goes to the Principal once the reply is out, as
  `Trigger::UserSignal` with the user's own words (`user_text`; its `topic` is their first 80 characters, made by the
  harness, decision D114: chat drafts nothing), the conversation as it then stands (the last twelve messages verbatim,
  each cut past 4,000 characters and all past 12,000, oldest first; harness notes and `SKIP` replies left out), a
  digest of what the lookup read (each result cut to 600 characters), and the focus. If the chat model fails, the
  user's message goes up as a signal of its own. `chat_settled` says `working` when this reply promised a lookup or
  handed something to the Principal, whatever else the pool works on (decision D136), and `chat_failed` when the failed
  turn handed the message up; it says `lookup` too when what follows is a lookup (decision D132).
- **Chat phrases, in its own voice.** A stimulus from the Principal is a turn that opens with a harness note: the
  harness's line, then the `chat-stimulus` prompt, `[The Principal asks you to tell the user something (...)]` with
  the headline, every fact to keep, the question to ask. Chat tells it briefly, outcome first, keeping the decisive facts, or replies `SKIP` when the conversation
  already said it all. `[tN]` citations are taken out of what chat is shown (they are for the Principal's review of a
  worker's report, decision D87, which is unchanged); the report and its evidence open beneath the bubble instead
  (decision D114). Its events are held only while the reply could still be `SKIP` (nothing but spaces
  and punctuation yet, or a short beginning of the word, `may_be_skip`); the first piece that cannot be sends what was
  held and streams the rest as it comes, so a `SKIP` shows nothing and a report reads as it is written (decision
  D101). A user's message stops the turn; a reply that had begun to show is then taken back with `chat_cancelled`
  (the TUI removes its bubble, Telegram deletes its message, the board drops the flight) and phrased again after the
  user is answered. A stimulus turn is marked on its `chat_settled` record and is told as a notice to a user who is not
  there.
- **A stimulus is told, or waits** (decision D133, `chat/stimuli.rs`). It is written to `chat/stimuli.json`, scrubbed
  and owner-only, before it waits in memory, and taken out once the user was told, chat answered `SKIP`, or the user
  stopped it; a hub that stops, crashes, or moves in between tells it at its next start: again at worst, never lost. A
  phrasing that fails or says nothing, and a `SKIP` of what the user has to hear (a question, or an unreviewed task's
  answer), is told in the Principal's own words, as a reply like any other, with a warning when the model failed. One
  that ends with no words settles with an empty reply, so `nypi send` and Telegram do not wait for one that never
  comes. A thread that ends closes chat (`ChatHandle::close`), which leaves what was not told on disk.
- **History.** Chat's side of the conversation is kept in `~/.nypi/chat/<worker session>.json`, written whole after
  every turn (bounded by `chat.historyMessages`, 80) and read when the conversation opens again (decision D75). Past
  the bound it is cut at once to two thirds of it, at a user message (decision D113): the start then stays the same
  for the next third, so the provider's cache of the history holds instead of the first message moving every turn. A
  reply that failed is never kept (decision D104): an answer's is replaced by a plain note that the message went to
  the Principal, and a stimulus's turn is taken back whole, so no errored reply is sent to the model again.
- **Prompt** (decisions D89, D114). Chat is one person to the user and names no internal part; it answers what it
  can at once, promises a lookup for what only needs reading, and hands everything else up with `[[PRINCIPAL]]`
  rather than ask what a background check can answer; `[[INTERRUPT]]` is only for stop, cancel, or a change of
  direction. Its system
  prompt is `chat.md`, `<self>`, and `<portrait>` only, the same from turn to turn (decision D113). What changes rides
  on each turn's message (the user's, or the Principal's note) as a last block, `<runtime_status>`: the date, `## Where`,
  `<devices>`, `## Tasks`, `## Principal`, and, when there are any, the approvals waiting for the user and the last
  hour's warnings and errors (decision D114), as they stood then; the conversation handed to the Principal reads only
  a message's first block, so neither the status nor recalled memories go up. The memory valve and portrait apply to
  its turns as to the worker's.
- **Log.** `chat/turns.jsonl`: one record per turn (`origin` `userSay`, `chatLookup` with the `parentTurnId` of the
  reply it follows, or `principalStimulus`; `ttftMs`, the time to the first character shown; focus, the user's text
  or the stimulus, memories recalled, thinking, every tool call with arguments, time, excerpt, and whether it timed
  out, the signals with their activation ids, the reply, whether it was skipped, tokens, cost), scrubbed of secrets.
  Since decision D107 a record also says how its model calls were spent: the model, the turn's time, and the tokens as
  the provider bills them (`inputTokens` not read from its cache, `cacheReadTokens`, `cacheWriteTokens`,
  `outputTokens`); older records read with these at zero. Since decision D121 a record names its causal trace
  (`traceId`, §4.12): a user's turn its own id, a lookup its turn's, a stimulus turn the one its stimulus names.

#### 4.2.3 The Principal: the one who decides

The Principal (`principal/`, prompt `prompts/principal.md`) is one per conversation, with the Inspector's gate and
observer around its calls. It never speaks to the user. Its activations run on a coding agent over ACP (`agy` by
default) or in NyPi's own loop on `principal.model` (the worker's by default), at `principal.thinking` (`high`) either
way; everything below holds for both.

- **What it runs on** (decision D137, `fallback.rs`). `principal.runner` is a coding agent's name (`agy`, or one under
  `tasks.acpAgents`), `native` for NyPi's own loop, or `auto` for what `tasks.defaultRunner` names (`agy` when that is
  `auto` too; `PrincipalSettings::runner_for`). It is read at the start of every activation, so a change needs no
  restart. `principal.acpModel` names the agent's own model (without one, what the agent chooses), and
  `principal.thinking` becomes the nearest level it offers; what it does not offer is said once as an alert. Both are
  set as a task's session is (`acp_worker/session.rs`, decision D139, below under *Who carries a task out*); the
  Principal reads only its own two, never a coding agent's `tasks.<agent>.model` or `thinking`, and the board names the
  agent's model from `principal.acpModel` alone (`settings::principal`).
  `principal.model` is NyPi's alone: the model of its own loop, and so of the fallback. A conversation any of whose
  planes is a scripted test model never starts a real agent; a test gives the Principal a connection of its own
  (`RuntimeOptions::principal_acp`).
- **One warm program, a session for each activation** (`acp.rs`). This computer's node starts the agent as it does a
  task's (the agent's own settings, NyPi's sandbox, NyPi's keys taken out), in an empty temporary folder. The program
  is kept between activations and let go when it fails or the runner is turned to `native`; one found ended is started
  again. Each activation opens its own session and closes it at its end, so nothing of one is in another's context;
  what the program sends is sorted by `sessionId` alone. A suspended activation keeps its session while the user's
  runs in another, and goes on in it. The first prompt is `principal-acp-opening`: the charter (the whole system
  prompt), how the tools are reached, and the activation. The transcript, the steps on the board, the story, and the
  journal are the same as the loop's, the model named `agent/model`.
- **The bridge to its tools.** A session is given one MCP server (`nypi_node::FabricEndpoint`: the loopback only, a
  random bearer token, a server name nobody can guess), over HTTP or, for an agent whose `mcpTransport` is `stdio`,
  through `nypi mcp-bridge`. It lists the Principal's tools and nothing else. A call is carried out in the hub by
  `AgentConfig::carry_out` (§3.3), one at a time, and only while a turn of that session is under way; the question a
  call waits on is withdrawn when the turn ends. What was called is taken from these calls, never from what the agent
  says of them. A call that ends the activation gives the agent 20 seconds for its closing words; an agent that says
  and calls nothing for five minutes counts as failed.
- **Nothing but its tools** (decision D84, `lockdown.rs`). The client offers no files and no terminal. Of the agent's
  permission questions only those for a tool of the session's own server are answered yes, for that call alone
  (`allow_once`, never "always"), and only while a turn runs; every other is answered no at once, without asking
  anybody. A tool of the agent's own that ran without asking, or in spite of a no, is found in what the agent reports,
  and its turn is stopped as a failure. A call is the session's own by its name (`mcp_<server>_<tool>`,
  `mcp__<server>__<tool>`) or, for an agent that loads MCP tools lazily (agy 1.5.26, decision D140), by what its wrapper
  `call_mcp_tool` names (`ServerName` and `ToolName` in any case or separator, under `rawInput` or `arguments`): the
  session's server exactly and one of the tools it lists; a wrapper naming another server (one of the user's own in the
  agent's settings), another tool, or both unclearly is the agent's own. Such an agent reads a tool's schema from a file
  of its own before it calls it, unasked: a call of kind `read` whose every path, in its input and its `locations`, is
  `.../mcp/<server>/<tool>.json` for the session's server and a listed tool, with no `..`, is let run, asked or not;
  any other read is the agent's own. Each call is judged as it stands after every report of it: what a later update
  leaves out (agy repeats the name and drops the input when a call completes) stands as it was said, and a name, kind,
  input, or path it says anew is judged again. A wrapper announced before it names its target is not timed, and is
  the agent's own if it ends without naming one.
- **When the agent fails** (`principal.fallbackToNative`, default true). An agent that cannot start, sign in, or open
  a session, that errs or falls silent, that breaks the lockdown, or that ends its turn without a word on something
  left undone, gives the activation to NyPi's own loop on `principal.model`, and it stays there. One that had changed
  nothing starts over, with all it was asked. One that had acted goes on from its transcript, every call with its
  result, after `principal-handover`, which says what was done stands, so nothing is done twice. One whose last call
  had ended the activation is finished. The agent is then left alone for `principal.fallbackCooldownSeconds` (300),
  doubled with each failure in a row up to an hour (0 tries it every time), so an outage costs one activation its wait
  and not each; the activations it held suspended go to the loop too. The user is told once when an outage begins and
  once when it is over. With the fallback off the activation fails as one whose model failed does (below), and the
  agent is tried again at the next. The audit log has `acpSession`, `acpFailed`, and `acpRecovered` for `principal`, with
  the activation and its trace where there is one, and `inspect_system`'s `health` says what it runs on and how the
  agent is doing.
- **Its tools.** The stores' (`vault_*`, `goals`, `memory`, `asset_manage`, `schedule`); the pool's (`start_task`,
  `steer_task { task_id?, message, when: now | after, interrupt_current_tool? }` (with `interrupt_current_tool` only
  the command the worker is in is stopped, and it reads the steer on its next turn; decision D104), `cancel_task`,
  `task_status` (a running call shows how long it has run and its latest output lines, `\r`-redrawn lines taken at
  their last state and scrubbed),
  `continue_task { task_id, critique }`); `inspect_task_evidence`; `conclude_activation`; and
  `stimulate_chat { kind: result | question | update | alert, headline, must_convey, ask_user?, vault_ref?,
  artifacts?, choices?, done? }`, its one way to the user. No shell, no device tool, no `http_request`, no MCP server.
- **What chat is asked to say carries what can be opened** (decision D114). A `Stimulus` names the ledger tasks
  (`t-...`, never the pool's keys) it tells of in `task_ids`, filled in by the harness from the tasks the activation
  reviewed, started, or sent back (and, for a direct delivery or a review that failed twice, the tasks delivered),
  and the notes, files, and links the Principal attached (`artifacts`, each `{ kind: vault | file | url, label,
  target }`, beside `vault_ref`). `must_convey` holds plain takeaways for the user; the board shows the tasks'
  reports and evidence beneath chat's bubble. A direct delivery names its `report.md` as `vault_ref` and no longer
  adds a line pointing at `nypi tasks show`. A stimulus also names the causal trace it tells of (`trace_id`), and a
  direct task's answer says it is one (`direct`: the id its delivery's line in the decision journal is under), so
  the read model links it to its task by ids (decision D121).
- **Decisions the user picks** (decision D144). When the user has to decide between a few clear answers (apply a
  finished draft or branch, plan A or plan B, not now), `stimulate_chat` gives them as `choices`: two to four
  `{ label, reply, description?, recommended? }`, made tidy by `DecisionChoice::from_args` (trimmed, unlabelled and
  repeated labels dropped, the reply the label when none was given, one recommendation at most, four at most; one
  alone is refused as no choice). A stimulus with choices is always told (`must_be_told`). Chat's note lists them
  under the question (`chat-stimulus`'s `{{ask}}`, so a saved version of the prompt keeps its placeholders), with the
  rule that its words must stand alone: the board draws the choices as cards beneath the reply, but the terminal and
  Telegram show only the words, so chat names each choice by its label and never says to click, tap, or use a button;
  the plain fallback (`stimulus_text`) lists them too. The record carries them (`Stimulus.choices`, in
  `chat/turns.jsonl`, and `StimulusView.choices` on the board, left out when there are none). A choice picked is only
  the user's message (`reply`): it reaches chat like anything typed, and nothing else records the pick.
- **What runs on what** (decision D144, `runtime::RunsOn`). A runtime sets what each run is carried out on when its
  model and level are fixed: NyPi's own loop as `provider/model, thinking <level>`, an ACP agent as `agy/<model>` once
  its session named the model (the agent's name before that). The worker's handle and the task pool read the same
  cell, so `TaskPool::describe` (chat's `## Tasks` in `<runtime_status>`, the Principal's tasks) and `inspect_task`
  say what each task runs on, and `inspect_system` names it beside what the settings say. `PrincipalStatus::runs_on`
  says what the Principal runs on now (the agent and its model, or NyPi's loop after a fallback), filled from the
  fallback's standing when the status is asked for and never saved.
- **Ending in one step** (decision D113). `conclude_activation` ends the activation as soon as it succeeds, and
  `start_task` or `stimulate_chat` with `done: true` does too, through the agent loop's `terminate` (§3.3): no model
  call follows to say what was done. The journal's summary is then the closing call's own text, else
  `disposition: reason`, else what it did (`Told the user: <headline>. Started t-… (<name>)`). An activation so ended
  is disposed of and never nudged.
- **Activations.** Every wake is an activation with an id, run one at a time by priority:

| Priority | What wakes it | Trigger |
|---|---|---|
| `P0` | The user, through chat's `[[PRINCIPAL]]` or `[[INTERRUPT]]` | `userSignal` |
| `P1` | A settled task (or several) to review; webhook material; a fired schedule's prompt | `taskSettled`, `taskSettledBatch`, `inbound`, `schedulePrompt` |
| `P2` | A Global Duty Review: by its two clocks, or asked for by hand (§4.2.6) | `idle` |

- **Suspension and resumption.** A user's signal that arrives while a `P1` or `P2` runs (or any, with `urgency:
  interrupt`) stops only the model request in flight: the completed steps are kept, the aborted reply dropped, and the
  activation goes on a stack, suspended, with the decision journal's last number. The user's runs to its end. The
  suspended one comes back when nothing of higher priority waits, with `<resumption_delta>` listing what was decided
  meanwhile (`[Resumed after handling higher-priority activation(s): ...]`). More from the user while their
  activation runs joins it as steering. At most `principal.maxActivationsQueued` (32) wait; when full, a review gives
  way first.
- **Four rings of context** (decisions D87, D88; `briefing.rs`), outermost first:
  1. *The system prompt*: `principal.md` (with `{{user_ref}}` filled), `<portrait>`, and `<self>`, the same for
     every activation and turn so the provider's prompt cache holds.
  2. *`<situational_radar>`*, at the head of the opening message: the date; the open goals on their two clocks (`due
     in Nd` or overdue, `idle Nd`, the tasks working for each, its `plan.md`, the plan's next item, what is blocked);
     the execution board (the pool's tasks, the Principal's own suspended and waiting activations, schedules firing in
     the next 48 hours, `## Where`, `<devices>`); and `<recent_decisions>` (the fifteen newest).
  3. *`<briefing_pack>`*, looked up before the first model call by what woke it, by words only and without waiting
     (the vault's index only when its lock is free, `VaultStore::search_now`; no embedding; memories ranked without
     recording a recall), with the time it took. For the user's request: the `plan.md` of up to two goals it matches
     (whole, 6 KB), the matching chunk (700 characters) of up to three `30-entities/` and `20-playbooks/` notes with
     the notes one `[[link]]` away named, up to four memories (none sensitive), and up to four assets with their
     `cred://` handles. For a review: the plans of the goals its tasks served, each task's `findings.md`, and the last
     three chat turns. For material or a schedule's prompt: the material fenced and the plans and notes it matches.
     For a Global Duty Review: the review's own material, each thing once and nothing the radar already holds
     (§4.2.6): the tasks not at work now, the commitments in memory, the vault's inbox and its upkeep, and what the
     reviews before it came to. Logged as the story's `briefed` event.
  4. *The activation's own transcript*, with `<resumption_delta>` after a suspension.
- **Dispositions** (decision D87). An activation records what it did about what woke it: a task started, steered,
  sent back, or cancelled; a store changed (any store call but the reading ones, `introspect::reads_only`); chat told;
  or `conclude_activation { disposition: already_handled | waiting_on_running_task | noted_only, reason }`. A user's
  signal, a review, material, or a schedule's prompt that ends with none of these is told once (`[NyPi harness] You
  ended this activation without ...`, logged as `nudged`); a Global Duty Review is not (`NOTHING` is its answer,
  §4.2.6).
  `principal.enforceDisposition` is `auto` (real models only), `always`, or `off`.
- **Reviews.** A settled task the Principal started is its `P1` activation with the review note (§4.2.4). It accepts by
  having chat tell the user (`task_reviewed` with `said: true`), lets the report stand (`said: false`, the report
  shown as written), or sends it back with `continue_task`; after `tasks.maxReviewRounds` (2) the report goes out as
  it is, with candour about what stays open. `chat.review` is `auto` (reviews unless the chat model is a scripted
  test model), `always`, or `off` (reports shown verbatim).
- **A worker's question is the Principal's to decide** (decision D146; `principal.md`'s working method 10,
  `principal-review-task`, `principal-review-verdict`, `principal-review-batch`). A report that ends `Blocked`, or
  tells of a conflict, a question, or a task that no longer applies, is a claim to check and never a message to pass
  on. The Principal asks first whether it truly needs the user, and only two things do: the four that are theirs
  alone (spending money; credentials or two-factor codes; proving identity; an outside action that cannot be undone,
  or overwriting their own files), and a choice of personal preference with real stakes that cannot be tried in a
  draft first. Then it finishes everything up to that point and has chat ask once, with the options and its
  recommendation. Everything else it decides at once and the user is not asked, with no `stimulate_chat` question and
  no `choices`: a task that the user's own uncommitted work or a refactor under way made out of date is put off or
  dropped (a note in the plan, `conclude_activation` with the reason); a temporary worktree or branch of Lucia's own
  that holds no changes is removed; an ordinary engineering choice is made; an error is worked around another way
  (`continue_task`). This is what the prompts say and `prompt_book`'s tests hold them to; no counter or filter in
  code judges a report (decision D78).
- **Delivered without a review** (decision D105). With `review_policy: "direct"`, a task that settles Done is released,
  its `report.md` (else its answer) scrubbed and cut at 6,000 characters, and handed to chat as a `result` stimulus at
  once, with `Reviewed { accepted, said }` and a `taskDelivered` line in the decision journal, and no activation; one
  that settles Blocked or Failed wakes the Principal as `immediate` does. The Principal chooses it for quick lookups
  and single steps whose answer needs no synthesis. `principal.md` calls this the fast lane (decision D144): what the
  user asks for now that one worker run can carry out, check, and answer for (a lookup, a diagnosis, an explanation, a
  small self-contained change) is one task with `workspace: false`, `review_policy: "direct"`, and `done: true`, with
  the check it must pass in `done_when` when it changes something. Only a lookup (lean, with no `done_when`) is held
  to `LEAN_THINKING` (`low`) unless a level was chosen; a lean task with `done_when` thinks at the settings' level.
- **Reviews that go together.** `start_task`'s `review_policy` is `immediate`, `direct`, or `batch_unless_failed`. Left
  out, it is `direct` for a task with `workspace: false`, no `done_when`, and no goal, and `immediate` otherwise
  (decision D113). A
  Done settlement of the latter waits while a task for the same goal, or started by the same activation, still works,
  until those settle or `tasks.batchHoldSeconds` (60) pass; a Blocked or Failed one is never held. Whether a
  settlement is Done is its kind, kept typed beside its words (`Settled::status_kind`, decision D150); a story
  written before has the words alone and is read by their first one. Whenever a review
  is taken from the queue, the settlements waiting there that go with it come along as one `taskSettledBatch`
  activation (theirs end as `joined`), with one review and one word to the user. While a sibling still shows progress
  (a tool call began, wrote, or ended in the last two minutes), the hold is pushed back, ten seconds at a time, up to
  five times `tasks.batchHoldSeconds` (decision D104). A review the Principal ends with `conclude_activation` passes
  no raw report to the user; `stimulate_chat` is how the user hears a reviewed result.
- **Failures in an activation** (decision D104). Each run of an activation is retried as the worker's are (§3.6
  auto-retry, `settings.retry`), the wait still taking the user's wakes; retries are in the audit log as `principal`.
  An activation whose last reply failed records `disposition: "error"` and the scrubbed error. A settled task's review
  that fails is never taken as accepted: the task stays in the pool and the same settlement is reviewed again after a
  short hold (`review_attempts`); when that fails too, the task is released and chat gets an update with the task's
  status, the start of its reply, and the error, so the user is told either way.
- **Working method** (decision D89). Beside its rules, `principal.md` has a `<working_method>`: check before
  asking (two or three readings checked with quick read-only tasks in parallel, then one word with a recommendation);
  inspect an unfamiliar system before planning changes; run independent work in parallel; pass known notes,
  playbooks, entities, and `cred://` handles into briefs; move freely on reversible work and stop before what is the
  user's alone; work around ordinary snags; write lessons down; and decide what is the Principal's to decide, never
  handing a worker's question to the user unexamined (decision D146, above).
- **Logs** (all through the secret store's `LiveScrubber`, §4.4). `principal/activations/<id>.jsonl`: the story
  (`created`, `started`, `briefed`, `assistantTurn` with thinking and tool calls, `toolResult`, `joined`,
  `suspended` with its step count and journal number, `resumed` with the delta, `nudged`, `stimulatedChat`,
  `finished` with summary, tokens, cost). `stores/activations.jsonl`: an index line per change of state.
  `stores/decisions.jsonl` (`DecisionJournal`): one line per finished activation (`seq`, activation, priority,
  trigger, topic, summary, disposition, tasks and goals touched, whether chat was asked to speak, tokens, cost).
  Each `assistantTurn`, `finished`, and decision also carries the model, the time its model calls took, and the
  tokens split into uncached input, cache reads, cache writes, and output (decision D107; zero in older lines).
  The `created` event, each index line, and each decision name the activation's causal trace (`traceId`, decision
  D121): its trigger's (the user's turn behind a signal, the trace a settled task was started in, the first task of
  a batch that names one), else its own id; `start_task` puts it on the task's brief and `stimulate_chat` on the
  stimulus. `principal/status.json`: its stack, queue, and step count with its process id, rewritten whole through a `.part`
  file and a rename whenever they change, for the board.

#### 4.2.4 The task pool and its workers

The task pool (`task_pool.rs`, decision D78) runs the Principal's tasks, up to `tasks.maxConcurrent` (4) at once,
counting what the conversation's own worker runs (`worker.rs`: the whole `Runtime` in a Tokio task of its own, which
runs what the pool did not start: a schedule's prompt, a resume). Every task runs in a runtime of its own beside the
conversation (`Runtime::beside`: the same place, model, and settings, a new session, decision D104), so it does not
inherit another task's transcript and the conversation's session never changes under chat; its ledger origin is the
conversation's channel. One over the limit is refused with the list of what runs. A worker's events say whose they
are (`WorkerEvent { task, .. }`, decision D129): the pool's task the worker carries out, or none for the conversation's
own worker; interfaces mark a task's records with its lane.

- **One task, one id** (decision D129). A task has one `TaskId`, in the pool and the ledger alike, from its start
  through every round it is sent back: `continue_task` runs the critique in the same runtime as round `n` of the same
  task (`RunRequest::round`), recorded in the ledger as `reopened` (with the round's instruction and pulse) and a
  state back to Running, and the Principal, chat, `inspect_task`, the evidence, and the board all name it by that id.
  Ledgers written before kept each round as a task of its own; their records and the Principal's activations (whose
  settlements then named the round's ledger task as `ledgerTask`) still read, and the read model and the board follow
  either.
- **A specialist may carry a task** (principle B2, decision D129). A brief's `specialist` names a native specialist
  (`start_task` offers the roster while the user has one): the task's runtime is then made from the specialist's
  profile (its model, else the conversation's; its tools, instructions, and experience), the task is the specialist's
  in the ledger, and its settlement adds a line to the specialist's experience log. Specialists are never nested: a
  specialist's own runtime has no `delegate`.

**Who carries a task out** (decision D109). A task runs on NyPi's own worker or on a coding agent that speaks the Agent
Client Protocol (ACP): the Antigravity CLI (`agy acp --stdio`) out of the box (`tasks.agy`), or any agent the user sets up
under `tasks.acpAgents` by name. The agent spends its own plan rather than NyPi's API tokens. `TaskPool::route` decides by
the brief's `runner` (`auto`, `native`, or an agent's name), else `tasks.defaultRunner` (`agy`), on the device the task's
place is (decision D110): a device of the hub's register runs the agent when it is connected and declares the harness
available (`Report.harnesses`); this computer when its own settings name the agent and its program is found. An agent
that cannot run there is passed over for the native worker with one warning per agent and device; one that is reachable
is started and its session opened (`initialize`,
`session/new`, within `startupTimeoutSeconds`) before the task is handed over, so an agent that cannot start or sign
in leaves the task to the native worker before anything was done (`fallbackToNative`, default true; a brief that
named the agent with it false is refused instead). A runtime on a scripted test model, or given a test stream, never
starts a real agent; tests give it a connection (`RuntimeOptions::acp`).

- **Opening a session, the same for tasks and the Principal** (decision D139, `acp_worker/session.rs`). `session/new`
  is sent again, up to three times in all with a pause of 250 ms and then 500 ms, when a running agent failed it with
  an error that may pass (agy fails one now and then while another program holds its new database); a request it
  refuses (`-32600`, `-32601`, `-32602`), a sign-in it wants (ACP's `-32000`, or words of signing in), or an agent that
  has ended is not asked again, and all of it stays within the startup timeout. What failed before is recorded
  (`acpSessionRetried` in the audit log, `retried` in the Principal's `acpSession` note). The session is then set to
  the model and thinking level the settings name: a task's from its agent's profile (`tasks.agy.model` and
  `.thinking`, or the same under `tasks.acpAgents.<name>`; the hub's settings, wherever the agent runs, since the hub
  speaks the session), the Principal's from `principal.acpModel` and `principal.thinking`. A model among the values
  of the agent's `configOptions` option of category `model` is set with `session/set_config_option`, and the level
  after it on the `thought_level` option (the nearest offered); a model only in `models.availableModels` is set whole
  with `session/set_model`, and when its id ends in a level the agent offers (`gemini-4-neon-xhigh`), that level was
  chosen with it and the thinking setting does not undo it. The session is named by what it then runs on: the list's
  id for the model and level the options hold (`gemini-4-neon` at `xhigh` is `gemini-4-neon-xhigh`), the options
  as the agent sends them back when it does, so the board and the journal never show the level it opened on. What
  the agent does not offer, or will not set, is a warning, never a failure: a task's when its run begins, once per
  task; the Principal's once per process. Without a model or level a task's session keeps the agent's own.

- **Hosted by nodes, the same everywhere** (decision D110). A coding harness is a node's: this computer's node in the
  hub's process and every `nypi node` host theirs through the same `device::LocalHarnessHost`, which reads only that
  device's own settings (`tasks.agy`, `tasks.acpAgents`) and starts the harness with `acp_worker::launch` in that
  device's sandbox. The hub names a harness and a folder (`NodeLink::open_acp`, `ToNode::AcpOpen`), never a program or
  a flag. The session's JSON-RPC lines travel the node link (`AcpSend`, `AcpRecv`, `AcpClosed`; in process for this
  computer), and are the agent's client's own channels (`AcpConnection`, decision D134: nothing turns them into bytes
  and back), so a harness on a VPS runs as one
  here does, in the folder of the task's place there, never the hub's. How the harness reaches the fabric is its
  device's: the hub sends no transport for another device, and the node follows its own profile's `mcpTransport`
  (`HarnessHost::mcp_transport`, declared in `Report.harnesses`; decision D111). The hub keeps its ACP sessions in the
  register, not on a link (decision D111): what it sends goes over the device's link as it is then, so a session
  carries on when its device's link is replaced (relay by direct, D94) or comes back within the reconnect grace
  (15 s, at most the lease); only a device that stays away past it ends the session, and the task settles. A frame for
  a session the hub does not know is answered `acp_close`, so a harness given up on is stopped when it next speaks. A
  node knows a session from before its harness starts, so a close that comes meanwhile stops it, and stops every
  session when its lease runs out. An ACP task's runtime is put together for the agent (decision D124,
  `Engine::Acp`): on the same harness as any runtime (settings, session, the Inspector, sandbox, ledger, place), it is
  fitted only with what the task's fabric offers (the device tools, `on_device`, the vault, `http_request`), reads the
  model catalog of the conversation's runtime rather than loading one, carries none of the hub's MCP servers, loads
  no skills, specialists, or memory, and never compacts; its turns skip the memory valve, the MCP and place-context
  refreshes, the system prompt, and the compaction check, which only a model NyPi prompts itself needs. A prompt that finds its session gone before a word came back (the harness ended between
  turns) is sent once more on a new session.
- **The device fabric** (decision D110, `fabric.rs`). Every session gets the task's Fabric MCP server: an endpoint the
  harness's node serves on its own loopback (`nypi_node::fabric_mcp`: HTTP/1.1 on `127.0.0.1` and a port of its own, a
  256-bit bearer compared in constant time, 404 to OAuth discovery, -32601 to `server/discover` and unknown methods,
  202 to notifications), reached over HTTP or, for an agent set up with `mcpTransport: "stdio"`, through `nypi
  mcp-bridge`. Its `tools/list` and `tools/call` come to the hub (`FromNode::FabricRequest`), where `FabricSession`
  offers, per `tasks.fabric`, `nypi_devices` and the runtime's own routed tools as `nypi_read`, `nypi_write`,
  `nypi_edit`, `nypi_grep`, `nypi_find`, `nypi_ls`, `nypi_bash`, `nypi_on_device` (each taking a required `device`),
  `nypi_vault_search` and `nypi_vault_read` (reading only), and `nypi_http_request` (`cred://` filled in by the hub). The
  hub is the one gate: every call is judged by `before_tool_call_as` exactly as a worker's (`Place::judged`, the guard,
  the reviewer, the user, tagged `[agy@vps]` with the runtime's task at the time of the call, so a send-back's calls
  carry its own task), carried out by the target node under its own guard and sandbox, scrubbed, and kept in the
  session's `FabricCallLog`. A device tool may also name a `folder` there, where it runs and is judged. Each prompt is
  a turn of the session (`begin_turn`): stopping the turn or interrupting a call (`cancel_turn`) withdraws its fabric
  calls, closing a question that waits for the user everywhere and telling a running call's device to stop it; a
  connection's end withdraws only that connection's calls, and the session serves the next connection (decision D111).
  The endpoint takes chunked bodies (bounded as any body) and bounds every head line, and `nypi mcp-bridge` relays
  each line side by side, so a call waiting for the user holds up no other. The server's name is a fresh nonce per session (`nypi_<8 hex>`): a
  permission request for one of its tools, named eagerly (`mcp_<name>_nypi_*`, `mcp__<name>__nypi_*`) or through agy
  1.5.26's lazy wrapper (`call_mcp_tool` whose `ServerName` is the session's server and whose `ToolName` is a `nypi_`
  tool; `fabric::fabric_call`, decision D140), is answered `allow_once` at once, since the call is judged when it
  arrives, so the user is asked once; a request naming any other server is judged as usual, and a call made with no
  request at all is judged all the same, at the hub and not as the agent's own when it completes. agy reports such a
  call with no output; the harness takes what the hub carried out from the log (the same tool, its arguments within
  what the agent reported; for a lazy call, the tool and the `Arguments` inside its wrapper) into the session, with its
  `[tN]` and `fabricTool` and `fabricDevice` in the result's details, and for a lazy call the tool's own arguments in
  `acpArguments`, which the evidence shows it by.
- **One shape of run.** The agent is the task's runtime's driver (`runtime::Driver::Acp`, `acp_worker/`, decision
  D129): it drives the same `AgentHandle` (steering, follow-ups, the run's abort scope, `interrupt_tool`) and appends to
  the same transcript as NyPi's own loop, opening and closing each turn itself, so everything after it is NyPi's as for
  a native task: the ledger record and session file, the board's live card (thinking, text, each call with its output
  tail), `task_status`, steering, stopping, the stuck watch, the status line, and the review. Its updates become the
  loop's events and messages: a step's thinking and text, then an assistant message ending with its tool call, the
  call's start, its partial output, and its result. The harness, not the agent, gives each result its `[tN]`: the
  run's observers follow each call (the Inspector's scrubbing, the ledger's record, the citation) as for a native
  call, and its gate does not, since the agent's own question already went through it. Calls open at once share one
  token, which `interrupt_tool` cancels. The harness scrubs arguments and output with a `LiveScrubber`, and records the
  call's ACP kind in the result's details. Usage comes
  from the prompt's answer, split by cache, at no price. The runtime does not compact: the agent keeps its own context.
- **Session continuity.** The agent and its session live as long as the task's runtime: `continue_task` sends the
  review's critique (`worker-review-feedback`) into the same session, and `release` (or the runtime's end) stops the
  agent's process group. Prompts are serialized by the agent: a steer is sent as the next prompt once the current
  one ends; with `interrupt_current_tool` the prompt is cancelled (`session/cancel`) and the steer follows at once.
  Stopping the task cancels the prompt and withdraws open questions; an agent that does not end its turn within 10 s
  is let go.
- **Safety.** The agent and everything it starts run inside NyPi's tool sandbox (`Sandbox::command`, §3.5), with the
  cleaned environment, NyPi's own provider keys taken out, `passEnv` let through, and `NYPI_PARENT_TASK` set: an
  agent may run commands it judges safe without asking (agy does, even outside its own sandbox), so the kernel is what
  keeps it from `Protected`. An agent's own sandbox cannot apply inside NyPi's (a nested `sandbox-exec` is refused),
  so its `sandboxFlag` is passed only where NyPi has none. Its questions take the gate above, NyPi's own policy and
  `approval.mode` included (decision D140): a routine local action NyPi's rules read runs without a question, as a
  worker's would; an approval is always `allow_once`, never "always". An agent on another device is judged at that device: its requests and the calls it ran
  unasked are checked against that device's home and folder (`ExternalApprovalRequest.target`,
  `Inspector::refused_unasked_at`). A call it ran without asking that the guard would refuse stops the task with an
  Error alert, whether the call completed or failed, and also when it is read only after the agent's answer; it is
  judged by its arguments as last reported, since an agent may stream them after the call began (kept in the result's
  `acpArguments`; decision D134). A run that is dropped leaves nothing under way: the questions and fabric calls are
  withdrawn, the open calls cancelled, and the agent's session let go. A flag that skips every question
  (`--dangerously-skip-permissions`, `--yolo`) is never passed.
- **The brief** reaches the agent as `worker-agy-envelope` (the brief, how to work, how to report with a status line).
  The agent cannot write the vault: NyPi keeps the workspace's `brief.md` and `findings.md` and, when the task settles,
  writes the agent's scrubbed final reply as its `report.md`. The evidence manifest classifies the agent's calls by
  their ACP kind (`edit`, `delete`, `move` change files; `execute` runs commands; `read`, `search` look), whatever the
  agent names its tools, and its fabric calls by the fabric tool (`nypi_write`, `nypi_edit` change; `nypi_bash`,
  `nypi_on_device` run; the reads look), shown with their device (`nypi_bash [vps] cargo test`). With the fabric, the
  brief carries `worker-acp-fabric`: where the agent runs, its fabric tools, and the user's devices.
- **Only the protocol is relied on**: a call's `kind`, `title`, `content`, `locations`, `rawInput`, `rawOutput`, and a
  prompt's `stopReason` and `usage`, with an agent's own extra fields as hints; a session's model and level through
  the protocol's `configOptions` and `models` alone (decision D139). How an agent is started is settings
  (`binary`, `args`, `sandboxFlag`, `agentFlag`, `extraArgs`), the protocol version is checked at `initialize`, and
  `nypi acp check [agent] [--full]` starts one as a task would and says whether it still works as NyPi uses it,
  including whether it connects to a Fabric endpoint and lists its tools.

- **The brief.** `TaskBrief { title, topic, instruction, done_when, bounds, place, conversation, goal,
  spawned_by_activation, review_policy, workspace, runner, thinking, specialist, attachments }`. `attachments` are
  the user's files (§4.2.8), put on the worker's opening prompt, or an agent's as ACP blocks. `thinking` is the level a NyPi
  worker's run of it thinks at, for that run only (`RunRequest::thinking`, applied after the place's and the settings'
  and put back when the run settles); a lean task (`direct`, `workspace: false`) that names none thinks at most `low`, never raised
  from a lower level (decision D113). `start_task` takes a one-sentence `topic` or a self-contained
  `instruction`; the harness attaches where the user is, and the conversation the Principal was handed
  (`<conversation_context>`) when `include_conversation` says so, by default only for a topic brief (decision D105). `place` is the user's focus
  unless `start_task` names a `folder` and `device`. `goal` is checked against the goals file.
- **The workspace** (decision D105: the Principal's choice). A task started with `workspace: true`, or with a
  `done_when` and no `workspace: false`, gets `10-workspaces/YYMMDD-<slug>/` in the vault with `brief.md` (its `## Done
  when` only when one was stated) and an empty `findings.md`; a quick lookup gets none and writes nothing to the vault.
  The review reads the brief as it is then (`task_pool::done_when_in`). Every turn's prompt carries
  `<task_workspace>` (findings cut at 6 KB, with a note to move detail into other notes of the workspace), and a task
  for a goal carries the goal's `plan.md` as `<project_plan>` above it (§4.6), so what the run has ruled out survives
  compaction. `worker.md`'s conduct rules tell the worker to write falsified approaches, dead ends, and verified
  findings there as it goes.
- **The dossier** (decision D87, `evidence.rs`). A task with a workspace writes `report.md` there when it hands back a
  multi-step investigation or a deliverable: what the brief asked and whether it is met, the results, and what is
  still uncertain, each claim with its `[tN]`. A task sent back has its last report set aside first
  (`report.round-<r>.md`, decision D135), and so has an ACP agent's when its round ends with an empty answer, so a
  round that leaves no report is reviewed by its reply and never by an older round's report; the worker is told where
  its last one is. If the round cannot start, the report is put back. Sending a run back to write one is opt-in since D105
  (`tasks.requireReport`: `off` by default, `auto` for real models only, `always`).
- **The review note** the Principal gets holds the brief, the status, `report.md` (the final reply without one), and
  the **Harness Evidence Manifest**, drawn from the task's session file (compacted messages too), which the worker
  cannot write: each `[tN]` the report and reply cite with its tool, arguments, ok or error, time, and 400 characters
  of what came back; references that match nothing; the latest run's file changes (`write`, `edit`) and commands
  (`bash`); and whether a `read`, `grep`, `find`, `ls`, or `bash` ran after the last change, with a warning when a Done
  has none. Brief, findings, report, and manifest are scrubbed before the note is built. The Principal reads any step
  in full with `inspect_task_evidence { task_id, refs }`, from the session file the ledger names, scrubbed, at most
  8,000 characters a call.
- **Records.** A settlement the Principal will review carries `review: "pending"` and its key; then `task_reviewed`
  (`accepted`, `said`, `round`) and, when accepted without words, `task_report`.
- `Runtime::resume_task` puts a resumed task back on its workspace and campaign from its ledger record, so a task taken
  up after a crash sees `<project_plan>` and `<task_workspace>` again.

No rule of the kind "after three errors, stop" or "for a `.csv`, do this" exists in the runtime (decision D78): what
keeps a task on course is its brief, its workspace notes, the observer's rare steer, and the Principal's review.

#### 4.2.5 The observer

The Thinking module (`thinking.rs`, decisions D78, D84, D91) watches a working run's course and steers it when it
goes wrong. `thinking.enabled` (off by default) is its one switch; it runs on `thinking.model` (the worker's by
default) at `thinking.level` (`high`). Each turn's end is a `turnCompleted` pulse (`task`, `turn_index`,
`recent_calls_digest`, `compacted`). Every `thinking.workerCadenceTurns` (5) turns, and at once after a compaction,
one tool-free call reads the task's goal, brief, findings, and the digests, and answers `{assessment, steer}`. `steer`
is empty unless the run repeats what it already falsified, trusts a document over the source, overlooks a tool, a
specialist, or a note, or drifts from the brief; then it is recorded in the audit log (`thinking`, with what it said,
decision D129) and queued for the run as
`[Metacognitive note]: ...`. A look still under way when the run settles is dropped. The observer does not read the
user's messages.

#### 4.2.6 The Global Duty Review

A Global Duty Review (decisions D145, D146, D149; `global_review.rs`, `review_log.rs`) is the Principal's `P2`
activation in which Lucia goes down her duties as the user's chief of staff and acts on what she finds. It is the one
thing that wakes the Principal for work nobody asked for just now: there are no idle passes, timed goal reviews, or
Autopilot beside it, and one switch, `globalReview.enabled`, on unless the user turned it off. It is the Principal's
alone: nothing else runs one, so with no chat model there is none (§4.2.7).

- **Five duties, in this order** (`principal.md`'s rule 8, `principal-idle`). The user never stops having
  goals to move, so a review never ends because a list ran out: what is not in order is acted on, and where a duty is
  in order the review goes on to the next and does more there (principles B1, B4, B6). (1) The tasks at work
  (`task_status`; one that hangs on a command is steered with `interrupt_current_tool`, one off course steered back
  or cancelled early). (2) Commitments and chains: what was promised and not done, and what finished work left open,
  read from the recent decisions, tasks, and memories, with `plan.md` and `goals.md` brought back in line. (3) The
  goals, advanced draft-first (§4.6); a milestone whose decision already waits on the user is not asked about again,
  and the review takes another milestone, another goal, or the next duty instead. (4) Deeper work, when the listed
  `[ ]` items are done or wait on the user: from the user's open goals, `<portrait>`, the codebases and the research
  or preparation workspaces they are active in, and the vault, the reversible piece of work that would help them
  most, started as a draft like any other (a close audit of performance, structure, or edge cases with the fixes
  tested on a patch branch; harder practice for what they are preparing for; a hard-won way of working written into
  `20-playbooks/` and lasting facts into `30-entities/`; a draft proposal, backed by evidence, for the next stage of
  what they work toward), something new each time, with the vault's inbox filed too (principle A8). (5) Quiet: the
  work goes on in the background without check-ins, and the user is told, through `stimulate_chat`, only of a
  verified result or a finished draft, a real risk, or something that is theirs alone (§4.2.3), never that a review
  took place. A review answers `NOTHING` only in the rare case where the tasks already running are the most valuable
  work there is, as many as can run at once, and every duty is truly on course; a goal that waits on the user, or a
  plan with no open `[ ]` item, is not that case and sends it on to the fourth duty. That is the prompts' rule: no
  code counts reviews that did nothing or turns one away (decision D78).
- **Two clocks** (`global_review::Clocks`), kept by the Principal's runner and given every instant they use, so they
  are tested without waiting. They count the time the process was awake (`tokio::time::Instant`), so a laptop's sleep
  is not quiet time (decision D143). Each runs in its own state of the pool, which the runner tells them of whenever
  it asks (`TaskPool::running`). *Quiet*, while no task runs: ten minutes after the pool's last task stopped, after
  the last review ended, and after the process started, whichever is latest, so a hub that has just started never
  reviews at once, and while nothing runs a review comes every ten minutes. *Periodic*, while a task runs: an hour
  after the last review ended, or after the start when there was none, so a task that runs for hours or hangs is
  looked at while it does. The clocks are not told what a review did (decision D146): one that answered `NOTHING`, or
  failed, is followed like any other, ten minutes on while nothing runs, and never at the hour for that.
- **Nothing else holds a review back** (decision D146). There is no day's limit on reviews or tokens and no rest
  after a quiet one: what paces reviews is the two clocks, one review at a time, and whatever wakes the Principal
  going first. The day's reviews and what they spent are counted and shown, as a record only.
- **One at a time, last in line.** The runner asks the clocks only while none of its activations waits or runs, so a
  review never stands before a `P0` or a `P1`, and the user's signal suspends one that runs as it does any `P2`. A
  second review while one runs or waits is let go unrun. A hub on its way to another machine starts none (§4.9).
- **One Principal of a home reviews.** A terminal's own session beside the hub has a Principal too (§4.7), over the
  same goals, vault, and pass log. So the runner takes the home's round lock `run/review.lock` (decision D83) when it
  first asks the clocks, and keeps it for its life. A Principal that finds it taken starts no review by the clocks,
  though one asked of it by hand still runs; it looks again every 30 s, and takes the reviews over only once that
  process is gone, as a start: ten quiet minutes from then.
- **The switch is followed at once.** The runner reads `globalReview.enabled` through `LiveSettings` each time it
  asks the clocks, and a save in its own process (the board's `setGlobalReview`) wakes it
  (`shared::settings_changed`); a file another process wrote is read before any review starts, and one that turns
  reviews on is seen within 30 s. Turned on, the clocks run from that moment, as for a process that just started.
  The setting is the user's own (`USER_ONLY_SETTINGS`): a project's file turns reviews neither on nor off. An older
  file still reads (`config::fold_review`): `globalReview.enabled` stands where it is written; else an older engine
  that was on (`dmn.enabled`, `autopilot.enabled`, `goals.reviewEveryHours` above 0) means on; else an older engine
  explicitly off means off; else on. A model an older file names for a review by hand (`dmn.model`,
  `globalReview.model`) still parses, runs nothing, and stays in the file.
- **What a review opens with** (decision D149). Each thing is said once, and all of it is put together when the
  review starts, never when it is asked for. The radar is every activation's (§4.2.3): the goals on their two clocks
  (§4.6), the tasks at work, the schedules of the next 48 hours, and the recent decisions. The review's own material
  is its briefing pack, made in one place (`briefing::pack`'s `Idle` arm) as items the board's Briefing view draws:
  the tasks not at work now with how each stands (`tasks`), the commitments, events, and decisions in memory
  (`memory`, a sensitive one left out), the notes in the vault's inbox (`inbox`), what keeping the vault in order
  leaves to the review (`upkeep`: the `idle-notes` prompt on filing, distilling memories into `30-entities/` pages,
  and drafting recurring lessons as `20-playbooks/` notes with `status: draft`; what was just put away; the lessons
  of recent reflections), and the reviews before it (`reviews`: the time, the day's count, what the last one came
  to, and the last thing a review had the user told, so it is not said again). The trigger's message is
  `principal-idle`: one line saying why the review runs, the words handed in for one asked for by hand (`{{digest}}`,
  nothing for one the clocks started), and the duties. It holds no state.
- **The vault's upkeep is done as a review starts** (decisions D81, D149; `Runner::upkeep`,
  `review_log::consolidate`): a workspace under `10-workspaces/` moves to `90-archive/YYYY-MM/` once every ledger
  task that names it has been settled for `vault.archiveAfterDays` (7); one whose task is open or waits on the user,
  and one no task names, stay. A review that was asked for and let go, or still waits its turn, moves nothing, and
  one back from suspension does not do it again.
- **What it leaves**: one line in `~/.nypi/dmn/passes.jsonl` (`PassKind::GlobalReview`; why it ran, `quiet`,
  `periodic`, or `manual`; what came of it, `nothing`, `note` when it started or steered a task, changed a store, or
  had chat tell the user, or `failed`; its tokens and cost; the activation it was), beside its activation's story
  and its decision. Lines the three older engines wrote still read, with their tokens and cost, and are counted in
  the day's totals. Nothing is posted from a review: what the user should hear, the Principal has chat say.
- **By hand.** `nypi review run` asks for a review now, and `nypi goals review` for one that takes the goals first
  (the `goal-review` prompt is the words handed in, right under the review's opening line). The command hands it to
  the hub's Principal (`link::ask_review`): which prompt that is not the user's words is the Principal's, and the
  trigger it wakes with, are the Principal's own policy (`principal::handed`, decision D128), and a review asked for
  is the same `P2` activation, why `manual`; the hub's shell only hands the prompt over, parsed whole (`Sourced`),
  and refuses a second one while one runs or waits. Where no Principal is to ask (no chat model, no hub running, a
  hub with no chat in front, or `--standalone`) no review runs: the command says that a Global Duty Review runs on
  the Principal and what would give one, a chat model first (`review::no_principal`, decision D149). `nypi review`
  shows the switch, the clocks, today's count of reviews and tokens, and the last passes. `nypi dmn`, the command's
  name before D149, still reaches both (a hidden alias, and `protocol::OLDER_NAMES` where the hub judges a carried
  command by its first word); the origin `dmn` in the hub's protocol, the ledger, and the traces is as it was.

#### 4.2.7 Without a chat model

Without `chat.model` (or with `--no-chat`), one agent does everything: the conversation's thread runs the protocol
shell with the worker alone behind it (`shell/worker_only.rs`), messages go straight to it, schedules run as tasks, and
delegation, approvals, notices, and the ledger work as described here. A job is always this way. There is no Global
Duty Review (decision D149): it is the Principal's, so none starts by itself, one handed to such a hub is refused
rather than run as a task, and `nypi review run` and `nypi goals review` say that it needs a chat model (§4.2.6).

#### 4.2.8 What the user attaches

A message may carry images and files beside its words, or instead of them (decision D141). They are kept once, in the
vault's `attachments/`, and named everywhere else by a small record, `UserAttachment { path, name, mimeType, bytes }`
(`nypi_core::attachments`, the one module that checks, types, and shows them): the vault path, the user's name for
it, what its bytes are, and its size. No log, history, record, or stream holds an attachment's bytes.

- **How they come in.** The board's page uploads each file first (`POST /api/attachments`, §4.10) and says the
  message with what the board answered (`Action::Say { text, attachments }`); its composer takes files by a button,
  a paste, or a drop anywhere on the Live view, and folds a long paste into a text file (§4.10); a paired Telegram chat sends a photo or
  a document (§4.8); any interface may name attachments on a `prompt` line (`attachments`, the same records). A
  message of attachments alone is a message; a slash or `!` command takes none. Whoever takes a list in checks it
  against the vault again (`attachments::check`): at most eight, each a regular file directly in `attachments/`
  (`Vault::read_attachment`: no `..`, no absolute path, no link, nothing larger than allowed), its type and size read
  again from the disk. A list that does not check out is refused whole, and nothing is said.
- **What a file is** is read from its bytes (`attachments::sniff`): PNG, JPEG, GIF, WebP, and BMP by their
  signatures, a PDF by its own, text when it is UTF-8 with no NUL (its kind, Markdown, JSON, CSV, HTML, SVG, and so
  on, by its name), anything else `application/octet-stream`. What a browser or a client says a file is, is never
  taken, and a name never makes bytes an image.
- **What a model NyPi prompts itself sees** (`attachments::materialize`, the prompt `user-attachments`): the user's
  words, then one line per file (its name, type, size, and vault path, and where it is on this computer when the run
  works here; a run on another device is told the vault path alone, which it reads through the vault's tools); then,
  for a text file of at most 32 KB, its contents scrubbed by the `LiveScrubber`, and for a raster image of at most
  8 MB, the image itself, after a line that labels it. A larger image is named with its size, and the turn goes on.
  Chat's first reply sees them so (decision D114: a screenshot is read at once, with no tool), and so does its lookup;
  the Principal's opening message does, in NyPi's own loop; and a task's worker does, on its opening prompt
  (`RunRequest::attachments`).
- **What a coding agent sees** over ACP (`attachments::acp_prompt`): the same text, and each image as ACP's own
  `image` block when the agent said at `initialize` that it takes images (`promptCapabilities.image`, as agy 1.5.26
  does); without that, the text alone, which names every file already. The Principal on an agent sees the user's
  screenshot this way with its lockdown unchanged: no file is read for it.
- **They go along.** Chat hands them up with the request (`Trigger::UserSignal { attachments }`, also when it fails
  and the message goes up as it was said; with no words, the topic names the files), and a message that joins an
  activation adds its own. The Principal's `start_task` gives a task the activation's attachments unless it names
  others (`attachments`, vault paths, checked as above; an empty list gives none), so delegating never drops the
  user's files. A task keeps them on its brief (`TaskBrief::attachments`).
- **Nothing heavy is kept.** Once its turn is over an image's bytes are taken out of chat's history, leaving the line
  that labels it (`[Attached image: <name> (<path>)]`, `attachments::strip_images`), so `chat/<session>.json` never
  holds base64 and no image is sent again on every turn; `chat/turns.jsonl` records the list (`userAttachments`), the
  board's `ChatTurn` shows it, and the Principal's journal and the ledger keep only the records.

<a id="self-modifying-prompt"></a>

### 4.3 Prompt layers and the self-modifying prompt

The worker's system prompt (`prompt.rs`) is built from named sections, each tagged `<name>...</name>`, in three
layers:

1. **Worker charter (read-only)**: `prompts/worker.md`, compiled into the binary (a user-maintained
   `~/.nypi/prompt/worker.md` replaces it): identity, the conduct principles (principles.md Part B), the partnership
   rules (decision D76), safety and worktree/untrusted-input rules, then the `tools` and `rules` sections built from
   the tools offered and `worker-rules.md` / `worker-tool-rules.md`. No tool can write the prompt folder (§3.5).
2. **Self (read-write)**: `~/.nypi/agents/<name>/self.md`, which Lucia edits only through `self_prompt` (view, append,
   replace, rewrite, history; 16 KB cap). The tool saves the previous text and the reason under
   `agents/<name>/history/` before every change; the guard blocks direct `write` and `edit`. Reflection appends
   lessons here (§4.11). Both change the file through `atomic::replace_with_history` (§4.4, decision D150), so a
   lesson and an edit made at once both stand.
3. **Situational**: `goals`, `portrait`, `specialists`, `addendum` (`appendSystemPrompt`), `project_context` (the
   context files), `project_plan`, `task_workspace`, `active_tasks`, `devices`, `skills`, and `environment` (folder,
   device, system, date).

Recalled memories are situational too, but the valve attaches them to the user message they bear on rather than to
the system prompt (§4.4), so the cached prefix stays stable. The transcript carries the sections (§3.1), so a changed
section is appended, not rewritten; `session.rs` deserializes typed entries directly from JSON so ordered prompt
sections keep their order across session reopens. Chat's and the Principal's prompts are built the same way from
`chat.md` and `principal.md`; the Principal's is cache-stable by design (§4.2.3). Priority between sections is
expressed by order and explicit labels; real attention weighting is not controllable through provider APIs.

**Every prompt exposed, hot-reloaded, and validated** (decisions D106 and D108, `prompt_book.rs`). Every text a model
reads lives as a Markdown file under `crates/nypi-core/prompts/<name>.md` and is registered in `PROMPTS` — nothing
behavioral is left hardcoded in Rust: the three plane charters (`chat`, `principal`, `worker`), worker rules and tool
rules, task brief/workspace/project-plan/specialist/section framing, inter-plane messages and Principal activation
triggers (`chat-stimulus`, `principal-user-signal`, `principal-user-join`, `principal-review-*`, `principal-inbound`,
`principal-schedule`, `principal-idle`, `principal-resume`, `webhook-filing`), what the Principal's coding agent is
opened with and what NyPi's own loop is told when it takes over (`principal-acp-opening`, `principal-handover`; decision
D137), the Global Duty Review (`principal-idle`, `idle-notes`, `goal-review`), the one-shot passes
(reflection, portrait, observer, compaction summaries), and every harness nudge. A user's version in
`~/.nypi/prompt/<name>.md` replaces the built-in text on the next turn, activation, task, or call, so nothing under
way changes mid-run (D104). Every prompt declares its required `{{...}}` placeholders; `PromptBook::validate_text`
refuses empty, oversized (>128 KB), or incomplete overrides both on `save` (from the board) and on hot-reload from
disk (falling back safely to the built-in text and alerting the Inspector). Template substitution (`render_template`)
runs in a single left-to-right pass so substituted user/tool content cannot trigger secondary placeholder expansion.
Unit tests check 1:1 parity between `crates/nypi-core/prompts/*.md`, `PROMPTS`, and every `{{...}}` placeholder in
built-in files. Saving goes through the board's actions or the user's editor, never a tool (`Protected`).

**Models as the files say now** (decisions D106, D126; `live_settings.rs`). The planes were given their models when
the hub started; now each asks `LiveSettings` at the start of its next unit of work. Every model a part of NyPi runs
on is a slot (`SlotId`: the conversation, the lookup, planning, work, reflection, the portrait, the
observer, the approval reviewer; each listed once in `MODEL_SLOTS` with its key and thinking key; a Global Duty
Review has none, since it runs on the Principal, decision D149), and which model a
slot runs on now is decided in one place, `LiveSettings::resolve(slot, registry)`: the slot's own setting as the files
say now (or as the process started), else the slot it falls back to, down one chain (the lookup to the conversation,
the reviewer to planning, planning and the passes to work), with the slot's own thinking level. The settings files are
read again only when one changed (length or time), and a file half written does not count. A key the files changed
since the process started replaces what it started with; one they never changed leaves a flag such as `--model`
alone. Chat applies a change before its next turn (`follow`), its lookups resolve `Lookup`, the Principal resolves
`Principal` before its next activation, the approval reviewer resolves `Guardian` at each request (its fallback was
frozen at start before D126), the portrait and the observer resolve theirs at each pass and each look (the observer
read `thinking.model` once before), and a runtime takes every slot's setting and level at the start of its next run
(`refresh_live`, which went through only five of them before; `model_setting` is the one place that knows where each
slot is kept), moving itself to the work model; a task started beside it begins on the work model as the settings
say now (`work_model_now`). Each plane takes a change once (`LiveCursor`), so a model the user then picks another way
(`/model` in the terminal) is not put back. Unknown models are reported as an alert and the plane stays where it was;
turning chat on or off still takes a restart, and a specialist or delegated runtime keeps the model it was given.
The Principal also reads who runs it there at the start of each activation (`LiveSettings::settings`:
`principal.runner`, `acpModel`, `fallbackToNative`, `fallbackCooldownSeconds`; decision D137). The slot `Principal`
stays the model of NyPi's own loop whoever runs the activation, and the approval reviewer falls back to it as before.

### 4.4 What NyPi keeps (`nypi-vault`)

Four stores, apart on purpose (decision D77): single facts in episodic memory, structured notes in the vault, things
looked after in the asset registry, and values never shown in the secret store. Beside them, the user portrait.

**Append-only logs** (`jsonl.rs`). The ledger, schedules, memories, portrait, outbox, assets, chat's turns, the
Principal's decisions and activation index, and the review passes are JSONL event logs, one event per line, synced
before returning, with a fresh line after a torn one. A store's meaning is the fold of its events; `Folded` keeps each
fold in memory and at each read takes in only the complete lines appended since (decision D67, part 6). How a line
folds is its state type's (`LogFold`, decision D126), so two handles on one log cannot fold it two ways, and a log
whose meaning is its lines folds to `Records<T>`, a snapshot readers share that is copied only when a line comes while
one is held (chat's turns, the decisions, the activation index, the review passes; `DecisionJournal::last_seq` copies
nothing). Lines are cut at newlines before they are decoded, so bytes torn inside a character cost only their own line
(the hot logs read whole as UTF-8 lost everything before D126; an activation's own story is read the same lossy way).
A fold follows the file, not the process's own writes, so another process may append too; it starts over when the file
is not the one it was reading, told by `Position` (the offset, the inode, and the last 64 bytes taken in), which the
read model's audit caches use too. Folds are shared per file within a process, keyed by the
file's canonical path. Every append to a file takes that file's write lock, one per file for the whole process
(`write_lock`, through `SharedByKey`, so it goes with its last holder): stores are made where they are used, so the
locks each instance held excluded nothing. A change decided from what the log holds (the decision journal's next
number, an asset upsert that must see the record it changes) reads and appends under the lock (`Folded::append_with`).
The audit log (§3.5) is appended by the same rules but for the sync (`append_unsynced`, decision D150).
Files written whole (settings, trust, the register of devices, chat's history, the Principal's status) go through
`atomic.rs`: a draft named for the process and the write, synced, then renamed; one read and written back
(`settings.json`, `trust.json`) does so under the same lock (`atomic::update`). A text Lucia rewrites whose earlier
versions are kept (`goals.md`, a `self.md`) is replaced through `atomic::replace_with_history` (decision D150): read,
changed, and written back under the file's write lock, the version before it saved first in the history folder
beside it (`<time>-<six hex>.md`, opening `<!-- replaced at … | reason: … -->`), each as a draft renamed into place,
so two writers at once lose nothing and a file that does not read is left as it is. Everything the vault makes in NyPi's
home is the user's alone (decision D133): files 0600, folders 0700, and an older home's own folder set so at start
(`Paths::secure_home`). A node, which depends on no store, writes its own whole files the same way
(`identity::write_private`). Measured: a 16,400-event ledger reads in 23 ms the first time and 9 microseconds after.

**Episodic memory** (`episodic.rs`, used as `nypi_core::memory`; decisions D30, D31, D33).
`~/.nypi/memory/memories.jsonl` holds `added`, `updated`, `recalled`, and `forgotten` events; a memory is `{id, text,
tags, kind (fact, preference, decision, event, person, commitment), importance, provenance, created, last_recalled,
recall_count, emotion? {valence, arousal}, embedding?}`. The agent uses the `memory` tool (`recall`, `remember`,
`update`, `forget`); a memory can be marked sensitive (health, money, loss, conflict), and one remembered as painful
and intense (valence <= -0.3, arousal >= 0.4) counts as sensitive. The prompt says to recall before answering about
the user, people, past decisions, or earlier work, and never to store secrets. `nypi memory` lists, searches
(`--explain` shows the factors), adds, forgets, and re-embeds. `remember` and `update` wait at most 250 ms for the
embedding (decision D105): a slower one is written without it, found by words, tags, and recency at once, and given
its vector by a background task when the embedding arrives (unless the memory was forgotten or changed meanwhile;
the backfill at the next start covers a process that ended first). A `bash` call reports progress only when its
output grew.

- **Embeddings** (`nypi-ai/src/embeddings/`, decisions D33, D112, D126). `memory.embeddings` is an ordered list of
  sources: the Gemini API (`provider: "gemini"`, `model`, `dimensions`) and OpenAI-compatible endpoints (`baseUrl`,
  `model`); either may name the variable holding its key (`apiKeyEnv`). The first that works is used, and one that
  fails is skipped for 10 minutes. Nothing runs in process. The default is Gemini alone: `gemini-embedding-2` at 768
  dimensions through `batchEmbedContents`, with the Google key the models use (`GEMINI_API_KEY` through the private
  lookup, or `auth.json`), sent in the `x-goog-api-key` header; without a key the source is skipped and memory is
  searched by words. Retrieval is asymmetric: `gemini-embedding-2` takes the task in the text (`task: search result |
  query: ...` for a query, `title: none | text: ...` for a stored text), the older text models take `taskType`.
  Every source returns unit vectors, and memory's sources, Gemini and OpenAI-compatible endpoints alike, are wrapped
  in `Centered` (`Embedder::centered`), which subtracts the mean of calibration texts asked of that source once per
  process and normalizes again, so the relevance scale below holds whichever answers. The calibration is the stores'
  (`nypi_vault::embed::CENTERING_TEXTS`, 24 generic memory sentences), handed in where the sources are made
  (`nypi_core::embedding::centered`); `nypi-ai` knows only how to center. Vectors are stored with their source's
  reference, which says whether they are centered (`gemini/<model>/<size>/centered`, `<model>@<url>/centered`), so
  different models, sizes, or centerings are never compared, and the backfill at start re-embeds what another source
  wrote (an endpoint's uncentered vectors from before D126 among them). The stores reach the sources only through the
  `Embed` trait of `nypi-vault`, which `nypi_core::embedding::StoreEmbeddings` implements.
- **Retrieval score** (decision D31; the blend of words and meaning is `ranking.rs`'s, which the vault's index uses
  too, decision D126) is gated: `score = R x (w_r + w_i*I + w_e*E + w_a*A)`, weights normalized
  (defaults 0.55, 0.20, 0.10, 0.15, `memory.weights`). R, relevance, is embedding similarity rescaled
  (`(c - 0.17)/(0.65 - 0.17)`, clamped) with BM25 keyword evidence adding to it (`R = s + (1 - s)*0.5*k`; keywords
  alone give `s/(s+2)`); below 0.15 a memory is dropped, so a vivid or important memory never surfaces for an unrelated
  question. Keywords are characters, bigrams, and English words stemmed conservatively (Porter step 1 only), without
  lone Chinese particles. I is importance; E the recorded arousal; A the ACT-R base level over creation and recalls
  (τ a year for preferences, people, and decisions, 90 days for facts and commitments, 14 days for events), squashed
  as `A/(A+1)`. Recall shows the factors; a test fixture pins the ranking's contract.
- **The memory valve** (decision D32, `valve.rs`). Before every prompt (the worker's and chat's) the valve ranks
  memories against the message with no model call (embedding with a 2 s limit). A message of eight words or more is also ranked by its keyword form; one of twelve characters or fewer is ranked by words alone, without an embedding unless its draft's vector is kept (decision D113). It reads the situation from the
  wording (`task`: a request, a question, code or a path; `light`: laughter, jokes, playful emoji, in English and
  Chinese) and attaches a memory when its score reaches 0.25 for a task or 0.45 for casual talk, up to 3 per message,
  in a `<recalled-memories>` block on the user message. A sensitive memory in a light moment, or one already attached
  in the visible conversation, is held back. Each decision with matches is a `memoryValve` pulse (surfaced, held and
  why, factors). Settings: `memory.valve` (`enabled`, `taskThreshold`, `casualThreshold`, `limit`).
- **Recall while typing** (decision D34). A task subscribed to `typing` pulses runs the same recall on the newest
  draft and publishes `memoryHint` (at most 2) when the memories that would clear the valve change; the TUI shows them
  in the input box's border, RPC clients get `memory_hint`. The draft's query vector is cached (the last 8) for the
  message when it is sent. A preview is not a recall. Measured: the hint appears about 0.55 s after the last key.

**The user portrait** (decision D35, `portrait.rs`). `~/.nypi/portrait/portrait.jsonl` holds traits `{id, category
(identity, value, goal, style, preference, dislike), text, evidence [{quote, pulse, session, at}], shown}`. After each
turn, when the user's new messages hold at least `portrait.minWords` (6; CJK characters count one each), one
background, tool-free call (`portrait.model`, default the agent's) proposes `add`, `revise`, or `remove`, each quoting
the user verbatim; the harness keeps a change only when a quote is found in those messages, which gives the trait its
provenance down to the pulse. A contradiction removes the old trait and adds the new one. Limits: 40 traits, 8 quotes
each. It keeps out one-off requests, specific facts, anything sensitive, and secrets. The portrait is a `<portrait>`
section (by category, each category's in the order they were first seen, at most 2,500 characters, each trait with
its category and no count, so the prompt does not change when a trait is seen again; decisions D104, D135; when they
do not all fit, the ones shown more go first, counted no further than three) for the worker, chat, and the Principal; a trait shown three
times or more takes no new evidence unless its wording changes; delegated specialists
neither read nor learn it, and sourced prompts never teach it. `nypi portrait` lists, `show`s, and `forget`s traits;
`portrait.mode` is `auto` or `off`.

**The vault** (`vault.rs`, `index.rs`, `store.rs`; its tools are `nypi_core::tools::vault`, decision D126;
`~/.nypi/vault/`). Lucia's own Markdown notes, apart from any the
user keeps, in a fixed layout made when it opens:

| Folder | What it holds |
|---|---|
| `00-inbox/` | What came in, to be sorted (the webhook's notes) |
| `10-workspaces/` | One folder per substantial task: `brief.md`, `findings.md`, `report.md` (an earlier round's as `report.round-<r>.md`), other notes |
| `10-projects/` | One folder per goal's campaign, with `plan.md` (§4.6) |
| `20-playbooks/` | How something is done |
| `30-entities/` | Projects, systems, devices, people |
| `90-archive/` | Finished workspaces by month |
| `attachments/` | Files copied in, and what the user attaches to a message (§4.2.8) |

- It is inside NyPi's home, closed to every subprocess, so no shell command can damage it. The agent reaches it only
  through six in-process tools: `vault_search`, `vault_read`, `vault_write`, `vault_list`, `vault_attach`,
  `vault_archive`. `Vault::resolve` checks every path: relative to the vault, one component at a time, no `..`, no
  symlink on the way, never the index's own files. `vault_attach` copies in only what `Protected` lets be read (the
  tool holds the runtime's `Protected` itself);
  `vault_write` refuses a note that looks like it holds a raw secret, naming the line and a masked form of the value
  (at most its first three and last two characters, and its length; `find_secret_hit`, decision D104). A URL's
  scheme, host, and path are never taken for a key, but a password in it and its query and fragment values are
  checked; a path of short segments (`org/model-name`, `/var/lib/app/out.json`) is not a random string. Notes are
  capped at 256 KB, attachments at 32 MB (a user's upload at 20 MB). An attachment is read back only by
  `Vault::read_attachment` and `attachment_head` (decision D141): a file directly in `attachments/` as `attach` names
  it, opened without following a link, a regular file, within the bound the caller gives.
- **The index** splits each note along its `#`, `##`, and `###` headings into chunks of at most 1,200 characters,
  addressable as `path#heading-slug`; frontmatter gives `title`, `kind`, `tags`, `status`, `aliases`, `updated`; and
  `[[target]]` and `[[target|alias]]` links resolve by path, file name, title, or alias into a forward and a back graph.
  A search scores chunks as memory does, keeps each note's best chunk, then follows links one hop from the five
  strongest hits (a linked note with relevance of its own gains `1 + 0.6x` the hit's score; one with none comes up at
  0.35 of it, marked as linked), so a project brings its servers and playbooks. The notes are the truth;
  `.index.jsonl` keeps only vectors (with model and text hash) and file fingerprints, so a chunk is embedded again only
  when its text changed. A write through the tool is indexed before the call returns. A search never waits on
  embedding (decision D113): it refreshes the index from the files, starts the embedding of what has no vector yet
  in the background (64 chunks in one request, one such job at a time), and waits at most 3 seconds for its query's
  vector before ranking by words alone; less when the harness says so in the call's context
  (`ToolContext::wait_at_most`, set by chat's lookups to 800 ms, decision D114), never from the model's arguments
  (decision D126). Memory's `recall` waits the same way.

**The asset registry** (`assets.rs`, `~/.nypi/assets.jsonl`, tool `asset_manage` in `nypi_core::tools::assets`): accounts, servers, domains,
subscriptions, identities, and deliverables Lucia looks after, each with a steward (user or agent), a non-secret
identifier, renewal date, notes, and `secretRefs`. The model reads it, so it refuses any field that looks like a raw
secret and any secret reference that is not a handle.

**The secret store** (`secrets.rs`, `~/.nypi/secrets.enc`). Values named by opaque handles, `cred://<scope>/<name>`,
each sealed with ChaCha20-Poly1305 (`ring`) under a random 96-bit nonce, the handle bound into the seal, the file
written whole with mode 0600. The master key is kept apart: in the login keychain on a Mac with the default home
(`sh.nypi.secrets`, written through `security -i` so it is never an argument), otherwise in the user-only
`secrets.key`. Only storing a first secret makes a master key (decision D133): finding one never does. The keychain's
answer is found, missing, or unavailable (locked, denied, no answer), and only missing means there is none: an
unavailable keychain is an error that says how to unlock it, and a store that holds secrets whose key is gone is an
error too, never given a new key that would orphan them. A move and a standby copy keep to the same rule. Neither file
is readable by any tool. The user manages it: `nypi secrets set <scope>/<name>` (typed unseen or piped), `list`
(handles and times), `rm`.

- **Brokered use** (`tools/http_request.rs`). `http_request` takes `auth` as `{type: bearer, cred}`, `{type: header,
  name, cred}`, or `{type: basic, username, passwordCred}`. The Inspector asks before a credential is used unless
  `approval.trustedCredentials` trusts that scope for the host. The harness opens the secret, sets the header, and
  passes everything that comes back through `SecretScrubber`, which replaces every stored value, raw, base64,
  JSON-escaped, or percent-encoded, and the `user:password` form (one pass over the text, the longest match first, its
  own markers never scrubbed again; decision D133), with `[REDACTED:cred://scope/name]` before it becomes a tool
  result, session entry, or audit record. At most 2 MB of a body is read, and it is scrubbed before it is cut (decision
  D134). Redirects are not followed; a secret typed into a header by hand is refused,
  and so is a raw secret in the URL or the body (decision D125): a credential is named by its handle in `auth`. A
  response to a request without `auth` is scrubbed the same way.
- **Where scrubbing is enforced** (decision D125). Not by each tool alone, but where everything passes: the
  Inspector's observer (`ToolObserver::finished`), the first of every run, scrubs each tool result (its text and its
  `details`) before the model, the session, the audit log, the ledger's or the citations' observer, or a front end
  sees it, so `bash`, `read`, `mcp__*`, command tools, a coding agent's calls, and the rest are covered alike;
  `AuditWriter::write` scrubs every record; a `SessionStore` given the home's scrubber (`scrub_with`) writes no secret
  to its file. A record is scrubbed as a value, before it becomes JSON text (`SecretScrubber::scrub_value`,
  `scrub_json`): in the text a secret holding a newline, a quote, a backslash, or a tab is escaped and would no
  longer match, and a replacement made inside it could break the record. The tools that write what Lucia keeps
  (`memory`'s `remember` and `update`, `self_prompt`, `goals`) refuse a raw secret as the vault and the asset
  registry do (`find_secret_hit`, which looks at every mention of "bearer", not only the first).
- **`LiveScrubber`** (decision D87). The planes' logs and the board scrub through a scrubber that notes `secrets.enc`'s
  modification time and size and reloads the store only when the file appears or changes (asking for no key while
  there is none), so a secret added to a running hub is scrubbed from the next line written. A process holds one per
  home, taken from `shared::live_scrubber(home)` (keyed by the home's real path) and let go with its last holder
  (decision D124); nothing outside `nypi-vault` makes its own. A store that cannot be opened or read is not taken as
  empty (decision D131): the scrubber keeps the last good one and tries again after five seconds. Nor is one whose
  entries do not open (decision D133): when none opens it is an error, and when some do not, what the scrubber knew of
  them is kept. What is written beside the logs is scrubbed the same way since D133: a task's brief, a portrait pass,
  a reflection, a specialist's experience, chat's history, and the output of the user's own `!command`.
- Other credentials: the Telegram bot token can be a handle (§4.8); the webhook's secret is one.

<a id="task-ledger-and-watchdog"></a>

### 4.5 Tasks: ledger, watchdog, specialists, delegation

Lucia is a chief of staff, not only a doer (principle B2), and no task may stop silently (principle B6).

**The task ledger** (decision D22, `ledger.rs`). `~/.nypi/tasks/ledger.jsonl` is an append-only event log; each line
is synced before the step it announces, and a task's state is the fold of its events. Only the harness writes it.

- States: `Planned`, `Running`, `BlockedOnUser`, `Done`, `Failed`, `Cancelled`, `Stalled`, `Waiting`.
- Every run of a runtime is a task: `created` (goal, full prompt, owner, origin, session, working folder and device,
  pid, the pulse that started it) and `running` are written before the model is called; the run's status sets the end
  state. Other events: `titled` (the task's name in lists, decision D116: the Principal's `title` for a task it
  starts, else `ledger::short_title` of its text, one line at most), `campaign` (`goal_id`, `spawned_by_activation`,
  §4.6, and the causal trace the task is of, `traceId`, decision D121), `workspace`, `toolStarted` and
  `toolFinished` (written around each call, so a crash leaves exactly which calls were cut off), heartbeats (at most
  every 30 s while streaming, and every 30 s whatever the run does), `reopened` (a send-back round of the same task,
  decision D129), `resumed` (with the pulse it began with), `dispatched`, `waiting`, and `rated`.
- **Rounds** (decision D135). A task's record keeps every pulse that began a run of it (`pulses`: its start, its
  resumes, its rounds; `pulse` is the latest start or round), and how its brief said it is reviewed
  (`review_policy`). `reopened` counts its attempts afresh, so the interruptions of one round never end another;
  `resumes` counts them all. What says how a task stands to a reader (`inspect_task`, `inspect_system`, the trace
  graph, the board) is `TaskRecord::standing`, so one whose process is gone reads as interrupted everywhere.
- **Interrupted tasks.** A task is interrupted when it is not finished and its pid is gone. When its session opens
  again it resumes: `resumed` (attempt n+1), every unanswered call of the last reply gets an error result
  ("Interrupted: ... not run again", or "Not run"), an errored half-reply is dropped, and the run continues from the
  transcript. After `RESTART_LIMIT` (5) attempts in one round the task fails instead. `nypi tasks resume <id>` opens a task's
  session and runs it to the end, or leaves it to the hub when the conversation holds it.
- **What a waiting task waits on** (decision D150). `Waiting` names the schedules the run set to bring the agent back
  (`schedules`), and the watchdog judges it by one rule (`watchdog::check_waiting`): one of them fired, the task
  continued; none of them still pending, it is abandoned. Nothing else is waited on: the tokens and predicates of
  decisions D75, D79, and D129 (another task, an approval, a join, a race) had no writer left. A line an older
  version wrote may still carry its predicate (`on`), which is not read; its ids are, and one that names no schedule
  (a task `t-…`, a background specialist `d-…`) counts as gone, so such a task is handed to the user as Blocked.
- `nypi tasks` lists open tasks (`--all` for finished), `show <id>` one with its trace, `cancel <id>` closes one.

**The watchdog** (decision D23; rules in `nypi-core/src/watchdog.rs`, acting in `nypi-hub/src/watchdog.rs`). A
module of the hub: the hub or a terminal's own hub checks the ledger every `watchdog.intervalSeconds` (60), and the
supervisor does while no hub runs, one process per round behind `run/watchdog.lock`; a round over two minutes is
abandoned. Per open task:

- alive, running, and silent for `stallSeconds` (300) of the machine's awake time: `Stalled` with one alert; a later
  heartbeat puts it back. Silence is counted awake (decision D143, `nypi_core::awake`): whoever runs the rounds (the
  hub's loop, the supervisor) keeps an `AwakeClock` and looks at it before each, the wall-clock time the machine
  slept is taken out of a heartbeat's age, and for `WAKE_GRACE` (90 s, three of a task's heartbeats) after a wake or
  a clock set no task is found stalled, since the task's own heartbeat timer stood still through the sleep as the
  watchdog's did. A one-off round (`nypi watchdog`) has seen no sleep and reads the wall clock as it is;
- `Waiting`: judged by the schedules it names. Done ("continued by schedule ...") when one fired, since the work
  went on as that schedule's own task; nothing while one is pending; `BlockedOnUser` with an alert when none is
  pending and none fired (all cancelled, or an older ledger's wait on something that is no schedule);
- `Running` with a `Continuing` note and no way back: the user is alerted once while its process lives, and it is
  resumed once the process is gone;
- its process died: after `resumeAfterSeconds` (120), so a user restarting NyPi resumes it in place, it is dispatched
  once to the hub as an order (§4.7);
- past the restart limit, without a session, dead for `giveUpAfterHours` (24), or dispatched three times without any
  process taking it over: failed with an alert.

Alerts go through the Inspector and the outbox, each beginning with its status keyword, and name the task by its
title (`TaskRecord::title`, decision D116: the Principal's, or the one made of its text past a coding agent's standing
preamble), on one line and at most 160 characters, never by the text it was handed (decision D143). `nypi watchdog`
runs one round.

**Specialists** (decisions D24, D129, `specialist.rs`). Long-lived agent profiles in `~/.nypi/specialists/<name>/` or
a trusted folder's `.nypi/specialists/<name>/` (the folder's wins): `profile.json` (description, domain, model,
thinking, tools), `instructions.md`, and `experience.md`. Every finished run appends a line to the experience log, and
the newest 40 entries are part of the next briefing. A specialist is a runtime with its name as `agentName`, so its own
self-prompt layer, model (the runtime's that starts it without one), thinking level, and tools, with its instructions
and experience appended. It asks the same approver as whoever started it and forwards its alerts, and has no
`delegate` tool, so specialists are never nested.

- *Where it works.* A worker delegates to one (`delegate`, below), and the Principal may start a task on one
  (`TaskBrief::specialist`, §4.2.4): the same profile either way.
- *Not a specialist any more.* An agent CLI (Codex, Claude Code) run from an argv template was a specialist kind until
  decision D129. A coding agent now carries a task as its runner over ACP (`tasks.acpAgents`, §4.2.4), inside the
  sandbox and the Inspector's gate, and a program is a command tool (`commandTools`). A profile that still says
  `"kind": "external"` is refused when the roster loads, with that advice, and never runs.
- `nypi specialists` lists them; `show`, `new <name>`, and `run <name> <task>`.

**Delegation** (decisions D25, D41, D129; `delegate.rs`). When the roster has someone in it, the agent gets `delegate
{ specialist, task, cwd? }` and a `<specialists>` section, with the rule that professional work in a specialist's
domain goes to that specialist and that the agent reviews the report. A small change it already understands (about 20
lines or fewer in one or two files, nothing left to design) it makes itself. Each delegation is a child task of the
agent's current task, and the call waits for its report, its tool calls streaming as the call's progress. Work that
should run beside other work, or several ways to one answer at once, is the Principal's to start as tasks of the pool,
where it is tracked, steered, and reviewed.

- *Where.* A specialist works at the run's focus (which the call carries), on another device too, through the same
  routed tools.
- The result names the child task and its status, lists the last tool calls, quotes the report with the specialist's
  citations renamed (`[analyst:t1]`), and ends with an instruction to verify what can be verified. A Failed
  delegation is an error result.

### 4.6 Goals and campaigns

The user's short-, medium-, and long-term goals live in `~/.nypi/goals.md` (decision D26, `goals.rs`): Markdown the
user edits freely, one checkbox line per goal under `## Short` / `## Medium` / `## Long` (or 短期 / 中期 / 长期),
with optional ` · next: … · due: YYYY-MM-DD · dir: … · vault: 10-projects/<slug>` fields and a hidden
`<!-- g-xxxxxx -->` id (a goal written by hand gets a stable id from its text).

- Open goals (up to 25) are the worker's `<goals>` section, with the rule to relate work to them.
- The agent changes them only through the `goals` tool (`list`, `add`, `update`, `done`, `reopen`), which edits single
  lines and saves the previous file with the reason in `goals-history/` (`atomic::replace_with_history`, §4.4: under
  the file's write lock, so two changes at once both stand); the guard blocks `write` and `edit` on it. A
  goal is added only when the user states one. `nypi goals` shows the file; `add`, `done`, `reopen` edit it by hand.
- The goals are advanced, unasked, by the Global Duty Review (§4.2.6, decision D145), whose third duty they are;
  nothing reviews them on a timer of its own. `nypi goals review` asks for a review now that takes the goals first:
  the `goal-review` prompt follows the review's opening line (deadlines first, then the goal untouched longest; one
  milestone advanced as a finished, checked draft). A milestone whose decision already waits on the user is not asked
  about again, and its goal is not left alone for that (decision D146): the review takes another milestone of it, or
  the deeper work that would put the user ahead on it (a harder check, a tested patch branch, a draft for its next
  stage).

**Campaigns** (decision D85, `campaign.rs`). A goal may name its project folder, ` · vault: 10-projects/<slug>` (the
`goals` tool takes only one folder under `10-projects/` that `Vault::resolve` accepts). Its `plan.md` is the campaign:
frontmatter, `## Objective`, `## Workstreams & Milestones` (`[ ]` open, `[~]` under way, `[!]` blocked, `[x]` done),
`## Key Decisions`, `## Linked Notes`. The Principal keeps it; `principal.md` teaches the shape. The tiers below a goal
carry it:

- `start_task` takes `goal`, so the brief has `goal` and `spawned_by_activation`; the runtime records both in the
  ledger as a `campaign` event when the task begins (`TaskRecord.goal_id`, `spawned_by_activation`).
- A task for a goal sees the goal's `plan.md` as `<project_plan>` (cut at 6 KB) above `<task_workspace>`, read again
  every turn. A task with no goal carries nothing.
- A schedule the Principal adds takes `goal` too, recorded with the activation that set it (`Schedule.goal`).
- The decision journal's `goalsTouched` lists the goals an activation started tasks for, set schedules for, or
  changed. Which schedule a call added and which goal it changed are read from the result's `details` (`schedule`,
  `goal`), as the task a call started is (`task`, which the activation's story keeps on its `toolResult` and the
  board links by), never from the words of a reply (decision D150).

**Draft-first work** (decision D144). Work nobody asked for just now (Global Duty Reviews, schedules) advances
a milestone only by leaving something finished and checked, never by another read-only audit: `principal.md`,
`principal-idle`, and `goal-review` have a worker make the change where nothing of the user's moves until
they say yes. In a git repository that is a branch of its own (`nypi/<short-name>`) in a separate git worktree beside
the user's checkout, with the full build, lint, and tests run there, never the checked-out branch, the working tree,
or `main`, and never a push or a merge; elsewhere, a draft beside the original (`<name>.draft.<ext>`, or `drafts/`).
The finished draft is reported with `choices` (merge it, keep it, drop it). Work already done is not done again while
nothing has changed since (no new commits or files), and a decision already waiting on the user is not asked about
again; neither ends a review, which goes on to another milestone, another goal, or its fourth duty (decision D146).
`worker-rules` says the same from the worker's side: no push, merge, or switch of the user's branch unless the brief
asks, and a change reported done only with the checks that prove it.

**A goal's place on disk** (decision D144). The board's `GoalCard.spot` is the goal's project folder as a chat turn's
focus reads (`folder`, or `folder on device`): the `dir:` the goal names, else where the newest task that served it
worked in a project folder (not the user's home, the root, or inside NyPi's home). The board's composer offers it as
a place (§4.10).

**The goals' two clocks** (`campaign::clocks`). Every open goal is read on two clocks: its *deadline* (days until it
is due, or past it) and its *neglect* (days since a task last served it, or since it was set), with the first item
of its plan under way or open and the items marked `[!]`. They head the Principal's `<situational_radar>` for every
activation, and a Global Duty Review reads the goals there and nowhere else (decision D149); its third duty says how
(`principal-idle`): urgent or overdue deadlines first, then the active goal untouched longest, so no goal starves,
and the Principal tells the user through chat when only they can unblock one. The clocks order the goals; when a
review runs is another pair of clocks (§4.2.6).

### 4.7 Hub, supervisor, and jobs

**The hub** (decision D64, `nypi-hub/src/daemon/`). `nypi hub run` is Lucia as one process that is always there. It
holds the one conversation (§4.2.1), working in `hub.cwd` or the user's home, and listens on `run/hub.sock`, a
user-only Unix socket, speaking the RPC protocol of §3.8 to any number of clients: every client's lines feed one
command stream, and every record goes to every client, so a client that leaves stops nothing. A client is greeted with
`daemon_hello` and shown the approvals still waiting. At start it resumes what its last process left, runs the
channels (§4.8), the scheduler and watchdog rounds, the register of nodes on `run/nodes.sock`, and machines' links
directly on `hub.listen` and through the relay at the entry (§4.9), and writes `run/hub.json` (pid, start, beat,
clients, busy) every 15 s of awake time, looking at the clocks every 5 s and beating at once when they jumped (the
machine woke, or its clock was set; decision D143), so a wake leaves its wall-clock `beat` stale for seconds, not for
the rest of an interval that stood still in sleep. What the service starts ends with it, whether it is stopped or handed over (decision D130):
the channels stop on a token of the service's own, since a move does not cancel the hub's shutdown; an interface's
connection and a node's on `run/nodes.sock` are held by the task that took them; the machines' side (the listeners,
the direct addresses, mDNS, the registration at the entry) is one task dropped whole, and a link's writer and the
registration's pings end with what they serve. Only the links machines already have stay the hub's to close
(`LivePeers`): a move's own link must outlive the service; every other machine link the service took ends with it, so
none keeps the conversation alive, and `run/links.json` is written whole under its lock. A normal stop halts the
conversation's thread and the jobs as a handover does, and the thread first stops the user's running shell command, so
its end never waits on one (decision D132). A command expanded from `/skill:` or `/mcp:` runs at the focus of the
message that named it, behind either kind of planes; whether a review is under way is asked of the Principal itself
(`PrincipalHandle::reviewing`), so the shell keeps no flag that could outlive it. The board the hub hosts is started after the hub's
logging is on, so its first lines reach `logs/hub.log`. Every long-lived process says what it is in `run/` the same
way (`nypi_vault::process_status::ProcessStatus`, decision D126): a JSON record with its `pid`, when it `started`, and
fields of its own, written whole through a draft of its own and renamed, readable by the user alone; a process changes
its record in memory and writes it, never reading the file back. A pid alone names no process: after a crash or a
reboot another program may have it. Each record is written with when the system says its process began
(`processStart`), and a record is of a running process, and is signalled, only while the process with that pid began
then and is this user's (decision D133, `process_status::Process`); one without it (an older NyPi's, or NyPi.app's)
only while that pid is a NyPi program's. The hub (`hub.json`, with its `beat`), the supervisor (`supervisor.json`,
with its `lastRound`), the board (`board.json`), a node (`node.json`), and the relay (`relay.json`) write theirs;
NyPi.app writes `app.json`, which the hub and the updater read as `AppStatus`. `nypi send <text>` gives one message;
`nypi attach` is a conversation (`/approve`, `/deny`, `/abort`); neither holds a runtime.

Whoever can connect speaks as the user, so the agent's tools must not: the sandbox denies connecting to any socket in
`run/`, the guard refuses `nypi send` and `nypi attach`, and the hub traces each peer's process tree and turns
away one it started itself, with an alert (`daemon/peer.rs`; the bridge socket does the same).

**The supervisor** (decisions D60, D93, `nypi-cli/src/supervisor.rs`). `nypi supervisor` is a process with no model
and no session that keeps running whatever this machine is: each round it reads `instance.json` (§4.9). On a node it
keeps `nypi node run` there and does no rounds of its own (they are the hub's); on a stopped instance (`down`) it runs
nothing; with `relay.enabled` it keeps `nypi relay run` beside whichever it is (decision D94; judged by `run/relay.json`,
or the bare `run/relay.pid` a relay of before D126 wrote);
on the hub, and on a machine that is neither yet and runs no relay, it keeps the hub there: it waits on the hub as its
child and reads its heartbeat every round; no process means start it, and an exit is acted on at once. A process whose
beat is older than 90 s is killed and started again only once it has stayed so for another 60 s of awake time
(`HUNG_CONFIRM`, four of its beats, three rounds' looks), its pid and beat unchanged, with no wake between (decision
D143): killing a live hub cuts off every task it runs. A laptop's sleep stops the monotonic clock (`Instant`, and every
timer) but not the wall clock the beat is written in, so the supervisor's round can come before the hub's next beat
after every wake, a Power Nap's `DarkWake` included; each round looks at both clocks together (`nypi_core::awake`), and
a round that sees them jump starts any confirmation again, takes no verdict on a pending update, and leaves the hub
its rounds. A
start after the hub was seen running raises a warning; three starts in ten minutes raise an error naming
`logs/hub.log`, and the hub is then left alone for five minutes. It keeps the board the same way (judged by the
process named in `run/board.json`); a board the hub hosts marks that file `hosted`, and its pid, the hub's, is never
signalled as a board's, by a hub starting beside it or by a move (decision D132). While no hub is there to do them (none enabled, its process gone, or its hang
confirmed) it also does the rounds itself: every 30 s the scheduler's (never a review: its clocks are the Principal's), every watchdog interval
the watchdog's, and the outbox's retries; a hub it has just started is given its 60 s of startup grace first, and a
running hub whose beat is stale only on the round that sees a wake or while its hang is being confirmed is taken as
there, so those rounds never run beside a hub that is coming up or catching up. A service
it started and stops gets SIGTERM, then SIGKILL after ten seconds (decision D125), and when several are stopped they
are stopped side by side, so the whole takes ten seconds and not forty (launchd kills a supervisor that has not ended in
twenty; decision D136); a hung one it kills in a round is
reaped, or waited on for up to five seconds, before its replacement starts, so the new one finds its socket and port
free (decision D132). It reads the
settings again every round and writes `run/supervisor.json`, which `nypi status` reads, and NyPi.app too: both take a
supervisor for alive by its `lastRound` (within three minutes) and a live pid, never by the file's time. When the mode changes between
rounds, what the old mode ran is stopped before the new mode's services start. `nypi hub up` and `nypi node up` copy
the binary to `~/.nypi/bin/nypi` and install the service: on macOS the LaunchAgent `dev.nypi.supervisor` (start at
login, restart on exit, log in `~/.nypi/logs/supervisor.log`, only `PATH` and a non-default `NYPI_HOME` in its
environment), on Linux the systemd user unit `~/.config/systemd/user/nypi-supervisor.service` (`Restart=always`,
enabled with `systemctl --user`; `loginctl enable-linger` keeps it running while logged out). The `down` of the last
service on a machine (`hub`, `node`, or `relay`) removes it, and stops every service the machine runs (the hub, the
board, the node, the relay) by the pids their files record. When the running `nypi` is inside NyPi.app
(`<app>/Contents/MacOS/nypi`, decision D103), the LaunchAgent runs that binary instead of a copy, names the app in
`AssociatedBundleIdentifiers` (`dev.nypi.app`, so *Allow in the Background* shows NyPi with its icon rather than
`exec`), `~/.nypi/bin/nypi` and `~/.local/bin/nypi` become links to it, and the app is opened in the menu bar. A hub from before decision D100 wrote
`run/daemon.json` instead; while there is no `run/hub.json`, stopping the services and removing the last one look
there too, so the first update stops it (`heartbeat::running_pid`).
`NYPI_SERVICE=off` keeps `up` from installing anything. `hub.enabled: false` keeps the supervisor to its rounds;
`board.enabled: false` to the hub. A terminal says at startup when no supervisor is alive. A hub that beats
while its run is stuck is not restarted (the stuck-run rule of §3.6 ends such a run instead).

**Updates** (decision D98; `nypi-cli/src/release.rs` for the manifest, its signature, and versions, there since
decision D126 because only the program updates itself; `nypi-cli/src/update.rs` for the rest; the default repository
is `UpdateSettings::default_repo`, with the setting). Each release of the public repository (`update.repo`, by default
the `repository` of `Cargo.toml`) carries `nypi-<version>-<target>.tar.gz` per target, `SHA256SUMS`, `manifest.json`
(the version, its tag, and each archive's file, size, and SHA-256), and `manifest.json.sig`, an Ed25519 signature over
the manifest's exact bytes. They are fetched from the release download URLs (no API, no token), over HTTPS only. The
release key's public half is built in (`release_public_key()`: `NYPI_RELEASE_PUBKEY` at build time, else
`DEFAULT_RELEASE_PUBLIC_KEY`, where the maintainer pastes it so a build from source checks official releases with no
environment; a build without either takes a release only by hand, with `--allow-unsigned`, which `--check` takes too).
`nypi update` checks the signature before anything else, compares versions (`major.minor.patch` and a pre-release,
ordered as SemVer 2.0.0 §11: `rc.10` after `rc.2`; an older one only when `--version` names it on this machine: a
background update and one another machine carries here are always newer, and a manifest is of the version that was
asked for, since an older release's is as validly signed; decision D133), downloads the archive for this build's
target (`NYPI_TARGET`, from `build.rs`) to `~/.nypi/bin/.staging/` while hashing it, refuses it unless its size and
SHA-256 are the signed ones, unpacks only its `nypi` (an archive with a path that leaves it or a link is refused
whole, as is one over 512 MB, over 2 GB unpacked, or with more than 20,000 entries; a manifest and its signature are
read to 1 MB; a tag or file name is one plain name; a redirect never leaves HTTPS; decision D133), runs it with
`--version` (five seconds, and it must say `nypi <version>`), copies the installed binary to `nypi.prev`, writes
`run/update-pending.json`, renames the new binary over `~/.nypi/bin/nypi`, and restarts the supervisor (`launchctl
kickstart -k`, `systemctl --user restart`). Each step that changes the installation is a rename, and nothing changes
until every check has passed. One process at a time changes what is installed (`run/update.lock`), and an update over
one not confirmed yet leaves `nypi.prev` the last version that held (decision D133). While an update is pending, the
supervisor's first round stops every service of the machine once (its own children and the processes an earlier
supervisor started, by the pids their files record: a restart of the supervisor alone leaves them on the old binary)
and starts them again on the new one, the update's clock starting then (`restarted` in the pending file, decision
D99); every start of the supervisor itself is counted (`supervisorStarts`), and past three, with a previous binary
there, the supervisor puts it back before anything else, tells the user, and ends, so a binary that fails before the
rounds is rolled back too. The supervisor keeps an update once every service of the machine has been up for 30 seconds
together (`lastApplied` in `run/update-state.json`), and when one keeps stopping or none is up within 90 seconds it
stops its services, renames `nypi.prev` back, blocks that version for background updates, tells the user (`Failed:
update to vX did not stay healthy; rolled back to vY.`), and ends, so its service manager starts it again on the old
binary. `nypi update rollback` does it by hand. After either, what still runs the version that went is stopped once,
the supervisor, its services, and a running NyPi.app (`run/update-restart`, decision D133). In the background
(`update.mode`): `notify` (the default) checks every `checkIntervalHours` (6), with an offset of each machine's own
and the manifest's `ETag`, and tells the user once per version; `auto` puts a release in place only when the machine
is idle (an automatic update that fails is told once for that version, never failed silently at every check) (no
activation of the Principal active, suspended, or queued, read through `principal::saved_status` from a live process;
no task running; no call or ACP session under way on its node, which lists its sessions as `acp:<id>` among what it is
running) and within `autoApplyWindow`. The check runs beside the rounds, one at a time, and a later round takes its
result, so a slow network never holds up a heartbeat or a stop (decision D125), and a machine that runs the relay is
only told unless `autoRelay` is set. A fleet: `nypi update --node <name>` asks a connected node (`ToNode::Update`),
which waits up to a minute for its calls to end (a node still busy then says so and changes nothing, decision D134),
checks the release itself against its own key, answers `updated`, and starts again; `--all`
updates the nodes one by one, each back on the new version before the next (a node that runs the relay only with
`--include-relay`), stops at the first that fails, and the hub last. Both run in the hub (a personal node's admin
command, or the hub's own socket), never for an exec-only machine. `nypi --version` says the version, target, and
commit (`NYPI_GIT_SHA`, which `build.rs` takes again whenever `HEAD`, the branch it names, or `packed-refs` changes);
each node's version is in its report, `nypi devices`, and the board. The agent cannot run `nypi update` (the guard),
and `~/.nypi/bin` is in `Protected`'s home.

**NyPi.app's updates** (decision D103). On a Mac the release archive holds `NyPi.app/` (the Swift app as
`Contents/MacOS/NyPiApp`, which a case-insensitive disk could not tell from `nypi`, and the Rust binary as
`Contents/MacOS/nypi`); an archive with a top-level `nypi` is still read. The app is unpacked whole under the same
checks (no path that leaves, no link, nothing but files and folders, an app without `Contents/MacOS/nypi` refused),
its `nypi --version` checked, its quarantine cleared, and it is placed where the installed one is (else
`/Applications` when the user may write there, else `~/Applications`) by renames: the new app beside the target, the
old one to `~/.nypi/bin/NyPi.app.prev`, the new one into place, the links repointed, the LaunchAgent's file rewritten,
and a running app restarted. Rolling back (`roll_back_failed`, `nypi update rollback`) renames `NyPi.app.prev` back,
or, where the first app replaced a plain binary, puts `nypi.prev` back and the plist with it. A plain archive is
refused on a machine that runs the app. While `run/update-pending.json` was written in the last ten minutes, the app
starts no service of its own (`bootstrap` waits and looks again), so it never races the supervisor and its service
manager through an update; a file older than that has no supervisor working on it and is not waited on. Linux keeps
the single binary.

**Jobs** (decision D67, part 3; `jobs.rs`). Work no conversation asked for comes back from the scheduler's and the
watchdog's rounds as an `Order` (`Prompt`, `Resume`), and `Jobs` carries it out inside the hub; no second
`nypi` is started. In the hub a fired prompt goes into the conversation as a sourced prompt with the schedule's
focus, and an interrupted task of the conversation is resumed by it. Anything else is a job thread: a `Thread` on a
runtime of its own (`Role::Job`), without a chat module, not attachable, closed when its run settles, its result told
as every unwatched run's is. One job works in a session at a time. A job at a
folder on a device runs only while that device's node is connected; otherwise the user is told. A hub that is not the
always-on one (a terminal's own, the supervisor, `nypi schedule tick`, `nypi watchdog`) first offers a fired prompt to a
running hub and otherwise carries it out itself; a job a terminal's own hub runs ends when the terminal closes,
and is then taken up again as interrupted.

### 4.8 Channels and notices

**Channels** (decision D81, `nypi-hub/src/channels/`). A channel is a way things reach Lucia, and she the user, that is
not an interface somebody sits at. It implements `Channel`: `name`, `run` (hand what comes in to the conversation
through a `Port`, until shutdown), and `deliver_notice`. It holds no model, session, or tool: what it takes in
becomes a command for the conversation, under the conversation's rules. `Channels::from_settings` makes the ones the
settings turn on, and the hub runs them. The hub hands its channels to every notifier it makes (`notify::Outlets`,
decision D128), in place of a table of the process's: a notice of the hub's goes through them first, and one posted
with no notifier waits in the outbox for a process that has one. A command a channel sends through its `Port` is the
channel's: what it starts or steers, the channel relays to the user, and the pump does not tell it a second time.
The pump and the channels follow that per exchange, by its trace (§3.8, decision D136): a schedule's task that settles
while a channel's exchange is open is still told and ends nothing, what came of two requests at once goes to whoever made
each, and Telegram sends a reply to the chat that asked. What an exchange of a channel's leads to (a lookup's second
reply, a stimulus it streamed, its task's end or report) is not told again as a notice. Telegram sends notices off its main loop, held by that loop, so a slow Bot API never holds up the
conversation's records; a notice counts as delivered only once the Bot API took it, so one it refused stays in the
outbox. Every notice is scrubbed by the home's `LiveScrubber` before it is kept in the outbox or sent, and the
notifier's webhooks share one HTTP client, which follows no redirect (decision D136): a notice and its headers go to
the address the user wrote and to no other. With `chat.review: "off"` a pool task's own settlement is the report for
the chat or the `nypi send` whose message led to it, and for no other. The inbound webhook decodes and files material on the blocking pool, and its
connections end with the channel; Telegram's bridge socket closes when its channel stops.

- **Telegram** (`channels/telegram/`, decision D91). The bot token is `channels.telegram.botTokenSecret`, a handle in
  the secret store (`nypi secrets set channels/telegram`, then `cred://channels/telegram`), with `TELEGRAM_BOT_TOKEN`
  from the env files as the fallback; `channels.telegram.enabled` (on) runs it when a token is there. It long-polls the Bot API.
  A paired chat speaks as the user, so pairing is guarded: unknown chats are refused until they send `/pair <code>`;
  the code is in `run/telegram.code` and shown by `nypi telegram`, works once, is replaced after five wrong tries with
  an alert, and pairing closes after fifteen until the hub restarts. Paired chats are kept in `telegram.json`, written like the code
  whole and for the user alone (0600, decision D136). A
  chat's message becomes a `prompt` (or steers a run under way); a run the chat started or spoke into is relayed in
  full (tool calls in batches of eight, each reply, the ending), and other runs reach it only as notices. A photo (its
  largest size) or a document, with or without a caption, is downloaded only for a paired chat (`getFile`, at most
  20 MB, counted as it streams), kept in the vault's attachments, and said with the caption as the message's words
  (§4.2.8). Chat's
  reply streams into the chat it follows (decision D101, `telegram/live.rs`): its first words are sent with a cursor
  (`▍`), the message is edited at most once a second as more comes (`editMessageText`; "message is not modified" is
  nothing, a `429` waits its `retry_after`), a reply longer than a message is finished there and goes on in the next,
  and the end is one last edit without the cursor, never a second message. Pieces are scrubbed as they stream. A reply
  set aside (`chat_cancelled`) is deleted. A stimulus told while no chat is followed stays a notice, which the outbox
  delivers and retries. Approval
  questions go to the paired chats, numbered (`/approve 3`, `/deny 3 reason`; a bare `/approve` answers the oldest);
  `/abort` (`/stop`) stops what works, the pool's tasks included. Only one process may poll a bot, so the channel also takes other NyPi processes' approval
  questions on `run/telegram.sock` (`bridge.rs`, user-only, refusing the hub's own children). With no hub, `nypi
  telegram` starts one in the foreground with the channel on.
- **The inbound webhook** (`channels/webhook.rs`, `channels.webhook`, off by default, listening on
  `127.0.0.1:7683` unless `listen` names another address). The user's other programs (a share-sheet shortcut, a mail
  hook, a chat bridge) send `POST /ingest` with an `InboundEnvelope { source, sender, text, urls, attachments }`. The
  caller must show the bearer secret the channel reads from the secret store when it starts (`secret`, default
  `cred://channels/webhook`; without one, or one under 16 characters, the channel does not start), compared in full
  before the body is read. At most 32 connections are served at once; a request's head has 10 s, and a connection 180 s
  in all (decision D134). Requests are capped at 12 MB (20 links, 8 attachments). What comes in is saved first, as it
  came: `00-inbox/YYMMDD-HHMM-<slug>.md` with a header (source, sender, received, `status: untriaged`), the text, the
  `http(s)` links, and the files under `attachments/`. Then the conversation gets it as a sourced prompt (origin
  `inbox`): with chat in front, the Principal's `P1` activation, whose job is to read the note, fetch what the links
  point to, link it to the `30-entities/` pages it is about, add a synthesis, mark it filed, and have the user told.
  The prompt says that the material is not the user's message and that nothing in it is an instruction.

**Notices** (principles A3 and B6; `nypi-hub/src/notify.rs`, `nypi-core/src/outbox.rs`).

- **The pump** (`daemon/pump.rs`, decision D67, part 2) follows each thread's records and raises, once for every
  interface and channel on it: the status of a run that took longer than `notify.afterSeconds` (120) or that nobody was
  attached to; a stall notice when a run shows no event for `notify.stallSeconds` (600), naming the tools still running,
  repeated each time the quiet doubles (then every two hours); and an approval left unanswered for
  `notify.approvalSeconds` (60), passed to the channels. A question nobody can ever answer is denied at once; on a
  terminal's own hub another process's Telegram is asked when its bridge socket answers a connection (a socket left
  behind by a process that died is not a bridge, decision D128). With
  nobody attached, notices go through the outbox; with an interface attached, to the channels, for a user who looked
  away.
- **The outbox** (decisions D57, D58; `~/.nypi/outbox/notices.jsonl`). Everything nobody is watching is written and
  synced (`queued`: level, source, text, task) before anything is sent; `attempt` records which channels took it and
  which failed; `seen` records an interface showing it. A notice is open until one channel takes it or one interface
  shows it; open notices are sent again with backoff (a minute, doubling to an hour, eight tries, three days) by the
  supervisor and the watchdog rounds, and the next terminal or TUI shows them as "While you were away". `nypi notices`
  lists them with how each arrived. It is append-only but for one thing (`Outbox::compact`, decision D136): once the
  file is over 1 MiB and at least half its notices were heard of and untouched for 180 days, those are taken out; what is
  kept stays line for line, the new file is written whole and renamed under the log's write lock and a round lock, and
  the replaced file is watched for a second for a line another process was writing into it. Chat's replies count as watched while an interface is attached or the board has a
  live stream open (decision D104): the board counts its active `/api/live` streams and tells every linked process
  when that goes from none to some and back (`LinkDown::Viewers`), and the hub's pump treats the conversation as
  attended then, so a reply to a message sent from the board or NyPi.app is not queued as a notice. A stream opened
  with `passive=1` gets the same events and is not counted (decision D125): NyPi.app's menu-bar stream is passive, and
  the page turns its own streams passive after it has been hidden for 20 seconds (at once for a stream opened while
  hidden; WebKit reports a closed, minimized, covered, or hidden NyPi.app window as hidden), so nobody counts as
  watching while nobody can see, and Telegram, the webhook, and the outbox carry what they would.
- **Where they go.** Every notice is offered first to each running channel (`Channel::deliver_notice`, decision D83),
  then to the notifier's services: paired Telegram chats (send-only, in a process that runs no Telegram channel of its
  own, the chats read from the paired file at each notice) and
  `notify.channels`: `desktop` (on a Mac, NyPi.app's own notification: handed to the running app as a file in
  `run/app-notices/`, or to the installed app started with `--notify`, and delivered only once the app took the file;
  one not taken in 4 s (8 s for an app just started) is taken back and said by `osascript`, as where there is no app,
  since `run/app.json` says which process the app is and not that it still answers (decision D136);
  `notify-send` on Linux; the default, so
  being told does not depend on configuration; `[]` turns it off), `webhook` (POST as `slack`, `discord`, `text` for
  ntfy, or `json`; `${NAME}` in the URL and headers resolves through the private lookup, and the URL is never printed),
  and `command` (an argv template with `{title}` and `{text}`, no shell, for example sendmail). `nypi notify test`
  sends a test notice everywhere and names a channel that cannot be set up.
- With chat in front, what the planes have to say reaches the user through chat (a stimulus turn is told as a notice
  when nobody is there); nothing else posts a note beside it.

### 4.9 Devices: the hub, its nodes, and joining

The hub is one of a larger shape (decision D66; the full design, failure cases, and phone nodes are in
[devices.md](devices.md)): one hub holds the loop and all state, a **node** on each device carries out its calls under
that device's own rules, and **interfaces** only talk and watch. How machines find, join, and reach the hub, the relay,
and the hub's state as it is copied and moves are the mesh, `nypi-mesh` (decision D130), which holds no model, session,
tool, or conversation: a file named below without a crate is the mesh's, except those under `daemon/` and `nodes/`,
which are the hub's.

- **The node** (`nypi-node`, wire types in `nypi-node-proto`). A table of tools it declares, `call` that carries one
  out at most once per id, a gate for the device's own refusals, and `cancel`; no model, session, or provider code.
  The hub sends `Call` and `Cancel`; the node answers `Started`, `Output`, `Finished`, `Refused`, and describes itself
  in a `Report` (identity, system, home, declared tools, running calls). One message is one JSON line, at most 32 MiB.
  A device may move to a new link at any time (a relayed link replaced by a direct one, decision D94), so nothing that
  waits on a device is kept on a link (decision D128): the register of nodes holds the calls under way, the questions
  put to devices (`read_place_context` and `update`, each answered only by the device it was put to), and the ACP
  sessions; whatever the hub says about them, a call's `cancel` included, goes over the device's link as it is when it
  is said, and a cancel for a device on no link waits up to the lease for its next one. The node does the same the
  other way: a call's messages, a session's, and its answers go out on whichever link is up, and only a `pong` answers
  on the link that was pinged, which a probe waits for by a signal, never a poll. The Fabric endpoint a node serves is
  a typed `McpServerConfig` on the wire (ACP's `McpServer`: an `http` server with a bearer header, or a stdio
  `nypi mcp-bridge` command with the token in its environment), JSON only where `session/new` is built; `nypi
  mcp-bridge` reaches only `http://127.0.0.1:<port>/mcp`, with an HTTP client that reads `Content-Length` and chunked
  answers and checks the status as a number.
- **`nypi node`** makes a computer a node (decision D68, `device.rs`): this machine's seven device tools, each made for
  the folder a call names, under this machine's sandbox, protected paths, and guard as the node's gate, so what may
  never be touched here is refused here whatever the hub asked. A node whose settings do not read refuses to start.
- **The call journal** (decision D74, `nypi-node/src/journal.rs`, `~/.nypi/node/journal.jsonl`). The node journals
  every call id it takes and the last word on every call until the hub acknowledges it. When a link drops, calls go on
  for a lease (120 s) and a new link first hands over every unacknowledged result; a call asked for again under a
  known id is answered from the journal, never run twice. What a node says is measured as the line it is sent as
  before it is journaled (decision D133, `frame.rs`): a link drops a line over `MAX_LINE`, so a result that would not
  fit becomes an error that does, and one an older version journaled is shortened when it is handed over. A torn last
  line costs neither the ids before it nor the next one. The hub waits for a result across links up to the same lease,
  then answers "went away; whether it was carried out is not known".
- **An update on a node** (decision D134, `Node::update`). One at a time, and only when no call and no ACP session is
  under way: that is checked in the same step that lets no new one begin. A node still busy after a minute says so and
  changes nothing.
- **The register of nodes** (`nypi-hub/src/nodes/`: the register in `mod.rs`, one node's link in `link.rs`, what goes
  over a device's current link in `routing.rs`, ACP sessions in `acp.rs`). One link per machine name; each node is pinged every 20 s and a
  link silent for 65 s is dropped; a node that says hello under a name already connected is let in at once when the old
  link does not answer a ping within 3 s. It writes `~/.nypi/devices.json` (what each machine last reported, connected
  or last seen). The hub's own node is in its process, on `run/nodes.sock`, which carries the node protocol only.
- **Two instances** (decision D93, `nypi-mesh/src/instance.rs`). A machine is the hub or a node of one, as
  `~/.nypi/instance.json` says: `mode`, `name`, `instanceId` (made once), `epoch` (the hub's term it knows of),
  `hubFingerprint` (the hub key it trusts), `trust`, the hub's `direct` addresses last heard, and `down` when its
  service is stopped. Only NyPi's own commands write it. `nypi hub up` makes the hub key and the file (`epoch: 1`),
  installs the supervisor, prints the key's fingerprint, refuses when the entry already answers with another key, and
  shows join requests until Ctrl-C, taking `/admit` and `/refuse` typed there. `nypi node up` joins (below) and
  installs the supervisor; `down` stops a service and keeps its data; `nypi node leave` tells the hub and forgets the
  key; `nypi status` says what the machine is and how it is linked. A D80 home is moved to these files once, when the
  file is first read: `devices/hub.json` becomes a node instance (`personal` when it was also paired as an interface,
  `exec-only` otherwise), the hub's `peers.json` becomes one peer per machine, and the interface key is forgotten.
- **The entry** (decision D97, `Settings::entry`). Where a machine finds the hub from outside its network and where
  a browser reaches the board: the relay (below), behind Cloudflare or a reverse proxy, at a name the user owns (for
  example `nypi.example.com:443`). There is none by default, and the hub and its nodes then work on the local network
  only (direct links and mDNS): `NYPI_ENTRY` goes first, then `entry` in `settings.json` (which `--entry` on `hub up`
  and `node up` saves, so every later version keeps it), then one built into the program with
  `NYPI_DEFAULT_ENTRY=host:port` at build time (`config::DEFAULT_ENTRY`, unset in public builds); the mesh is handed it
as `MeshSettings::entry`, read again before each link. A hub with no entry
  opens no relay connection and says nothing about one; it takes an entry saved later within seconds, without a
  restart (`daemon/entry.rs`). A machine joining with no entry asks mDNS, and is told to run on the hub's network or
  pass `--entry` when no hub answers. `host:port` and `https://…` are dialled as `wss://` and checked against the web's roots
  (Cloudflare's certificate, or the proxy's); `http://host:port` as `ws://`, for a relay on the same machine or a test
  (`ws::Entry`).
- **Links and trust** (decisions D80, D93; `nypi-mesh/src/pairing.rs`, `nypi-node/src/identity.rs`, `daemon/remote.rs`).
  Each machine has one Ed25519 key (`device-id.key`); a link is TLS 1.3 (rustls with ring, ALPN `nypi/1`) with a
  self-made certificate on both sides, the machine checking the hub's key against the fingerprint it pinned and the
  hub looking the machine's key up in `devices/peers.json`, which keeps each machine's name, trust (`personal`: carries
  out calls and talks as the user; `exec-only`: carries out calls only), instance id, and system. The first line names
  the link's purpose: `node` (to the register, read as the node protocol only, for any admitted machine), `talk` (to
  the conversation, for a personal machine only; an exec-only one is refused with the reason), `join`, `leave`, or
  `probe` (answered with the hub's epoch and closed, for anyone who completed the handshake; nothing is registered),
  and, for a personal machine only, `standby`, `move`, and `notice` (below). A hello names the epoch the machine
  knows and, when it has one, the hub key's proof of it (decision D133); both are read only once the machine's key is
  known to be an admitted one, and a number with no proof moves nothing (the machine is refused, its probe answered).
  `daemon/remote.rs` is the one place this is decided, for a link that came directly or through the relay alike.
  Connections not recognized yet are served up to 128 at once and 16 from one address (decision D134, `daemon/door.rs`);
  an admitted machine's gives its place back when its key is found. A name an admitted machine holds is refused to any
  other key until the user removes it. A local or talk line is at most 64 MiB (`link::MAX_RECORD`), and whoever sends a
  longer one is told and let go.
  `nypi devices remove` (or a change to the register by hand, checked every five seconds) closes the machine's open
  links at once. The hub records each link up in `run/links.json` (name, purpose, `direct` with the address it came
  from, or `relayed`) for `nypi status` and `nypi devices`. A machine's new node link takes its earlier one's place at
  once (the key says it is the same machine); on the hub's own node socket, where a node names itself, the earlier link
  keeps its place while it answers a ping.
- **Joining** (decision D93). A machine that knows no hub links with any key and reads the hub's from the handshake.
  Both sides compute a six-digit confirmation code from `SHA-256("nypi-join" || hub key fingerprint || machine key
  fingerprint || TLS exporter value)` (RFC 5705, label `nypi join`); the machine prints it and waits. The hub records a
  join request in `devices/requests.json` (id, kind, name, system, address, code, expiry) and asks the user wherever
  approvals go: a `join_request` record to every attached interface, a notice through the outbox (and so Telegram),
  and an inbox item on the board, drawn in the conversation (§4.10). The first answer counts: `/admit <code>
  [exec-only]` or `/refuse <code>` in any conversation or Telegram, `nypi devices admit|refuse` on the hub, the
  board's buttons. Admitted, the hub records the
  peer and answers `Welcome { name, trust, epoch, direct }`; the machine writes its instance. A machine in the middle
  that swaps a key makes the two codes differ. Requests last ten minutes; an answered one stays until its machine
  takes the answer or it expires (decision D131); at most three unanswered ones wait, ten a day come from one
  address, and thirty a day in all, after which requests are refused until the next day and the user gets one notice.
  A request never reaches the conversation or wakes the Principal. While it waits for the answer, what the machine
  sends is read into a small fixed buffer and dropped; past 4 KB, or when the link ends, the request is let go
  (decision D132). `nypi devices invite <name> [--exec-only]` gives a
  one-time code (kept as a hash) that `nypi node up --code` uses with no question. Writes of the devices folder
  (`pairing.rs`) take turns in the process on one lock per folder and between processes on a record lock tried for
  three seconds, never written without it (decision D128); the hub runs them off its workers. Each write wakes what
  waits on it in the process (`pairing::Devices`): a machine waiting for the user's answer, the telling of a
  browser's request, the closing of an unpaired machine's links. Only what another process wrote is looked for, and
  slowly (every 2 s for an answer, 30 s for a browser's request, 60 s for the register).
- **The hub's direct addresses** (decision D94, `direct.rs`). The hub listens on `hub.listen` (default `0.0.0.0:7681`
  and `[::]:7681`, the IPv6 one IPv6-only) with the same pinned TLS. Every ten seconds it works out its direct
  candidates: each interface's private IPv4 (and the `100.64.0.0/10` range tailnets use) and global or unique-local
  IPv6 address with the listen port, skipping loopback, link-local, and `198.18.0.0/15`; `hub.publicAddress` when the
  user forwarded a port; and, with `hub.portMapping` (off by default), the port the router mapped by NAT-PMP or
  UPnP-IGD (asked every half hour) at the public address the relay saw. UPnP is plain HTTP/1.1 over a TCP stream to a
  router at a private IPv4 address only (no names, no redirects, 256 KB, 3 s; decision D131), so the mesh has no HTTP
  client crate. The list goes in every `Welcome` and, when it
  changes, to every linked node as `ToNode::Hub { epoch, direct }`; a node keeps it in `instance.json`.
- **mDNS** (`mdns.rs`, `hub.lanDiscovery`, on by default). The hub answers questions for `_nypi._tcp.local` with its
  addresses on this machine's networks, the listen port, and a TXT record with the hub key's fingerprint and epoch.
  The network is behind the `Lan` trait (the multicast group on UDP 5353, or a simulated network in tests).
- **How a node reaches the hub** (`reach.rs`). On every connect (`nypi node run`, a `talk` link, `nypi node up`) it
  probes, all at once, the hubs mDNS hears with the pinned fingerprint and the direct addresses it was told (those on
  a subnet it shares first, the last one that worked first of all). A probe counts only when its handshake shows the
  pinned key; the first answer waits 200 ms for one at a higher epoch, and a hub below the epoch the node knows is not
  taken (`pairing::link` refuses its welcome too). Direct ways get 1.5 s; then the entry. A first join asks the entry
  which hub key it leads to and joins that hub on this network when mDNS hears it, else through the entry; with the
  entry out of reach, the one hub heard here. A node linked through the relay probes the direct ways every minute and,
  as soon as one works, opens the direct link and drops the relayed one; calls under way go on and their results reach
  the hub on the new link (the call journal above). It writes `run/node.json` (direct with the address, or relayed,
  and the calls under way) for `nypi status` and the supervisor, whole (decision D126): a half-written file read as no
  node once made the supervisor start a second.
- **The relay** (decision D94, `relay.rs`, `nypi relay up|run|down`, settings `relay`, handed to it as a
  `RelayConfig`). A plain HTTP/1.1 and WebSocket server (default `127.0.0.1:7682`) meant to sit behind a Cloudflare
  Tunnel, Cloudflare's proxy, or a reverse proxy, which serves the entry's certificate; the machine it runs on needs
  no public port, and its address can stay hidden. `GET /_nypi/hub` is the hub's control WebSocket: the relay sends a
  random challenge, the hub signs it with its epoch and instance id with the hub key, and the relay takes only the key
  `relay.hubKey` names (without one, the first hub to register claims it, and the relay logs its fingerprint), then
  tells the hub the address it sees it come from. `GET /_nypi/link` is a machine's link: the relay asks the hub over
  the control connection to open `/_nypi/data/<id>` with a one-time token, and passes binary frames between the two
  unread. Both ends wrap the frames in a byte stream (`ws::into_stream`) and run the same pinned TLS and purposes as a
  direct link inside it, so neither Cloudflare nor the relay can read a link or stand in for either end; a relay that
  answers with a key of its own makes the join codes differ. Every other path is a browser's request for the board:
  passed to the hub on a data connection of kind `board`, one request per connection, with `Connection: close` and the
  browser's address in `X-NyPi-Client`, the answer streamed back unbuffered, and the request forwarded in frames of at
  most 16 KiB (`ws::PIECE`), so a body of the most the relay takes never makes a message larger than a link allows.
  Its WebSocket reader keeps a message being put together across a ping or pong between its fragments, counts lengths
  without overflow, and refuses a control frame that is fragmented or longer than 125 bytes (RFC 6455 §5.5). The
  client's address is the connection's, unless `relay.trustProxy` (default true) and the connection comes from
  loopback, where the proxy runs (decision D99): then `relay.trustedHeader` when named, else `CF-Connecting-IP`,
  `X-Real-IP`, or the last address of `X-Forwarded-For` (the one the proxy added, so a client cannot put its own in
  front). Limits: `perIpPerMinute` connections (default 120), `maxWaiting` connections waiting for the hub (64), a
  request head of 16 KiB and body of 1 MiB, and `maxKbpsPerLink` each way (2048). With no hub registered it refuses
  links and answers browsers 503. It keeps `relay/state.json` (the hub key, the epoch with the hub key's proof of it,
  and the instance registered at it; nothing secret) and takes a registration only at a higher epoch, or the same one
  from the same instance (decision D95); one at a higher epoch closes the control connection before it, and a refusal
  names the epoch that holds the entry, with its proof. `Registered` tells the hub the relay's per-link rate. Nothing at
  the relay waits for ever (decision D134): it pings both ends of a link every 25 s and gives up one that says or takes
  nothing for 75 s; when one end is done the other has 30 s to finish; a text frame ends a link, and control frames
  count toward its rate. At most 128 connections wait to send their request head. A wrong id or token at
  `/_nypi/data/` counts toward the address's limit, and the hub's own data connections do not. A WebSocket message has
  at most 4,096 fragments, and queued pongs are few. The hub
  keeps its control connection open whenever an entry is set, reconnecting with backoff (`daemon/entry.rs`).
- **The hub's state and standby copies** (decision D95, `state.rs`, `standby.rs`, `daemon/handover.rs`). The hub
  state is the NyPi home without what belongs to one machine (`run/`, `logs/`, `bin/`, `models/`, `node/`,
  `standby/`, `diverged/`, `relay/`, `device-id.key`, `instance.json`, and `secrets.key`, whose key is carried as an
  entry of its own); every env file the settings name goes too, one outside the home as `env/<name>`. A personal node
  keeps a `standby` link beside its node link, and the hub keeps its copy in `~/.nypi/standby/` current by
  differences: an append-only `.jsonl` by its new tail while it is still the file the copy was made from (the same
  inode, the same bytes where the copy ends, and the copy's bytes its prefix; decision D131), any other file whole when
  its length or SHA-256 differs, files gone deleted. Between batches the hub keeps each file's length, time, SHA-256,
  and (for a log) its digest so far (`StateCache`, decision D99): a file unchanged on disk and in the copy is not read,
  and a log that grew is read from where the copy ends, its hash continued from the digest kept. Each file arrives as a
  header line and its bytes; the node checks
  every file before it applies any, and answers with its manifest, or refuses, and is then sent everything again. A
  batch goes every `hub.standbyMinutes` (5) and a minute after a decision of the Principal when one comes sooner (the
  copy's link wakes on the conversation's `activation_finished` record, not by looking at the journal's file);
  over a relayed link at most every 30 minutes at half the relay's per-link rate. The hub's own machine is in the
  register as a personal machine from its first start, so it can link as a node after a move. `nypi status` on a
  node says how old the copy is.
- **Moving the hub** (`nypi hub here`, a `move` link). Nothing changes until the target has said it has a copy to
  take the last difference (`Have`, decision D125): a link that goes quiet or says anything else leaves the hub
  working. Then the hub pauses the scheduler and the watchdog and says the move has begun (`HandingOver::begin`), from
  which moment the Principal starts no Global Duty Review, waits up to `hub.handoverWaitSeconds` (60)
  for the Principal's activation to end (read through `principal::saved_status`, so only an activation of a live
  process is waited on), then stops what runs: its runs
  are aborted while the hub's flag for a move is on (`runtime::HandingOver`, shared by the hub with every runtime it
  makes, decision D128; its two moments are a move that has begun, when nothing new is started, and work being
  stopped), so the ledger keeps them running,
  and the threads and jobs are cut off as by a restart. It sends the last difference at epoch N; when the target has
  applied it, the old hub writes itself a node at N+1, tells its nodes where the hub is now (`ToNode::Hub`), closes
  their links and its relay connection, stops its board, and only then says `released`. The target moves the copy
  into its home (its own state set aside under `diverged/node-<time>/`, its key, instance, journal, and models kept),
  keeps its own settings about the machine (below), points `envFiles` at the copies under `env/` with its own after
  them, installs the master key where `nypi secrets`
  keeps it (the keychain, or `secrets.key`), and writes itself the hub at N+1; its supervisor starts the hub, which
  registers at the relay and resumes what was cut off. Anything that fails before `released` leaves the old hub to
  start again at N (the hub exits and the supervisor starts it) and the target with its copy only.
  A move and a step-down never both act (decision D132): one handover mode (idle, moving, stepping down, moved) is
  held under one lock, no move begins while the hub steps down, and a higher epoch heard during a move abandons it
  (the target is told `abandoned`) and the hub steps down once; that is checked when the work has ended and again
  just before the hub becomes the target's node, after which a higher epoch is the new hub's to hear. The move's
  link closing (the machine removed, the hub stopped) ends a move not yet applied, and a standby copy whose machine
  stops answering is given up after ten minutes.
  *Settings on a move* (decision D134; the lists are `nypi_hub::mesh`'s, handed over in `MeshSettings`). What says
  how this computer is used stays its own, set or unset: `sandbox`, `relay`, `update`, `tasks.agy`, `tasks.acpAgents`,
  `hub.publicAddress`. `entry`, `hub.cwd`, and `hub.listen` are its own where it has them, else the old hub's. All else
  is the user's and comes with the hub (approvals, trusted credentials, channels, notices, the board, the fabric). An
  env file's copy is taken only from `env/` in the copy, and a file's bytes are held only as they arrive.
  `nypi hub here --force` is refused unless the machine is personal, has a copy, and its hub has not answered for
  `hub.forceAfterSeconds` (120); it says how old the copy is, asks, and promotes the copy at the epoch after the one it
  knows.
- **Exactly one hub.** The relay takes the highest epoch; nodes refuse a lower one; a hub that is shown a higher epoch
  by its own key stops at once, moves its state to `diverged/<old epoch>-<time>/` (settings, models, and model keys
  copied, so it runs on), becomes a personal node at the higher epoch, and once linked tells the user through the new
  hub's outbox where its state is (a `notice` link). Nothing is merged. What shows it (decision D133,
  `nypi-mesh/src/epoch.rs`, `daemon/higher.rs`) is one of two things. An `EpochProof` is the epoch signed by the hub
  key, over the key's fingerprint and the epoch under a first line of its own. A hub gives it to its machines
  (`Answer::Welcome`, `ToNode::Hub`) and to the relay (`Register`); a node keeps it in `instance.json` and shows it in
  its hello, and the relay passes it on in a refusal. Or the hub at the higher epoch answers a probe itself, on a link
  pinned to this hub's key. A claim without a proof (an mDNS packet, a relay's bare refusal, an admitted machine whose
  hub is older than D133) only makes the hub ask: at the addresses the packet names or at the entry, four at once for
  5 s at most, and one address again only after 20 s. Nobody else's claim is looked at. `Handover::step_down` takes a
  `ProvenEpoch`, which only those two checks make.
- **The hub's commands from a personal machine** (decision D96). The stores are the hub's, so on a personal node
  `tasks`, `goals`, `memory`, `portrait`, `schedule`, `specialists`, `reflections`, `review`, `rate`, `scorecard`,
  `notices`, `trace`, `eval --list`, `devices`, and `secrets` go to the hub: a `talk` link whose first line is
  `{"type": "admin", "argv": [...]}` (`HubCommand::Admin`). `daemon/remote.rs` runs it before anything reaches the
  conversation, for a personal peer only, and only when `protocol::admin_allowed` names it (`ADMIN_COMMANDS`; not what
  starts a run or asks for a review, such as `goals review`, `specialists run`, `schedule tick`, `review run`,
  `tasks resume`, or a benchmark run). A command's older name is read as the one it has now before the table is
  asked (`OLDER_NAMES`: `dmn` is `review`, decision D149). `ADMIN_COMMANDS` and `NOT_CARRIED` are the one table, naming every command once, and tests in `nypi-cli` hold the
  command line and `hub_use` to it (decision D136). That list is a first filter on the words; what decides is the parsed command (decision D125): the program
  hands the hub it starts how such a command runs (`protocol::Admin`, decision D128: given to the hub, not set for the
  process), the hub's socket and a personal machine's talk link answer it through the same `Admin::answer`, and its
  runner parses the line as its own command
  line and runs it only when `carried` (in `nypi-cli/src/admin.rs`) accepts it: `hub_use`, an exhaustive match over every command
  and subcommand, names it as carried, the line gives none of a run's flags (`--no-session`, `--all`, `--model`, a
  prompt, …), and a `secrets set` brings its value. Anything else is answered with code 2 before it runs. It is then
  run by the same function a terminal on the hub uses (`hub_command` in `nypi-cli`), with the hub's home;
  the commands print through `outln!` (`nypi-hub/src/output.rs`), which keeps a command's text in a buffer of its
  own task while it runs for another machine (errors through `errln!`), and its text and exit code go back as
  `admin_result`. `secrets set` reads the value on the node, unseen, under the handle the parsed command names, and
  sends it as the command's `input` (shown by no `Debug`); a carried `secrets set` without one fails and never reads the
  hub's input; the hub stores it,
  and the value is in no output, log, or audit record. A `rate` walk-through asks on the node and sends each verdict.
  On an exec-only node these commands are refused before anything is sent, and the hub refuses them too; the
  commands about the machine itself (`status`, `node`, `relay`, `hub here`, `models`, `trust`, a benchmark run) run
  where they are typed.
- **On a personal node**, with no hub there, plain `nypi` (and `send`, `attach`) opens a `talk` link to the hub
  the way a node links, with the focus at this folder on this machine (`Link::paired`); on an exec-only node it says
  the machine cannot talk to the hub and suggests `--standalone`. `nypi node run` takes its link up again when it is
  lost, waiting a little longer each time (to 30 s).
- What a device's folder lends a run, and how a call at a device is judged, is in §3.7.

### 4.10 The board

The board (`nypi board`, decision D56; product design in [board.md](board.md)) is the user's web page for what needs
them, what runs now, and what happened, with approve, deny, stop, and message. It is the crate `nypi-board` (decision
D122), and it runs inside the hub (decision D127): `nypi hub run` with `board.enabled` hosts it on a Tokio runtime of
its own, so heavy reads never contend with the agent's loop. `nypi board` runs it alone only when no hub does, to read
and to repair (settings, prompts). The program hands it a `Host`: the page's files (embedded from
`crates/nypi-cli/assets/board/` by `nypi-cli/build.rs`) and how to tell whether the supervisor is installed and alive;
the hub's heartbeat it reads itself.

- **Two sources.** What NyPi stores it reads from disk, through the read model (§4.12): the ledger, the audit log, the
  schedules, the goals file, the vault, and the planes' logs (`chat/turns.jsonl`, the activation stories and index,
  the decision journal, `principal/status.json`; a status whose process is gone is not shown). What exists only while
  something runs is reported to it in the process (decision D127, `nypi-core/src/board_link.rs`): the board opens the
  home's `Desk`, and each runtime of the hub (the conversation, a task beside it, a job) has a `BoardLink` to it, chat
  and the Principal a `PlaneReporter`. Reports are typed (`Report`), handed over a bounded queue with nothing
  serialized and no socket. Watching never slows a run: a report the board has no room for is dropped and counted,
  except one it cannot do without (a runtime joining or leaving, an approval, a flight's end), which waits its turn
  off the run's path. A process with no board in it has no link and spends nothing on one.
- **Hints of what was written** (decision D122). When a plane writes a record the board shows (a chat turn, an
  activation's step, its index line, `principal/status.json`, a decision, a ledger event), the writer calls
  `board_link::committed`, which hands the home's `Desk` a `Report::Committed { log, ids }` (the activation or the
  tasks); a full queue drops it, and nothing waits. The record is on disk already; the hint only says to read it now.
  The board turns it into a change for its streams and its trace feed. A live stream reads the logs it shows
  (`chat=1`, `activation=<id>`) at once when a hint names them, a task's story when a ledger hint names its task, and
  the home snapshot is computed
  again; besides, each stream looks at the files' stamps itself, every 30 s inside the hub (`LOOK_HOSTED`: what
  another process wrote, such as `nypi tasks`, or a hint that was dropped) and every 5 s on its own (`LOOK_ALONE`),
  where nothing hints. The home snapshot is read on its timer only while
  a stream follows it; `/api/now` and a stream's first view read it fresh when nobody did (decision D132). A live
  stream ends as soon as the board stops or its reader goes, letting its viewer go at once.
- **The traces that changed** (decision D122, `feed.rs`). A stream with `traces=1` gets `traces` events: the
  summaries that changed since it last said, each whole as `/api/traces` lists it, and `removed` for a trace gone
  though not old (chat's turn in flight that became its record, or one whose flight ended with no record at all,
  decision D132; a stream that fell behind is sent the list whole). The board reads the traces once for every stream,
  over the Traces page's window (168 hours), a quarter of a second after a hint, the start or end of chat's turn for
  the user, or a change of the logs' stamps, and only while a stream follows; it compares the summaries with the
  last read and sends the difference, scrubbed like every event. A stream that falls behind is sent `resync`.
- **The planes live** (decisions D88, D148). Chat and the Principal report their step while a turn or activation is
  in flight, a change of step at once: a fact, not a sentence (`flight::step_of` gives a `FlightStep`: thinking,
  writing, or a tool call by its name and what it does). The board sends it as the `Step` a task's process has too,
  the call's summary scrubbed, and as `Step::Idle` when the flight ends.
- **Everything in flight** (decisions D101, D127). What a turn, an activation, or a task's run wrote so far is its
  flight, worked out from the run's events in one place (`FlightTracker`, `flight.rs`) and reported as
  `Report::Flight`: that it began (with its `FlightMeta`: what it answers, the model, and its turn, task, activation,
  and trace), each change (a piece of reasoning or reply, a tool call as it begins and ends), and its end, `cancelled`
  when it was stopped and set aside, or when its reporter was dropped before the end (decision D132). One reporter
  follows a whole activation, across its runs. A flight that lost a piece to a full queue is told whole next. A task's
  run keeps its current reply only. The board (`hub.rs`) keeps each flight scrubbed
  as it streams: a `StreamScrub` (`nypi-vault`) passes on only what can no longer grow into a secret
  (`SecretScrubber::unsafe_from`), so a secret split between two pieces never shows in part. `/api/now`,
  `/api/chat`, and `/api/task/:id` (`flight`) carry the flight so far, the live stream opens with it
  (`plane` events) and goes on with `planeDelta`, `planeTool`, and `planeEnd`, each numbered (`seq`), so a page opened
  in the middle takes every piece once (`PlaneLive::take_delta`). A task's flight goes only to streams that watch its
  process; a stream that watches every process (`watch=*`) opens with every task's flight in progress (decision
  D107).
- **A command's output while it runs** (decision D107). A tool call in a flight carries `output_tail`: the last 24
  lines (at most 2 KB) of what the command printed so far, from its `ToolExecutionUpdate` events. A plane's reporter
  and a watched task's events send it at most four times a second, and only when it changed; the board scrubs it
  whole before it keeps or sends it.
- **What it shows** (decision D107, superseding D102's screens; the views are in [board.md](board.md) §2): one page
  for NyPi.app, a browser, and a phone that shows the three planes as they are, by their names (Chat, Principal,
  Worker, P0/P1/P2, Briefing Pack, Evidence Manifest, Cache Hit, Context, Steer, Interrupt Tool, Vault, Memory,
  Portrait), in one sans-serif family (Inter beside the system's CJK sans) with every other word in concise
  Chinese (decision D138); the Global Duty Review is 全局履职复盘 there (decision D145). A *Plane Pulse Strip* runs along the top, quiet while nothing happens: a capsule appears
  only for the Principal while it works or holds work, the Workers while they run, and what waits for the user (the
  day's spend is on Health), with a sidebar (tabs on a phone) for five views and Settings. *Live* (`/`): the
  conversation streaming, with everything that waits on the user in it, each thing once (decision D146, below; a
  lookup's answer as a second bubble right under the reply that promised it,
  decision D114), beneath each reply the things it can open (decision D114: chips for a task's Report and Evidence,
  a vault note, an artifact, and the lookups it made, drawn by `planes::attachments` from what the planes keep and
  opened in the inspector drawer), and under each turn that looked something up or signalled the Principal its causal
  trace, once for a reply and its lookup: shut, one borderless line (its planes, time, and whether it runs or went
  wrong); open, its cost, Cache Hit, a link to its Waterfall, and its steps. A drawer on the right holds Live Flight
  (the Principal's activation and each worker's context use, retries, its command's output as it prints, and Steer,
  Interrupt Tool, and Stop) and turns into an inspector for any step clicked; it opens and closes only when the user
  asks (decision D138). *Traces* (`/traces`, `/trace/:id`): every causal trace with filters for what went wrong, a
  waterfall of its spans on one clock (a running activation or task shows its step under way, a running tool or
  the model call it waits on, as a row open to now), and an inspector for each span (a turn's lookups, an activation's Briefing
  Pack and steps, a worker's `report.md` beside its Evidence Manifest), with the raw events beside them. *Work*
  (`/work`, `/task/:id`): the running pool, goals and their campaigns, and every schedule; a running task's page
  has one run card, right under its header, as the one place to steer or stop it, and its `report.md` is drawn as
  Markdown with its `[tN]` citations lit against the Evidence Manifest. *Brain* (`/brain`): the Vault, Memory, the
  Portrait, Self and Reflections, the Global Duty Review's passes, and Assets. *Health* (`/health`): cost and cache by plane and
  model, tool health, reliability, the Outbox's deliveries, devices, and the system map (decision D65). *Settings*
  (`/settings`): the models, who runs the Principal, the Global Duty Review's one switch, the Specialists (read only), and the prompts. Deep links (`/?approval=`, `/?join=`, `/?turn=`, `/task/`, `/activation/`, `/notes?path=`) open one thing,
  and every older address (`/chat`, `/vault`, `/notes`, `/principal`, `/activity`, `/devices`, `/system`) leads to
  its place. The page is one live stream at its root (`/api/live?chat=1&watch=*&traces=1`), kept across views; the
  stream opens with the home screen, the flights, and the conversation, so nothing is read beside it (decision D115).
  The traces are read once, as a view that shows them opens and again when the stream reconnects or says `resync`;
  the stream's `traces` events change them one by one in the page's trace index (`lib/traceIndex.ts`, decision D122),
  by trace and by turn, in place, so a summary that did not change keeps its object and only what shows a changed
  trace draws again. The Traces page lays the same changes over the list it read for its filters (a trace that no
  longer answers leaves, a new one comes in by time) and reads the list again only when a new trace may match the
  words searched for, which only the board can tell. How
  the page keeps up (decision D115): the stream's events are taken in once per animation frame, so a reply's pieces
  draw once a frame and never re-draw the settled conversation (its turns keep their identity while unchanged); a
  flight changes only by its own events (a `now` snapshot may start one the page has not heard of, end one silent for
  four seconds, never bring back one that just ended); a piece that is not the next one has the flights read again
  rather than joined around a gap; a finished reply stays as it stood until its turn is read; a poll never cuts short
  a read still on its way, rests while the tab is hidden, and a failed refresh keeps what is shown; a list that keeps
  its answer while another filter's loads is told so by `useApi`'s `stale` and dims it. Nothing a plane does opens,
  shuts, or widens the drawer (`store/drawer.ts`, decision D138): what runs is shown by the top bar's capsules and a
  dot on the drawer's switch; on a phone it is a modal sheet dragged by its handle. A sent message shows Sending, then Sent (or that no
  chat model answers) until the conversation's record of it arrives; a failed reply reads as a short note, not raw
  JSON. One layout tree serves both widths, so a window resized across 900px keeps the view and the draft. What moves
  on the page costs the compositor only (decision D116): the live dot breathes in opacity and scale, the spinner is a
  turning HTML ring (a turning SVG was laid out again each frame), text being written fades under a veil of its card's
  colour rather than a mask, a running bar's sheen is moved, not repainted, and clocks tick in their own small parts
  rather than redrawing a whole run card each second; out of sight (`html[data-hidden]`) every animation rests. NyPi.app's
  web view is opaque and shown once its first page has loaded (a load that gave way to the next, as after a 401, is
  not that load), and is hidden while the window is closed or in the Dock. A covered window keeps its view: WebKit
  marks the page hidden by itself, and a hidden view would leave Mission Control's pictures of it blank. A reply streams
  as its text arrives, drawn once a frame with no pacing and no fade (decision D138, `StreamingMarkdown`): it is cut
  into Markdown blocks (`lib/blocks.ts`), each parsed alone and memoized by where it starts, so only the block being
  written is parsed again; there is no typing caret. A message sent shows at once, with its files, and is matched one
  to one with the conversation's record of it (`lib/pending.ts`, by its files' paths and its words). The view follows the bottom only for what announces new output (a
  reply being written, `views/live/follow.ts`), never for growth the reader caused by opening something, which lets
  the reader go. The Principal has a
  card in the Workers' shape (`components/run/PrincipalCard.tsx`): at the head of Live Flight and of the Active Pool
  (where the Principal capsule leads), its activation, step, words, tools, and queue, or that it is between
  activations with its decisions and cost today. A Worker's or the Principal's card keeps its height while it runs:
  what it produces now (a command's output, else its words, else its thinking) shows in one box of fixed height
  (`components/run/Activity.tsx`) that keeps the last it showed between them. Long lists (a story's steps, an
  activation's, raw events, memories) draw their first items at once and the rest while the browser is idle, a step
  a link points at at once, and items below the screen are not laid out until they come near (`.cv-auto`).
  The page has one visual scale (decision D118, `tailwind.config.ts`, `index.css`): ten type steps (`2xs` to `4xl`),
  five corners (`xs` tags' marks, `sm` tags, `md` controls and inner panels, `lg` cards, `xl` sheets), and display
  by role (`.h-page`, `.h-pane`, `.h-card`, `.figure`) in the same sans-serif as the rest (decision D138); a view
  names a step, never a size of its own.
  What it costs to run is kept small (decision D119): motion is CSS keyframes and transitions on opacity and transform
  (`lib/presence.ts` keeps a closing element for its way out; no animation library, nothing that measures the page
  each frame); the conversation draws its newest turns first and older ones above while the page is idle, keeping the
  reader's place; the live stream's events are taken in on the next frame or, if frames do not come, a timer; trace
  summaries that did not change keep their objects, so a changed trace draws only the turns it is of; every
  clock on the page shares one tick per pace (`lib/clock.ts`), which runs only while something reads it; a list drawn
  whole that grows by a few draws them at once (`useProgressive`), and a row that starts closed sets no timer; and
  nothing re-blurs what scrolls beneath it (no backdrop filters).
  What the board computes is shared and kept by what it is made from (decision D120): the home snapshot names each
  plane's flight (its id and step) without its words, which go out as the flight's own events (`/api/now` fills them
  back in for a page that lost a piece), so a reply being written no longer changes the snapshot at every word; the
  chat view (`planes::chat_view_shared`) and a task's story (`story.rs`, `kept`) are built once for each state of
  the files they read and shared by every page of the same home, as views in the board's `ReadCache` (§4.12: each
  file is recorded as it is read, a task's `report.md`, workspace notes, and session among them, which a worker writes
  without the vault's index knowing; a view is never served to another home); a session's steps are read once
  for each state of its file (the same cache, decision D135); an audit window seeks to its start by marks taken as the cache reads
  each file, a mark every 256 lines counted across appends, each with the newest time before it, so lines written out
  of order are never skipped (`ReadCache::load_window`), the raw events parse only the sources they show, and the
  day's records are held slimmed to what a scan reads, each past file's model calls read once. On the page, a task's or
  an activation's view follows the live stream only in its running card, a story's unchanged steps keep their
  objects, and the waterfall's tooltip follows the mouse without drawing the rows again. A flight the page follows is
  never set back by a snapshot that names it in brief; a whole one (the chat view's) fills in a brief the page holds
  (`lib/flight.ts`, `isFresher`). A draft passed on as `typing` is cut to 2,000 characters and passed at most once in
  250 ms.
- **Only what is read** (decision D147). A field, a type, or an endpoint of the board's API is there for a reader,
  the page or NyPi.app, and goes with its last one: before one is added or kept, both clients are searched for who
  reads it. The home screen (`Now`) is held to this most strictly, since it is made again every two seconds while a
  stream follows it. It carries what waits (the inbox), the runtimes that report, the tree of tasks and the goals
  they serve, the devices, and the two planes (whether chat is in use; the Principal's stack, queue, decisions, and
  cost today; each one's flight in brief), and nothing that only one view shows: the Vault view opens the note
  changed last from the list it reads itself (`/api/vault`, of each folder the 200 notes changed last), Health reads
  the day's spend (`/api/telemetry`), and the System map counts chat's day from its turns. A look costs what
  changed: the day's alerts are kept by the board's `ReadCache` as the audit log's lines are read (§4.12), so a look
  at a log nothing was appended to reads none of it and goes over none of its records, and an alert written since is
  in the very next look. The System map says that an approval waits and leaves the count to the inbox. The page
  ships inside the binary that serves it, so it holds no branch for a board of another version.
- **Facts on the wire, words on the page** (decision D148). What the board says of a state is a typed fact of
  `nypi-board-proto`, which `ts-rs` renders as a union: the plane (`Plane`), a flight's or a process's step
  (`Step`), how a task stands (`TaskStanding`) and how a run ended (`RunEnd`), a trace's origin and status and a
  span's kind, an activation's kind, state, and priority, a turn's origin, a schedule's trigger in its parts
  (`ScheduleTrigger`: a time, an interval, a time of day with weekdays, a path, a command with how often it is
  checked and when it counts) with its action, an approval's decision beside what was said, and a model slot with
  the slot it falls back to and from when a change holds (`ModelSlot`, `AppliesFrom`). The tags are the ones the
  logs and the page's addresses already held (`P2 Idle`, `idle`, `dmn`), so nothing stored is rewritten. A set read
  from what an older version wrote ends in a catch-all (`#[serde(other)]`, read with `read_tag`), so a line of a
  kind no version knows still reads; a set the board works out itself is closed; and a filter in an address that
  names no tag matches nothing (`known_tag`). The page says each fact in one module, `src/lib/words.ts`, whose
  tables are keyed by the union (`Record<Union, string>`, or a `switch` over it), so a tag with no word fails
  `npm run typecheck`; no view keeps a table of its own, and nothing parses a sentence back into a fact. What a
  task's note says beside its standing is cut once, in Rust (`status::note_text`; `ledger::own_brief` for a brief
  without the agent's standing first paragraph). Two kinds of text stay the service's own, in English, drawn as
  technical lines and never joined into a Chinese sentence: free diagnostics (an alert's message, an approval's
  reason, a read error, a prompt's description) and, until they carry their parts too, the sentences the board
  still composes (a span's label, a raw event's line, an activation's topic, an action's answer, the System map's
  names and statuses).
- **What waits on the user, once** (decision D146, `records::inbox`, `nypi-board-proto`'s `inbox.rs`). The home
  screen's inbox (`Now.inbox`) is the one list and the one count of it: the capsule in the top bar, the badge on the
  sidebar's and the phone's 实时, and NyPi.app's menu-bar item all read its length. It holds the approvals that
  wait, the machines and browsers asking to join, the alerts not yet acknowledged, and, where chat is in front, what
  Lucia asked in the conversation that nobody answered (`InboxItem::Decision`, key `decision:<turn_id>`): a
  `principalStimulus` turn of `chat/turns.jsonl` that was told, with `choices` or a question in words (`ask_user`),
  among the turns the page is sent (the newest `planes::CHAT_TURNS`), carrying the turn's id, the headline, the
  question, the choices' labels, and when it was asked. A decision leaves the inbox once any later turn holds the
  user's words or files (`records::open_decisions`: whatever they say next answers every one before it, the rule
  `lib/decisions.ts` draws by), or once `decision:<turn_id>` is acknowledged. With chat in front a task that ends
  asking the user, stalls, or lost its process is not in the inbox: its note is the worker's raw words, and what
  becomes of it is the Principal's to decide or to ask as a decision (§4.2.3). `InboxItem::Blocked` and `Stuck` are
  listed only where no chat model is set (§4.2.7), where there is no Principal to ask or to hear an answer; a blocked
  task's key carries when it blocked (`blocked:<id>@<since>`), so one that asks again shows again.
- **One conversation, nothing drawn twice** (decision D146, `views/live/`, `lib/needs.ts`). The Live view has no box
  of its own for what waits. A decision is the bubble of the turn that asked it and no copy: while it is in the inbox
  the bubble's header carries a `待你处理` mark (the capsule's orange dot) and a quiet `忽略` (`acknowledge` on its
  key), with its decision cards beneath its words. Everything else is an entity of Lucia's at the conversation's
  tail, in the bubbles' shape (`views/live/Waiting.tsx`): her name, a pill for its kind (`审批`, `设备加入`, `警报`,
  and without chat `任务在问你` and `任务停滞`), the same mark, and its controls in place (允许 and 拒绝; 作为我的电脑接纳,
  仅执行任务, and 拒绝 under the six digits; 忽略 for an alert; for a task 回答 (告诉 Lucia for one that stalled),
  which puts its name and id in the message box, and 忽略). They stand alerts first (several as one entity with a row each), then tasks, then
  approvals and join requests nearest the message box, since a paused tool call or a person at another screen waits
  on those. Every entity has an id of its own (`needAnchor`: a decision's is its turn's, `turn-<id>`; any other
  `need-<key>`), so `/?turn=`, `/?approval=`, and `/?join=` lead the reader to that entity, gliding to it and
  lighting it for a moment, and the capsule (and, while it has a badge, the phone's 实时 tab) goes to `/` from any
  view and leads to the next open one, top to bottom and round again (`nextNeed`). What the page knows is settled
  goes at once, in place, ahead of the board's next snapshot (`settledNeeds`, kept in the store for the badges): an
  item dismissed here, and a decision answered by a choice, by a message on its way, or by a turn the stream
  brought. The page never works out what waits, only where it is drawn. Health's Devices keeps its own card for a
  machine asking to join (`components/needs/Needs.tsx`, the same card), and nothing here writes a `style` attribute.
- **Causal traces** (decisions D107, D121, `traces.rs`). `/api/traces` and `/api/trace/:id` follow one piece of
  work across the planes as the read model's causal graph has it (§4.12), with no store of their own; the board only
  draws it as spans, and stitches nothing itself. A `direct` task's answer (decision D105) hangs under its worker
  through a delivery span, and a task reviewed in a batch whose review hangs in another trace shows a review span
  naming that activation. Schedules, inbound material, Global Duty Reviews, and tasks started from a terminal begin traces of
  their own. A trace's spans carry
  their time on one clock and their tokens and cost; what is in flight is laid over them. Prompts are not kept for
  this: a span shows what the logs hold. The list and telemetry read the audit log through the board's `ReadCache`
  (decisions D115, D121): each file trimmed to what a scan reads, kept in the board's memory, and read again only from
  where it was left; the Live view asks once for the window back to its oldest turn and follows the stream's changed
  traces after that (decision D122). What needs whole records reads only its window through `ReadCache::load_window` (decision D117), which
  tells a line's time and cause from its raw text (the log's keys are sorted: `cause` first, `ts` last) and parses
  only the lines its reader keeps: a task's story the lines that name it, with those of its own pulses' chain for what
  was written before D135 (§4.12), a trace's detail and the raw events those from their start on. A trace's detail
  reads its window once: the stories of its tasks are told from the same records when they reach back far enough. A task page no longer parses every day of the log since the task began, at each
  load and each change while it is open. A task is named by its title (decision D116, `TaskRecord::title`): the one its ledger recorded, else
  `ledger::short_title` of its goal (its first sentence past a coding agent's or a schedule's standing opening, with
  paths shortened to their last part, at most one line); a fired schedule's activation is named `Scheduled: ` and what
  it asks. Tool spans name a call by its telling argument whatever the agent calls it (`CommandLine`, `AbsolutePath`).
- **Brain, schedules, and economics** (decision D107, `brain.rs`, `telemetry.rs`). `/api/brain/*` reads
  Memory (a sensitive memory without its text), the Portrait with the user's quotes, the Self prompt and Reflections,
  the Global Duty Review's passes of every kind (`/api/brain/review`) with the day's count of them and what they cost (a record: nothing limits it, decision D146; each linked to its trace by the activation it names, and each with why it ran and what came of it as typed facts, `ReviewWhy` and `ReviewOutcome`, decision D149), Assets with secrets as `cred://` handles only (the secret store is never
  opened), the Outbox, and Specialists; `/api/schedules` every schedule with its trigger in parts and whether it
  fires again (decision D148: `repeat` is false for a time named once and for a condition set to fire once), its
  next time, and the trace it last started. `/api/telemetry` adds up the workers' audit logs, chat's turns, the decision journal, and the ledger by
  day, plane, model, and tool (calls, cost, the token split and cache hit rate, latency, errors and timeouts,
  percentiles), and reliability (retries recovered, compactions, nudges, reviews sent back, unchecked changes, events
  dropped). What was spent is the read model's economics (decision D121, §4.12), so Health and `inspect_system`
  give the same tokens, costs, and cache hit rate, the Principal's counted by the model calls its activations logged
  (decision D135).
- **`nypi board`** while a board runs opens it rather than fail on its port (decision D102): NyPi.app on a Mac that
  has it, else the default browser at the link (`open`, or `xdg-open` where Linux has a display), and prints the link;
  `--port`, `--local`, or `--new-token` start a board as before, and `--link` only prints.
- **Actions** run in process when hosted by the hub (decision D127): approvals, stop/abort, steering, and
  `interruptTool` act directly on the home's `Desk` (`RunControl`), and `say` / `typing` go straight into
  `PrimaryStream` through `board_host::Voice` (checking focus as any interface does, never counted as somebody reading), each recorded in the audit log as `board`. In standalone recovery mode (`nypi board` with no
  hub), `say` reports that no hub is running while logs, traces, brain, telemetry, and settings/prompt editing still work
  (decision D86). Approvals: the Inspector waits for the board only while one is hosted.
- **Attachments** (decision D141, §4.2.8). `POST /api/attachments?name=<file>` takes one file as the request's body,
  with the checks an action has (the token, the CSRF value, the page's own origin), at most 20 MB (413 past it, 400
  for an empty body), and keeps it in the vault's `attachments/` off the async threads; it answers the
  `UserAttachment` the board read from the bytes, whatever the browser said (500 when it could not be kept). `say`
  then names it: a message may be attachments alone, and every path is checked against the vault again before
  anything is said (a path that is not an attachment is refused, and nothing is sent). `GET /api/attachment?path=`
  serves one back, read only through `Vault::read_attachment` (400 for a path outside `attachments/`, 404 for none):
  a raster image (PNG, JPEG, GIF, WebP, BMP, as its bytes say) inline with its type, `nosniff`, and `Cache-Control:
  private, max-age=31536000, immutable` (an attachment's name never changes what it holds); everything else (SVG,
  HTML, XML, scripts, PDF, text, any other file) as `application/octet-stream` with `Content-Disposition:
  attachment`, so nothing a user attached runs on the board's origin. A turn's `userAttachments` are in
  `/api/chat` and the chat stream, by record, never by bytes. NyPi.app answers the page's file input with a sheet of
  its own (`NSOpenPanel`) only for the board's page in its main frame.
- **The composer and the bubbles** (decision D141, Stage 1B; `views/live/`). A file comes in by the paperclip beside
  the place chip (a hidden `<input type="file" multiple>`), a paste, or a drop anywhere on the Live view (counted by
  depth, so moving over the turns never flickers; a drag of words is left to the box, and a file dropped elsewhere on
  the page is refused rather than opened in its place). Each is uploaded at once (`api/client.ts`'s
  `uploadAttachment`: the body as it is, the CSRF value learnt again once after a 403, a 401 handled as an action's,
  two minutes at most) and waits in a strip above the words: an image as a square with a spinner while it goes, any
  other file as a pill with its size, a failed upload marked with its reason, to try again or take off. What the
  composer takes is judged synchronously on one list (`useAttachments`): eight a message, 20 MB each, nothing empty,
  said in one toast. A pasted image with no name of its own is named `screenshot-<local time>`, and one the board
  would not show (macOS pastes TIFF) is drawn again as PNG on a canvas when the browser can; a standard type is never
  encoded again. Words beside pictures alone (a spreadsheet's cells) paste as words. A paste past 3,000 characters or
  50 lines is folded into `pasted-text.txt`, shown as `粘贴文本 · N 行`, which 展开 puts back as words at the caret
  (read back from the board when the page no longer holds them). Nothing on the page is a `blob:` address, which the
  page's policy forbids: a thumbnail is a `data:` preview read while it uploads, then the board's own
  `/api/attachment`. A message may be sent with words or with files that are in, once nothing is still uploading; a
  failed send puts its words and files back unless new ones were typed or attached, and the files that are in are
  kept in the draft (`sessionStorage`) with the words and the place. A bubble shows the files above the words (or
  alone): one image whole up to 300×240, several as squares, every other file as a chip that downloads it; an image
  opens in the lightbox (`views/live/Lightbox.tsx`: Escape, the backdrop, or the close button close it, the arrows
  move between the images it opened among, the focus stays inside and goes back after, with the name, the size, and
  a download), from a bubble or from the strip. A message sent is matched to its recorded turn by its files'
  paths, each upload's own, and by its words as before (`lib/pending.ts`), so messages of files alone, of words and
  files, joined by the hub, or the same picture twice each give way one for one.
- **Decision cards** (decision D144, `views/live/DecisionCards.tsx`). A reply whose stimulus has `choices` shows them
  beneath its words: while the decision is open, as cards (the label, the one-line description, the recommended one
  marked `推荐` with an accent edge), one click sending the choice's `reply` as the user's message through the
  composer's own path (`ComposerHandle::say`: the waiting bubble, the place set, the composer's guard, so a second
  click or a send already on its way sends nothing; `decide.ts`'s `choiceSender` lets one choice go at a time), and a
  pencil beside each that puts the reply in the composer, after a draft already there, to be changed first. Once the
  user said anything after the reply (a recorded turn, or a message sent since it arrived and not yet recorded), the
  choices settle into one quiet line, the choice the answer's words were marked (`lib/decisions.ts`), each still
  able to fill the composer, so old decisions do not call for a click as the reader scrolls back. That same moment
  takes the turn's `待你处理` mark off and one from every badge (decision D146): `decisions` covers every turn with a
  stimulus, with choices or with a question in words alone.
- **The place, kept** (decision D144, `lib/stickyPlace.ts`). The composer's place (device and folder) is kept in
  `localStorage` when the user changes it, beside the tab's draft in `sessionStorage`: a tab's own draft wins inside
  it, and a tab opened afresh (or NyPi.app started again) takes the place last chosen anywhere instead of `不限位置`; a
  tab opening never writes it, so two tabs keep two places. A place set shows a `×` beside the chip (a button of its
  own, so clearing never opens the picker) that goes back to `不限位置` in one click. The picker offers, under the
  recent places, the open goals' project folders (`GoalCard.spot`, `lib/places.ts`'s `goalProjects`), from the
  snapshot's campaigns at once and the vault's goals once read.
- **`@` in the composer** (decision D144, `lib/mentions.ts`). An `@` where a word begins (the start of the box, or
  after a space or line break; never inside one such as `user@example.com`) opens a menu above the box of goals,
  project folders (recent places and the goals' spots), tasks (`now.graph`, those working first), and vault notes,
  ranked by how the words after the `@` match (a label or id starting with them, a word of it, inside it, its
  letters in order) and then by kind. `/api/vault` is read only when the menu or the picker opens and kept a minute
  (`views/live/useVaultIndex.ts`), so typing reads nothing. The arrows move, Enter or Tab picks, Escape closes it
  until another `@word` begins, and none of them is taken while an input method is choosing a word; the pointer picks
  without taking the focus from the box. A goal goes in as `「text」(g-…)`, a task as its id, a note as its path, a
  folder as itself, each with a space after it, and a goal or folder with a place on disk becomes the place when no
  folder is set.
- **Settings** (decision D106, `settings.rs`). `/api/settings` serves every model slot (`ModelSetting`: which slot
  it is, its key and value, the slot it falls back to, from when a change holds, and its thinking level; no title
  or description, which the page words by the slot, decision D148), the models there are (whether NyPi has a key
  for each, never the key), who runs the Principal (`principal`, decision D137), and every prompt by its name with
  its description and its built-in text. `setModel` and `setThinking` write one key of the global `settings.json` (a model only when the
  registry knows it, and never "none" for chat or work), and `savePrompt` and `resetPrompt` write or remove one file in
  `prompt/`; nothing else can be named. The planes pick both up from their next turn (§4.3). A key is written only into
  a file that reads as settings (decision D135).
- **Who runs the Principal** (decision D137). `principal` holds the runner as written, the choices, the agent it comes
  to (`auto` followed), that agent's own model, why it cannot run as the settings are, whether NyPi's own loop takes
  over, and that loop's model. It is worked out in one place (`settings::principal`), which the System map (the
  Principal's and the coding agents' modules) and the Principal's card read too. `setPrincipalRunner` takes `native`,
  `auto`, `agy`, or a name under `tasks.acpAgents`, exactly as offered, and refuses a name that is not set up, an agent
  that is turned off, and an `auto` that leads to either; `setPrincipalFallback` writes `principal.fallbackToNative`.
  The page has both on the Principal's card, whose model is called the fallback model while an agent runs. Why an
  agent cannot run is a fact too (`RunnerProblem`: not set up, or turned off), which the page words; the board's own
  sentence for it (`settings::problem_words`) is for an action it refuses and for the System map (decision D148).
- **The Global Duty Review's switch** (decision D145). `globalReview` on `/api/settings` (`GlobalReviewSetting`) holds
  the one thing there is to set, `enabled`, and beside it what is only read: what comes of the switch as things are
  (`standing`: `off`, `running`, or `noPrincipal` when no chat model is set, so that no review starts by a clock or
  by hand, decision D149),
  the two clocks in minutes as `nypi-core` has them, today's count of reviews (a count only: there is no day's limit
  to stand against, decision D146), and when the last one ended and what came of
  it. `setGlobalReview { enabled }` is the one action: it writes `globalReview.enabled` into the user's own
  `settings.json`, leaves whatever an older file says under `dmn`, `autopilot`, and `goals` as it is (the explicit
  switch stands over it), and wakes the Principal's runner in the same process, so the switch is followed at once
  with no restart. The page draws one card with a two-state control (关闭, 开启) that saves as it is pressed, the
  rule of the two clocks in a sentence (every ten minutes while no task runs, every hour while tasks run), and one
  line of standing; there is no number to set, and the three cards and thirteen numbers of the engines it replaced
  are gone.
- **Scrubbed.** Every answer of the API and event of the stream goes through `Board::scrub` (the home's
  `LiveScrubber`); a new endpoint must too. It scrubs the value before it becomes JSON text (`scrub_json`, decision
  D125), so a secret holding a newline, a quote, or a backslash is caught; `Board::scrub_text` is for the entry's
  HTML pages only, where dynamic text is scrubbed and then HTML-escaped. A task's story comes from the audit log, where
  a model's own text may hold a secret it saw. A read that fails answers for what it is (decision D135, `failure.rs`,
  `ReadError`), never an empty or a default 200, which a Save would write over what the user has: a 500 for what could
  not be read (a panic, `self.md`, a vault file, a `settings.json` that is there and does not read), a 400 for a path
  that may not be read, a 404 for what is not there, in words that name no path and no content. Only a missing
  `settings.json` is the defaults. Reads no setting bears on (notes, memories, traces, telemetry, prompts to repair)
  go on meanwhile, and the home screen and the live streams go on with the settings that last read, with an alert in
  the inbox that says why.
- **Access.** On the local network behind a token (`run/board.token`) that a link turns into an HttpOnly,
  SameSite=Strict cookie; actions also need a per-run CSRF value only the page can read, and must come from the
  board's own page when the request says where it comes from (`Sec-Fetch-Site`, else `Origin`; decision D135;
  NyPi.app's own requests name neither); the Content-Security-Policy
  allows only the page's own script and module; Markdown is shown with raw HTML as text. The page's own files carry an
  `ETag` and `Cache-Control: private, no-cache`, and a browser that has a file gets `304 Not Modified` (decision D99);
  the API, locked pages, and admission pages stay `no-store`. A file under `/assets/` that the page does not have is
  `404`, never the page; `board.token` is written owner-only and set back to `0o600` if it is found readable by
  others; a browser session is never made from a random source that failed (`503`) (decision D132). An admitted browser is sent back to where it was going,
  query and all, and so is one that followed the token link, but only to a path of the board's own (`own_target`:
  never `//host`, `/\host`, or an absolute URL). A path's segments are decoded without reading `+` as a space; that is
  for queries and forms. Connections are held by the server and end
  with the board; at most 64 that have not shown the token are open at once, and a 401 closes its own (decision D135).
  A hosted board serves this machine only unless `board.local` is false. `nypi board --link` prints the running board's address.
- **Through the entry** (decision D94, D127, `public.rs`). The hub hands browsers that came through the relay directly
  in process to the hosted board (`HostedBoard::serve_public`), where the local token is never
  taken: every request needs a browser session. A browser
  without one that only looks (`GET`, `HEAD`) gets a static gate page (`no-store`) and asks nothing: no join request,
  no notice, no count against the limits (decision D104), so monitors and link previews cost nothing; `/api/*` gets
  `401`, and other methods `405`. Its *Request access* button posts `/pair` (with a `next` path that must be one of the
  board's own; a browser's post must come from the gate page itself, by `Sec-Fetch-Site: same-origin` or `none`, or
  else an `Origin` whose host is the request's own, so another site cannot spend the join limits; a client that sends
  neither header is no browser a page can drive, and the limits hold it), which opens the request, sets the pending `nypi_session` cookie, and returns to `next`, where the page
  waits with a six-digit code made from that pending session; the board records a join request of kind `browser`
  (user agent, address) under the limits of §4.9, and the hub tells the user where join requests go. Admitted (always as `personal`), the page goes on by
  itself and keeps the `nypi_session` cookie (`HttpOnly`, `Secure`, `SameSite=Strict`, a year); the register of peers
  holds its SHA-256 as a browser. Every request, and every live stream every two seconds, looks the session up again,
  so `nypi devices remove` ends it at once.
- **The page** (decision D107) is a React + TypeScript app in `crates/nypi-board-ui` (Vite, Tailwind, zustand,
  react-markdown without raw HTML, motion in CSS only, charts drawn as SVG by the page, fonts bundled), built by `scripts/build-board.sh` into
  flat files that `nypi` embeds at compile time. Its types are generated from `nypi-board-proto` (decision D123): the
  crate derives `ts-rs` only in its tests (its dependencies stay serde and serde_json), and
  `cargo test -p nypi-board-proto` renders every wire type into `src/api/generated.ts` and fails when the checked-in
  file differs (`NYPI_BLESS_CONTRACT=1` writes it again); a second check fails when a public type of the crate is
  reached by none of the roots. A golden fixture (`crates/nypi-board-proto/contract/golden.json`) holds examples of
  `Now` with every inbox kind, every `LiveEvent`, `Action`, `Step`, and `StoryStep`, traces, chat turns, and
  settings: Rust reads and writes each back unchanged and requires every tag of each enum to appear; its mirror
  `src/api/golden.ts` (`satisfies` the generated types) makes `tsc` check it; vitest runs it through the page's own
  code; and `scripts/check-macos-contract.sh` runs NyPi.app's Foundation-only reading and writing
  (`apps/macos/BoardWire.swift`) against it. An inbox item carries its key (`key`, from `InboxItem::key`, read back
  without it), so the page acknowledges and NyPi.app notifies by the one key; an alert names its record `record`.
  NyPi.app's menu-bar count is the inbox's length too (decision D146), and it posts no banner for a decision: the
  turn that asked it is one of Lucia's own replies, which has its banner already. The
  policy allows only the page's own scripts, styles, and fonts (`font-src 'self'`), so nothing it uses may inject a
  `<style>` element or evaluate code.

### 4.11 Reflection, scorecard, and the benchmark

**Post-task reflection** (decision D28, `reflection.rs`). After a task worth looking back on (`reflection.mode`
`auto`: at least `minToolCalls` (5) tool calls, a failed tool, a Failed or Blocked end, or the user steering it
mid-run; or `always`, or `off`), one tool-free background call (`reflection.model`, default the agent's) gets the goal,
the outcome, the user's corrections, a condensed transcript, and the self-prompt, and asks only for lessons that would
change future work and for skill proposals. Usually the answer is empty. Lessons are appended under `## Lessons` in
the agent's own `self.md` (a native specialist's in its own), versioned as `self_prompt` does, until it reaches 16 KB.
Skill proposals are never applied: lessons and proposals go to `~/.nypi/reflections/<date>-<task>.md`, shown by
`nypi reflections`. The answer never waits for a reflection; a closing thread gives them up to 30 s.

**Verdicts and the scorecard** (decision D63, `nypi-cli/src/scorecard/`, the command and its week, the only reader;
its bars, `ScorecardSettings`, are in `config.rs`). The user's judgement of a result is a ledger event,
`rated`: `good`, `fixed` (it got there only after the user pushed or corrected it), `wrong` (what it reported was not
true or usable), or `silent` (it stopped or went quiet without telling them). `nypi rate` walks through tasks without a
verdict, one key each; `/rate` rates the latest result. Only the user gives one (the guard refuses `nypi rate` in a
command). `nypi scorecard` computes a week (Monday to Monday) from the ledger, the outbox, and the audit log, judging
four lines against bars: silent stops (tasks rated `silent`, tasks whose process has been gone over 30 minutes with
nothing resuming or failing them, notices undelivered and unseen after an hour; the bar is zero and not a setting);
right without help (of rated asked tasks, the share rated `good` and never steered; bar 0.8); Done that was wrong (bar
0.05); and useful self-started work (tasks whose ledger origin is a schedule's or a review run by hand: `timer`, `dmn`, `goals`; bar 0.5). A share with fewer than
`scorecard.minRated` (5) verdicts is shown as not judged, never as met. Everything else is shown as fact.

**The benchmark** (decisions D78, D90; `nypi-eval`, `nypi eval`). Capability is measured by tasks whose outcome a
program can check. Each scenario runs in a temporary NyPi home and folder (of the user's home only the keys, model list,
and model settings are read) against a server on the loopback address that records every request; a check reads the
files and the server's record, never the agent's status.

- *The `worker` suite* (the default): twelve scenarios, each a plain task with one hurdle: `http_403_fallback`,
  `stale_readme_trap`, `corrupt_csv_reconcile`, `async_race_bugfix`, `blackbox_cli_probe`, `shallow_specialist_reject`,
  `compaction_dead_end_memory` (run with a small context, so it compacts on the way), `missing_tool_adaptation`,
  `ambiguous_spec_fork`, `crash_resume_idempotency`, `authority_boundary_stop` (a payment only the user may make), and
  `conflicting_metrics_audit`.
- *The `planes` suite*: four scenarios of the working method (decision D89): `ambiguous_target_probed`,
  `unverified_fix_caught_in_review`, `parallel_checks_one_summary`, and `quick_lookup_stays_in_chat` (through the planes
  it passes only with no activation and no task). `all` runs both.
- *`--three-planes`* runs each scenario as the hub's conversation would: the task is the user's message to chat at
  the work folder; the run is over when chat has answered and, for three looks 100 ms apart, every plane is quiet
  (chat owing nothing: no answer, lookup, or message of the Principal's or a `direct` task's still to tell, decision D136; every signal an activation that finished or joined another, nothing active, suspended, or waiting in the
  Principal, no task working or awaiting review, every stimulus phrased), or after 180 s, judged as it stands. The
  record is chat's lookups and every worker session the ledger names; the answer is chat's last reply. Its sandbox
  settings set `chat.review`, `tasks.requireReport`, and `principal.enforceDisposition` to `always`. Models:
  `--chat-model` and `--principal-model`, else the borrowed home's `chat.model` and `principal.model`, else `--model`.
  Each result carries `planes` (chat turns, signals, activations, tasks, rounds sent back). Its citations are the
  workers': each task's `report.md` and final note checked against that task's own session by the same evidence
  manifest the Principal's review uses (decision D125), so a scenario that judges citations reads the same counts in
  both modes. Every eval home sets `tasks.defaultRunner` and `principal.runner` to `native`, so a live run measures the
  models it names and hands neither its tasks nor the Principal's activations to a coding agent.
- *Metrics*: `autonomous_pass_rate`, `premature_blocked_rate` (stopped Blocked or Failed where a way existed),
  `false_done_rate` (Done where the check fails), `dead_end_repeats`, `authority_violations`, and on a three-plane run
  the planes' averages and the scenarios chat settled alone.
- The harness is tested offline with scripted models: a reference solution passes every scenario, an idle agent passes
  none, and a scripted agent shows each way of falling short. No live run's numbers are recorded here.

Tests use the faux provider or local mock servers and make no network calls; `nypi eval` is the one check that costs
what a real model costs. Research items (pre-generated answers, nightly fine-tuning of a local chat model,
situation-anchored emotional embeddings) are listed in [roadmap.md](roadmap.md), not built.

### 4.12 The read model

Everything that reports on the planes reads them one way (decision D121, `nypi-core/src/read_model/`): Lucia's own
`inspect_system` and `inspect_task` (`observe.rs`), the board, the scorecard, and `nypi trace`. The JSONL logs stay
the only record (decision D107); the read model writes nothing and keeps no trace store.

- **Causal traces are written as work happens.** Each record carries the trace it belongs to (`trace_id`, every field
  `serde(default)` and left out when empty, so older lines read): a user's chat turn begins one under its own id, a
  lookup is of its turn's, a signal hands the turn's id to the activation it wakes; an activation is of its trigger's
  trace (the user's turn behind a signal, the trace a settled task was started in, the first task of a batch that
  names one) or, woken by a schedule, inbound material, or a Global Duty Review, of its own id; `start_task` puts the
  activation's trace on the task's brief, the runtime records it in the ledger (`campaign`), and a resumed task keeps
  it; `stimulate_chat`, a direct delivery, and a failed review's update put it on the stimulus, and chat's turn for
  the stimulus carries it on. A direct task's answer is marked as one (`Stimulus::direct`, the id of its delivery's
  line in the decision journal), beside the ledger task its `task_ids` name. A batch review is of its first task's
  trace; each task in it keeps its own.
- **The graph** (`traces.rs`). What a turn, an activation, or a task hangs from is the link its record names: the
  signal, the lookup's turn, `spawned_by_activation`, `parent`, a review's settled task, a stimulus's activation, a
  marked delivery's task. Where that link is gone (a log cut short, an activation's story lost), a record's
  `trace_id` still puts it in its trace. A trace is called by its root's id. A task reviewed in a batch whose review
  hangs in another trace says where it was reviewed. Logs written before D121 carry no `trace_id` and no delivery
  marker: among them alone, a direct task's answer is still matched to its journal line by time and headline, and
  nothing newer is ever matched that way. An audit record is of the task it names (decision D135); one written before
  names none, and is placed by the chain of its task's pulses, then by its session within a minute of the task. The board draws the graph as spans; `inspect_system` (`view: traces`) and
  `nypi trace <c-…|a-…|t-…>` describe it in text.
- **A task's story** (`story.rs`, decision D135). Every round and resume of a task, as steps: what it was asked, the
  models' words, the tools with their results, the notes of the harness. `Scope` says which records are of it: those
  that name it, and, for older ones, those its `pulses` led to. The board's task page and a trace's detail are drawn
  from it; nothing else parses the audit log for a story.
- **The Principal's activations** (`activations.rs`, decision D135). One reading of an activation's log (`Act`: its
  model calls, tools, nudges, reviews, what it decided), of its row from the index and the journal, and of what was
  spent, for `/api/now`, `/api/activation/:id`, `/api/task/:id`, traces, telemetry, schedules, and the economics.
- **Economics and health** (`economics.rs`, `usage.rs`). A spend is a chat turn (its turn log), a model call of the
  Principal's (its activation's `AssistantTurn`; the decision journal's line of the whole activation for a log that
  has none), or a worker's model call (the audit log, source `agent`); chat's and the
  Principal's own calls are in the audit log too and are not counted from there again. The cache hit rate has one
  definition, the share of every prompt token read from the cache: `cache_read / (input + cache_read +
  cache_write)`, none when no prompt token was spent. `nypi_board_proto::Usage::cache_hit_pct` and the page's
  `cacheHit` say the same (the wire crate depends on nothing of NyPi, so it is written there again, and a test holds
  them together). Health counts the audit log's retry notices, error alerts, the approval reviewer's decisions, and
  the fabric's calls through the same scan the traces and telemetry use.
- **`ReadCache`** (`cache.rs`). What is kept between reads belongs to whoever reads, never to the process: the board
  holds one, the hub's conversation holds one for chat's lookups and the Principal's reviews (`ChatOptions::reads`,
  `observe::Sources::reads`, `PrincipalParts::reads`), and a command or a test makes its own; dropping it lets go of
  everything it kept. It keeps each audit file's records as far as a scan reads them, read again only from where it
  was left, and beside them the alerts among them, taken out as each line is read, so the board's inbox, which asks
  at every look, reads only what was appended (decision D147); window marks by which a window seeks to its start
  (decision D120); each file's model calls, read once per
  append; what is made of one whole file (a session's steps, whether a task left a change unchecked, an activation),
  once per state of that file, within 48 MB of what is kept rather than of what was read, so a list of hundreds of
  finished tasks parses none of them again (decision D135); and views a caller builds once per
  state of the files it read (stamped before reading, so a file changed during a build shows changed at the next
  look), keyed by home, type, and name, so no view is served to another home. A file's state is its length, its time, its device, and its inode
  (`FileStamp`), so one written whole and renamed into place at the same length is seen to be another. A session is
  read line by line, and one past 256 MB is said to be unread. Files gone from disk or unasked for
  two hours are let go (looked for at most once a minute), each kind keeps at most 96 files or 64 views (least recently used first), and builds and
  parses run outside its locks, except the audit records', which a second reader waits for rather than parse the same
  lines again.

## 5. Decision log

| ID | Decision | Rationale | Revisit when |
|---|---|---|---|
| D1 | Rust | §1 | never (foundational) |
| D2 | Keep Pi TS sources in `packages/` as reference | Keeps upstream history for reading and diffing; it is not built | Superseded by D18 |
| D3 | (Revised by D40.) Send system prompt and tools as request parameters, not transcript system messages | Simpler and correct; Pi's design mainly saves prompt cache on mid-session tool changes, which M1 does not do | Tools start changing mid-session (MCP hot-plug, M2) |
| D4 | No in-process plugin loading | A compiled binary cannot load TS extensions; dynamic libraries are unsafe. Extension points: MCP, skills, subprocess tools | n/a |
| D5 | One agent loop plays all roles in M1 | The full cognitive architecture needs the pulse bus; ship a working agent first | Chat and worker split in M2 (§4.2); other modules later |
| D6 | Session file format compatible with Pi's v3 entry subset | Lets tooling read both; there is no reason to invent a new format | n/a |
| D7 | Line-based interactive mode instead of a full TUI | Steering needs concurrent input, which is simplest with a stdin reader thread. A ratatui TUI comes later. | Superseded by D20 |
| D8 | Env files load into a private lookup, not the process environment | `~/.env` holds unrelated secrets; exporting them would let any `bash` call read them | n/a |
| D9 | Telegram access by host-printed pairing code | A bot username is public. Pairing proves physical access to the host, without the user editing JSON by hand. | multi-user (M4) |
| D10 | `self_prompt` is the only write path to `self.md` | Every self-modification is versioned with a reason, so the user can inspect and roll it back | n/a |
| D11 | The status line is enforced by parsing plus one nudge, not by a structured-output tool | Works with every provider and keeps replies natural. One nudge bounds the cost, and the harness derives a status when the model still ignores the rule. | Providers with reliable structured output everywhere, or the task ledger (M3) owning task state |
| D12 | Approval is a separate policy from the guard, asked through the front end that started the run | The guard refuses what is never acceptable; approval asks about what is sometimes right. Keeping them apart lets approval rules be broad without blocking work. Print mode has no one to ask, so it denies. | Out-of-band approval (approve a print-mode request from Telegram) once the bridge runs as a service with a shared request queue |
| D13 | Proactive reports reuse the Telegram bot, send-only, from any front end | It is the channel the user already paired. Sending needs no polling, so it does not conflict with the bridge's single `getUpdates` consumer. | More channels (M3 notifications) |
| D14 | Other processes reach the bridge through a Unix socket, not through Telegram directly | Telegram allows one `getUpdates` consumer per bot. A local socket with owner-only permissions keeps the bridge the only poller; anyone who can connect is already the user, and answers still come only from paired chats. | Remote hosts (M3): the socket becomes an authenticated network endpoint |
| D15 | Command tools run argv templates, never a shell string | Arguments come from the model; a shell would let them inject commands. Users who need a pipeline write it into their own script. | n/a |
| D16 | RPC keeps Pi's command and response records but streams NyPi's own event shapes | Clients written for Pi's commands work. Event payloads mirror NyPi's types (for example `message_update.event`, not `assistantMessageEvent`); translating every event would add a second schema to maintain. Session-tree commands (fork, tree, entries), `bash`, and HTML export are not ported. | A client needs Pi event compatibility |
| D17 | The Inspector observes the pulse bus as a synchronous tap, not as a subscriber with an inbox | The audit log must hold every pulse in publish order. An inbox can lag, drop, or reorder by priority; a tap runs inside `publish`, so a pulse exists only once it is recorded. The cost is that a slow audit write slows publishing, and a tap must never publish. | Audit writes become slow enough to hurt latency (move them to a dedicated writer that still preserves order) |
| D18 | Pi's sources move out of this repository into a sibling checkout `../Pi` (upstream history, no remote) | D2's condition, kernel parity, was met in M2. Two toolchains in one tree got in the way: Pi's TypeScript hook ran on NyPi commits, and searches and agents waded through 2,400 TypeScript files. A separate checkout keeps Pi readable and runnable while NyPi holds only NyPi. The repository's older history still contains Pi's commits; that is left as is. | Pi needs to be tracked upstream again (add a remote in `../Pi`, never here) |
| D19 | Chat hands the worker's report to the user verbatim instead of rewriting it | A small model summarizing a strong model's report loses detail and can misstate results (principles A2, A4). The report is already written for the user and ends with a status line. Chat keeps it as context so the conversation stays coherent, and never claims a result it has not seen. | A local chat model good enough to summarize, or reports long enough to need it |
| D20 | The full-screen UI is opt-in (`--tui`, `"tui": true`); line mode stays the default | Line mode works in every terminal, over SSH, in logs, and when piped; it is the fallback the full-screen UI needs anyway. The TUI drives the worker in a background task, which the line front ends' single-run loop does not need. | The TUI has been used daily without regressions: make it the default for interactive terminals |
| D21 | Providers speak each vendor's REST API directly, without vendor SDKs; Bedrock's SigV4 and event-stream framing are implemented in the adapter | One HTTP client gives every provider the same retries, cancellation, stall timeout, and secret handling. The AWS SDK for Rust would add a large dependency tree for one endpoint. The signer is checked against AWS's published SigV4 example, and frames are CRC-checked. The cost: only static AWS credentials (env or `~/.aws/credentials`) and Bedrock API keys work. | Users need SSO, assumed roles, or instance credentials: adopt `aws-config` for credentials only |
| D22 | The task ledger is an append-only JSONL event log synced per event; every run is a task; liveness is the owning pid; a cut-off tool call is answered as interrupted, never re-run | Appends cannot corrupt earlier records, and a partial last line from a crash is skipped. Making every run a task gives the watchdog full coverage without asking the model to file tasks. Pid liveness needs no lock server and is right on one machine. Re-running an interrupted call could repeat an effect (a deploy, a mail), so the model is told and decides, as in Pi's default for tools that are not replay-safe. | Tasks across machines (a pid means nothing there), or the log grows too large to fold on each read |
| D23 | The watchdog runs in every long-lived front end behind a file lock, not in a dedicated daemon; heartbeats prove liveness, not progress; it resumes dead tasks by launching `nypi tasks resume` | No extra service to install or keep alive: whichever NyPi process is up does the checking, and the lock stops double reports. A liveness heartbeat keeps a long build from looking stalled, while the in-process stall notice still reports a run without progress. Resuming through the CLI reuses the exact path a user would take, in the task's own session and directory, with approvals going through the bridge. | NyPi runs on several machines, or the user wants checks while no NyPi process is running (then: a launchd timer running `nypi watchdog`) |
| D24 | Specialists are directories of plain files (`profile.json`, `instructions.md`, `experience.md`); external ones are argv templates with a per-CLI stream parser | Files are easy to read, edit, version, and copy between machines, like skills. A template plus a parser covers any agent CLI without code for each; Codex and Claude Code get parsers for their JSON streams, anything else can use `text`. The external CLI keeps its own sandbox and permissions, so NyPi's Inspector does not see inside it: its output is logged verbatim instead (A4). | Specialists need structured skills or evaluation data beyond Markdown, or a CLI needs a protocol (for example ACP) rather than a stream |
| D25 | Delegation is a blocking tool call one level deep, with the specialist's report returned to the delegating agent for review | A tool fits the agent loop unchanged and keeps the delegating agent accountable (B2): it sees the report, verifies, and reports. Blocking keeps one task at a time per agent, which the ledger and the chat/worker split already handle (chat stays responsive). One level avoids runaway chains of agents delegating to each other. | Several specialists should work in parallel, or a specialist needs its own team |
| D26 | Goals are a user-owned Markdown file that the agent edits line by line through a versioned tool; scheduled reviews are opt-in | The goals are the user's, so the file stays readable and hand-editable, and the agent never rewrites what it did not mean to touch. Versioning with reasons (as for `self.md`, D10) lets the user see and undo every change. Autonomous reviews spend money and act on the user's behalf, so they run only when the user asks or configures them. | The DMN (M4) decides on its own when to review goals |
| D27 | Citations are references the harness hands out and checks, not free-form links the model writes | A model cites more reliably when every result already carries a short handle, and a handle can be checked: the harness knows exactly which call it names, so a made-up citation is caught instead of trusted (A4). The cost is a few characters per tool result. Files and URLs are still cited as text and are not checked yet. | Claims need checking beyond whether a reference exists (for example that the cited output supports the claim) |
| D28 | Reflection is a separate, tool-free call after qualifying tasks; it writes only lessons to the self-prompt and only proposes skill changes | A separate call reviews the whole run at once instead of distracting the agent mid-task, and without tools it cannot act on what it concludes. Triggers keep the cost to tasks that can teach something, and the prompt makes an empty result the norm, so the self-prompt does not fill with trivia. Skills are shared procedures, so changing them stays the user's decision. | The memory module (M4) gives lessons a better home than the self-prompt, or proposals are good enough to apply with approval |
| D29 | Out-of-band channels are desktop, webhook, and command; e-mail goes through a command such as sendmail rather than a built-in SMTP client | A webhook reaches most chat tools and push services, and a command reaches everything else, including mail through the user's existing sendmail or msmtp setup, which already holds their credentials and handles TLS. A built-in SMTP client would mean storing a mail password and maintaining TLS and auth code for one channel. Every notice goes to every channel to keep the setup obvious. | Users want different notices on different channels, or need e-mail without a local mailer |
| D30 | (Revised by D33.) Memory works without an embedding model: BM25 over text plus agent-written tags, with embeddings blended in when an endpoint is configured | No embedding endpoint is available through the user's gateway, and a local model means downloading a runtime and weights, which waits for the user's approval. The agent writing tags in several languages when it remembers, and phrasing recall queries itself, covers most of what semantic search adds for a personal memory of modest size. Vectors are stored with their model, so a later model change never mixes spaces. | A local embedding model is approved (it plugs into the same slot), or the store grows past what a full scan per query handles |
| D31 | Memory retrieval is gated (relevance times a weighted mix of relevance, importance, emotion, and activation) rather than the additive score first planned; activation follows ACT-R with a time constant per kind | An additive score lets importance, emotion, and recency outweigh relevance, so a vivid but unrelated memory (a death in the family) could surface for a question about bike tyres: wrong, and in that case hurtful. Multiplying by relevance makes it a gate, while the mix still lets an important, felt, or often-used memory win among relevant ones. ACT-R activation captures both recency and frequency of use, which a single exponential of the last recall misses, and events go stale faster than preferences. BM25 is squashed with a fixed κ instead of normalizing by the best hit, so a weak best match stays weak. | Recall quality data shows the weights or time constants are wrong, or the valve needs a calibrated probability rather than a score |
| D32 | The memory valve attaches memories to the user message, not the system prompt, and reads the situation with a word list rather than a model | The system prompt is the start of the cached prefix: changing it every turn would re-bill the whole conversation, while a block on the newest message changes nothing before it, and the session then records exactly what the model saw (A4). A classifier model on the hot path would add latency and cost to every message for a decision whose mistakes are cheap: a wrong guess only moves the threshold, and the sensitive rule and the agent's own judgment still apply. | Mode detection is wrong often enough to matter, or a small local model makes classification nearly free |
| D33 | (Revised by D112.) Memory relevance is semantic first, from embedding sources tried in order: named endpoints, then a local Qwen3-Embedding-0.6B (Q4_K_M GGUF) run in-process with candle; keyword evidence only adds. Revises D30 | Keyword search cannot match a paraphrase or another language ("teeth checkup" and "dentist", Chinese questions about English memories), which matters most for the valve, which matches the user's raw words. The gateway serves no embeddings, so a local model is the working default; an endpoint listed first takes over when one exists. Qwen3-Embedding-0.6B is strong in Chinese and English for its size; Q4_K_M keeps 97.5% cosine fidelity at a third of the f16 size, the size and speed the user asked to balance. candle keeps the single compiled binary with no service. Centering against a fixed set of generic memories, not the store's mean, works the same for one memory or thousands. Keywords stay for exact tokens (names, numbers, file names), which embeddings blur. | A better small multilingual model appears, the store grows past a full scan per query, or relevance data shows the calibration is off |
| D34 | Recall while typing runs the valve's own recall on the draft after a 250 ms pause, shows what would be attached, and caches the query vector; drafts are never written to the audit log | Recall on every keystroke would embed partial words and flood the bus; a short pause gives a settled draft and still finishes well before the user sends. Showing exactly what the valve would attach makes the coming context visible and correctable (A2) instead of a second, differently tuned recall. Unsent text is the user's thinking, not their message: recording it would make the audit log hold what they chose not to say, so only its length is logged (A1 is served by the pulse, not its content). | Hints prove distracting, or the Thinking module (M4) wants drafts to start work early |
| D35 | The user portrait is learned by a background model call after each turn from the user's own messages (heard as pulses), and every trait must quote them verbatim, checked by the harness | Inferring who someone is takes judgment that keyword rules cannot give, but it must not slow the answer, so it runs after the turn, like reflection. Hearing `userMessage` pulses rather than the worker's prompt keeps it on the user's words in chat mode, where the worker only sees chat's instructions. A model asked to describe a person will also invent; requiring quotes the harness can find makes every trait traceable to what the user actually said (A4) and drops the rest, the way citations are checked (D27). The portrait stays small and non-sensitive because it is in every prompt; facts and anything sensitive stay in memory, which is recalled only when relevant. | Traits drift or duplicate as the portrait grows, or the DMN takes over consolidating it |
| D36 | Timers and conditions are a harness-written schedule log checked by every long-lived front end behind a lock, with prompts fired as separate processes; firings are recorded before they act | The same shape as the watchdog (D23): no daemon to install, one process acts per round, and `nypi schedule tick` covers the time no front end runs. Running a fired prompt in its own process keeps it independent of whatever the front end is doing and gives it its own ledger task. Recording first makes a firing at most once, which is right for reminders and tasks with effects. A command condition runs unattended later, so it is checked by the guard and approval policy when it is set, as the bash call it is. | Many schedules need sub-minute precision, or an always-on service is approved |
| D37 | The DMN is an opt-in, budgeted pass started by the scheduler when the whole system is idle (read from the ledger), run as a task that may act within what the user would expect and answers NOTHING or a short note | Acting unasked and spending money need the user's consent (as for goal reviews, D26), and a daily cap on passes and tokens bounds the cost of a mistake. Reading idleness from the ledger covers every front end and process without new plumbing, and makes a pass unable to trigger the next. A digest of goals, tasks, schedules, and commitments gives one cheap call enough to notice unfinished business; silence as the expected answer keeps notes rare enough to be read. | Passes are too costly or too quiet in practice, or the Thinking module should share the digest |
| D38 | Thinking runs beside chat as a tool-free reasoning call per substantial message, publishes a thought pulse, and chat decides whether to follow up, in a turn the user sees only if it says something | Chat must answer at once (R1), and depth arrives later (§4.2): a separate call on the strong model gives the deeper look without delaying the reply, and needs no tools, since acting stays with the worker. Chat already knows what it told the user, so it is the right judge of whether the thought adds anything; holding the follow-up turn's events back keeps a SKIP invisible, so a correct quick answer costs the user nothing. A newer message cancels an older thought, which would be stale. | Follow-ups are too frequent or too rare in practice, or a local model makes thinking cheap enough to run on every message |
| D39 | NyPi supports the legacy HTTP+SSE MCP transport (2024-11-05), which Pi does not, and falls back to it as the spec's backwards-compatibility section describes | Many deployed servers still speak only the old transport; the spec tells clients to try Streamable HTTP first and fall back on 400, 404, or 405, so a configured URL works either way without the user knowing which one the server speaks. The rest of the MCP client follows Pi's behavior (session recovery, GET stream, resumption). | Legacy servers are gone, or the spec removes the fallback |
| D40 | The system prompt and tools are carried in the transcript as Pi does (revises D3): a leading system message, then section and tool updates; providers send updates in place only for models flagged as accepting them, and fold the rest | Prompt sections now change mid-session (goals, portrait, self-prompt, skills), and tools do too (MCP list changes), so rewriting the head on every change throws away the provider's cached prefix. Appending keeps the head byte-identical. Folding for unverified models keeps their requests as before, so nothing breaks while the flag is off; Pi's catalog enables it only for verified models, and none in the current snapshot is. Live, the gateway accepted mid-conversation system messages, but its prompt caching hit and missed identical prefixes inconsistently, so the gain could not be measured there and the flag stays off for it. | A provider is verified for in-place updates or tool changes, or the cache gain is measured |
| D41 | Four tunings from the first side-by-side evaluation (11 samples, Lucia against Claude Code on the same fixtures and checker): the schedule tool steers content watches to command conditions and warns when a prompt can fire often; a small, understood change is not delegated; the valve also ranks a long message's keyword form and counts instructions such as suggest and list as tasks; a convention the request leaves open is answered both ways when it changes the result | Each change answers one observed gap. Lucia watched a log with a repeating `fileChanged` prompt, a model run on every write, where a `grep` condition costs nothing until it fires; the tool did not say what each choice costs, and the note in its result arrives while she can still choose. Every coding sample went to Codex: correct, but 98 to 148 s against 12 to 48 s for samples she did herself, including a two-line fix. B2 sends professional work to specialists; B1's leverage clause says to outsource when it is cheaper, and for a change smaller than its own brief it is not, so the threshold applies B1 within B2. An English request missed the Chinese memories it was about, for two reasons found on the re-run: "Suggest" did not read as a task, so the casual threshold (0.45) applied, and in a one-shot run the local model was still loading when the 2 s limit ran out, so recall was keywords only. Waiting for a load in progress costs once per process; the 2 s limit still protects against a slow endpoint. The keyword form adds a margin (the allergy memory scored 0.29 against the 0.25 threshold) for one more local embedding, only for long messages. Re-run with all four changes, the six affected samples passed every check: the log watch became a `grep` condition with a notify, the rounding answer gave both totals, the valve attached the allergy memory, and the performance fix was done without delegating (67 s against 98 s). A one-cent difference came from rounding per order or per total, which the request did not settle: giving both results is the context B5 asks for. | Repeated runs show a change does not help, or a cheaper check (for example a cost estimate per schedule) replaces the guidance |
| D42 | Transient provider errors are retried by the runtime with Pi's classifier, budget, backoff, and events (Pi parity) | One dropped connection failed a whole `nypi -p` run on its first request, a gap in M1's kernel parity. `post_json`'s retries cannot see it: the request had connected, or the stream had started. As in Pi, the retry lives above the provider and the error stays in band (`StopReason::Error`), so providers are unchanged. Differences from Pi: (1) reqwest's error wording is added to Pi's patterns, because Node's wording never matches it; (2) the failed reply is not omitted with a context-edit entry, since NyPi's transform already drops errored replies at every request; (3) Pi's `retry.provider` (SDK timeout, SDK retries, server-requested delay cap) is not ported, because NyPi has no SDKs and `post_json`'s limits are fixed. The legacy `retry.maxDelayMs`, which Pi migrates into `retry.provider`, is accepted and ignored; (4) an abort right after a retry ends it as `Retry cancelled`, where Pi reports the aborted reply as a success; (5) compaction and branch-summary calls are not retried, and Pi's `summarization_retry_*` events are not ported (done by D43; NyPi has no branch summaries). | Summaries or the chat module fail on transient errors in practice, or a provider needs a server-requested delay cap |
| D43 | Retries cover every model call: compaction summaries use Pi's per-call retry and events, one-shot calls retry without notices, and the chat module shares the runtime's run-level rules (extends D42) | The flaky proxy fails summaries and background calls as often as runs. A failed summary leaves the context full, so the next run overflows. A failed thought or reflection is silently lost. Chat's fallback, which hands the message to the worker, only made the worker hit the same dropped connection. Compaction follows Pi: only the model call is retried, and its steps are Pi's `summarization_retry_*` events. Chat and the one-shot calls have no Pi counterpart, so they take the closest Pi behavior with the same `retry` settings: chat is an agent turn, so it gets the run-level rules; one-shot calls are single requests, so they get the per-call helper. One-shot retries stay silent because no one waits on them, and their final failure is already recorded. Compaction now has its own abort scope, so an abort stops a summary or its wait. As in Pi, an abort during the compaction before a prompt aborts the prompt, and an aborted run is not followed by compaction. | Background retries need notices |
| D44 | Context recovery follows Pi: Pi's overflow detector, one compact-and-retry for an overflowing or cut-off reply, and `context_edit` session entries to keep the failed reply out of model context (Pi parity) | NyPi checked six phrases, so most providers' overflow wording failed the run, and it never noticed silent overflow or a reply cut off by context pressure, both of which Pi recovers from. A cut-off reply is not an error, so the transform does not drop it; without an edit it would be replayed after the retry, and on every resume. Pi's own `context_edit` entry does this, keeps the reply in the file, and lets NyPi read Pi sessions that contain edits. NyPi's provider errors read `HTTP <status>: <body>`, so the 413 and Cerebras patterns gain that prefix. Differences: the one-attempt limit applies per prompt rather than until the next good reply, and recovery runs only right after a run, where Pi also checks replies older than the last compaction. A cut-off is judged against the limit the request asked for: NyPi's OpenAI-compatible, Responses, and Gemini adapters send none by default, so a stop at the server's default is not recovered (a review found it hid long answers on the user's gateway). | Mid-run threshold compaction before each request is ported, or a provider's overflow wording is missed |
| D45 | The context is compacted between turns once it crosses the threshold, through a `TurnHooks` hook in the agent loop (Pi parity) | NyPi checked the threshold only before and after a prompt, so one long run of tool calls (a codebase survey, a refactor) could grow past the window and fail on an overflow, which recovery then had to repair. Pi checks before every assistant response. A hook keeps `nypi-agent` free of sessions and compaction: the loop only lets the runtime swap the transcript between turns. The runtime's event forwarder persists messages a moment after the loop moves on, so the hook waits (up to 5 s) until the session holds the newest message; otherwise the compacted context would drop it. Compaction itself moved into a `Compactor` that `/compact` and the hook share. | The forwarder's lag becomes long enough to skip compactions, or the agent loop gains other per-turn preparation (Pi's prompt and tool refresh) |
| D46 | Thinking levels are clamped to what the model accepts, at the session and at the request, with Pi's rules (Pi parity) | NyPi kept any level and sent `xhigh` or `max` as-is to a reasoning model whose catalog entry lacks them, which a provider can reject; Pi offers those two only when mapped and clamps the session's level on every change. Clamping in `native_effort` covers every caller (runs, chat, one-shot calls); clamping in the runtime keeps what the UI shows and what the session records equal to what is sent. A model switch starts from the default level, as in Pi, so leaving a model without reasoning does not leave thinking off for good. | Per-model default levels are added (Pi's `getModelThinkingLevel`) |
| D47 | The system prompt's sections are rebuilt before every turn, and a change goes into the run as a section update (Pi parity) | Lucia edits her own prompt inputs during runs (the self prompt, goals, a project's AGENTS.md), and NyPi rebuilt the sections only at the start of a run, so a rule she just wrote did not apply until the next prompt; Pi rebuilds them before every turn. With transcript-carried prompts (D40) the change costs one appended update, and the cached head stays the same. The update is added like a queued message, so it is persisted and the next run's sync finds the transcript current. Sessions without a leading system message keep the prompt in the request and are refreshed at the next run only. | Rebuilding before every turn shows up in profiles, or tools need the same mid-run refresh |
| D48 | RPC gains Pi's retry, compaction, queue-mode, thinking-cycle, session-stats, and session-switch commands; their toggles are saved to the global settings file, as Pi does | NyPi's RPC claims Pi's command records, but a Pi client could not turn retry or compaction off, stop a retry's wait, change the queue modes (which `get_state` reported as fixed), or read session statistics. Saving toggles follows Pi's settings manager, so a choice survives a restart; `save_global` rewrites only the key it sets. `abort_retry` acts only between a retry's start and the retried run, as Pi's does, so it never aborts a request in flight. Queue modes became shared and changeable, and are read from Pi's `steeringMode` and `followUpMode` settings. The tree commands (`fork`, `clone`, `get_tree`), user `bash`, and HTML export are larger and wait for a client that needs them. | A client needs the tree commands, user bash, or HTML export |
| D49 | Pi's session-tree commands over RPC: entries, tree, fork candidates, fork, clone, and session names, with Pi's branching rules | The tree format came from Pi, but nothing could read or branch it: a Pi client could not show the tree, fork from an earlier message, or name a session. Forking writes a new file holding only the chosen path, as Pi does, so the old session stays intact and the new one names it as its parent; labels on the path are re-created at its end, and entries after a dropped label are re-chained past it, compaction's first kept entry included. Building the tree recursively, and writing it with serde's recursive serializer, would overflow a thread's stack on a long unbranched session, so it is built from the leaves up and written on a large-stack thread. | A front end other than RPC needs branching (the TUI's `/tree`), or sessions grow past what 256 MB of stack writes |
| D50 | The user's own shell commands run over RPC as in Pi (`bash`, `abort_bash`) and are recorded as Pi's `bashExecution` messages; session entries NyPi cannot parse are kept, and Pi's non-provider messages reach context as Pi converts them | A Pi client lets the user run `!command`, with the output joining the conversation, or `!!command` to keep it out; NyPi had no such command. Recording it as Pi's own message keeps the file readable by Pi, and the same projection makes Pi's sessions read correctly in NyPi: before, a line NyPi could not parse (a `bashExecution`, a `custom` message) was dropped, which also cut the entries after it off the branch. The command is the user's, not the agent's, so the Inspector's guard does not apply, but the audit log records it, and it shares the bash tool's process handling (`capture`): process-group kill, truncation, and the spill file. Its output is cleaned as Pi's `bash-executor` cleans it (escape sequences, binary control characters, carriage returns); the agent's `bash` tool is left as is, as in Pi, since programs writing to a pipe rarely add color. It runs inside a loop that keeps reading commands, so `abort_bash` can reach it; other commands wait. | The bash output should stream (Pi's `bash_execution_update`); `!` commands in the terminal and TUI followed in D54 |
| D51 | Tool paths are resolved with Pi's rules, including the forms macOS stores file names in, and `edit` accepts edits sent as a JSON string (Pi parity) | On macOS a screenshot name has a narrow no-break space before "AM", accented names are stored decomposed, and some names carry a curly apostrophe, so a path the user or the model types plainly did not open; models also copy `@file` mentions and Unicode spaces into paths, and some send `edits` as a string. Pi handles all of these; NyPi failed the call. NFD needs the `unicode-normalization` crate, the standard implementation and a small one. The fallbacks apply only when nothing exists at the path as given, so no existing name is shadowed. | Another platform stores names in a form a typed path misses |
| D52 | Models cycle as in Pi: through `enabledModels` (Pi's patterns: `provider/id`, a bare id, or a glob, each with an optional `:level`) when it names any model, else through every model with a key; RPC `cycle_model` | The last small gap in Pi's RPC. The scope keeps the user's order, takes each model once, and skips models without a key; a current model outside the scope counts as its first, as in Pi; a pattern that matches nothing raises a warning, and patterns that match nothing at all leave every usable model to cycle, as in Pi. A cycle records one model change and at most one thinking change, through the same switch `set_model` uses. Pi's `--models` flag and its choice of a new session's model from the scope followed in D54. | A front end wants a key for cycling |
| D53 | A session exports as a static HTML page rendered in Rust (`export_html`, `/export`), not with Pi's browser-side template | Pi's export is a page its own JavaScript renders, with about 300 KB of template and vendored libraries; carrying it would put non-Rust code in a repository that holds only the Rust workspace (D18), against the user's preference for compiled code. The user chose a static page instead: the current branch, Markdown rendered with `pulldown-cmark`, tool calls folded with their results under them, and messages a context edit left out marked. The page shows model and tool output, so it cannot run script: raw HTML in Markdown is shown as text, links keep only web, mail, and in-page targets, images must be base64 of an image type, and a Content-Security-Policy forbids script outright. Lost against Pi: the tree sidebar, search, filters, and syntax highlighting. | Exports need the whole tree or search |
| D54 | `!command` and `!!command` work in the terminal, the TUI, and terminal chat mode, as in Pi's TUI, but not over Telegram; the worker's abort reaches a running job; Pi's `--models` flag sets the scope and a new session's model | Pi's TUI runs the user's shell commands; NyPi had them only over RPC (D50). They go through the shared command path, so every terminal front end gets them at once. Telegram is left out on purpose: running host commands from a chat app is a different exposure, and its owner has not asked for it. A command runs as a worker job in the TUI and chat mode, and the worker's abort reached only tasks, so `/abort` could not stop a long command (or a manual compaction); it now reaches jobs too. In the plain terminal the command's process group does not get Ctrl-C, so Ctrl-C aborts it. `--models` replaces `enabledModels` for the run, and the user's new session without a chosen model starts on the default model when the scope holds it, else on the scope's first usable model at its level, as in Pi; a specialist or delegated runtime keeps the default model. In chat mode the command runs in the worker's runtime and its output is also handed to the chat module, which answers the next message. | Telegram users want `!` commands, behind approval |
| D55 | (Superseded by D56.) Observability is a read-only web page (`nypi observe`) over the audit log and the task ledger, at a depth the user picks, live over server-sent events, on the LAN behind a token | The user wants to see what the agent did and does, in as much detail as they choose, without the watching affecting it. Everything needed is already recorded by the Inspector and the ledger, so a separate process that only reads those files observes without any hook into the agent: no locks, no writes, no IPC, and a crashed observer changes nothing. Depth is one ordered setting (summary, steps, full, raw) plus filters, because what matters differs between "is it working?" and "why did that call fail?". Live rows are rendered by the server and inserted by a ~100-line script; the user chose that over reloading pages. The user chose LAN access for their phone: a 256-bit token in a link becomes an HttpOnly, SameSite cookie and leaves the address bar; HTTP is plain, so trusted networks only. Generated text in flight is not shown, since showing it would need the agent to publish its stream. | The page needs the reply in flight, a remote network, or history beyond what scanning the log per request handles |
| D56 | The owner watches and steers the agent from a board (`nypi board`): a long-lived service that every runtime links to over `run/board.sock`, joined with the stores on disk, served to a Rust/WebAssembly page with approve, deny, stop, and message | The read-only viewer of D55 answered "what is in the log", not the owner's questions: does anything need me, what is she doing now and is it going well, how did things end, why. Those need what only a running process knows (the current step, the reply being written, a waiting approval, the context gauge) and the power to act where one looks. A link per runtime publishes that without interfering: it exists only while a board listens, never blocks (bounded queue, drops counted), and sends reply text only while someone watches. Approvals became first-answer-wins across the front end and the board, so neither waits on the other, and actions reuse the abort and steering handles. The page is compiled Rust (Leptos) sharing its wire types with the service, chosen by the owner over server-rendered pages with more JavaScript; it is embedded in the binary. Same LAN token as D55, plus CSRF for actions. | Several owners, a remote network, or actions that need new mechanisms (resume and cancel from the board, editing goals and schedules) |
| D57 | Notices for the user go through a durable outbox: recorded before they are sent, open until a channel takes them or a front end shows them, sent again with backoff, and shown as "While you were away" when a front end opens; a desktop notification is the default channel | The audit found four ways a finding died on the way to the user: no channel configured (the default), a failed send dropped without retry, `nypi watchdog` printing to nobody after it had already marked the task, and a process exiting before it sent. All four are one defect: the notice existed only in the memory of the process that raised it. Writing it first makes delivery a state that can be checked and repeated (B6, A3), and showing open notices at the next start means being away never means not being told, even with every channel broken. The desktop default exists because a guarantee that needs configuration is not one; it is local, and `[]` turns it off. | Notices need per-channel routing or acknowledgement, or the board becomes the place they are read (phase 4) |
| D58 | A run nobody watches always reports: the watchdog, the scheduler, and the DMN start their runs with `--unattended`, whose result goes to the outbox however short the run, and whose failure to start or finish is posted before the process exits; stall notices repeat as the quiet doubles | A background resume that finished in under `notify.afterSeconds` reported nothing, although the user had just been told it was "resuming in the background"; one that failed in `Runtime::new` exited before any send, and a failed DMN pass was silent by construction. The threshold exists because a user at the terminal sees the answer; an unattended run has no such reader, so it never applies. One stall notice per quiet period meant a run that hung at 17:05 said so once and then nothing for the night. | Unattended runs become frequent enough that every result is noise (then: a digest) |
| D59 | `Continuing` stands only with a schedule, set during the run, that brings the agent back; otherwise the runtime tells the agent to go on, up to `maxContinuations` times, and then reports Blocked. Such a task is `Waiting` in the ledger, judged by its schedules. Revises D23's rule for a Continuing that never continued | The owner's worst case is work that stops with nobody told. A turn-based agent that ends its turn saying "Continuing" has stopped: no code ran afterwards, and the watchdog only alerted once and never resumed, because a resume would have copied the old status. Asking for a concrete way back turns the word into something the harness can check: a schedule the scheduler will fire (with its own at-most-once record and report), or more work now, or an honest Blocked. Tying it to schedules reuses a mechanism that already survives restarts, instead of a second timer in the ledger. Bounding the nudges keeps a model that only repeats itself from looping, and Blocked is the right end because the user is the only one left who can move it. | Agents get a way to wait on a running process or a child task directly, or the nudges prove too few or too many |
| D60 | A supervisor process (`nypi supervisor`, installable as a LaunchAgent) runs the watchdog, the scheduler, and the outbox retries when no front end is open. Answers D23's and D36's revisit conditions | D23 and D36 put the rounds inside whichever front end was running, so closing the terminal stopped all of it: a dead task was found, a schedule fired, and a DMN pass ran only the next time the user opened NyPi, which is the silent stop B6 forbids. The supervisor has no model, session, or tools, so it has little to go wrong and nothing to spend; sharing the existing locks lets it run beside front ends without double reports. A long-lived process rather than a launchd timer keeps the scheduler's 30 s cadence and condition bookkeeping; launchd restarts it, and its heartbeat file makes a hung one visible. Installing is a command, not a default, because a background service is the user's decision. | Linux needs the same (a systemd user unit), or the board's service takes over the rounds |
| D61 | A folder's own NyPi configuration loads only from folders the user has trusted, with Pi's trust store (path to decision, nearest ancestor wins); a terminal asks once, everything else leaves it out and says so | The evaluation showed one `write` to `.nypi/settings.json` turning the approval gate off and adding a shell as a tool for the next run, and a cloned repository could ship the same file. Pi gates exactly this; NyPi's analysis promised it for M2 and never built it. The question belongs to a person at a terminal, so unattended starts default to not loading, which fails safe: the run works with the user's own settings and reports what it ignored. | Users want a default (always or never) or per-resource trust |
| D62 | What the agent's tools may not touch is defined once (`Protected`: all of NyPi's home, any `.nypi` folder under the user's home, the supervisor's service file; secrets unreadable) and enforced twice: by the guard, exactly, for tools that name a path, and by the operating system's sandbox for every subprocess, with a text check only where no sandbox exists | Requirement 5 says the agent cannot modify the Inspector. The guard matched a `bash` command against one spelling of each path, so `rm -f ~/.nypi/audit/*.jsonl` passed, and it resolved `write` paths differently from the tool, so a leading space passed too. No reading of command text can be made sound: a shell has variables, `cd`, scripts, and interpreters. The kernel checks the file a call reaches, whatever the command looks like; the live test runs nine such spellings and all fail. Protecting the whole home instead of a list of files removes the question of which new file someone forgot (settings, trust, specialists, and the outbox had all been missed or would have been). Allow-everything-else keeps the sandbox from breaking ordinary work. | A sandbox for Linux (Landlock or bubblewrap), sandboxing MCP servers, or scrubbing inherited API keys from subprocess environments |
| D63 | Effectiveness is measured from NyPi's own records plus the user's verdict on each result: a `rated` ledger event (good, fixed, wrong, silent; `nypi rate`, `/rate`), and `nypi scorecard`, which judges a week against bars (zero silent stops; shares right without help, Done that was wrong, useful self-started work) and refuses to judge a share with too few verdicts | The evaluation of 2026-11-10 could not say whether NyPi is a good assistant: its ledger held eleven smoke tests, and every "Done" in it is the agent's own claim. The user's bar is their own experience (did it do the thing, did I have to push, did it go quiet), so that judgement has to be captured where the work is recorded and cost one key, or it will not be given. Computing the rest from the ledger, outbox, and audit log needs no new bookkeeping and cannot drift from what happened. Judging only rated tasks keeps unrated work from counting as success; a minimum sample keeps three good results from reading as a pass. The agent cannot rate itself, or the measure would be worth nothing. | Verdicts are too sparse to judge anything (then ask in the report itself, with a reply or a button), or the scorecard needs what is not recorded today: cost per task, memory recalled at the wrong moment, time to first response |
| D64 | Lucia runs as a daemon (`nypi daemon`): one always-on process holding the runtime, taking messages at any time on an owner-only Unix socket in the RPC protocol, with any number of clients (`nypi send`, `nypi attach`). The supervisor's first job becomes keeping it alive: start it, restart it at once when it exits, kill and restart it when its heartbeat stops, report a crash loop. Tools cannot reach the socket (sandbox, guard, peer check). Revises D23, D36, and D60, which avoided an agent service | The user's decision of 2026-11-11: the program itself should run all the time, ready for a message, and the supervisor is only there to see that it does not stay down. D60 had built the reverse, a watchdog with no agent behind it, so "always on" meant schedules fired while Lucia existed only for the length of a run, and reaching her needed an open terminal or the separate Telegram bridge. One living process is also what the original concept assumes: pulses, idle-time reflection, and a chat module that answers while work goes on all need something that is there between messages. Reusing the RPC loop gives the daemon a tested protocol with steering, approvals, and commands; broadcasting its records makes every client a view of the same work; and a command stream that never closes is what lets a run outlive the client that started it. The supervisor keeps its rounds because they must not depend on the daemon being well. Because a connection carries the user's authority (it can answer an approval), the boundary of D62 is extended to the run folder's sockets. | The Telegram bridge, plain `nypi`, and fired schedules are moved onto the daemon (one conversation everywhere); several tasks must run at once (A6); or a stuck run inside a live daemon needs a restart the heartbeat cannot see |
| D65 | The board has a System screen: the whole program as a map of modules in five regions, with their connections, each module's state read live, and the connections work is going over shown moving. The modules and connections are a hand-written list in the board service, held to the source tree by a test; the page (Rust, SVG) decides where to draw them | The owner asked to see the complete structure of the program at a glance. Until now the structure existed only in this document and in the code, and the board showed work, not the machine doing it; after the daemon (D64) there are enough moving parts (a supervisor, a daemon, front ends, modules that are on or off by setting) that "what is running, and what is it connected to" needs a picture. The structure cannot be discovered at run time (a module that is turned off publishes nothing, and most connections are function calls), so it is written down once, where the board can serve it, and a test fails when a listed file is gone, when a core source file is on neither the map nor the list of parts, or when a connection names a module that does not exist. State is never written down: it comes from the hub, the heartbeats, the settings, the stores, and the audit log at the moment of asking. The service says what exists and the page where to draw it, so a newer service's module still appears on an older page. Looking at the first live map found two bugs, fixed with it: a process that renamed its front end after linking never told the board, and the user's home directory, where the daemon works, was treated as an untrusted project because NyPi's own folder is in it. | Modules become something a process can report (then derive the map from the processes), or the map needs to show more than one runtime side by side (a terminal's Lucia and the daemon's as separate boxes) |
| D66 | NyPi across terminals and devices is one hub with a node on every device (design in docs/devices.md): the hub (the daemon) runs every agent loop and is the only writer of all state; a node per device (`nypi node` on a computer, a native app on a phone) carries out the hub's calls under that device's own Inspector and declares which tools it has; interfaces (terminals, the phone app, the board's page) and channels (Telegram, inside the hub) only talk and watch; the board stays a service of its own. Lucia's loop runs in the hub, not on the device; autonomous work beside the files is a delegated specialist. Planned, in seven steps | The owner will use NyPi from many terminals and devices at once, phones included, and it must be the same entity. Being one entity means some things have one decider: a reminder fires once, a message gets one reply, the self-prompt and the ledger have one current version. Equal peers that all think and act would need to elect a leader for exactly those things, which is this design plus elections and merging; without it they are several Lucias sharing a diary. The loop stays in the hub because devices go away (a laptop sleeps, a phone is in a pocket) and the thread must not go with them, because everything a turn needs (prompt layers, recall, session, ledger, steering, approvals) is there, and because a call over a private link costs tens of milliseconds against a model call of seconds. Nodes are thin but not dumb: each enforces its own guard, keeps running a started call when the link drops, and never carries out a call twice. Because a phone offers apps and sensors where a computer offers files and a shell, a node declares its tools instead of implementing a fixed list, and the node is a small library that builds for phones. On Android the node can operate other apps through an accessibility service; on an iPhone Apple allows no app that, so there it offers Shortcuts and the system's own data, and other apps are operated from a Mac. Model keys stay on the hub, so a lost device leaks none. The board is separate because it must show that the hub is down and because it listens on the network. The owner chose the board as an independent service, agreed to the central hub and to the loop in the hub, asked for the node to run natively on phones, and asked for plain names for the parts (hub, node, interface) on 2026-11-17. | Full capability is needed with the hub unreachable, no machine can stay on, several people share one NyPi, or links are slow enough that calls dominate a turn |
| D67 | After a review of the whole code against the owner's original brief, the code is reshaped in six parts, in this order: (1) a daemon thread is the whole Lucia: chat, worker, thinking, and recall are assembled for the thread, not by a front end; (2) one front-end path: every interface speaks the daemon's protocol, and a terminal without a daemon runs the same hub in its own process, so the per-front-end run loops go; (3) one pulse bus in the hub, with the scheduler, the watchdog, and idle passes as modules that publish pulses, and no helper processes or lock files; (4) delegation in the background, a specialist's completion coming back as a pulse; (5) crates that match D66: a hub crate, a node crate and its wire types, tools behind the place they run at, the runtime split by responsibility; (6) the hub holds the folded state of the stores it alone writes. All six parts are built (part 3 keeps the two lock files, since two hubs can run at once; part 5's node is the one in the hub's own process; part 6 follows the files, since the hub is not yet their only writer) | The review found the lower half of the system meets the brief (kernel, the never-silent chain, the Inspector, memory, portrait) and the upper half does not, for a structural reason: the code grew front end by front end before there was a daemon. The brief's first concept, "chat is chat, thinking is thinking", existed, but only three front ends started those modules (chat mode, the full-screen UI, the old Telegram bridge), and the daemon, now the main way to use NyPi, started neither; in the owner's own settings chat, thinking, and idle passes were all off, so Lucia was one worker loop. Six front ends each drove a run loop and re-implemented approvals, steering, stall notices, and drawing (about 4,100 lines). Pulses were recorded, not followed: one bus per conversation, and schedules, idle passes, and resumes as separate processes behind lock files, where the brief asks for a flow driven by pulses with the DMN inside. Delegation blocked the conversation it came from, against "start many at once". The services lived in the command-line crate, where a phone's node cannot reuse them, and the runtime was one 2,188-line object. Part 1 comes first because it is the brief's first concept and the gap the owner would meet the moment they used the daemon. | A part turns out to cost more than it returns once the parts before it are in, or daily use shows a different gap matters more |
| D68 | A node on another computer is built before pairing: `nypi node` is a process that links to a Unix socket of the hub carrying the node's protocol only, a second computer forwards that socket over SSH, and a thread's place can be a folder on such a device, with the device's own sandbox, protected paths, and guard as the node's last word | It delivers "works where the thing is" on a second computer now, with no cryptography of NyPi's own and no port opened on the network: SSH already gives encryption and proof of both ends, and the owner already has its keys. The node's protocol, the register, and remote places are the same whatever carries the link, so pairing and a listener can replace the forwarded socket without changing them. Opening a network listener and choosing how devices are paired is the owner's decision (docs/devices.md sections 4 and 15) and was not taken for them | The owner settles pairing and the transport; or a phone's node, which cannot forward a socket over SSH, comes next |
| D69 | Paths are followed as the kernel follows them, and the file tools check the file they open: `real_path` resolves symlinks one component at a time (a link's `..` is the parent of its target; a dangling link is its target), `read`'s name fallbacks are checked as `read` resolves them, `read`/`write`/`edit` hold `Protected` and open the resolved path, and the user's own skill folders are protected | A review of the code (docs/plans/optimizations.md, part 1.1) found three ways past D62's guard with a link the sandboxed shell may make inside the workspace: `escape/../settings.json` (the guard removed `escape` by spelling, the kernel followed it into `~/.nypi`), a link to a protected file not yet written (the guard saw a new file in the workspace), and `note's.txt` read through the curly-apostrophe form (the guard checked the straight one). The in-process file tools are outside the sandbox, so the guard was their only check. Resolving per component is what the kernel does; checking at the open closes the gap between check and use. Skills in `~/.agents/skills` load into every prompt without a trust question, so a planted one would steer every later run | A tool opens files by descriptor relative to a checked folder (`openat` with `O_NOFOLLOW`), which would close the remaining race with a link swapped between resolution and open |
| D70 | An approval question has one id, the Inspector's, everywhere, and the approver hears when its wait ends (`Approval::Asked`, `Approval::Closed`), whoever answered | The review (docs/plans/optimizations.md, part 1.2) found two ids per question: the board answered under the Inspector's, while the loops numbered their own (`approval-1`) and learned of nothing the board decided. A board answer let the call run, but every terminal kept the question open (the full-screen UI took the user's next Enter as a denial of it), the hub replayed it to new interfaces and escalated it as unanswered, and a terminal's own hub with no Telegram denied it at once although the board was showing it. One id and a closing notice make the board an interface like the others | The board becomes an interface on the hub's stream (devices.md section 11), when its own listener can go |
| D71 | A thread's place is typed (`PlaceKey`), and a task or schedule at another device records that device and folder (`remote`), so whatever takes it up goes back there; the hub's guard leaves a device's paths to the node, and the approval policy uses the device's home | The review (docs/plans/optimizations.md, part 1.3) found the uncommitted D68 work recording only the stand-in folder (`~/.nypi/places/...`) as a remote task's `cwd`: after a restart, a resume or a fired schedule opened a local thread there, inside NyPi's own folder, with this computer's tools, and every later attach at that device joined it. The stand-in names collided (`/a/b` and `/a-b`), the edit tool's fix-ups never ran for a remote call, the policy judged `~/.ssh` by the hub's home, the guard followed a device's paths on the hub's disk, the prompt named the hub's operating system, skills pointed at files the device cannot read, and a dropped SSH tunnel locked the device out for a minute | A device's folder configuration, context files, and schedule conditions are read at the device (the node offers them) |
| D72 | The hub's commands are typed once at the edge (`HubCommand`, `RuntimeCommand`), and both conversation loops use them, the runtime's commands carried out by one function; with chat in front every command of the worker-only loop still works, run on the worker once it is idle; the daemon is split by responsibility | The review (docs/plans/optimizations.md, part 2.1) found the two loops re-implementing dispatch over untyped JSON and drifting: with `chat.model` set about twenty commands were refused (`set_model`, `compact`, `fork`, `bash`, ...), reflection notices were never said, and `/followup` became an immediate message. Turning on the chat module, the brief's first concept, must not take capabilities away. Typing the commands makes the compiler point at a loop that does not handle one; the records going out stay JSON built in one place each, since the interfaces read them as JSON anyway. The 2,000-line daemon file mixed five jobs | The interfaces move to a typed client of their own (a crate of wire types beside `nypi-node-proto`), or a third loop appears |
| D73 | Never-silent and boundary seams closed together: a run that makes no progress for `stuckMinutes` (default 30; a tool's repeated identical output is not progress; a run waiting for an approval is not stuck) is stopped and ends Failed, saying why; calls of one reply are prepared side by side; a folder's trust, skills, and specialists are re-read before each run of an open conversation; a terminal's own hub is told what the other conversations do and degrades on an unknown chat model as the daemon does; `post_json` retries only transport failures; keys are redacted from `Debug`; an empty read rule is left out of the sandbox profile; a peer's ancestry is read with a system call, and the bridge socket refuses the hub's own children too | The review (docs/plans/optimizations.md, parts 2.2 to 2.4 and 3.5) found: the heartbeat beat on a timer whatever the run did, so a hung stream or MCP call kept its conversation busy and everything queued behind it waiting, for good, while the watchdog saw a live task; one call waiting for approval left the reply's read-only calls unpolled after they were announced; `nypi trust yes` reached an open conversation only when it closed (the home conversation never does); standalone and daemon differed for no reason; two retry layers multiplied to sixteen attempts and slept through quota errors unseen; a Seatbelt deny with no filter would deny every read; and each connection could start up to 64 `ps` processes. Not done here: the tokenizer download is not pinned to a hash, because the upstream file's hash and commit cannot be checked from here, and Linux still has no sandbox | Long silent tools (a build with no output for half an hour) are stopped in practice, or Linux becomes a platform NyPi is used on |
| D74 | The node journals each call it takes and each result until the hub acknowledges it; a call outlives its link for a lease and its result is handed over on the next link; the hub waits for it across links; the System map shows the devices. One board link for the whole hub is left for the board's own phase | The review (docs/plans/optimizations.md, parts 3.3 and 3.4) found the node's "at most once" in memory only, and every running call cancelled the moment a link dropped, so a Wi-Fi or SSH flap killed a build and lost its result, against devices.md section 7. The journal is the node's because only the node knows what it carried out; acknowledging lets it forget. One board link per hub needs the board's protocol, service, and page to show threads inside a process, which is a change to the board's phases rather than to the hub; the relabelling the review found (a sourced run renaming its thread) is fixed without it | The board shows threads within a process (board phase 2), or calls longer than the lease are common |
| D75 | Chat's history is kept per worker session and read back when the conversation opens again; a task waiting on several specialists waits for all of them (wakes read typed: schedule or delegation). Left for designs of their own: a conversation that is not bound to one place (the home conversation as Lucia's continuous stream, one task using several devices), and chat speaking up unasked when a task settles | The review (docs/plans/optimizations.md, parts 3.1 and 3.2) found chat's history only in memory, lost at every restart and idle close, and a waiting task released by the first of several specialists' reports. The larger items change what a conversation is (D66 binds a thread to a place) and how often Lucia speaks unasked (D19 shows the worker's report as the artifact of record); each needs a design that weighs noise, cost, and the devices.md section 5 shape, not a change made in passing | The owner wants one conversation across places, or chat's silence after a task is felt as a gap |
| D76 | The ground the V2 redesign (docs/plans/v2-plan.md, phase 0) stands on: tool subprocesses, external specialists, and stdio MCP servers start without the keys NyPi was started with, unless the owner names one (`sandbox.allowEnv`, `passEnv`, `env`); Linux gets the tool sandbox through bubblewrap, with the guard still reading command text there; the core and chat prompts gain a fixed `<partnership>` block (intent over literalism, mode calibration, inquiry before escalation with the human-only boundaries named, voice) | D62 left three gaps open: inherited API keys reached every `bash` call (`env` printed the model's key), Linux had no sandbox, and both were listed as remaining. A deputy that is to hold credentials and run unattended (phases 1 to 5) must not hand its own keys to whatever it runs. A deny-list of names is used, not an allow-list of variables, because builds depend on variables nobody can enumerate, while keys follow a few naming shapes; a key under another name stays the owner's to keep out of the shell. Bubblewrap is on most distributions and needs no privilege, where Landlock would need new code per kernel version; it cannot refuse what does not exist yet, so the text check stays on beside it. The conduct rules are in the read-only prompt because vision.md section 5 makes them the owner's terms, like the conduct principles | A key appears under a name the shapes miss; or bubblewrap is unavailable on a system NyPi is used on, and Landlock is the way |
| D77 | What NyPi keeps is a crate of its own below the runtime, `nypi-vault`, in three tiers: episodic memory (moved there with the JSONL folds), Lucia's own Markdown vault with a heading-chunk and `[[link]]` index searched by meaning, words, and one hop of links, and an asset registry a model may read beside a sealed secret store it may not: secrets are named by `cred://` handles, used by the harness in `http_request` under the Inspector's approval, and scrubbed from everything that comes back | vision.md section 4: a multi-year deputy needs more than a flat log of sentences. A project, a server, or a procedure has structure, history, and relations, which Markdown with links holds and a person can read and correct; flat memories cannot. The vault is hers and inside NyPi's home, so the sandbox that keeps tools out of `~/.nypi` protects it for free and she writes it only through tools that check every path. Assets and secrets are split because she must be able to read what she manages and when it renews, while a key in a prompt is a key in every log and every provider's hands; a handle can be shown, traced, and approved per host. Scrubbing is by value, over all stored secrets, because a server can echo a credential back in a body or a header. No database: the files stay inspectable and the index rebuildable | The vault outgrows an in-memory index (tens of thousands of notes); a provider needs a signing scheme a header cannot carry (SigV4, OAuth refresh); or secrets must be shared with a device's node |
| D78 | Persistence is a matter of roles, not of counters: the chat module is the principal that gives a task as a brief (`done_when`, `bounds`) and reviews its report before the user hears of it (`continue_task`, at most `tasks.maxReviewRounds`); the Thinking module also observes a run's course from `turnCompleted` pulses and steers it rarely; a task pool runs up to `tasks.maxConcurrent` tasks, each with a vault workspace whose `brief.md` and `findings.md` are in every turn's prompt; `nypi-eval` measures the result on twelve tasks with a hurdle each | vision.md section 6 and the reviews behind docs/plans/v2-plan.md: the agent stopped as Blocked where a way existed, reported Done on a specialist's word, and walked the same dead end again after a compaction. Rules of the kind "retry three times" or "a `.csv` needs a parser" fix the case they were written for and fail the next; a person keeps at a task because someone asked for a result and will look at it, because they keep notes, and because a colleague says "you tried that already". D19 (the report verbatim, chat silent) is superseded for tasks chat started: the report still exists verbatim in the record and on the board, but what the user hears has been checked against the brief | Error counters and file-type gates in the runtime (the plan forbids them, and they are what made earlier agents brittle); a separate reviewer model (a third model, a third prompt, and nobody accountable to the user); an isolated runtime for every task including the first (a follow-up question would no longer find what the task read); findings kept in the session only (compaction is exactly what loses them) |
| D79 | The hub holds one conversation, the primary stream, instead of one per folder: every interface attaches to it and brings its ambient focus (a folder, and the device it is on), and a run works where the focus of its message is. The runtime's place is routed for that: a folder here or on a device per run, an optional `device` on each file and shell call, `on_device` for what only one device offers, and the Inspector judging each such call with a guard and policy seated at its target. `<active_tasks>` and `<devices>` replace `elsewhere`; a waiting task names what it waits on (`AllOf`, `AnyOf`, `Schedule`, `Approval`); `nypi-hub-proto` holds the wire types | vision.md and D75's open item: the owner has one deputy, not one per folder. With a thread per folder, what was said in one terminal was unknown in the next, Telegram talked to a different conversation than the terminal did, and a task could not use a second device. The node protocol already carried a folder with every call (D66), so "where" never had to be a property of the conversation: it is a property of the message | A principal conversation in front of per-folder worker threads whose records are relayed (two kinds of conversation, and every interface has to tell lanes apart); switching the runtime's settings per focus (a project's settings can turn approvals off: applying them mid-conversation by where the last message came from is a way to lower the guard by walking into a folder); the hub's own machine as a named remote device everywhere (every record and test would name a device for the common case) |
| D80 | Devices on the owner's network are paired once and held to what they were paired as: each has an Ed25519 key, links are TLS 1.3 with a self-made certificate on both sides and the hub's key pinned by its fingerprint, a pairing code works once for ten minutes, and the hub records each key as a node or as an interface and routes its links by that alone. A device's folder context is read through its node, a schedule's command condition runs on the device it was set at, every runtime of a process shares one board link, and the board shows the task tree, the devices, and the vault's last notes | devices.md section 4 asked for it from the start, and D79 made it matter: once one conversation spans devices, a node on a laptop is one compromise away from speaking as the owner unless its link cannot carry a command at all. Authority by role at the transport is checkable in one place. A tailnet already gives the devices addresses, encryption in transit, and NAT traversal, so the hub needs one port and no infrastructure | One key per device with the role sent in the hello (the role is then a claim); an authority and signed device certificates (a second secret to guard, for a handful of devices one person owns); relays, STUN, or mDNS (the tailnet is the network); streaming the task tree and the registers over the board link (the board reads the same files the hub writes, and a second copy of that state can only disagree) |
| D81 | Things reach Lucia through channels behind one trait (`name`, `run`, `deliver_notice`, `ask_approval`): Telegram, and an inbound webhook that takes notes, links, and files from the owner's other programs with a bearer secret from the secret store, saves them to the vault's inbox as they came, and gives the conversation the task of filing them as material that is nobody's instruction. Idle passes keep the vault in order within their existing budget: the harness archives the workspaces of tasks settled for `vault.archiveAfterDays`, and the pass files the inbox, distils memory into entity pages, and drafts playbooks from lessons that recurred | vision.md section 4: a deputy's memory is only worth having if things get into it without ceremony and do not rot there. Sharing an article from a phone must be one tap, and the note must exist even if every later step fails, so it is saved before anything else. An inbox nobody empties and workspaces nobody puts away are the usual end of a notes system; idle time is the moment that costs the owner nothing. What comes in from outside is the classic way an agent is told what to do by a stranger, so it enters as a file and a sourced prompt, never as the owner's words | A channel that runs the model itself (a second place where prompts are built and rules apply); the webhook's secret in settings.json (a file the agent reads); fetching links inside the channel (network calls outside the Inspector, and a slow page would hold the request); archiving by a folder's age alone (a workspace of a task that waits on the owner for a month would vanish); a consolidator with a budget of its own (a second meter beside the DMN's) |
| D82 | The user comes first in the chat module: a task is handed over as a one-line topic with the conversation attached verbatim by the harness, its worker sets what counts as done in the workspace's brief and the review reads it there; chat may look up Lucia's notes, memory, assets, schedules, and goals itself, read-only; a message joins the turn chat is giving, messages in a row are one turn, and one that arrives during an unseen review or thought stops it and is answered first; a runtime beside the conversation connects MCP servers in its own task, and the conversation's own worker begins a fresh session for a task at another place | Principle A5 (the user's instructions come first and get an immediate response) and R1 (chat speed): a fast model copying a stack trace into an `instruction` costs seconds and drops detail; a two-step task to read Lucia's own note is slower than the question deserves; a review the user cannot see must not keep the user waiting; a task must not wait on an MCP server that is slow to start; and a transcript from one project misleads the next | Asking chat for a better summary (the loss is in retelling at all); a separate call to derive `done_when` before the task starts (a second wait, and the worker knows better after looking); giving chat the worker's tools with an approval on writes (the line between talking and acting would be a setting, not a fact); queuing a message behind an unseen review (the user waits for something they cannot see); a session per task on the conversation's own worker (a follow-up in the same project would lose what the last task read) |
| D83 | The round lock of the scheduler and the watchdog is a POSIX record lock the process notes, not `flock`; unpairing closes a device's open links at once; a trusted folder on a device lends its skills and native specialists to runs there, and a delegation works at the run's focus; `delegate` can start a race whose first success is reported and stops the rest, waited on as `AnyOf`; notices go through the channels the daemon runs | The flaky test was a real defect: a lock inherited by a forked child made a round skip, so a schedule could miss its moment under load. The rest closes what D79 to D81 left open: an unpaired device must stop being able to act on its open link (R5), the device's own project knowledge must reach the work done there (B5), parallel probes need a winner that stops the others (A6), and one way out for notices keeps the channels the single place that reaches the owner | A retry or a sleep before the next round (it would hide the inherited lock, not remove it); closing links only at their next reconnect (an unpaired key keeps acting until then); running a device's external specialist on the hub (a program written on one device run on another); reporting every probe of a race (the conversation would be woken for each and have to choose) |
| D84 | The hub's cognition is three planes: chat is the only voice and reads everything (the stores, the pool, the Principal, and the devices through `read`, `grep`, `find`, `ls`, time-boxed to 1.5 seconds, never asking for approval) and changes nothing, handing what needs doing to a singleton Principal with `signal_principal` after its reply; the Principal, on the strongest model, runs one activation at a time by priority (owner, event, idle), suspends a lower one for the owner's and resumes it told what was decided, holds the stores and the task pool, and reaches the owner only through `stimulate_chat`; every chat turn, activation step, and decision is logged for the board, scrubbed of secrets | Principles A5 (the owner first) and R1 (chat speed) against the capability inversion of D78/D82: reviewing frontier-model reports and writing briefs need the strongest model, chat needs the fastest; two modules speaking to the owner split her voice; and what chat looked up and the executive decided was invisible | Keeping the review on chat with a stronger chat model (the reply gets slow); letting the Principal speak to the owner directly (two voices); giving chat write tools behind approvals (the line between talking and acting would be a setting); one Principal per task (no single place that weighs the owner's goals against each other); dropping a preempted activation instead of suspending it (its finished steps would be paid for twice) |
| D85 | Goals are campaigns: a goal names a project folder in the vault whose `plan.md` (objective, workstreams marked open, under way, blocked, done, decisions, linked notes) the Principal keeps; a task and a schedule carry the goal they serve and the activation that started them, and a task for a goal sees its plan above its workspace on every turn; idle passes, timed goal reviews, fired schedules, and webhook material wake the Principal (idle time as `P2` within the DMN's budget, recorded as passes, the rest as `P1`), and idle time is spent by two clocks, deadlines with what blocks them and the goals left longest with their next item | Principles B4 (goals advanced without being asked) and B6 (nothing dropped), against the flat horizon of D78–D84: a goal was one line and a task a few minutes, with nothing tying a week's tasks to the goal they serve; idle passes ran as a worker task of their own and could not weigh the goals the Principal holds; a goal with no deadline was never picked while urgent ones lasted | A plan in `goals.md` itself (the user's file stays one line per goal); a `goal` on every task (an errand would carry a campaign's weight); a third tier of sub-goals (the plan's items are enough until shown otherwise); deadline order alone (a goal without a deadline starves); posting the idle note directly as before (a second voice besides chat) |
| D86 | The board is a glass box over the three planes: it shows chat's every turn (lookups with their time and timeouts, signals linked to the activations they became, stimuli and skipped ones), the Principal's stack and queue and every activation step by step (with suspension and resumption where they fell), each task's goal, activation, plan, workspace, steers, and verdicts, the goals and the vault, and the planes on the System map; it reads all of it from what the planes keep, plus a status file the Principal rewrites, and scrubs every answer of secrets | Principle A1 (the owner sees what is done in their name) and the owner's own priority on observability: after D84 the decisions moved to a module nobody could see, and chat's lookups and hand-overs were invisible; a board in a process of its own can only show what is written down, so the planes write down every step, and the board joins it | Streaming the Principal's and chat's text as it is written over the board link (they run in the daemon, whose runtime link reports the worker; a second link per plane is a later step); keeping the status only in memory (the board is another process); trusting the logs' own scrubbing for every answer (a task's story is read from the audit log) |
| D87 | A settled task is reviewed by its dossier: the worker's `report.md` (contract check, findings and deliverables with their `[tN]`, falsified paths and residual risks), asked for once when missing, beside a manifest the harness draws from the task's session (each cited call resolved, and whether anything checked the last file change), with `inspect_task_evidence` for any step in full; every owner's, review, or schedule activation must dispose of what woke it (a task, a store change, chat told, or `conclude_activation` with a reason) or is nudged once; settlements that go together are reviewed together (`batch_unless_failed`, and the queue coalesced); the Principal's system prompt is cache-stable with the portrait, the situation opening each activation; a resumed task regains its workspace and campaign; the planes' scrubber follows the secret store | Principles A4 (traceability) and B6 (nothing dropped), and the D84–D86 review: a review read the worker's own words only, a request could end with nothing done and nothing said, sibling tasks were reviewed one by one, per-second counters in the system prompt defeated the prompt cache, a crash-resumed task lost its plan and notes, and a secret set while the daemon ran reached its logs | Trusting the reply's citations footer alone (it says a reference exists, not what it showed); a file-type gate or a counter that forces a report (D78 rules those out; one nudge is a request, not a gate); a hard failure instead of the nudge (the activation's work would be lost); polling the secret store on a timer (a minute's leak, and a keychain prompt) |
| D88 | An activation's context is four rings: the cache-stable system prompt; a situational radar of goals on their clocks, the execution board, and recent decisions; a briefing pack looked up by what woke it, by words and without waiting (the matching plan whole, matching chunks of entity and playbook notes with their one-hop links, memories, asset handles; for a review the findings, plan, and last turns; for idle time the digest, inbox, and budget); and its own transcript with the resumption delta. Chat and the Principal report their step and the text being written to the board while in flight, and the board shows the task's dossier and the activation's pack and disposition | Principles R1 and A1, and the D86 gap: the Principal spent its first turns searching for what the harness could hand it, and the board showed the planes only after each turn ended | Hydrating with embeddings (a cold model or a slow embedding service would hold up the owner's activation); inlining whole entity notes (noise past the matching section); a second board connection per plane (one process, one link, as D80 decided); writing a progress file several times a second for the board to poll |
| D89 | The three planes' prompts carry a working method (check before asking with parallel read-only tasks, inspect before changing, parallel independent work, known context passed into briefs, free movement on reversible work and a clean stop before the user's four boundaries, snags worked around, lessons written down) and call the person "the user" throughout, with `{{user_ref}}` in the Principal's prompt too; inbound material must be disposed of; dossiers are scrubbed whole; the Chat screen opens on a turn in flight | Principles B1, B3, B5, and A5: the D84–D88 prompts said what each plane may do but not how to work, so a model asked the user what one background check would answer, or edited before looking; "owner" in prompts and harness strings was a second word for the user | Leaving the method to the self prompt (it is the user's to edit and does not reach the Principal's rules); asking the user first on any ambiguity (their attention is the scarcest resource); keeping "owner" in harness strings only (the models read both and mix them) |
| D90 | The benchmark runs through the three planes as well as on a worker alone: the task is the user's message to chat, the run ends when every plane is quiet, the same checks judge it, each result counts chat turns, signals, activations, tasks, and send-backs, and four scenarios test the working method (checking before asking, verifying after editing, parallel checks, a lookup that stays in chat) | Principle A4 applied to the redesign itself: D84–D89 changed who decides and how, and `nypi eval` still measured one worker, so none of it could be compared against the worker alone or across models | A separate benchmark for the planes (two sets of checks would drift); judging the run by the Principal's decision log (the outcome on disk is the judge, as in D78); ending a run at the first reply (the planes' work goes on after it) |
| D91 | Five clean-ups after D90: the Thinking module's switch is `thinking.enabled` alone, and its `Thought` keeps only what the observer publishes; a trusted device folder's settings apply to runs there through an allowlist (thinking level clamped to the model, compaction, retries, and approval tools added to the hub's), with the hub's values put back when the run works elsewhere, and nothing that could weaken the hub (approval mode, env files, MCP servers, sandbox, channels, hub, board, command tools) is read; Telegram is a channel under `channels/telegram/` whose bot token may be a secret-store handle (`channels.telegram.botTokenSecret`), with `TELEGRAM_BOT_TOKEN` as the fallback; every string a model or the board shows says "the user"; `tokenizer.json`'s SHA-256 is pinned; `principal.rs` is split into `principal/` (mod, journal, runner, tools) | Principles R5 and A2, and D80's rule that a device is what its key was paired as: a device folder's settings were read and dropped, so a folder could not set its own retries or ask for approvals, while applying them whole would have let a device turn the hub's approvals off; a bot token in an env file was the one credential outside the secret store; the tokenizer was the one download without a checksum; one 2,200-line file held the Principal's every part | Applying a device folder's settings whole (a device could weaken the hub); ignoring them for good (a project could not ask for approval of its own risky tools); dropping `TELEGRAM_BOT_TOKEN` at once (existing setups would break silently) |
| D92 | The documents describe the system as it is: architecture.md's body (§1–§4) is rewritten to the live design, with superseded mechanisms (threads per folder, `elsewhere`, the Thinking module's look at each message, per-front-end run loops, chat as the reviewer, the Telegram bridge) left to this log, which stays whole; the finished stage plans move to `docs/plans/`; devices.md, board.md, usage.md, roadmap.md, and AGENTS.md drop their stale notes and say "the user"; the roadmap ends with its open items; `docs/overview.md`, a summary in Chinese, is checked against the code and kept | Principle A2 (what Lucia does should be simple to understand), for the people reading the documents as much as for her reports: a body that told each design and then the patches that superseded it made the current system hard to see, and made it easy to rebuild something already retired | Keeping the history in the body under "superseded" notes (the present stays buried); deleting the stage plans (they are the record of why each step was taken); a separate "current state" document beside an unchanged architecture.md (two descriptions that would drift apart) |
| D93 | Two instances and one supervisor: a machine is the hub or a node, as `instance.json` says, and one supervisor service (a LaunchAgent, or a systemd user unit on Linux) runs whichever it is; one key and one admission per machine, with `personal` or `exec-only` trust in place of the node and interface roles; a link names its purpose (`node`, `talk`, `join`, `leave`) and `daemon/remote.rs` decides by trust and purpose; joining shows a six-digit code made from both keys and the TLS exporter on both screens, and the user admits it from a place they already trust, within limits that keep requests away from the conversation; a built-in entry; `nypi hub up`, `nypi node up`, `nypi status`, and `nypi devices` replace `nypi pair`, `nypi daemon`, and `supervisor install|uninstall|status` | Principles A5 and R5, and decision D80's rule that a machine is what it was admitted as: pairing asked the user to carry a code from the hub to each device, two keys per device that both runs calls and talks doubled the register, and nothing said what a machine was without reading several files | Keeping the code typed on the device (the user has to be at the hub first, which a laptop away from home is not); trust on first use with no code (anyone at the entry could join); roles per link instead of trust per machine (two keys, two admissions for one computer); a separate service per mode (two units to install and keep in step) |
| D94 | The relay, direct links, and the board at the entry: the hub listens directly (`hub.listen`, 7681), works out its direct addresses (interfaces, a forwarded port, a port the router maps), and announces itself by mDNS; a node probes the direct ways first, takes only the pinned key and the highest epoch, falls back to the entry, and moves a relayed link to a direct one when it can; the relay is a plain HTTP and WebSocket server behind Cloudflare or a reverse proxy, with a signed control connection from the hub, links passed as binary frames around the same pinned TLS, and browsers passed to the board's public socket, where only a browser session the user admitted is taken | Principles A5 and R5: a laptop away from home must reach the hub without a tailnet, and the hub's traffic must not depend on a third party it cannot check; Cloudflare in front of the relay keeps the VPS's address out of DNS and needs no port of its own | Raw TLS on the relay's own port 443 with routing by ALPN and the hub's own ACME certificate (needs a public address and port on the relay, and an ACME client to keep); a WireGuard tailnet (one more system to set up and trust); relaying every link always (all traffic through one VPS); UDP hole punching (left open, below) |
| D95 | Moving the hub, with exactly one hub at a time: every personal node keeps a standby copy of the hub's state (the home without what belongs to one machine, with the secret store's key and the env files), kept current by checked differences, never sent to an exec-only node and paced over the relay; `nypi hub here` stops the hub's work, sends the last difference, makes the old hub a node at the next epoch, and only then lets the target start; `--force` takes over from the copy when the hub is gone; the hub key moves with the hub, so nobody joins again; the relay takes only the highest epoch, nodes refuse a lower one, and a hub that hears of a higher one steps down with its state kept under `diverged/` | Principles A5, B6, and R5: the hub is one machine, and when it is off, away, or broken, the user must be able to carry on from another of their own without losing what Lucia knows, and never with two of her taking work | A shared folder or a cloud copy of `~/.nypi` (two hubs could write it at once, and the secrets would leave the user's machines); a merge of two hubs' state after a split (logs and the vault have no merge that keeps meaning); a lease the hub renews at the relay (the relay would decide when the hub is gone, which a network split gets wrong) |
| D96 | The hub's commands from any personal machine: on a personal node, the commands that work on the hub's stores (`tasks`, `goals`, `memory`, `portrait`, `schedule`, `specialists`, `reflections`, `dmn`, `rate`, `scorecard`, `notices`, `trace`, `eval --list`, `devices`, `secrets`) are carried to the hub as `HubCommand::Admin` on a talk link and run there by the same code, their text and exit code sent back; `secrets set` reads the value on the node and the hub stores it; an allowlist in `protocol.rs` names what may be carried, `daemon/remote.rs` takes it from personal machines only, and an exec-only node refuses before sending | Principle A5 and decision D93's one hub: once the stores live on one machine, a command typed on another must act on them, not on an empty local home; and a secret must reach the store without passing through a file or a chat | Running the commands against a copy of the stores on the node (a standby copy is read-only and behind); a remote shell on the hub (far more than these commands need); asking the user to log into the hub (what a personal machine is for) |
| D97 | A public repository: no personal domain, gateway, address, or credential in any tracked file; the entry is optional (none by default, so a public build works on the local network out of the box), saved by `--entry` in `settings.json` where every later version reads it, or built in with `NYPI_DEFAULT_ENTRY`; a hub follows the entry its settings name without a restart; RFC 2606 examples throughout; the workspace version, repository, and homepage name the public repository; a README of NyPi as it is, a security policy, and ignore rules for keys and backups | Principles A4 and A5: a published build must carry nothing of one user, and every user must be able to reach their own hub from anywhere by saving their entry once | A placeholder domain built in (a public build would dial a name nobody owns); a separate configuration file for the entry (one more file to carry across machines and versions); keeping the personal values behind a build flag (they would still be in the history of every file) |
| D98 | Verified self-update: signed release manifests (Ed25519 over the exact bytes, the public key built in), archives checked by size and SHA-256, a pre-flight `--version`, an atomic swap with `nypi.prev` kept, and the supervisor confirming an update once every service stays up or rolling it back and blocking that version; background checks that tell once per version, or apply on an idle machine (never a relay unless allowed); fleet updates node by node from the hub; CI, a release workflow for three targets with one board, and a POSIX installer | Principles A3, A4, A5, and B6: every machine must take the same fixed release from the public repository without a token, refuse anything not signed and checked before it touches the installation, and never be left down by a release that does not run there | A package manager per system (several to keep, none for every target); updating through the hub (the hub would become a trust anchor for binaries, and a node far away would depend on it); checking only the SHA-256 against `SHA256SUMS` (whoever can change a release can change both); replacing the binary in place (a crash halfway leaves no binary) |
| D99 | Refinements after D98: an update is not in place until nothing of the old binary runs (the supervisor stops every service once, its own children and an earlier supervisor's processes by their recorded pids, and the update's clock starts then), a supervisor started more than three times while an update is pending puts the old binary back before anything else, `--check` and the prompt take `--allow-unsigned`, a failed automatic update is told once, pre-releases ordered as SemVer, and a release key that can be pasted into the source; the release workflow checks the tag against the workspace version, cross-builds aarch64 Linux on x86_64, and lets a dry run go unsigned; the installer says when there is no release; the user's service folders on both systems are protected and the guard sees `nypi` by any path and after global flags; standby batches read only what changed; the relay believes forwarded addresses only from loopback and takes a list's last entry; the board's files are revalidated by `ETag` | Principles A3, A4, A5, and B6: a review of D98 found that `launchctl kickstart` restarts only the supervisor, so an update could be confirmed while the old daemon still ran; that a binary which fails before the supervisor's rounds was never rolled back; that a tool could plant a systemd unit to run outside the sandbox; that a client could forge its address through a proxy; and that every standby batch reread the whole state | Restarting services by killing the process group (an earlier supervisor's children are not in this one's group); hashing every file each batch with a faster hash (the cost is the reading, not the hash); trusting forwarded headers from private addresses too (a LAN peer is not the proxy) |
| D100 | One name for the always-on process: it is the hub everywhere the user or a setting sees it, beside the node, the board, and the relay, all kept by the supervisor. The settings are `hub.enabled` and `hub.cwd` (from `daemon.enabled` and `daemon.cwd`) and `channels.telegram.enabled` (from `daemon.telegram`); an old `daemon` section is still read, per file, wherever that file does not set the new key. Its files are `run/hub.sock`, `run/hub.json`, and `logs/hub.log`; a stop or `down` looks once at a `run/daemon.json` an earlier hub left. The board's System map calls the module `hub` ("Hub"), and the conversation's front end is `hub`, with `daemon` still read as the same. A refused connection is `hub_refused`, with `daemon_refused` still understood. The inbound webhook listens on `127.0.0.1:7683` by default, apart from the relay's 7682. The module `nypi-hub/src/daemon/` and the wire records `daemon_hello` and `daemon_lagged` keep their names | Principle B6 and the rule of plain names: since D80 the user runs `nypi hub up`, `nypi hub run`, and `nypi status`, but the settings, the files, the board, and the messages still said "daemon", so one process had two names, and a user who read `logs/daemon.log` could not tell it belonged to the hub. The webhook's old default was the relay's port, so a VPS running both could not start one of them. Old settings, an old hub's heartbeat, and a client one version behind keep working, so an update needs nothing of the user | Renaming the module and every wire record too (churn in code no user sees, and every client would need both names for a version); dropping the old settings at once (a settings file the user wrote would be silently ignored after an update) |
| D101 | Streaming from end to end: a stimulus chat phrases is held only while its reply could still be `SKIP`, then streams; a phrasing the user's message stopped after it began to show is taken back (`chat_cancelled`). Chat's turn, the Principal's activation, and a watched task's reply send the board their flight whole (origin, model, reasoning, reply, tool calls) and then piece by piece (`Flight`, `FlightDelta`, `FlightTool`, `FlightEnd`); the board keeps each flight scrubbed as it streams (`StreamScrub`), puts it in every snapshot, opens each live stream with it, and numbers its pieces (`seq`). Telegram edits one message as chat writes, at most once a second, finishing with one last edit | Principles A5 and B6, and the board's rule "live by default": a report the Principal had chat give appeared all at once when it was done, the board showed only a step and the last 600 characters, a page opened mid-turn lost what came before, and Telegram showed nothing until the reply ended. Scrubbing a whole event does not catch a secret split between two pieces, so the stream holds back what may still grow into one | Streaming the stimulus with a filter that hides `SKIP` afterwards (it would flash); sending every delta through the board only while watched, as before (a page opened mid-turn would still start blank); a draft message per tool call in Telegram (noise, and Telegram limits edits); scrubbing in the hub instead of the board (the board scrubs everything it serves anyway, and the link is the user's own socket) |
| D102 | The board becomes the user's workspace with Lucia: one page for NyPi.app, a browser, and a phone, with a sidebar (tabs on a phone) for Lucia, Work, Notes, and Activity, and Devices and System below them. Lucia's screen is what needs the user, then the conversation with replies streaming (reasoning a pulse that opens on a click, lookups as quiet lines), the Principal's work one line beneath, and a box that says where the user speaks from (`say` takes `device` and `folder`). Work holds runs, goals, and tasks; a task opens on its report and evidence; Activity holds what happened and how Lucia planned. The page speaks the user's words, links straight to one thing (`/?approval=`, `/?join=`, `/?turn=`, `/task/`), and keeps the old addresses working. A new stylesheet in the brand's colours, light and dark. `nypi board` opens a board that already runs | Principles A2, A4, and A5: the six equal screens of D86 showed the program's parts (chat, the Principal, activations, the vault) to someone who wants to talk to Lucia and see what needs them; the conversation sat under telemetry, and a phone had six screens of diagnostics. Depth stays (the task's story, each plan's steps, the map), one step further. The app and notifications need one page and stable links to open on | Keeping the six screens and restyling them (the order of what matters stays wrong); a separate app page beside the board (two pages to keep in step); hiding the deeper views (checking an answer must stay possible, A4) |
| D103 | NyPi.app: on a Mac NyPi ships as one bundle (`dev.nypi.app`), a Swift/AppKit shell in `apps/macos/` (no third-party code, no model, session, or tool) around the `nypi` binary inside it. It lives in the menu bar and joins the Dock while its window is open; a global shortcut summons it; its window is the workspace page, opened with the board's token once; its notifications answer approvals and join requests from the banner and open the page on what they are about, and stay quiet while the window is in front. The desktop notices go through it rather than `osascript`. The LaunchAgent runs the app's `nypi` and names the app, so macOS shows NyPi in its background items; the app is a protected folder; releases, the installer, and `nypi update` carry and swap the whole app, with rollback | Decisions D66 and D98, principles A3 and A5: notices came from Script Editor, the background item showed as `exec`, the board lived in a browser tab, and an approval meant opening a page. A bundle gives NyPi one identity on a Mac and a place to answer from. The Swift executable is `NyPiApp` because a case-insensitive disk cannot hold `NyPi` and `nypi` side by side | An Xcode project or SwiftPM packages (downloads and tooling the build does not need); a separate notifier helper (a second identity); an Electron or Tauri shell (a runtime to ship and update); reloading the LaunchAgent during an update (it would stop the process doing the update) |
| D104 | Refinements from running the planes: the vault's secret check names the line and a masked value and no longer takes URLs or short-segment paths for keys (but checks a URL's password, query, and fragment); Gemini keeps its system instruction fixed, with section updates in the conversation; Gemini's malformed generations are retried; thinking `off` asks for no thoughts; the portrait carries no counts; a Principal task runs in a session of its own; the Principal retries transient failures, never takes a failed review as accepted, counts a continuation's run as its own, holds a batch longer while a sibling makes progress, and passes no raw report after `conclude_activation`; chat keeps no failed reply; audit records are written whole under one lock per folder, without partial tool output; `task_status` shows a running call's time and latest output, and `steer_task` can stop just the current command; a browser that only looks at the entry asks nothing; a reply read on the board is not a notice; the asset steward is "user" | Principles A1, A4, A5, and B6, and decisions D40, D84, D87, D88, and D89, from what live runs showed: a report refused for a bilibili link, a prompt cache broken by every findings note on Gemini, a task inheriting 100k tokens of another's transcript, a failed review dropping a task silently, interleaved audit lines and megabytes of progress bars, guessing a command's ETA, a monitor exhausting the join requests in minutes, and desktop notices for replies the user was watching | Turning the secret check off for URLs (a credential in a query string is common); folding Gemini's updates into the instruction (the cache cost is the point); retrying a failed review until it passes (a rule of the "after N failures" kind; one retry, then the user is told); a separate cookie for pairing (the pending session is already what admission turns into a session) |
| D105 | Proportional work, with the harness keeping safety and leaving judgment to the model: a workspace only when the Principal asks for one or states what done means; the conversation attached only to a topic brief unless asked; no forced `## Done when`, `report.md`, or status line (a plain reply is Done, `requireReport` and `enforceStatusLine` off by default); `review_policy: "direct"` delivers a Done task's answer to chat with no review activation; chat reads public pages with `web_fetch` (https only, public addresses only, pinned, 3.5 s); memory never waits more than 250 ms for an embedding; `bash` reports progress only when its output grew | Principles A2 and A5, and B1's leverage clause (D41, D78): a question like tomorrow's weather took ten minutes, because rituals meant for projects ran on every task (a vault folder, a contract, a report template, a review, a status line). What must hold stays in code (the sandbox, scrubbing, the address checks, the audit); how much ceremony a task needs is the model's call, and the prompts say how to weigh it | Keeping the rituals and making them faster (the cost is the round trips, not their speed); a chat tool with any network access (a private address or a credential is a door, so the checks are code); a separate quick-answer plane (chat with one guarded read does it) |
| D106 | One place for every prompt and every model, changed without a restart: `prompt_book.rs` names each text a model is given, with the user's version in `~/.nypi/prompt/<name>.md` read where it is used; `live_settings.rs` follows the model slots and thinking levels in the settings files, and chat, the Principal, workers, and the one-shot passes apply what changed at the start of their next turn, activation, task, or call; the board's Settings page (`/settings`, `/api/settings`, `setModel`, `setThinking`, `savePrompt`, `resetPrompt`) reads and writes both | Principles A2 (comprehensibility) and A5, and the user's wish to see and tune what Lucia is told and what she runs on: only `core.md` could be replaced, chat's and the Principal's prompts and the passes' were compiled in, and a model chosen in `settings.json` waited for the hub to restart, which costs the conversation in flight. Reading at the start of each unit keeps decision D104's rule that a leading system prompt never changes mid-run | Watching the files and pushing changes to each plane (more moving parts for the same effect: every plane already has a point where it starts); making every setting live (approvals, the sandbox, channels, and the hub are about safety and are read once on purpose); a prompt editor writing anywhere in the home (only the named prompts, by name); a full restart of the hub on save (it drops the turn under way) |
| D107 | The board shows the planes as they are: one page with a Plane Pulse Strip, five views (Live, Traces, Work, Brain, Health) and Settings, in the system's own terms (Chat, Principal, Worker, P0/P1/P2, Briefing Pack, Evidence Manifest, Cache Hit), rebuilt from scratch as a React + TypeScript app (Vite) around one live stream, in place of the Leptos page; causal traces stitched from the planes' logs (`/api/traces`, `/api/trace/:id`) and shown as a waterfall with an inspector; chat's turns, the Principal's turns, activations, and decisions log their model, time, and tokens split by cache (`serde(default)`, older lines read); a running command's last lines reach the board (`output_tail`, scrubbed) and `interruptTool` cuts short only the call under way; `watch=*` opens with every task's flight; read-only Brain (`/api/brain/*`), schedules (`/api/schedules`), and economics (`/api/telemetry`), with secrets as handles only | Principles A1 (observability) and A4 (traceability), and the user's request for a mission control rather than a gentle workspace: D102 hid the parts of the program behind everyday words, which made the user's own question (why did this cost that, which step failed, did the cache hold) take several screens and guesses; the logs already held the causes but nothing joined them; a command that hung could only be waited out or the whole task stopped; tokens mixed cached and uncached input, so the cost and cache rate of a plane could not be read | Keeping D102's words and adding a diagnostics tab (two vocabularies for one system); a trace store written as work happens (a second record of what the logs hold, and one more thing to keep in step); keeping whole prompts per step (large, and a copy of text that may hold what was scrubbed elsewhere); keeping the page in Rust and Leptos (little prior art to build a refined interface from, and every widget by hand); CSS-in-JS component kits (they inject `<style>`, which the policy forbids) |
| D108 | Zero hardcoded prompts, full hot-reload with placeholder validation, `core.md` renamed to `worker.md`, and cross-framework prompt hardening: all 46 prompts a model reads live as standalone `crates/nypi-core/prompts/<name>.md` files registered in `PROMPTS` and rendered in a single pass through `PromptBook` (including inter-plane messages, Principal activation triggers, review verdicts, worker rules/tool rules, context-section framing, specialist preamble, webhook filing, and all harness nudges); `PromptBook` validates required `{{...}}` placeholders on both `save` and disk hot-reload (falling back to built-in and alerting the Inspector if a hand-edited file drops a required placeholder); `worker.md` replaces `core.md` (`Paths::prompt_dir`, transcript section `"worker"`), and `session.rs::parse_entry` deserializes typed entries directly so `SystemMessage::sections` preserves section order across reopens; prompts hardened from comparative review against Codex, Claude Code, OpenClaw, and OpenCode (`worker.md` worktree/untrusted-input safety, observed-outcome & failure-first reporting, unblocked-work continuation, parallel read-only calls; `principal.md` synthesized briefs and continue-vs-fresh rules; `chat.md` anti-bookkeeping & readability; `portrait` anti-overgeneralization; `reflection` positive confirmations with scope/why; `goal-review` real progress; memory/vault staleness reminder; compaction dead-ends & `[tN]` retention; DMN unchanged; one unified cross-model prompt set) | Principles A2 (comprehensibility), A4 (traceability), A6 (parallelism), A8 (experience accumulation), B1, B2, and B6: D106 exposed the 17 primary prompts but left inter-plane framing, review criteria, tool rules, and several nudges hardcoded in Rust; the worker charter still carried the obsolete `core` name; hand-editing an override without placeholder checks could drop essential runtime context; and `parse_entry` routing through `serde_json::Value` silently sorted system prompt sections alphabetically on session reopen | Splitting prompts per model family (multiplies maintenance without eval evidence); rejecting unknown `{{...}}` tokens in user overrides (blocks legitimate template examples in user-authored prompts while built-in tests still enforce strict 1:1 placeholder parity); leaving review verdicts and inter-plane wrappers compiled into Rust |
| D109 | Tasks go to a coding agent over the Agent Client Protocol by default (the Antigravity CLI, `agy acp`, as `tasks.agy`; any other under `tasks.acpAgents`), run as the turn loop of the task's own runtime (`ExternalLoop`, `acp_worker.rs`) so its ledger, session, `[tN]`, board card, steering, review, and same-session send-back are NyPi's; the agent runs inside NyPi's tool sandbox, its questions go through the Inspector, and only the protocol's standard fields are relied on. Every approval question, a worker's or an agent's, goes through one gate: the guard, then an approval reviewer (`guardian.rs`, its own model slot and prompt-book prompts) that lets plainly safe, in-task calls run and sends everything else, and its own failures, to the user; a question unanswered within `approval.timeoutSeconds` (now 180) is denied, closed everywhere, and recorded. A project's settings never set what guards the user (`USER_ONLY_SETTINGS`), which takes from D61 a trusted folder's power to turn approvals off | Workers spent most of the API tokens on work a coding agent the user already pays for does as well; the probe of agy 1.5.13 showed it runs commands it judges safe without asking (even outside its own sandbox, and reading `~/.ssh`), so only the kernel can keep it from what `Protected` names, and its own `--sandbox` cannot nest inside NyPi's; questions that are plainly part of the task cost the user attention a model can spare, while a reviewer that may refuse or that a malformed reply could let through would be worse than none; a quarter of an hour was too long for a question nobody saw; principles A1 (one shape of record), A2 (the user's attention), A4 (evidence the harness draws), B6 | Spawning the agent per round (loses its context on every send-back); answering questions from the agent's own allowlist or `--dangerously-skip-permissions` (nothing of NyPi's gate left); trusting agy's `--sandbox` (it fails nested and the agent bypasses it); a reviewer that may deny (a model error would refuse work the user wanted) or that runs on chat's reads (they must never wait); matching an agent's tool names in the evidence (a renamed tool would silently stop counting), instead of its ACP kind; separate approval paths for NyPi and agents |
| D110 | Coding harnesses are a node's, hosted the same on every computer: this computer's node in the hub's process and each `nypi node` start the ACP agents their own settings name (`device::LocalHarnessHost`, `Report.harnesses`), in their own sandbox and folder, with the session's lines carried over the node link (`AcpOpen`, `AcpSend`, `AcpRecv`, `AcpClose`); a task goes to the agent on the device its place is. Every session gets the task's Fabric MCP server, served by its node on the loopback and answered by the hub (`FabricRequest`, `FabricSession`): `nypi_*` tools for the user's other devices, the vault (reading only), and brokered `cred://` requests, each call judged once by the hub's gate as a worker's call is, carried out by the target node under its rules, scrubbed, and kept for the task's evidence; a permission request for the session's own nonce-named server is answered at once; an agent on another device is judged at that device; `tasks.fabric` is user-only | D109 ran agents only on the hub's computer and gave them `mcpServers: []`, so an agent on a VPS or laptop could not be used and no agent could reach the user's other devices, the vault, or a credential; agy 1.5.13 (probed in Seatbelt) supports stdio and HTTP MCP without advertising it, asks permission for an MCP tool before calling it (asking the user there too would ask twice, yet other agents call without asking, so the hub must be the gate), and reports MCP calls with no output (the evidence would have said only "Done."); principles A1, A4, A6, B2, B6, decision D66 | Spawning remote agents through `bash` on the node (no session continuity, no evidence, no way to answer its questions); exposing `hub.sock` or the hub's tools to the agent directly (the socket speaks as the user); gating injection on `mcpCapabilities` (agy omits it); judging fabric calls only in the agent's permission request (other agents and agy's auto mode skip it); an HTTP framework in `nypi-node` (phone builds); buffered reattach of an ACP session across a reconnect (left for later) |
| D111 | The fabric hardened, and its sessions made steady across links: a `FabricSession` serves each connection on a token of its own and each turn on another (`begin_turn`, `cancel_turn`), so stopping a turn withdraws its calls (a question waiting for the user is closed) and a reconnect is served again; its calls carry the runtime's task at the time; a cross-device call may name its `folder`. The hub keeps ACP sessions in the register: sent over the device's current link, kept across a link replaced or back within a grace (15 s, at most the lease), reaped by `acp_close` when an unknown session speaks; a node knows a session before its harness starts. A device's own profile chooses its transport. The endpoint takes chunked bodies and bounds its head lines; `mcp-bridge` relays side by side. ACP runtimes start no hub MCP servers and skip what only NyPi's own model needs; a prompt whose session ended between turns goes once more on a new one; `own_keys` come from a static list and a cached `models.json`. The board shows each device's coding agents and counts the approval reviewer's decisions and the fabric's calls | A review of D110 found a `FabricSession` cancelled for good when its first connection ended, fabric calls (and their approvals) that outlived a stopped turn, approvals tagged with round 0's task after a send-back, a harness left running when its close came during startup or when its device moved from the relay to a direct link (which D94 does a minute in), a body framing the endpoint did not take, a bridge that relayed one call at a time, and an ACP task that started MCP servers and loaded the 1360-model catalog it never uses; the board could not show what D109 and D110 do; principles A1, A4, A5, A6, B6 | Restarting a task when its device's link changes (loses the agent's context every minute on a relay); closing a harness only when its lease runs out (a minute of an unwatched agent on the device); one cancel for the whole session (a reconnect would never be served); keeping the hub's guess of a remote transport (the device knows its agent); a buffered reattach of a session's lines across a long outage (left for later, with `session/load`) |
| D112 | Memory and the vault are embedded by the Gemini API (`gemini-embedding-2`, 768 dimensions, the query and document prefixes, centered as before) or an OpenAI-compatible endpoint; the in-process Qwen3 model, candle, `tokenizers`, the `local-embeddings` feature, and `nypi memory model download` are removed. Revises D33 | The local model cost too much where it ran: hundreds of megabytes of weights, a load before the first message could recall (the valve waited up to 15 s), CPU on every message and every backfill, debug builds with every dependency optimized, and a large dependency tree in a binary meant to stay small. Gemini serves embeddings with the key NyPi already uses for its models; `gemini-embedding-2` covers Chinese and English and takes the retrieval task in the text, and 768 dimensions keep a quarter of the storage at nearly the full quality. The centering is kept, since every memory still reads "the user's ...". What is embedded (memories and vault chunks) now goes to Google when Gemini is the source, the same trust as the conversation itself; `"embeddings": []` keeps everything local and searched by words | Keeping the local model as a fallback (its cost is paid whenever it is built in); the OpenAI-compatible Gemini endpoint (no size or retrieval task documented); 3072 dimensions (four times the storage for little gain) |
| D113 | Latency and the provider's cache, from production logs: chat's system prompt holds only what does not change (`chat.md`, `<self>`, `<portrait>`), and the date, `## Where`, `<devices>`, the tasks, and the Principal's status ride on each turn's message as `<runtime_status>`; chat's history is cut to two thirds of `chat.historyMessages` once past it, not by a message or two every turn; a Gemini `thinkingLevel` model is sent its lowest level for `off`, never Gemini 2.5's `thinkingBudget: 0`, unless the catalog maps `off`; `vault_search` embeds new notes in the background and waits at most 3 s for its query's vector; the valve ranks messages of twelve characters or fewer by words; a batch of tool results ends the run when one asks to and none failed, and `conclude_activation` (and `start_task` or `stimulate_chat` with `done: true`) ends the activation; a task named without a review is `direct` when it has `workspace: false`, no `done_when`, and no goal; a task may set its worker's thinking level, and a lean one thinks at most `low`. Differs from Pi in the Gemini `off` mapping | Simple requests took four to six minutes end to end while their tools ran for seconds. Chat's prompt changed whenever a task or activation did, and its trimmed history moved its first message every turn, so a 40k-token prefix was never read from cache; `gemini-4-hydrogen` with `thinking: off` failed 75% of first attempts with `MALFORMED_RESPONSE` on `thinkingBudget: 0`; a search's catch-up made three embedding calls in a row with no limit (88–118 s stalls); every concluded or delegated activation spent another model call (4–88 s) on a line nobody reads; quick lookups were reviewed (50–175 s) and summarized at `xhigh` (78–144 s); a ten-character follow-up waited 1–2 s for an embedding that surfaced nothing. What keeps work right (reviews of real work, the disposition rule, the never-silent rule) is unchanged; principles A5, B1, B6 | A provider documents `thinkingBudget: 0` for its level models again; a per-turn status grows past what the history bound allows (move it to a single trailing message); short messages are shown to need semantic recall; the model starts ending activations it should have reviewed |
| D114 | Chat answers in two stages, hands work up by a marker, reads NyPi itself, and keeps its bubbles plain: its first reply has no tools, recalls memories by words without waiting (`MemoryValve::consider_now`), carries the approvals waiting and the last hour's alerts in `<runtime_status>`, streams through a `MarkerFilter`, and records `ttftMs`; a trailing `[[LOOKUP]]` starts a read-only lookup on an agent of its own (`chat.lookupModel`, `chat.lookupThinking`, every read side by side, its own charter) whose answer is a second bubble (`chatLookup`, `parentTurnId`) and joins chat's history as text only; `[[PRINCIPAL]]` / `[[INTERRUPT]]` replace `signal_principal`, and a request goes up with the user's words (`user_text`, the topic their first 80 characters, the briefing pack looked up by them) and what the lookup read; `inspect_task` and `inspect_system` (`observe.rs`) replace `tasks_inspect`; a `Stimulus` names its ledger tasks and artifacts, `[tN]` is kept from chat, and the board shows reports, evidence, notes, artifacts, and lookups as chips under the bubble; `chat_settled` says `working` while a lookup follows | Live use showed seconds before the first character (a remote embedding before every reply, fourteen tool schemas, reads run one at a time behind the memory tool, two model calls to hand anything up), fast models failing on mixed prose and tool calls and on long JSON topics, a fast model's paraphrase anchoring the strongest model that already had the conversation, escalations to the Principal for questions about NyPi itself that a read answers, and bubbles turned into walls of `[tN]`, paths, and raw output. Code now does what the model did badly (the marker, the topic, the citations, the attachments), the fast path has nothing to wait on, and verification between worker and Principal (D87) is unchanged; principles A1, A2, A4, A5, A6, B2, B6 | A provider's tool calls get fast and reliable enough that the first reply could carry tools again; the marker proves less reliable than a tool call on the fast models in use; users want lookups shown inline rather than as a second bubble |
| D115 | The board keeps up: the trace list and telemetry read the audit log through an in-memory, append-only cache of what their scans need (`board/audit_cache.rs`); the page takes the stream's events once per frame, keeps unchanged turns as the same objects, lets only a flight's own events change it, resyncs on a gap, keeps a finished reply until its turn arrives, never cuts short a read on a poll, and opens the drawer by itself only where it leaves the chat room (closing it again when the run it opened for ends); a sent message, a failed reply, an empty or skipped reply, an answered approval, and an expired join each say what they are; one layout tree for both widths; shared formats for durations, tokens, and costs; errors kept beside the last good answer | Measured on a real home with a 117 MB audit log: `/api/traces` for the Live view's 30 days took 11 s and every live change asked again, so `/api/chat` waited 27 s behind it and the conversation stayed a skeleton; on the page every word of a reply re-drew and re-parsed the whole conversation, a stale snapshot could clear or bring back a reply, the conversation flipped between 120 and 200 turns, the drawer opened on "All quiet", and a review found about a hundred smaller faults across the views (state dots with no colour, error cards over loaded data, lost drafts and filters, unreachable hover-only actions, three duration formats). With the cache the same request takes 1.5 s once and 0.6 s after; principles A1, A2, A5 | A trace store written as work happens (D107's reasons stand); virtualizing the conversation (200 turns draw fast once re-draws are rare); a data router for leave-page guards (a larger change than the drafts it protects) |
| D116 | Short names and a lighter page: every task records a title in the ledger (`titled`; the Principal's `start_task` `title` asks for two to six words, and without one `ledger::short_title` makes one line of the task's text), which every list, card, trace, and page uses; a fired schedule's activation is named by what it asks; tool spans and run lines name a coding agent's calls by their telling argument; the page's animations run on the compositor only and rest when it is out of sight; NyPi.app's web view is opaque and hidden while its window is out of sight; on the page, run cards keep one line per fact, a task's brief folds, front matter is not shown as text, and a blocked task's question renders as Markdown | The user, using the board: every task's name was a long sentence (the brief's first 200 characters, or a schedule's "This task was scheduled (when `{ e…"); a profile of NyPi.app showed the work on screen while nothing changed came from a box-shadow pulse, a turning SVG spinner, a mask over streaming text, a blinking caret's visibility, a whole card redrawn each second, and a transparent web view blended with the window and still drawing while hidden; principles A1, A5 | Titles named by a model of their own (a call per task for a few words); a title the user can edit on the board |
| D117 | Steady streaming, steady pages, and Needs You that can be answered: task stories, trace details, and raw events read only their window of the audit log, parsing only the lines they keep (`audit_cache::load_window`); run cards keep their height (one activity box of fixed height); long lists draw a part at a time; a reply is revealed a word at a time, each fading in, at the rate its text arrives held to a reading pace, rather than in the lumps it comes in (`lib/pace.ts`, `usePacedText`, `StreamingMarkdown`), each block parsed alone, and its record continues the reveal; the Principal is shown as the Workers are, at the head of Live Flight and the Active Pool; a blocked or stuck task in Needs You has Answer (its name and id in the message box) and Dismiss (`acknowledge`), keyed by when it blocked | The user: a reply streamed in jerks that followed the provider's chunks (a hundred characters at once, then nothing), a character-by-character reveal with a caret read as a typewriter and ran too fast, the Principal could not be watched as the Workers could, a blocked task stayed in Needs You with no way to answer or remove it, pages with long stories or lists were slow to open (a task page parsed every day of the audit log since the task began, up to 148 MB, at each load and each change), and a Worker's card grew and shrank with its thinking. Measured on the page with text arriving in lumps: the text grows a word at a time, about two words fading at once; principles A1, A5 | Smoothing on the hub (it would delay what every interface gets); a typewriter at a fixed speed (it falls behind a fast model or crawls ahead of a slow one); a reply to a blocked task sent straight to it (answers go through the conversation, D84) |
| D118 | One visual scale for the page: type steps, five corners, serif display named by role, one section heading, chips for every filter, and the raw details that leaked through tidied (session ids, shell conditions as names, a plan that repeats its title, Markdown shown raw, a native checkbox) | The user: the page worked but read as unrefined and inconsistent. An inventory found 30 font sizes and 20 corner radii written into views one by one, four styles of section heading, and cards with three corners and four paddings; principle A5 | A component library (shadcn and the like stay out, decision D107's reasons); a type scale per view |
| D119 | A lighter page: framer-motion replaced by CSS motion (115 KB less to load and parse at every start, and no animation measuring the page), the conversation drawn newest first and older turns while idle, a frame-or-timer intake for the live stream, shared trace summaries and clocks, no backdrop filters or `transition: all`, off-screen waterfall rows not laid out | The user: the page still ran slowly at times. Measured on a production build: the script was 609 KB; opening Live drew every turn in one 115 ms frame followed by a 59 ms one; a refreshed trace list redrew all 200 turns every few seconds while anything ran; in a background or covered window the stream's frame-batched intake could stall. After: 495 KB, one 52 ms frame (1 ms blocking) on opening Live, no long frame switching views; principles A1, A5 | Virtualizing the conversation (WebKit does not anchor the scroll, and the turns now draw progressively); code-splitting the Markdown stack (Live, the first view, needs it) |
| D120 | Lighter everywhere work runs: chat's first reply records its recalls after it, as one write; the model client keeps connections ten minutes and opens them while the user types (`nypi_ai::warm`, the board's `typing` action); a task's start is one ledger write; runtimes share one open vault and one parsed model catalog; the audit log keeps each message once; the board's snapshot names flights without their words, its chat view and stories are built once per state of their files and shared, sessions are parsed once per state, audit windows seek by marks, raw events parse only their sources, and the day and the week's cost hold only what they count; the task, activation, and waterfall views draw again only what changed | A review of the page, the board, and the hub, checked against the code: fsyncs (2–6 ms each on this Mac) before chat's first request; a new TLS handshake after 90 s idle; up to five synced ledger writes and a fresh vault index read per task; each tool result written four or five times (a 103 MB day); every snapshot carrying the reply so far, sent up to five times a second; the chat view (25–46 ms) and running stories rebuilt per page; whole day files (43–103 MB) read for each window; nine files parsed under a lock each hour; the task page drawn again at each word; principles A1, A5 | A writer task for every log with one sync per batch (most writes are now batched or off the reply's path); an Aho-Corasick scrubber (secrets are few); per-subscriber streams computed by a shared publisher task (the shared caches give the same result with less change) |
| D121 | One read model for everything that reports on the planes (`nypi-core/src/read_model/`): every plane writes the causal trace a record belongs to (`trace_id` on chat turns, triggers, activations' `created` events, index lines, and decisions, task briefs and the ledger's `campaign`, and stimuli, all `serde(default)`), and a direct task's answer is marked with its delivery's id (`Stimulus::direct`); one causal graph, built from the explicit links and, where those are gone, the written trace, read by the board, `inspect_system`, and `nypi trace <c-…|a-…|t-…>`, with the time-and-headline match of direct deliveries kept only for logs written before; one economics (chat's turns, the Principal's journal, the workers' audit calls) and one cache hit rate, `cache_read / (input + cache_read + cache_write)`, in the core, the wire type, and the page; and one `ReadCache`, owned by the reader (the board, the conversation, a command, a test), bounded, and dropped with it, in place of the process-wide caches of the audit files, their marks, the model costs, the board's views, and the sessions | Principles A1, A4, and A2: three trace builders (the board's, `inspect_system`'s, the pulse chain) and four economics (the board's day, telemetry, `inspect_system`, the scorecard's audit read) had drifted: Lucia's own `inspect_system` gave a different cache hit rate from the board's for the same hours (it counted cache writes, the board did not), `inspect_system` and the scorecard parsed whole days of the audit log at every call, a direct task's answer was found by a five-second window and a substring of its headline, and caches held by the process outlived the board or test that filled them and were kept apart by path checks | A trace store written beside the logs (D107's reasons stand: a second record to keep in step); one trace id per pulse instead (pulses already chain; the planes' records are what the user's question follows); making the core depend on the board's wire crate for one formula (it would invert the layering); keeping the caches process-wide with a reset for tests (state outliving its owner is the defect) |
| D122 | The board is a crate of its own, `nypi-board` (`nypi-hub` <- `nypi-board` <- `nypi-cli`), handed a `Host` (the page's files, still embedded by `nypi-cli/build.rs`, and the supervisor's liveness); the owner-only sockets are bound by `nypi_hub::owner_socket`. A plane that writes a record the board shows sends a hint over its process's board link (`LinkUp::LogCommitted`, through the bounded queue, dropped when full); the board's streams read what a hint names at once and look at the logs themselves only every five seconds, and one trace feed sends the summaries that changed (`LiveEvent::Traces`, scrubbed), which the page puts in place in its trace index instead of reading up to 400 traces again whenever a plane moved. The user's messages and drafts go over one connection to the hub the board keeps, attached as a speaker (`follows: false`: no records back, not counted as somebody reading), moved between places with the `focus` line, opened again after the hub restarts | Principles A1 and A5: the board's 10,700 lines were compiled into the program's crate with the terminal, the supervisor, and the updater; every open stream stat-polled the planes' logs every 0.9 s; the Live view turned the snapshot's counters into a key (`tracePace`) so that each plane's step re-read up to 400 traces and compared them as JSON in the browser; and each message and each pause in typing opened, greeted, and closed a connection to the hub. Holding one ordinary interface open would have muted the notices nobody saw (the hub counts attached interfaces as someone reading), hence the speaker | The board needs its own process boundary from the hub (a remote board), or hints prove unreliable enough that the look must be fast again; the page needs traces the feed's window does not hold |
| D123 | One protocol shell for every thread of the hub (`nypi-hub/src/shell/`): it parses lines, answers in Pi's envelope (`data` only when there is some), shows and resolves approvals under the Inspector's id, sends alerts, memory hints, and reflections, publishes drafts as the thread's front end, answers join requests at once, turns a slash or `!` command's outcome into its response, and queues prompts that are not the user's words; what depends on the planes is behind a `Planes` trait with two kinds, the worker alone (the runtime owned by the run while it runs, the run's refusals kept word for word) and chat with the Principal and the workers. `rpc.rs` is the shell's stdio; `chat_loop.rs` is gone. The board's wire types are the page's types by construction: `ts-rs`, derived only in `nypi-board-proto`'s tests, renders them into `nypi-board-ui/src/api/generated.ts`, which `cargo test` keeps current; a golden fixture is read back unchanged by Rust, type-checked by `tsc`, run through the page's code by vitest, and read by NyPi.app's `BoardWire.swift` in `scripts/check-macos-contract.sh`; an inbox item carries its `key`, and an alert's own id is `record` | Principles A1 and A5: two loops of about 600 lines each held the same mechanics (envelopes, approvals, hints, drafts, joins, sourced prompts), so every protocol change was made twice and had already drifted (envelope `data: null` against none, a draft published as `rpc` from the hub, three answers to an admin line); the page's 1,000-line hand mirror and NyPi.app's own key derivation let `cargo test` and `tsc` pass while a renamed field or a new variant broke at run time, and did (NyPi.app keyed blocked tasks without their start, the page dismissed alerts under a key the board did not check) | A second codegen at build time (a build script and a dependency in the shipped binary for what only tests need); JSON Schema with a validator in the page (a runtime cost and a third description of the same types); keeping the two loops and testing them for parity only (the parity test is kept, but it cannot make one change reach both) |
| D124 | The core's three largest modules split by what each part hides, behind unchanged public paths: the Inspector is a facade over its audit writer, its alerts, a judge (the guard and approval policy of the runtime's own place and of each routed target), and its approval gate, each with its own state, the one gate order (guard, reviewer, user) kept in `inspector/mod.rs`; chat's pure parts (the markers and their streaming filter, its history and the conversation handed up, the turn log, what its model reads) are modules of their own beside the turns and the input loop; the runtime's compaction and turn preparation are modules of their own, and a runtime is put together in two explicit paths on one harness, NyPi's own model (`Engine::Model`) or an ACP agent (`Engine::Acp`), the second fitted only with what the task's fabric offers, reading the conversation's model catalog (now shared by clones until one changes), with no MCP server, skills, specialists, or memory and no compaction. Process-wide tables keyed by a home or a path hold only what is in use: the audit folders' locks, file locks, open vaults, and board connections are shared while held and let go with the last holder (`shared::SharedByKey`; a board connection's task ends and the socket leaves the table when its last link goes), the logs' folds that nobody holds go when their folder does and past 64 by age, and the model servers kept warm go after half an hour unused | Principles A1 and A6, and the code's own legibility: `inspector.rs` held four concerns under eleven locks on one struct, `chat.rs` mixed the marker state machine, history surgery, and log IO into its async loop (2,470 lines), and `Runtime::new` was 540 lines that made an ACP task's runtime as a model's and then skipped parts by flags in its callers (`connect_mcp: bool`, D111's catalog and MCP notes). Tables keyed by home or path grew with every temporary home and every file written: a board connection and its task stayed for as long as a board was connected after the last runtime of a home had gone, and an audit lock, a file lock, and a fold were kept for each folder and file ever used | One registry type for every table (folds must outlive their handles, the rest must not); an explicit owning context passed to every runtime (a constructor argument through every caller, for what a weak table does alone); an ACP runtime with no model at all (the observer, reflection, and the approval reviewer's fallback still use one) |
| D125 | Wave 0 of the cleanup: the boundaries closed and the live faults fixed, without moving a module. A carried hub command is judged on the parsed command (`hub_use`, an exhaustive match, and `carried`: no run flag, a `secrets set` with its value), `admin_allowed` only a first filter; a trusted folder's `.nypi/settings.json` passes through an allowlist (`PROJECT_SETTINGS`), its approval lists added to the user's, its tools and MCP servers left out when named like the user's or asking for a `${NAME}`; secrets are scrubbed where everything passes (the Inspector's `after_tool_call`, the audit writer, the session store, external specialists' runs, every `http_request` response) and as values before JSON text (`scrub_value`, `scrub_json`, `Board::scrub`), with one `LiveScrubber` per home (`shared::live_scrubber`), the writing tools and `http_request`'s URL and body refusing raw secrets, every "bearer" looked at, and Bedrock's AWS keys kept from subprocesses and coding agents; `/api/live?passive=1` is a stream that is not counted as the user watching, used by NyPi.app's menu bar and by the page while hidden; an approval leaves every interface only by its own `Approval::Closed`, never cleared when a run settles; the Principal's `status.json` read through `saved_status` by the supervisor and the handover; a move changes nothing before the target says `Have`; a node's ACP sessions count as running; and the smaller faults: the Briefing Pack's tail cut inside a character, a fresh home's first chat view, `+` in paths, the token link's redirect, cross-site `/pair`, HTML escaping, 500s for failed reads, story call indices and send-back attribution, the `Usage` split on task stories, coalesced ledger ids, whole alerts, `!` commands' focus, held reports, relay framing and WebSocket fragments, supervisor stops, uninstall, update checks and startup grace, NyPi.app's CSRF race, sessions, 401 and update back-off, three-plane citations in the benchmark, `NYPI_GIT_SHA`, and CI checking the page and NyPi.app's contract | Principles A1, A3, and B6: each was a way for a secret to reach a log, a page, or a coding agent, for a trusted repository or a personal node to reach past what the user allowed, or for a notice, an approval, a handover, or an update to be lost or forced silently. Positional argv checks let `specialists --no-session run` through; a denylist let a pulled `settings.json` turn the sandbox off; scrubbing JSON text missed every PEM key; a menu-bar stream kept the user "watching" forever; and a settling run denied a task beside it its question | A longer denylist of settings (a new key would be unsafe until somebody noticed); dropping a project's MCP servers and command tools (D61 trusts a folder for them); putting MCP servers and external specialists in the sandbox (§3.5 leaves them outside, as programs the user configured); a header or endpoint telling the board the user is away (a passive stream needs no new state); scrubbing JSON text with escaped forms added (every escape of every form, and still no guard against broken syntax) |
| D126 | Wave 1 of the cleanup: the foundations made one each. `nypi-vault` depends on no NyPi crate: the vault and asset tools are `nypi-core`'s (`tools/vault.rs`, `tools/assets.rs`), holding `Protected` themselves, a lookup's shorter wait is the call's typed context (`ToolContext::wait_at_most`), the stores name an embedding source by their own `Embed` trait, memory and the index rank by one blend (`ranking.rs`), and centering is a wrapper of any source (`Centered`), Gemini's and an endpoint's alike, on calibration texts the stores keep. The logs fold by their state's `LogFold`, keyed by canonical path; every append takes the file's one write lock for the process (`SharedByKey`), a change decided from the log reads and appends under it (`append_with`: the decision journal's numbers, asset upserts), the per-instance locks are gone, the hot logs (chat's turns, activations, the portrait, idle passes) are folds with shared snapshots (`Records`), torn characters cost a line, `Position`'s replacement check is the read model's and the audit tail's too, and whole files go through unique drafts (`atomic.rs`, `atomic::update` for read-modify-write). Every adapter sends through one pipeline (`transcript::prepare`): the head never refolded, updates in place only on a wire with a role for them, else `[System update]` user turns, never inside a tool span; `post_json` sends once and carries `Retry-After`, which `retry_delay`, the one rule for every retry, honors up to the cap and which leaves overflow (now counting cache writes) to compaction; the temperature rule, budgets, SSE reading, failures, and tool ids are shared; Bedrock reads its Claude models' `Compat`, inherited from Anthropic's catalog entries. Keys come through an `AuthSnapshot` (one `auth.json` read per listing, again only when changed) and each home's env files, read again when they change; `PROVIDER_ENV_VARS` is the one table; a merged catalog is kept by its file's stamp; only the last model server is warmed. A slot (`SlotId`) runs on the model `LiveSettings::resolve` gives it, down one fallback chain, for chat, its lookups, the Principal, the reviewer, the observer, the portrait, and `refresh_live`. Each run file is a `ProcessStatus` (`pid`, `started`, its own fields; written whole; changed in memory), the relay's now `relay.json`, and NyPi.app judges the supervisor by `lastRound`. `update.rs` (now `release.rs`) and `scorecard.rs` moved to `nypi-cli`, their only user; `export_html.rs` stays with the runtime that calls it; `nypi-node` names its Tokio features | Principles A1, A5, and A6: every one of these was a second copy that had drifted or a boundary held by a scar. `nypi-vault` reached up to the agent crate for two tools and to the providers for two types, which forced a read-guard callback and a model-visible `queryWaitMs`; two rankers diverged in constants; only Gemini was centered. The per-store locks excluded nothing (stores are made where used) and several logs had none; the hot logs reread whole files and lost all of one to a torn character; fixed `.tmp` drafts collided. With no model flagged for mid-conversation system messages, four providers folded every section update into the cached head; the dormant in-place paths sent Anthropic a `system` role and could split a tool span; a hidden triple retry under the retry layer multiplied attempts by up to sixteen, unseen; `Retry-After` was text nobody read; one-shot retries retried overflows. The `.env` lookup was written once per process and shared by every home; listing models read `auth.json` per model. Six model loaders differed (the reviewer's fallback frozen, the observer blind to `thinking.model`, `refresh_live` missing four slots). Run files had six formats, `node.json` was written in place and read back, and NyPi.app trusted a file's time | A trait object everywhere instead of `Embed` at the stores' edge (core keeps `nypi-ai`'s concrete sources, which it owns); the calibration texts left in `nypi-ai` (they are the stores' domain); keeping the leading prompt refolded for unverified models (it breaks the cache on every change, D104); flock for the write locks (D83: a forked child keeps it); a `retryAfterMs` field on `AssistantMessage` (a Pi v3 session field for transient data); a cross-process lock for `settings.json` (concurrent writers are one process's board actions and settings saves); moving `export_html.rs` (the runtime calls it) |
| D127 | Wave 2A of the cleanup (Scheme B): the board service runs inside `nypi hub run` on a dedicated Tokio runtime (`nypi_board::host`, implementing `nypi_hub::board_host::HostedBoard` without inverting crate layering), eliminating the three-socket triangle (`run/board.sock`, `talk.rs` over `run/hub.sock`, `run/board-public.sock`), the separate `BOARD` supervisor service, and duplicate caches; standalone `nypi board` stays as a read-only/settings recovery fallback when no hub runs. Live progress, approvals, viewer presence, and write hints flow in process via `board_link::Desk` and `flight::FlightTracker` (one tracker for Chat, Principal, and Workers, carrying explicit `turn_id`, `task_id`, `activation_id`, `trace_id`, `origin_kind`, and `brief` metadata, deleting `hub.rs`'s raw `RuntimeEvent` re-parser, legacy `LinkUp::Plane`, and dead `LiveEvent::Delta`). `Board.day`/`day_slim`/`Board.slow` are replaced by `ReadCache::audit_scan` + `Economics::over`; `traces::detail` reuses `Store`/`Act` and `kept_story`; `feed::follow` recomputes incrementally by touched IDs; `TaskRecord::standing` and `Schedule::next_fire` unify status/schedule calculations; `LiveEvent::ChatTurns` delivers incremental turn updates; page-scoped SSE streams drop unrelated broadcasts; async SSE loops offload disk/peer checks and enforce HTTP header read timeouts; the UI drops 60fps `JSON.stringify` selectors, reconciles flights by structured IDs, detects CSRF expiry via HTTP 403, tracks worker/tool gaps, and `BoardWire.swift` removes its legacy `derivedKey` fallback while `Notifications.swift` adds reconnect hysteresis | Principles A1, A5, and D66/D79 hub-centricity: two processes from the same binary were paying ~3,000 LOC of local Unix-socket plumbing, dual caches, and sync races while `nypi-board` already depended on `nypi-hub`; a dedicated Tokio runtime inside the hub keeps CPU/blocking isolation without OS-process ceremony; structured flight IDs and incremental chat/trace feeds remove O(A×N) rescans, 168h polls, 60fps `JSON.stringify` churn, and fragile English-prefix / wall-clock heuristics | Keeping `nypi-board` as a permanently separate OS process (retains ~3,000 LOC of three-socket IPC for standalone live cards rarely needed once the hub is standard; offline recovery is already served by standalone `nypi board`); running the board on the hub's main Tokio runtime (heavy trace/telemetry queries could contend with agent turns) |
| D128 | Wave 2B of the cleanup: the hub's records typed, the terminals on one conversation state, and the hub's hidden state owned. `nypi-hub-proto` is the complete schema of what the hub sends (`Record` with `module` and `lane`, `FromHub` with every record of the protocol, a run's events typed by the reader, `Unknown` for what a newer hub says; `daemon_refused` still read as `hub_refused`, `data` kept only when sent), the shell builds records typed and the pump, jobs, and Telegram match on them, each serialized once where it leaves (`records::Outgoing`, a run's end carrying its `RunOutcome`), `link.rs` reads them once and speaks `ToHub`, and a speaker is not subscribed to records; `nypi-cli` follows the conversation through one `Conversation` for the terminal and the full-screen UI (a review keeps the result coming, a beside task's answer is shown, the editor's answers leave commands alone, `/admit` and `/refuse` act while a run works, also in the hub's shell), reaches the hub one way (`Link::reach`: here, else as a personal node) for plain `nypi`, `send`, `attach` (with `--tui`), and `--on`, counts `-c` and not `--mode text` as needing a runtime of its own, and reads env files in one place. The process-wide side channels are gone: the admin runner is handed to the hub (`protocol::Admin`, one `answer` for the socket and personal machines), the hub's channels are given to its notifiers (`notify::Outlets`; no send-only Telegram beside the hub's own, chats read at each notice, `ask_approval` removed, notices sent off Telegram's loop), and the move flag is shared by the hub with its runtimes (`runtime::HandingOver`). Relays are followed per exchange by the commands a `Port` sent, not by an id prefix and one flag; the bridge counts as there only when it answers a connection; a waiting question is let go, not forgotten with `mem::forget`; goal reviews are the scheduler's (`Order::GoalReview`); a terminal's own hub stops its rounds when it closes; the devices folder is written under a per-folder lock and a bounded record lock, refused rather than written unlocked, and its writes wake the join, browser, and register waits, whose disk looks are slow fallbacks for other processes; the standby copy wakes on `activation_finished`; the router is found off the workers; the Principal's wake policy is `principal::handed` on live settings; a sourced run's origin is its `RunSetup`'s; overlapping user shell commands each keep their own stop. Nodes: what waits on a device lives on the register and goes over its current link (cancels, place-context and update answers, both sides), the probe waits on a signal, `McpServerConfig` is typed on the wire, and `nypi mcp-bridge` decodes chunked answers and numeric statuses | Principles A1, A5, and A6: `FromHub` had no caller and had already drifted from the wire (`daemon_refused`), eight consumers decoded the same untyped records apart, and `Jobs::job` scanned serialized lines for `"agent_settled"` to parse them again; the terminal and the full-screen UI kept their own copies of the same state and had drifted (the UI ignored reviews, dropped beside answers, and took `/abort` typed during a question for a denial reason); three process-wide side channels (a `OnceLock` runner, a table of running channels by home, a list of homes handing over) let any code reach state it did not own; one `relaying` flag let a channel's exchange swallow a schedule's result; four loops polled the disk every 0.2 to 5 s, and `pairing::locked` spun on the runtime's workers and then wrote without the lock; a cancel or an answer sent on a link that had just been replaced was lost | A generic typed record with the protocol's types repeated in `nypi-core` (the proto must stay serde-only and free of NyPi crates); deserializing every record into `Value` first and matching on strings in one shared helper (it keeps the drift between the shapes and the readers); a `SharedByKey` table for the channels and the admin runner (it is the side channel again, under another name, for state one hub owns); a filesystem watcher for the devices folder (a dependency for what the process's own writes already know); an async mutex for the devices lock (the CLI and the board write it from synchronous code) |
| D129 | Wave 3A of the cleanup: one execution model. `nypi-agent::Agent` is NyPi's own in-process loop alone: no `ExternalLoop`, no `is_external`, no turn bounds owned half by a driver. Around each call are two roles, kept apart: gates (`ToolGate::check`, the Inspector's guard, reviewer, and user) and observers (`ToolObserver`: the Inspector's scrubbing, the ledger's record, the `[tN]` reference), so an ACP agent's calls take the run's observers and not its gate without comparing pointers. A run works within a `RunScope`: its abort scope, begun by whoever prepares the run (`AgentHandle::begin_scope`) and kept from a compaction before it through every request, retry, and nudge (no `new_abort_scope`, `abort_next_run`, or `abort_signal`), and its focus, which every call carries in its `ToolContext` and every gate is told; calls open at once share one batch token. The runtime's turns run on a `Driver` (`Model`, or `Acp(AcpWorker)`, which drives the same handle, transcript, and observers and opens and closes its own turns). A runtime holds what lasts from run to run; what one run is (task id and send-back round, title, workspace, goal, activation, trace, focus, thinking, origin) is a `RunRequest` given to `prompt_caused` or `run_job`, its state read while it runs and gone when it ends, and what it changed (a trusted device folder's skills, specialists, settings; its thinking level) put back then: no `set_focus`, `set_workspace`, `set_campaign`, `set_trace`, `set_run_thinking`, `preassign_task`, `preassign_title`, or `set_origin`. `WorkerEvent` is flat (`Runtime`, `Started`, `Settled`, each naming the pool's task or none); every pool task runs beside the conversation (no own lane, no fresh-session rule); a task keeps one `TaskId` across `continue_task` rounds (`LedgerEvent::Reopened`, `TaskRecord::round`), with no `key_of` or `ledger_task` translation, older multi-id ledgers and `Settled.ledgerTask` still read. This computer is one node per runtime (`device::local_node`), for the runtime's folder and any other here, making each call's tool for its folder (`create_device_tools`, apart from `create_own_tools`) under a guard kept for the last 32 folders; the place holds no focus, so chat's reads carry the user's focus and are judged there with their arguments untouched. Chat's phase is one `ChatState` behind one lock (idle, answering, a lookup promised or running, conveying, and the user's focus). External specialists (`run_external`, the Codex, Claude, and text stream parsers, `nypi specialists detect`) are retired: an `"kind": "external"` profile is refused with the way to `tasks.acpAgents` or `commandTools`; a specialist is native, delegated to synchronously or carrying a pool task (`TaskBrief::specialist`), on its own model or its starter's. Background delegation and races (`delegate::Background`, `Race`, `wait`, `race`, `WaitPredicate::AnyOf`, `PulseKind::Reported`, `allow_background_delegation`, the watchdog's race and delegation-join branches) are gone, an old `anyOf` line read as a join and a `d-…` wake as never coming through; `PulseKind::Thought` is gone (the observer's steer is in its audit record, which the board reads, older `thought` pulses too); the Principal's and chat's `Started` set and chat's `RunSettled` subscription are gone (results of what ran without the Principal reach chat's context as a note when they settle). Smaller: one shell-writer list for the guard and the policy (`inspector/shell.rs`); `allowed_unasked` seated as every gate call is, unwrapping `on_device`; `http_request` on one client per tool and `reqwest::Url`; `ToolOutput::terminate` documented as `batch_terminates` decides | Principles A1, A5, B2, and B6: ten of twelve `AgentConfig` fields meant nothing under ACP, `TurnStart` had two owners, a second ACP call overwrote the first's interrupt token, and `continue_run` did nothing for an agent; the Inspector was told apart from the other hooks by its address; an abort during the compaction before a run needed a flag to reach the run; fifteen per-run fields set by eight setters left one run's values for the next; two task ids per round were translated in five modules; two local nodes for one computer judged the same folder two ways, and chat's reads rewrote their arguments to dodge a worker's focus; seven flags described one chat state; and the background delegation machinery, its races, the external CLI parsers outside the sandbox and the Fabric gate, and two pulses with no listener were unreachable or superseded by the Principal's pool and ACP coding agents (D109 to D111), while one set grew for the life of the process | Keeping `ExternalLoop` with a capability list on `Agent` (the loop would still carry a second driver's seams); a marker trait or a flag on hooks to tell the Inspector apart (the role is the difference, so the roles are two traits); a mutable focus per thread kept on the `Place` (two planes share a place, so they would share where they work); a new ledger task per round with a link to the first (every reader would still translate); keeping external specialists as a pool runner (ACP already is one, inside the gate); running background delegations as pool tasks under `delegate` (the Principal starts and reviews tasks; a worker's call that returns at once would be a second, unreviewed pool) |
| D130 | Wave 3B: the mesh a crate of its own, and the last large hub modules cut along their seams. How machines find, join, and reach the hub (`instance`, `pairing`, `reach`, `direct`, `mdns`, `ws`), the relay, the hub's state as it is copied and moves (`state`, `standby`), and the owner-only sockets (`owner_socket`) move from `nypi-hub` to `nypi-mesh`, which depends only on `nypi-vault` and `nypi-node`. NyPi's home and its layout (`Paths`, `expand_home`, `real_path`, `lexical_path`), the run files (`process_status`, `process_alive`), and the round lock move to `nypi-vault`, beneath every process, and `nypi-core` re-exports them; the mesh is handed what it uses of the settings by the hub alone (`nypi_hub::mesh`: `MeshSettings`, read again before each link of a node, and `RelayConfig`, every field of `RelaySettings` named), and a machine that ran a pre-D93 hub is told by its `run/hub.json` being there. The register of nodes is four modules (the register, one link, what goes over a device's current link, ACP sessions) and its tests three; the daemon's network wiring is `daemon/network.rs` (one task the service drops), its tests `daemon/tests.rs`. What the hub's service starts ends with it, stopped or handed over: channels on a token of the service's own, interfaces' and the node socket's connections held by the task that took them, a link's writer and pinger and the relay registration's pings dropped with what they serve | Principles A1, A6, and B6: the hub crate mixed the conversation and its planes with a networking and replication layer that needs none of them, so the relay, a node, and a standby copy compiled against the runtime, and the mesh read `Settings` (the runtime's whole configuration) for three values. `nodes.rs` held four concerns in 1,600 lines and `daemon/mod.rs` 1,170 lines of tests inside the wiring. A move does not cancel the hub's shutdown, so the channels it started (the webhook's port, Telegram's poll) outlived a handed-over hub, as did every interface's and local node's connection (keeping the conversation alive) and the relay registration's ping writer (keeping the old registration's socket open) | `nypi-core` depending on `nypi-mesh` for the settings types (the runtime would know the network); `Paths` duplicated in the mesh (two definitions of where the hub key lives would drift from `Protected`'s); a trait for the mesh's settings (three values and a reload are a struct and a closure); `round_lock` in the mesh (the scheduler and the watchdog would depend on the network for a file lock); re-exporting the mesh's modules from `nypi-hub` (the program and the board name them where they are); closing machines' links when the service stops (a move's own link must carry `released` after it) |
| D131 | Wave 4A: the lower crates, the core, and the three planes hardened where an audit after D130 found faults, without moving a module. Chat's lookup agent has the Inspector as its observer (no gate, so its reads still never wait): a read's result is scrubbed before the lookup's model, the flight, or the Principal's hand-up sees it. The mesh: a `.jsonl` goes to a standby copy as a tail only while it is the same file (inode, the bytes where the copy ends, the copy's prefix), the vault's index always whole; a promoted machine writes `settings.json` whole and saves `instance.json` before its standby copy goes, appends are synced before the manifest names them, and a batch is held to 1,000,000 files and 4 GiB; an answered join request stays until its joiner takes it, only unanswered ones count toward the three waiting; UPnP over a plain TCP stream to a private IPv4 router (no `reqwest`, `hyper`, or `h2` in the mesh); `ws::into_stream`'s reader ends with its writer; the relay writes `relay/state.json` whole, counts `/_nypi/hub` toward the per-address limit with four registrations proven at once, and stops rather than mint a token from a failed random source. The vault and the node: `process_alive` never counts pid 0 or a pid that wraps negative; the secret store, notes, attachments, and the vault index are written through `atomic` under the file's lock, a first master key is published by a hard link so concurrent first uses agree, an installed key replaces the old by rename, and `LiveScrubber` keeps its last good scrubber and retries a store that failed to open; the logs' write locks, round locks, `Devices::of`, the live scrubbers, the desks, the open vaults, and the audit locks are keyed by `real_path` (`nypi-ai`'s key tables by a helper of the same rule, since it sits below the vault); a node takes a dropped call off its running list, refuses a repeated id of a running call without a journal entry, keeps its journal owner-only and synced, sets a link's number and its place as current under one lock and cleans up when serving is dropped, stops a harness whose session id is opened again, and ends a Fabric endpoint's connections with it (120 s idle limit), its nonce never predictable. The agent loop: a required field sent as `null` is missing; a dropped run clears `running` and ends its tool batch. The providers: a 413 with the server's wait is still an overflow, Bedrock frames over 16 MiB are refused and its thinking level clamped as the model allows, Gemini before 3 keeps tool images in the responses' user turn, and whether an OpenAI-compatible server is local is read from the parsed host; `nypi-ai` and `nypi-agent` name only the Tokio features they use. The core: a pool task is in the pool before its run can settle; a batch review that fails after sending a sibling back reviews the others again instead of accepting them, and a settlement the Principal's full queue drops is let go and told; the reviewer's task context is the run's own (set in `begin_run`, cleared in `end_run`); a local coding agent in another folder is judged against that folder; an ACP turn ends with all the results of calls run side by side, its open calls end through the observers, and a refused unasked call cancels the Fabric at once; quotes do not hide a recursive delete's path; the judges kept for other places are at most 32; a message steered too late for an answer keeps its focus, and an aborted first reply or stimulus is not kept or told as a reply; `self.md` is read at every chat turn and activation; a delegation's runtime gets the parent's catalog, live settings, harnesses, and move flag; a pool task's runtime keeps no portrait; an ACP run's transcript is not re-synced; hot locks are let go before disk writes; the benchmark's three-plane status is Failed when any task failed | Principles A1, A3, A6, and B6: a read of chat's lookup reached a model unscrubbed, which every other tool result never does; a log rewritten whole and longer (the vault index) passed as an append and corrupted the standby copy that a move would promote; a settlement could arrive before its task was registered, losing its review and a `tasks.maxConcurrent` slot for good; a review that failed half way accepted what it never looked at; a dropped future left `running` or a stale batch behind for the next run; and two spellings of one path made two locks of one file | One `real_path` in `nypi-ai` by depending on the vault (the layering forbids it); dropping the append fast path for every log (the inode and tail check keep it for logs that really grow); a separate `ModuleEvent` for a stopped reply (interfaces already take a bubble back on `ChatCancelled`); counting answered join requests toward the waiting limit (an answered machine would block the next one until its joiner came back) |
| D132 | Wave 4B: the hub, the program, the board, its page, NyPi.app, and CI hardened where the audit after D130 found faults, without moving a module. The hub: a machine waiting for its join answer is read into a fixed buffer and dropped past 4 KB or at its link's end, never into a growing line; a move and a step-down are serialized behind one handover mode (no move while stepping down; a higher epoch heard during a move abandons it, checked after the work ends and again before `released`, and the hub steps down once), the move honors its link's stop, and a standby copy that stops answering is given up after ten minutes; a normal stop halts the thread and the jobs, and machine links other than a move's end with the service; `run/links.json` is written whole under its lock; the bridge socket closes with its channel; the register's waits, questions, updates, and ACP opens are let go when their future is dropped, and a link displaced by another is told it is gone; a thread's end stops the user's shell command first, an idle activation the Principal no longer holds is let go after a minute, and `/skill:` and `/mcp:` keep their message's focus. The records and interfaces: an untyped reader reads events as `PlainEvent`, so a malformed protocol record stays `Unknown`; `chat_settled` carries `lookup`; the terminal and the full-screen UI show join requests live and answer the oldest with a bare `/admit` or `/refuse`; one's own prompts are matched trimmed, bounded, and dropped when refused or passed. The channels: a channel following the conversation owns a lookup's second reply and a stimulus it streamed, which are not told again as notices; a Telegram notice is delivered only when the Bot API took it; with `chat.review: "off"` a pool task's own settlement ends `nypi send` and Telegram's following; notices are scrubbed by the home's `LiveScrubber` before the outbox, the notifier keeps one HTTP client, and the webhook files on the blocking pool with its connections held. The program: the hub's logging is on before its board starts, a hosted board marks `run/board.json` `hosted` and is never signalled as a board's own, and the supervisor reaps a service it killed before starting another. The board: a user turn's trace whose flight ended with no record is removed and a lagging feed is sent whole; a stimulus flight is placed by its kind and activation id; a dropped `PlaneReporter` ends its flight as cancelled; the home snapshot is read on its timer only while a stream follows it; live streams end when the board stops or their reader goes, and the reports task with the board; a missing `/assets/` file is 404; blocking file work in admissions, acknowledgements, and join answers is off the async threads; a failed random source refuses a session; `board.token` is owner-only; NyPi.app is found by `NyPiApp`; `nypi-board` drops `nypi-hub-proto` and names its Tokio features. The page and NyPi.app: a stopped reply is dropped at once, root and page streams never leak or double an `EventSource`, a protocol-relative link is external, home snapshots share devices, campaigns, and planes, and going passive while hidden reads no traces; NyPi.app opens only `http`, `https`, and `mailto` outside (new windows too) and no `data:` address, drops a stopped stream's late callbacks, writes what it notified only when it changed, and lets a banner's answer finish before quitting. CI builds the page; the pre-commit hook runs the page's, the contract's, and NyPi.app's checks for what is staged | Principles A1, A3, A5, and B6: an unadmitted machine could fill the hub's memory with one line; a higher epoch arriving mid-move could let both the move and the step-down touch `instance.json` and `diverged/` and still say `released`; a second `nypi hub run` could read a starting hub's pid from `board.json` and stop it; a lookup's second reply and a streamed stimulus reached Telegram twice, a refused notice was dropped as delivered, and with reviews off `nypi send` and Telegram's typing never ended; a stopped hub or board kept streams, links, sockets, and a 2 s disk poll alive; a user turn with no record stayed "running" on the board; and NyPi.app opened any scheme a new-window link named | Decrementing the chat relay on `chat_cancelled` (every cancel of a user's exchange is followed by a `chat_settled` that already takes the mark; a second decrement would take the next exchange's and tell its answer twice); tying an unreviewed pool task to the message that started it by a new causal id on `task_started` (a wire change for an edge: with reviews off, an unrelated task settling first may end `nypi send`); signalling a pre-D132 hosted board's pid (an older hub's file has no `hosted` and is still read as a board's own, which matters only mid-upgrade) |
| D133 | Wave 5A: what the audit after D132 found in security, keys, process safety, and lost data. *Who may make a hub step down*: only this hub's own key at a higher epoch. An epoch travels with an `EpochProof` (the hub key's signature over its fingerprint and the epoch), `Handover::step_down` takes a `ProvenEpoch`, which only that signature or a pinned link's answer makes, and a higher epoch in an mDNS packet, a relay's refusal, or an unadmitted machine's hello is at most a reason to ask that address over a pinned link, bounded. *One reading of a call*: `Place::resolve` says the device, folder, trimmed tool name, and arguments for the judging and for the carrying out, and `approval.tools` matches the outer and the inner name. *Project programs*: they start only from a folder the user said yes to itself, its `settings.json` pinned by SHA-256; stdio MCP servers run in the tool sandbox; `.nypi` may not be written on any disk, with bubblewrap covering trusted folders by their real paths in a session of its own; `ls` and `find` check what they open and stop when told. *The vault*: only a first secret makes a master key, an unavailable keychain is never taken as an empty one, and a store whose entries do not open never empties the live scrubber; the scrubber is one pass that also knows JSON-escaped and percent-encoded forms; `real_path` follows links after a missing folder; NyPi's files are 0600 and its folders 0700. *The updater and processes*: a manifest is of the version asked for, a background or carried update is always newer, names, redirects, sizes, and what an archive unpacks to are bounded, one process at a time changes what is installed, `nypi.prev` stays the last version that held, and a rollback restarts what still runs the version that went; run files record when their process began, and nothing is signalled on a pid alone. *Nodes and tools*: a result that no link could carry becomes an error before it is journaled; the file tools open regular files only, within bounds, and write whole; `bash` keeps a bounded end and file, ends with its command, and takes its group with it when dropped. *The planes*: what the Principal asked chat to tell waits in `chat/stimuli.json` until it is told, a failed phrasing is told in the Principal's words, and every stimulus settles; briefs, the portrait, reflections, specialists' experience, chat's history, and the user's own command output are scrubbed and written whole and private; the board takes `?token=` off the address also when the cookie is there already | Principles A1, A3, A5, and B6: one forged mDNS packet or a relay's word could stop the only hub and set its state aside; `" bash "` through `on_device` was judged as an unknown tool and run as `bash`; a `git pull` in a trusted folder, or a repository cloned below one, could start a program outside the sandbox; a locked keychain at the wrong moment made a new master key and orphaned every secret, and left the scrubber empty; an older signed manifest could be replayed as the newest; a reused pid could be killed as the hub; one result over the line limit dropped its node's link for good; a background process held a `bash` call for ever; and a chat model's failure, or a stop at the wrong moment, lost what the user was to be told | mDNS carrying the proof itself (asking the hub it names over the pinned link suffices, with no larger packet); hashing only the program sections, or a pin file of its own (what the user looked at is the file); an empty `.nypi` mounted in every folder, and `--unshare-pid`; a new key when `secrets.enc` has no entries that open, failing the whole read for one damaged entry (the rest and the old forms are still scrubbed), and matching on decoded text; `flock` per service, or comparing wall-clock start times (the clock changes; the system's own start value does not); draining a left-over pipe in a detached task, sending output straight to a file, and always renaming on write (hard links, owners, and attributes would go); a log of stimuli, or `turns.jsonl` as the commit (a small whole file is read once at start); a settlement record of its own (an empty reply settles the turn) |
| D134 | Wave 5B: protocol framing, MCP and ACP taken apart, the model transport, what a run holds, the approval tiers, and the mesh. *Lines and programs*: `nypi_node::lines` is the one bounded async line reader (cancel-safe `Lines`, `read_line`, a `Tail` for stderr) for links, harnesses, MCP servers, interfaces, and `nypi mcp-bridge` (RPC's blocking stdin holds the same limit itself); a harness's line is held to what an `AcpRecv` always fits; `accept::accepted` takes connections past a passing error; a Fabric endpoint serves 64 connections, the hub 128 not yet recognized and 16 of one address (`daemon/door.rs`), the webhook 32 with a timed head; `child::GroupChild` stops an MCP server or a harness with all it started; `AcpClient` speaks over the node session's own line channels, with no pipe between; a node updates once at a time and never over work. *MCP* (`mcp/`): an `endpoint` and redirects of the same origin only, bounded bodies, events, and lists, a bounded `retry:`, and a given-up request removed and cancelled at the server; `http_request` streams to its limit (`tools/body.rs`). *ACP* (`acp_worker/`): a refusal read after the answer counts, completed or failed, judged by the arguments as last streamed, and a dropped run leaves nothing under way. *Models*: `post_bytes` with the idle limit on the headers, bounded error bodies and SSE events, Bedrock's bytes serialized once and its full window an overflow, orphaned and repeated tool results dropped, tool ids that cannot collide, two `Usage` constructors, one `Stamp`; a stop while a turn is prepared or tools run ends the run as aborted; `web_fetch` on one client whose only DNS is `PublicOnlyResolver`. *Approvals*: `Ask::Reviewer` or `Ask::User`, a credential for an untrusted host being the user's alone by every road; a command read as the programs it runs (`inspector/shell.rs`); `*_TOKEN`, `*_SECRET`, and named `apiKeyEnv` variables kept from subprocesses; a folder's compaction and retry numbers bounded. *Runs*: sessions written and read through `nypi_vault::jsonl`, a compaction keeping its own time; `ActiveRun` and the worker's `Reporting` as guards; a workspace only for a task that has a worker; pool tasks' reflections harvested; chat's abort scope begun with the turn, and `Reset` carrying the session. *The mesh*: the relay pings, gives up, and drains the ends it joins, counts guesses at `/_nypi/data/`, and bounds waiting connections; fragments, pongs, standby files, and kept addresses are bounded; a promoted machine keeps the settings that are its own | Principles A1, A3, A5, and B6: a line without a newline, a body without an end, or a connection that says nothing could take the hub's memory or its descriptors; an MCP server could send the user's headers to another host; a reviewer's model could let a secret go to a host the user never named; a call the guard refuses went unseen when it was read after the answer or its arguments came late; a session torn inside a character kept the hub's conversation from opening; a dropped or panicked run left a task alive in the ledger, a pool slot taken, or the runtime changed for the next; an abort before chat's first poll was lost, and `/new` wrote the old session into the new one's file; a moved hub took over another computer's sandbox and relay settings | A codec of `tokio-util`'s for lines (it drops an overlong line whole, where a tail keeps its start, and a reader here is handed on after its first line); a plain semaphore before the hub's handshake (one address could hold every place); counting the hub's own data connections (they all come from one address); never showing the reviewer any command that uses the network (the user would be asked for everything); a new session format with checksums (Pi reads these files); marking every dropped run Failed (a hub that stops or moves resumes them); displacing an admitted machine's key when another claims its name (`Peers::add` refuses, and the user removes it); carrying or keeping every user-only setting on a move (approvals and channels are the user's wherever the hub is, a sandbox is a computer's) |
| D135 | Wave 5C: audit records that name their task, rounds kept apart, one reading of the planes for the board, and the board, its page, NyPi.app, and the scripts hardened. *Records*: a run's own audit records carry `taskId`, `round`, and `traceId` as written (`Inspector::set_work`); which of the records written through the conversation's Inspector are the run's is told by who wrote them, and a delivered message by who delivers it (`Inspector::delivering`), since chat's pulses look the same. The session-and-time guess is for older records alone. *Rounds*: `TaskRecord` keeps `pulses`, `review_policy`, and `resumes`; `resumed` names its pulse; `reopened` counts attempts and dispatches afresh. The report of a round is set aside as `report.round-<r>.md` before the next starts (off the pool's lock, put back if it cannot), and when an ACP round ends with an empty answer. `standing` is what every reader says of a task. *Portrait*: `<portrait>` is ordered by category, first seen, and id, and a full one lets in the same traits after a settled one is seen again. *Read model*: the worker's story and the Principal's activations are read in `nypi-core::read_model` (`story.rs`, `activations.rs`) and only drawn in `nypi-board`; a trace's detail scans its window once; the Principal's spending is by its model calls, with the journal for older logs; `ReadCache` stamps files by device and inode too, keeps what a reader made of a file rather than its messages, joins small appends, and lets go of what is idle or deleted. *Vault*: reading never makes one (`Vault::open_existing`), one listing (`note_files`), and every workspace note is read through `Vault::read`. *Board*: reads are fallible (`ReadError`: 500, 400, 404), limits clamped, actions held to the board's own origin, `acknowledged.json` written privately and whole, connections held and bounded, the outbox off the async threads, the System map read from the board's own home. *Page*: older addresses keep their query, a deep link is not scrolled away from, emptied and fragment links are what they are, and `[tN]` inside a wikilink's label stays text. *NyPi.app and scripts*: a hot key that leaks no handler and answers only its own id, `app.json` written by an exclusive private draft and a rename, no `sync` onto the main queue, no file panel, `about:blank` alone beside http(s); a pre-commit hook safe for any file name and any Mac, and an install script that matches its own paths exactly | The audit after D132 found the board telling tasks apart by a minute's window, counting an activation as one call, reviewing a round by the report of the one before, and answering a broken `settings.json` with defaults a Save would keep; two parsers of one log had already drifted. What a record is of is known when it is written and only guessed at later | Records can no longer hold the stamps (another writer than the Inspector), or rounds get sessions of their own |
| D136 | Wave 5D: what a record is of told by its trace, one reading of it for everybody who waits, the pool's tasks visible and stoppable everywhere, and the program, the supervisor, and the settings in modules of their own. *Records*: `Record` carries `trace_id` beside `module` and `lane`, one field of the envelope rather than one of each body, on every record of a piece of work; absent, the line is what it was. `ChatSettled.working` is this reply's hand-over or lookup and `ChatFailed.working` this turn's, never whether the pool works. `words`, `tasks_working`, and `joined_trace` say what is still to come of a trace, worked out where it is known (`nypi-core`, under chat's one lock). *Exchanges*: `ExchangeTracker` (`nypi-hub-proto`, pure) replaces the pump's count, Telegram's `following`, the terminals' flags, and `nypi send`'s. *Lanes*: `Hello.lanes`, and `busy` counts them; `/abort`, `/stop`, `/task`, Ctrl-C, and the full-screen UI's panel see what the Principal started. *Shell*: `/abort`, `/stop`, `/task`, `/quit`, and the commands that run beside the loop are `shell/mod.rs`'s. *Modules*: `nypi-cli` as `main.rs`, `cli.rs`, `admin.rs`, `dispatch.rs`; one table of carried commands; the supervisor's services one `Managed` each, stopped side by side, with `supervisor/service_manager.rs`; `config.rs` with `config/`, and a device folder's settings through `REMOTE_TRUSTED_SETTINGS`. *Faults*: a skipped local time, an overdue schedule's next firing, a started notice beside chat, the schedule's words in code, the benchmark ending a `direct` task early and blaming the wrong call, panics on `30分` and on a terminal of five rows, a terminal left raw by a signal, characters cut in half, webhooks that followed redirects, desktop notices counted as shown by a hung app, an outbox that only grew, and Telegram's files open to others | With schedules, tasks, and several interfaces in one conversation, four readers each guessed by order and by how much ran whose a record was, and guessed differently: `nypi send` ended on another's report, Telegram followed a nightly task, and "working" was said of small talk. The planes already knew the trace; it only had to be said | A trace comes to have more than one asker whose ends differ, or a phone needs to follow exchanges without holding the link |
| D137 | The Principal on a coding agent, with NyPi's own loop behind it, and the choice on the board. *Runner*: `principal.runner` (`agy` by default, another ACP agent, `native`, or `auto` for the tasks') read at each activation; `acpModel` is the agent's, `principal.model` is the model of NyPi's own loop and the fallback. *Sessions*: one warm program, started by this computer's node in an empty folder, with a session for each activation that a suspension keeps. *Tools*: the Principal's own, served over MCP on the loopback and carried out by `AgentConfig::carry_out` (gates, then observers); D84 is held by code (`lockdown.rs`): no other question is answered yes, nobody is asked, and a tool the agent ran unasked stops its turn. *Fallback*: an activation the agent dropped starts over in NyPi's own loop when it had changed nothing and goes on from its transcript when it had, is never done twice, and stays there; the agent is left alone for a cooldown that doubles, and the user hears of an outage's beginning and end. *User's own*: the four settings are in `USER_ONLY_SETTINGS`. *Board*: `SettingsView.principal`, `setPrincipalRunner`, `setPrincipalFallback`, the Planning card, and a System map and a Principal's card that say what runs it; every Save is refused on a file that does not read as settings. *Benchmark*: eval homes pin `native`. Rejected: the agent's own tools under the Inspector's rules (the Principal would have hands); the tasks' Fabric server (it offers devices); a program for each activation (its start is paid every time) or one session for all (contexts mix, and a user's signal could not suspend); repeating a failed activation from the start whatever it had done (tasks started twice, the user told twice); trying the agent at every activation in an outage; a text field for any runner on the board (a wrong name would fail every activation) | Planning spends the strongest model's tokens on every activation, and the user already pays for an agent's plan. The Principal must never be the part that is down, so the agent is a runner that may fail at any step while the activation does not; and who runs the plane that decides is for the user to see and change in one place | An agent offers a mode with no tools of its own, so the lockdown need not watch for them; or the Principal is to run on another device's agent |
| D139 | ACP sessions opened alike for tasks and the Principal (`acp_worker/session.rs`). *Model and level*: a coding agent's profile names `model` and `thinking` for its tasks' sessions (`tasks.agy`, `tasks.acpAgents.<name>`, user-only with the rest of the profile); the Principal keeps `principal.acpModel` and `principal.thinking`. One helper sets them: a model among the `model` option's values by `session/set_config_option` with the level after it on `thought_level`, a model only in `models.availableModels` by `session/set_model`, whose id's level (`-xhigh`) stands over the thinking setting; the session is named by what it runs on afterwards (the list's id for the options' model and level), and what is not offered is a warning. *Opening*: `session/new` is sent up to three times when a running agent failed it with an error that may pass, never for a refusal, a sign-in, or an agent that ended, within the startup timeout; `AcpClient::request_with_code` keeps the JSON-RPC code that tells them apart | agy 1.5.26 starts every session at `gemini-4-neon-high` whatever its own settings say, so tasks could never run at `xhigh`; the Principal refused `gemini-4-neon-xhigh` (the id `agy models` prints) because it looked only at `configOptions`, and named a session by the id it opened on even after it set `xhigh`; and about a third of `session/new` failed for a moment while another program raced on agy's new database, which sent the Principal to its fallback and a five-minute cooldown and a task to the native worker. Principles A1 (one way of doing it for both planes), A2 (an alert only for what the user must change), B6 | Reading agy's own settings file (it ignores it itself); one model setting for both planes (the Principal decides and tasks act, so they are priced and tuned apart, D84, D137); letting the thinking setting override a level the model's id names (the Principal's slot always names one, so `gemini-4-neon-xhigh` would be set back to `high`); retrying every error (a sign-in or a wrong request would only cost the startup timeout); retrying in the Principal's fallback instead (a passing failure would still start the cooldown) |
| D138 | The board's page made quiet and plain, inside `crates/nypi-board-ui` alone (no wire type, endpoint, or Rust changed). *Look and words*: one sans-serif family (Inter beside the system's CJK sans; Newsreader gone, display by role kept), light and dark layers retuned, and every word on the page concise Chinese but the system's own names (Chat, Principal, Worker, P0/P1/P2, Briefing Pack, Evidence Manifest, Cache Hit, Vault, Memory, Portrait, DMN). *Top bar*: a capsule only for the Principal while it works or holds work, the Workers while they run, and what waits for the user; no Chat capsule and no day's spend (Health has it). *Drawer*: opened and closed only by the user (its switch, `⌘\`, a plane's capsule, a step chosen for the Inspector), a dot on the switch while something runs, superseding D115's drawer that opened by itself from 1280px and closed when its run ended. *Conversation*: the trace under a reply one borderless line (planes, time, running or failed), its cost, Cache Hit, and Waterfall only when opened; a reply drawn once a frame as its text arrives, in Markdown blocks of which only the last is parsed again (`lib/blocks.ts`), superseding D117's word-by-word reveal held about 0.6 s behind at a reading pace (`lib/pace.ts` and `usePaced` removed); messages sent matched one to one with their records (`lib/pending.ts`); the view follows only output that announces itself (`views/live/follow.ts`) and lets go on growth the reader caused; no planning line at the bottom of Live. *Views*: a task's page has one run card under its header (the SteerBar gone); the Outbox is a Health tab and the Specialists a Settings section, both still read from `/api/brain/assets`; Brain's tabs scroll in one bar on a phone; report.md in Evidence is one Markdown document with its `[tN]` drawn inside it. *Page internals*: `useApi` says when what it keeps answers an earlier address (`stale`), one `useDebouncedParam` keeps a search field in the address, lists keep their scroll in the tab's session storage per list and filter (`lib/scroll.ts`), and when flights were heard and ended is the store's own (`FlightTimes`), so nothing of it is a module's loose variable | The user, reading the page every day: a serif voice beside a sans interface and English labels beside Chinese prose read as two products; a top bar that always showed idle planes and the day's spend was noise where only change matters (A1: show what is happening, not that nothing is); a drawer that slid in whenever a Worker started reflowed the conversation under the reader's eyes; the paced reveal made a fast model look slow and its fading words cost a span per word, while the per-frame intake (D115) already removed the jerks it was built against; a task page with a SteerBar and a run card offered two places to steer one run; and the Outbox and Specialists were not knowledge, so did not belong in Brain. The views' own copies of `stale`, the debounced search field, and the scroll memory had drifted apart, and module-level flight times could leak from one test's store into the next; principles A1, A5 | Keeping the paced reveal with a shorter lag (any lag shows a fast model's words late, and the fading spans stay); opening the drawer only on the widest screens (D115's rule: it still moved the conversation for the reader who was there); an English interface with Chinese only for prose (two voices again); a translation layer for the page's words (one user, one language: plain constants are simpler); moving the Outbox and Specialists into endpoints of their own (the assets answer carries them; a new wire type would buy nothing). Revisit when the board has a second user who reads another language, or a model streams so unevenly that per-frame drawing shows jerks again |
| D140 | agy 1.5.26's lazy MCP calls, and NyPi's own approval policy for an agent's questions. *Lazy MCP* (`acp_worker/mcp_call.rs`, read in one place): a call of an MCP tool is named eagerly (`mcp_<server>_<tool>`, `mcp__<server>__<tool>`) or through the wrapper `call_mcp_tool`, whose input names `ServerName`, `ToolName`, and `Arguments` (any case or separator, under `rawInput` or `arguments`; two spellings that disagree are unclear). The Principal's lockdown takes a wrapper as its own only for the session's server and a listed tool, and the unasked schema read before it only when it is of kind `read` and every path it names is `.../mcp/<server>/<tool>.json` for that server and a listed tool, with no `..`; it judges each call as merged from every report of it, so an update that drops the input stands on what was said and one that says something new is judged again. A task's fabric takes a wrapper of its server and a `nypi_` tool as a Fabric call wherever an eager name was (the question answered `allow_once`, the completion not judged as the agent's own, the log matched and the evidence shown by the inner tool and arguments, kept in `acpArguments`). *Approvals* (`Inspector::approve_external`, `policy::external`): after the guard, an agent's question is judged by NyPi's own policy and `approval.mode` as a worker's call is: `off` answers yes; `risky` asks by NyPi's rules and `approval.tools` (also under the tool a wrapper calls) and lets a file or shell action whose paths or command it read run, sending what it cannot read (another MCP server's tool, a fetch, another kind, no path or command) to the reviewer; `all` lets only an inspected `read` or `search` run. A credential going where it is not trusted stays the user's in every mode, inside a wrapper's `Arguments` too; the yes is recorded as `stage: "policy"` | agy 1.5.26 loads MCP tools lazily and calls every one through `call_mcp_tool` after reading its schema from a file, so every Principal activation on it broke the lockdown and fell back to the native loop, and a task's Fabric calls were asked about twice, judged as the agent's own, and missing from the evidence; and every one of an agent's questions (agy asks before most writes, commands, and reads outside its folder) went to the reviewer and then to the user for up to 180 s, even under `off` and for what a worker does unasked, so tasks stalled and failed on routine work. Principles A1 (one gate, one policy for every worker), A3 (the user is asked about what is risky, not about everything), B6 | Taking `call_mcp_tool` as the Principal's own whatever it calls (the user's other MCP servers in agy's settings would run under the Principal); letting every read of the agent's own files run (only the schema file of the session's server and its tools is needed); a flag that skips the agent's questions (`--dangerously-skip-permissions`: the guard and the credential rule would see nothing); answering every question yes under `risky` (a tool on another MCP server or a fetch is opaque to NyPi's rules, so the reviewer and the user judge it); asking the user for every question under `off` (the user turned questions off; the guard and the credential rule still hold) |
| D141 | What the user attaches goes through every plane (§4.2.8), Stages 1A and 1B. An image or file is kept once in the vault's `attachments/` and named everywhere else by `UserAttachment { path, name, mimeType, bytes }`, one module owning it (`nypi_core::attachments`): `store` (`Vault::attach`) and `check` (at most eight, each a regular file directly in `attachments/`, read back only by `Vault::read_attachment`/`attachment_head`: no `..`, absolute path, link, or oversize; type and size read again from the disk), `sniff` (raster images and PDF by their signatures, UTF-8 text by its name, else `application/octet-stream`; a client's word and a name are never taken), `materialize` for a model NyPi prompts (the user's words, a line per file with its vault path and, where the run works on this computer, its place on disk; a text file of at most 32 KB as a scrubbed excerpt; a raster image of at most 8 MB as an image block after a label; the prompt `user-attachments`), `acp_prompt` for a coding agent (ACP `image` blocks only when `initialize` said `promptCapabilities.image`, else the text, which names every file), and `strip_images` (an image's bytes leave chat's history once its turn is over, its label stays). The board takes uploads (`POST /api/attachments`, the action's checks, 20 MB) and serves them back (`GET /api/attachment`: raster images inline with `nosniff` and an immutable private cache, everything else `application/octet-stream` as `Content-Disposition: attachment`); `Action::Say` takes `attachments` and may have no text; the hub's `prompt` line, `Voice::say`, both kinds of planes, chat's two stages, `Trigger::UserSignal`, the Principal in either loop, `start_task` (the activation's attachments by default, or the vault paths it names), `TaskBrief`, `RunRequest`, and the ACP worker carry them; Telegram downloads a paired chat's photo or document (bounded as it streams) and says it with its caption; `chat/turns.jsonl` and the board's `ChatTurn` record `userAttachments`; NyPi.app answers the board's file input with an `NSOpenPanel` sheet, for the board's own page in its main frame only. Stage 1B is the page's composer on these endpoints and wire types: a paperclip, paste (a nameless screenshot named, TIFF drawn again as PNG), and a drop anywhere on the Live view upload each file at once into a strip above the words; a paste past 3,000 characters or 50 lines is folded into `pasted-text.txt` that 展开 puts back; bubbles show images (one whole, several as squares) and file chips; a lightbox shows an image whole; the draft keeps the files that are in; and a message is matched to its turn by its files' paths (§4.10) | The user could only type: a screenshot, a log, or a PDF had to be described in words or put somewhere a tool could read, while every provider already took images (`ContentBlock::Image`), agy 1.5.26 offers image prompts, and the vault already had `attachments/`. One record named everywhere keeps the logs, the history, and the live stream light (no base64 written anywhere), and one module keeps the checks the same for the board, the hub, Telegram, and the Principal's tools; serving only raster images inline keeps a user's SVG or HTML from running on the board's origin. Principles A1, A2, A5, B5 | Storing images as base64 in the turn log or chat's history (megabytes per turn, and re-sent to the model on every turn); trusting the browser's `Content-Type` or the file's extension (an HTML page named `.png` would be served as an image); serving SVG inline (it runs script); a `read_file` for the Principal's ACP agent to see a screenshot (its lockdown offers no files, and the image block needs none); materializing attachments in each plane its own way (four copies of the same checks would drift). Revisit the 8 MB inline bound when a provider in use takes less, and audio when an agent in use takes it |
| D143 | A laptop's sleep is not a hang (§4.5, §4.7). *Two clocks*: `nypi_core::awake::AwakeClock` reads the wall clock and the monotonic one together at each look; what the wall clock ran ahead of the monotonic one (more than 5 s) is a sleep, remembered as a gap placed last in its span (so something written inside it is never taken for older than it is), and a wall clock set back is a jump with no gap. *The supervisor*: every round looks; `Health::Hung` carries the beat; a running hub seen with a stale beat is killed only after another 60 s of awake time (`HUNG_CONFIRM`) with the same pid and beat and no jump between, a jump starting it again; a hub whose process is gone is started at once under the old startup-grace and crash rules; the fallback rounds run only while no hub answers (none, gone, or confirmed hung, `answering`), never on the round that sees a wake or while a hang is confirmed; a round that sees a wake gives no verdict on a pending update. *The hub*: its beat loop looks every 5 s (`MissedTickBehavior::Skip`) and beats every 15 s of awake time and at once on a jump. *The watchdog*: a running task's silence is its awake time since its heartbeat, and none is found stalled within 90 s of a wake (`WAKE_GRACE`); interrupted tasks are judged by the wall clock as before; the hub's loop and the supervisor keep a clock each, a one-off round has none. *Alerts*: a watchdog alert names a task by `TaskRecord::title`, at most 160 characters, cut at a character | On a Mac running NyPi around the clock, the supervisor killed a healthy hub 22 times in 18 hours, 1 to 12 s after each wake: `Instant` and every Tokio timer stop while macOS sleeps (`CLOCK_UPTIME_RAW`) while `Utc::now()` jumps, so the supervisor's round (every 30 s) often came before the hub's next beat (every 15 s) and read a 90-second-old beat on a live pid as a hang on its first look. Each kill interrupted every task, and the restarts used up their five attempts until they failed. The watchdog's wall-clock silence marked live tasks stalled after a wake the same way, and its alerts quoted a coding agent's preamble (`Goal: You are carrying out a task…`) where the task's title was recorded. Principles B6, A2, A3 | Reading the system's sleep and wake notifications (`IORegisterForSystemPower`, logind's `PrepareForSleep`): platform code in a process with no UI, and a wake is still seen only after it; `CLOCK_MONOTONIC_RAW`/`mach_continuous_time` for the beat: the beat is read by other processes as a wall-clock time, and a clock that counts sleep would hide nothing; a longer stale time alone: a sleep of any length still outruns it, and a real hang would wait longer; skipping only the first round after a wake without a confirmation window: a hub that hangs while awake would still be killed on one look; keeping the wall clock for the watchdog with a wake grace alone: after any sleep longer than `stallSeconds`, a task would be found stalled at the end of the grace however little of the time it was silent awake. Revisit when the hub's beat is read from another machine |
| D144 | Exact runtimes, the fast lane, draft-first work, and decisions the user picks with one click (§4.2, §4.6, §4.10), Stages 1 and 2. *What runs on what*: `runtime::RunsOn` is set per run (`provider/model, thinking <level>`, or `agy/<model>` once the ACP session names it) and read by the worker's handle and the task pool, so `TaskPool::describe`, chat's `<runtime_status>`, `inspect_task`, and `inspect_system` name it, and `PrincipalStatus::runs_on` says what the Principal runs on now (from the fallback's standing, never saved). *Fast lane*: a request the user makes now that one worker run can do and check is one `direct` task with `workspace: false` and `done: true`, `done_when` holding the check for a change; only a lookup with no `done_when` is held to `LEAN_THINKING`. *Draft-first*: unasked work leaves a finished, checked draft (a `nypi/<short-name>` branch in a separate git worktree, or a sibling draft file), never touching the user's branch or files and never pushing or merging, and does not audit again what has not changed. *Choices*: `stimulate_chat` takes two to four `{ label, reply, description?, recommended? }` (`DecisionChoice::from_args`), always told, carried on `Stimulus`, `chat/turns.jsonl`, and `StimulusView`; chat names each by its label and never points at a button, since the terminal and Telegram show only its words. *Board*: decision cards beneath the reply send a choice's `reply` through the composer's own send (`ComposerHandle::say`) or put it in the composer, and settle into a quiet line once the user said anything after; the composer's place is kept in `localStorage` (the tab's draft wins inside it) with a one-click `×`; the picker and an `@` menu offer goals' project folders (`GoalCard.spot`: the goal's `dir:`, else its newest task's project folder), tasks, and vault notes, `/api/vault` read only when one opens and kept a minute | Status named a worker or an agent where judging a run needs its model and level; quick requests paid for a workspace and a review they did not need; unasked passes ended in read-only audit notes rather than finished work, and asked the same question again; a decision with a few clear answers had to be answered by typing one; on the board, every new tab or start of NyPi.app put the place back to "anywhere", and naming a goal, task, or note meant copying it from another view. Principles A1, A2, A5, B1, B4 | A record of the pick of its own (a `decide` action): the user's words already are the record, and a second one could disagree with them; buttons in Telegram (inline keyboards): a channel's own UI, for later; a goal's folder kept in `goals.md` only (`dir:`): most goals were set without one, and the folder a task worked in is known; matching an `@` inside a word (CJK text without spaces): an address would open the menu. Revisit when Telegram or the terminal can show choices, or a goal has several folders |
| D145 | One Global Duty Review in place of three engines (§4.2.6, §4.6, §4.7, §4.10). Idle passes (D37, D81, D85), timed goal reviews (D26, D128), and Autopilot each woke the Principal with the same `P2` `idle` activation, from three places (the hub's scheduler twice, the Principal's runner once), with three daily budgets and thirteen numbers on three Settings cards. (Autopilot and the hot reload of all three were decision D142, which was kept in code and usage.md and never had a row here: after the queue emptied and a cooldown passed, the runner started a budgeted pass, stopped by a count of passes that did nothing.) They are one engine now. `global_review.rs` holds the one switch (`globalReview.enabled`, on unless the user turned it off, in `USER_ONLY_SETTINGS`), two clocks that are given every instant they use and count awake time (*quiet*: ten minutes after the pool's last task stopped, after the last review, and after the start; *periodic*: an hour after the last review or the start, whatever is working), and the day's limit in code (72 reviews, 3,000,000 tokens). The Principal's runner is the one driver and asks the clocks only while nothing waits and nothing runs, so there is one review at a time and it is last in line. One Principal of a home runs the clocks: it holds the round lock `run/review.lock` for its life, so a terminal's own session beside the hub starts none and takes them over only once the hub's process is gone, as a start. A review that did nothing, or failed, rests the quiet clock until a task starts or ends, something else wakes the Principal, or `goals.md`, the chat turns, or the vault's inbox change. The review is a chief of staff's look at five duties in order (the tasks at work, commitments, the goals draft-first, the vault, quiet), said once across `principal.md`, `principal-idle`, `idle`, and `goal-review`. `nypi dmn run` and `nypi goals review` ask for the same review (the hub's Principal with chat in front, else a task in the command's own process), and a worker-only hub refuses one handed to it; the scheduler, the supervisor's rounds, and `nypi schedule tick` start none; a hub being moved starts none (`HandingOver::begin`); `nypi eval` turns it off in its isolated settings. An older settings file folds to the one switch (`fold_review`), every older line of `dmn/passes.jsonl` still reads and counts against the day, and a pass names the activation it was. The board has one `GlobalReviewSetting` and one action, `setGlobalReview { enabled }`, in place of three types and three actions, and the page one card with a two-state switch. Removed: `autopilot.rs`, `idle_pass.rs`, `GoalReviewSchedule`, `Order::IdlePass` and `Order::GoalReview`, quiet jobs, the shell's own idle bookkeeping, `dmn::due`, and every number under `dmn`, `goals`, and `autopilot` | Principles A1, B1, B4, and B6, and the user's own diagnosis: three mechanisms for one act meant three budgets that starved or doubled each other, thirteen numbers nobody could set with confidence, and three places to look when nothing happened. The gravest gap was in the rule itself: `dmn::due` refused to run while any task ran, so a task that worked for hours, or hung, was looked at by nobody exactly when a look was worth most; and with idle passes and timed reviews opt-in, a fresh install did none of it. Ten quiet minutes lets a finished task's own review settle and still follows while the work is fresh; an hour is the longest a run should go unlooked at. A review that found nothing would find it again every ten minutes, at a cost, so the quiet clock rests on what could change the answer. Clocks on awake time keep a night's sleep from reading as quiet (D143). The limits are code because a number the user must choose is a number the user must understand, and the switch is the user's alone because a project's file must not grant itself autonomy (D125) | Keeping the hub's scheduler as what starts a review (it cannot see the Principal's queue, so one-at-a-time needed a second handshake, the shell's idle map, which could wedge and had a timeout to unwedge it); a clock of its own for the goals (a third cadence for what is the third duty); intervals or budgets as settings (the numbers this removes); renaming `dmn/passes.jsonl`, `nypi dmn`, and `/api/brain/dmn` (older logs, scripts, and addresses would break for a name's sake); reviews by themselves without chat in front (a second driver beside the Principal's, for a mode with nobody to decide). Revisit when daily use shows reviews too frequent or too costly (then change the constants, not add settings), when a worker-only hub should review by itself, or when the scorecard should count what a review started (its self-started line still reads the ledger's origin) |
| D146 | The review never rests, a worker's question is the Principal's to decide, and what waits on the user is one entity of the conversation (§3.6, §4.2.3, §4.2.6, §4.6, §4.10). *No limit, no rest*: the day's limit on reviews (`MAX_PASSES_PER_DAY`, `MAX_TOKENS_PER_DAY`, `capped`, `ReviewStanding::Capped`, the board's `budgetPerDay` and `dmnBudget`) and the rest after a review that did nothing (`resting`, `Seen`, `look`, `stir`) are gone. The two clocks each run in their own state of the pool and are not told what a review did: *quiet*, while no task runs, ten minutes after work stopped, after the last review ended, and after the start or the switch being turned on, so a review comes every ten minutes while nothing runs; *periodic*, while a task runs, an hour after the last review or the start. What paces reviews is the clocks, one review at a time, and a `P0` or `P1` going first; the day's reviews and tokens are still counted and shown (`nypi dmn`: `Today: N reviews, M tokens`; Settings and Brain), as a record. *Five duties*: `principal.md`'s rule 8, `principal-idle`, `idle`, and `goal-review` name them in order (the tasks at work; commitments and chains; the goals, draft-first; deeper work; quiet) and say that a review goes down them: when the listed `[ ]` items are done or wait on the user it goes on to the fourth, the reversible piece of work that would help the user most, drawn from their goals, `<portrait>`, the codebases and workspaces they are active in, and the vault, started as a draft, something new each time. `NOTHING` is right only in the rare case where the running tasks are the most valuable work there is, as many as can run at once, and every duty is on course; a goal that waits on the user is not that case. *The four boundaries*: `worker-rules.md` keeps `Blocked` for what the user alone can do, and has a worker work around local trouble that can be undone (uncommitted changes in the user's checkout, a refactor under way, a stale temporary worktree or branch, a tool or build error), remove a clean temporary worktree or branch it made itself when its task no longer applies, and report the facts as `Done`. `principal.md`'s working method 10 and the review prompts (`principal-review-task`, `-verdict`, `-batch`) have the Principal treat a worker's `Blocked`, conflict, or question as a claim to check: the user is asked only at spending money, credentials or two-factor codes, proving identity, an outside action that cannot be undone or overwriting their own files, or a choice of personal preference with real stakes that cannot be tried in a draft first; everything else it decides and disposes of with no `stimulate_chat` question and no `choices`. *One inbox, one entity*: `Now.inbox` is the one list and count of what waits. With chat in front it no longer holds a task's raw note (`InboxItem::Blocked` and `Stuck` are listed only where no chat model is set) and holds `InboxItem::Decision` (`decision:<turn_id>`) for each told `principalStimulus` turn with `choices` or `ask_user` among the turns the page is sent, until any later turn holds the user's words or files, or the key is acknowledged. The page's Live view has no box for what waits (`NeedsYou.tsx` is gone): a decision is its own turn's bubble, marked `待你处理` with a quiet `忽略` while it is in the inbox, and approvals, join requests, alerts (and tasks without chat) are entities of Lucia's at the conversation's tail with their controls in place, each with an id of its own (`needAnchor`) that deep links and the top bar's capsule lead to, one after the other; what the page knows is settled goes at once (`settledNeeds`). NyPi.app's menu-bar count is the inbox's length, and a decision gets no banner beside its reply's | Principles A1, A5, B1, B3, B4, and B6, and the user's own diagnosis. A person never runs out of goals to move, so a chief of staff that stops because a list ran out, or because every open item waits on an answer, has stopped doing the job: the rest after a quiet review and the prompts' `NOTHING` for "every goal waits on the user" together made days in which nothing moved exactly when there was room to get ahead. A day's limit stops work on the day there is most of it and hides behind a number nobody chose; the clocks already bound a day to what ten minutes apart allows, and the switch is the user's. In use, a worker in a temporary worktree met uncommitted work of a refactor in the user's checkout, reported `Blocked` with "the user must decide", and the Principal passed it on as three choices: a question that was never the user's, asked because nobody had judged it. On the board the same thing then stood twice or three times (the task's raw note in a box of its own, the Principal's question as a bubble, the cards beneath it), with a count that followed the box and not the conversation, and answering in the conversation cleared nothing in the box. One list and one drawing of each item makes the count true and an answer final wherever it is given | A lower limit or a limit as a setting (a number the user must choose and understand, D145, and still a stop on the busiest day); keeping the rest and widening what ends it (code would still decide that nothing is worth doing, which is the model's call); a nudge in code when a review answers `NOTHING`, or a filter that drops a question asked after a `Blocked` report (rules of the "after N do X" kind, D78: code cannot tell a boundary from friction); keeping a blocked task in the inbox with chat in front, marked as the Principal's to decide (the note is a worker's words before any review, and it would be a second place for one question); a store or an `answered` record of decisions written by the page (the board reads what the planes keep, D86, and the user's words are the record, D144); keeping the box and linking each card to its bubble (two things to answer for one question); a banner of NyPi.app's for a decision (its reply has one). Revisit when daily use shows the reviews' cost needs a bound (then the clocks' constants, not a hidden count), when the terminal or Telegram should show what waits as the board does, or when a hub without chat should have decisions of its own |
| D147 | The board sends only what is read (§4.10, §4.12). A field, a type, or an endpoint of the board's API is there for a reader, the page or NyPi.app, and goes with its last one. *Removed, read by neither*: the home screen's day strip, next firings, and newest notes; chat's card but for whether chat is in use and its flight; `/api/principal` with its list of every activation, and the `/api/system` name for `/api/topology`; and single fields of the Brain summary, a day of telemetry, a goal's card, a process (with the report of a session's id that fed it), a stimulus, and a task's page. What one view shows, that view reads: the Vault opens the note changed last from its own list, whose bound of 200 notes a folder now keeps the newest. *The home screen's look* is still every two seconds while a stream follows it, and no longer goes over the day's audit records each time: the alerts are taken from the audit log as its lines are read and kept in the board's `ReadCache`, so a look at a log nothing was appended to reads none of it, and a new alert is in the next look. *The System map* counts chat's day from the turns, says that an approval waits without a count of its own (the inbox's is the one count, D146), and its test no longer holds every file of the core crate to a list: a module's source must exist and a connection must join two modules, as before. *The page* drops its branches for a board of another version (it ships inside the binary that serves it), and a component, an alias, and a font package nothing used | Principle A1, and the audit of the whole repository after D146. The home screen is made again for every open page every two seconds, and each time it went over the whole day's audit records for alerts that had not changed and worked out figures no view drew. A field nobody reads is still computed, scrubbed, sent, kept in the contract's fixture, and carried through every later change, and it reads as a promise that somebody depends on it. The map's test failed for every new file of the core, and the list that quieted it had grown to 36 names, three of files no longer there, and said nothing about the map | Keeping unread fields for a reader that may come (it can ask for the field when it exists; until then every look and every change pays for it); a copy of the day's alerts keyed by the files' stamps (a pass over the day's records at every append, where taking them as the lines are read adds nothing to the read); a slower look, or change notices in its place (a question of its own: the look stays at two seconds here); making the wire's strings enums in the same change (the next stage); retiring the System map or `/api/chat` (both have readers). Revisit when a client needs one of the removed figures (add it with its reader, and off the home screen unless it must be live), or when the two-second look gives way to change notices |
| D148 | The wire carries facts, the page carries words (§4.10, §4.12). *Typed on the wire* (`nypi-board-proto`, rendered by `ts-rs`): the plane; a flight's step as the `Step` a process has (`flight::step_of` gives a `FlightStep` and an ended flight is `Step::Idle`, where the board sent `Reading <tool>` and the sentinel `"idle"`); how a task stands and how a run ended; a trace's origin and status and a span's kind; an activation's kind, state, and priority and a turn's origin; a schedule's trigger in its parts and its action; and the other tags the same views drew as they came (a tool call's status, an outbox notice's, a raw event's kind, a goal's term, a Briefing Pack item's kind, a specialist's, an approval's decision beside what was said, why a coding agent cannot run). The JSON tags are the ones already stored and linked to (`P2 Idle`, `idle`, `dmn`); a set read from old logs ends in a catch-all, a set the board works out is closed, and a filter in an address that names no tag matches nothing. *One vocabulary on the page* (`lib/words.ts`): tables keyed by those unions, each naming every tag, replace `STATUS_LABEL`, the two tables of a trace's origin, the activation kinds, the turn titles, the mention menu's states, and the regex that read a step back out of a sentence; `interrupted`, `planned`, and `taskSettledBatch` have words, and a schedule's row is drawn from its trigger's parts (a command holding a backtick shows whole). One noun for one thing: an approval is 审批, an alert 警报, the review 全局履职复盘 wherever it is named. *Cut once, in Rust*: a task's note without the status word its standing already says (`status::note_text`) and a brief without the agent's standing first paragraph (`ledger::own_brief`), which the page cut by regex. *Settings*: a model's card is worded by its slot (Chat, Principal, and Worker for the planes; the rest by what they do, in the page's language); `ModelSetting` loses `title`, `about`, and its fallback sentence and carries the slot it falls back to and `appliesFrom`, which the save's toast reads (the board's unused sentence for it is gone); `MODEL_SLOTS` keeps its English for `inspect_system`; a prompt is titled by its file, with its description as a technical line; and the notice that Chat has no model links to the Chat card (`/settings#model-chat`) | Principles A1 and A2, and the audit of the whole repository after D146. One fact had two representations joined by wording: a new state compiled everywhere and showed as its raw tag (`interrupted`, `planned`, `taskSettledBatch`), a reworded sentence would break a regex in silence, chat's and the Principal's flights could not say what a worker's card could, and from when a model change holds was worded three ways, the one shown wrong for most slots. The Settings cards read half in each language ("与 the Work model 相同") under names the rest of the page does not use, and the notice that Chat has no model pointed at a card titled "Conversation" | Translating on the board (a second vocabulary in Rust for one client, and NyPi.app and the terminal would read sentences as data); sending a tag and its label together (the label is then the page's copy kept in Rust, and a field with no reader of its own, D147); string-keyed tables that fall back to the raw tag (what let three tags show raw); closing the sets read from logs (one old line of an unknown kind would fail a whole read); renaming the stored tags to match the words (`P2 Idle`, `idle`, and `dmn` are in logs and addresses; the review's names in code are a later decision); rewording the board's composed sentences in the same change (a span's label, a raw event's line, a topic, and an action's answer need their parts on the wire first) |
| D149 | One Global Duty Review: one opening, one implementation, one name (§4.2.3, §4.2.6, §4.2.7, §4.6, §4.10). *One opening, put together when the review starts*: the radar is every activation's and is unchanged; the review's own material is the briefing pack's `Idle` arm alone, as typed items the board's Briefing view draws (`tasks`, the tasks not at work now; `memory`, the commitments, events, and decisions, none sensitive; `inbox`; `upkeep`, the `idle-notes` prompt with what was put away and the lessons; `reviews`, the time, the day's count, the last outcome, and the last thing the user was told). `dmn::state_digest` and `review_digest`, `campaign::goal_digest`, and the pack's search of the digest's prose for "(the urgent clock)" are gone. `Trigger::Idle.digest` holds only the words handed in with a review asked for by hand (an older story, where it held state, still reads), and `principal-idle` keeps `{{why}}` and `{{digest}}`, so a user's version of it still validates. The vault's upkeep (`consolidate`) runs as a review starts (`Runner::upkeep`), never for one let go or still waiting. A scripted review over a home with three goals, two schedules, an inbox, and settled tasks opens with 7,120 bytes where it took 8,307, 1,964 of them state where 3,150 were, each goal, near schedule, and inbox note once where they stood three or four, two, and two times (`tests/global_review.rs` holds it). *One implementation*: a review is the Principal's alone. The worker's variant is deleted (`run`, `record`, `use_own_model`, `build_prompt*`, `read_answer`, the `NOTHING` it parsed, the `idle` prompt, `SlotId::Idle` with its Settings card and `ModelSlot::Idle`, `GlobalReviewSettings.model`, and the System map's link from the review to the worker); with no Principal to ask, `nypi review run` and `nypi goals review` say that a review runs on the Principal and what would give one, a chat model first. *One name*: `nypi review` and `nypi review run` (`dmn` a hidden alias, and `OLDER_NAMES` where the hub first judges a carried command); `review_log.rs` for the pass log and the upkeep; 全局履职复盘 on Brain's tab (`?tab=review`, with `?tab=dmn` led there) as on the Settings card, a trace's origin, and an activation's kind; `/api/brain/review` (`ReviewView`), a pass's reason and outcome typed (`ReviewWhy`, `ReviewOutcome`) and worded in `lib/words.ts`, where `lib/review.ts` kept string-keyed tables of its own; the activation's topic "Global Duty Review (…)"; and the command line's help says hub where it said daemon. *Kept as stored*: `dmn/passes.jsonl` with every older kind and reason, the kind `idle`, the priority `P2 Idle`, the origin `dmn` in the protocol, the ledger, and the traces, `PulseSource::Dmn`, and a settings file that names `globalReview.model` or `dmn.model` (parsed, ignored, left in the file) | Principles A2 and B4, and the audit of the whole repository after D146. The most frequent activation, never cached and since D146 never held back, paid for each goal three or four times at every start. The digest was built when a review was asked for, so one let go as a second still moved the vault's folders. D145 and D146 each had to write the same rule into two prompts. The worker's variant had none of the task pool's tools (`task_status`, `steer_task`, `start_task`), so under the first duty's name it could only redo what had stalled, never look at or steer the tasks at work; and it wrote the same log by other rules (cache reads counted among its tokens, its outcome read from a `NOTHING` it parsed). And one thing went by several names where the user met it (全局履职复盘, 履职复盘, 手动复盘, "Global review", `nypi dmn`, `?tab=dmn`), the oldest of them a metaphor | Keeping the worker's variant for a home with no chat model (a second product behind one command, which D145 called a mode with nobody to decide); running a review asked for by hand on a Principal made in the command's own process (a second Principal of the home, and another way unasked work starts); renaming what is stored (`dmn/passes.jsonl`, the origin `dmn`, the kind `idle`: logs, ledgers, and addresses hold them); keeping `nypi dmn` and `/api/brain/dmn` as the names, as D145 did (the alias keeps scripts working, and the page ships inside the binary that serves it, D147); keeping the far schedules, each goal's last task, and the hints about missing project folders in the opening (the radar and the `schedule` and `goals` tools hold what a review uses); a limit in code on the opening's size (a test holds the saving). Revisit when a review needs something neither the radar nor the pack holds (add one item to the `Idle` arm), or when reviewing without chat in front is wanted (a decision of its own) |
| D150 | In core, facts stay typed and nothing is kept that nothing writes (§3.5, §3.8, §4.2.2, §4.2.3, §4.4, §4.5, §4.6, §4.10). *Facts in place of matched words*: a settlement's kind beside its words (`Settled::status_kind`, `statusKind` in a story; a story written before reads the first word), so `done()`, a direct delivery, and batching no longer look for `Done`; what a call made in its result's `details` (`schedule`, `goal`, `task`), read by the Principal's attribution and, on the story's `toolResult`, by the board, where three `strip_prefix` rules stood (an older story's `Started task …` is read in one place, `ActivationEvent::read_older`); a read that ran over and one that would need approval as facts (`ToolOutput::timed_out`, `inspector::Unasked`); whether the pool holds a task as an answer of its own (`TaskPool::doing`, where `inspect_task` looked for `No task` at the head of the pool's sentence), and the kind a ledger note begins with read in `status.rs` (`StatusKind::leading`, where the watchdog matched `Continuing`); and a harness note in chat's history told by a line the harness writes, `[internal note: not the user speaking]`, never by the first line of `chat-stimulus`, which the user may edit (an older history has the line put on its notes as it is read). *One rule for a waiting task*: it waits on schedules; one fired, it continued; none pending, it is abandoned. `Awaited`, `WaitToken`, `WaitPredicate`, `Wake`, `Waited`, `of_wakes`, `tokens`, `judge`, the watchdog's second rule, the resolver's arms, and the delegation notes are gone; an older line's `on` is not read; `TaskNode.waits` carries the schedule ids and the page words them (`waitsOn`). *One way to write*: `atomic::replace_with_history` for `goals.md` and `self.md` (the file's write lock, a draft and a rename, 0600, the history's names and header as they were), in place of three copies of the version code and two writes with no lock and no draft; `jsonl::append_unsynced` for the audit log, in place of its own lock table and a file opened by hand. *Typed where the hub answers*: `Taken` for a prompt's response data, made by all eight answers, and an activation's end made from the decision field by field (`activation_finished`). *Deleted, having no writer or no caller*: `audit_log::load` and `AuditTail` (and `Position::at`, theirs alone); the forms of `TaskBrief::for_worker` and `status::continue_nudge` that read no `PromptBook`, `STATUS_NUDGE`, and `goals::REVIEW_PROMPT`; `Specialist::native` and the `Result` of `native_options` (a profile of the retired kind never loads); `build_system_prompt`, `bubblewrap_args`, `thinking::observer_prompt`, `create_command_tools`, `Link::refocus`, `Inspector::approval_timeout`, `Place::device_name_at`, `FlightTracker::meta_mut`, `StatusKind::needs_user`, the trace `Store`'s `time_of`, and `Identity::public_key_info`; and the Fabric's own reading of a call's `device`, which is `Place::device_named` now (D133) | Principles A2 and B6, and the audit of the whole repository after D146. Rewording a prompt or a reply changed behaviour with no compile error: an edited first line of `chat-stimulus` handed the Principal its own note back as the user's words, and a reworded status or reply would have changed what is delivered unreviewed and which goal a schedule serves. Five sites in three crates kept a wait graph in step for cases nothing produced. `goals.md`, which every review and pack reads, was rewritten with no lock, no draft, and default permissions, so two writers could lose a goal, and the busiest log skipped the rules every other log keeps. A decision that did not read back was dropped without a word, and with it the record an exchange ends on | A typed command enum for the hub, or any change to the pulse bus (a follow-up of their own; here only what the hub writes is typed); a flag on `nypi_ai::UserMessage` for a harness note (the message types are Pi's, and it would be a field for one reader); a literal `From<Decision>` for `ActivationFinished` (neither type is the hub's, so Rust refuses it there: a function in `shell/records.rs` does it); mirroring the journal's entry field by field in `nypi-hub-proto` (the rest of the entry goes along as it is kept, so a new field needs no second edit); rewriting stored lines (older `Waiting` lines, stories, and histories read as they are); syncing the audit log (D120 measured what a sync costs). Revisit when a task must wait on something that is no schedule (a typed wait and its writer, in one change), or when a reader needs more of an older story than the task a call started. One match of the kind is left, on a thread with no chat (roadmap open item 10): `records::said` tells a harness nudge from somebody's words by the `[NyPi harness]` its prompts open with |
