# NyPi Plan: Two-Stage Chat Reflex, Zero-Arg Principal Handoff, Deep Internal Observability, and Clean Bubbles with Evidence Attachments (D114)

This plan builds on `main` (post-`D113`, including the D113 latency/caching changes in the working tree). Live usage
showed three linked pain points in the Chat plane:

1. **Slow time-to-first-token (TTFT) and silent tool storms**: Before the user sees a single character, Chat synchronously
   awaits `valve.consider()` (up to 2 s of remote Gemini embedding on any message > 12 chars without typing prefetch),
   carries 14 tool schemas (including stale `start_task` hints in `introspect.rs`), runs its read-only tools serially
   (`ExecutionMode::Sequential`, plus `MemoryTool::execution_mode() == Sequential`), and takes two LLM round-trips when
   calling `signal_principal` (which does not set `terminate = true`). Fast models also frequently trigger
   `MALFORMED_FUNCTION_CALL` when mixing prose with tool calls or drafting long JSON `topic` strings.
2. **Chat drafting Principal briefs**: `signal_principal` forces the fast model to synthesize a `topic` ("goal,
   constraints, open possibilities") and `urgency`. This adds latency, causes malformed JSON tool calls, and introduces
   anchoring bias — even though the flagship Principal already receives the verbatim `<conversation>`, `focus`,
   `<situational_radar>`, and `<briefing_pack>`. Meanwhile, Chat lacks visibility into NyPi's own internals (task
   dossiers/steps, Principal activations, traces, health/alerts/approvals, economics, live config), forcing unnecessary
   escalations into the heavy `high`-thinking Principal.
3. **Technical clutter inside chat bubbles**: `chat.md` and `chat-stimulus.md` command Chat to keep every number, path,
   and `[tN]` citation verbatim inside conversational text, and `deliver_direct` dumps up to 6,000 chars of raw worker
   output into `Stimulus.must_convey`. Because `Stimulus` and `ChatTurn` have no dedicated attachment/evidence channel,
   chat messages become walls of technical detail instead of clean human prose with inspectable artifacts below.

Design direction (tracing to Principles A1, A2, A4, A5, B1, B2, B5, B6, and Decisions D82, D84, D86, D87, D88, D101,
D105, D106, D107, D108, D113):

- **Keep three planes** (no fourth plane). Inside Chat, split execution into **Stage 1 (Instant Reflex: zero tools, pure
  text streaming, 0 ms pre-LLM memory recall, < 2 s TTFT SLO)** and **Stage 2 (Parallel Read-Only Investigator: invoked
  only on demand via `[[LOOKUP]]`, owning all read-only & new framework-observability tools without polluting Stage 1's
  history or prompt cache)**. Render Stage 1 + Stage 2 as **Style 1 dual bubbles** (a brief expectation bubble followed
  by the lookup answer bubble, matching the Principal async reply rhythm cleanly across Board, Telegram, TUI, and CLI).
- **Zero-arg Principal handoff via trailing text markers** (`[[PRINCIPAL]]` / `[[INTERRUPT]]`, streamed through a
  zero-latency `MarkerFilter`, completely removing the `signal_principal` tool and `topic` drafting).
- **Clean conversational bubbles with zero `[tN]` in prose**, moving full reports, Harness Evidence Manifests, Vault
  notes, and Chat lookup sources into a structured **Attachments & Evidence Strip** directly under the message bubble
  (inspectable in the Board's Inspector Drawer, while preserving strict `[tN]` + Evidence Manifest verification between
  Worker and Principal).

Execute all sections below as one clean, well-tested commit (`D114`), updating `docs/architecture.md` (body §4.2.2,
§4.2.3, §4.10 where behavior changed, and decision `D114` in §5), `docs/roadmap.md`, `docs/overview.md`, and
`AGENTS.md`, and archiving `docs/d114-chat-reflex-and-clarity-plan.md` into
`docs/plans/d114-chat-reflex-and-clarity-plan.md` in the same commit.

Strict hygiene rule (Decision D97): never include any personal domain, IP address, gateway name, username, or local home
path in code, tests, comments, or docs; use RFC 2606 names (`nypi.example.com`, `api.example.com`) and neutral
placeholders only. Note: if the working tree contains uncommitted `D113` changes, inspect `git status` first and keep
scope clean per the user's commit instruction.

Every check must pass before finishing:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (zero external network calls; faux providers and local mock servers only)
- `(cd crates/nypi-board-ui && npm run typecheck && npm test)`
- `./scripts/build-board.sh && cargo build`

---

## 1. Zero-Wait Chat Hot Path, Trailing-Marker Protocol, and Two-Stage Chat Architecture

Traces to Principles A5 (Priority Response), A2 (Comprehensibility), A6 (Parallelism), and B6 (Never-Silent Chain).

### 1.1 Zero-wait Memory Valve on Chat's hot path (`crates/nypi-core/src/valve.rs`, `crates/nypi-core/src/chat.rs`)

Problem: `chat.rs:913-923` awaits `valve.consider(text, &agent.messages)` before starting the LLM stream. For any
message longer than `SHORT_MESSAGE_CHARS` (12) without a cached draft vector (Board and Telegram never emit `typing`
pulses), `valve.rs:346-356` makes 1–2 remote Gemini embedding calls with `EMBED_TIMEOUT = 2s`.

Changes:

1. Add `pub fn consider_now(&self, text: &str, transcript: &[Message]) -> Option<ValveDecision>` to `MemoryValve` in
   `crates/nypi-core/src/valve.rs`:
   - Synchronously checks `!self.settings.enabled || text.trim().is_empty()`, snapshots `self.store.snapshot()`, and
     ranks using `self.prefetched_vector(text)` (if a typing draft already cached it) + local in-memory BM25
     (`self.ranked(&memories, text, vector.as_ref())`), plus `keyword_form(text)` BM25 merge when present — **zero
     network calls, 0 ms embedding wait**.
   - Calls `decide(...)` and `self.store.record_recalls(...)` identically to `consider()`.
   - Keep `async fn consider(...)` intact for Worker runtimes (`runtime/run.rs`) and `preview(...)` for typing hints.
2. In `crates/nypi-core/src/chat.rs` (`Module::answer`), replace `valve.consider(text, &agent.messages).await` with
   `valve.consider_now(text, &agent.messages)`.

### 1.2 Enriched 0 ms `<runtime_status>` snapshot (`crates/nypi-core/src/inspector.rs`, `crates/nypi-core/src/task_pool.rs`, `crates/nypi-core/src/chat.rs`)

Give Stage 1 immediate awareness of waiting approvals and recent alerts without calling any tool or busting the system
prompt cache (D113 keeps `<runtime_status>` on the per-turn user message):

1. In `crates/nypi-core/src/inspector.rs`:
   - Add `recent_alerts: Mutex<VecDeque<Alert>>` (capped at 20 entries) to `Inspector`.
   - In `Inspector::alert(&self, alert: Alert)`, push a clone into `recent_alerts` before sending on `self.alerts`.
   - Add `pub fn recent_alerts(&self, limit: usize) -> Vec<Alert>` returning up to `limit` newest alerts (oldest-to-newest
     or newest-first, clearly documented).
2. In `crates/nypi-core/src/task_pool.rs`:
   - Add `pub fn waiting_approvals(&self) -> Vec<(Option<String>, crate::inspector::ApprovalEvent)>` collecting
     `waiting_approvals()` from `self.0.own.inspector()` (with `None` task) and from every active `Lane::Beside`
     runtime's `worker.inspector()` (with `Some(task_id)`). (Note: `TaskPool` already funnels all beside-runtime alerts
     into `own.inspector().alert()`, so `own.inspector().recent_alerts()` covers every lane.)
3. In `crates/nypi-core/src/chat.rs` (`RuntimeStatus` & `render_runtime_status`):
   - Add optional `approvals: Option<String>` (1 line per pending approval: tool + summary, capped at 5) and
     `alerts: Option<String>` (last 3 recent `Warning`/`Error` alerts within the last hour, one line each, scrubbed
     through `self.scrubber`).
   - Omit both sections when empty so quiet turns stay tiny.

### 1.3 Trailing control-token protocol & zero-latency streaming `MarkerFilter` (`crates/nypi-core/src/chat.rs`)

Replace `signal_principal` with lightweight trailing text control markers parsed and stripped by code:

1. Define:
   ```rust
   #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
   enum HandoffAction {
       #[default]
       None,
       Lookup,
       Principal { interrupt: bool },
   }
   ```
   Recognized trailing tokens (case-insensitive, allowed optional leading/trailing whitespace/newlines at end of reply):
   - `[[LOOKUP]]` → `HandoffAction::Lookup` (allowed in Stage 1 only; if emitted by Stage 2, strip and treat as `None`
     to prevent infinite lookup loops)
   - `[[PRINCIPAL]]` → `HandoffAction::Principal { interrupt: false }`
   - `[[INTERRUPT]]` → `HandoffAction::Principal { interrupt: true }`
2. Implement `MarkerFilter` for live streaming inside `run_once`'s forwarder:
   - Holds `pending: String` (at most ~32 bytes).
   - `push(&mut self, delta: &str) -> String`:
     - Appends `delta` to `pending`.
     - Computes the longest suffix of `pending` that could still be the start of `"\n[[LOOKUP]]"`, `"\n[[PRINCIPAL]]"`,
       `"\n[[INTERRUPT]]"`, `"[[LOOKUP]]"`, `"[[PRINCIPAL]]"`, `"[[INTERRUPT]]"` (including trailing whitespace/newlines
       before `[` only while a `[` or trailing newline is at the tail).
     - **Critical TTFT invariant**: normal prose characters (anything not ending in whitespace/`[` matching a marker
       prefix) are emitted **immediately on the same chunk with 0 ms holdback**.
   - `finish(self) -> (String, HandoffAction)`:
     - Inspects `self.pending`: if it matches a trailing marker (optionally preceded by whitespace/newlines), returns
       `("", action)` (stripping the preceding blank line too); otherwise flushes `self.pending` verbatim with
       `HandoffAction::None`.
   - Also provide a pure helper `strip_trailing_marker(text: &str) -> (String, HandoffAction)` used on final
     `AssistantMessage` text and non-streamed/faux replies so `TurnRecord.reply_text`, `ModuleEvent::Replied`, and
     `agent.messages` NEVER contain raw `[[LOOKUP]]` / `[[PRINCIPAL]]` / `[[INTERRUPT]]` tokens.
   - Note for `run_once`: when `MarkerFilter::finish` flushes leftover non-marker text (e.g., a reply that ended with a
     literal `[done]` or trailing whitespace), emit one final `AgentEvent::MessageUpdate { TextDelta }` before closing
     the flight/message so no characters are ever lost. And rewrite `AgentEvent::MessageEnd { Message::Assistant(..) }`
     text blocks with the stripped text before forwarding to interfaces!

### 1.4 Two-Stage Chat execution & Style 1 dual bubbles (`crates/nypi-core/src/chat.rs`, `crates/nypi-core/src/config.rs`, `crates/nypi-core/src/live_settings.rs`, `crates/nypi-hub/src/chat_loop.rs`)

1. **Settings & live model slots** (`config.rs`, `live_settings.rs`):
   - Add two optional fields to `ChatSettings` (`#[serde(default)]`):
     - `pub lookup_model: Option<String>` (`chat.lookupModel`): model for Stage 2 read-only investigation; falls back to
       `chat.model` when unset.
     - `pub lookup_thinking: Option<String>` (`chat.lookupThinking`): thinking level for Stage 2; falls back to
       `chat.thinking` when unset.
   - Register `chat.lookupModel` / `chat.lookupThinking` in `MODEL_SLOTS` (`crates/nypi-core/src/live_settings.rs`) with
     fallback `"the Conversation model"`, so both hot-reload via `LiveSettings` and appear on the Board's Settings page
     (D106).
2. **`TurnRecord` additions** (`crates/nypi-core/src/chat.rs`):
   - Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub parent_turn_id: Option<String>` (links a
     `"chatLookup"` Stage 2 turn back to its `"userSay"` Stage 1 turn).
   - Add `#[serde(default)] pub ttft_ms: u64` (milliseconds from turn entry to first emitted non-empty visible
     `TextDelta`, or total `duration_ms` if no text streamed).
   - `origin` values are now `"userSay"`, `"chatLookup"`, or `"principalStimulus"`.
3. **Stage 1 (`Module::answer`)**:
   - Stage 1's persistent `Agent` has **`tools: Vec::new()`** (zero tool declarations sent to provider!).
   - Before each turn: `prepare(agent)` follows `chat.model` / `chat.thinking` and loads `chat.md` + `<self>` +
     `<portrait>` (cache-stable).
   - Runs `valve.consider_now(text, &agent.messages)` (0 ms) and attaches `<runtime_status>` (with pending approvals &
     recent alerts).
   - Streams through `MarkerFilter`; records `ttft_ms` on first visible character emitted.
   - Strips marker from the final `AssistantMessage` in `agent.messages` before `trim_history` / `keep`.
   - Logs Turn 1 (`turn_id = c-...`, `origin: "userSay"`, `ttft_ms`, `reply_text: clean_reply`, `signals_fired` if
     `Principal`).
   - Emits `ModuleEvent::Replied { text: clean_reply, pulse, signalled, lookup, stimulus: false }` (add `pub lookup: bool`
     to `ModuleEvent::Replied`).
   - In `crates/nypi-hub/src/chat_loop.rs:486-491`:
     ```rust
     ModuleEvent::Replied { text, pulse, signalled, lookup, stimulus } => {
         let working = signalled || lookup || chat.pool().running() > 0;
         ...
     ```
     This guarantees that `nypi -p`, `nypi send` (`client.rs:152-162`), Telegram (`telegram/mod.rs:402-409`), and
     `nypi-eval` treat Stage 1's expectation bubble as intermediate (`working: true`) and wait for Stage 2's answer
     bubble!
   - Post-reply routing:
     - `HandoffAction::Principal { interrupt }` → wake Principal immediately with `Trigger::UserSignal` (using
       `user_text`, `conversation_slice(&agent.messages)`, `gathered: ""`, `focus`).
     - `HandoffAction::Lookup` → push `LookupRequest { parent_turn_id, user_text, stage1_reply, focus, pulse }` to a
       dedicated `pending_lookup: Option<LookupRequest>` slot in the chat loop (runs right after Stage 1, ahead of
       `Stimulus`, preempted immediately by any newer `ChatInput::Say`!).
4. **Stage 2 (`Module::investigate`, preemptible like `convey_unseen`)**:
   - Spawned inside the chat loop right after Stage 1 whenever `pending_lookup` is `Some` and no newer `ChatInput::Say`
     is queued.
   - Preemption (D82): run inside `investigate_preemptible(...)` with `tokio::select!` watching `inbox.recv()` (same
     pattern as `convey_unseen`). If a new `ChatInput::Say` arrives while Stage 2 is running, set `preempted = true` and
     `abort.abort()`; if Stage 2 had already emitted visible text, emit `ModuleEvent::ChatCancelled`; discard the stale
     lookup (do not re-run it after the user's new message) and handle the new `ChatInput::Say` immediately.
   - Ephemeral `Agent` per lookup:
     - Model/thinking: follows `chat.lookupModel` / `chat.lookupThinking` (fallback `chat.model` / `chat.thinking`) via
       `LiveSettings`.
     - `tool_execution: ExecutionMode::Parallel`!
     - Tools: `inspect_task`, `inspect_system`, read-only store wrappers (`vault_search`, `vault_list`, `vault_read`,
       `memory`, `asset_manage`, `schedule`, `goals`), time-boxed device reads (`read`, `grep`, `find`, `ls`), and
       `web_fetch`. (**No `signal_principal` tool.**)
     - System prompt: `chat-lookup.md` + `<self>` + `<portrait>` (cache-stable across lookups!).
     - Opening user message: compact `<conversation>` slice (`conversation_slice(&agent.messages)`), current
       `<runtime_status>`, and a concise note: *"You already told the user: `<stage1_reply>`. Now gather the facts with
       your read-only tools and reply concisely without repeating your opening sentence."*
   - Streams Stage 2's reply through `MarkerFilter` (only visible text after tool calls streams to user as **Bubble 2**;
     tool calls show quietly in `LiveReply` on the Board while running, and are hidden on terminal/Telegram per existing
     `module == "chat"` filters).
   - **Strict alternating history hygiene**:
     - Do **NOT** append Stage 2's raw `ToolCall` / `ToolResult` messages to Stage 1's `agent.messages`!
     - Once Stage 2 succeeds with non-empty `clean_reply`, merge it into Stage 1's trailing `Message::Assistant` in
       `agent.messages` by appending `"\n\n{clean_reply}"` to its text content (preserving strict `User` ↔ `Assistant`
       alternation for Anthropic, Gemini, OpenAI, and Bedrock, and keeping Stage 1's prefix cache compact and free of
       raw tool dumps), then call `self.keep(&agent.messages)`.
   - **Secondary escalation (`[[PRINCIPAL]]` / `[[INTERRUPT]]` from Stage 2)**:
     - If Stage 2 ends with `[[PRINCIPAL]]` or `[[INTERRUPT]]` (e.g., lookup timed out, hit approval refusal, or
       uncovered a problem needing edits/commands/planning), wake Principal with `Trigger::UserSignal` carrying the
       updated `conversation_slice(&agent.messages)` AND `gathered: gathered(&seen)` (so Principal inherits everything
       Stage 2 already read and never duplicates those lookups!).
   - Logs Turn 2 (`origin: "chatLookup"`, `parent_turn_id: Some(req.parent_turn_id)`, `tool_calls`, `signals_fired`,
     `reply_text: clean_reply`, `ttft_ms`, `duration_ms`, tokens/cost/cache) to `chat/turns.jsonl`.
   - Emits `ModuleEvent::Replied { text: clean_reply, pulse: req.pulse, signalled, lookup: false, stimulus: false }`.
   - Failure fallback (Principle B6): if Stage 2 fails with `StopReason::Error` after retries, escalate `req.user_text`
     to Principal (`Trigger::UserSignal`) and emit a brief candid fallback reply / `ChatFailed { delegated: true }` so
     the user is never left hanging after Stage 1's promise!

---

## 2. Zero-Arg Principal Handoff & Tool-Layer Cleanup

Traces to Principles A5 (Latency), B2 (Specialization), and D82 ("the loss is in retelling at all").

### 2.1 Remove `SignalPrincipal` and fix `introspect.rs` (`crates/nypi-core/src/chat.rs`, `crates/nypi-core/src/introspect.rs`, `crates/nypi-vault/src/tools.rs`)

1. Delete `SignalPrincipal` and `Signal` from `crates/nypi-core/src/chat.rs`.
2. In `crates/nypi-core/src/introspect.rs`:
   - Fix `ReadOnly::definition` (`L235`) and `ReadOnly::execute` (`L259`): replace obsolete `"changes go to a worker
     with start_task"` / `"start a task"` with `"Read only here ({}): for changes, escalate to the Principal with
     [[PRINCIPAL]]."`
   - Fix `Unasked::execute` (`L88`) and `TimeBoxed::definition`/`execute` (`L159`, `L194`): replace `"signal the
     Principal"` with `"escalate to the Principal (end your reply with [[PRINCIPAL]])"`.
   - **Critical parallelism fix**: In `ReadOnly::execution_mode` (`L249-L251`), return `ExecutionMode::Parallel`! (The
     wrapped `MemoryTool` returns `Sequential` for writes, which previously forced `nypi-agent` to serialize the entire
     tool batch whenever `memory(recall)` was called alongside other reads.)
   - **Fast lexical fallback for Chat lookups**: Add a short query timeout (e.g. 800 ms, falling back to lexical BM25)
     for Chat's `ReadOnly` `vault_search` and `memory(recall)` calls (e.g., via a `TimeBoxed` or fast timeout wrapper on
     remote-embedding read tools in `introspect.rs`), so a sluggish embedding endpoint never holds Stage 2 up for 3 s.

### 2.2 Remove Chat-drafted `topic` from Principal intake (`crates/nypi-core/src/principal/mod.rs`, `runner.rs`, `briefing.rs`, prompts)

1. In `Trigger::UserSignal` (`crates/nypi-core/src/principal/mod.rs:88-97`):
   - Add `#[serde(default, skip_serializing_if = "String::is_empty")] pub user_text: String`.
   - Keep `topic: String` populated deterministically by the harness via `one_line(&user_text, 80)` (zero LLM drafting;
     preserves full serde compatibility with existing `activations/*.jsonl`, `stores/decisions.jsonl`, and Board views).
   - Keep `urgency: String` (`"normal"` from `[[PRINCIPAL]]`, `"interrupt"` from `[[INTERRUPT]]`).
2. In `crates/nypi-core/src/briefing.rs:107-108`:
   - For `Trigger::UserSignal { topic, user_text, conversation, .. }`, build `query` from
     `let head = if !user_text.trim().is_empty() { user_text } else { topic };` + `tail_chars(conversation, 800)`.
3. Update `crates/nypi-core/prompts/principal-user-signal.md` and `principal-user-join.md` (and update their
   `placeholders` arrays in `crates/nypi-core/src/prompt_book.rs` to maintain strict 1:1 placeholder parity!):
   - Remove `Topic: {{topic}}` from both templates so Principal derives the true goal, constraints, and plan directly
     from `<conversation>`, `<situational_radar>`, and `<briefing_pack>` without anchoring on a fast-model paraphrase.
   - Update `Trigger::message` (`principal/mod.rs:262-280`) and `Runner::join` (`principal/runner.rs:886-894`) to pass
     only the remaining placeholders.

---

## 3. Deep Framework Observability Tools for Chat Stage 2

Traces to Principle A1 (Observability) and A2 (Comprehensibility). Respects crate layering: implemented inside
`nypi-core`, reading only `nypi-core` / `nypi-vault` stores and handles (never depending rightward on `nypi-hub` or
`nypi-cli`). Every returned string passes through `LiveScrubber` and respects `Protected` (secrets as `cred://` handles
only).

### 3.1 New module `crates/nypi-core/src/observe.rs` (plus `topology.rs` registration)

Register `"observe.rs"` in `parts_of_others` inside `crates/nypi-cli/src/board/topology.rs:1161-1202` so
`the_map_matches_the_source_tree_and_hangs_together` passes.

Create two clean, high-signal, read-only tools (`ExecutionMode::Parallel`, output capped at 6,000 chars and scrubbed
through `LiveScrubber`):

1. **`inspect_task`** (replaces `tasks_inspect`):
   - Schema:
     ```json
     {
       "type": "object",
       "properties": {
         "task_id": { "type": "string", "description": "Optional ledger task id (t-...) or pool key for detailed inspection; omit for an overview of active tasks, recent tasks, Principal queue, and recent decisions." },
         "section": {
           "type": "string",
           "enum": ["summary", "report", "findings", "evidence", "steps"],
           "description": "When task_id is given: summary (default: state, live command output tail, brief, manifest overview), report (report.md or final reply), findings (findings.md), evidence (full Harness Evidence Manifest), or steps (raw tool inputs/outputs; combine with refs)."
         },
         "refs": {
           "type": "array",
           "items": { "type": "string" },
           "description": "For section=steps: specific citation refs like [\"t3\", \"t5\"] to read in full; omit to list every step in one line."
         }
       }
     }
     ```
   - Implementation:
     - Without `task_id`: reproduces and improves `TasksInspect` — TaskPool active tasks (including live running command
       duration and `output_tail`), 10 newest root ledger tasks, Principal active/suspended/queued stack, and 5 newest
       decisions.
     - With `task_id`: resolves against `TaskPool` and `Ledger::new(paths.ledger())`, reads workspace notes via
       `VaultStore` when present, calls `crate::evidence::dossier(...)` for `summary`/`report`/`evidence`, and calls
       `crate::evidence::task_steps(...)` + `crate::evidence::inspect(...)` for `steps`. All heavy disk I/O runs inside
       `tokio::task::spawn_blocking`.
2. **`inspect_system`**:
   - Schema:
     ```json
     {
       "type": "object",
       "required": ["view"],
       "properties": {
         "view": {
           "type": "string",
           "enum": ["activation", "health", "economics", "traces", "config"],
           "description": "What part of NyPi to inspect: activation (Principal stack, recent activations, or one activation's step-by-step story by id), health (waiting approvals, recent alerts, errors, retries, stalled tasks, outbox, DMN budget), economics (token usage, cache hit %, cost, and Chat TTFT by plane/model), traces (recent causal chains across Chat/Principal/Worker, or one trace by id), config (live models & thinking slots, prompt overrides, connected devices & coding harnesses, schedules)."
         },
         "id": { "type": "string", "description": "Optional activation id (a-...), turn id (c-...), or task id (t-...) for activation/traces detail." },
         "hours": { "type": "integer", "description": "Lookback window in hours for health/economics/traces (default 24, max 168)." }
       }
     }
     ```
   - Implementation (all `spawn_blocking`, tail-bounded reads so large audit logs stay fast, all scrubbed via
     `LiveScrubber`):
     - `activation`: without `id`, shows Principal `status().describe()`, 10 newest `activation_lines`, and 10 newest
       `DecisionJournal` rows; with `id`, renders `principal::read_activation(&paths, id)` (trigger, briefing pack items,
       assistant turns with model/duration/tokens/cache, tool calls & results, suspensions/resumptions, nudges, finished
       summary).
     - `health`: lists `pool.waiting_approvals()`, `inspector.recent_alerts(10)`, stalled/blocked/failed ledger tasks in
       `hours`, pending `Outbox` notices count, DMN today's passes/tokens vs. budget (`dmn::PassLog`), and recent
       retry/error/guardian/fabric counts scanned from the last `ceil(hours/24)` audit files.
     - `economics`: aggregates `input_tokens`, `cache_read_tokens`, `cache_write_tokens`, `output_tokens`, `cache_hit_%`,
       `cost`, plus Chat `ttft_ms` (median / max / count) across `chat/turns.jsonl`, `stores/decisions.jsonl`, and worker
       audit `message_end` records within `hours`, grouped by plane and by model.
     - `traces`: lightweight causal stitcher in `nypi-core` joining `chat/turns.jsonl` (including `parent_turn_id` and
       `signals_fired`) + `stores/activations.jsonl` + `ledger.jsonl` (last 15 traces within `hours`, or detailed node
       timeline when `id` is supplied), showing total wall duration, Chat TTFT, plane chain, and errors.
     - `config`: lists every slot in `MODEL_SLOTS` with effective model + thinking level from `LiveSettings` / current
       `Settings::load`, any user prompt overrides in `PromptBook` (flagging any validation fallbacks), connected devices
       and declared coding harnesses from `Place::devices()`, active schedule count, and `tasks.defaultRunner`.

---

## 4. Clean Chat Bubbles (Zero `[tN]` in Prose) & Evidence/Artifacts Strip Under Bubbles

Traces to Principle A2 (Comprehensibility) and A4 (Traceability): decouple concise conversational reporting from full
evidence inspection without weakening Worker ↔ Principal verification (D87).

### 4.1 Auto-attach task IDs and structured artifacts on `Stimulus` (`crates/nypi-core/src/principal/mod.rs`, `runner.rs`, `tools.rs`)

1. Add `ArtifactRef` and extend `Stimulus` (`crates/nypi-core/src/principal/mod.rs`):
   ```rust
   #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
   #[serde(rename_all = "camelCase", default)]
   pub struct ArtifactRef {
       /// `vault`, `file`, or `url`.
       pub kind: String,
       pub label: String,
       pub target: String,
   }
   ```
   On `Stimulus`:
   - `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub task_ids: Vec<String>` (always **ledger task IDs**
     `t-...` so `/api/task/:id` and `nypi tasks show` resolve deterministically).
   - `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub artifacts: Vec<ArtifactRef>`.
   - Keep existing `vault_ref: Option<String>` for backward compatibility.
2. Track ledger task IDs in `Touched` (`crates/nypi-core/src/principal/runner.rs`):
   - Add `pub(super) ledger_tasks: Vec<String>` on `Touched`.
   - In `Activation::of`: push `settled.ledger_task.clone()` for every task in `wake.trigger.settled_tasks()`.
   - In `TaskTool::execute` (`tools.rs`): push `begun.task.0` on `TaskAction::Start` (deduped), and resolve/push the
     ledger task ID on `Continue` if available.
   - In `StimulateChat::execute` (`tools.rs`):
     - Automatically populate `stimulus.task_ids` from `current.work.lock().unwrap().ledger_tasks` (deduped).
     - Accept optional `artifacts` array parameter in `stimulate_chat` schema (`[{ kind, label, target }]`) alongside
       optional `vault_ref`.
3. Refine `Runner::deliver_direct` (`crates/nypi-core/src/principal/runner.rs:265-295`):
   - Set `task_ids: vec![settled.ledger_task.clone()]`.
   - If the task wrote a workspace `report.md`, set `vault_ref: Some(format!("{workspace}/{}", crate::evidence::REPORT_FILE))`.
   - Scrub the worker's answer, keep up to `REPORT_CHARS` in `must_convey` for Chat to synthesize, and **remove** the
     injected `"The full report: nypi tasks show ..."` line from `must_convey` (full report & evidence are now surfaced
     via the attachment channel rather than polluting prose).

### 4.2 Prompt rewrites (all externalized in `crates/nypi-core/prompts/` and registered in `prompt_book.rs`)

Follow `AGENTS.md` prompt rules: plain concrete prose, call the person "the user" (`{{user_ref}}`), no jargon, 1:1
`{{...}}` placeholder parity in `prompt_book.rs`.

1. **Rewrite `crates/nypi-core/prompts/chat.md`** (Stage 1 Instant Reflex charter; placeholders `{{agent_name}}`, `{{user_ref}}`):
   - State clearly that Stage 1 handles live conversation with **no tools** and must answer immediately in natural,
     concise prose (1–4 sentences for routine exchanges; conclusion first; skip filler and technical dumps).
   - Define the three-way routing via trailing markers on their own final line (never explain or mention markers to the
     user):
     - **Direct reply (no marker)**: casual chat, general knowledge, or questions already answered by the conversation,
       recalled memories, or `<runtime_status>` (current tasks, Principal status, waiting approvals, recent alerts,
       devices, date/focus).
     - **Lightweight read-only check (`[[LOOKUP]]`)**: the user wants to inspect something read-only that is not yet in
       context — a task's progress/logs/report/evidence, NyPi's own health/errors/cost/config/traces, a vault note,
       memory, goal, schedule, asset, device file, or public web page. Write **one short, calm sentence** managing
       expectation (e.g. "Let me check that task's logs and recent errors."), then put `[[LOOKUP]]` on the final line.
     - **Action, write, planning, or deep work (`[[PRINCIPAL]]` / `[[INTERRUPT]]`)**: anything that modifies files or
       stores, runs commands, needs credentials/login, investigates a complex bug, plans multi-step work, or weighs deep
       trade-offs. Write **one short, calm sentence** stating what you will do next (never promise results or guess root
       causes), then put `[[PRINCIPAL]]` on the final line. Use `[[INTERRUPT]]` only when the user says stop, cancel,
       wait, or reverses course on an active request.
   - Keep rules on relaying `[The Principal asks you...]` (`SKIP` when already covered, clean conversational prose with
     **zero `[tN]` tags**, no raw file-path dumps or command output unless asked) and ignoring `[task result...]`
     context notes.
2. **Add `crates/nypi-core/prompts/chat-lookup.md`** (Stage 2 Read-Only Investigator charter; register in `PROMPTS` in
   `crates/nypi-core/src/prompt_book.rs` with `placeholders: NAMES`):
   - You are `{{agent_name}}`'s fast read-only investigator following up right after your brief opening message to the
     user. Do not repeat that opening sentence.
   - Call independent read-only tools in parallel in one turn when possible (`inspect_task`, `inspect_system`, vault,
     memory, goals, schedule, assets, device `read`/`grep`/`find`/`ls`, `web_fetch`). Stop after 1–3 fast rounds.
   - If a device read or web fetch times out or requires approval, do not retry: tell the user plainly, or if they want
     background/full work done, say briefly what you found and end with `[[PRINCIPAL]]` on the final line.
   - If your lookup reveals that the request actually needs file/store changes, shell commands, or deep multi-step
     investigation, summarize the takeaway briefly for the user and end with `[[PRINCIPAL]]` (everything you read is
     handed to the Principal automatically).
   - **Output cleanliness**: give a crisp, readable answer (conclusion first, plain language). Do NOT dump raw tool
     output, long file-path lists, raw JSON, or `[tN]` citation markers into the message — your lookup sources are
     automatically attached beneath the bubble for the user to inspect.
3. **Update `crates/nypi-core/prompts/chat-stimulus.md`**:
   - Keep the exact placeholders (`{{kind}}`, `{{activation}}`, `{{headline}}`, `{{facts}}`, `{{ask}}`,
     `{{vault_note}}`, `{{agent_name}}`).
   - Change the closing instruction from *"keeping every fact, number, option, and [tN] citation above"* to:
     *"Tell them now in {{agent_name}}'s voice: lead with the outcome, keep the message crisp and easy to read (key
     conclusion, decisive numbers, options, and recommendation). Do not include `[tN]` citation tags, raw logs, long
     command output, or exhaustive file lists — the full report, notes, and verified evidence are attached beneath your
     message automatically. Only include specific technical details if the user explicitly asked for them. If the
     conversation has already told them all of it, reply with exactly SKIP."*
4. **Update `crates/nypi-core/prompts/principal.md` & `crates/nypi-core/prompts/principal-review-verdict.md`**:
   - Preserve strict `[tN]` + Evidence Manifest verification during Principal reviews (D87 unchanged).
   - Clarify for `stimulate_chat`: put crisp, user-facing takeaways, options, and recommendations in `must_convey`
     (without stuffing `[tN]` tags or raw command output); attach key notes/files/links in `artifacts` or `vault_ref`
     (task reports and evidence manifests are attached automatically from the activation's tasks).

### 4.3 Board protocol, backend attachment derivation, trace stitching, and React UI (`nypi-board-proto`, `nypi-cli/src/board/`, `nypi-board-ui`)

1. **Wire types (`crates/nypi-board-proto/src/planes.rs` & mirror `crates/nypi-board-ui/src/api/types.ts`)**:
   - On `ChatTurn`: add `#[serde(default)]` fields:
     - `pub parent_turn_id: Option<String>`
     - `pub ttft_ms: u64`
     - `pub attachments: Vec<TurnAttachment>`
   - On `StimulusView`: add `#[serde(default)]` fields:
     - `pub task_ids: Vec<String>`
     - `pub artifacts: Vec<ArtifactView>` (`{ kind, label, target }`)
   - Add `TurnAttachment` tagged enum (`#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]`):
     - `Report { task_id: String, title: String, has_report_md: bool, chars: u32 }`
     - `Evidence { task_id: String, verified: u32, unknown: u32, changes: u32, unchecked_change: bool }`
     - `VaultNote { path: String, label: String }`
     - `Artifact { artifact_kind: String, label: String, target: String }`
     - `Lookups { count: u32, tools: Vec<String>, errors: u32, timed_out: u32 }`
2. **Board backend (`crates/nypi-cli/src/board/planes.rs` & `traces.rs`)**:
   - In `planes::chat_view`: load `Ledger` once and derive `TurnAttachment`s for each returned `ChatTurn` (no extra store
     on disk; everything goes through `Board::scrub` as usual):
     - For `principalStimulus` turns: collect `task_ids` from `stimulus.task_ids` (falling back for pre-D114 turns to
       `activation_rows` tasks matching `stimulus.activation`). For each task found in `Ledger`:
       - Emit `TurnAttachment::Report` if the task has a `report.md` in its workspace or a recorded answer (`>= 120`
         chars or workspace present).
       - Emit `TurnAttachment::Evidence` if `evidence::task_steps` returns at least 1 step (computing verified/unknown
         citations, change count, and `unchecked_change` via `evidence::manifest`).
     - Emit `TurnAttachment::VaultNote` for `stimulus.vault_ref` (deduped against `stimulus.artifacts`), and
       `VaultNote` / `Artifact` for each entry in `stimulus.artifacts`.
     - For any turn with non-empty `tool_calls` (especially `origin == "chatLookup"`): emit `TurnAttachment::Lookups`
       summarizing tool count, distinct tool names, error count, and timeout count.
   - In `crates/nypi-cli/src/board/traces.rs`:
     - In `Store::parent` for `Node::Turn(index)`: if `turn.parent_turn_id` resolves in `self.turn_index`, return
       `Some(Node::Turn(parent_idx))`! This stitches Stage 1 (`userSay`) → Stage 2 (`chatLookup`) → Principal activation
       → Worker tasks → final `principalStimulus` into ONE unified causal trace.
     - In `Store::turn_label` / span rendering: label `origin == "chatLookup"` clearly (e.g. `"Chat lookup"`).
3. **Board React UI (`crates/nypi-board-ui/src/`)** (strict CSP compliance: no runtime `<style>`, no `eval`):
   - Add `crates/nypi-board-ui/src/views/live/TurnAttachments.tsx`:
     - Renders a compact, calm horizontal flex-wrap row of clickable chips beneath Lucia's Markdown reply:
       - `Report`: document icon + `"Report"` (or truncated task title when multiple tasks)
       - `Evidence`: shield icon (amber warning icon if `uncheckedChange || unknown > 0`) + `"Evidence · N checks"` /
         `"N changes"`
       - `VaultNote`: note icon + basename of vault path
       - `Artifact`: file/link icon + label (`url` opens in new tab with `rel="noreferrer noopener"`; `vault` opens in
         Drawer)
       - `Lookups`: search icon + `"N lookups"` (with error/timeout hint if > 0)
   - Add `crates/nypi-board-ui/src/components/detail/AttachmentPreview.tsx` and wire into `store/index.ts`
     (`InspectorTarget` adds `{ kind: "attachment"; turn: ChatTurn; attachment: TurnAttachment }`) and
     `components/drawer/Inspector.tsx`:
     - `Report` / `Evidence`: fetches `/api/task/:id` and renders the existing `<Evidence>` panel (`report.md` +
       `Evidence Manifest`), plus collapsible raw tool step outputs (`<ToolRow>`) and a link to `/task/:id`.
     - `VaultNote`: fetches `/api/vault?path=...` and renders it with `<Markdown variant="note" />` plus a link into
       Brain › Vault.
     - `Lookups`: renders `<ChatTurnDetail turn={turn} showReply={false} />` directly in the Inspector Drawer.
   - Update `crates/nypi-board-ui/src/views/live/Turn.tsx` & `LiveView.tsx`:
     - Style 1 dual bubbles: `origin === "chatLookup"` renders as a compact follow-up Lucia bubble directly beneath Stage
       1's bubble (no user bubble above it, subtle `"Looked up"` badge optional or clean Lucia header).
     - Render `<TurnAttachments turn={turn} />` directly beneath `<Markdown>` and above `<InlineTrace>`.
     - Avoid duplicate `<InlineTrace>` cards when Stage 1 (`userSay`) is immediately followed by its child Stage 2
       (`chatLookup`) in the same trace — show `<InlineTrace>` once on the terminal turn of the pair.
     - Keep `onCite` working for legacy pre-D114 bubbles that still contain `[tN]`.
   - Update `crates/nypi-board-ui/src/views/live/LiveReply.tsx`:
     - Keep live streaming calm and clean; show Stage 2's active lookup tools quietly while running.

### 4.4 Non-Board interfaces (`Telegram`, `CLI`, `TUI`)

- `Telegram` (`crates/nypi-hub/src/channels/telegram/mod.rs`), `CLI` (`crates/nypi-cli/src/client.rs`), and `TUI`
  (`crates/nypi-cli/src/tui/app.rs`) automatically get Style 1 dual bubbles and clean prose because `chat_loop.rs` sets
  `working: true` on Stage 1 when `lookup == true`.
- Verify `telegram/mod.rs` resets `self.live = None` on `chat_settled` (already done via `finish_live()` on line 408) so
  Stage 2 starts a fresh Bubble 2 cleanly!
- Verify `nypi-cli/src/tui/app.rs` closes `open_chat` on `chat_settled` so Stage 2 opens a clean second Lucia bubble in
  TUI without concatenating onto Stage 1's bubble.

---

## 5. Tests, Migration of Scripted Fixtures, and Documentation

### 5.1 Migrate existing scripted tests cleanly

Because `signal_principal` is replaced by trailing markers (`[[PRINCIPAL]]` / `[[INTERRUPT]]`), `tasks_inspect` is
upgraded to `inspect_task`, and `principal-user-signal.md` drops `Topic: {{topic}}`, update the scripted `FauxProvider`
responses in:

- `crates/nypi-core/tests/chat_intake.rs` (migrate `signal_principal` calls to trailing `[[PRINCIPAL]]` /
  `[[INTERRUPT]]`, migrate read-only lookup tests to Stage 1 `[[LOOKUP]]` + Stage 2 tool calls!)
- `crates/nypi-core/tests/chat_worker.rs`
- `crates/nypi-core/tests/principal.rs`
- `crates/nypi-core/tests/task_pool.rs`
- `crates/nypi-core/tests/routed_place.rs`
- `crates/nypi-hub/src/chat_loop.rs` (unit tests)
- `crates/nypi-cli/src/board/tests.rs`, `traces.rs`, `telemetry.rs`
- `crates/nypi-eval/tests/planes.rs`

### 5.2 New unit & integration tests (all offline, faux/local only)

1. **`MarkerFilter` & `strip_trailing_marker` unit tests** (`crates/nypi-core/src/chat.rs`):
   - Immediate 0-holdback pass-through on ordinary prose chunks;
   - Markers split across arbitrary token boundaries (`"On it.\n["`, `"[PRIN"`, `"CIPAL]]"`);
   - Case-insensitive markers (`[[lookup]]`, `[[Principal]]`, `[[interrupt]]`);
   - Non-marker brackets inside or at the end of prose (`"See [section 2]"`, `"array[[0]]"`) preserved verbatim;
   - Markers never leak into `PlaneReporter` deltas, `TurnRecord.reply_text`, `ModuleEvent::Replied`, or
     `agent.messages`.
2. **Zero-wait Chat Valve test** (`crates/nypi-core/src/valve.rs`):
   - `consider_now` returns lexical BM25 hits immediately without invoking the configured embedding endpoint even for
     long messages (> 12 chars); uses prefetched vector when present in cache.
3. **Two-Stage Chat integration tests** (`crates/nypi-core/tests/chat_intake.rs`):
   - Stage 1 receives **zero tools** (`ctx.tools.is_empty()`), answers casual/status messages in 1 LLM call, and records
     `ttft_ms`;
   - Stage 1 emits expectation bubble + `[[PRINCIPAL]]` → wakes Principal in 1 Chat LLM call (no 2nd round-trip!),
     Principal receives full conversation including Stage 1's reply, and `briefing.rs` matches on `user_text`;
   - Stage 1 emits expectation bubble + `[[LOOKUP]]` → triggers Stage 2 (`origin: "chatLookup"`, `parent_turn_id`
     linked), executes multiple read-only tools in **parallel** (including `memory(recall)`!), emits Bubble 2, merges
     only clean text into Stage 1's trailing Assistant message (strict alternating `User`/`Assistant`, zero raw
     `ToolCall`/`ToolResult` in Stage 1 history);
   - Stage 2 secondary escalation: Stage 2 ends with `[[PRINCIPAL]]` → Principal receives `gathered` digest of Stage 2's
     lookups;
   - User preemption during Stage 2: a new `chat.say(...)` cancels Stage 2 cleanly and immediately runs Stage 1 for the
     new message;
   - `chat_loop.rs` / `client.rs` contract: Stage 1 with `[[LOOKUP]]` emits `chat_settled` with `"working": true`,
     followed by Stage 2 with `"working": false`.
4. **Framework observability tools tests** (`crates/nypi-core/src/observe.rs` or `tests/`):
   - `inspect_task` overview and per-task `summary`/`report`/`findings`/`evidence`/`steps`;
   - `inspect_system` across all 5 views (`activation`, `health`, `economics`, `traces`, `config`);
   - Secret scrubbing verification: a stored secret value present in an activation log, report, or alert is redacted to
     `[REDACTED:cred://...]` before returning to Chat.
5. **Attachments & Board UI tests**:
   - `Stimulus.task_ids` auto-populated with ledger task IDs in both `StimulateChat` and `deliver_direct`;
   - `board/planes.rs` derives `Report`, `Evidence`, `VaultNote`, `Artifact`, and `Lookups` attachments (all scrubbed,
     backward-compatible with pre-D114 `turns.jsonl`);
   - `board/traces.rs` stitches `userSay` → `chatLookup` → `principal` → `worker` → `principalStimulus` into a single
     trace;
   - `nypi-board-ui` unit tests (`npm test`) and `npm run typecheck` pass.

### 5.3 Documentation & archival (in the same commit)

- Update `docs/architecture.md` (§4.2.2 Chat two-stage reflex/investigator, zero-arg marker handoff, `inspect_task` &
  `inspect_system`; §4.2.3 Principal `UserSignal` & `Stimulus` attachments; §4.10 Board attachments & `ttftMs`; add
  `D114` to §5 Decision log).
- Update `docs/roadmap.md`, `docs/overview.md` (Chinese summary matching code), and `AGENTS.md` (three-planes & board
  paragraphs).
- Archive `docs/d114-chat-reflex-and-clarity-plan.md` to `docs/plans/d114-chat-reflex-and-clarity-plan.md`.
