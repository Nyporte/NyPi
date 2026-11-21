# NyPi Plan: Trajectory-Driven Reliability, Prefix Cache, and Observability Refinements (D104)

This plan builds on `main` (`94949a0`, post-`D103`). It addresses concrete reliability, cost/cache, observability, and
entry/notification regressions surfaced during live multi-plane operation across Chat, the Principal, the TaskPool, the
Markdown vault, and the Board.

Execute all sections below as one clean, well-tested commit (`D104`), updating `docs/architecture.md` (body §1–§4 where
applicable and decision `D104` in §5), `docs/roadmap.md`, `docs/overview.md`, and `AGENTS.md`, and archiving
`docs/d104-trajectory-refinement-plan.md` into `docs/plans/d104-trajectory-refinement-plan.md` in the same commit.

Strict hygiene rule (Decision D97): never place any personal domain, IP address, gateway name, username, or local home
path in code, tests, comments, or docs; use RFC 2606 names (`nypi.example.com`, `api.example.com`) and neutral
placeholders only.

Every check must pass before committing:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (zero external network calls; faux providers and local mock servers only)
- `./scripts/build-board.sh && cargo build`

---

## 1. Vault Secret Heuristic Fix, Redacted Hit Diagnostics, and Safe Cleanup Ordering

Traces to Principles A1 (safety redlines without false lockouts) and A4 (verifiable artifacts).

### 1.1 Fix dead-code URL exemption and path false positives in `looks_secret` (`crates/nypi-vault/src/secrets.rs`, `crates/nypi-vault/src/tools.rs`)

Problem: in `crates/nypi-vault/src/secrets.rs`, `looks_secret` splits `text` on `':'` (`line 547`) and then checks
`!word.contains("://")` (`line 555`). Because `':'` was already stripped by `split`, `!word.contains("://")` is dead
code that evaluates to `true` for every token. Any ordinary URL of 38+ characters (such as
`https://www.bilibili.com/video/BV1xx411c7mD` -> `//www.bilibili.com/video/BV1xx411c7mD`, length 37, Shannon entropy
`> 4.0`) or multi-segment repository/model path is rejected by `vault_write` as `"a long random string, as a key or
token is"`. Furthermore, the error in `crates/nypi-vault/src/tools.rs` gives no line number or masked token hint,
forcing an agent writing a 10 KB report to guess blindly across multiple full-output turns.

Changes:

1. Introduce a small diagnostic struct in `crates/nypi-vault/src/secrets.rs`:
   ```rust
   #[derive(Clone, Debug, PartialEq, Eq)]
   pub struct SecretHit {
       pub what: &'static str,
       pub line: usize,
       pub masked: String,
   }
   ```
   Keep `pub fn looks_secret(text: &str) -> Option<&'static str>` (delegating to `find_secret_hit(text).map(|h| h.what)`)
   so existing callers and tests stay source-compatible, and add `pub fn find_secret_hit(text: &str) -> Option<SecretHit>`.
   `masked` must **never** expose the secret value: show at most the first 3 and last 2 characters with length (e.g.
   `sk-…9z (len 48)` or `-----BEGIN… (private key)`).
2. Fix URI handling before splitting on `':'`:
   - Scan line by line (`1`-indexed `line`). On whitespace/quote/paren/angle-bracket/comma/semicolon-delimited spans:
     - When a span starts with a standard scheme (`http://`, `https://`, `cred://`, `file://`, `ws://`, `wss://`):
       - If it contains userinfo credentials (`scheme://user:pass@host` where `pass` is non-empty and not a placeholder),
         flag it (`"credentials in a URL"`).
       - Inspect query-parameter and fragment `key=value` pairs (splitting after `?` / `#` on `&` and `=`): run vendor
         prefix and high-entropy token checks on parameter values so `https://api.example.com/v1?api_key=sk-...` or a
         32+ char high-entropy query token is still caught!
       - Do **not** flag the scheme, host, or URL path segments themselves as a `"long random string"`.
3. Avoid false positives on multi-segment file/model/API paths:
   - In the high-entropy branch (`word.len() >= 32 && token_like(word) && entropy(word) >= 4.0`), exempt tokens that
     contain two or more `'/'` path separators whose individual `'/'`-separated segments are all `< 32` characters (so
     paths like `mlx-community/whisper-large-v3-turbo` or `/tmp/work_item/output_transcript.txt` pass, while a 32+ char
     base64 secret containing a single `'/'` or a 32+ char segment is still caught).
4. In `crates/nypi-vault/src/tools.rs` (`Action::Write`, `line 313`) and `crates/nypi-vault/src/assets.rs` (if it calls
   `looks_secret`): use `find_secret_hit` so the error message includes the 1-based line number and `masked` hint:
   `"The note looks like it holds {what} (line {line}: {masked}). Notes never hold secrets: ..."`
5. Add unit tests in `crates/nypi-vault/src/secrets.rs` covering:
   - Bare Markdown URLs (`https://www.bilibili.com/video/BV1xx411c7mD`, long GitHub commit/PR URLs, docs URLs) pass.
   - Multi-segment model/file paths (`mlx-community/whisper-large-v3-turbo`, `/var/lib/app/data/output-2026.json`) pass.
   - URLs carrying inline secrets (`https://user:supersecretpass123@api.example.com`,
     `https://api.example.com/hook?token=sk-abcdefghijklmnopqrstuvwxyz123456`) are caught.
   - Base64/random 36-char tokens (including ones containing a single `'/'` and `'='`) and vendor-prefixed keys are
     still caught, and `SecretHit.masked` never contains the middle characters of the secret.

### 1.2 Require verified archival before deleting temporary source files (`crates/nypi-core/prompts/core.md`)

In `crates/nypi-core/prompts/core.md` (rule 9 on task workspaces): state explicitly that when a task creates temporary
working files (such as `/tmp/...` downloads or intermediate transcripts), the worker must first confirm `vault_write`
for `findings.md` / `report.md` succeeded before running `rm` in a subsequent step—never delete temporary source files
in the same parallel tool-call batch as `vault_write`.

---

## 2. Gemini Prefix Cache Preservation, Cache-Stable Portrait, and Per-Task Session Isolation

Traces to Decisions D40, D47, D84, D87, and D88: dynamic mid-run updates must never invalidate the cached prefix at
token 0, and unrelated tasks must not inherit 100k+ tokens of stale transcript.

### 2.1 Keep `systemInstruction` immutable mid-run on Gemini (`crates/nypi-ai/src/providers/google.rs`)

Problem: `OpenAI`, `Responses`, and `Anthropic` adapters call `crate::transcript::prepare(ctx, true)` so mid-run
`Message::System` section updates (`<task_workspace>` when `findings.md` is written, `<active_tasks>`, `<portrait>`)
stay in-place in the message list while the leading system prompt stays untouched. In contrast,
`crates/nypi-ai/src/providers/google.rs` (`line 152`) calls `crate::transcript::prepare(ctx, false)`, folding every
mid-run `Message::System` update into top-level `systemInstruction` at token 0 and busting 100% of the Prefix Cache on
every `findings.md` write.

Changes:

1. In `crates/nypi-ai/src/providers/google.rs` (`build_request`, `line 152`):
   - Call `let ctx = &crate::transcript::prepare(ctx, true);` so `ctx.system_prompt` remains the initial leading system
     prompt from the head of the transcript.
2. In `convert_messages` (`google.rs`, `line 301`):
   - Handle mid-transcript `Message::System(system)` by rendering `let text = crate::transcript::render_update(system);`.
   - When `!text.trim().is_empty()`, emit `json!({ "text": format!("[System update]\n{text}") })` as a `"role": "user"`
     part.
   - Maintain Gemini's strict `user` / `model` turn alternation: when `contents.last_mut()` already has
     `"role" == "user"` (for example, right after `ToolResult` `functionResponse` parts or an adjacent user message),
     append the part to `last["parts"]` rather than pushing a second consecutive `"role": "user"` entry; likewise, in
     `Message::User`, if `contents.last_mut()` already has `"role" == "user"` without `functionResponse` conflict (or has
     parts from a preceding `Message::System`), append `parts` into that `"user"` turn so two `"role": "user"` turns
     never appear back-to-back.
3. Add unit tests in `crates/nypi-ai/src/providers/google.rs` verifying that:
   - A transcript with a leading `Message::System` plus a mid-run `Message::System` section update keeps
     `body["systemInstruction"]` identical to the initial head prompt;
   - The mid-run section update appears inside `body["contents"]` merged cleanly into the `"user"` turn following
     `functionResponse` with no consecutive `"role": "user"` objects.

### 2.2 Remove cache-busting `shown N×` counters from `<portrait>` (`crates/nypi-core/src/portrait.rs`, `crates/nypi-core/src/prompt.rs`)

Problem: `Portrait::prompt_section` (`crates/nypi-core/src/portrait.rs:192`) formats every trait as
`- {text} ({category}, shown {shown}×)`. Every background `Portrait` pass that bumps `shown` from `6×` to `7×` mutates
`<portrait>` across Chat, the Principal, and Workers without changing a single word of meaning.

Changes:

1. In `crates/nypi-core/src/portrait.rs`:
   - Change `Portrait::prompt_section` (`line 192`) to format `- {} ({})` without `, shown {}×` (keep `shown` in
     `Trait`, `portrait.jsonl`, and `Portrait::for_extractor` so ordering and extractor context still see `shown`).
   - Update `PORTRAIT_INTRO` in `crates/nypi-core/src/prompt.rs` (`line 103`) to remove `, times shown`.
   - In `Portrait::apply` (`portrait.rs:161–170`), when handling `PortraitOp::Revise { id, text, evidence }`: if the
     revised `text` is `None` (or trims to the exact existing `t.text`) and `t.shown >= 3`, skip writing a redundant
     ` portrait.jsonl` revision entry (avoiding pointless disk churn and prompt refreshes on every short message).
2. Update affected unit tests in `crates/nypi-core/src/portrait.rs` (and any prompt snapshot tests).

### 2.3 Isolate Worker sessions for Principal-dispatched tasks (`crates/nypi-core/src/task_pool.rs`)

Problem: `TaskPool::start` (`crates/nypi-core/src/task_pool.rs:347–353`) runs a task in `self.0.own` whenever `own` is
idle, reusing the primary session whenever `brief.place` matches. Under three-plane operation, an unrelated task at the
same folder inherits 50+ messages (100k+ tokens) and `[t1..tN]` step citations from earlier tasks, and if a task targets
another folder on `Lane::Own`, `setup.fresh_session = true` changes `worker.session_id()`, which causes `Chat` to reset
`chat/<session>.json`.

Changes:

1. In `TaskPool::start` (`crates/nypi-core/src/task_pool.rs:347`):
   - When `brief.spawned_by_activation.is_some()` (tasks dispatched by the Principal in three-plane mode), always run the
     task in its own `Lane::Beside` runtime (`self.beside(&task).await?`, which starts with `SessionMode::New`).
   - Keep the existing `Lane::Own` branch when `brief.spawned_by_activation.is_none()` so two-plane `TaskPool` callers
     and existing `chat_intake` tests preserve their exact behavior, and `Chat`'s `worker.session_id()` anchor never
     rotates unexpectedly during Principal tasks.
   - Verify `TaskPool::continue_task` continues reusing the task's `Lane::Beside` worker across review rounds with full
     session context intact until `TaskPool::release` is called.
2. Add a test in `crates/nypi-core/tests/principal.rs` (or `chat_intake.rs`) verifying that two sequential Principal
   tasks in the same folder each start with a clean transcript (task 2 does not receive task 1's messages or `[tN]`
   evidence steps) while `Chat`'s `worker.session_id()` and chat history remain intact across tasks in different folders.

---

## 3. Principal Auto-Retry, Error Disposition Safety, and Batch Review Coordination

Traces to Principle B6 (broken action chains never go silent) and Decisions D84 and D87.

### 3.1 Add `RetryState` to `Principal::activate` (`crates/nypi-core/src/principal/runner.rs`)

1. In `Principal::activate` (`crates/nypi-core/src/principal/runner.rs:541–614`), wrap each turn's `run_turn` model call
   in a `nypi_ai::retry::RetryState` loop configured from `settings.retry` and `self.parts.cancel`, matching `Chat` and
   `Runtime`.
2. Record retry start/end notices in the activation log (or `Inspector`) and `PlaneReporter` step status so transient
   5xx, network, rate-limit, stream-decode, or malformed-response errors recover automatically mid-activation instead of
   aborting the Principal.

### 3.2 Never accept or release a settled task when its review activation errors (`crates/nypi-core/src/principal/runner.rs`, `crates/nypi-core/src/principal/mod.rs`)

Problem: in `Principal::finish` (`runner.rs:733–785`), if the model ends on `StopReason::Error`, `sent_back` and
`stimulated` are both `false`, so `finish` calls `self.parts.pool.release(&settled.task)` and emits
`ModuleEvent::Reviewed { accepted: true, said: false }`—silently dropping failed tasks and breaking the chain.

Changes:

1. Detect whether the activation's final assistant message ended with `StopReason::Error` (and was not cancelled by
   shutdown). Record `disposition: "error"` (and the error text in `summary` when `summary` is empty, scrubbed through
   `LiveScrubber`) in `DecisionRecord` instead of `"(no summary)"` / `""`.
2. When a `Trigger::TaskSettled` activation ends in error without having called `continue_task` or `stimulate_chat`:
   - Track retry attempts on `Trigger::TaskSettled` (e.g. `#[serde(default)] pub review_attempts: u8`).
   - On the first review error (`review_attempts == 0`): do **not** call `pool.release` and do **not** emit
     `ModuleEvent::Reviewed`. Re-queue the `Trigger::TaskSettled` with `review_attempts: 1` (held briefly, e.g. 5 s, so
     it does not spin tight).
   - If the re-queued review (`review_attempts >= 1`) also ends in error: release the task from the pool and enqueue a
     fallback `Stimulus` (`StimulusKind::Update`, headline explaining that the task finished with its status but the
     Principal hit a model/network error while reviewing it, conveying the scrubbed task status/error) and emit
     `Reviewed { accepted: true, said: true, .. }` so the user always receives a clear report (Principle B6).
3. Add a unit test in `crates/nypi-core/tests/principal.rs` scripting a `StopReason::Error` on a `TaskSettled` review
   and verifying that the task is not prematurely released on the first failure, succeeds on the re-queued review (or
   delivers a fallback stimulus if all retries fail), and never goes silent.

### 3.3 Track `continue_task` pulses in `Principal::started` (`crates/nypi-core/src/principal/tools.rs`, `crates/nypi-core/src/task_pool.rs`)

1. Change `TaskPool::continue_task` (`crates/nypi-core/src/task_pool.rs:550–600`) to return `Result<(u32, PulseId), String>`
   (returning `(round, run.pulse.clone())`).
2. In `crates/nypi-core/src/principal/tools.rs` (`Action::Continue`, `line 291`), insert the returned `pulse` into
   `self.started.lock().unwrap()`, matching `Action::Start` (`line 246`), so `Principal::owns` recognizes the
   continuation run's `RunSettled` pulse and `Chat` does not inject a duplicate `[task result, already shown to the user]`
   context note.

### 3.4 Respect intentional hold on `batch_unless_failed` reviews & active sibling heartbeats (`crates/nypi-core/src/principal/runner.rs`, `crates/nypi-core/src/task_pool.rs`)

1. **Extend batch hold while a sibling task is actively making progress**:
   - Add a helper on `TaskPool` (e.g. `siblings_active_recently(&self, task: &str, brief: &TaskBrief, within: Duration) -> bool`)
     that checks whether an unsettled sibling task has started or updated a tool activity within `within` (e.g. 120 s).
   - In `Principal`'s queue/hold scheduler (`runner.rs:183–209`), while `siblings_working` is true and a sibling has
     shown activity within the last 120 s, allow the `batch_unless_failed` hold to extend up to
     `batch_hold_seconds.saturating_mul(5)` (e.g. up to 300 s by default) before waking the Principal early.
2. **Suppress raw `task_report` passthrough when the Principal explicitly concludes a review to hold/consolidate**:
   - In `Principal::finish` (`runner.rs:782`), when `concluded_explicitly` is true (the Principal called
     `conclude_activation` during a `TaskSettled` review, e.g. after saving findings to Vault/Memory while waiting for a
     sibling task to settle before calling `stimulate_chat`), set `said = true` on `ModuleEvent::Reviewed` so
     `chat_loop.rs:570` does not dump the worker's raw `report.md` to the user behind the Principal's back. (When the
     Principal neither calls `stimulate_chat` nor calls `conclude_activation` with a hold/consolidation reason—or if
     `conclude_activation` is not called—keep existing behavior as appropriate; document clearly in `prompts/principal.md`
     that calling `conclude_activation` on a review suppresses raw worker-report passthrough when consolidating batch
     results, whereas `stimulate_chat` is used whenever the user should hear the reviewed result).

---

## 4. Chat Malformed-Response Retry, Clean Error History, `thinking: off`, and Status Checks

Traces to Principles A4 (check before claiming) and A5 (fast, reliable front-end conversation).

### 4.1 Retry Gemini `MALFORMED_FUNCTION_CALL` / `MALFORMED_RESPONSE` (`crates/nypi-ai/src/retry.rs`)

1. In `crates/nypi-ai/src/retry.rs` (`RETRYABLE`, `lines 143–212`), add `"malformed_function_call"` and
   `"malformed_response"` (matching `Provider stopped with: MALFORMED_RESPONSE` and `MALFORMED_FUNCTION_CALL` case-insensitively)
   so transient malformed tool-call generations on Gemini are retried automatically by `RetryState` across Chat, the
   Principal, and Workers.
2. Add a unit test in `crates/nypi-ai/src/retry.rs`.

### 4.2 Never persist broken `StopReason::Error` assistant turns in Chat history (`crates/nypi-core/src/chat.rs`)

Problem: in `Module::answer` (`crates/nypi-core/src/chat.rs:858–875`) and `Module::convey` (`lines 968–980`),
`trim_history` and `self.keep(&agent.messages)` run **before** checking `last_assistant_error(&agent.messages)`. When a
turn fails with `StopReason::Error`, an `AssistantMessage` with empty text, `stopReason: "error"`, and a partial
`textSignature` is permanently saved into `chat/<session>.json` and replayed to the provider on every subsequent turn.

Changes:

1. In both `answer` and `convey` (`crates/nypi-core/src/chat.rs`):
   - Inspect `last_assistant_error(&agent.messages)` **before** calling `self.keep(&agent.messages)`.
   - When the turn ended in an error: pop the trailing errored `Message::Assistant` from `agent.messages` (and if it was
     a `convey` stimulus prompt that will be re-queued or dropped, pop the stimulus `Message::User` prompt too; if it was
     a user `answer` turn that was delegated to the Principal as fallback, replace the popped assistant message with a
     clean plain-text `AssistantMessage` noting the handoff or pop the failed pair cleanly so no `StopReason::Error` or
     dangling `thoughtSignature` is ever persisted or replayed), then call `trim_history` and `self.keep(&agent.messages)`.
2. Add a unit test in `crates/nypi-core/tests/chat_intake.rs` verifying that after a `StopReason::Error` in Chat, neither
   the next Chat request nor `chat/<session>.json` on disk contains any `StopReason::Error` assistant message.

### 4.3 Omit `includeThoughts: true` when the caller requested `ThinkingLevel::Off` (`crates/nypi-ai/src/providers/google.rs`)

Problem: when a model's catalog entry has `"off": null` (`!model.thinking_can_be_disabled()`), `model.native_effort(ThinkingLevel::Off)`
clamps up to `"low"`, and `thinking_config` (`crates/nypi-ai/src/providers/google.rs:198–201`) sends
`{"includeThoughts": true, "thinkingLevel": "LOW"}`, asking Gemini to generate and stream full thought summaries even
though the caller configured `"thinking": "off"`.

Changes:

1. In `thinking_config` (`crates/nypi-ai/src/providers/google.rs:184–202`):
   - When `level == ThinkingLevel::Off`: if `effort` was clamped to a non-off level because `!model.thinking_can_be_disabled()`,
     send `{"thinkingLevel": ...}` (or `{"thinkingBudget": ...}`) **without** `"includeThoughts": true`! Only include
     `"includeThoughts": true` when `level != ThinkingLevel::Off`.
2. Add a unit test in `crates/nypi-ai/src/providers/google.rs` verifying `ThinkingLevel::Off` on an always-reasoning
   Gemini 3/4 model sets the minimum `thinkingLevel` without `includeThoughts: true`, while `ThinkingLevel::Low` /
   `High` keeps `includeThoughts: true`.

### 4.4 Always call `tasks_inspect` on status questions (`crates/nypi-core/prompts/chat.md`)

In `crates/nypi-core/prompts/chat.md` (rule 3): state explicitly that whenever the user asks about the progress, status,
ETA, or outcome of a task or background work, Chat **must** call `tasks_inspect` first to read live tool progress and
the Principal's latest decisions—even if an older `[task result]` or earlier reply already appears in the conversation.

---

## 5. Audit Log Atomicity, `ToolExecutionUpdate` De-bloat, and Live Tool Observability

Traces to Principles A1, A4 (uncorrupted, bounded audit logs), and A5 (truthful live progress and responsive steering).

### 5.1 Shared lock, single-buffer atomic writes, and skipping `ToolExecutionUpdate` in audit logs (`crates/nypi-core/src/inspector.rs`)

Problem:
1. `Runtime::beside` constructs a fresh `Inspector` with its own `file_lock: Mutex<()>`, and `Inspector::write`
   (`inspector.rs:446`) calls `writeln!(f, "{record}")` directly on an unbuffered `std::fs::File`, issuing many small
   `write(2)` syscalls per JSON value and byte-interleaving concurrent lines in `audit/YYYY-MM-DD.jsonl`.
2. `Inspector::record_event` (`line 410`) and `record_module_event` (`line 419`) skip `AgentEvent::MessageUpdate` but do
   **not** skip `AgentEvent::ToolExecutionUpdate`, causing `\r` progress bars (`tqdm`, `yt-dlp`, `cargo`) to write
   thousands of cumulative multi-kilobyte snapshots (`O(N^2)` disk bloat) even though `ToolExecutionEnd` records the
   final output.

Changes:

1. In `crates/nypi-core/src/inspector.rs`:
   - Share a process-wide (or cloned/inherited `Arc<Mutex<()>>` keyed by `audit_dir`, e.g. via a global map or passing
     the `file_lock` through `Inspector::share_audit_lock_from(&other)` in `TaskPool::beside`) lock across all
     `Inspector`s writing to the same `audit_dir`.
   - Serialize `record` to a `Vec<u8>` in memory (`let mut bytes = serde_json::to_vec(&record)?; bytes.push(b'\n');`) and
     write it in a single `f.write_all(&bytes)` call on the `append(true)` file handle.
   - Skip `AgentEvent::ToolExecutionUpdate { .. }` alongside `AgentEvent::MessageUpdate { .. }` in both `record_event`
     and `record_module_event`.
2. Add unit tests in `crates/nypi-core/src/inspector.rs` verifying:
   - Concurrent writes from two `Inspector` instances targeting the same `audit_dir` produce 100% valid JSONL lines with
     zero interleaving;
   - `ToolExecutionUpdate` events are not written to `audit/*.jsonl`, while `ToolExecutionStart` and `ToolExecutionEnd`
     are preserved.

### 5.2 Live running-tool elapsed time & output tail in `task_status` / `tasks_inspect`, plus `interrupt_current_tool` on `steer_task` (`crates/nypi-core/src/worker.rs`, `crates/nypi-core/src/task_pool.rs`, `crates/nypi-core/src/principal/tools.rs`, `crates/nypi-agent/`)

Problem: while a worker runs a multi-minute `bash` command, `TaskInfo::describe` (`worker.rs:89–107`) shows only
`- bash <command> (running)` with neither elapsed seconds nor the latest stdout/stderr progress lines, causing the
Principal and Chat to guess ETAs blindly. Moreover, `steer_task` cannot interrupt a stuck in-flight tool subprocess
without cancelling the entire task.

Changes:

1. **Live tool elapsed time and progress tail** (`crates/nypi-core/src/worker.rs`):
   - Extend `ToolActivity` with `#[serde(skip)] pub started_at: Option<Instant>` (or `elapsed_secs` on serialization),
     `pub duration_ms: Option<u64>`, and `pub live_tail: Option<String>`.
   - When `Worker` receives `RuntimeEvent::Agent { event: AgentEvent::ToolExecutionUpdate { call_id, partial, .. } }`:
     extract the text of `partial`, normalize carriage-return progress lines (for each `\n`-separated line, keep the
     last non-empty segment after `\r`), keep at most the last 3 non-empty lines / 400 characters, scrub through the
     runtime's `LiveScrubber` (when present), and store it in `live_tail` on the matching `Running` `ToolActivity` (also
     updating a `last_progress: Instant` timestamp on `TaskInfo` used by §3.4). Clear `live_tail` when the tool finishes.
   - In `TaskInfo::describe()`:
     - For `ToolState::Running`, format `running for {} s` using `started_at`, and when `live_tail` is non-empty, append
       indented `  latest output: <lines>` so both `tasks_inspect` (Chat) and `task_status` (Principal) see real-time
       throughput/ETA/errors immediately.
2. **Interrupting only the current in-flight tool on `steer_task`** (`crates/nypi-agent/`, `crates/nypi-core/src/worker.rs`,
   `crates/nypi-core/src/task_pool.rs`, `crates/nypi-core/src/principal/tools.rs`):
   - In `nypi-agent` (`AgentHandle` / `agent.rs`), add a per-tool-batch child `CancellationToken` (created before
     executing a turn's tool calls, linked to the run's main cancellation token so `abort()` still cancels everything)
     and expose `AgentHandle::interrupt_tool(&self) -> bool` which cancels **only** the current tool-call batch token
     without setting the agent run's overall abort token. When interrupted this way, the running tool terminates cleanly
     and the agent loop proceeds to the next turn, picking up any queued `steer` message immediately!
   - Expose `WorkerHandle::steer_interrupting(&self, text: &str, interrupt_tool: bool, ...)` and
     `TaskPool::steer(&self, task: Option<&str>, text: &str, interrupt_current_tool: bool, ...)`.
   - Add optional `"interrupt_current_tool": { "type": "boolean", "description": "..." }` (default `false`) to
     `steer_task` in `crates/nypi-core/src/principal/tools.rs` (and update `prompts/principal.md` so the Principal uses
     `interrupt_current_tool: true` when `task_status` shows the current command is stalled or headed down a dead end).
3. Add unit tests covering:
   - `\r`-progress output updates `TaskInfo::describe()` with elapsed seconds and normalized latest lines;
   - `steer_task` with `interrupt_current_tool: true` cancels a long-running tool call without aborting the task, and
     the worker immediately receives the steer message on its next turn and finishes `Done`.

---

## 6. Public Board Pairing Gate and Active Board Viewer Notification Suppression

Traces to Principles A3 (clean permission boundaries) and A5 (never spam notifications while the user is watching).

### 6.1 Do not mint browser join requests on unauthenticated `GET` / `HEAD` (`crates/nypi-cli/src/board/public.rs`)

Problem: `crates/nypi-cli/src/board/public.rs` (`lines 85–153`) calls `pairing::open_request` on **every**
unauthenticated non-`/api/` request without a valid cookie—including `GET /` and `HEAD /` from uptime monitors, link
previewers, and bots—spamming desktop notifications and exhausting the daily browser join-request limit in minutes.

Changes:

1. In `crates/nypi-cli/src/board/public.rs`:
   - On unauthenticated `GET` or `HEAD` without a recognized `nypi_pair` pending/admitted cookie: do **not** call
     `pairing::open_request` and do **not** send any notice. Serve a static `200 OK` HTML gate page (`Cache-Control:
     no-store`, `HEAD` returns empty body) with NyPi's clean styling and a `<form method="post" action="/pair">`
     (carrying the requested `next` path safely as a relative path starting with `/`) and a `"Request access"` button.
   - Handle `POST /pair` (rate-limited by client IP as today): call `pairing::open_request(paths, new)`, fire `notify`
     once for the new code, set the `HttpOnly; SameSite=Lax` `nypi_pair=<code>` cookie, and return `303 See Other`
     redirecting to the sanitized relative path (default `/`) where `GET` with that `nypi_pair` cookie renders the live
     waiting/polling screen and exchanges the session cookie once admitted, exactly as before.
   - Any other unauthenticated method on non-`/api/` paths returns `405 Method Not Allowed`.
2. Add/update unit tests in `crates/nypi-cli/src/board/public.rs` (or integration tests) verifying:
   - 50 repeated unauthenticated `GET /` and `HEAD /` requests create **zero** join requests and do **not** trip the
     daily quota;
   - `POST /pair` creates a join request, sets `nypi_pair`, and subsequent `GET /` follows the waiting -> admitted
     session flow cleanly.

### 6.2 Suppress "while you were away" notices when a Board viewer is watching (`crates/nypi-core/src/board_link.rs`, `crates/nypi-cli/src/board/hub.rs`, `crates/nypi-cli/src/board/web.rs`, `crates/nypi-hub/src/daemon/pump.rs`)

Problem: `Action::Say` from the Board UI connects via `Link::hub`, sends the message, and immediately calls `link.leave()`
(`web.rs:566–567`), while the user watches the streamed reply over the Board's `/api/events` SSE connection. Because
`daemon/pump.rs` (`lines 348, 366`) checks only `hub.attached() == 0`, every reply to a Board message is queued in
`outbox/notices.jsonl` as an unattended notice and pushed as a desktop notification while the user is actively looking at
the Board.

Changes:

1. Track active authenticated SSE `/api/events` subscribers on the `Board` (`AtomicUsize` incremented while an SSE
   stream in `web.rs` is open, decremented via a RAII drop guard when the stream closes).
2. Propagate whether the Board currently has `>= 1` active viewer to connected processes over `board_link` (for example,
   a `LinkDown::Viewers { count: usize }` message sent on link handshake and whenever the count crosses `0 <-> 1`,
   stored in an `AtomicBool` on `BoardReporter` / `Hub` accessible in `daemon/pump.rs`, or equivalent clean state).
3. In `crates/nypi-hub/src/daemon/pump.rs` (`lines 348, 366`): treat the conversation as attended when either
   `hub.attached() > 0` **or** the Board has an active SSE viewer (`board.watching()`), so chatting in the Board browser
   tab or `NyPi.app` does not queue "while you were away" outbox notices or fire duplicate desktop notifications; when
   all SSE tabs/windows close (`attached == 0 && !board.watching()`), background completions still queue and push notices
   as before.
4. Add a unit test verifying the viewer counter RAII guard and the attended-notice condition.

---

## 7. Naming Alignment (D89) and Prompt Discipline Polish

1. **`AssetSteward` wire naming (`crates/nypi-vault/src/assets.rs`)**:
   - Change `AssetSteward::Owner` (or rename the variant to `User` / add serde attributes) so it serializes as `"user"`
     and accepts both `"user"` and `"owner"` on deserialization (`#[serde(rename = "user", alias = "owner")]`), and
     expose `"user"` in the `asset_manage` tool JSON Schema (`enum: ["lucia", "shared", "user"]`), completing Decision
     D89 while keeping existing `assets.jsonl` entries readable. Add a round-trip serde test for both `"owner"` and
     `"user"`.
2. **Worker & Principal prompt discipline (`crates/nypi-core/prompts/core.md`, `crates/nypi-core/prompts/principal.md`)**:
   - In `core.md`:
     - Reinforce writing concise checkpoint notes to `findings.md` after each major discovery phase (now cache-safe on
       all providers) and writing `report.md` in its own step rather than bundling two 10 KB `vault_write` calls into one
       response.
     - Add a concise rule for long local batch/media commands: keep individual `bash` invocations under ~180 seconds by
       processing long inputs in checkpointed chunks saved to disk (so neither tool timeouts nor 5-minute provider cache
       TTLs wipe out progress).
   - In `principal.md`:
     - Keep `start_task` briefs focused on the goal, constraints, `done_when`, `bounds`, and non-obvious environment
       pointers without re-reading vault notes whose relevant sections are already in `<briefing_pack>` and without
       writing long post-dispatch recaps after `start_task` succeeds.

---

## 8. Documentation & Archive Checklist

In the same `D104` commit:

1. Update `docs/architecture.md` (§1–§4 body where behavior changed, and add decision `D104` in §5).
2. Update `docs/roadmap.md`, `docs/overview.md` (keep the Chinese summary matched to the code), and `AGENTS.md` (note
   key new invariants where relevant, keeping `topology.rs`'s module map test green).
3. Move `docs/d104-trajectory-refinement-plan.md` to `docs/plans/d104-trajectory-refinement-plan.md`.
4. Run all four verification gates (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo test --workspace`, `./scripts/build-board.sh && cargo build`) and ensure zero warnings and 100% green tests.
