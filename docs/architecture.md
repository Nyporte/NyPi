# NyPi Architecture

This document describes NyPi as it is built today: the crates, the kernel ported from Pi, and the hub with its three
planes. Every design traces to [principles.md](principles.md); what is planned is in [roadmap.md](roadmap.md), and
how each part came to be is in the decision log, [decisions.md](decisions.md). The multi-device design has its own
document, [devices.md](devices.md), and so does the board, [board.md](board.md). Upstream background is in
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
  docs/                   this documentation (normative); decisions.md is the decision log, docs/plans/ holds the
                          completed stage plans
  scripts/                `check.sh` (every check, which the git hook and CI call; decision D151), the model catalog
                          generator, board build, icon set, the macOS app's build, git hooks
../Pi/                    sibling checkout of upstream Pi (TypeScript): a read-only reference, not built (D18)
```

**Layering.** `nypi-ai` <- `nypi-agent` <- `nypi-vault` <- `nypi-core` <- `nypi-hub` <- `nypi-board` <- `nypi-cli`. A
crate never depends on one to its right. `nypi-mesh` (decision D130) sits beside `nypi-core`, below the hub: it
depends only on `nypi-vault` and `nypi-node` (with `nypi-node-proto`), never on `nypi-ai`, `nypi-agent`, `nypi-core`,
`nypi-hub-proto`, or anything above, and `nypi-hub`, `nypi-board`, and `nypi-cli` stand on it. What it uses of the
settings `nypi-core` reads is handed to it by the hub, in one place (`nypi_hub::mesh`: `MeshSettings` with the entry,
the env files, and the wait before a forced takeover; `RelayConfig` for the relay). `nypi-eval` sits beside `nypi-hub`: it depends on `nypi-core` and below, and
only `nypi-cli` depends on it. `nypi-board` (decision D122) depends on `nypi-hub` and below and on `nypi-board-proto`;
what only the program knows (the page's files, embedded by `nypi-cli/build.rs`) it is handed as a `Host`. The hub
serves the board in its own process (decision D127) without depending on it: `nypi-hub`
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
| `nypi-core/src/runtime/` | The `Runtime` every run goes through: `mod.rs` (the type, its options, its `Driver`, the run under way and what a run changes for its own sake, the folder's configuration), `active.rs` (the run under way as a guard, decision D134), `assembly.rs` (how one is put together, decision D124: the harness every runtime stands on, then NyPi's own model or an ACP agent fitted on it, `Engine`), `beside.rs` (what a runtime made beside another shares with it, and a specialist's profile put on it, decision D156), `preparation.rs` (the prompt's sources, the transcript's system message, the hook that prepares each turn), `compactor.rs` (compaction), `run.rs` (a prompt and its `RunRequest` become a run), `tasks.rs` (the ledger side, resuming, installing an ACP agent), `sessions.rs`, `controls.rs` (model and settings), `mcp.rs` |
| `nypi-core/src/config.rs`, `config/` | The settings (decision D136): `config.rs` (`Settings`, its loading, models and keys), `surfaces.rs` (the sections of the parts around a run: notices, channels, the hub, the relay, the board, updates), `project.rs` (what a trusted folder may set, here and on another device), `read.rs` (what a file that does not read means, `SettingsError`, and `KeptSettings`, the one keep-going read, decision D156), `tests.rs`; how an embedding source is made from its setting is `embedding.rs`'s |
| `nypi-core/src/inspector/` | The Inspector (§3.5, decision D124): `mod.rs` (the facade and the one gate every call passes), `audit.rs` (the audit log's writer), `alerts.rs` (alerts and the newest kept), `judge.rs` (where a call is judged: the runtime's own place or the target it is routed to), `shell.rs` (what a shell command would run, decision D134), `guard.rs` (what never runs), `policy.rs` (what needs a yes, and whose), `approval.rs` (the reviewer and the user's question) |
| `nypi-core/src/mcp/` | MCP servers (decision D134): `mod.rs` (the client, its requests and lists), `transport.rs` (stdio, Streamable HTTP, legacy HTTP+SSE), `tools.rs` (a server's tools as NyPi's), `tests.rs` |
| `nypi-core/src/acp_worker/` | A coding agent as a task's driver (§4.2.4, decision D134): `mod.rs` (the session and its prompts), `translate.rs` (updates become the loop's events and messages; no waiting in it), `mcp_call.rs` (how an agent names a call of an MCP tool, eagerly or through agy's lazy `call_mcp_tool`, for the Principal, the fabric, and the Inspector; decision D140), `launch.rs` (how one is started), `check.rs` (`nypi acp check`) |
| `nypi-core/src/chat/` | Chat (§4.2.2, decision D124): `mod.rs` (the handle and the loop that orders what comes in), `turn.rs` (the first reply, the lookup, a stimulus), `marker.rs` (the handoff markers and their streaming filter), `history.rs` (chat's own history, the line a harness note opens with, and the conversation handed up), `log.rs` (`chat/turns.jsonl`), `render.rs` (the system prompt, `<runtime_status>`, a stimulus as chat is told it), `state.rs` (what chat is doing, one state behind one lock, decision D129) |
| `nypi-core/src/principal/` | The Principal (§4.2.3): `mod.rs` (triggers, priorities, the handle), `runner.rs` (the queue, suspension, the four rings, dispositions), `acp.rs` (its turns in a coding agent: the warm program, a session for each activation, the MCP bridge to its tools; decision D137), `harness.rs` (native call reports and scoped permissions), `fallback.rs` (what each activation runs on, the cooldown, the handover to NyPi's own loop), `tools.rs` (`stimulate_chat` and `ask_chairman`, the pool's tools, `conclude_activation`, `inspect_task_evidence`), `journal.rs` (the decision journal, activation stories, the status file) |
| `nypi-core/src/read_model/` | The read model (decision D121, §4.12): `cache.rs` (`ReadCache`, what is kept between reads, owned by the reader: each audit file read once for every reader, the kept scans, the views), `audit.rs` (the audit log told apart by raw text; the scan of the workers' calls and the harness's notes, kept as records come in, `Scanner`, decision D157), `usage.rs` (tokens as billed, the one cache hit rate), `economics.rs` (what each plane spent, and health), `activations.rs` (the Principal's activations as the board and the economics read them, decision D135), `traces.rs` (the causal graph across the planes), `story.rs` (a worker's task as steps, decision D135), `pulses.rs` (the chain behind a pulse) |
| `nypi-core/src/tools/` | The device tools (`read`, `write`, `edit`, `bash`, `grep`, `find`, `ls`), command tools, `http_request`, and Lucia's own tools (`memory`, `goals`, `schedule`, `self_prompt`, the six `vault_*` tools in `vault.rs`, `asset_manage` in `assets.rs`) |
| `nypi-vault/src/` | What NyPi keeps (§4.4, decision D126): `jsonl.rs` (the logs, their folds, `Position`, the per-file write locks), `atomic.rs` (whole-file writes, and a text replaced with the version before it kept), `shared.rs` (`SharedByKey`), `ranking.rs` (the one blend of words and meaning), `embed.rs` (the `Embed` trait and memory's calibration), `episodic.rs`, `vault.rs`, `index.rs`, `store.rs` (`VaultStore`), `assets.rs`, `secrets.rs`; and beneath every process (decision D130) `home.rs` (`Paths`, `real_path`, `lexical_path`), `process_status.rs` (the run files, `process_alive`), `round_lock.rs` |
| `nypi-ai/src/providers/` | One adapter per wire, each keeping only what its wire says differently; `common.rs` is what they share (reading an event stream, failing a reply, safe tool ids, the temperature rule; decision D126) |
| `nypi-core/prompts/` | Every built-in prompt as `<name>.md` (`chat.md`, `principal.md`, `worker.md`, rules, framing, passes, nudges; all registered in `prompt_book.rs`, decision D108) |
| `nypi-hub/src/shell/` | The protocol shell every thread speaks (decision D123): `mod.rs` (the one loop: typed commands, responses, approvals, alerts and hints, drafts, join answers, slash commands' outcome, the queue of sourced prompts; the `Planes` trait), `records.rs` (the records built from the runtime's values), `three_planes.rs` (chat, the Principal, and the workers: every conversation, decision D152), `worker_only.rs` (the worker alone: the RPC mode and a job's thread); `rpc.rs` is its stdio |
| `nypi-hub/src/daemon/` | `mod.rs` (the socket, the process, the hub's service and what stops with it), `network.rs` (how machines and browsers reach the hub: the direct listeners and addresses, mDNS, the entry, browsers' requests; one task the service drops, decision D130), `primary.rs` (the one conversation), `threads.rs`, `pump.rs`, `hosted.rs` (the hub a terminal holds, decision D153), `remote.rs` (what a machine's link may do), `door.rs` (how many unrecognized connections are served at once, decision D134), `entry.rs` (the hub at the relay), `handover.rs` (a move), `peer.rs`, `heartbeat.rs`; the tests in `tests.rs`, `network_tests.rs`, `handover_tests.rs` |
| `nypi-hub/src/nodes/` | The register of nodes (§4.9, decision D130): `mod.rs` (what is known of each device, which link each is on, `DeviceLookup`), `link.rs` (one node's link from its hello to its end, the node socket), `routing.rs` (calls, cancels, questions, and updates over the device's current link; a device by its name), `acp.rs` (ACP sessions and their Fabric requests), `tests/` |
| `nypi-node/src/` | The node (§4.9): `lib.rs`, `link.rs`, `journal.rs`, `frame.rs` (what it says, kept to a line), `lines.rs` (the one bounded line reader, decision D134), `accept.rs` (taking connections past a passing error), `harness.rs`, `fabric_mcp.rs`, `identity.rs` |
| `nypi-mesh/src/` | The mesh (§4.9, decision D130): `instance.rs` (what this machine is), `pairing.rs` (the register of peers, joining, links), `reach.rs` (how a node picks its way to the hub), `direct.rs` (the hub's direct addresses, port mapping), `epoch.rs` (proof of the hub's epoch, decision D133), `mdns.rs`, `ws.rs` (WebSocket), `relay.rs` (`nypi relay run`), `state.rs` and `standby.rs` (the hub's state, copied and moved), `owner_socket.rs` (the owner-only sockets in `run/`), `settings.rs` (`MeshSettings`); `nypi-hub/src/mesh.rs` hands it what it uses of the settings |
| `nypi-hub/src/channels/` | The `Channel` trait (`mod.rs`), Telegram (`telegram/mod.rs`, `telegram/api.rs`), and the inbound webhook (`webhook.rs`) |
| `nypi-board/src/` | The board service (decision D122): `lib.rs` (the service, `Host`; `host` and `Hosted`, the board inside the hub on a runtime of its own, decision D127; `run`, the board on its own with no hub; the home screen and what wakes it; `stamps`, the board's one look at a file's state, decision D157), `hub.rs` (the live picture, from the desk's reports), `web.rs` (the API and the live stream), `feed.rs` (the traces that changed), `planes.rs` (chat, the Principal, the vault), `records.rs` (the inbox, the task tree, devices, raw events), `story.rs` (a task's page), `traces.rs` (a trace's spans), `telemetry.rs`, `brain.rs`, `settings.rs`, `failure.rs` (why a read gave nothing, as its status), `public.rs` (browsers through the entry); `fixture.rs` is the tests' |
| `nypi-core/src/` (board) | `board_link.rs` (the home's `Desk` and each runtime's `BoardLink`, `PlaneReporter`, `RunControl`, `committed`; decision D127), `flight.rs` (`FlightTracker`, the one reading of what a turn, an activation, or a task's run wrote, with its `FlightMeta`) |
| `nypi-cli/src/` | The program (decision D136): `main.rs` (the process starts and ends), `cli.rs` (what it takes), `dispatch.rs` (where a run goes: the home's one hub, one this terminal holds, or a runtime of its own), `admin.rs` (the hub's commands, here and for a personal machine), `supervisor.rs` (the services it keeps, as one `Managed` each) with `supervisor/service_manager.rs` (the LaunchAgent, the systemd unit, the links), `conversation.rs` and `client.rs` (the terminals' side of a thread) |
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
  A session saves the selected model and its changed level together before the runtime adopts the model,
  its credential and its level. A refused model or thinking command can be retried (D191). A known work
  model or level selected through settings stays pending when the session rejects it. The native run ends
  before sending its prompt, and the next run retries the selection. An ACP harness uses its own model (D193).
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
- **A settings file that does not read** (decision D156, `config/read.rs`) means one thing everywhere. Only a file
  that is not there is the defaults; `Settings::load` fails on one that is there and cannot be read (permissions, a
  folder, text that is not UTF-8 is not JSON either), is not JSON (with its line and column), or holds what is no
  setting (naming the section when one alone does not read), as a typed `SettingsError` whose words name no path and
  no value, so the board shows them as they are. A command at the terminal says it and stops; what must go on reads
  through `KeptSettings::now`, the one keep-going rule: it says why once for each new reason (the log, the terminal's
  stderr) and goes on with the last settings that read, the defaults where none has. A long-running holder keeps one
  for as long as it runs: the supervisor (whose rounds then also post a warning notice on the channels of the last
  good read, and whose roll-back of a failed update reads one and cannot fail), the hub's scheduler, jobs, and entry,
  and a node's links to the hub; the planes keep theirs in `LiveSettings`, which reads again only when a file changed
  and keeps the last good read meanwhile, and a runtime whose folder's files stop reading keeps what it has and raises
  a warning. Settings about safety stay read once, by what reads them once. NyPi writes the user's file in one way,
  `Settings::save_global` (a key, the rest kept, under the file's lock, refusing a file that is not JSON and telling
  what waits on the settings in this process at once); the board checks first that the file reads as settings.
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
  reviewer's limits, `tasks.agy`, `tasks.codex`, `tasks.acpAgents`, `tasks.fabric`, who runs the Principal and what happens when that
  fails (`principal.runnerOrder`, `principal.runnerModels`, `principal.runnerThinking`, `tasks.runnerOrder`, the legacy
  runner settings, and cooldown; decisions D137, D219), the Global Duty Review's switch (`globalReview`, decision D145), and the rest), and a test keeps the two apart.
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
The read model (`read_model/`, §4.12) reads it for `nypi trace`, `inspect_system`, and the board, without touching it.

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
`nypi devices`, `nypi send`, `nypi attach`, `nypi secrets`, `nypi pair`, `nypi update`), whatever path
`nypi` is run by and whatever global flags come before the subcommand (`~/.nypi/bin/nypi --mode text update`,
decision D99). A block is an error result the model reads
and an `Alert` the user sees (principle A3). An alert is recorded in the audit log, then delivered to the front end,
and the board of the process is told (`CommittedLog::Alert`, decision D157), so its inbox shows it at once.

The guard and the policy read a command one way (decision D134, `inspector/shell.rs`): `shell::read` splits it as a
shell would (quotes, newlines, pipelines, subshells, `$(...)`, backticks, here-documents, wrappers such as `sudo` and
`env`, `sh -c`, git's own options and aliases) into the programs it runs, and the rules about deleting the root,
powering off, `nypi`'s own commands, and the policy's built-in risks judge those, not the text. So `/usr/bin/git -C x
push` is a push, `x=$(reboot)` powers off, and a commit message about either is neither. A command that nests too
deeply to be read is refused. It is a check of what is said plainly: a variable, or a file written first, still gets
past it, and the sandbox is what keeps files. Without a sandbox, `.nypi` and key files are found in any letter case and
through quotes. The guard distinguishes output targets, input operands and literal data. Redirecting to the null device or duplicating a descriptor does not change a file.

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
  closes it everywhere (`Approval::Closed`, `approval_resolved`). The shell and pump retain the id until that close.
  Terminals release their answer prompt on submission, then show the id and final verdict once. Telegram replies to
  the chat that answered with the Inspector’s stable reference and the final verdict. If its record stream falls behind,
  it reports a missed verdict for an answered question that has closed. Other tasks settling leave pending approvals
  available (D125, D183).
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

**Continuing needs a way back** (decisions D59, D160). A worker's successful `schedule add` result names the schedule
in `ToolOutput.details`. Its `toolFinished` ledger event records that id and the task round. A resume keeps these ids
and a send-back starts with its own empty set. On `Continuing`, the worker records `Waiting` with its prompt schedules
that can still fire, have an outstanding occurrence, or have already handed off work. Otherwise the runtime tells the agent its turn is over
(`status::continue_nudge`): finish now, set a schedule, or say Done, Blocked, or Failed. After `maxContinuations` (3)
such promises the run becomes a synthesized `Blocked` with an alert. At zero the runtime keeps an unsupported
`Continuing` as a running task subject to the ordinary stall check.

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
  the settings, skills, and specialists of the hub's own folder (a hub a terminal holds, opened in that folder, loads
  all of it).
  The user's own `!command` runs in the focus folder, and is refused with the reason when the focus is on a device.

### 3.8 Interfaces

Every way a person talks to Lucia is an **interface** (decisions D66, D67; `nypi-cli/src/client.rs`, `conversation.rs`,
`nypi-hub/src/link.rs`): it holds a `Link`, sends what is typed as commands of the RPC protocol, and draws the
conversation's records. None holds a runtime or drives a run. A home has one hub (decision D153), whoever holds
its socket: the link goes there when a hub runs here (`Link::hub`); to the hub this device is a personal node of,
over the network (`Link::paired`, §4.9); and otherwise the terminal holds the home's hub itself for as long as it is
open (`Link::hosted`, §4.1), on the same socket, so every other interface reaches it as it reaches the daemon. What
every interface needs (asking for approvals and passing them on, stall notices, long-run reports, resuming what was
interrupted) is done once, by the conversation's pump (§4.8).

- **Terminal**: plain `nypi`. Typed lines are messages, which chat answers whatever works (decision D152);
  `/followup` queues one for after the conversation's own run when one is under way, and is a message otherwise;
  Ctrl-C or `/abort` stops what works; a bare `y` or `n` answers a waiting question. Leaving the hub's conversation
  leaves her running; leaving a hub the terminal holds ends it after the last reflections. `nypi attach` is the same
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
  through the board's actions. The app remembers an approval or join banner across launches after macOS accepts it
  or the user has the window in front. A refused submission is eligible on the next inbox snapshot (D204).
  A click opens the page on that item and its words are the page's, in Chinese,
  decision D158); **Telegram** is a channel, not an
  interface (§4.8).

**What runs a runtime of its own**: `--json` and `--mode` other than `text`, `nypi rpc`, and a task resumed by name
that is not the hub's conversation's, all the worker alone (§4.2.7), none of them a conversation. Every conversation
goes through the home's one hub. A model, thinking level, tool set, session (`--session`, `--no-session`), or
`--chat-model` given on the command line chooses the runtime of a hub the terminal holds, and is refused, saying
so, when a hub runs already; `-c` goes on with the hub's conversation, which is the one there is. `--on <device>
--at <folder>` works through a running hub only.

**One command language** (decisions D72, D155). Every command is a `nypi_hub_proto::Command` (`command.rs`), with
Pi's field names and an `id` beside them (`Request`): Pi's `prompt`, `steer`, `follow_up`, `clear_queue`, `abort`,
`abort_retry`, `abort_bash`, `bash`, and `get_state`, NyPi's `approval_response`, `typing`, and `admin` (whose `input`
is a `Hidden`, never shown by `Debug`), and Pi's runtime commands as the line came (`Command::Runtime`), which
`protocol::RuntimeCommand` reads by Pi's names, a value that does not read taken as none so the command says what it
needs. A prompt carries its `focus`, its `attachments`, and, when it is not the user's words, its `source`, `origin`
(`Origin`: `timer`, `inbox`, `dmn` for a review, `goals` for one with the goals first, or a word kept as it came),
`cause`, and `note`. The hub's senders in process (the jobs, the handover, the board's voice, Telegram, the webhook,
the pump's answer for nobody) and the terminals build it typed and hand it over as it is (`Thread::send`,
`Port::send`, `PrimaryStream::say`); a line from the hub's socket, a talk link, or `nypi rpc`'s stdin is read into it
once (`Request::read`), and one that is no command is refused, to whoever sent it only, under its id and type with
what does not read. The daemon looks for its own lines first (`ToHub`) and puts a connection's focus on a prompt or
`bash` that names none (`Command::from_focus`). A sourced prompt's origin is read once, in `protocol::Sourced::handed`,
into what it is to the Principal (`principal::handed::Kind`: a schedule, material, or a review), which decides
whether the Principal takes it and what it wakes with. One protocol shell handles every command
(`nypi-hub/src/shell/`, decision D123), whatever runs behind it: the response envelope (`data` only when there is
some), the approvals waiting on the
user (shown and resolved under the Inspector's id), alerts and memory hints, drafts (`typing`, published as the
thread's front end), what is answered at once whatever runs (join answers, `/abort` and `/stop`, `/task`, and `/quit`,
decision D136), the commands that run beside the loop and what a slash or `!` command came to, what
reflections said, and the queue of prompts that are not the user's words. What differs is behind a `Planes` trait with
two kinds. Every conversation is chat, the Principal, and the workers (`three_planes.rs`, decision D152: nothing
waits, the runtime's commands and `bash` run on the worker once it is idle, each where its sender's focus is). The
worker alone (`worker_only.rs`) is what has no conversation: the RPC mode, which is Pi's protocol, and a job's thread
(§4.7); between runs the runtime is the shell's, a job or the user's `bash` owns it while it runs and hands it back,
and the commands a run cannot take are refused in the run's words. Each says what stopping means to it, what works,
and what a prompt woke, and nothing else of those commands. Every `alert` record is made by `alert_record` and carries `at` (a
reader takes a missing one as empty), and a report held for review is let go at its verdict, whichever it is. One
test sends both kinds the shell's commands and requires the same answers. The runtime's own commands (models, thinking levels,
compaction, the session tree, statistics, export, queue modes) are one `RuntimeCommand::run`. Retry, compaction and
queue controls save the global setting before changing the current runtime and its shared queues (D192). What an interface says
beyond Pi's records is in `nypi-hub-proto` (decision D79): the `attach` line with its `AmbientFocus` (and, since
decision D122, `follows: false` for a connection that only speaks, the board's: it gets no records and no approvals
back and is not counted as somebody reading), a `focus` line that changes it, the greeting `daemon_hello` (agent, model, focus, session, busy, clients, open tasks as
`TaskSummary`), and the records a module adds (`"module": "chat"` or `"worker"`, `chat_settled`, `task_started`,
`user_said`, `task_reviewed`, `activation_queued`). Each greeting reads the next native work model, thinking level
and key presence from the runtime's selection plus its as-yet unapplied settings edits. Chat follows its turn's
slot and retains its last observed model for an unknown reference. Greeting a connection does not consume a
pending edit or wait for a task to finish (D190).

**Typed records** (decision D128). Every record the hub sends is a `nypi_hub_proto::Record`: the protocol's own
(`FromHub`: the greeting `daemon_hello` as `Hello`, `hub_refused` (an older hub's `daemon_refused` still reads),
`daemon_lagged`, `focused`, `admin_result`, `response` in Pi's envelope with `data` only when there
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
types, says a connection's lines as `ToHub`, and writes each command once from its `Request`. Nothing is turned into
JSON and read back on the way (decisions D150, D155): a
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
an answer under way shares its trace. There is no second rule (decision D152): an exchange begins only when a
response names a trace, which chat does for whatever it takes, so nothing is told by the order records come in, and a
hub of before D136, which names none, is not followed. Records missed (`daemon_lagged`) give up what was followed
rather than wait for what may have come. The pool's tasks at work are its lanes, in the greeting (`Hello::lanes`) and
from their records; `Hello::busy` is the conversation's own run or any of them. The conversation's own run (a task of
its session's that is resumed, a prompt nobody typed that the Principal does not decide) is the task whose records
name no lane, and the tracker says whether one is under way (`own_run`), from the greeting on (`busy` with no lane at
work): nothing keeps a flag for it beside the tracker.

**One wording of what a record says** (decision D155, `nypi-hub/src/records.rs`). `said_of` words a record once, for
the line-based terminal, `nypi send`, the full-screen UI, and Telegram: a tool step, an approval or join request, an
alert, a retry, a summary of older context, a reflection, a prompt nobody typed (by its `Origin`), records lost to a
slow reader, a task's start and a pool task's end, a review that sent a report back, a reply set aside, chat's
failure, and a refused or queued prompt. It is a `Wording`: a `Tone` (a step, an aside, something that asks the
user, a warning, a failure) and the words with no brackets and a small first letter; `settled_note` is the same for a
run's error or derived status, and `Observed::notes` for what one interface saw (a displayed approval's final verdict, a join
request gone). Each front end adds only its frame: the terminal brackets and colours it, `nypi send` marks a step
with `·` and brackets the rest, the full-screen UI and Telegram write it as a sentence. A reply, a run's report, and
the terminal's own frame of a run's end are drawn by each front end as it likes.

**One conversation state for both terminals** (decision D128, `nypi-cli/src/conversation.rs`). The line-based
terminal and the full-screen UI read the records through one `Conversation`: what was asked here and what the pool
works on (an `ExchangeTracker`), the conversation's own run, the
questions waiting here, whose words a record carries (one's own and a prompt nobody typed are not shown again), and
what a typed line asks (`typed`: `/approve [id]`, `/deny [id] [reason]`, `/abort`, `/followup`, `/admit`, `/refuse`, and a
bare `y` or `n`; in the full-screen editor any line that is not a command answers the question that waits). Join
requests are shown as they come (`join_request`) and their end said (`join_resolved`); `/admit` or `/refuse` with no
code answers the oldest one waiting (decision D132). A displayed approval id, or a target marked with `#`, must still be waiting. With no target, approval commands use the oldest unanswered question. Telegram and both terminals accept a copied `#id-<Inspector id>` reference (D184, D185). One's own prompts are recognised by their trimmed text, at most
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
it, runs her channels, and tells the user what nobody was there to see. Every conversation is three planes that do
not share a role (decisions D84, D152): chat speaks, the Principal decides, the task pool's workers act. One model is
enough for all three: chat and the Principal run on the model the work runs on until they are given their own.

**One hub per home** (decision D153). The hub is whoever holds `run/hub.sock`, which binds only while no live
listener answers on it (`nypi_mesh::owner_socket`): the daemon, `nypi hub run`, which the supervisor keeps; and where
none runs, a terminal that starts a conversation, for as long as it is open (`daemon::Hosted`). That one is the
daemon's own service (`serve_parts`) on the hub's socket, beating as the daemon does, so other terminals, `nypi send`,
and the hub's commands reach it and the supervisor starts no second hub beside it; it starts no channel automatically, takes no
machine, and hosts no board, and one held for a printed answer (`-p`) runs neither the scheduler nor the watchdog.
Leaving closes its conversation as a terminal's always did and takes the socket and the beat away; with the
supervisor installed, its next round starts the daemon. So the five files the planes keep (chat's turns and
stimuli, the Principal's status, the activations, the decisions) have one writer, and no lock or bridge stands
between two hubs of one home. What is no conversation (`nypi rpc`, `--json`, a task resumed by name that is not the
conversation's) runs the worker alone in its own process and writes none of them.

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

- The hub checks every 30 s. A due observation commits one `fired` event containing its occurrence number, then
  publishes a `triggered` pulse. The schedule id and number identify that firing everywhere. Cancellation before
  this commit prevents it. After the commit it is owed, even if the schedule finishes or later firings come due.
  Each round retries triggered occurrences, including finished one-shots. Only the startup round also offers accepted prompts (D160, D166).
- The Principal durably accepts a prompt when it admits it to its queue. A full queue leaves it owed. The activation
  has id `a-<schedule>-<number>`, including after a restart while queued. The saved activation keeps its admitted prompt and focus. Its start consumes the accepted entry.
  The outbox admits a notice under `n-<schedule>-<number>` before the scheduler acknowledges it. Reoffering that
  occurrence finds the same notice. Delivery attempts to a channel still follow the outbox's retry rules (§4.8).
- A firing written before D160 retains its time, observation and count. It has no acceptance receipt. A finished
  historical firing stays finished, and an active recurring schedule uses the next number on its next firing.
- The agent sets schedules with the `schedule` tool; a command condition passes the guard and approval policy as the
  `bash` call it will become. The tool steers toward the cheapest form (decision D41): text to wait for belongs in a
  command condition that tests for it, and a prompt on a trigger that can fire often gets a note that each firing is
  a model run. A schedule may carry the `goal` it serves (§4.6).
- A fired prompt is a sourced prompt, never the user's words: the conversation takes it as the Principal's `P1`
  activation (§4.2.3), and chat says what comes of it, so no notice says it started (decisions D85, D136, D152). It
  always goes into the hub's conversation, in process (§4.7). The words around it are the prompt `scheduled-task`.

**Round locks** (decision D83, `nypi_vault::round_lock`). One hub runs the rounds, so neither the scheduler nor the
Global Duty Review takes a lock. The watchdog's round still does (`run/watchdog.lock`): the supervisor looks over
the ledger while no hub answers (§4.11), and a hub may start in the middle of that round. A `RoundLock` is a POSIX
record lock (`fcntl`), which belongs to the process and is never inherited by a forked child, with the process noting
its own held locks; a round that finds it taken skips. The register of machines takes one to tidy its requests once.
Never `flock`, which a child forked during a round keeps until it execs.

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
  in one of two roles: the conversation (`Role::Conversation`), or a job nobody is talking to (`Role::Job`, §4.7).
  Every thread runs the protocol shell; behind it the conversation always has the three planes (decision D152), and
  a job the worker alone.
- **What else is going on.** `<active_tasks>` (`active_tasks.rs`) lists, from the ledger, what is worked on besides
  this run (a task beside it, a job a schedule started, a run in another program) with where each works, what it waits
  on, and its workspace, and what ended in the last six hours: eight lines at most.
- **Sourced prompts.** A prompt that is not the user's own words is a `prompt` command with a `source` (a pulse source)
  and an `origin`; one claiming to be the user is refused. It waits behind what runs and never steers the user's run.
- **Resuming.** The conversation resumes, when it opens, the tasks its session's last process left, through the
  worker: its own run, which chat's words do not wait for.

#### 4.2.2 Chat: the only voice

Chat (`chat/`, prompts `prompts/chat.md` and `prompts/chat-lookup.md`) is the only module that speaks to the
user, live and, when nobody is attached, through the outbox and channels. It runs on `chat.model`, and with none
named on the model the work runs on (decision D152: the slot falls back like any other, §3.8; thinking
`chat.thinking`, default off), reads everything, and changes nothing. A `chat.model` the catalog does not know is
said once, in chat's first reply, and chat runs on the work's model meanwhile.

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
- **The user comes first** (D82, D162). Chat assigns a trace as each input arrives. Consecutive queued inputs
  share it only with the same device, folder and decision target and at most eight attachments in total.
  A reply that asks the Principal to act on a decision uses an activation id derived from the decision turn (D172).
  The journal accepts the first submitting trace. A retry on that trace recovers its receipt, and a later answer
  from another trace receives a handoff error. A stopped turn, an unfinished lookup or an unsuccessful handoff
  leaves the question open (D174). A completed lookup records the addressed answer with its parent turn. The page
  uses the handoff receipt when reporting whether the Principal took the request.
  The turn log also recognizes receipts from older hubs, including
  handoffs made during a lookup. Ordinary messages continue to start independent work.
  Compatible words may steer an answer already in flight. Files arriving during an answer wait for the next
  turn, as do messages addressed elsewhere. A late steering message keeps its destination (D131). An abort of the first reply or of a stimulus being phrased ends that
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
  stopped it. Each queue entry supplies a stable turn id (D171). On restart a recorded reply is replayed without a
  model call or a second turn. An answered or withdrawn decision settles quietly. If its turn cannot be recorded,
  a live delivery leaves the message queued for recovery. A
  phrasing that fails or says nothing, and a `SKIP` of what the user has to hear (a question, or an unreviewed task's
  answer), is told in the Principal's own words, as a reply like any other, with a warning when the model failed. One
  that ends with no words settles with an empty reply, so `nypi send` and Telegram do not wait for one that never
  comes. Startup reports a queue it cannot read. An unreadable array stays on disk while new messages can still be
  conveyed in memory. A valid array keeps entries and fields this version does not recognize when another entry is added
  or acknowledged. A thread that ends closes chat (`ChatHandle::close`), which leaves what was not told on disk.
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

- **What it runs on** (D170, `fallback.rs`). `PrincipalSettings::order` snapshots
  `principal.runnerOrder` per activation. It resolves an older single-runner file through
  `principal.runner` and its explicit native fallback flag. Each harness uses its own
  `principal.runnerModels` entry (null selects its default) and its own `principal.runnerThinking` level, or,
  without one, the Principal's slot's level `principal.thinking`, which also serves native (D219).
  An older `acpModel` applies only to that file's runner. A legacy automatic Principal inherits
  `tasks.defaultRunner` (or agy if automatic); changing `tasks.runnerOrder` only changes Worker (D205).
  `principal.model` is NyPi's alone: the model of its own loop, and so of the fallback. A conversation any of whose
  planes is a scripted test model never starts a real agent; a test gives the Principal a connection of its own
  (`RuntimeOptions::principal_acp`).
- **One warm program, a session for each activation** (`acp.rs`). This computer's node starts the agent as it does a
  task's (the agent's own settings, NyPi's sandbox, NyPi's keys taken out), in the activation's local focus folder when it exists, otherwise the hub's working directory.
  The warm program is reused for the same agent and directory. An unresponsive transport is closed and switching to `native` releases it. A process found ended is started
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
- **Native harness tools (D166).** The ACP session also has its configured file, shell, browser, search, plugin,
  MCP and subagent tools. NyPi answers a request for its own listed MCP tool (eager name or lazy wrapper) or a
  read confined to its listed schema files with a one-time approval. Other requests go through
  `Inspector::approve_external` with the activation, session and working folder. Codex app-server MCP tool confirmations carry the server, tool and arguments. The adapter forwards them through this same Inspector route. Each permission and bridge call belongs to an active turn. A completed native action is checked against the Guard with its final arguments.
  A failed declaration alone records an error for the agent to correct. The transcript and activation story show
  native calls as `acp_<tool>` with provider-compatible names for fallback. Bridge calls retain their in-process result and appear once.
  A harness can act before reporting its first tool. NyPi therefore syncs a dispatch record before sending each
  ACP prompt. Recovery treats a crash after that handoff as an uncertain dispatch, even without a tool report.
- **When the agent fails** (D170). An unsuccessful session opening or a turn that can safely
  be handed off advances along the activation's order. A native continuation can read completed
  tool results. A fresh external session cannot replay disposed work. A lost prompt outcome
  is recorded as a failure. An activation whose last call finished it ends. Candidates before
  the last observe `principal.fallbackCooldownSeconds` (300 seconds, zero to try every time).
  Both planes also respect a cooldown on the hosting device for a protocol-level quota, rate-limit or authentication refusal, including at the last position. Account outages are reported once and clear on a successful prompt. Every local refusal renews the persisted cooldown from that observation (D175). A self-check that cannot reach the account leaves this evidence in force. A later successful self-check makes the harness eligible on the next admission, including in a running Principal. A worker reads a remote node's latest fleet report and reconciles it with prompts observed on that device (D176). Initial admission, a switch after a clean refusal, and review feedback all check the current hosting device and account before dispatch. Feedback remains retryable on its original executor and task (D177). The hub journals a remote prompt's account outcome under the verified public key of the session's hosting machine. Its register and device cards select that same pairing after restart. A replacement pairing using the same name starts with its own account state. ACP sessions resume only on a matching paired identity (D178). When a worker reopens its harness for review, the new session also requires the original pairing. A replacement keeps the old round available until the original machine returns (D179). Local socket links without a verified key keep prompt observations in memory. The board compares account and diagnostic observations separately, by instant across UTC offsets. Codex reports structured turn errors. Agy's ACP adapter also recognizes its complete, unmetered credit notice on a turn with no other content. A suspended activation keeps its original order and session. Before a handoff opens a different executor, the Principal checks current membership and profile enablement. Worker startup and in-run handoff also read the current policy after each failed candidate, including one that waited for a device. Newly added candidates must wait for a new run (D212). A clean native handoff preserves accepted user input, including steering consumed by a provider retry. A fresh harness cannot replay a native activation with prior tool results, including results before a suspension (D213). The audit log has `acpSession`, `acpFailed`, and `acpRecovered` for `principal`, with
  the activation and its trace where there is one, and `inspect_system`'s `health` says what it runs on and how the
  agent is doing.
- **Its tools.** The stores' (`vault_*`, `goals`, `memory`, `asset_manage`, `schedule`); the pool's (`start_task`,
  `steer_task { task_id?, message, when: now | after, interrupt_current_tool? }` (with `interrupt_current_tool` only
  the command the worker is in is stopped, and it reads the steer on its next turn; decision D104), `cancel_task`,
  `task_status` (a running call shows how long it has run and its latest output lines, `\r`-redrawn lines taken at
  their last state and scrubbed),
  `continue_task { task_id, critique }`); `inspect_task_evidence`; `conclude_activation`; and its two ways to the
  user (decision D220): `stimulate_chat { kind: result | update | alert, headline, must_convey, vault_ref?,
  artifacts?, done? }`, which only tells, and `ask_chairman { category: money | credentials_or_legal |
  irreversible_outward | life_or_product_direction, headline, must_convey, ask_user, choices?, vault_ref?,
  artifacts?, done? }`, which puts a decision that is the Chairman's and holds it waiting on the user. Both hand chat
  one `Stimulus` the same way (`tools::tell`): a question's is `kind: question` with its `category`
  (`ChairmanMatter`), and the activation's story keeps either as `stimulatedChat`. The native loop uses this NyPi tool
  set; an ACP runner reaches the same tools through its bridge and also has its harness tools.
- **What chat is asked to say carries what can be opened** (decision D114). A `Stimulus` names the ledger tasks
  (`t-...`, never the pool's keys) it tells of in `task_ids`, filled in by the harness from the tasks the activation
  reviewed, started, or sent back (and, for a direct delivery or a review that failed twice, the tasks delivered),
  and the notes, files, and links the Principal attached (`artifacts`, each `{ kind: vault | file | url, label,
  target }`, beside `vault_ref`). `must_convey` holds plain takeaways for the user; the board shows the tasks'
  reports and evidence beneath chat's bubble. A direct delivery names its `report.md` as `vault_ref` and no longer
  adds a line pointing at `nypi tasks show`. A stimulus also names the causal trace it tells of (`trace_id`), and a
  direct task's answer says it is one (`direct`: the id its delivery's line in the decision journal is under), so
  the read model links it to its task by ids (decision D121).
- **Decisions the user picks** (decisions D144, D154, D220). When a decision is the Chairman's (§4.2.3) and has a few
  clear answers (buy the plan or not, send the email as drafted, plan A or plan B for a change of direction),
  `ask_chairman` gives them as `choices`: two to four
  `{ label, reply, description?, recommended? }`, made tidy by `DecisionChoice::from_args` (trimmed, unlabelled and
  repeated labels dropped, the reply the label when none was given, one recommendation at most, four at most; one
  alone is refused as no choice). A stimulus with choices is always told (`must_be_told`). Chat's note lists them
  under the question (`chat-stimulus`'s `{{ask}}`, so a saved version of the prompt keeps its placeholders), with the
  rule that its words must stand alone: the board draws the choices as cards beneath the reply, but the terminal and
  Telegram show only the words, so chat names each choice by its label and never says to click, tap, or use a button;
  the plain fallback (`stimulus_text`) lists them too. The record carries them (`Stimulus.choices`, in
  `chat/turns.jsonl`, and `StimulusView.choices` on the board, left out when there are none). A choice picked is only
  the user's message (`reply`): it reaches chat like anything typed, and nothing else records the pick. Telling
  and asking are two tools (decision D220), so a report cannot wait on the user by accident: `stimulate_chat` has no
  `ask_user`, no `choices`, and no `question` kind, and refuses a call that gives one (an error the model reads,
  naming `ask_chairman`, never a question dropped in silence); only `ask_chairman`'s stimulus can become an
  `InboxItem::Decision` (§4.10), and it takes one only with its matter named among the four. Chat's note says which
  matter it is (`ChairmanMatter::told`); the board's wire is unchanged. Finished work, local commits and merges
  included, is an update; `principal.md`'s `<governance>` forbids padding an update with housekeeping options, and
  `chat`'s rule 5 and `chat-stimulus` have chat tell an update as news, never as a question. The split is the
  tools' schemas; whether a question fits its matter is the prompts' to say and `prompt_book`'s and `tools.rs`'s
  tests to hold, and no code reads a question's words to judge it (decision D78).
- **What runs on what** (decision D144, `runtime::RunsOn`). A runtime sets what each run is carried out on when its
  model and level are fixed: NyPi's own loop as `provider/model, thinking <level>`, an ACP agent as `agy/<model>` once
  its session named the model (the agent's name before that). The worker's handle and the task pool read the same
  cell, so `TaskPool::describe` (chat's `## Tasks` in `<runtime_status>`, the Principal's tasks) and `inspect_task`
  say what each task runs on, and `inspect_system` names it beside what the settings say. `PrincipalStatus::runs_on`
  says what the Principal runs on now (the agent and its model, or NyPi's loop after a fallback), filled from the
  fallback's standing when the status is asked for and never saved.
- **Ending in one step** (decision D113). `conclude_activation` ends the activation as soon as it succeeds, and
  `start_task`, `stimulate_chat`, or `ask_chairman` with `done: true` does too, through the agent loop's `terminate` (§3.3): no model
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
  meanwhile (`[Resumed after handling higher-priority activation(s): ...]`). A normal P0 signal can steer an active P0 at the same focus and decision target when it brings
  no files. A signal with another destination or new files runs in a separate activation, whose typed trigger
  supplies the default device, folder and attachments to `start_task` (D162). At most `principal.maxActivationsQueued` (32) wait; when full, a review gives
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
  sent back, or cancelled; a store changed (any store call but the reading ones, `introspect::reads_only`); chat told
  (`stimulated_chat`), or a decision put to the Chairman (`stimulated_chat, asked_chairman`, decision D220);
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
- **A worker's question is the Principal's to decide, and only the Chairman's decisions reach the user** (decisions
  D146, D154, D159; `principal.md`'s `<governance>`, `principal-review-task`, `principal-review-verdict`,
  `principal-review-batch`). The user is the Chairman and Lucia the General Manager of their affairs (principle B2).
  A report that ends `Blocked`, or tells of a conflict, a question, or a task that no longer applies, is a claim to
  check and never a message to pass on. The Principal asks first whether it truly needs the Chairman, and only these
  do: money (spending, a paid purchase, a commercial commitment); credentials or two-factor codes, proving identity,
  or legal signing; an outside action in the user's name that cannot be undone (a push to a remote or shared
  repository, an email or message to others, a public post or release, a change through an outside service that
  affects others) or permanently deleting irreplaceable files with no backup or version history; and a choice of
  direction with real stakes where the user's own judgment is the point. Then it finishes everything up to that point
  and asks once through `ask_chairman`, with the matter, the options, and its recommendation. Everything else is
  routine operations, decided at once without asking. The prompts call this the Reversible Execution Rule
  (decision D220): a choice that can be undone locally (no money or commercial commitment, no credentials, identity,
  or legal signing, no outside action in the user's name that cannot be undone, no loss of irreplaceable data) and
  that leaves the user's product, career, and life goals as they are is never the Chairman's, since direction is
  where the user is headed, not how the work gets there. So verified work is committed and merged locally, or parked
  on its branch while the user's checkout is dirty (§4.6); a patch or branch made before a rule or baseline changed
  is reused, adapted, or rewritten; a campaign is ordered, restarted, paused, or resumed; a task that the user's own
  uncommitted work or a refactor under way made out of date is put off or dropped (a note in the plan,
  `conclude_activation` with the reason); a temporary worktree or branch of Lucia's own is removed; an ordinary
  engineering choice is made, and the next workstream chosen; an error is worked around another way
  (`continue_task`). A verified Done is landed before it is told
  (`principal-review-verdict`), and the user hears it as an update. This is what the prompts say and `prompt_book`'s tests hold them to; no counter or filter in
  code judges a report (decision D78).
- **Delivered without a review** (decision D105). With `review_policy: "direct"`, a task that settles Done is released,
  its `report.md` (else its answer) scrubbed and cut at 6,000 characters, and handed to chat as a `result` stimulus at
  once, with `Reviewed { accepted, said }` and a `taskDelivered` line in the decision journal, and no activation; one
  that settles Blocked or Failed wakes the Principal as `immediate` does. The Principal chooses it for quick lookups
  and single steps whose answer needs no synthesis. `start_task`'s description calls this the fast lane (decision D144): what the
  user asks for now that one worker run can carry out, check, and answer for (a lookup, a diagnosis, an explanation, a
  small self-contained change) is one task with `workspace: false`, `review_policy: "direct"`, and `done: true`, with
  the check it must pass in `done_when` when it changes something. Only a lookup (lean, with no `done_when`) is held
  to `LEAN_THINKING` (`low`) unless a level was chosen; a lean task with `done_when` thinks at the settings' level.
- **Reviews that go together.** `start_task`'s `review_policy` is `immediate`, `direct`, or `batch_unless_failed`. Left
  out, it is `direct` for a task with `workspace: false`, no `done_when`, and no goal, and `immediate` otherwise
  (decision D113). A
  Done settlement of the latter waits while a task for the same goal, or started by the same activation, still works,
  until those settle or `tasks.batchHoldSeconds` (900, fifteen minutes, so a long front is not reviewed in pieces;
  decision D159) pass; a Blocked or Failed one is never held. A settlement that is reviewed now (the last sibling's,
  or one that ended Blocked or Failed) takes the Done siblings held for it along at once, as one review. Whether a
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
- **The charter** (decisions D89, D159). `principal.md` says what the Principal is and leaves the tactics to the
  workers: `<ethos>` (initiative over waiting, method before execution at a master's standard, every word of the
  user's as a signal, long horizons with work entrusted to specialists, and context passed on so the chain never
  breaks), `<governance>` (the Chairman's four matters and routine operations decided, verified, and landed without
  asking; updates without a quiz, above), `<resources>` (facts, not rules: the pool and the coding agent each task
  runs on by default, whose compute is not rationed where verified output justifies it and which runs subagents and
  workflows of its own; the native worker and specialists; the evidence manifest; the stores), `<duty_review>`
  (§4.2.6), `<operating_protocol>` (chat is the only way to the user, remote device actions go to tasks, each
  activation ends disposed of), and the shape of a project's `plan.md`. How to probe an unfamiliar system, run work
  in parallel, or land a change in a worktree is the workers' (`worker-rules`, the coding agent's envelope), not the
  charter's.
- **Logs** (all through the secret store's `LiveScrubber`, §4.4). `principal/activations/<id>.jsonl`: the story
  (`created`, `started`, `briefed`, `assistantTurn` with thinking and tool calls, `toolResult`, `joined`,
  `suspended` with its step count and journal number, `resumed` with the delta, `nudged`, `stimulatedChat`,
  `finished` with summary, tokens, cost). `stores/activations.jsonl`: an index line per change of state. A change of
  state is written to both by `Logs::moved` alone (decision D156): the runner names the step (`Transition`: created,
  started, suspended, resumed, finished, finished without a model call, joined into another), and the story's event
  and the index line describe the same transition. Chat reports a handoff only after the Principal stores the
  typed trigger under its activation id and accepts the wake. The hub alone restores unfinished stories at startup
  (D161). It keeps the original id and trace, reconstructs joined requests and sibling reviews, and uses the
  original settlement time for the hold deadline. A recorded decision closes the activation. Tasks already
  attributed to it remain in the ledger. A guarded start with no admitted tool can resume from its trigger.
  Before either Principal runner dispatches a tool, it syncs a `dispatching` event. If recovery finds a possible
  effect or an older start without that guard, it records an interrupted decision and raises an alert.
  `stores/decisions.jsonl` (`DecisionJournal`): one line per finished activation (`seq`, activation, priority,
  trigger, topic, summary, disposition, tasks and goals touched, whether chat was asked to speak, tokens, cost).
  Each `assistantTurn`, `finished`, and decision also carries the model, the time its model calls took, and the
  tokens split into uncached input, cache reads, cache writes, and output (decision D107; zero in older lines).
  The `created` event, each index line, and each decision name the activation's causal trace (`traceId`, decision
  D121): its trigger's (the user's turn behind a signal, the trace a settled task was started in, the first task of
  a batch that names one), else its own id; `start_task` puts it on the task's brief and `stimulate_chat` on the
  stimulus. `principal/status.json`: its stack, queue, and step count with its process id and OS start identity (D201), rewritten whole through a `.part`
  file and a rename whenever they change, for the board.

#### 4.2.4 The task pool and its workers

One pool semaphore admits both initial and continued rounds before preparation. A queued send-back claims the
settled round and restores it if cancelled. The worker releases its permit on every exit. A device call whose
consumer ignores progress requests only its final result (D163).

The task pool (`task_pool.rs`, decision D78) runs the Principal's tasks, up to `tasks.maxConcurrent` (32, decision
D159) at once,
counting what the conversation's own worker runs (`worker.rs`: the whole `Runtime` in a Tokio task of its own, which
runs what the pool did not start: a schedule's prompt, a resume). Every task runs in a runtime of its own beside the
conversation (`Runtime::beside`: the same place, model, and settings, a new session, decision D104), so it does not
inherit another task's transcript and the conversation's session never changes under chat; its ledger origin is the
conversation's channel. What a runtime made beside another shares with it is said once (`runtime/beside.rs`, decision
D156): `Beside::template` puts the home's shared state (the model, the hub's bus, the settings as the files say now,
the hub's flag for a move, the model catalog, the reflections) on the conversation's options, and a specialist's
profile is put on that template by `RuntimeOptions::with_profile` alone, for a task the brief gives a specialist and a
delegation alike; without a model of its own the specialist works on the work model the settings name when it is
made. One over the limit is refused with the list of what runs. A worker's events say whose they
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
  in the ledger, and a clean round contributes specialist experience when its review accepts it. Specialists are never nested: a
  specialist's own runtime has no `delegate`.

**Who carries a task out** (decision D109). A task runs on NyPi's own worker or on a coding agent that speaks the Agent
Client Protocol (ACP): the Antigravity CLI (`agy acp --stdio`, `tasks.agy`), OpenAI Codex (`codex app-server`, `tasks.codex`), or any agent the user sets up
under `tasks.acpAgents` by name. The agent spends its own plan rather than NyPi's API tokens. `TaskPool::prepare_worker` uses
`TaskSettings::order` to admit each brief on its destination device (D110, D170). An explicit
`tasks.runnerOrder` constrains named briefs to the suffix starting at that name. A specialist
requires native membership. A harness task can use the direct API for its observer and reflection only when
native was in its remaining route at admission and the current policy still permits it (D206).
The observer checks the active driver's permission on every paid look, including after a handoff (D208).
An external Principal or Worker session carries its own admitted native suffix into ACP approvals. A worker's Fabric
gate uses the same admission. Guardian also checks the current role order before consulting the provider (D210).
If native is absent or precedes this harness, an approval requiring review goes to the user.
Each candidate must be reachable and open its session before the
brief is handed over. Exhausting the list returns the admission errors. A clean harness refusal or a native provider error after retries on the initial prompt can advance the same task on its current permit (D207). The new driver receives its own rendering of the original brief and attachments. Native specialists stay on their profile. Calls, steering, prior rounds and uncertain dispatch prevent replay. The ledger records the external executor before it can act. A crash with a pending external session fails visibly. A native send-back, restart or delegated specialist checks the live policy. A runtime on a scripted test model, or given a test stream, never
starts a real agent; tests give it a connection (`RuntimeOptions::acp`).

- **Opening a session, the same for tasks and the Principal** (decisions D139, D156, `acp_worker/session.rs`).
  `initialize` is sent by one function with one body (protocol version 1, no file system or terminal of NyPi's own,
  and `clientInfo`) and checked by one (`handshake`), for a task's agent, the Principal's, and `nypi acp check`, which
  reports the version rather than stopping at it; a prompt asked to cancel has `CANCEL_GRACE` (10 s) to end, for both
  drivers. `session/new`
  is sent again, up to three times in all with a pause of 250 ms and then 500 ms, when a running agent failed it with
  an error that may pass (agy fails one now and then while another program holds its new database); a request it
  refuses (`-32600`, `-32601`, `-32602`), a sign-in it wants (ACP's `-32000`, or words of signing in), or an agent that
  has ended is not asked again, and all of it stays within the startup timeout. What failed before is recorded
  (`acpSessionRetried` in the audit log, `retried` in the Principal's `acpSession` note). The session is then set to
  the model and thinking level the settings name: a task's from its agent's profile (`tasks.agy.model` and
  `.thinking`, or the same under `tasks.acpAgents.<name>`; the hub's settings, wherever the agent runs, since the hub
  speaks the session), the Principal's from its entries in `principal.runnerModels` and `principal.runnerThinking`, else
  `principal.thinking` (`SessionWants::for_principal`, D219). A model among the values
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
  device's own settings (`tasks.agy`, `tasks.codex`, `tasks.acpAgents`) and starts the harness with `acp_worker::launch` in that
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
  refreshes, the system prompt, and the compaction check, which only a model NyPi prompts itself needs. If the transport never accepted the prompt, a new session may take it once.
  A prompt already handed to the transport can have effects even before any output arrives. An uncertain outcome ends
  the round as an error. A legacy node that has sent unnumbered output closes its session on reconnect. Node stdout frames carry sequence numbers and remain owed until the hub acknowledges them.
  A reconnect replays those frames on the same session and reconciles its stdin watermark. The node retains at most
  1,024 frames and 16 MiB of payload across sessions. Overflow closes the affected session. A node link writer
  holds at most 2,048 queued frames and 64 MiB; a stalled writer disconnects so the next link can collect owed frames (D163).
- **Codex on the device** (`codex/`, D163). The adapter translates ACP initialization, sessions, prompts, steering
  and cancellation into app-server v2 model discovery, threads and turns. A task takes `tasks.codex.model` and
  `thinking` from the device's profile. The Principal uses its entries in `principal.runnerModels` and
  `principal.runnerThinking`, else `principal.thinking`.
  An existing `tasks.acpAgents.codex` profile takes precedence over the preset. A bare `codex` uses the newer working PATH or macOS ChatGPT-bundled executable. An explicit path selects that file.
  A worker allowed to skip questions uses the never-ask policy and full access inside NyPi's outer sandbox.
  Other workers and the ACP Principal send command and file approvals to the Inspector. The ACP Principal inherits its configured capabilities and MCP servers alongside the session bridge. Only ACP `end_turn` finishes normally. Unknown stop reasons retain their original text.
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
  so its `sandboxFlag` is passed only where the device's `sandbox` is `auto` and the system has none; a sandbox the
  user turned `off` is off for the agent too (decision D159). Its questions take the gate above, NyPi's own policy and
  `approval.mode` included (decision D140): a routine local action NyPi's rules read runs without a question, as a
  worker's would; an approval is always `allow_once`, never "always". An agent on another device is judged at that device: its requests and the calls it ran
  unasked are checked against that device's home and folder (`ExternalApprovalRequest.target`,
  `Inspector::refused_unasked_at`). A call it ran without asking that the guard would refuse stops the task with an
  Error alert, whether the call completed or failed, and also when it is read only after the agent's answer; it is
  judged by its arguments as last reported, since an agent may stream them after the call began (kept in the result's
  `acpArguments`; decision D134). A run that is dropped leaves nothing under way: the questions and fabric calls are
  withdrawn, the open calls cancelled, and the agent's session let go. A flag that skips every question
  (`--dangerously-skip-permissions`, `--yolo`) is taken out of the agent's flags, except for a task's agent on a
  device whose user turned `approval.mode` `off` or set the agent's `skipPermissions` (decision D159): then its
  `skipPermissionsFlag` (`--dangerously-skip-permissions` for agy) is passed and its own flags are kept, so it never
  stalls on a question; NyPi's sandbox, the guard's refusal of a call it ran unasked, and the Fabric's gate are
  unchanged. The Principal's agent and `nypi acp check` start with no task and never skip a question (decision
  D137), whatever the settings say (`LaunchInputs::skips_questions`).
- **The brief** reaches the agent as `worker-agy-envelope` (the brief, then the facts and limits it works under: its
  compute is not rationed where it buys verified output, from one focused run to subagents or workflows of its own;
  nobody reads its questions, so it works around snags and stops only at what the user alone can do; the user's
  uncommitted work and NyPi's own folders are not touched; every change is checked; and how to report with a status
  line; decision D159).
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
  (`bash`); and whether a successful read of the changed file or a successful recognized test/check followed the edit in the same place. A session over 256 MiB carries its byte size as an explicit evidence limitation. Brief, findings, report, and manifest are scrubbed before the note is built. The Principal reads any step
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
activation in which Lucia goes down her duties as the General Manager of the user's affairs and acts on what she finds. It is the one
thing that wakes the Principal for work nobody asked for just now: there are no idle passes, timed goal reviews, or
Autopilot beside it, and one switch, `globalReview.enabled`, on unless the user turned it off. It is the Principal's
alone: nothing else runs one, and every conversation has a Principal (decision D152), so a home with one model
reviews like any other.

- **Five duties, in this order** (`principal.md`'s `<duty_review>`, `principal-idle`; decision D159). The user never
  stops having goals to move, so a review never ends because a list ran out or an item waits on the Chairman: what is not in order is acted on, and where a duty is
  in order the review goes on to the next and does more there (principles B1, B4, B6). (1) The tasks at work
  (`task_status`; one that hangs on a command is steered with `interrupt_current_tool`, one off course steered back
  or cancelled early). (2) Commitments and chains: what was promised and not done, and what finished work left open,
  read from the recent decisions, tasks, and memories, with `plan.md` and `goals.md` brought back in line. (3) The
  goals, advanced by finished, checked, and landed work (§4.6); a milestone whose decision already waits on the user is not asked about again,
  and the review takes another milestone, another goal, or the next duty instead. (4) Deeper work, when the listed
  items are done or wait on the Chairman: from the user's open goals, `<portrait>`, the workspaces they are active
  in, and the vault, high-value reversible work shipped and lasting knowledge compounded (`20-playbooks/`,
  `30-entities/`, `00-inbox/`), fresh value rather than checks of ground that did not change (principle A8). Which
  work that is, the prompts leave to the Principal's judgment rather than a list of examples. (5) Signal discipline: the
  work goes on in the background without check-ins, and the user is told, through `stimulate_chat`, only of a
  result worth knowing or a real risk, and asked, through `ask_chairman`, only a decision that is the Chairman's
  (§4.2.3), never that a review took place. A review answers `NOTHING` only when the running tasks
  already fill the capacity with the most valuable work and every duty is on course; a goal that waits on the user,
  or a plan with no open `[ ]` item, is not that case and sends it on to the fourth duty. That is the prompts' rule: no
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
- **One Principal of a home reviews.** A home has one hub (decision D153), and the Principal is its: no other
  process has one, so the clocks need no lock between processes.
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
  the day's totals. The terminal, the board's review page and settings card, and the Principal read the totals
  and passes at one journal position. A failed read is shown as unavailable; setting the switch remains possible (D197).
  Nothing is posted from a review: what the user should hear, the Principal has chat say.
- **By hand.** `nypi review run` asks for a review now, and `nypi goals review` for one that takes the goals first
  (the `goal-review` prompt is the words handed in, right under the review's opening line). The command hands it to
  the hub's Principal (`link::ask_review`): which prompt that is not the user's words is the Principal's, and the
  trigger it wakes with, are the Principal's own policy (`principal::handed`, decision D128), and a review asked for
  is the same `P2` activation, why `manual`; the hub's shell only hands the prompt over, parsed whole (`Sourced`),
  and refuses a second one while one runs or waits. Where no Principal is to ask (no hub running) no review runs:
  the command says that a Global
  Duty Review runs on the hub's Principal and how to start the hub (`review::no_principal`, decisions D149, D152),
  and a thread that is the worker alone refuses one handed to it rather than run it as a task. `nypi review`
  shows the switch, the clocks, today's count of reviews and tokens, and the last passes. `nypi dmn`, the command's
  name before D149, still reaches both (a hidden alias, and `protocol::OLDER_NAMES` where the hub judges a carried
  command by its first word); the origin `dmn` in the hub's protocol, the ledger, and the traces is as it was.

#### 4.2.7 What runs the worker alone

No conversation does (decisions D152, D153). The hub's conversation, held by the daemon or by a terminal (with a
model, a tool set, or a session given on the command line), what Telegram and the webhook bring, a fired schedule, and a
Global Duty Review are always chat, the Principal, and the workers, on one model when the home names only one: no
flag and no setting leaves chat or the Principal out. `--chat-model` names the model chat answers on in a hub a
terminal holds, and must be one NyPi knows. A home with no model at all starts no hub (`No model
selected`), and the board's page leads to the card where the work's model is chosen (§4.10).

The worker alone, with no chat and no Principal, is what is not a conversation: `nypi rpc`, which speaks Pi's
protocol to a program (`shell/worker_only.rs`, decision D16); a run that prints and ends (`--json`, `nypi tasks
resume`, `nypi specialists run`; `run_once.rs`); a job nobody is talking to (§4.7); and `nypi eval`'s `worker` mode,
which measures the worker by itself (§4.11). Delegation, approvals, notices, and the ledger work there as described
here; none of them has a Principal, so none reviews (§4.2.6).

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
  screenshot directly in the prompt.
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
the reviewer to planning, the conversation, planning, and the passes to work), with the slot's own thinking level.
So a home that names one model, `defaultModel`, runs every part of NyPi on it (decision D152): `chat.model` is a
choice of a faster or cheaper model for chat, never what turns chat on. The settings files are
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
a specialist or delegated runtime keeps the model it was given, which, when its profile names none, is the work model
the settings name as it is made, for a pool task's specialist and a delegation alike (decision D156).
The Principal also reads who runs it there at the start of each activation (`LiveSettings::settings`:
`principal.runnerOrder`, `runnerModels`, `runnerThinking`, and `fallbackCooldownSeconds`; decisions D170, D219). The slot `Principal`
stays the model of NyPi's own loop whoever runs the activation, and the approval reviewer falls back to it as before.
The board sends the displayed order with its proposed replacement. The settings writer compares the effective order of
that plane, including legacy defaults, while holding the lock. A conflict leaves the file alone and the board reloads
the saved order before the next edit (D186).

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
(D161). A missing log starts empty beneath a reachable directory. A disconnected file or directory link reports
a read error and retains the cursor until the storage returns (D198). An incomplete tail stays pending at the previous newline. An open, stat,
seek or read error propagates and leaves the cursor and its last complete fold intact. Brain returns HTTP 500
when a memory read fails, including after an earlier successful read. Brain counts regular Markdown reflections
and enumerates the existing vault. An absent store starts empty. Broken store links, unusable directories and
unreadable reflection content return a read error to the affected view; the next request reads the repaired store
(D196). Vault browsing handles an absent layout folder as empty and reports a failed traversal.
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
  A search combines FTS5 lexical scores with available same-model vectors, keeps each note's best chunk, then follows links one hop from the five
  strongest hits (a linked note with relevance of its own gains `1 + 0.6x` the hit's score; one with none comes up at
  0.35 of it, marked as linked), so a project brings its servers and playbooks. The notes are the truth;
  `vault/.index.sqlite` holds per-file fingerprints (mtime, ctime, size and SHA-256), heading chunks, FTS5 postings,
  link targets and model-tagged vectors. Bundled SQLite runs in WAL mode in `nypi-vault`. Each embedding result
  updates only the row matching the SHA-256 of the title, summary, tags, aliases, heading and body sent to the model.
  Opening a missing, incompatible or corrupt cache rebuilds the lexical index from Markdown. Vectors refill
  when an embedding source is available. Standby transfer omits the database and its sidecars (D165). A successful file write updates the index before returning. If the cache is unavailable, the write still succeeds and the next lookup reconciles it from Markdown. A search never waits on
  embedding (decision D113): it refreshes the index from the files, starts the embedding of what has no vector yet
  in the background (64 chunks in one request, one such job at a time), and waits at most 3 seconds for its query's
  vector before ranking by words alone; less when the harness says so in the call's context
  (`ToolContext::wait_at_most`, set by chat's lookups to 800 ms, decision D114), never from the model's arguments
  (decision D126). Memory's `recall` waits the same way.

**Derived read models (D165).** JSONL folds index activation transitions and decisions by time and id, turns and
tasks by trace, and ledger records by workspace, session, pulse and parent. A task detail reads its family;
a trace hint follows the written trace keys. A historical record missing those keys uses its original linkage.
Workspace reports resolve by task and round under the active workspace and its monthly archive.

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

Lucia is the General Manager of the user's affairs, not only a doer (principle B2), and no task may stop silently
(principle B6).

**The task ledger** (decision D22, `ledger.rs`). `~/.nypi/tasks/ledger.jsonl` is an append-only event log; each line
is synced before the step it announces, and a task's state is the fold of its events. Only the harness writes it.
Its fold is a snapshot its readers share (`Ledger::snapshot`, decision D157): the board and the read model read it
many times a minute, and it is copied only when an event arrives while one of them still holds the last one.

- States: `Planned`, `Running`, `BlockedOnUser`, `Done`, `Failed`, `Cancelled`, `Stalled`, `Waiting`.
- **A settled task stays settled** (decision D221). A run's end is written through `Ledger::settle`, only while the
  record is not already `Done`, `Failed`, or `Cancelled`, and a user's cancel through `Ledger::cancel`, on the same
  terms (both `append_when` under the ledger's write lock). A run that was stopped (its scope cancelled, or its last
  reply aborted) ends `Cancelled` whatever it said, except a run the no-progress watchdog stopped (`stuckMinutes`),
  which the harness stopped, not the user, and ends `Failed` as its status says; one that ends after its task was cancelled writes nothing, and
  `Runtime::end_task` hands back its outcome as stopped (`status::stopped`, `final_stop: aborted`), so no reader
  takes it for Done. A send-back round never reopens a cancelled task (`reopened` is appended only while the record
  is not `Cancelled`), a run given up fails only a task still `Running`, and the pool lets a cancelled task's
  settlement go unreviewed (`TaskPool::settled` returns none and drops the run, which ends its runtime and any coding
  agent with it) and refuses to send one back. Whoever cancelled it, the user or the Principal's `cancel_task`, knows.
- **`nypi tasks cancel <id>`** (decision D221) is one of the hub's commands (§4.9, decisions D96, D153):
  while a hub runs it is carried there, whose `AdminContext` holds the conversation's task pool (handed out by
  `three_planes::serve` once its planes are up, `Thread::pool`). It records the cancel first, then `TaskPool::stop`
  stops the task's run: a pool task's worker, or the conversation's own worker when its run is of that task
  (`WorkerHandle::abort_task`), aborting the run's scope, which a coding agent's driver turns into the end of its
  turn and session; a task whose round had ended and waits for the Principal is let go and never sent back. The
  command says which (`Stop::Stopping`, `LetGo`, `NotHere`). With no hub running, or for a task no run of the hub
  holds (one in a job's thread, a historical one), the ledger's cancel is all there is, and a run elsewhere that
  ends later cannot write over it. The board's Stop on a task's run aborts the same scope and ends it the same way.
- Every run of a runtime is a task: `created` (goal, full prompt, owner, origin, session, working folder and device,
  pid, the pulse that started it), attribution and `running` are synced before preparation or execution (D161).
  A failed append returns an error before a provider or tool is called. The run's status sets its end state. Other events: `titled` (the task's name in lists, decision D116: the Principal's `title` for a task it
  starts, else `ledger::short_title` of its text, one line at most), `campaign` (`goal_id`, `spawned_by_activation`,
  §4.6, and the causal trace the task is of, `traceId`, decision D121), `workspace`, `toolStarted` and
  `toolFinished` (written around each call, so a crash leaves exactly which calls were cut off), heartbeats (at most
  every 30 s while streaming, and every 30 s whatever the run does), `reopened` (a send-back round of the same task,
  decision D129), `resumed` (with the pulse it began with), `dispatched`, and `waiting`. A `rated` line, the
  verdict `nypi rate` wrote until decision D151, still reads and changes nothing.
- **Rounds** (decision D135). A task's record keeps every pulse that began a run of it (`pulses`: its start, its
  resumes, its rounds; `pulse` is the latest start or round), and how its brief said it is reviewed
  (`review_policy`). `reopened` counts its attempts afresh, so the interruptions of one round never end another.
  What says how a task stands to a reader (`inspect_task`, `inspect_system`, the trace
  graph, the board) is `TaskRecord::standing`, so one whose process is gone reads as interrupted everywhere.
- **Interrupted tasks.** A task is interrupted when it is not finished and its pid is gone. When its session opens
  again it resumes: `resumed` (attempt n+1). For persistent tasks the ledger names the round’s session entry and attached vault references. Recovery checks whether that round actually received its prompt, keeps a later admitted round separate, and uses legacy text matching for a task without a marker (D216). The Worker reports completion only after recording the task’s final state (D218). The ledger retains outstanding dispatch IDs across repeated resume claims until the recovery results are saved. A missing prompt or matching tool span leaves the task failed with uncertain effects (D217). Every unanswered call of the last reply gets a persisted error result
  ("Interrupted: ... not run again", or "Not run"), an errored half-reply is dropped, and the run continues from the
  transcript. After `RESTART_LIMIT` (5) attempts in one round the task fails instead. `nypi tasks resume <id>` opens a task's
  session and runs it to the end, or leaves it to the hub when the conversation holds it.
- **What a waiting task waits on** (D150, D160). The ledger's `waiting.schedules` names the prompt schedules
  created in the task's own round (§3.6). An older ledger's ids still read, including a legacy `on` predicate
  which the watchdog ignores. Its only rule for these tasks is `watchdog::check_waiting` below.
  The watchdog reads a current ledger snapshot before acting and records a dispatch before handing the worker its order.
  It commits a finding only while the task still matches the observed record, so a cancellation, heartbeat or later
  round takes precedence. The worker rechecks the observed record under the same write lock when it claims the resume,
  before calling its model. A schedule read error leaves waiting tasks untouched for the next round; checks on
  independent tasks still run.
- `nypi tasks` lists open tasks (`--all` for finished), `show <id>` one with its trace, `cancel <id>` closes one.

**The watchdog** (decision D23; rules in `nypi-core/src/watchdog.rs`, acting in `nypi-hub/src/watchdog.rs`). A
module of the hub: the hub checks the ledger every `watchdog.intervalSeconds` (60), and the supervisor does while no
hub answers, only to tell the user (decision D153): it takes up no task, which waits for the hub. One process does a
round at a time, behind `run/watchdog.lock`, since a hub may start during the supervisor's; a round over two minutes
is abandoned. Per open task:

- alive, running, and silent for `stallSeconds` (300) of the machine's awake time: `Stalled` with one alert; a later
  heartbeat puts it back. Silence is counted awake (decision D143, `nypi_core::awake`): whoever runs the rounds (the
  hub's loop, the supervisor) keeps an `AwakeClock` and looks at it before each, the wall-clock time the machine
  slept is taken out of a heartbeat's age, and for `WAKE_GRACE` (90 s, three of a task's heartbeats) after a wake or
  a clock set no task is found stalled, since the task's own heartbeat timer stood still through the sleep as the
  watchdog's did;
- `Waiting`: the Principal's durable acceptance of any named prompt closes the original task as `Done`. An active
  prompt or one triggered and pending handoff keeps it waiting. With no such way back it becomes `BlockedOnUser`
  with an alert. This covers notices, cancelled schedules with no outstanding occurrence, unknown ids and historical
  one-shots without a receipt;
- `Running` with a `Continuing` note and no way back: the user is alerted once while its process lives, and it is
  resumed once the process is gone;
- its process died: after `resumeAfterSeconds` (120), so a user restarting NyPi resumes it in place, the hub takes it
  up as an order (§4.7); the supervisor's round leaves it for the hub;
- past the restart limit, without a session, dead for `giveUpAfterHours` (24), or dispatched three times without any
  process taking it over: failed with an alert.

Alerts go through the Inspector and the outbox, each beginning with its status keyword, and name the task by its
title (`TaskRecord::title`, decision D116: the Principal's, or the one made of its text past a coding agent's standing
preamble), on one line and at most 160 characters, never by the text it was handed (decision D143).

**Specialists** (decisions D24, D129, `specialist.rs`). Long-lived agent profiles in `~/.nypi/specialists/<name>/` or
a trusted folder's `.nypi/specialists/<name>/` (the folder's wins): `profile.json` (description, domain, model,
thinking, tools), `instructions.md`, and `experience.md`. Clean task rounds append a lesson keyed by task and round after acceptance (direct delivery or the Principal’s review). Failed and sent-back rounds contribute no lesson, and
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
`<!-- g-xxxxxx -->` id (a goal written by hand gets a stable id from its text). A change through `GoalsFile` tells
the board of its process (decision D157), whose home screen shows the goals with the tasks that serve them, and so
does a vault note written or archived through the vault's tools, which a goal's `plan.md` is.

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

**Landed work** (decisions D144, D154). Work is finished, checked, and put in place, never left at a read-only audit
or at a draft that waits for permission, and work nobody asked for just now (Global Duty Reviews, schedules) advances
a milestone only that way: `worker-rules`, `goal-review`, and `principal-review-verdict` say how, and `principal.md`
and `principal-idle` that routine work is landed without disturbing the user's uncommitted work or pushing
(decision D159). In a git repository the worker makes the change in a branch of its own
(`nypi/<short-name>`) in a separate git worktree beside the user's checkout whenever that checkout is dirty, another
task works in the repository, or the change is more than small, runs the full build, lint, and tests, and then lands
it: when the checked-out working tree is clean, a local commit and merge into the checked-out branch and the removal
of its worktree and branch; when it is dirty, a commit on its branch, left parked and mentioned in a short update,
which a later review merges once the checkout is clean. It never overwrites, resets, or stashes the user's uncommitted
changes, and never pushes. Elsewhere the file is updated in place once checked, keeping the old version where the file
has no history of its own; a draft beside the original (`<name>.draft.<ext>`, or `drafts/`) is only for a risky or
subjective rewrite or a document that waits on a Chairman's decision. What landed is told as an update through
`stimulate_chat`, which cannot ask (§4.2.3). Work already done is not done again while nothing has changed since (no new commits or files),
and a decision already waiting on the user is not asked about again; neither ends a review, which goes on to another
milestone, another goal, or its fourth duty (decision D146). `worker-rules` says the same from the worker's side: no
push and no switch, reset, or overwrite of the user's checkout unless the brief says the user asked, a local commit
and merge only when the brief asks to land the change and its checks pass, and a change reported done only with the
checks that prove it. The Inspector is unchanged: a push, `reset --hard`, `branch -D`, and the other
commands it names are still put to the user, whatever a prompt says (§3.5).

**A goal's place on disk** (decision D144). The board's `GoalCard.spot` is the goal's project folder as a typed focus with a
folder and optional device (D162). It comes from the `dir:` the goal names, else where the newest task that served it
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
then and is this user's (D133, D164). NyPi.app reads the kernel start time before using the board token or accepting a
supervisor heartbeat. It writes the same seconds and six microsecond digits in its own record. Legacy records require
a live NyPi process. The hub (`hub.json`, with its `beat`), the supervisor (`supervisor.json`,
with its `lastRound`), the board (`board.json`), a node (`node.json`), and the relay (`relay.json`) write theirs;
NyPi.app writes `app.json`, which the hub and the updater read as `AppStatus`. `nypi send <text>` gives one message;
`nypi attach` is a conversation (`/approve`, `/deny`, `/abort`); neither holds a runtime.

Whoever can connect speaks as the user, so the agent's tools must not: the sandbox denies connecting to any socket in
`run/`, the guard refuses `nypi send` and `nypi attach`, and the hub traces each peer's process tree and turns
away one it started itself, with an alert (`daemon/peer.rs`).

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
signalled as a board's, by a hub starting beside it or by a move (decision D132). A hub a terminal holds (§4) beats
like the daemon, so the supervisor starts none beside it, and starts the daemon once the terminal has closed. The
rounds are the hub's (decision D153): the supervisor fires no schedule, takes up no task, and starts no review. While
no hub is there (none enabled, its process gone, or its hang confirmed) it only keeps the user told: every watchdog
interval the watchdog's round, which alerts and leaves what is to be taken up for the hub, and every round the
outbox's retries. A hub it has just started is given its 60 s of startup grace first, and a running hub whose beat is
stale only on the round that sees a wake or while its hang is being confirmed is taken as there, so that round never
runs beside a hub that is coming up or catching up. A service
it started and stops gets SIGTERM, then SIGKILL after ten seconds (decision D125), and when several are stopped they
are stopped side by side, so the whole takes ten seconds and not forty (launchd kills a supervisor that has not ended in
twenty; decision D136); a hung one it kills in a round is
reaped, or waited on for up to five seconds, before its replacement starts, so the new one finds its socket and port
free (decision D132). It reads the
settings again every round, keeping the last good read while the file does not read (decision D156), and writes `run/supervisor.json`, which `nypi status` reads, and NyPi.app too: both take a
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
The installed service preserves inherited PATH order and appends missing directories from `~/.local/bin`,
`/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`, `/bin`, `/usr/sbin` and `/sbin` (D164). A bare harness name
also searches the first three after PATH, including when launched outside the service. A configured path selects that file.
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
activation of the Principal active, suspended, or queued, read through `principal::try_saved_status` from a live process;
no task running; no call or ACP session under way on its node, which lists its sessions as `acp:<id>` among what it is
running) and within `autoApplyWindow`. If the Principal snapshot, task ledger or node status cannot be read, the
update waits for a later successful idle check (D202). The check runs beside the rounds, one at a time, and a later round takes its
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

**Jobs** (decision D67, part 3; `jobs.rs`). Work no conversation asked for comes back from the hub's scheduler and
watchdog as an `Order` (`Prompt`, `Resume`), and `Jobs` carries it out inside the hub, the one place it is done
(decision D153); no second `nypi` is started. A fired prompt goes into the conversation as a sourced prompt with the
schedule's focus, and an interrupted task of the conversation is resumed by it. An interrupted task of another
session is a job thread: a `Thread` on a runtime of its own (`Role::Job`), the worker alone, not attachable, closed
when its run settles, its result told as every unwatched run's is; a call of it that needs approval is denied at
once, since no interface attaches to a job. One job works in a session at a time. A job at a folder on a device runs
only while that device's node is connected; otherwise the user is told. A job a terminal's hub runs ends when the
terminal closes, and the next hub takes it up again as interrupted.

### 4.8 Channels and notices

**Channels** (decision D81, `nypi-hub/src/channels/`). A channel is a way things reach Lucia, and she the user, that is
not an interface somebody sits at. It implements `Channel`: `name`, `run` (hand what comes in to the conversation
through a `Port`, until shutdown), and `deliver_notice`. It holds no model, session, or tool: what it takes in
becomes a command for the conversation, under the conversation's rules. `Channels::from_settings` makes the ones the
settings turn on, and the hub runs them. The hub hands its channels to every notifier it makes (`notify::Outlets`,
decision D128), in place of a table of the process's: a notice of the hub's goes through them first, and one posted
with no notifier waits in the outbox for a process that has one. A command a channel sends through its `Port` is the
channel's: what comes of it, the channel tells the user, and the pump does not tell it a second time.
The pump and the channels follow that per exchange, by its trace (§3.8, decision D136): a schedule's task that settles
while a channel's exchange is open is still told and ends nothing, what came of two requests at once goes to whoever made
each, and Telegram sends a reply to the chat that asked. What an exchange of a channel's leads to (a lookup's second
reply, a stimulus it streamed, its task's end or report) is not told again as a notice. Telegram sends notices off its main loop, held by that loop, so a slow Bot API never holds up the
conversation's records; a notice counts as delivered only once the Bot API took it, so one it refused stays in the
outbox. Every notice is scrubbed by the home's `LiveScrubber` before it is kept in the outbox or sent, and the
notifier's webhooks share one HTTP client, which follows no redirect (decision D136): a notice and its headers go to
the address the user wrote and to no other. With `chat.review: "off"` a pool task's own settlement is the report for
the chat or the `nypi send` whose message led to it, and for no other. The inbound webhook decodes and files material on the blocking pool, and its
connections end with the channel. The hub greeting and heartbeat list a channel while its receiver holds a registration.
A paired Telegram receiver can answer approvals. The hub suppresses a specific question's ordinary reminder only
while a receiver that successfully delivered that question is live (D182, D185). The channels are the daemon's: a hub a terminal holds runs none.

- **WeChat ClawBot** (D168, `channels/wechat/`). The local user socket runs the QR login in the daemon. Only the
  QR crosses back to the requesting terminal. The user confirms in WeChat and the daemon seals the confirmed
  bot token in the secret store. During a scan the existing worker continues. At confirmation the daemon drains
  its sends and joins its poll before replacing the binding, starts the new worker, then acknowledges the terminal.
  A cancelled scan preserves the active binding. A stopped daemon reads an offline binding at startup.
  A terminal-held hub starts no channel automatically and honors an explicit WeChat login for its lifetime.
  Each binding has its own bot and context handles. A private account file holds the owner, bot, API origin,
  cursor, recent message IDs, inbound time and polling state. Only the bound user's direct messages reach the
  conversation. The channel saves a prompt's message ID and advances the page cursor after the shell dispatches
  the command. If the shell exits with the input still queued, WeChat may redeliver it (D181). Images and files use the shared attachment store. The exchange tracker routes replies and task
  reports. An unsent reply goes to the outbox. A current poll, a live hub and a reply context less than 24 hours
  old establish eligibility to attempt a push. Tencent can close the window sooner.
- **WeChat notice delivery** (D169). The notifier tries ClawBot first, including for sends from a local supervisor
  that reaches the account through the hub's user socket. Only on failure does it try the WeCom and ServerChan
  webhooks in configured order until one accepts. Each webhook names a `keySecret` handle. During dispatch the
  notifier opens the sealed key, builds the provider's mandatory HTTPS URL, sends without redirects, and keeps
  only the provider name and a fixed diagnosis or numeric HTTP status. WeCom requires a zero `errcode`,
  ServerChan a zero `code`. The outbox serializes dispatch and receipt recording across processes and remembers a
  primary or fallback acceptance across restart. A failed WeChat route is retried on the outbox backoff even
  after an ordinary outlet accepted. Each retry gives ClawBot the first opportunity. The explicit
  `nypi notify test` exercises a configured fallback even during an open reply window.

- **Telegram** (`channels/telegram/`, decision D91). The bot token is `channels.telegram.botTokenSecret`, a handle in
  the secret store (`nypi secrets set channels/telegram`, then `cred://channels/telegram`), with `TELEGRAM_BOT_TOKEN`
  from the env files as the fallback; `channels.telegram.enabled` (on) runs it when a token is there. It long-polls the Bot API for one update at a time. The next poll confirms an update after the channel handles it. For a conversation prompt the channel waits for shell dispatch. Stopping during an attachment download or before shell dispatch leaves that update available to the next hub. A withdrawn prompt still in the shell queue is skipped (D180, D181).
  A paired chat speaks as the user, so pairing is guarded: unknown chats are refused until they send `/pair <code>`;
  the code is in `run/telegram.code` and shown by `nypi status`, works once, is replaced after five wrong tries with
  an alert, and pairing closes after fifteen until the hub restarts. Paired chats are kept in `telegram.json`, written like the code
  whole and for the user alone (0600, decision D136). A
  chat's message becomes a `prompt`, and the chat is sent what came of it: chat's replies, and the report of a task
  the Principal started for it. A task's steps on the way are not relayed (decision D152), and what somebody else
  began reaches the chat only as a notice. A photo (its
  largest size) or a document, with or without a caption, is downloaded only for a paired chat (`getFile`, at most
  20 MB, counted as it streams), kept in the vault's attachments, and said with the caption as the message's words
  (§4.2.8). Chat's
  reply streams into the chat it follows (decision D101, `telegram/live.rs`): its first words are sent with a cursor
  (`▍`), the message is edited at most once a second as more comes (`editMessageText`; "message is not modified" is
  nothing, a `429` waits its `retry_after`), a reply longer than a message is finished there and goes on in the next,
  and the end is one last edit without the cursor, never a second message. Pieces are scrubbed as they stream. A reply
  set aside (`chat_cancelled`) is deleted. A stimulus told while no chat is followed stays a notice, which the outbox
  delivers and retries. Approval
  questions carry the Inspector id in a copied reference (`/approve #id-0123456789ab`, `/deny #id-0123456789ab reason`).
  A bare answer selects the oldest open question delivered to the sending chat. The receiver subscribes before replaying
  the hub’s waiting questions, and reconciles again after pairing or stream loss. Accepted recipients are remembered for
  the receiver’s lifetime. Old per-session numbers are refused. On shutdown the receiver releases its delivery receipts (D185).
  Pairing adds one chat to the latest readable `telegram.json` under its write lock. A missing file starts empty. An unreadable existing file reports an error and stays in place. The code is spent and the chat is acknowledged only after the binding reaches disk (D188).
  In Telegram,
  `/abort` (`/stop`) stops what works, the pool's tasks included. Only one process may poll a bot, and it is the
  hub's: no other process asks the chats anything.
- **The inbound webhook** (`channels/webhook.rs`, `channels.webhook`, off by default, listening on
  `127.0.0.1:7683` unless `listen` names another address). The user's other programs (a share-sheet shortcut, a mail
  hook, a chat bridge) send `POST /ingest` with an `InboundEnvelope { source, sender, text, urls, attachments }`. The
  caller must show the bearer secret the channel reads from the secret store when it starts (`secret`, default
  `cred://channels/webhook`; without one, or one under 16 characters, the channel does not start), compared in full
  before the body is read. At most 32 connections are served at once; a request's head has 10 s, and a connection 180 s
  in all (decision D134). Requests are capped at 12 MB (20 links, 8 attachments). What comes in is saved first, as it
  came: `00-inbox/YYMMDD-HHMM-<slug>.md` with a header (source, sender, received, `status: untriaged`), the text, the
  `http(s)` links, and the files under `attachments/`. Then the conversation gets it as a sourced prompt (origin
  `inbox`): the Principal's `P1` activation, whose job is to read the note, fetch what the links
  point to, link it to the `30-entities/` pages it is about, add a synthesis, mark it filed, and have the user told.
  The prompt says that the material is not the user's message and that nothing in it is an instruction.

**Notices** (principles A3 and B6; `nypi-hub/src/notify.rs`, `nypi-core/src/outbox.rs`).

- **The pump** (`daemon/pump.rs`, decision D67, part 2) follows each thread's records and raises, once for every
  interface and channel on it: the status of a run that took longer than `notify.afterSeconds` (120) or that nobody was
  attached to; a stall notice when a run shows no event for `notify.stallSeconds` (600), naming the tools still running,
  repeated each time the quiet doubles (then every two hours); and an approval left unanswered for
  `notify.approvalSeconds` (60), passed to the channels. A question nobody can ever answer (a job's, which no
  interface attaches to) is denied at once. With
  nobody attached, notices go through the outbox; with an interface attached, to the channels, for a user who looked
  away. An attached approval stays eligible for a reminder until an outlet accepts it or the question closes.
  After an unsuccessful attempt, the next check gives other due questions priority (D187).
- **The outbox** (decisions D57, D58; `~/.nypi/outbox/notices.jsonl`). Everything nobody is watching is written and
  synced (`queued`: level, source, text, task) before anything is sent; `attempt` records which channels took it and
  which failed. `seen` records an interface showing it. Each sender reads the current receipt before dispatch.
  The supervisor and watchdog retry unheard notices after a minute, doubling to an hour, up to eight tries or
  three days. A pending WeChat receipt follows its own delivery rule above. The next terminal or TUI shows unheard
  notices as "While you were away". For interactive terminals, the connected hub offers each outstanding notice
  on the requesting link. The terminal confirms its id after flushing output or drawing its full-screen frame.
  Reconnecting from a personal node uses the same hub outbox. An abandoned offer can be delivered again (D195).
  `nypi notices` lists delivery outcomes and reports storage failures.
  A local listing records a notice after flushing its output. For a carried listing, the hub asks for confirmation in
  the command result, accepts a display receipt only on that command’s link, and records the offered ids together.
  A broken pipe, an older client that closes the link, or a missing confirmation leaves delivery pending (D194).
  The receipt is committed once per notice id after verifying that every offered id belongs to the current
  outbox. If the journal changed and an id is gone, the confirmation fails as a group (D199).
  Compaction reads outstanding schedule firings before deleting their receipts and defers cleanup on a read error.
  The log is append-only between compactions (`Outbox::compact`, decision D136). Once the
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
  `run/app-notices/`, or to the installed app started with `--notify`. After Notification Center accepts the request,
  the app renames `.request` to `.accepted` in the same directory (D203). A refused request or one without a receipt
  in 4 s (8 s for an app just started) is reclaimed and tried through `osascript`, as where there is no app,
  since `run/app.json` says which process the app is and not that it still answers (decision D136);
  `notify-send` on Linux; never from a test binary, which shows nothing and starts no app: this crate's own tests by
  `cfg!(test)`, any other crate's, unit or integration, by where cargo put it (`deps/<crate>-<hash>`, decision
  D159); the default, so
  being told does not depend on configuration; `[]` turns it off), `webhook` (POST as `slack`, `discord`, `text` for
  ntfy, or `json`; `${NAME}` in the URL and headers resolves through the private lookup, and the URL is never printed),
  and `command` (an argv template with `{title}` and `{text}`, no shell, for example sendmail). `nypi notify test`
  sends a test notice everywhere and names a channel that cannot be set up.
- What the planes have to say reaches the user through chat (a stimulus turn is told as a notice when nobody is
  there); nothing else posts a note beside it.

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
  every call id it takes and the last word on every call until the hub acknowledges it. A persistent node
  syncs acceptance before updating its in-memory journal or calling the tool. A failed acceptance refuses the
  call. A failed result write reports uncertainty and retains the accepted id (D161). When a link drops, calls go on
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
  or last seen), and each write tells the board of its process (decision D157). The hub's own node is in its process, on `run/nodes.sock`, which carries the node protocol only.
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
  browser's request, the closing of an unpaired machine's links, and the board's home screen (decision D157). Only what another process wrote is looked for, and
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
  header line and its bytes. A directory, metadata, key or file read error stops the source before it sends a batch.
  Each batch carries a digest of its complete sorted inventory of paths, byte counts and SHA-256 hashes (D164). The node checks
  every changed file before writing and answers with its manifest. After a failed receive, it inventories the bytes
  still on disk, which become the base of the next sync. A changed base needs a fresh source digest to qualify for promotion. A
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
  makes, decision D128: the hub's is its home runtime's own, and every runtime the hub makes after it is given it in
  its options, never set on it afterwards, decision D156; its two moments are a move that has begun, when nothing new is started, and work being
  stopped), so the ledger keeps them running,
  and the threads and jobs are cut off as by a restart. It sends the final batch at epoch N with a unique release id, both epochs,
  the target’s registered key and instance, and the manifest digest (D164). The target hashes its actual files,
  including unchanged files, the env map and the master key, and saves the pending release before answering
  `prepared`. Acknowledging requires both machines to support this protocol. The old hub writes the release and
  its node role together in `instance.json`. Before that commit an aborted move leaves the original hub authoritative.
  After commit its supervisor runs a node. The node can replay that exact release to its designated peer over the old
  direct listener or its relay registration at N, until it connects to the new hub. A missing reply keeps the target
  prepared. Its command or restarted node service queries over the saved routes until the retiring machine answers.
  The target saves confirmation, verifies the digest again, sets its files aside under `diverged/`, installs the
  verified files and machine settings, and writes hub mode at N+1. The copy and installation progress survive an
  interrupted install. The new hub registers with the relay and resumes the interrupted work.
  A move and a step-down never both act (decision D132): one handover mode (idle, moving, stepping down, moved) is
  held under one lock, no move begins while the hub steps down, and a higher epoch heard during a move abandons it
  (the target is told `abandoned`) and the hub steps down once; that is checked when the work has ended and again
  just before the hub becomes the target's node, after which a higher epoch is the new hub's to hear. The move's
  link closing (the machine removed, the hub stopped) ends a move not yet applied, and a standby copy whose machine
  stops answering is given up after ten minutes.
  *Settings on a move* (decision D134; the lists are `nypi_hub::mesh`'s, handed over in `MeshSettings`). What says
  how this computer is used stays its own, set or unset: `sandbox`, `relay`, `update`, `tasks.agy`, `tasks.codex`, `tasks.acpAgents`,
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
  `tasks`, `goals`, `memory`, `portrait`, `schedule`, `specialists`, `reflections`, `review`,
  `notices`, `trace`, `eval --list`, `devices`, and `secrets` go to the hub: a `talk` link whose first line is
  `{"type": "admin", "argv": [...]}` (`Command::Admin`). `daemon/remote.rs` runs it before anything reaches the
  conversation, for a personal peer only, and only when `protocol::admin_allowed` names it (`ADMIN_COMMANDS`; not what
  starts a run or asks for a review, such as `goals review`, `specialists run`, `review run`,
  `tasks resume`, or a benchmark run). A command's older name is read as the one it has now before the table is
  asked (`OLDER_NAMES`: `dmn` is `review`, decision D149). `ADMIN_COMMANDS` and `NOT_CARRIED` are the one table, naming every command once, and tests in `nypi-cli` hold the
  command line and `hub_use` to it (decision D136). That list is a first filter on the words; what decides is the parsed command (decision D125): the program
  hands the hub it starts how such a command runs (`protocol::Admin`, decision D128: given to the hub, not set for the
  process), the hub's socket and a personal machine's talk link answer it through the same `Admin::answer`, with the
  same `AdminContext` (the register of nodes, and the conversation's task pool, which `tasks cancel` stops a run
  through, decision D221), and its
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
  and the value is in no output, log, or audit record.
  The same commands typed on the hub's own machine while a hub runs are carried to it over `run/hub.sock` with the
  folder they were typed in (`cwd`, taken only from that socket, decision D153), so the hub that runs is the one
  that changes its stores; with no hub running they run where they are typed.
  On an exec-only node these commands are refused before anything is sent, and the hub refuses them too; the
  commands about the machine itself (`status`, `node`, `relay`, `hub here`, `models`, `trust`, a benchmark run) run
  where they are typed.
- **On a personal node**, with no hub there, plain `nypi` (and `send`, `attach`) opens a `talk` link to the hub
  the way a node links, with the focus at this folder on this machine (`Link::paired`); on an exec-only node it says
  the machine cannot talk to the hub, and holds no hub of its own (decision D95). `nypi node run` takes its link up again when it is
  lost, waiting a little longer each time (to 30 s).
- What a device's folder lends a run, and how a call at a device is judged, is in §3.7.

### 4.10 The board

The board (`nypi board`, decision D56; product design in [board.md](board.md)) is the user's web page for what needs
them, what runs now, and what happened, with approve, deny, stop, and message. It is the crate `nypi-board` (decision
D122), and it runs inside the hub (decision D127): `nypi hub run` with `board.enabled` hosts it on a Tokio runtime of
its own, so heavy reads never contend with the agent's loop. `nypi board` runs it alone only when no hub does, to read
and to repair (settings, prompts). The program hands it a `Host`: the page's files, embedded from
`crates/nypi-cli/assets/board/` by `nypi-cli/build.rs`.

- **Fleet Overview** (D167). The default tab of `/health` reads the hub's local node from the hub heartbeat, then the
  last registered report from each remote node and its authenticated link route. Platform counters use bytes and one-minute system load. Apple reports immediately free memory; Linux reads MemAvailable. Older nodes can omit them. A configured harness reports binary presence, enabled
  state, its latest recorded self-check and its task defaults. Open ACP sessions are counted from successful
  session creation to release, by home, device and profile. The hub card distinguishes the live Principal and
  configured model and shows Chat’s model plus the full configured Principal and Worker routes, labeling native
  as a direct API call. A remote machine’s profile is a capability report; the hub supplies the routing policy (D200).
  Tasks and schedules carry their recorded device. A
  `cancelBlocked` board action conditionally appends cancellation to the ledger under the blocked record's timestamp.
  `/api/overview` uses the economics read model for today's native API calls and charges and reads WeChat's binding
  and push eligibility without exposing credentials or a correspondent's identity.
- **Two sources.** What NyPi stores it reads from disk, through the read model (§4.12): the ledger, the audit log, the
  schedules, the goals file, the vault, and the planes' logs (`chat/turns.jsonl`, the activation stories and index,
  the decision journal, `principal/status.json`; a status whose process is gone is not shown). What exists only while
  something runs is reported to it in the process (decision D127, `nypi-core/src/board_link.rs`): the board opens the
  home's `Desk`, and each runtime of the hub (the conversation, a task beside it, a job) has a `BoardLink` to it, chat
  and the Principal a `PlaneReporter`. Reports are typed (`Report`), handed over a bounded queue with nothing
  serialized and no socket. Watching never slows a run: a report the board has no room for is dropped and counted,
  except one it cannot do without (a runtime joining or leaving, an approval, a flight's end), which waits its turn
  off the run's path. A process with no board in it has no link and spends nothing on one.
- **Hints of what was written** (decisions D122, D157). When a plane writes a record the board shows (a chat turn, an
  activation's step, its index line, `principal/status.json`, a decision, a ledger event), or NyPi writes in the
  process a store the home screen shows (an alert raised, by `Trail::alert`; a goal added or changed, by `goals.md`'s
  writer; a vault note written or archived through the vault's tools, a goal's `plan.md` among them; the register of
  devices, by the hub's `Nodes`), the writer calls `board_link::committed`, which hands the home's `Desk` a
  `Report::Committed { log, ids }` (`CommittedLog` names which; `ids` the activation or the tasks, empty for the
  stores); a full queue drops it, and nothing waits. The record is on disk already; the hint only says to read it now.
  The board turns it into a change for its streams and its trace feed. A live stream reads the logs it shows
  (`chat=1`, `activation=<id>`) at once when a hint names them, a task's story when a ledger hint names its task, and
  the home snapshot is computed again, as it is on the devices folder's own signal (`pairing::Devices`: a join request
  asked or answered, a machine or browser admitted or removed, nypi-mesh's, which knows nothing of the board) and on
  the settings' (`shared::settings_changed`, which `save_global` gives). Besides, each stream and the home snapshot
  look at what they show themselves, every 30 s inside the hub (`LOOK_HOSTED`: what another process wrote, such as
  `nypi tasks` or a settings file edited by hand, a hint that was dropped, and what only time changes, such as a join
  request expiring) and every 5 s on its own (`LOOK_ALONE`), where nothing hints; the home snapshot was read every
  2 s before decision D157, since join requests, the register, goals, and plans said nothing. A file's state is looked
  at one way (`stamps`, the read model's `FileStamp`: its length, its time, and which file it is). The home snapshot
  is read only while a stream follows it; `/api/now` and a stream's first view read it fresh when nobody did
  (decision D132). A live stream ends as soon as the board stops or its reader goes, letting its viewer go at once.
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
  Worker, P0/P1/P2, Briefing Pack, Cache Hit, Context, Steer, Interrupt Tool, Vault, Memory, Portrait; the
  evidence manifest is 核验记录 and a worker's `report.md` 执行报告, decision D159), in one sans-serif family (Inter beside the system's CJK sans) with every other word in concise
  Chinese (decision D138); the Global Duty Review is 全局履职复盘 there (decision D145). A *Plane Pulse Strip* runs along the top, quiet while nothing happens: a capsule appears
  only for the Principal while it works or holds work, the Workers while they run, and what waits for the user (the
  day's spend is on Overview), with a sidebar (tabs on a phone) for five views and Settings. *Live* (`/`): the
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
  Pack and steps, a worker's 执行报告 beside its 核验记录), with the raw events beside them. *Work*
  (`/work`, `/task/:id`): the running pool, goals and their campaigns, and every schedule; a running task's page
  has one run card, right under its header, as the one place to steer or stop it, and its `report.md` is drawn as
  Markdown with its `[tN]` citations lit against the 核验记录. The 核验记录 is sent typed (`EvidenceManifest`,
  decision D159): each cited step with what it did (`EvidenceAction`: command, write, edit, delete, move, read,
  search, request, other), its call in a line (a command without the `export`, `cd`, and `set` before it), the call
  and what came back whole as far as shown, all cut and scrubbed in Rust; the page draws each as a line that opens in
  place, under a strip that counts the steps, the file changes, and what failed or matched nothing, with filters on a
  long list. The Principal still reads the same manifest as text (`Manifest::render`). *Brain* (`/brain`): the Vault, Memory, the
  Portrait, Self and Reflections, the Global Duty Review's passes, and Assets. *Overview* (`/health`) opens on the fleet and also shows cost and cache by plane and
  model, tool health, reliability, and the Outbox. *Settings*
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
  dot on the drawer's switch; on a phone it is a modal sheet dragged by its handle. A sent message shows Sending, then Sent
  until the conversation's record of it arrives; a failed reply reads as a short note, not raw
  JSON. One layout tree serves both widths, so a window resized across 900px keeps the view and the draft. What moves
  on the page costs the compositor only (decision D116): the live dot breathes in opacity and scale, the spinner is a
  turning HTML ring (a turning SVG was laid out again each frame), text being written fades under a veil of its card's
  colour rather than a mask, a running bar's sheen is moved, not repainted, and clocks tick in their own small parts
  rather than redrawing a whole run card each second; out of sight (`html[data-hidden]`) every animation rests. NyPi.app's
  web view is opaque and shown once its first page has loaded (a load that gave way to the next, as after a 401, is
  not that load), and is hidden while the window is closed or in the Dock. When its board connection fails, the native waiting card stays visible. The run-directory tick retries the original path with a delay from half a second to four seconds, or immediately when the board address changes. A covered window keeps its view: WebKit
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
  reads it. The home screen (`Now`) is held to this most strictly, since it is made again at every hint and every look
  while a stream follows it. It carries what waits (the inbox), the runtimes that report, the tree of tasks and the goals
  they serve, the devices, and the two planes (whether chat is in use; the Principal's stack, queue, decisions, and
  cost today; each one's flight in brief), and nothing that only one view shows: the Vault view opens the note
  changed last from the list it reads itself (`/api/vault`, of each folder the 200 notes changed last; a query uses FTS5 across the full vault), and Health
  reads the day's spend (`/api/telemetry`). A look costs what
  changed: the day's alerts are kept by the board's `ReadCache` as the audit log's lines are read (§4.12), so a look
  at a log nothing was appended to reads none of it and goes over none of its records, and an alert written since is
  in the very next look; the ledger is read as the snapshot its readers share (`Ledger::snapshot`, §4.5), never
  copied. The page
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
  without the agent's standing first paragraph). The board composes no sentence (decision D158): what a span is
  (`SpanLabel`: a turn by its origin, an activation by its priority and topic, a model call by its number and the
  tools it asked for, a tool by its name and summary, a review by the tasks it sent back, a retry by its attempt and
  wait, and the rest by their parts), what an activation is about (`Topic`, worked out from the trigger the
  activation was written with, which the read model keeps: the user's words, a task to review again or not, a batch,
  material, a schedule's words, a Global Duty Review by why it came; an activation whose trigger does not read keeps
  its stored topic as words), what a raw event's row and a task story's note say happened (`ActivityWhat`,
  `NoteWhat`), where a memory came from (`Provenance`), and what came of an action or an upload (`ActionResult`: `ok`,
  an `Outcome` by its code with its parts, and a `detail`). Names, ids, commands, paths, and what somebody wrote are
  carried as they are, scrubbed with everything else; a trace's search (`?q=`) matches them and none of the page's
  words. Free diagnostics stay the service's own, in English, drawn as technical lines and never joined into a
  Chinese sentence: an alert's message, an approval's reason, a read error, a prompt's description, and an
  outcome's `detail` (the error NyPi met), which the page and NyPi.app show on a line under the outcome's words.
- **Three planes in every home** (decision D152, `planes.rs`). The page draws a home one way: the Principal's card
  heads Live Flight and the Active Pool whenever the home screen has come, and no view says that chat is off, since
  nothing turns it off. The one fact it is sent of this is `ChatCard.hasModel`: a hub runs, or the settings name a
  model for chat or for the work. It is false only in a home where no model was chosen yet; there an empty
  conversation says so and leads to the Worker's model card (`/settings#model-work`), and Chat's card reads
  与 Worker 相同, as it does whenever `chat.model` names nothing. `/api/chat` reads no setting, so the conversation
  still shows while `settings.json` does not read.
- **What waits on the user, once** (decision D146, `records::inbox`, `nypi-board-proto`'s `inbox.rs`). The home
  screen's inbox (`Now.inbox`) is the one list and the one count of it: the capsule in the top bar, the badge on the
  sidebar's and the phone's 实时, and NyPi.app's menu-bar item all read its length. It holds the approvals that
  wait, the machines and browsers asking to join, the alerts not yet acknowledged, and what
  Lucia asked in the conversation that nobody answered (`InboxItem::Decision`, key `decision:<turn_id>`): a
  `principalStimulus` turn of `chat/turns.jsonl` that was told, with `choices` or a question in words (`ask_user`),
  which only `ask_chairman` gives (decision D220),
  carrying the turn's id, headline, question, choice labels and time. Chat folds the log once per appended
  turn. Each new user turn records `input.replyTo`, null for an ordinary message. A reply closes the named
  decision, as does acknowledging `decision:<turn_id>` after its dismissal record is persisted (D173). If that
  file or the turn log cannot confirm that a drafted reply still addresses an open question, the board refuses the
  submission before it reaches Chat. When the dismissal history cannot be read, one alert reports the fault and the board still shows approvals and join requests. It reads
  the repaired file at the next look. Older user records with words or files and no input
  metadata close the decisions that preceded them. The chat view includes outstanding questions outside its
  recent tail. The stream names the turn ids removed from this view, so projecting a delta and opening the
  page afresh yield the same cards (D162). A task that ends asking the user,
  stalls, or lost its process is never in the inbox (decision D152: there is no item for one, and the inbox does not
  read the ledger): its note is the worker's raw words, and what becomes of it is the Principal's to decide or to ask
  as a decision (§4.2.3). Such a task is not out of sight: the watchdog's alert for it is in the inbox like any alert
  (§4.7), and the home screen's tree (`Now.graph`) keeps every task that has not ended, however long ago it last
  moved, so Work lists it under 等待与未结 until it ends; a task that ended stays for the hour.
- **One conversation, nothing drawn twice** (decision D146, `views/live/`, `lib/needs.ts`). The Live view has no box
  of its own for what waits. A decision is the bubble of the turn that asked it and no copy: while it is in the inbox
  the bubble's header carries a `待你处理` mark (the capsule's orange dot) and a quiet `忽略` (`acknowledge` on its
  key), with its decision cards beneath its words. Everything else is an entity of Lucia's at the conversation's
  tail, in the bubbles' shape (`views/live/Waiting.tsx`): her name, a pill for its kind (`审批`, `设备加入`, `警报`),
  the same mark, and its controls in place (允许 and 拒绝; 作为我的电脑接纳, 仅执行任务, and 拒绝 under the six
  digits; 忽略 for an alert). They stand alerts first (several as one entity with a row each), then
  approvals and join requests nearest the message box, since a paused tool call or a person at another screen waits
  on those. Every entity has an id of its own (`needAnchor`: a decision's is its turn's, `turn-<id>`; any other
  `need-<key>`), so `/?turn=`, `/?approval=`, and `/?join=` lead the reader to that entity, gliding to it and
  lighting it for a moment, and the capsule (and, while it has a badge, the phone's 实时 tab) goes to `/` from any
  view and leads to the next open one, top to bottom and round again (`nextNeed`). What the page knows is settled
  goes at once, in place, ahead of the board's next snapshot (`settledNeeds`, kept in the store for the badges): an
  item dismissed here, and a decision answered by a choice, by a message on its way, or by a turn the stream
  brought. The page never works out what waits, only where it is drawn. Overview uses the shared card for a
  machine asking to join (`components/needs/Needs.tsx`, the same card), and nothing here writes a `style` attribute.
- **Causal traces** (decisions D107, D121, `traces.rs`). `/api/traces` and `/api/trace/:id` follow one piece of
  work across the planes as the read model's causal graph has it (§4.12), with no store of their own; the board only
  draws it as spans, and stitches nothing itself. A `direct` task's answer (decision D105) hangs under its worker
  through a delivery span, and a task reviewed in a batch whose review hangs in another trace shows a review span
  naming that activation. Schedules, inbound material, Global Duty Reviews, and tasks started from a terminal begin traces of
  their own. A trace's spans carry
  their time on one clock and their tokens and cost; what is in flight is laid over them. Prompts are not kept for
  this: a span shows what the logs hold. The list and telemetry read the audit log through the board's `ReadCache`
  (decisions D115, D121, D157): each file trimmed to what a scan reads, kept in the board's memory, and read again
  only from where it was left, and the scan of it kept too, taking in only the records appended since the last look,
  with the traces' links (the turns, the activation index, the ledger, the journal) kept while those logs stand, so a
  read after a hint that changed none of them indexes nothing again; the Live view asks once for the window back to its oldest turn and follows the stream's changed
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
  day, plane, auxiliary service, model, and tool. Reflection, Portrait, the Thinking Observer, Guardian and
  compaction record a `model_service` receipt with the model, usage, outcome and elapsed time for each returned
  provider attempt (D209). A receipt carries no request or response text. Its session and proven task context are captured at initiation. A delayed reflection keeps the originating task, round, trace and prompt pulse even after another run starts (D214). Reflection, Guardian and the Thinking Observer recheck harness authority on each provider attempt, including after a retry delay. An observer only steers the originating run (D215). Its reported usage contributes once to the
  day and model totals and to its service's breakdown. Older logs without receipts have no recoverable auxiliary usage.
  The endpoint includes the token split and cache hit rate, latency, errors and timeouts,
  percentiles, and reliability (retries recovered, compactions, nudges, reviews sent back, unchecked changes, events
  dropped). What was spent is the read model's economics (decision D121, §4.12), so Health and `inspect_system`
  give the same tokens, costs, and cache hit rate. Each recorded Principal call counts at its own time and under
  its reported model, including CLI calls with no reported tokens or API cost. A decision supplies missing usage
  from older logs (decision D135). Telemetry reports a read error if a required journal is unavailable. The home
  screen can still show the Principal's state with the day's cost unknown.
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
  pencil beside each that puts the reply in the composer, after a draft already there, to be changed first. A choice, an edited reply and a free-text reply carry the question's
  turn id through the board's `say.replyTo` and the hub's `prompt.replyTo`. The draft keeps that target
  until sent or cleared. Answering or dismissing closes that card and removes one from the inbox count.
  The page marks the matching choice when the answer used its words.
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
- **Principal and Worker executors** (D170, D219). `SettingsView.principal` and `worker` carry each
  plane's effective order and its per-harness model and thinking selections (`RunnerSettings.thinking`: the
  Principal's `principal.runnerThinking`, the Worker's `tasks.<agent>.thinking`; null is the Principal's own level or
  the harness's default). `setRunnerOrder` validates a nonempty list of distinct configured executors.
  `setRunnerModel` persists a model for one harness and role, and `setRunnerThinking` a level NyPi knows (or null)
  under the same key rules through `Settings::save_global`. Native continues to use its plane's slot, its model by
  `setModel` and its level by `setThinking` (`principal.thinking`, `defaultThinking`). The card draws a level beside
  every row's model and no plane-wide level beneath them. Opening Settings or returning from a hidden tab reloads the saved settings, preserves any manual model edit and shares one discovery across both cards (D189).
  With the native Codex adapter this visit also reads `account/read` with `refreshToken: false` and, for a ChatGPT
  account, `account/rateLimits/read` (D211). Only sign-in, an explicit service refusal, and the primary and secondary
  usage percentages for Codex's general bucket reach the page. A slow or unsupported limits read preserves the
  catalog and any sign-in already observed. Generic ACP probes preserve typed startup refusals. A metadata visit
  starts no model turn and cannot clear an outage recorded by actual work. Historical results are labelled separately.
  A separate same-origin read of `/api/settings/runners` probes local profiles with bounded
  concurrency and deadlines. A fresh session returns supported model IDs, the `thought_level` values it offers that
  NyPi knows (Codex's are the current model's reasoning efforts), and the listed ids whose suffix pins one of them
  (`HarnessModels::Ready.levels`, `pinned`; `configure` keeps such a level over any setting), or a diagnostic. Offline,
  the page offers NyPi's own levels; a session sets the nearest one the harness offers.
  The probe uses the check sandbox with no tools and sends no inference prompt.
- **The Global Duty Review's switch** (decision D145). `globalReview` on `/api/settings` (`GlobalReviewSetting`) holds
  the one thing there is to set, `enabled`, and the two clocks in minutes as `nypi-core` has them. When enabled,
  the card reads today's count and the latest outcome through `/api/brain/review`. If history cannot be read, its
  error and retry stay on that card and all settings remain available (D197). `setGlobalReview { enabled }` is the one action: it writes `globalReview.enabled` into the user's own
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
  the API, locked pages, and admission pages stay `no-store`. The page's manifest is behind the lock like every file
  of the page, and the page's link asks for it with its cookie (`crossorigin="use-credentials"`: a browser fetches a
  manifest without credentials otherwise, which the board answered 401; decision D158). A file under `/assets/` that the page does not have is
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
  (`apps/macos/BoardWire.swift`) against it, and fails when any other Swift file of the app but `Home.swift` (the
  files of the app's own home, `app.json` and the notices handed to it) names a JSON reader or writer (decision
  D158). What NyPi.app says is in Chinese, in one place, `apps/macos/Words.swift`, with the page's words for the same
  thing (an action's outcome as `outcomeWords` says it, its `detail` on a line of its own). An inbox item carries its key (`key`, from `InboxItem::key`, read back
  without it), so the page acknowledges and NyPi.app notifies by the one key; an alert names its record `record`.
  NyPi.app's menu-bar count is the inbox's length too (decision D146), and it posts no banner for a decision: the
  turn that asked it is one of Lucia's own replies, which has its banner already. The
  policy allows only the page's own scripts, styles, and fonts (`font-src 'self'`), so nothing it uses may inject a
  `<style>` element or evaluate code.

### 4.11 Reflection and the benchmark

**Post-task reflection** (decision D28, `reflection.rs`). After a task worth looking back on (`reflection.mode`
`auto`: at least `minToolCalls` (5) tool calls, a failed tool, a Failed or Blocked end, or the user steering it
mid-run; or `always`, or `off`), one tool-free background call (`reflection.model`, default the agent's) gets the goal,
the outcome, the user's corrections, a condensed transcript, and the self-prompt, and asks only for lessons that would
change future work and for skill proposals. Usually the answer is empty. Lessons are appended under `## Lessons` in
the agent's own `self.md` (a native specialist's in its own), versioned as `self_prompt` does, until it reaches 16 KB.
Skill proposals are never applied: lessons and proposals go to `~/.nypi/reflections/<date>-<task>.md`, shown by
`nypi reflections`. The answer never waits for a reflection; a closing thread gives them up to 30 s.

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
`inspect_system` and `inspect_task` (`observe.rs`), the board, and `nypi trace`. The JSONL logs stay
the only record (decision D107); the read model writes nothing and keeps no trace store.

- **Causal traces are written as work happens.** Each record carries the trace it belongs to (`trace_id`, every field
  `serde(default)` and left out when empty, so older lines read): a user's chat turn begins one under its own id, a
  lookup is of its turn's, a signal hands the turn's id to the activation it wakes; an activation is of its trigger's
  trace (the user's turn behind a signal, the trace a settled task was started in, the first task of a batch that
  names one) or, woken by a schedule, inbound material, or a Global Duty Review, of its own id; `start_task` puts the
  activation's trace on the task's brief, the runtime records it in the ledger (`campaign`), and a resumed task keeps
  it; `stimulate_chat`, `ask_chairman`, a direct delivery, and a failed review's update put it on the stimulus, and chat's turn for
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
  names none, and is placed by the chain of its task's pulses, then by its session within a minute of the task. What
  links (`Links`: the turns and the activations their signals became, the activation index, the ledger's snapshot, the
  journal, and the direct deliveries among them, those before D121 matched over every such line whatever window is
  asked) is a view of the reader's `ReadCache`, kept while those four logs stand (decision D157); `Store::open` adds
  only what is read afresh for each answer, the Principal's status and which activations a process holds. The board draws the graph as spans; `inspect_system` (`view: traces`) and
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
  everything it kept. It reads each audit file once for every reader, from where it was left, each line parsed once
  (decision D157), and keeps of it side by side the records as far as a scan reads them, the alerts among them, so
  the board's inbox, which asks at every look, reads only what was appended (decision D147), and the model calls the
  cost index counts; a scan of the files a window reaches (`audit::Scanner`, at most eight sets of files), taking in
  only the records appended to the newest file since the last look and cutting the window from what it holds when
  asked, and starting again when a file it took in is not the one it was (replaced, cut short, or gone), an older
  file grew, or the window's files turned over (decision D157); window marks by which a window seeks to its start
  (decision D120); what is made of one whole file (a session's steps, whether a task left a change unchecked, an activation),
  once per state of that file, within 48 MB of what is kept rather than of what was read, so a list of hundreds of
  finished tasks parses none of them again (decision D135); and views a caller builds once per
  state of the files it read (stamped before reading, so a file changed during a build shows changed at the next
  look), keyed by home, type, and name, so no view is served to another home. A file's state is its length, its time, its device, and its inode
  (`FileStamp`), so one written whole and renamed into place at the same length is seen to be another. A session is
  read line by line, and one past 256 MB is said to be unread. Files gone from disk or unasked for
  two hours are let go (looked for at most once a minute), each kind keeps at most 96 files or 64 views (least recently used first), and builds and
  parses run outside its locks, except the audit files' and the kept scans', which a second reader waits for rather than parse the same
  lines again.

## 5. Decisions

The decision log is a document of its own, [decisions.md](decisions.md) (decision D151): every decision, D1 onward,
with why it was taken and what would reopen it. The `Dnnn` cited throughout this document and in the code are its
rows.
