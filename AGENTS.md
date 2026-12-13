# NyPi development rules

NyPi is the Rust workspace in `crates/`, the board's page in `crates/nypi-board-ui/` (React + TypeScript, not a Cargo
package; D107), and NyPi.app in `apps/macos/` (D103): a thin Swift/AppKit shell around the `nypi` binary, with no
dependency, model, session, or tool, that acts only through the board's actions. Pi's TypeScript sources in the
sibling checkout `../Pi` are a read-only reference (D18): never edit that tree; its `AGENTS.md` applies only there.

Each rule is said once, as an instruction, with the decision behind it. `Dnnn` is a row of the decision log,
[docs/decisions.md](docs/decisions.md); how a part works is in [docs/architecture.md](docs/architecture.md). Read both
before changing what a rule protects. Code is named only where a change must go through it.

## Before changing behavior

- Read [docs/principles.md](docs/principles.md), then architecture.md's sections on what you change (its §2 maps every
  crate and file); [docs/roadmap.md](docs/roadmap.md) says what is planned. A design change must trace back to a
  principle.
- architecture.md §1–§4 describes the system as it is; decisions.md keeps the history. A change that supersedes
  something rewrites the body, adds a decision under the next free number, and updates the roadmap's status, all in
  the same change. Never append "superseded" notes.
- Never edit a finished plan in [docs/plans/](docs/plans/). [docs/overview.md](docs/overview.md), a summary in
  Chinese, must match the code too.
- Work on the hub, front ends, tools, or the board follows [docs/devices.md](docs/devices.md) (D66): one hub holds the
  loop and all state, a node on each device carries out its calls, interfaces only talk and watch.
- Name parts of the system plainly, by what they are (hub, node, interface), never by metaphor.
- Before porting a Pi mechanism, read its TypeScript source in `../Pi/packages/` in full. Keep Pi's behavior unless a
  decision records a difference.
- A change is done when `scripts/check.sh` passes ([Commands](#commands)).

## Crates and layering

- **Order**: `nypi-ai` <- `nypi-agent` <- `nypi-vault` <- `nypi-core` <- `nypi-hub` <- `nypi-board` <- `nypi-cli`.
  Never depend rightward.
- **`nypi-vault`** (D126, D130) is what NyPi keeps (its stores, logs, locks, and whole-file writes) and what every
  process stands on (the home's paths, the run files, the round lock). It depends on no NyPi crate: no model call, no
  tool. Its stores take an embedding source as `nypi_vault::embed::Embed`; the tools that reach them are
  `nypi-core/src/tools/`'s.
- **`nypi-mesh`** (D130) sits beside `nypi-core`: how machines find, join, and reach the hub, the relay, the hub's
  state as it moves, and the owner-only sockets (bind a socket in `~/.nypi/run` only through
  `nypi_mesh::owner_socket`). It depends only on `nypi-vault` and `nypi-node` and reads no settings file: the hub
  hands it what it uses (`nypi_hub::mesh`).
- **`nypi-eval`** (D78) sits beside `nypi-hub`: it depends on `nypi-core` and below; only `nypi-cli` depends on it.
- **`nypi-hub-proto`** (D79, D128, D136, D155) is serde only and depends on nothing of NyPi.
- **`nypi-node`** and **`nypi-node-proto`** build for a phone: no model, session, provider, store, or HTTP-framework
  code. Each crate names its own Tokio features; the workspace names none.
- **`nypi-board`** (D122) holds nothing of `nypi-cli`, which hands it the page's files, embedded by `build.rs` from
  `crates/nypi-cli/assets/board/`.
- **Wire types** (D123). The page reads the board's wire (`nypi-board-proto`, serde only) only through
  `src/api/generated.ts`, which `cargo test -p nypi-board-proto` renders and fails on when stale. After changing a
  wire type: `NYPI_BLESS_CONTRACT=1 cargo test -p nypi-board-proto`, cover every variant in `contract/golden.json`,
  fix what `npm run typecheck` shows. Never hand-mirror a wire type or recompute a value the wire carries. NyPi.app
  reads the board's JSON only in `apps/macos/BoardWire.swift`, and its own home's files only in `Home.swift`
  (`scripts/check-macos-contract.sh` fails on any other); what it says is in `Words.swift`, in the page's words (D158).
- **The page's boundary.** The page talks to the board only through its HTTP API and live stream. Nothing it uses may
  inject `<style>` or need `eval`: its Content-Security-Policy allows only its own scripts, styles, and fonts.

## Runs, tools, and tasks

- **Device tools are the node's** (D129): called through the thread's `Place`, made with `create_device_tools`.
  Lucia's own tools (memory, schedules, goals, delegation) stay with the runtime (`create_own_tools`). One local node
  per runtime: never build a second.
- **Input keeps its destination** (D162). Carry folder, device and decision target as fields. Group queued inputs
  only at the same destination and within one turn's attachment limit. A P0 for a different destination gets
  its own activation and task defaults. Format a place only for display.
- **Focus travels with the call** (D129), in its `ToolContext`, and reaches every gate. Never keep a run's focus on
  the place or on anything two planes share.
- **`Place::resolve` alone** reads a call's device, folder, tool name, and arguments, for the gate and the execution
  alike (D133). Never read them from the arguments elsewhere; what needs only the device asks `Place::device_named`
  (D150).
- **Gates and observers are two roles** (D129): a gate (`ToolGate`) may refuse a call before it runs; an observer
  (`ToolObserver`) follows the calls that ran and may rewrite their results. Never tell hooks apart by address.
- **One loop, other drivers** (D129): `nypi_agent::Agent` is NyPi's own loop alone. Another way a run's turns are
  taken (an ACP agent) is a `runtime::Driver` on the same `AgentHandle`, reporting the same events.
- **A runtime beside another** (D156) is made from `Runtime::beside`'s template (`Beside`); a specialist's profile is
  put on it by `RuntimeOptions::with_profile` alone, for a pool task and a delegation alike. Never copy shared fields
  by hand. The hub's move flag is given in `RuntimeOptions::handing_over`, never set on a runtime afterwards.
- **A run is its `RunRequest`** (D129). Never add a setter that leaves a value on the `Runtime` for the next run, and
  put back what a run changed when it ends. Its abort scope is begun once, by whoever prepares it, and covers its
  preparation and every request. A task keeps one `TaskId` across its send-back rounds.
- **Accept before acting** (D161). A worker syncs its task record before preparation; a persistent node syncs its call
  id before dispatch and applies a journal entry in memory only after persistence succeeds.
- **A run holds things by guards** (D134), never by a `set_x(true)` whose `set_x(false)` a dropped future would skip.
- **Specialists are native** (D129). Never run an agent CLI as one: a coding agent is an ACP runner, a program a
  command tool. Parallel work and racing are the Principal's, through the pool.
- **Ceremony is the model's call; safety is code** (D105). A workspace, a `## Done when`, `report.md`, a status line,
  and a review are chosen per task. Add no default that brings them back.
- **Nothing counts failures to make the agent persist** (D78): no error counters, no file-type gates. A rule of the
  "after N failures do X" kind needs a decision first.
- **A waiting task waits on its own round's prompt schedules** (D150, D160). Record the schedule id from the
  successful tool result. Only `watchdog::check_waiting` judges the wait. Acceptance by the Principal continues it;
  while a prompt can still be handed off it waits, and otherwise the user is told. A notice cannot continue work.
- **A firing stays owed until its receiver accepts it** (D160). Identify it by schedule and occurrence number through
  retries and restart. Retry triggered prompts on each tick. Offer accepted prompts again at startup under the same activation id. Restore notices under the same outbox id.
- **Nothing without a writer or a caller** (D150): a variant, a `pub` item, or a field comes with what writes or calls
  it, in the same change, and goes with its last one.
- **Facts stay typed** (D150). A model's words are read once, where they come in (`status.rs`, `MarkerFilter`); from
  there the fact travels typed beside them (a call's `ToolOutput.details`, read through the function beside its
  writer; `TaskPool::doing`). Never `strip_prefix`, `starts_with`, or `contains` on a tool's reply, a status, a
  description, or a rendered prompt to learn what happened. A ledger note is read through `status.rs` alone, and an
  older log's form in one named place each. A harness note in chat's history is made by `chat::history::harness_note`
  and told by its opening line alone.
- **Tools and providers fail in band.** A tool returns an error as a result the model can read; never panic on model
  input. A provider's error is a final message with `StopReason::Error`. What the harness sets around a call travels
  in its `ToolContext`, never in the model's arguments.
- **Retries have one authority**, `nypi_ai::retry::retry_delay` (D126): never retry underneath it. Keys are read
  through `nypi_ai::auth`.
- **A schedule's time** is read through `Schedule::due_at` and `instant_of` alone (D136): what fires is what is shown.
- **What a record is of is written with it** (its task, round, and trace), never worked out later (D135). A round's
  `report.md` is set aside before the next starts. A task's state is `TaskRecord::standing`.
- **A settled task stays settled** (D221). Write a run's end through `Ledger::settle` and a user's cancel through
  `Ledger::cancel`, never a bare `State` append; a stopped run ends `Cancelled`, a send-back never reopens a cancelled
  task, and a cancelled task is not reviewed. `nypi tasks cancel` stops the live run through the hub's pool
  (`AdminContext::pool`, `TaskPool::stop`), never by a pid.

## The three planes (D84)

- **Every conversation is three planes** (D152): the hub's, held by the daemon or a terminal, what a channel brings,
  a fired schedule, a review. Never add a setting, a flag, or a branch that runs a conversation on the worker alone,
  or a field that says whether chat is on. `chat.model` chooses a model and switches nothing: chat falls back to the
  work's model through `MODEL_SLOTS`, like any slot. The worker alone (`shell/worker_only.rs`, `run_once.rs`) is only
  for what is not a conversation: `nypi rpc`, a run that prints and ends, a job's thread, `nypi eval`'s worker mode.
- **Chat** (`nypi-core/src/chat/`) alone speaks to the user; it reads everything and changes nothing. Its first reply
  has no tools and never waits (no embedding); a reply ending `[[LOOKUP]]` gets a lookup whose tools only read (D114).
  A request goes up when a reply ends `[[PRINCIPAL]]` or `[[INTERRUPT]]`, with the user's own words: there is no tool
  for it, and chat drafts no topic.
- **Markers never get out**: `MarkerFilter` takes them off before anything is shown, logged, or sent. Only a lookup's
  reply joins chat's history, as text: never tool calls, tool results, or a failed reply (D104).
- **Chat's state is one state behind one lock** (`chat/state.rs`, D129); never add a flag beside it. A stimulus stays
  in `chat/stimuli.json` until the user was told, and every way telling one ends is a `Conveyed` (D133).
- **The Principal** (`nypi-core/src/principal/`) decides. It holds the stores' tools, the task pool's, and its two
  ways to the user (D220): `stimulate_chat`, which only tells, and `ask_chairman`, which alone asks, naming the
  Chairman's matter as its typed `category`. Never give `stimulate_chat` a question or choices back. On ACP it also uses the harness's local tools for quick checks
  and small changes (D166). Substantial, multi-step, risky and parallel work belongs in worker tasks.
- **The one exception is chat's `web_fetch`** (D105): a GET of one public `https://` page, safe by code, not prompt:
  no credentials, every resolved address public and pinned, redirects checked again, 3.5 seconds at most, the result
  scrubbed. A device read of chat's never waits on an approval or longer than 1.5 seconds; `web_fetch` is refused
  rather than asked.
- **An activation's change of state** is written by `principal::journal::Logs::moved` alone (D156): its story's event
  and its index line together. Never write one without the other.
- **The hub recovers accepted activations** (D161). Chat reports a handoff only after durable acceptance. Restore the
  typed trigger, joins and batch holds under the same activation id and trace. Reconcile decisions and ledger tasks;
  a tool dispatch with uncertain effects ends in a recorded interruption. Both Principal runners journal dispatch
  before a tool acts.
- **Who runs the Principal** (D137, D166): open a session per activation in its local focus folder, falling back
  to the hub's working directory. Journal the handoff before sending a prompt that can run native tools.
  Serve NyPi tools through `AgentConfig::carry_out`. For the harness's own tools and MCP servers use the worker's
  Inspector policy, check reported execution against the Guard, and record native results once in the transcript.
  Withdraw permissions and refuse bridge calls between turns.
  Read executor membership through `PrincipalSettings::order` or `TaskSettings::order` (D170).
  Classify account refusals at the protocol boundary. Share their cooldown per device and harness across planes.
  Keep uncertain work on its original task or activation. Native execution requires explicit user policy.
  Runner order, harness models and thinking levels, legacy runner switches and cooldown are user-only settings.
  Discover local harness models and thinking levels with a fresh session and no prompt on each settings visit.
  Build a harness session's model and level through `SessionWants` (`for_task`, `for_principal`, D219).
- **Goals** (D85). A goal's campaign is `10-projects/<slug>/plan.md` in the vault; what the Principal starts or sets
  for a goal carries the goal and the activation that started it. A review, a fired schedule, and webhook material
  reach the Principal as activations: nothing posts a note to the user beside chat.
- **Steady and honest** (D104). A task the Principal starts runs in a session of its own. A failed review is never
  taken as accepted (one review again, then the user is told). The leading system prompt never changes mid-run:
  updates go into the conversation through `nypi_ai::transcript::prepare` (D126), never inside a tool span. A system
  prompt carries no counters and is ordered by what does not change. Audit records are written whole, without partial
  tool output. A browser that only looks at the entry asks nothing.
- **Review by dossier** (D87): the worker's `report.md` and the evidence manifest, which only the harness writes.
  `[tN]` never reaches chat's bubbles. An activation ends disposed of (a task, a store change, `stimulate_chat`,
  `ask_chairman`, or `conclude_activation`); the one nudge is the whole enforcement.
- **Four rings of context** (D88): the system prompt (cache-stable; what changes opens the activation),
  `<situational_radar>`, `<briefing_pack>`, the transcript. The pack never waits: words only, the vault's index only
  when free, no embedding, no network.
- **Every plane reports and scrubs alike**: its step to the board through `PlaneReporter`, and what it logs through
  the secret store's scrubber first. A process that runs for days scrubs with the home's one `LiveScrubber`
  (`nypi_core::shared::live_scrubber`, D124), never one made at start.

### The Global Duty Review (D145, D146, D149)

- **It is the one thing that starts work nobody asked for**: the Principal's `P2` activation
  (`nypi-core/src/global_review.rs`), started by the Principal's runner alone, by two clocks that are constants in
  code and one switch (`globalReview.enabled`, on by default, in `USER_ONLY_SETTINGS`).
- **Nothing else starts or holds back a review.** Never add a second trigger for unasked work, a setting beside the
  switch, a limit on a day's reviews or tokens, a budget, or a rest after a review that did nothing. The clocks are
  never told what a review came to, and the day's count is a record only. Tests inject every instant the clocks use;
  nothing sleeps.
- **One at a time, one Principal per home.** A review asked for by hand (`nypi review run`, `nypi goals review`) is
  the same activation. The Principal is the home's one hub's (D153), so the clocks take no lock; a hub being moved
  starts none.
- **It is the Principal's alone**: never a worker's task, a command's own process, or a model slot of its own. With no
  hub running there is no Principal to ask: the command says so; it never falls back.
- **Its opening is put together once, as it starts.** The radar says the goals, the tasks at work, and the near
  schedules; the review's own material is the briefing pack's `Idle` arm alone, as typed items; `principal-idle` holds
  the duties and no state. Never build a review's state where it is asked for, repeat what the radar says, or read
  prose to tell what a text holds. `Trigger::Idle.digest` is only the words handed in with a review asked for by hand.
  The vault's upkeep runs when a review starts, never for one let go or still waiting.
- **Stored names stay**: `dmn/passes.jsonl` (older kinds and reasons must keep reading), the origin and source `dmn`,
  the command's hidden alias, `?tab=dmn`. A settings file that names `globalReview.model` or `dmn.model` loads, the
  key ignored and left in place. Everywhere else it is the Global Duty Review, 全局履职复盘, `nypi review`.
- **What a review does is said in the prompts** and held by `prompt_book`'s tests (D146), which hold what must stay
  true, never a prompt's sentences (D159). A review never ends because
  a list ran out or a goal waits on the user: it goes on to deeper work for the user's goals, and `NOTHING` is only
  for when the running tasks are already the best use of every slot. A worker reports `Blocked` only for what the user
  alone can do. Never enforce any of this with a counter or a filter in code (D78).

### The Chairman and the General Manager (D154)

- **The user is the Chairman; Lucia is the General Manager** of their affairs (principle B2). The prompts keep saying
  "the user" and `{{user_ref}}`, never "the owner". Only the Chairman's decisions reach the user: money (spending, a
  paid purchase, a commercial commitment); credentials, two-factor codes, proving identity, and legal signing; an
  outside action in the user's name that cannot be undone (a push, an email or message to others, a public post or
  release, an outside change that affects others) or permanently deleting irreplaceable files with no backup; and a
  choice of direction where the user's own judgment is the point. The Principal decides everything else, a worker's
  `Blocked`, conflict, or question included.
- **Routine work is landed, not offered**: local edits, builds and tests, local commits and merges of verified
  changes, and cleaning up its own worktrees and branches. Never write a prompt that stops verified local work at a
  draft for permission. The user's uncommitted changes are never overwritten, reset, or stashed: while a checkout is
  dirty, work goes in a `nypi/<short-name>` worktree and stays parked until it is clean.
- **An update is not a quiz** (D220): finished work is told through `stimulate_chat`, which cannot ask, so it never
  becomes an `InboxItem::Decision`; only `ask_chairman` asks, with `choices` for a Chairman's decision alone, never
  for housekeeping. Under the Reversible Execution Rule a choice that can be undone locally and leaves the user's
  goals as they are (reusing or rewriting a patch, ordering or pausing a campaign, branches and local merges, an
  engineering approach, the next workstream) is the General Manager's. This is said in the prompts and the tools'
  schemas and held by tests, never by a filter in code that reads a question's words (D78), and it
  never loosens the Inspector, `Protected`, the sandbox, or the scrubber.

## Prompts and settings

- **The Principal's charter says what it is and what it commands** (D159): its ethos, the Chairman's four matters,
  its resources as facts, the duty review, and its protocol. How to do the work (probing, parallel runs, landing in a
  worktree) belongs in the workers' prompts, never back in `principal.md`.
- **Every prompt a model reads is a file**, `crates/nypi-core/prompts/<name>.md`, named in `prompt_book.rs` with its
  required `{{...}}` placeholders and rendered through `PromptBook`, so the user's `~/.nypi/prompt/<name>.md` holds
  from the next turn (D106, D108). Never hardcode a prompt in Rust. The worker charter is `worker.md`.
- **A model reads "the user"** (`{{user_ref}}` for the possessive), never "the owner" (D89). Prompt prose is plain and
  concrete: no jargon such as orthogonal, fan out, or gate.
- **Models are read live** (D126): a plane takes its model and thinking level at the start of each turn, activation,
  task, or call, through `LiveSettings::resolve`; never write a loader of a plane's own. A new model setting is a
  `SlotId`, a line in `MODEL_SLOTS`, and an arm of `model_setting`. Settings about safety stay read once.
- **A settings file that does not read is an error** (D156): only a missing file is the defaults. `Settings::load`
  fails with a typed `SettingsError`; never `.unwrap_or_default()` or `.ok()` it. What must go on reads through
  `KeptSettings::now` (said once, the last good read kept); a plane reads through `LiveSettings`. Write the user's
  settings through `Settings::save_global` or its conditional form `Settings::save_global_if`.
- **A trusted folder sets only what is listed** (D125): `PROJECT_SETTINGS` (`config/project.rs`); a new setting is the
  user's own until it is put there. `USER_ONLY_SETTINGS` lists what never may be: approvals, the reviewer, trusted
  credentials, the sandbox, env files, the task runner and coding agents, the hub, relay, board, channels, updates.
- **A trusted folder on another device sets less** (D91, D136): only `REMOTE_TRUSTED_SETTINGS` (the thinking level,
  compaction, retries, tools added to the approval list), read through `RemoteTrusted::read` alone. Never read the
  approval mode, env files, MCP servers, the sandbox, channels, the hub, the board, or command tools from a device,
  and put the hub's own values back when the run works elsewhere.
- **A trusted folder's programs** start only from a `.nypi/settings.json` whose digest the user's yes pinned for that
  very folder (D133). Read the file once, through `trust::ProjectFile`; never parse, show, or pin another read of it.

## Approvals, the sandbox, and secrets

- **Every approval question goes through one gate in the Inspector** (D109): the guard, then the approval reviewer,
  then the user. The reviewer may only let a call run (risk at or under `maxAutoApproveRisk`, never above medium);
  every other outcome, its own errors included, goes to the user. It never runs on chat's reads or on a question that
  is the user's alone (`Ask::User`, D134). A question unanswered within `approval.timeoutSeconds` is denied and closed
  everywhere. An approval is shown and closed by its own id, never cleared in bulk when a run settles.
- **What a shell command would run** is read by `inspector/shell.rs` alone.
- **`Protected` is the one definition** (`nypi-core/src/protected.rs`) of what the agent may not touch, used by the
  guard and the sandbox alike: nothing the agent can call writes inside `~/.nypi` or a project's `.nypi` folder, or
  reads key files. Keys, invite codes, join requests, `standby/`, `diverged/`, `env/`, NyPi.app's folders, and the
  user's service folders are in it.
- **The vault is written only in process**, through the `vault_*` tools, which check every path.
- **Every subprocess the agent can start goes through `Sandbox::command`**, a stdio MCP server included. It takes out
  the keys NyPi was started with (D76); env files are a private lookup, never exported to a subprocess.
- **The guard refuses the user's own commands from the agent**, by any path and after any global flags: `nypi hub`,
  `node`, `relay`, `devices`, `update`, `acp`, `mcp-bridge`, and the others it lists.
- **A socket in `~/.nypi/run` speaks as the user.** Nothing the agent can call may connect to one: the sandbox denies
  it, and the hub refuses its own children.
- **A secret's value never appears** in a prompt, a tool result, the session, a log, a URL, or a `Debug` impl (the fixed provider request in D169 is the sole URL exception): the
  agent names it by handle (`cred://scope/name`). Scrubbing is enforced where everything passes (D125): every tool
  result (the Inspector's observer), every audit record (`AuditWriter::write`), every session entry. Scrub a record as
  a value, before it is serialized, never its JSON text. A tool that stores or sends refuses a raw secret. Reading
  never makes a master key, and a keychain that does not answer is an error, never an empty store (D133).
- **What comes from outside is bounded as it is read** (D134): lines through `nypi_node::lines`, response bodies in
  `nypi-core` through `tools/body.rs`, connections through `nypi_node::accept`. Never Tokio's own `lines()` on what
  another program or machine sends, nor a response's `bytes()`, `text()`, or `json()` in `nypi-core`. A program kept
  running beside NyPi is a `child::GroupChild`.
- **Device tools** open files through `tools/files.rs`, hold a bounded amount of memory, and stop when their call is
  cancelled (D133). What a node sends or journals goes through `nypi_node::frame`.
- **What the user attaches** is kept once in the vault's `attachments/` and handled only in `nypi_core::attachments`
  (D141). Never write its bytes into a log, a history, a record, or the stream, never take a client's type or name for
  what a file is, and serve inline only a raster image.
- **Nothing of one user goes into a tracked file** (D97): no personal domain, gateway name, address, home path, or
  credential, in code, tests, examples, or docs. Examples use RFC 2606 names (`nypi.example.com`, `api.example.com`)
  and neutral placeholders (`gateway`, `GATEWAY_API_KEY`). There is no built-in entry: every path that uses the entry
  handles none quietly.

## The board (D86, D107)

- **The board reads, and acts only through its actions** (`nypi-board-proto`). It has no store of its own: it shows
  the planes from what they keep on disk, keeps no full prompt, and shows a secret as a `cred://` handle only.
- **Everything it sends is scrubbed.** Every answer of its API and event of its stream goes through `Board::scrub`,
  which scrubs the value before it is serialized; a new endpoint must too. Text put into the entry's HTML is scrubbed,
  then HTML-escaped; text that streams in pieces is scrubbed with a `StreamScrub` (D101), and a running command's
  `output_tail` whole.
- **A read fails as what it is** (D135): an endpoint whose read fails answers 500, never an empty 200. A read that
  only looks uses `Vault::open_existing` and `Vault::read`; a file that does not read is never shown as defaults or as
  nothing.
- **The page names the planes as they are** (Chat, Principal, Worker, P0/P1/P2, Briefing Pack, Cache Hit, Vault,
  Memory, Portrait; 全局履职复盘, 审批, 警报, 核验记录, 执行报告), keeps one live stream at its root, and keeps its deep links
  (`/?approval=`, `/?join=`, `/?turn=`, `/task/`, `/activation/`, `/trace/`) and every older address working.
- **One read model** (D121, `nypi-core/src/read_model/`): what reports on the planes reads them through it, with one
  causal graph keyed by `trace_id` (a record that continues a piece of work carries it on), one economics, and one
  cache hit rate, `cache_read / (input + cache_read + cache_write)`. The audit log's and the activations' stories are
  parsed there alone. What is kept between reads is a `ReadCache` its reader owns, holding what was made of a file,
  never its messages: never add a process-wide cache. A new field of a stored line is `#[serde(default)]`, so older
  lines still read.
- **The board runs inside the hub's process** on a Tokio runtime of its own (D127); runtimes report to it in process
  (the home's `Desk`), with no `board.sock`, `board-public.sock`, or `talk.rs`. What the user says on the board is
  never counted as somebody reading. Standalone `nypi board` is the fallback when no hub runs.
- **Who is watching** (D125): a live stream counts as the user watching, and holds back notices elsewhere, unless it
  is opened with `passive=1` (NyPi.app's menu-bar stream always; the page's while it is hidden).
- **The board sends only what is read** (D147). A field, a type, or an endpoint comes with its reader (the page or
  NyPi.app; search both) and goes with its last one: never add one for a reader that may come. The home screen (`Now`)
  is made again at every hint and every look: it holds only what is drawn from it, what one view shows is read by that
  view, and a look never goes over the day's records again. Write no branch for a board of another version.
- **The fleet Overview** (D167) starts with the heartbeat of the hub's own node. Use device-reported facts, ACP
  session lifetimes, typed task destinations and the economics read model. Cancel a blocked task through the board
  action and the conditional ledger append for the displayed record.
- **The board hears of what is written, and reads it once** (D157). What NyPi writes in the hub's process that the
  home screen shows tells the board: `board_link::committed` with its `CommittedLog`, or the devices folder's or the
  settings' own signal. A new such store comes with its hint, never with a shorter look. The board looks at a file's
  state only through `stamps` (`FileStamp`), reads the ledger as `Ledger::snapshot`, and reads the audit log and the
  traces' links only through its `ReadCache`: never a copy of the ledger, a second reader of an audit file, or a stamp
  of its own.
- **The wire carries facts, the page carries words** (D148, D158). A state is a typed set in `nypi-board-proto`: send
  no label, title, or sentence for something enumerable (a span's label, a topic, an event, an action's outcome go as
  a kind with its parts; names, ids, paths, and what somebody wrote ride inside as they are), and parse none on the
  page. A new state is a variant with its
  tag in `contract/golden.json` and its word in the page's one vocabulary, `src/lib/words.ts`, keyed by the wire's
  union so that a variant with no word fails `npm run typecheck`: never give a view a table of its own, key one by
  `string`, or fall back to the raw tag. Tags stay as the logs and addresses hold them (`P2 Idle`, `idle`, `dmn`): a
  set read from stored lines ends in `#[serde(other)]`, a set the board works out is closed, and a filter that names
  no tag matches nothing. What is cut for display is cut in Rust. Free diagnostics (an outcome's `detail` too) stay
  English, drawn as technical lines, never joined into a Chinese sentence.
- **What waits on the user is one list, drawn once** (D146): `Now.inbox`, the only list and the only count (every
  badge, the window's title, and NyPi.app's menu-bar item read its length; NyPi.app posts no banner for a `Decision`).
  It never holds a task's raw note, and never reads the ledger (D152): what a task asks is the Principal's to decide
  or to ask as a decision, and a task that has not ended stays in `Now.graph` until it ends. What Lucia asked and
  nobody answered is an `InboxItem::Decision` addressed by its turn id (D162). Keep its bubble reachable until
  that turn is answered or acknowledged. Interpret untargeted legacy user records only in the turn-log fold and
  historical choice display. Never add a second
  place that lists or counts what waits, draw an item twice, or work out on the page what waits.

## The hub: shell, records, channels

- **One hub per home** (D153): whoever holds `run/hub.sock`, the daemon or, where none runs, a terminal while it is
  open (`daemon::Hosted`, the daemon's own service). Never let a second process write the planes' files, run a
  schedule's prompt, a review, or a resume outside the hub, or add a lock or a bridge between two hubs of one home.
  The supervisor, while no hub answers, only alerts and resends. A command that chooses a runtime is refused while a
  hub runs; the hub's commands typed on its machine are carried to it.
- **One conversation** (D79, `PrimaryStream`). Never key conversations by folder: where work is done is the focus of
  the message, and a call is judged for where it goes and carried out under that node's own rules. A new device tool
  must work with a folder given per call.
- **One shell** (D123, `nypi-hub/src/shell/`). Every thread speaks the protocol through it; what depends on the planes
  goes behind the `Planes` trait (`three_planes` for every conversation, `worker_only` for the RPC mode and a job's
  thread, D152), and `shell::tests` sends both kinds the shell's commands. What the Principal decides of a prompt
  that is not the user's words is `principal::handed`, never the shell's.
- **Records and commands are typed** (D128, D150, D155): a record is emitted as a `nypi_hub_proto::Record`, matched in
  process, serialized once, where it leaves; a command is a `nypi_hub_proto::Command`, handed over typed in process
  and read once where a line arrives (`Request::read`). Never build either as a `json!` value, re-parse a line inside
  the process, match a type by its text, or serialize a value of core's to parse it back. A new record is a `FromHub`
  variant, a new command or field a `Command` one, each with a wire-shape test. A prompt's origin is an `Origin`, and
  the Principal is handed its `Kind`.
- **A record is worded once** (D155), by `nypi_hub::records::said_of`, undecorated: a front end adds only its
  brackets, colour, or capital, never words of its own for what the record says, and never takes the shared words
  apart.
- **Whose a record is, is told by its trace** (D136, D152): a record of a piece of work carries `trace_id` from the
  response that begins it to its last word, and an exchange begins only when a response names one. What an interface
  or a channel asked is followed by `nypi_hub_proto::ExchangeTracker` alone, which is given every record: never count
  running tasks, guess by order, or keep a flag beside it (whether the conversation's own run is under way is its
  `own_run`). `ChatSettled::working` says whether this reply handed something on, never whether the pool works. The
  pool's tasks are lanes: only the prompt does not wait for them.
- **One copy of the conversation in the program**: `nypi-cli` follows records through one `Conversation`, for every
  interface, and reaches the hub through `Link::reach`.
- **A channel is not an interface** (D81; `nypi-hub/src/channels/`): it holds no model, session, or tool, and hands
  what comes in to the conversation through a `Port`. What comes from outside the user (the inbound webhook) is saved
  as material with a `source` that is not the user's: never the user's words, never an instruction. A channel's
  secrets are read from the secret store by handle: one that authenticates callers does not start without its secret,
  and a handle that is named but holds nothing keeps the channel off (D91).
- **WeChat** (D168) accepts only the self-bound account's direct messages. Bind through the local user socket while
  the daemon runs. Join the old account's poll before installing its replacement. Seal bot and context tokens.
- **WeChat push** (D169) tries ClawBot first, then configured WeCom or ServerChan webhooks in order until one accepts.
  Keep the delivery receipt in the outbox. Resolve each fallback's secret handle only for its fixed provider HTTPS
  request. The expanded URL and the provider's error text must never enter settings, diagnostics or receipts.
- **Notices, the terminal, the supervisor** (D136, D203). NyPi.app acknowledges a desktop notice after macOS accepts it, and
  never from a test binary of any crate (D159: tell one by `notify::under_test`, never by `cfg!(test)` alone); a
  webhook follows no redirect; only `Outbox::compact` rewrites the outbox. The full-screen UI measures text by
  grapheme cluster and puts the terminal back on SIGTERM and SIGHUP too. The supervisor's services are
  `supervisor::Managed`, one loop for all, stopped side by side.

## Coding agents and the Fabric

- **A task may run on a coding agent over ACP** (D109, D110), as the task runtime's driver: its ledger, session,
  `[tN]`, and review stay the harness's. A harness is a node's, hosted from that device's own settings: the hub only
  names it, and never sends a program or a flag to a node.
- **Open an ACP connection with `acp_worker::session::handshake`** (D156), the one `initialize`; `nypi acp check`
  sends the same body.
- **Start an agent only through `acp_worker::launch`**: inside the device's sandbox, NyPi's keys out. A flag that
  skips questions goes only to a task's agent whose device turned `approval.mode` off or set `skipPermissions`, by
  `LaunchInputs::skips_questions` alone, never to the Principal's or `nypi acp check`'s (D137, D159); an agent's own
  `sandboxFlag` never where the user turned the sandbox off. Rely only on ACP's standard fields, never an agent's tool
  names. An agent never writes the vault, and a test never starts a real one.
- **The Fabric is the agent's one way out** (D110): it reaches the user's other devices, the vault (reading only), and
  `cred://` requests only through the task's Fabric MCP server, whose `FabricSession` is the one gate (the Inspector
  as a worker's call, then the target node's own guard and sandbox, then the scrubber, then the evidence). Only a
  permission request naming the session's own nonce server is answered without asking. `tasks.fabric` is in
  `USER_ONLY_SETTINGS`.
- **Dispatch and completion are separate facts** (D163). Retry a prompt only after proven non-dispatch. Bound
  reconnect frames by count and bytes, sequence and acknowledge them on the same session. Preserve unknown stop
  reasons. A turn failure ends its session; a broken process ends its connections.
- **Every worker round takes a pool permit** (D163), including a send-back. A call with no progress listener
  requests only its final result.
- **Codex speaks app-server on its node** (D163). Keep model selection, approvals, Fabric and Principal tool reporting
  on the same ACP interfaces as agy. Local executable discovery and a dated protocol check are distinct facts.
  Count external harness runs separately from NyPi's API spend. Preserve PATH precedence in background services and
  search the standard user and local bin directories for a bare harness name (D164).
- **Calls and sessions end separately** (D111): Fabric calls are cancelled per connection and per turn, never by one
  cancel for a session's life. A link's end is not an ACP session's end; a frame of an unknown session is answered
  `acp_close`. A remote device's `mcpTransport` is its own.

## Machines, the one hub, and updates

- **What a machine's link may do is decided in one place**, `daemon/remote.rs` (D80, D93, D94): by the trust it was
  admitted with (`personal` or `exec-only`) and the purpose its first line names (`node`, `talk`, `join`, `leave`,
  `probe`), never by anything else it says or the way it came. A `node` link is read as the node protocol only; only
  `talk` from a personal machine reaches the conversation; `join` and `probe` never reach it or the Principal.
- **The hub's commands from a personal machine** (D96, D125) run only when `protocol::admin_allowed` names the command
  and the parsed command passes `carried` (`nypi-cli/src/admin.rs`). A new command goes in exactly one of
  `ADMIN_COMMANDS` and `NOT_CARRIED`, and in `hub_use`; a carried one prints through `outln!` and `errln!`, reads no
  input of the hub's, and starts no run. Never judge a carried command by its argv's positions.
- **Trust comes from the pinned key alone** (D94): nothing is trusted from mDNS, a list of addresses, or the relay
  until the TLS handshake shows the pinned hub key, and among hubs with that key the highest epoch wins. The relay
  keeps only the key's fingerprint, the epoch, and the instance id, passes a link's frames unread, takes the hub's
  control connection only when the hub key signs its challenge, and believes a forwarded client address only from
  loopback, and then only the named `trustedHeader` or a list's last entry (D99).
- **Browsers and join requests.** A browser through the entry needs a session the user admitted, never the local token
  (D127). Join requests are limited, expire, and never reach the conversation or wake the Principal.
- **There is exactly one hub** (D95): the relay takes only the highest epoch, nodes refuse a lower one, and a hub
  shown a higher one by its own key steps down and sets its state aside under `diverged/`; nothing is merged. Stepping
  down takes a `ProvenEpoch`, never a hello, an mDNS packet, or the relay's word (D133). At no point may two daemons
  take work. Abort the entire batch on a source read error. Check the complete manifest against disk before acknowledging
  the final batch and before promotion. Commit the designated peer, instance, epochs and digest with the retiring
  node role. Recover a lost release by confirming that exact commit over pinned TLS (D164).
- **The hub's state travels narrowly** (D95): with its secrets and keys, only to `personal` machines, only over the
  pinned TLS link. It never appears in a log, a prompt, a tool result, an output, or the board, and nothing outside
  the NyPi home is written on the machine that receives it.
- **Updates** (D98, D99, D126, D133). Only the program updates itself. Nothing replaces `~/.nypi/bin/nypi` until the
  Ed25519 signature, the archive's size and SHA-256, and the new binary's `--version` have checked out; every step
  that changes it is a rename. Releases come over HTTPS only, with the release key built in; tests use loopback and a
  key of their own. An update is not in place until nothing of the old binary runs. Only the user, on that machine,
  goes back to an older version, and whatever changes the installation holds `Changing`.

## Storage and processes

- **Derived indexes (D165).** Keep canonical Markdown, JSON and JSONL readable on their own. Maintain the vault's
  SQLite WAL/FTS5 cache in `nypi-vault`, exclude its files from standby sync, and accept vectors only against the
  digest of their complete input. Index causal and workspace keys as journal cursors advance.
- **Daily work (D165).** Cap settled history alone. Resolve reports by task and round through archive moves. Promote
  clean specialist rounds after acceptance. Reconnect from current snapshots and retain bounded notification receipts.
- **Logs go through `nypi-vault`** (D126, D150): append with `jsonl::append` or `append_all`, under the file's one
  write lock (`append_unsynced` for the audit log); decide a change from what a log holds with `Folded::append_with`;
  fold with the state's own `LogFold`; read lines with `jsonl::records`. Never give a store a write lock of its own,
  open a log by hand, or read one with `read_to_string`.
- **JSONL reads retain their meaning** (D161). Leave a partial tail pending, reset a replaced file, and propagate
  open or read errors without advancing the cursor. A board read that fails returns HTTP 500.
- **Whole files go through `nypi_vault::atomic`** (D126), never a fixed `.tmp` name; a text whose versions are kept
  (`goals.md`, `self.md`) through `atomic::replace_with_history` alone, from async code inside `spawn_blocking`
  (D150). What NyPi writes in its home is 0600, its folders 0700.
- **Run files and pids** (D133): a process's file in `run/` is a `ProcessStatus`, written whole. Never take a recorded
  pid for alive, or signal it, by the number alone: use `process_status::Process`. In NyPi.app verify the same kernel
  start timestamp before accepting a board or supervisor record, and write it in the app record (D164).
- **A lock between processes is a `RoundLock`** (D83), never `flock`.
- **Shared things go with their last holder** (D124): what runtimes share by a home or a path is held through
  `nypi_core::shared::SharedByKey`, never a process-wide table. A static is for what never changes once made. What one
  hub owns is handed to what needs it, never registered for the process (D128).
- **Async code waits on signals**: it never sleeps a thread or polls the disk for what this process changes, and looks
  at the disk only slowly, for what another process may have written.
- **What the hub's service starts ends with it** (D130): a spawned task is held by the task or `JoinSet` that owns it,
  never left detached, and the channels stop on the service's own token.

## Code and tests

- Every file starts with a `//!` comment saying what it is for. Comments explain non-obvious reasons, not what the
  next line does. States and results are tagged enums.
- Tests use the faux provider (`nypi_ai::providers::faux`) or local mock servers: no network calls, no paid tokens.
- `nypi eval` is the other kind of check (D78, D90): it runs the benchmark with a real model and costs what that model
  costs. Its harness is tested with scripted models; a new scenario keeps one check for both modes (the worker alone,
  and `--three-planes`). It pins the Principal to `native` and keeps reviews off.

## Commands

```bash
scripts/check.sh                        # every check, in order: hygiene, page, macos, rust
scripts/check.sh rust                   # only the steps named
scripts/check.sh --staged               # the steps that fit what is staged (the pre-commit hook)
CARGO_INCREMENTAL=0 scripts/check.sh    # without incremental files, to spare the disk (CI sets it)
```

- **`scripts/check.sh` is the one place the checks are written** (D151). The pre-commit hook
  (`scripts/githooks/pre-commit`; enable it once per clone with `git config core.hooksPath scripts/githooks`) and CI
  (`.github/workflows/ci.yml`) only call it: add, change, or drop a check there and nowhere else. Its steps:
  - `hygiene`: nothing of one user and no key is in the tree (D97).
  - `page`: `npm run typecheck`, `npm test`, and `scripts/build-board.sh`, for `crates/nypi-board-ui`.
  - `macos`: `scripts/check-macos-contract.sh`, NyPi.app's compile, its icons, and its build script's syntax (macOS
    with swiftc; skipped elsewhere, where CI's macOS job runs it).
  - `rust`: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and
    `cargo test --workspace`.
- **The page is built before any cargo step.** `scripts/build-board.sh` (Node 20 or later) builds it into
  `crates/nypi-cli/assets/board/` (not committed), which `nypi` embeds as it compiles: rebuild `nypi` afterwards, and
  never run the script or the `page` step while a cargo build or test of this checkout runs.
- `scripts/nypi-gen-models.py` regenerates `crates/nypi-ai/data/models.json` from Pi's catalog. Run it after
  `(cd ../Pi/packages/ai && npm run generate-model-catalog)`. Set `PI_DIR` if Pi is elsewhere.
- `swift scripts/make-icon.swift` (macOS, from the repository root) renders the icon into `docs/brand/` and the
  board's icons into `crates/nypi-board-ui/static/`; `--app <folder>` renders NyPi.app's. Change the mark there, never
  in the generated files.
- `./scripts/build-macos-app.sh` (macOS) builds the board, `nypi` in release, the icons, and the Swift app into
  `dist/NyPi.app` and the macOS release archive. The app's executable is `NyPiApp`.
- Commit only when asked. Stage explicit paths.
