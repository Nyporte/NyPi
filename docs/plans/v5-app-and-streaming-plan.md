# NyPi Plan: End-to-End Streaming (D101), Workspace Product Redesign (D102), and Native macOS App (D103)

This plan builds on `main` (`0a4f900`, post-`D100`). It closes every remaining streaming gap across NyPi's planes and
channels, hands full product and design ownership to reimagine `nypi-board-ui` from an internal telemetry console into
an everyday personal chief-of-staff workspace, and packages NyPi on macOS as a native single-bundle application
(`NyPi.app`) with menu-bar + Dock presence, interactive `UNUserNotificationCenter` notifications, proper macOS Login
Items identity, and signed atomic `.app` updates.

Execute the three parts in order as three clean, tested commits: `D101`, `D102`, and `D103`. Every commit must pass:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (zero external network calls; mock servers/faux providers only)
- `./scripts/build-board.sh && cargo build`
- On macOS (in `D103`): `./scripts/build-macos-app.sh`

Update `AGENTS.md`, `docs/architecture.md` (body §1–§4 and decision log §5), `docs/devices.md`, `docs/board.md`,
`docs/usage.md`, `docs/roadmap.md`, and `docs/overview.md` in the corresponding commits. After `D103` lands, archive
`docs/v5-app-and-streaming-plan.md` into `docs/plans/v5-app-and-streaming-plan.md` in the `D103` commit.

---

## Part 1 (Decision D101): End-to-End Real-Time Streaming Across All Planes and Channels

Traces to Principles A5 (priority response) and B6 (no silent drops): wherever a human interface can render progressive
output, every plane's thinking, tool activity, and reply text should stream as tokens arrive rather than appearing as a
single block after completion.

### 1.1 Stream background `Chat` stimulus turns without flashing `SKIP` (`crates/nypi-core/src/chat.rs`)

Problem: `Module::convey` (`stimulate_chat`) currently calls `self.run_turn(..., false)` and replays `seen` only after
the entire reply finishes so that a `"SKIP"` reply is never shown. As a result, proactive task reports and background
updates appear all at once in the terminal, TUI, and board instead of streaming token by token.

Changes:

1. Add a streaming prefix gate to `convey` / `run_turn`:
   - While the accumulated reply text (trimmed of leading whitespace and punctuation) is empty or is a case-insensitive
     prefix of `"SKIP"` (at most 4 letters) and total trimmed length `<= 6`, buffer outgoing `ModuleEvent::Chat` text
     events in memory.
   - The moment the first token proves the reply cannot be `"SKIP"` (for example, any non-`S`/`K`/`I`/`P` character on
     the very first token, or length `> 6` with more than `"SKIP"`), immediately flush buffered events to `self.out` and
     `PlaneReporter`, and stream every subsequent `ThinkingDelta`, `ToolExecutionStart`/`End`, and `TextDelta` live as
     it arrives.
   - If the turn ends up being `"SKIP"`, discard the buffered events silently and log `skipped: true` as today.
   - If `self.preempted` fires mid-stream because the user spoke, finish `PlaneReporter` cleanly and emit a cancellation
     marker (`ModuleEvent::ChatPreempted` or `chat_cancelled` record) so attached TUI/board views drop the preempted
     in-flight draft instead of leaving a half-written bubble on screen, while re-queuing `Some(stimulus)` as today.
2. Verify in `crates/nypi-cli/src/client.rs` and `crates/nypi-cli/src/tui/app.rs` that a streamed stimulus turn renders
   token-by-token once and is not printed a second time when `chat_settled` arrives.

### 1.2 Full in-flight streaming for `Chat`, `Principal`, and `Worker` over `board_link` and SSE

Problem: `PlaneReporter` (`crates/nypi-core/src/board_link.rs`) currently sends only `LinkUp::Plane { plane, id, step,
tail }` throttled to 250 ms with a truncated suffix (`PLANE_TAIL`), discarding earlier text, `thinking_delta`, and tool
call steps until the turn/activation finishes and is read from disk. Meanwhile, Worker `/task/:id` streams `text_delta`
but does not stream `thinking_delta`.

Changes:

1. Extend `LinkUp` (`crates/nypi-core/src/board_link.rs`), `nypi-board-proto` (`LiveEvent` and in-flight state types),
   and `crates/nypi-cli/src/board/` (`hub.rs`, `mod.rs`, `planes.rs`):
   - Track full in-flight state in `board/hub.rs` for active `Chat` turns, active `Principal` activations, and active
     `Worker` tasks:
     - `id`, `plane` (`"chat"` | `"principal"` | `"worker"`), `origin` / `trigger` summary, `model`, `started_at`;
     - accumulated `thinking` text and whether thinking is currently active;
     - in-flight and completed `tool_calls` (`call_id`, `name`, `summary`, `status`, `duration_ms`);
     - accumulated `text` (reply/output markdown).
   - Emit fine-grained SSE events (`LiveEvent`) as deltas arrive (`ThinkingDelta`, `TextDelta`, `ToolStart`, `ToolEnd`,
     `PlaneStart`, `PlaneEnd`) so open clients append incrementally without re-fetching `/api/chat` or
     `/api/activation/:id` on every token.
   - Preserve Decision D89's instant catch-up invariant: when a browser or `NyPi.app` opens mid-turn, the initial
     snapshot (`/api/chat`, `/api/principal`, `/api/activation/:id`, `/api/task/:id`, `/api/now`) includes the full
     accumulated in-flight `thinking`, `tool_calls`, and `text` generated so far, and seamlessly continues from the next
     SSE delta without duplication or a blank gap when the turn settles to disk.
2. Secret scrubbing across chunk boundaries (`crates/nypi-cli/src/board/`):
   - Every snapshot field and every SSE event must still pass through `Board::scrub` (`LiveScrubber`, Decisions D86 and
     D87).
   - Because a secret string could span two adjacent `TextDelta` or `ThinkingDelta` chunks, scrub against the
     in-flight accumulated buffer (emitting the newly safe prefix or replacing the affected tail) so a split secret
     never leaks in raw token deltas.
3. Keep `crates/nypi-cli/src/board/topology.rs`'s source-tree invariant satisfied (either keep helpers inside existing
   files in `crates/nypi-core/src/` or update `topology.rs` and its tests accordingly).

### 1.3 Throttled live message streaming in Telegram (`crates/nypi-hub/src/channels/telegram/`)

Problem: Telegram currently sends `typing` and waits until `chat_settled` / `task_report` to send a single message.

Changes:

1. In `crates/nypi-hub/src/channels/telegram/api.rs`:
   - Add `send_text_returning_id(chat_id, text) -> anyhow::Result<i64>` and
     `edit_text(chat_id, message_id, text) -> anyhow::Result<EditOutcome>` (handling `"message is not modified"` as a
     no-op and honoring `429 Too Many Requests` `parameters.retry_after` backoff).
2. In `crates/nypi-hub/src/channels/telegram/mod.rs`:
   - When following a turn (or delivering a proactive chat reply to paired chats when `attached == 0` / configured):
     - Accumulate `message_update` `text_delta`s from `module == "chat"`, scrubbed through `LiveScrubber`.
     - Once non-empty text arrives, send the initial message (`<text> ▍`) and record `message_id`.
     - Edit that message at most once every `1000 ms` while new deltas arrive (if output exceeds `MAX_MESSAGE_CHARS`,
       finalize the current message without `▍` and start a continuation message for the remainder).
     - On `chat_settled`, perform one final `edit_text` removing the `▍` cursor with the final scrubbed reply (or send
       directly if short enough that no draft was sent yet), ensuring the reply is never sent twice.
     - On `chat_cancelled` / preemption, delete or mark the partial draft cleanly.
3. Unit-test the Telegram streaming state machine against a local mock HTTP server (verifying throttle coalescing, final
   edit without duplicate send, >4000-char rollover, and `429 retry_after` handling).

---

## Part 2 (Decision D102): Product-Level Redesign of the NyPi Workspace (`crates/nypi-board-ui`)

Traces to Principles A4 (traceability), A5 (priority response), and D86 (the interface reads and acts through typed
actions).

### 2.1 Product diagnosis and creative mandate (full PM + Design autonomy)

The current `crates/nypi-board-ui` suffers from classic "engineer/nerd telemetry console" syndrome: it exposes internal
runtime vocabulary, fragments everyday use across six equal-weight diagnostic tabs, buries conversation inside debug-style
turn inspection cards, and visually reads like an ops debugger rather than a flagship consumer/prosumer product.

**You have full creative ownership as an extraordinary Product Manager and Principal Product Designer to rethink both
the functional experience and visual design of `crates/nypi-board-ui` from first principles.** Do **not** feel bound by
the current six-tab bar, current card layouts, current CSS palette, or internal naming. Design the product you would be
proud to use all day on your own Mac (`NyPi.app`) and phone (`https://nypi.example.com`).

### 2.2 Non-negotiable product capabilities & invariants (what must work, not how it must look)

Whatever information architecture, layout, navigation, and visual language you craft, ensure these core user needs and
system invariants hold:

1. **Relationship-first, zero-jargon everyday flow**:
   - Talking with Lucia (the user's persistent chief of staff) and seeing what needs the user's decision right now
     (approvals, device/browser join requests, blocked items) must feel effortless, immediate, and front-and-center.
   - Let the user see and switch *where* they are speaking from/targeting (local machine vs. linked remote nodes and
     working folder focus) without friction, and stop or steer in-flight work naturally.
2. **Fluid real-time streaming & progressive disclosure of depth**:
   - Every streaming surface (`Chat`, `Principal`, `Worker` tasks) renders incoming reply text smoothly in real time.
   - Model reasoning (`Thinking`) is **collapsed by default as a calm, compact live status/pulse** while thinking (so
     internal monologues never flood the screen), and **expands on click** to reveal the live scrolling thought stream.
   - Deeper operational context—ongoing goals/campaigns, background tasks and their evidence dossiers (`report.md` +
     harness manifest), Principal decision history, the Markdown vault, connected devices/topology, and audit history—
     must all remain accessible when the user wants to inspect or verify, organized through progressive disclosure
     rather than overwhelming the primary view.
3. **Desktop App + Mobile Web adaptability**:
   - This single Leptos/WASM UI powers both the native `NyPi.app` macOS window (including macOS traffic-light titlebar
     integration if you choose, light/dark appearance harmony, crisp typography, keyboard shortcuts) **and** mobile
     Safari / desktop browsers over the public entry.
   - Support deep-link URLs / query routes so clicking a native macOS notification can jump straight to a specific
     approval, task, or conversation turn.
4. **Hard architectural & security invariants**:
   - Keep `nypi-board-ui` pure Rust/WASM (`crates/nypi-board-ui` depends only on `nypi-board-proto` and browser/Leptos
     crates; built by `scripts/build-board.sh` and embedded into `nypi`).
   - All mutations still go through `POST /api/action` with `x-board-csrf`; extend `nypi-board-proto` endpoints/types
     cleanly if your redesigned UX needs richer summaries, focus selection, or device metadata, and run every new
     response through `Board::scrub`.
5. **CLI ergonomics fix for `nypi board` (`crates/nypi-cli/`)**:
   - When `nypi board` (with no flags like `--new-token` or `--port` override) is run and `board::running(paths)` shows
     a board is already serving: instead of failing to bind the port, open `NyPi.app` on macOS when installed, or open
     the authenticated local URL in the user's default browser (`open` on macOS, `xdg-open` on Linux when `$DISPLAY` /
     `$WAYLAND_DISPLAY` is set) and print the link cleanly. `nypi board --link` continues to print the link without
     opening a browser.

---

## Part 3 (Decision D103): Native macOS `NyPi.app` Single-Bundle Client & Atomic Bundle Updates

Traces to Decision D66 (one hub, thin interfaces) and Decision D98 (verified, rollback-safe updates): on macOS, NyPi
ships and runs as a first-class `.app` bundle rather than a bare Unix executable with `osascript` notifications.

### 3.1 Repository rule update (`AGENTS.md`)

Update the opening paragraph of `AGENTS.md` (and `docs/architecture.md`) to document `apps/macos/`: NyPi's core is the
Rust workspace in `crates/`, accompanied solely by `apps/macos/`—a thin, dependency-free Swift/AppKit native macOS
shell (holding no model, session, or tool) that hosts the embedded workspace UI, menu-bar status item, and native
notifications around the `nypi` binary.

### 3.2 Brand icon & menu-bar asset generation (`scripts/make-icon.swift`)

Extend `scripts/make-icon.swift` (or add a companion subcommand/flag invoked by `scripts/build-macos-app.sh`) to render,
from the existing orbit-and-spark mark:

1. `AppIcon.icns` (via a temporary `.iconset` directory at standard `16x16`..`512x512@2x` retina sizes + `iconutil -c
   icns`), placed into `NyPi.app/Contents/Resources/AppIcon.icns`.
2. `MenuBarIcon.pdf` (or `@1x`/`@2x` template PNGs marked `isTemplate = true`) for `NSStatusItem` so macOS renders crisp
   monochrome glyphs in both light and dark menu bars, plus an attention-badged variant (with the `#EB7A47` spark dot)
   when approvals or join requests wait for the user.

### 3.3 Native Swift/AppKit host (`apps/macos/`)

Build a clean, zero-third-party-dependency Swift/AppKit executable (`NyPi`, compiled directly with `swiftc` on macOS—no
`.xcodeproj` bloat or external SwiftPM downloads required during CI/offline builds) packaged as:

```text
NyPi.app/
  Contents/
    Info.plist               # CFBundleIdentifier = dev.nypi.app, CFBundleName = NyPi, CFBundleExecutable = NyPi,
                             # CFBundleIconFile = AppIcon, LSMinimumSystemVersion = 14.0, NSPrincipalClass = NSApplication
    MacOS/
      NyPi                   # Swift/AppKit native GUI, menu-bar controller, and notification delegate
      nypi                   # Compiled Rust binary (hub, node, relay, board, supervisor, CLI)
    Resources/
      AppIcon.icns
      MenuBarIcon.pdf        # + attention badge asset
```

Core behaviors of `NyPi` (`apps/macos/`):

1. **Single-instance & service bootstrap**:
   - Enforce single GUI instance per user (`NSRunningApplication.runningApplications(withBundleIdentifier:
     "dev.nypi.app")`: if already running, activate/message the existing instance to open its window and exit `0`).
   - On launch, check `~/.nypi/instance.json` (respecting `NYPI_HOME` when set):
     - If already configured (hub or node) and `supervisor` is not running, invoke bundled `Contents/MacOS/nypi
       supervisor` installation/kickstart quietly so the local board (`run/board.json`) comes up within seconds.
     - If unconfigured (`instance.json` absent), offer a clean native/web first-run setup ("Use this Mac as your Hub" vs
       "Join an existing Hub") that runs the bundled `nypi hub up` or `nypi node up` flow without forcing the user into
       Terminal.
2. **Menu-bar resident + dynamic Dock lifecycle (OrbStack / Claude Desktop pattern)**:
   - Start with `NSApp.setActivationPolicy(.accessory)` and an always-present `NSStatusItem` in the macOS menu bar.
   - Menu-bar dropdown shows live summary (Hub/Node status, linked devices count, pending approvals/requests count),
     "Open NyPi" (`Cmd+O`), "New Message", global hotkey toggle, "Check for Updates…", and two distinct exit choices:
     "Close Window" (`Cmd+W`, keeps background + menu bar running) vs "Quit Menu Bar" vs "Stop All NyPi Services".
   - Opening the main window calls `NSApp.setActivationPolicy(.regular)` and `NSApp.activate(ignoringOtherApps: true)`
     so `NyPi` appears in the **Dock** and **`Cmd+Tab`** with its proper icon while the window is open.
   - Closing the main window (`Cmd+W` or red close button) hides the window and switches back to
     `NSApp.setActivationPolicy(.accessory)`, slipping quietly back into the menu bar without stopping any work.
   - Register a configurable global keyboard shortcut (using Carbon `RegisterEventHotKey` or `NSEvent` global monitor,
     default e.g. `Option+Space` or `Control+Option+Space`, toggleable in the menu) to summon/hide the main window from
     any app.
3. **`WKWebView` workspace integration (zero token friction)**:
   - Wait briefly (with a clean loading state if `supervisor` is just starting `board`) for `run/board.json` and
     `run/board.token`.
   - Load `http://127.0.0.1:<port>/?token=<token>` on initial boot so `board`'s `Access::FromLink` sets the `HttpOnly`
     `nypi_board` cookie and `303`-redirects cleanly to `/` (avoiding `WKHTTPCookieStore` async race conditions and
     keeping the token out of `window.location`).
   - Support standard macOS shortcuts (`Cmd+W`, `Cmd+Q`, `Cmd+R`, `Cmd++`/`Cmd+-`/`Cmd+0` zoom, copy/paste, file upload
     panel `runOpenPanelWith` if needed, and opening external `https://` links in the user's default browser rather than
     trapping them inside `NyPi.app`).
4. **Native `UNUserNotificationCenter` interactive notifications & frontmost suppression**:
   - Request notification authorization (`[.alert, .sound, .badge]`) and register `UNNotificationCategory`:
     - `NYPI_APPROVAL`: actions `APPROVE` ("Approve") and `DENY` ("Deny", destructive).
     - `NYPI_JOIN_REQUEST`: actions `ADMIT_PERSONAL` ("Admit (Personal)"), `ADMIT_EXEC` ("Admit (Exec-Only)"), and
       `REFUSE` ("Refuse", destructive).
   - Connect to the local board's `/api/live` SSE stream (plus `/api/hello` for the CSRF token):
     - **Frontmost suppression**: when `NSApp.isActive && mainWindow.isVisible` is true, do **not** post duplicate
       banner notifications for chat replies or approvals already visible in front of the user; update the menu-bar icon
       state only.
     - When `NyPi.app` is hidden or unfocused, post native `UNNotificationRequest`s (wearing `NyPi.app`'s icon!) for:
       1. New `InboxItem::Approval` (category `NYPI_APPROVAL`, carrying approval `id` and `task` in `userInfo`);
       2. New pending device/browser join request (category `NYPI_JOIN_REQUEST`, showing the 6-digit code);
       3. Settled background task reports / proactive stimulus replies / error alerts.
     - Handling notification actions in `UNUserNotificationCenterDelegate`:
       - Clicking `APPROVE` or `DENY` on the banner calls `POST http://127.0.0.1:<port>/api/action` with `x-board-csrf`
         directly in the background—no window switch required!
       - Clicking `ADMIT_*` or `REFUSE` answers the join request in the background.
       - Clicking the notification body itself opens `NyPi.app` (`setActivationPolicy(.regular)` + `makeKeyAndOrderFront`)
         and navigates `WKWebView` directly to the relevant approval, task (`/task/<id>`), or conversation turn!
5. **Retire `osascript` Script Editor notifications on macOS (`crates/nypi-hub/src/notify.rs`)**:
   - On macOS:
     - When `NyPi.app` is running (`pgrep -x NyPi` or lock/heartbeat file `run/app.json` written by `NyPi.app`), `NyPi`
       already delivers native notifications from the live stream/outbox, so `notify::desktop` does not spawn
       `osascript`!
     - If `NyPi.app` is installed (`/Applications/NyPi.app` or `~/Applications/NyPi.app`, or ancestor of `current_exe`)
       but not yet running, launch it in background notification mode (`open -g -j -a <NyPi.app> --args --notify ...`)
       so notifications always come from `NyPi.app` with its official icon, never from Script Editor. Keep `osascript`
       solely as a last-resort fallback when running an unpacked dev `cargo run` binary on a machine with no `NyPi.app`
       bundle at all.

### 3.4 Fix macOS Login Items icon & protect `NyPi.app` (`supervisor.rs`, `protected.rs`)

1. `crates/nypi-cli/src/supervisor.rs`:
   - Add a helper `macos_app_bundle(current_exe: &Path) -> Option<PathBuf>` that detects when `nypi` lives at
     `<App>.app/Contents/MacOS/nypi` or when `/Applications/NyPi.app` / `~/Applications/NyPi.app` is installed.
   - When an app bundle is present on macOS:
     - Point `dev.nypi.supervisor.plist`'s `ProgramArguments` to `<NyPi.app>/Contents/MacOS/nypi` (`supervisor`), rather
       than copying a detached Mach-O binary into `~/.nypi/bin/nypi` (keep `~/.nypi/bin/nypi` and `~/.local/bin/nypi`
       as symlinks to `<NyPi.app>/Contents/MacOS/nypi` so every existing path continues to work!).
     - Include `<key>AssociatedBundleIdentifiers</key><array><string>dev.nypi.app</string></array>` in
       `dev.nypi.supervisor.plist` so macOS System Settings -> *Allow in the Background* displays **`NyPi`** with
       `AppIcon.icns` instead of the generic `exec` terminal icon!
   - Also optionally launch `NyPi.app` in menu-bar background mode (`open -g -a <NyPi.app>`) on `hub up` / `node up` on
     macOS when a GUI session (`gui/<uid>`) is active.
2. `crates/nypi-core/src/protected.rs`:
   - Include `/Applications/NyPi.app` and `~/Applications/NyPi.app` in `Protected::folders` so no agent tool or
     sandboxed subprocess may modify any binary, plist, or resource inside `NyPi.app`.

### 3.5 Build script, CI, `release.yml`, `install.sh`, and `nypi update` for `NyPi.app`

1. `scripts/build-macos-app.sh`:
   - Builds `AppIcon.icns` & `MenuBarIcon.pdf` via `swift scripts/make-icon.swift`, runs `./scripts/build-board.sh`,
     builds `nypi` (`cargo build --release -p nypi-cli`), compiles `apps/macos/*.swift` with `swiftc -O`, assembles
     `dist/NyPi.app`, signs it (`codesign --force --deep --sign "${APPLE_SIGNING_IDENTITY:--}" dist/NyPi.app`), verifies
     `dist/NyPi.app/Contents/MacOS/nypi --version`, and packages `NyPi.app` into the macOS release tarball
     (`tar -C dist -czf dist/nypi-<version>-aarch64-apple-darwin.tar.gz NyPi.app`).
2. `.github/workflows/ci.yml` and `.github/workflows/release.yml`:
   - In `ci.yml`: keep the cached `ubuntu-24.04` job (with `bubblewrap`), and add a lightweight `macos-app` check job on
     `macos-15` that compiles `apps/macos` (`swiftc`) and checks icon generation so Swift regressions are caught on every
     push/PR.
   - In `release.yml`: on `aarch64-apple-darwin` (`macos-15`), package `NyPi.app` inside
     `nypi-${version}-aarch64-apple-darwin.tar.gz` (using the pre-built `board` artifact + `cargo build --release
     --locked` + `swiftc` + `codesign --force --deep --sign -`); keep Linux `x86_64` and `aarch64` tarballs as single
     `nypi` binaries on `ubuntu-22.04` as today.
3. `scripts/install.sh` and `crates/nypi-cli/src/update.rs` (Decision D103):
   - On **macOS**:
     - Release archive `nypi-<version>-aarch64-apple-darwin.tar.gz` contains `NyPi.app/...` (keep backward compatibility
       in `update::extract` if an archive contains a top-level `nypi` plain file, as existing unit tests use, **and**
       support extracting `NyPi.app/` safely with the same path-traversal and no-symlink checks!).
     - Choose target app directory: `/Applications/NyPi.app` if `/Applications` is writable by the current user (or
       already owned by the current user), otherwise `~/Applications/NyPi.app` (`mkdir -p ~/Applications`).
     - Pre-flight check runs `<staged>/NyPi.app/Contents/MacOS/nypi --version` and clears `com.apple.quarantine` on
       ad-hoc signed builds (`xattr -dr com.apple.quarantine <staged>/NyPi.app` best-effort).
     - Atomic bundle swap & rollback: move existing `<Target>/NyPi.app` to `<paths.home>/bin/NyPi.app.prev` (removing
       any older `.prev`), rename `<staged>/NyPi.app` into `<Target>/NyPi.app`, point `~/.nypi/bin/nypi` and
       `~/.local/bin/nypi` symlinks to `<Target>/NyPi.app/Contents/MacOS/nypi`, refresh `dev.nypi.supervisor.plist` to
       include `AssociatedBundleIdentifiers`, restart `supervisor` (and relaunch `NyPi.app` menu-bar process if it was
       open), and make `roll_back_failed` / `nypi update rollback` restore `NyPi.app.prev` atomically if the new
       version fails health confirmation within 90 s!
   - On **Linux**: keep the exact single-binary `~/.nypi/bin/nypi` flow unchanged.
   - Add unit tests in `crates/nypi-cli/src/update.rs` covering safe extraction, pre-flight, atomic swap, and rollback
     of a `NyPi.app` bundle archive alongside the existing single-binary archive tests!
