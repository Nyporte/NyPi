# NyPi Plan: The Bitter Lesson Pass — Proportional Execution, Unshackled Harness, and Fast Public Lookups (D105)

This plan builds on `main` (`a5266a3`, post-`D104`). Live runs after `D103`/`D104` showed that while the three planes
are reliable on heavy engineering and media tasks, trivial everyday requests (such as `"明天天气咋样"`) still trigger 10+
minutes of ceremony because cognitive rituals meant for complex projects are hardcoded across Rust and the prompts:
every Principal task is forced into a `10-workspaces/` vault folder, forced to append `## Done when` on step 1, given
kilobytes of unrelated `<conversation_context>`, nudged for rigid `report.md` templates and `Done:` status lines, and
routed through a mandatory post-hoc Principal review activation even when Chat or a single unreviewed worker step could
have answered in seconds.

Following Rich Sutton's *Bitter Lesson* (and Principles A2, A5, B1's leverage clause, and D41/D78): **keep physical
safety, isolation, secret scrubbing, and auditability enforced in Rust code; remove hardcoded workflow rituals and give
task weight, workspace usage, and review depth back to the model's judgment.**

Execute all sections below as one clean, well-tested commit (`D105`), updating `docs/architecture.md` (body §1–§4 where
behavior changed and decision `D105` in §5), `docs/roadmap.md`, `docs/overview.md`, and `AGENTS.md`, and archiving
`docs/d105-bitter-lesson-plan.md` into `docs/plans/d105-bitter-lesson-plan.md` in the same commit.

Strict hygiene rule (Decision D97): never include any personal domain, IP address, gateway name, username, or local
home path in code, tests, comments, or docs; use RFC 2606 names (`nypi.example.com`, `api.example.com`) and neutral
placeholders only. Note: leave any unrelated unstaged icon/brand files in the working tree (`apps/macos/`, `docs/brand/`,
`crates/nypi-board-ui/static/`, `scripts/make-icon.swift`) untouched and unstaged when committing.

Every check must pass before committing:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (zero external network calls; faux providers and local mock servers only)
- `./scripts/build-board.sh && cargo build`

---

## 1. Unshackle Vault Workspaces, `report.md` Nudges, and Automatic Conversation Dumping

Traces to Principles A2 (simplicity), A5 (low latency), and B1/D41 (proportional effort).

### 1.1 Make Vault workspaces Principal-chosen rather than mandatory (`crates/nypi-core/src/task_pool.rs`, `crates/nypi-core/src/principal/tools.rs`)

Problem:
1. `TaskPool::start` (`crates/nypi-core/src/task_pool.rs:336`) sets
   `let worth = !brief.done_when.trim().is_empty() || brief.conversation.is_some();`. Because `start_task` always
   populates `brief.conversation`, **100% of Principal tasks** create a permanent `10-workspaces/YYMMDD-<slug>/` folder
   in the vault, even for ephemeral 1-step queries.
2. When `done_when` is empty on a workspace task, `TaskBrief::for_worker` (`task_pool.rs:141–148`) injects a hardcoded
   instruction ordering the worker on its very first step to call `vault_write` to append `## Done when` to `brief.md`.

Changes:

1. Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub workspace: Option<bool>` to `TaskBrief` in
   `crates/nypi-core/src/task_pool.rs`, and add optional `"workspace": { "type": "boolean", "description": "Create a
   10-workspaces/ folder in the vault for working notes on multi-step research or engineering work. Omit or set false
   for quick lookups and short tasks." }` to `start_task` in `crates/nypi-core/src/principal/tools.rs`.
2. In `TaskPool::start`, compute `let worth = brief.workspace.unwrap_or(!brief.done_when.trim().is_empty());` —
   removing `|| brief.conversation.is_some()` completely so a task without `workspace: true` and without `done_when`
   creates zero vault files, and `workspace: Some(false)` suppresses workspace creation even when `done_when` is set.
3. Remove `DONE_WHEN_UNSET` and delete the `if self.done_when.trim().is_empty()` step-1 `vault_write` injection in
   `TaskBrief::for_worker` (`task_pool.rs:141–148`). In `brief_note`, omit the `## Done when` section cleanly when
   `self.done_when` is empty rather than writing placeholder bureaucracy.

### 1.2 Stop forcing `report.md` nudges and scolding notes by default (`crates/nypi-core/src/config.rs`, `crates/nypi-core/src/runtime/run.rs`, `crates/nypi-core/src/principal/mod.rs`)

1. Change the default of `TaskSettings::require_report` in `crates/nypi-core/src/config.rs` (`line 802`) from
   `ReviewMode::Auto` to `ReviewMode::Off` (keeping `ReviewMode::Always` / `Auto` working when explicitly configured in
   `settings.json` or unit tests).
2. In `review_note` (`crates/nypi-core/src/principal/mod.rs:566–576`), when `dossier.report` is `None`, show the
   worker's final reply cleanly (`"The worker's reply:\n{}"`) without the scolding suffix
   `"(It wrote no report.md in its workspace.)"`.

### 1.3 Attach `<conversation_context>` only when needed (`crates/nypi-core/src/principal/tools.rs`)

Problem: `start_task` (`principal/tools.rs:234`) unconditionally attaches the entire multi-turn `current.conversation`
(often 5,000+ characters of unrelated earlier answers) to every worker prompt.

Changes:

1. Add optional `"include_conversation": { "type": "boolean", "description": "Attach recent verbatim chat turns when the
   worker needs the user's exact phrasing. Defaults to true when only `topic` is given, false when `instruction` is
   provided." }` to `start_task`.
2. In `TaskAction::Start` (`principal/tools.rs`), set `conversation` to `current.conversation.clone()` only when
   `args["include_conversation"].as_bool().unwrap_or(instruction.is_none())` is `true`! (Existing `topic`-only calls
   with no `instruction` keep receiving `conversation` automatically, preserving Decision D82 tests, while self-contained
   `instruction` briefs stay lean unless `include_conversation: true` is passed.)
3. Add unit tests in `crates/nypi-core/tests/task_pool.rs` / `principal.rs` verifying:
   - A quick `start_task` with `instruction` and no `done_when` / `workspace: false` creates no `10-workspaces/` folder
     and does not inject unrelated `<conversation_context>`;
   - `workspace: true` (or a non-empty `done_when` without `workspace: false`) still provisions `10-workspaces/` cleanly.

---

## 2. Fast-Path Task Delivery (`review_policy: "direct"`)

Traces to Principle A5 (immediate answers) and B1's leverage clause: a straightforward task whose successful answer
needs no Principal synthesis or store update should not pay an extra Principal activation round-trip.

Changes:

1. Extend `ReviewPolicy` in `crates/nypi-core/src/task_pool.rs` with `Direct` (`"direct"`):
   ```rust
   pub enum ReviewPolicy {
       #[default]
       Immediate,
       BatchUnlessFailed,
       /// Settled Done: deliver straight to Chat via Stimulus without waking the Principal.
       /// Settled Blocked or Failed: wake the Principal immediately to recover or advise.
       Direct,
   }
   ```
   Expose `"direct"` in `start_task`'s `review_policy` schema and parser (`crates/nypi-core/src/principal/tools.rs`).
2. Handle `ReviewPolicy::Direct` when a task settles (`crates/nypi-core/src/chat.rs` / `crates/nypi-core/src/principal/`):
   - When `review.brief.review_policy == ReviewPolicy::Direct` and `review.settlement.status.kind == StatusKind::Done`:
     - Release the task from `TaskPool` (`pool.release(&review.task)`).
     - Scrub the worker's answer (preferring workspace `report.md` if written, else `settlement.answer`) through
       `LiveScrubber`, emit `ModuleEvent::Reviewed { task: review.task, accepted: true, said: true, round: review.round }`,
       and send a `Stimulus` (`StimulusKind::Result`, `headline: review.brief.name()`, `must_convey: vec![scrubbed_answer]`)
       directly to `Chat` so `Chat` streams the natural answer to the user immediately without waking the Principal!
   - When `review.brief.review_policy == ReviewPolicy::Direct` and `review.settlement.status.kind != StatusKind::Done`
     (`Blocked` or `Failed`):
     - Route to `Principal` as `Trigger::TaskSettled` immediately (just like `Immediate`), so the Principal can silently
       try another path via `continue_task` or explain options to the user (Principles B1 and B6).
3. Add an integration test in `crates/nypi-core/tests/principal.rs` verifying:
   - `review_policy: "direct"` settling `Done` delivers the answer through `Chat` with **zero** post-settlement
     Principal review activations (`activations == 1`, the initial dispatch);
   - `review_policy: "direct"` settling `Failed` wakes the Principal for recovery as usual.

---

## 3. Fast, SSRF-Safe Read-Only `web_fetch` in Chat (and Workers)

Traces to Principles A5 and D84: Chat changes nothing, holds no secrets, touches no private network, and never blocks
long—yet answering a public factual question ("what's tomorrow's weather?", "what does this public URL/API say?")
directly in Chat avoids spawning an entire multi-plane task pipeline.

Changes:

1. Create `crates/nypi-core/src/tools/web_fetch.rs` implementing `WebFetchTool`:
   - Parameters:
     - `url` (required `string`): `https://` URL to fetch via HTTP `GET`.
   - Hard security invariants enforced in Rust code:
     1. **Method & scheme**: `GET` only; `https://` only in production (`allow_loopback_http: bool` field, `false` in
        production, `true` only in unit tests against local mock HTTP servers so tests make zero external network calls).
        Reject any URL containing `userinfo` (`user:pass@host`) or `cred://`.
     2. **SSRF & DNS-rebinding protection**:
        - Parse host and port; resolve via `tokio::net::lookup_host` before connecting.
        - Unless `allow_loopback_http` is `true` (test mode), verify **every** resolved `IpAddr` is a public, globally
          routable unicast address! Explicitly reject:
          - IPv4: loopback (`127.0.0.0/8`), private (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`), link-local /
            cloud metadata (`169.254.0.0/16`), CGNAT / Tailscale (`100.64.0.0/10`), broadcast, multicast, unspecified,
            documentation/benchmark/reserved ranges (`0.0.0.0/8`, `192.0.0.0/24`, `192.0.2.0/24`, `198.18.0.0/15`,
            `198.51.100.0/24`, `203.0.113.0/24`, `240.0.0.0/4`).
          - IPv6: loopback (`::1`), unspecified (`::`), unique-local (`fc00::/7`), link-local (`fe80::/10`), multicast
            (`ff00::/8`), IPv4-mapped (`::ffff:0:0/96` unless the mapped IPv4 passes the public IPv4 check).
        - Pin the validated socket addresses on `reqwest::Client::builder().redirect(Policy::none()).resolve_to_addrs(&host, &addrs)`
          so DNS rebinding between check and connect is impossible! Follow at most 3 `3xx` redirects manually in a loop,
          re-validating scheme (`https://`) and resolved public IPs on every hop.
     3. **Zero credentials & proxy isolation**: send no cookies, no auth headers, and only standard `User-Agent` and
        `Accept` headers.
     4. **Strict timeout, HTML text extraction, size cap, and secret scrubbing**:
        - Configurable `timeout: Duration` (`3_500 ms` in Chat; `15_000 ms` in Workers) and `max_chars: usize` (`6_000`
          in Chat; `24_000` in Workers), reading at most `256 KB` of response body bytes.
        - When `Content-Type` is `text/html`, strip `<script>...</script>`, `<style>...</style>`, and HTML tags, collapse
          whitespace, and decode common HTML entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#39;`, `&nbsp;`) so the model
          receives clean readable text rather than raw markup.
        - Scrub the final output through `LiveScrubber` before returning.
2. Register `web_fetch` in `crates/nypi-core/src/tools/mod.rs` (`ALL_TOOLS`, `RUNTIME_TOOLS`, tool descriptions) and
   expose a `3.5s` time-boxed instance to `Chat` in `crates/nypi-core/src/chat.rs` / `introspect.rs` (`introspect::names`
   / `reads_only` updated accordingly). Ensure `topology.rs` tests stay green.
3. Add thorough unit tests in `crates/nypi-core/src/tools/web_fetch.rs` covering:
   - Rejecting `http://` (when `allow_loopback_http == false`), `file://`, `https://user:pass@example.com`, `127.0.0.1`,
     `10.0.0.1`, `169.254.169.254`, `100.100.100.100`, `[::1]`, `[fe80::1]`, `[fc00::1]`, and a redirect pointing to
     `127.0.0.1` / `169.254.169.254`;
   - Fetching JSON and HTML from a local mock server (`allow_loopback_http: true`), stripping `<script>`/`<style>`/tags,
     enforcing timeout (`> timeout` aborts cleanly), and scrubbing stored secrets out of the response body.

---

## 4. Remove Default Status-Line Nudges & Rewrite Prompts Around Judgment and Proportionality

Traces to Principles A2, A5, and the Bitter Lesson.

### 4.1 Default `enforce_status_line` to `false` (`crates/nypi-core/src/config.rs`, `crates/nypi-core/src/runtime/run.rs`)

1. In `crates/nypi-core/src/config.rs`, change `Settings::enforce_status_line` default from `true` to `false` (keep the
   setting deserializable as `enforceStatusLine` so callers and tests that opt in still get the nudge).
2. In `crates/nypi-core/src/runtime/run.rs` (`line 284–286`): emit the `"The run ended without a status line"` warning
   alert **only** when `self.settings.enforce_status_line` is `true`! When `enforce_status_line` is `false` (the new
   default), a normal `StopReason::Stop` reply without an explicit `Blocked:` / `Failed:` / `Continuing:` / `Done:` line
   quietly synthesizes `StatusKind::Done` (`status::synthesize`) with zero extra LLM turns and zero warnings. (Keep
   `continue_nudge` unchanged when the model explicitly writes `Continuing:` without a schedule or active delegation.)
3. In `crates/nypi-core/tests/runtime_m2.rs` (`a_reply_without_status_line_gets_one_nudge` and
   `a_stated_status_needs_no_nudge_and_an_ignored_nudge_is_not_repeated`), explicitly set `enforceStatusLine: true` in
   test settings so the opt-in nudge path stays tested, and add a new test verifying that with default settings a clean
   reply finishes in **1** model request with `StatusKind::Done` and zero warning alerts.

### 4.2 Rewrite `prompts/principal.md`, `prompts/core.md`, and `prompts/chat.md` for proportional autonomy

1. **`crates/nypi-core/prompts/principal.md`**:
   - Replace one-size-fits-all ceremony in `<rules>` and `<working_method>` with **proportional judgment**:
     - **Match the weight of the work**:
       - *Quick checks, simple device/network lookups, or straightforward single-step actions*: start a lean task with a
         1–2 sentence `instruction`, `workspace: false`, and `review_policy: "direct"` (no `done_when` essay, no
         multi-source cross-verification mandate). Let one reliable source answer a simple question.
       - *Multi-step engineering, code changes, unfamiliar systems, risky operations, or long-horizon goals*: use
         `workspace: true` (and `10-projects/<name>/plan.md` for multi-task goals), state clear `done_when` verification
         criteria and `bounds`, and use `review_policy: "immediate"` or `"batch_unless_failed"` so you verify the result
         against the evidence manifest before reporting.
     - **Keep the vault and memory high-signal**: write to `30-entities/`, `20-playbooks/`, or `memory` **only** when
       durable user preferences, infrastructure facts, or non-obvious reusable workflows were learned—never record
       ephemeral query answers (such as daily weather or transient status outputs), and when `stimulate_chat` is ready,
       do not delay the user's answer with tangential housekeeping.
2. **`crates/nypi-core/prompts/core.md`**:
   - Remove `"A bare conclusion is a defect: close with a plan, a question, or a request"` and remove the mandatory
     status-line requirement on straightforward `Done` completions: instruct the agent to answer directly and match its
     depth to the task (concise and complete on simple questions; structured with evidence and next steps on complex
     work), using an explicit final `Blocked: ...`, `Failed: ...`, or `Continuing: ...` status line whenever the task is
     blocked on the user, failed, or waiting on a scheduled continuation (`Done: ...` remains welcome on multi-step
     tasks, never forced on simple replies).
   - Simplify rule 9 (`<task_workspace>`): when a task has a `<task_workspace>`, use `findings.md` for concise phase
     checkpoints that should survive compaction and write `report.md` when handing back a multi-step investigation or
     deliverable—proportional to the task rather than forcing a rigid three-heading template onto small tasks. Keep the
     safe cleanup ordering rule (never delete temporary `/tmp` source files in the same batch as `vault_write`).
3. **`crates/nypi-core/prompts/chat.md`**:
   - Document `web_fetch` alongside local store/device reads: use `web_fetch` directly in Chat for quick, public,
     read-only lookups (weather, public APIs, documentation pages, package metadata, exchange rates) that need no
     credentials or shell execution, so the user gets an answer in seconds; escalate via `signal_principal` whenever work
     changes state, needs credentials/devices/shell, or spans multiple steps.

---

## 5. Non-Blocking Memory Embeddings and Quiet `bash` Progress Ticks

Traces to Principle A5 (never stall user replies on background indexing).

### 5.1 Bound inline embedding latency in `MemoryTool` to 250 ms with background backfill (`crates/nypi-core/src/tools/memory.rs`)

Problem: `MemoryTool` (`remember` at `line 111`, `update` at `line 139`) awaits `self.embed(...)` synchronously before
appending to `memories.jsonl` and returning. Under local CPU load or slow remote embedding endpoints, `memory(remember)`
stalls for 40+ seconds, blocking `stimulate_chat` in the same Principal turn.

Changes:

1. In `crates/nypi-core/src/tools/memory.rs` (`remember` and `update`):
   - Spawn the embedding task onto `tokio::spawn` and wait up to `250 ms` (`tokio::time::timeout(Duration::from_millis(250), &mut task)`).
   - **Fast path (`<= 250 ms`)**: if the embedding finishes within `250 ms` (which covers instant test embedders and idle
     local caches), write the memory with `embedding: Some(...)` immediately, preserving 100% deterministic unit-test
     behavior!
   - **Slow path (`> 250 ms`)**: write the memory to `self.store` **immediately** with `embedding: None` (so the tool
     returns in `~250 ms` and the memory is immediately searchable by keywords/tags/recency), and let a detached
     background task await the in-flight embedding and append `MemoryEvent::Updated { id, at: now(), text: None,
     tags: None, importance: None, emotion: None, sensitive: None, embedding: Some(vec) }` as soon as it finishes (only
     if the memory still exists and was not forgotten meanwhile).
2. Add a unit test in `crates/nypi-core/tests/memory.rs` with an artificially slow (e.g. `600 ms`) mock embedder
   verifying that `remember` returns in `< 350 ms`, the memory is immediately present on disk, and within `1 s` its
   embedding vector is backfilled and used by semantic `recall`.

### 5.2 Emit `bash` progress events only when output bytes change (`crates/nypi-core/src/tools/bash.rs`)

Problem: in `bash::capture` (`crates/nypi-core/src/tools/bash.rs:158–166`), the 500 ms interval calls `progress(...)` on
every tick even when the subprocess produced zero new bytes, emitting hundreds of identical `ToolExecutionUpdate` events
on quiet commands.

Changes:

1. Track `let mut reported_len = 0usize;` in `bash::capture` (`crates/nypi-core/src/tools/bash.rs:158–166`).
2. On `_ = ticker.tick()`, lock `buffer`, check `if buf.len() != reported_len`, update `reported_len = buf.len()`,
   decode `String::from_utf8_lossy(&buf)` (outside the lock or from a slice clone), and invoke `progress(&text)` **only**
   when bytes actually grew.
3. Add a unit test in `crates/nypi-core/src/tools/bash.rs` verifying that a command that sleeps 1.2 s before printing
   does not invoke `progress` with duplicate empty snapshots on every tick.

---

## 6. Documentation & Archive Checklist

In the same `D105` commit:

1. Update `docs/architecture.md` (§1–§4 body where behavior changed—Chat's `web_fetch`, opt-in workspaces,
   `ReviewPolicy::Direct`, default status synthesis, bounded memory embedding—and add decision `D105` in §5).
2. Update `docs/roadmap.md`, `docs/overview.md` (Chinese summary matching the code), and `AGENTS.md` (update the plane
   tools and workspace/review invariants concisely to match `D105`).
3. Move `docs/d105-bitter-lesson-plan.md` into `docs/plans/d105-bitter-lesson-plan.md`.
4. Run all four verification gates (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo test --workspace`, `./scripts/build-board.sh && cargo build`) and stage only explicit `D105` paths (leaving
   unrelated unstaged icon/brand edits untouched).
