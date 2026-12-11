# NyPi development rules

NyPi is the Rust workspace in `crates/`, accompanied by the board's page in `crates/nypi-board-ui/` (a React +
TypeScript web app, not a Cargo package; decision D107) and by `apps/macos/` (decision D103): NyPi.app, a thin,
dependency-free Swift/AppKit shell around the `nypi` binary that holds no model, session, or tool; it shows the workspace
page in a window, keeps a menu-bar item, and posts native notifications, and acts only through the board's actions. The
upstream Pi TypeScript sources are a read-only reference in the sibling checkout `../Pi` (decision D18). Pi's own rules (`../Pi/AGENTS.md`) apply only there;
never edit that tree.

## Before changing behavior

- Read [docs/principles.md](docs/principles.md), [docs/architecture.md](docs/architecture.md), and
  [docs/roadmap.md](docs/roadmap.md). Design changes must trace back to a principle.
- architecture.md's body (§1–§4) describes the system as it is; its decision log (§5) keeps the history. When a
  change supersedes something, rewrite the body and add a decision, rather than appending "superseded" notes.
  Finished stage plans live in [docs/plans/](docs/plans/) and are not edited; [docs/overview.md](docs/overview.md)
  is a summary in Chinese that must match the code too.
- Work on the hub, front ends, tools, or the board follows [docs/devices.md](docs/devices.md) (decision D66): one
  hub holds the loop and all state, a node on each device carries out its calls, interfaces only talk and watch.
- Name parts of the system plainly, by what they are (hub, node, interface), not by metaphor.
- When a decision changes the architecture, update architecture.md (including the decision log) and the roadmap
  status in the same change.
- When porting a Pi mechanism, read the TypeScript source in `../Pi/packages/` in full first. Keep Pi's behavior unless the
  docs record a decision to differ.

## Code

- Layering: `nypi-ai` <- `nypi-agent` <- `nypi-vault` <- `nypi-core` <- `nypi-hub` <- `nypi-board` <- `nypi-cli`.
  Never depend rightward. `nypi-mesh` (decision D130) sits beside `nypi-core`, below the hub: how machines find,
  join, and reach the hub (`instance`, `pairing`, `reach`, `direct`, `mdns`, `ws`), the relay, the hub's state as it
  is copied and moves (`state`, `standby`), and the owner-only sockets (`owner_socket`). It depends only on
  `nypi-vault` and `nypi-node` (never `nypi-ai`, `nypi-agent`, `nypi-core`, `nypi-hub-proto`, or anything above;
  `cargo tree -p nypi-mesh` shows it), names its own Tokio features, and reads no settings file: the hub hands it
  what it uses, in one place (`nypi_hub::mesh`: `MeshSettings`, `RelayConfig`). `nypi-eval` (the offline benchmark,
  decision D78) sits beside `nypi-hub`: it depends on `nypi-core`
  and below, and only `nypi-cli` depends on it. `nypi-hub-proto` (what an interface and the hub exchange: the
  ambient focus, roles, task summaries, and every record the hub sends, typed, with `ExchangeTracker`, which follows what
  was asked through them; serde only, decisions D79, D128, D136) is used by `nypi-hub` and `nypi-cli` (the board
  reaches the hub's records through `nypi-hub`) and depends on nothing of NyPi. `nypi-vault` is what NyPi keeps (episodic memory, the Markdown vault and its index, the asset
  registry, the secret store, and the append-only logs, locks, and whole-file writes they are built on) and what every
  process stands on (decision D130: NyPi's home and its files, `home::Paths` with `real_path`; the run files,
  `process_status`; the round lock), which `nypi-core` re-exports; it knows nothing of the runtime and depends on no
  NyPi crate (decision D126): no model call, no tool. The stores name an
  embedding source by `nypi_vault::embed::Embed` (implemented in `nypi_core::embedding`), rank by one blend
  (`ranking.rs`), and the tools that reach them (`vault_*`, `asset_manage`, `memory`) are `nypi-core/src/tools/`'s. The hub
  (threads, jobs, channels, the protocol) is `nypi-hub`; `nypi-board` is the board service (decision D122): its API,
  live stream, actions, and reads of what the planes keep, with nothing of `nypi-cli`; `nypi-cli` is the program, its
  interfaces, and the supervisor, and it runs the board, handing it a `Host` (the page's files, embedded by
  `nypi-cli/build.rs` from `crates/nypi-cli/assets/board/`, and the supervisor's liveness). The owner-only sockets in
  `~/.nypi/run` are bound through `nypi_mesh::owner_socket`. `nypi-node` (what carries out calls on a device) and its wire types `nypi-node-proto` depend on no
  model, session, provider, or store code, so they build for a phone: keep it that way, and keep `nypi-node`'s Tokio
  features to what it uses (each crate names its own; the workspace names none). The board's wire types
  (`nypi-board-proto`, serde only) sit beside them; the board's page (`crates/nypi-board-ui`, React + TypeScript,
  decision D107) reads them through `src/api/generated.ts`, which `cargo test -p nypi-board-proto` renders from the
  Rust types with `ts-rs` (a dev-dependency only) and fails on when it is stale (decision D123): after changing a
  wire type run `NYPI_BLESS_CONTRACT=1 cargo test -p nypi-board-proto`, extend `contract/golden.json` until every
  variant is covered, and fix what `npm run typecheck` then shows. Never hand-mirror a wire type or recompute a value
  the wire carries (an inbox item's `key`); NyPi.app reads the board's JSON only in `apps/macos/BoardWire.swift`,
  checked against the fixture by `scripts/check-macos-contract.sh`. The page talks to the board only through
  its HTTP API and live stream, and nothing it uses may inject `<style>` or need `eval`: the page's
  Content-Security-Policy allows only its own scripts, styles, and fonts.
- A tool that touches the device (files, the shell) is the node's: the agent calls it through the thread's `Place`
  (nypi-core/src/place.rs). A tool that is Lucia's own (memory, schedules, goals, delegation) stays with the runtime.
  This computer is one node per runtime (`device::local_node`, decision D129) for the runtime's folder and every
  other folder here: never build a second local node, and make a device tool with `create_device_tools`, never with
  Lucia's own (`create_own_tools`). The place holds no focus: where a run works travels in each call's `ToolContext`
  (`focus`) and is given to every gate; never keep a run's focus on something two planes share.
- Around a tool call are two roles, kept apart (decision D129): a gate (`nypi_agent::ToolGate`, the Inspector's guard,
  reviewer, and user) may refuse it before it runs; an observer (`ToolObserver`: the Inspector's scrubbing, the
  ledger's record, the `[tN]` reference) follows the calls that ran and may rewrite their results. Never tell one
  hook from another by its address. `nypi_agent::Agent` is NyPi's own in-process loop alone; another way a run's turns
  are taken (an ACP agent) is a `runtime::Driver` that drives the same `AgentHandle` and reports the same events.
- What one run is (its task id and send-back round, workspace, campaign, trace, focus, thinking level, origin) is a
  `RunRequest` given to the run (decision D129); never add a setter that leaves a value on the `Runtime` for the next
  run, and put back what a run changed for its own sake when it ends. A run's abort scope is begun once, by whoever
  prepares it (`AgentHandle::begin_scope`), and covers its preparation (a compaction) and every request of it. A task
  keeps one `TaskId` across its send-back rounds (`LedgerEvent::Reopened`); never mint another id for a round.
- A specialist is native (decision D129): delegated to synchronously (`delegate` waits for the report) or carrying a
  pool task (`TaskBrief::specialist`). Never run an agent CLI as a specialist again (a profile saying `external` is
  refused): a coding agent is an ACP runner, a program a command tool. Parallel work and racing are the Principal's,
  through the pool.
- Three planes, kept apart (decision D84). Chat (`nypi-core/src/chat/`) is the only module that speaks to the
  user; it reads everything and changes nothing. It answers in two stages, inside the one plane (decision D114): a
  first reply with no tools that never waits (recall by words through `MemoryValve::consider_now`, no embedding), and,
  when that reply ends `[[LOOKUP]]`, a lookup on an agent of its own whose tools are the read-only wrappers and the
  time-boxed device reads in `nypi-core/src/introspect.rs`, `inspect_task` and `inspect_system`
  (`nypi-core/src/observe.rs`), and `web_fetch`, called side by side. A request goes up when a reply ends
  `[[PRINCIPAL]]` or `[[INTERRUPT]]`, with the user's own words; there is no tool for it, and chat drafts no topic.
  Markers are taken off by code (`MarkerFilter`) before anything is shown, logged, or sent: never let one reach
  a bubble, `chat/turns.jsonl`, or `conversation_slice` handed to the Principal or a lookup. Stage 1's own private
  history (`agent.messages`) strips legacy/stray tool calls and keeps only a Principal handoff's trailing
  `[[PRINCIPAL]]` / `[[INTERRUPT]]` marker so the model sees positive examples of its own format. Only a lookup's
  reply joins chat's history, as text appended to the reply it follows, never its tool calls or results. What chat
  is doing (answering, a lookup promised or running, a stimulus phrased, the user's focus) is one state behind one
  lock (`chat/state.rs`, decision D129); never add a flag of its own beside it. The Principal
  (`nypi-core/src/principal/`) decides: it holds the stores' tools, the task pool's, and `stimulate_chat`, its
  only way to the user, and no shell, device, network, or MCP tool. The task pool's workers act. A tool that
  changes a store is the Principal's or a worker's; one that touches a device or the network is a worker's, with one
  exception: chat's `web_fetch` (decision D105), a GET of one public `https://` page whose safety is code, not
  prompt: no credentials, every resolved address public and pinned for the connection, redirects checked again,
  3.5 seconds at most, the result scrubbed. A device read of chat's never waits on an approval
  (`Inspector::allowed_unasked`) or longer than 1.5 seconds, and neither does `web_fetch` (refused rather than asked). What
  the planes log (`chat/turns.jsonl`, `principal/activations/`, `stores/decisions.jsonl`) goes through the secret
  store's `SecretScrubber` first.
- The Principal runs on an ACP agent (`principal.runner`, `agy` by default) or in NyPi's own loop on `principal.model`,
  which also takes over when the agent fails (decision D137, `principal/{acp,lockdown,fallback}.rs`). An agent there has
  the Principal's own tools over its session's MCP server and nothing else: each call goes through
  `AgentConfig::carry_out`, no other permission question is answered yes or put to anybody, and a tool it ran unasked
  stops its turn. An activation it dropped is never done twice: from the start only when nothing was changed, else from
  its transcript. Each activation has a session of its own in the one warm program. `runner`, `fallbackToNative`,
  `fallbackCooldownSeconds`, and `acpModel` are in `USER_ONLY_SETTINGS`, and `acpModel` is never `model`. Who runs it is
  read through `PrincipalSettings::runner_for`, and on the board through `settings::principal` alone; the board's two
  actions take only what it offers. `nypi eval` pins it to `native`.
- A goal's campaign is `10-projects/<slug>/plan.md` in the vault (decision D85). What the Principal starts or sets for
  a goal carries it (`goal` on `TaskBrief` and `start_task`, `goal_id` in the ledger, `goal` on a schedule), with
  the activation that started it. A Global Duty Review, fired schedules, and webhook material reach the
  Principal as activations when chat is in front; nothing posts a note to the user beside chat.
- One thing starts work nobody asked for (decisions D145, D146, D149): the Global Duty Review
  (`nypi-core/src/global_review.rs`), the Principal's `P2` activation in which Lucia goes down her five duties (the
  tasks at work, what she promised, the goals, deeper work that serves them, quiet). The Principal's runner alone
  starts it, by two clocks, each in its own state of the pool (every ten minutes while no task runs; an hour after the
  last review while tasks run), and one switch (`globalReview.enabled`, on unless the user turned it off, in
  `USER_ONLY_SETTINGS`). Never add a second trigger for unasked work (not in the scheduler, the supervisor, the shell,
  or a job), a setting beside the switch (the clocks are constants in code), or anything else that holds a review
  back: no limit on a day's reviews or tokens, no budget of its own, and no rest after a review that did nothing. The
  clocks are never told what a review came to, and the day's count is shown as a record only. The clocks are given
  every instant they use: tests inject them and nothing sleeps. A review asked for by hand (`nypi review run`, `nypi
  goals review`) is the same activation (`principal::handed`), there is one at a time, and a hub being moved starts
  none. One Principal of a home runs the clocks: it holds the round lock `run/review.lock` for its life, and another
  process's Principal (a terminal's own session beside the hub) starts none. Every review is a line in
  `dmn/passes.jsonl`, whose older kinds and reasons must keep reading, and `nypi eval` keeps reviews off in its
  isolated settings.
- A Global Duty Review is one thing, put together once (decision D149). It is the Principal's alone: never run one
  as a worker's task, in a command's own process, or on a model slot of its own. Asked for by hand with no Principal
  to ask, the command says that a review runs on the Principal and what would give one, a chat model first
  (`review::no_principal` in `nypi-cli`); it never falls back. Its opening is made as the review starts, each thing
  once: the radar is every activation's and says the goals, the tasks at work, and the near schedules; the review's
  own material (the tasks not at work, the commitments in memory, the vault's inbox and upkeep, the reviews before)
  is the briefing pack's `Idle` arm alone (`briefing.rs`), as typed items (`BriefingKind`) the board's Briefing view
  draws; `principal-idle` holds the duties and no state. Never build a review's state where it is asked for, say in
  the pack or the message what the radar says, or read a text's prose to tell what it holds. `Trigger::Idle.digest`
  is the words handed in with a review asked for by hand and nothing else (an older story's state still reads). The
  vault's upkeep (`review_log::consolidate`) runs in `Runner::upkeep`, when a review starts, never for one let go or
  still waiting. Its name is the Global Duty Review, 全局履职复盘 on the page, `nypi review` on the command line,
  with the pass log and the upkeep in `nypi-core/src/review_log.rs`. `dmn` stays only where it is stored or already
  typed (`dmn/passes.jsonl`, the origin and source `dmn`, the command's hidden alias and `protocol::OLDER_NAMES`,
  `?tab=dmn` led to `?tab=review`), and a settings file that names `globalReview.model` or `dmn.model` loads, with
  the key ignored and left in the file.
- What a review does, and what of a worker's trouble reaches the user, is said in the prompts and held by
  `prompt_book`'s tests (decision D146; `principal.md`, `principal-idle`, `goal-review`, `worker-rules`, the
  `principal-review-*` prompts). A review never ends because a list ran out: when the listed `[ ]` items are done or
  wait on the user it goes on to deeper work for the user's goals, and `NOTHING` is only for the rare case where the
  running tasks are already the best use of every slot. A worker reports `Blocked` only for what the user alone can
  do, and works around local trouble that can be undone or reports the facts as `Done`. The Principal decides a
  worker's `Blocked`, conflict, or question itself unless it meets one of the four boundaries (spending money;
  credentials or two-factor codes; proving identity; an outside action that cannot be undone, or overwriting the
  user's own files) or a choice of personal preference with real stakes that no draft can try first. Never write a
  prompt that lets a review stop because a goal waits on the user, or that has the Principal pass a worker's question
  on unexamined, and never enforce either with a counter or a filter in code (decision D78).
- What the planes run on stays steady and honest (decision D104): a task the Principal starts runs in a session of
  its own; a failed review is never taken as accepted (one review again, then the user is told); no failed reply is
  kept in chat's history; the leading system prompt never changes mid-run on any provider (updates go into the
  conversation, placed by `nypi_ai::transcript::prepare`, the one request pipeline every adapter uses, decision D126:
  in place only on a wire with a role for them, else `[System update]` user turns, never inside a tool span); `<portrait>` and other cache-stable sections carry no counters; audit records are written whole and
  without partial tool output; and a browser that only looks at the entry asks nothing.
- How much ceremony a task gets is the model's call (decision D105); what keeps it safe is code. A workspace, a
  `## Done when`, `report.md`, a status line, and a review are chosen, not forced: a quick lookup runs with
  `workspace: false` and `review_policy: "direct"` (its Done answer goes to chat with no review), heavier work with a
  workspace, `done_when`, and a review. Do not add defaults that bring the rituals back.
- The Principal reviews a settled task by its dossier (decision D87): the worker's `report.md` (or its reply) and the
  evidence manifest `evidence.rs` draws from the task's session, which the worker cannot write. Keep the manifest the
  harness's, and keep the Principal's system prompt cache-stable (`principal.md`, `<portrait>`, `<self>`): what
  changes opens the activation. A user's, review, or schedule activation ends disposed of (a task, a store change,
  `stimulate_chat`, or `conclude_activation`); the one nudge is the whole enforcement. A process that runs for days
  scrubs with a `LiveScrubber`, never a scrubber made once at start, taken from `nypi_core::shared::live_scrubber(home)`
  (one per home, decision D124), never made with `LiveScrubber::new` outside `nypi-vault`.
- Prompts and every string a model reads call the person "the user" (`{{user_ref}}` for the possessive), never "the
  owner" (decision D89). Prompt prose is plain and concrete: no jargon such as orthogonal, fan out, or gate.
- An activation's context is four rings (decision D88): the system prompt, `<situational_radar>`, `<briefing_pack>`,
  its transcript. The pack (`briefing.rs`) is made before the first model call and must never wait: words only, the
  vault's index only when free (`search_now`), no embedding, no network. Chat and the Principal report their step
  to the board through the process's board link (`PlaneReporter`); a new plane does the same.
- The board shows the planes from what they keep on disk (decision D86): it reads, and acts only through the
  actions in `nypi-board-proto`. Every answer of its API and event of its stream goes through `Board::scrub`, which
  scrubs the value before it is serialized; a new endpoint must too, and answers 500 when its read fails, never an
  empty 200. Text put into the entry's HTML pages is scrubbed (`Board::scrub_text`), then HTML-escaped. Text that streams in pieces (a reply to the board or to Telegram) is scrubbed with a
  `StreamScrub` as it comes, since scrubbing each piece alone misses a secret split between two (decision D101); what
  a plane writes reaches the board as its flight (`PlaneReporter`), whole when a board connects mid-turn; a running
  command's `output_tail` is scrubbed whole before it is kept or sent. The board's page (decision D107) is mission
  control for the three planes: it names them as they are (Chat, Principal, Worker, P0/P1/P2, Briefing Pack, Evidence
  Manifest, Cache Hit, Vault, Memory, Portrait; the Global Duty Review is 全局履职复盘), keeps one live stream at its root, and keeps its deep links
  (`/?approval=`, `/?join=`, `/?turn=`, `/task/`, `/activation/`, `/trace/`) and every older address working. Traces,
  Brain, and telemetry are read from what the planes already log (`board/traces.rs`, `brain.rs`, `telemetry.rs`),
  and so are the attachments beneath a chat reply (`planes::attachments`: a task's report and evidence by the ledger
  ids a `Stimulus` names in `task_ids`, its notes and `artifacts`, and the lookups a turn made; decision D114): no
  store of their own, no full prompts kept, and secrets as `cred://` handles only, never the secret store's values.
  Usage is logged split by cache (uncached input, cache reads, cache writes, output) with `#[serde(default)]`, so
  older lines still read. What reports on the planes reads them through the read model (`nypi-core/src/read_model/`,
  decision D121): one causal graph keyed by the `trace_id` every plane writes (a new record that continues a piece of
  work carries it on), one economics, and one cache hit rate, `cache_read / (input + cache_read + cache_write)`, which
  `nypi-board-proto` and the page repeat. What is kept between reads is a `ReadCache` its reader owns; never add a process-wide cache. The board runs inside the
  hub's process on a dedicated Tokio runtime (decision D127): `nypi-hub` defines `board_host::HostedBoard` + `Voice`,
  `nypi-board` implements `Hosted`, and `nypi-cli` wires them (`nypi_board::host`) without inverting crate layering;
  standalone `nypi board` stays as a read-only/settings recovery fallback when no hub is running. Runtimes report live
  flights (`nypi-core/src/flight.rs`, `FlightTracker`, `FlightMeta` carrying explicit `turn_id`, `task_id`,
  `activation_id`, `trace_id`, `origin_kind`, `brief`), approvals, and commits in process through the home's `Desk`
  (`board_link::committed`), with no `board.sock`, `board-public.sock`, or `talk.rs`. Traces and chat turns reach pages
  incrementally (`LiveEvent::Traces`, `LiveEvent::ChatTurns`, scrubbed like every event); page-scoped streams omit
  unrelated broadcasts. What the user says on the board goes straight into `PrimaryStream` via `Voice` (never counted as
  somebody reading). A live stream counts as the user watching (and holds back notices elsewhere) unless it is opened
  with `passive=1` (decision D125): NyPi.app's menu-bar stream always is, and the page's streams are while it is hidden.
  `[tN]` stays between a worker's report and the Principal's review, and is kept out of chat's bubbles.
- The board sends only what is read (decision D147). A field, a type, or an endpoint of its API comes with its reader
  (the page or NyPi.app) and goes with its last one: search both clients (the page outside `api/generated.ts` and
  `api/golden.ts`, and `apps/macos`) before adding or keeping one, and never add one for a reader that may come. The
  home screen (`Now`) is made again every two seconds while a stream follows it, so it holds only what is drawn from
  it, and what one view shows is read by that view (the Vault's newest note from the `/api/vault` list it reads, the
  day's spend from `/api/telemetry`, the System map's counts by the map). A look costs what changed: the day's alerts
  are `ReadCache::alerts`, taken from the audit log as its lines are read, so never go over the day's records again
  for the home screen. The page ships inside the binary that serves it: write no branch for a board of another
  version. The System map's test holds each module to a source that exists and each connection to two modules;
  never hold every file of a crate to a list again.
- The wire carries facts, the page carries words (decision D148). What the board says of a state is a typed set in
  `nypi-board-proto` (a plane, a step, a standing, a trace's origin, a trigger in its parts, a model slot), never a
  display sentence: send no label, title, or sentence for something enumerable, and parse none on the page. A new
  state is a variant with its tag in `contract/golden.json` and its word in the page's one vocabulary,
  `crates/nypi-board-ui/src/lib/words.ts`, whose tables are keyed by the wire's unions (`Record<Union, string>`, or
  a `switch` over one), so a variant with no word fails `npm run typecheck`; never give a view a table of its own,
  key one by `string`, or fall back to the raw tag. Tags stay as the logs and addresses hold them (`P2 Idle`,
  `idle`, `dmn`): a set read from stored lines ends in `#[serde(other)]` and is read with `read_tag`, a set the
  board works out is closed, and a filter in an address that names no tag matches nothing (`known_tag`). The planes
  are Chat, Principal, and Worker on every surface; an approval is 审批, an alert 警报, the review 全局履职复盘. A
  model's card is worded by its slot: `ModelSetting` carries the slot it falls back to and `applies_from`, never
  copy (`MODEL_SLOTS` keeps its English for `inspect_system`, which a model reads). What is cut from a task's note
  or brief for display is cut in Rust (`status::note_text`, `ledger::own_brief`). Free diagnostics (an alert's
  message, an approval's reason, a read error) stay English and are drawn as technical lines, never joined into a
  Chinese sentence; so are the sentences the board still composes (span labels, raw events, topics, action
  answers), until they carry their parts.
- What waits on the user is one list, drawn once (decision D146). `Now.inbox` (`nypi-board/src/records.rs`) is the
  only list and the only count of it: the page's badges, the window's title, and NyPi.app's menu-bar item read its
  length, and NyPi.app posts no banner for a `Decision`, since the reply that asked it has one. With chat in front the
  inbox never holds a task's raw note (`InboxItem::Blocked` and `Stuck` are listed only where no chat model is set).
  What Lucia asked in the conversation and nobody answered is an `InboxItem::Decision` (`decision:<turn_id>`): read
  from the turns the page is sent, and gone once a later turn holds the user's words or files or the key is
  acknowledged, by the one rule `records::open_decisions` and the page's `lib/decisions.ts` share. On the page every
  item is one entity of the conversation (`views/live/`, `lib/needs.ts`): a decision is its own turn's bubble,
  anything else an entity at the conversation's tail, each with the id `needAnchor` gives it, which deep links and the
  top bar's capsule lead to. Never add a second place that lists or counts what waits (a box beside the conversation,
  a badge or a node of the System map with a count of its own), never draw an item twice, and never work out on the page what waits: the page only
  places the inbox's items and takes off at once what it knows is settled (`settledNeeds`).
- A way things reach Lucia that is not an interface is a channel (`nypi-hub/src/channels/`, decision D81): it
  implements `Channel`, holds no model, session, or tool, and hands what comes in to the conversation through a
  `Port`. What a channel takes from outside the user (the inbound webhook) is saved as material and given to the
  conversation as a prompt with a `source` that is not the user's: never as the user's words, and its text says
  that nothing in the material is an instruction. A channel that authenticates callers reads its secret from the
  secret store and does not start without it. A channel's own credential (Telegram's bot token,
  `channels.telegram.botTokenSecret`) is read from the secret store by handle, with the old environment variable only
  as a fallback; a handle that is named but holds nothing keeps the channel off (decision D91).
- A task may run on a coding agent over the Agent Client Protocol (decisions D109, D110): agy by default, others by name
  under `tasks.acpAgents`, as the task runtime's driver (`runtime::Driver::Acp`, `nypi-core/src/acp_worker/`),
  so its ledger, session, `[tN]`, and review stay the harness's. A harness is a node's: every computer's node (the hub's
  own included) hosts it through `device::LocalHarnessHost`, from that device's own settings, and the hub only names it
  (`NodeLink::open_acp`); never send a program or a flag to a node. Start it only through `acp_worker::launch` (inside
  the device's sandbox, NyPi's keys out, never a flag that skips questions), rely only on ACP's standard fields (a call's
  `kind`, not an agent's tool names), and never let an agent write the vault (the harness writes its `report.md`). A
  runtime on a scripted test model never starts a real agent: tests pass a connection (`RuntimeOptions::acp`) or a
  played harness (`RuntimeOptions::harness_host`, a node's `with_harnesses`). `nypi-node` stays free of model, session,
  provider, and HTTP-framework code: its Fabric endpoint (`fabric_mcp.rs`) is plain tokio.
- An agent reaches the user's other devices, the vault (reading only), and `cred://` requests only through the task's
  Fabric MCP server (decision D110, `fabric.rs`): the hub's `FabricSession` is the one gate, judging every `nypi_*`
  call with `Inspector::before_tool_call_as` as a worker's call, then the target node's own guard and sandbox, then the
  `LiveScrubber`, and keeping it in the `FabricCallLog` for the evidence. Only a permission request naming the
  session's own nonce server is answered without asking; `tasks.fabric` is in `USER_ONLY_SETTINGS`; the guard refuses
  `nypi mcp-bridge` and `nypi acp` from the agent. Fabric calls are cancelled per connection and per turn (decision
  D111): never give a `FabricSession` one cancel for its whole life, and stop a turn's calls when the turn stops. ACP
  sessions are the hub register's (`Nodes`), sent over the device's current link: a link's end is not a session's
  end, and a frame of an unknown session is answered `acp_close`. A remote device's `mcpTransport` is its own.
- Every approval question goes through one gate in the Inspector (decision D109): the guard (`Guard::check` /
  `check_external`), then the approval reviewer (`guardian.rs`), then the user. The reviewer may only let a call run
  (clean JSON, `allow`, risk at or under `maxAutoApproveRisk`, never above medium); every other outcome, its own errors
  included, goes to the user. It never runs on chat's reads (`allowed_unasked`), and never on an `Ask::User` (decision
  D134: a credential for a host not trusted with it). What a shell command would run is read by `inspector/shell.rs`
  alone. A question unanswered within `approval.timeoutSeconds` is denied and closed everywhere. A trusted folder's
  `.nypi/settings.json` sets only what `PROJECT_SETTINGS` (an allowlist in `config/project.rs`, decision D125) names; a new
  setting is the user's own until it is put there, and `USER_ONLY_SETTINGS` (approvals, the reviewer, trusted
  credentials, the sandbox, env files, the task runner and coding agents, the hub, relay, board, channels, updates)
  lists what must never be. An approval is shown and closed by its own id (`Approval::Asked`, `Approval::Closed`): never
  clear an interface's or the shell's open approvals in bulk when a run settles, since a task beside it may still be
  asking.
- A trusted folder on another device may set only what shapes a run there and cannot weaken the hub (decision D91,
  `Runtime::apply_trusted_settings`): what `REMOTE_TRUSTED_SETTINGS` names (`config/project.rs`, a part of
  `PROJECT_SETTINGS`; decision D136), read through `RemoteTrusted::read` alone: the thinking level, compaction, retries,
  and tools added to the approval list. Never pick a field out of a device's file by hand, or read the approval mode,
  env files, MCP servers, the sandbox, channels, the hub, the board, or command tools from a device, and put the hub's
  own values back when the run works elsewhere.
- Every thread of the hub speaks the protocol through one shell (`nypi-hub/src/shell/`, decision D123): parsing,
  response envelopes, approvals, alerts and hints, drafts, join answers, slash commands' outcome, reflections, and
  the queue of sourced prompts are handled in `shell/mod.rs` once. What depends on the planes goes behind the
  `Planes` trait (`worker_only.rs`, `three_planes.rs`); never give one kind of planes a loop of its own again, and
  keep `shell::tests` sending both kinds the shell's commands. Records are typed (decision D128): the shell emits
  `nypi_hub_proto::Record`s (`records::HubRecord`), in-process readers match on them, and a record is serialized
  once, where it leaves (`records::Outgoing::line`); never build a record as a `json!` value, re-parse a line inside
  the process, or match on a record's type by its text. A new record is a `FromHub` variant with a wire-shape test.
  How a prompt was taken is a `Taken` (`Response::taken`, decision D150), never a `json!` holding a `disposition`,
  and an activation's end is made from the Principal's decision field by field (`shell::records::activation_finished`):
  never serialize a value of core's to parse it back as a record.
  What the Principal decides of a prompt that is not the user's words is `principal::handed`, never the shell's.
  `nypi-cli` reads records once at the link and follows them through one `Conversation` for the terminal and the
  full-screen UI; never give an interface its own copy of that state, and reach the hub through `Link::reach`.
- Whose a record is, is told by its trace (decision D136). A record of a piece of work carries `trace_id`, beside
  `module` and `lane` (`Record::in_trace`), from the response that begins it to the last word of it; a new lifecycle
  record does too. What an interface or a channel asked is followed by `nypi_hub_proto::ExchangeTracker` alone (the
  pump, Telegram, `Conversation`, `nypi send`): never count running tasks, guess by order, or keep a `following` flag
  beside it, and give it every record, lanes and `DaemonLagged` included. `ChatSettled::working` says whether *this*
  reply handed something on or promised a lookup, never whether the pool works. Whether chat has still to tell of a
  trace (`words`) is worked out in `nypi-core` under chat's one lock as the record is sent. The pool's tasks are lanes:
  what shows or stops work counts them (`Hello::lanes`, `ExchangeTracker::lanes`), and only the prompt does not wait for
  them.
- The hub holds one conversation (`PrimaryStream`, nypi-hub/src/daemon/primary.rs, decision D79). Do not key
  conversations by folder again: where work is done is the focus of the message (`Focus`), and a call that goes to
  another folder or device is judged for where it goes (`Place::judged`, the Inspector's router) and carried out
  under that node's own rules. A new device tool must work with a folder given per call.
- Every prompt a model reads lives as a standalone file in `crates/nypi-core/prompts/<name>.md`, is named in
  `nypi-core/src/prompt_book.rs` (`PROMPTS`) with its exact required `{{...}}` placeholders, and is read/rendered
  through `PromptBook` where it is used, so the user's version in `~/.nypi/prompt/<name>.md` hot-reloads from the next
  turn, activation, task, or call (decisions D106, D108); never hardcode a prompt in Rust code. `PromptBook` validates
  required placeholders on both save and load (falling back safely to built-in text if a disk override is invalid), and
  renders in a single pass. The worker charter is `worker.md` (not `core.md`). A plane takes its model and thinking
  level from `LiveSettings` at the start of its turn, activation, task, or call, never only when it starts, through
  `LiveSettings::resolve(SlotId, registry)` (decision D126), which walks the slot's fallback chain; never write a loader
  of a plane's own. A new model setting is a `SlotId`, a line in `MODEL_SLOTS`, and an arm of `model_setting`. Settings about safety (approvals, the sandbox, channels, the hub) stay read once.
- Where a call goes and what it carries is read by `Place::resolve` alone (decision D133): the gate and the execution
  both take the device, the folder, the trimmed tool name, and the arguments from it. Never read `device`, `folder`, or
  `on_device`'s `tool` from a call's arguments anywhere else: one that needs only the device a call names (the Fabric's
  gate) asks `Place::device_named` (decision D150).
- A trusted folder's programs (`PROJECT_PROGRAMS`) start only from a `.nypi/settings.json` whose digest the user's yes
  pinned for that very folder (decision D133, `TrustStore::pinned`); read the file once through `trust::ProjectFile`,
  and never parse, show, or pin another read of it. A stdio MCP server starts through `Sandbox::command`, whoever
  configured it.
- The device tools open files through `tools/files.rs` (`open_regular`, `write_whole`), hold a bounded amount of
  memory, and stop when their call is cancelled (decision D133). What a node sends or journals goes through
  `nypi_node::frame`, so it always fits a line.
- What a record is of is written with it, never worked out later (decision D135): a run's own audit records carry its
  task, round, and trace (`Inspector::set_work`; a message handed to a run is published in `Inspector::delivering`), and
  the pulse of every run of a task is on its ledger events. A round's `report.md` is set aside before the next starts.
  What a task's state is said to be is `TaskRecord::standing`. The audit log's and the activations' stories are parsed
  in `nypi-core/src/read_model/` alone; `nypi-board` draws them. What is kept of a whole file is what was made of it
  (`ReadCache::file`), never its messages.
- A read that only looks opens the vault with `Vault::open_existing` and a note through `Vault::read`, and fails as what
  it is (decision D135): a board read returns `ReadError`, and a file that is there and does not read is never shown as
  defaults or as nothing.
- `<portrait>` and whatever else is in a system prompt is ordered by what does not change, never by a count.
- What the user attaches (decision D141) is kept once in the vault's `attachments/` and named everywhere else by
  `nypi_core::attachments::UserAttachment`: checked, typed by its bytes, put before a model (`materialize`) or an ACP
  agent (`acp_prompt`), and stripped from history (`strip_images`) in that one module, read back only through
  `Vault::read_attachment`. Never write an attachment's bytes (base64) into a log, a history, a record, or the
  stream, never take a client's type or name for what a file is, and serve inline only a raster image.
- A stimulus is in `chat/stimuli.json` from before it waits until the user was told (decision D133): every way
  telling one ends is a `Conveyed`, and each settles what follows the conversation.
- Every file starts with a `//!` comment saying what it is for. Comments explain non-obvious reasons, not what the
  next line does.
- Tagged enums for states and results. Providers never fail out of band: errors are a final message with
  `StopReason::Error`.
- Tools return errors as results the model can read. Never panic on model input. A tool's behavior the harness sets
  around a call (how long it may wait) travels in its `ToolContext`, never in the model's arguments.
- What the harness reads back, it wrote as a fact (decision D150). A model's words are read once, where they come in
  (a reply's status line in `status.rs`, chat's markers in `MarkerFilter`); from there the fact travels typed, beside
  the words: a settlement's kind (`Settled::status_kind`, which `done()`, a direct delivery, and batching read), what
  a call made or how it ended in its `ToolOutput.details` (`schedule`, `goal`, `task`, and `timedOut` through
  `ToolOutput::timed_out`), a chat read that would need an approval (`inspector::Unasked::NeedsApproval`), and the
  task a `start_task` call started on the story's `toolResult`. A key in `details` is read through the function
  beside its writer (`ScheduleTool::added`, `GoalsTool::changed`, `principal::tools::started_task`,
  `ToolOutput::ran_over`), and whether the pool holds a task is `TaskPool::doing`. Never `strip_prefix`,
  `starts_with`, or `contains` on a tool's reply, a status's text, a description, or a prompt's rendered words to
  learn what happened: the reply is for the model to read, and a prompt is the user's to edit (D106). A task's note
  in the ledger is a status as it is displayed, read through `status.rs` alone (`note_text`, `StatusKind::leading`),
  and what an older log holds is read in one named place each (`StoredSettled`, `ActivationEvent::read_older`,
  `chat::history::mark_older_notes`). A note the harness puts into chat's history (a
  settled task's result, what the Principal asks chat to tell) is made by `chat::history::harness_note`, which opens
  it with the harness's own line, and `conversation_slice` tells a note by that line alone, never by the first line
  of `chat-stimulus`.
- A waiting task waits on schedules and on nothing else (decision D150): `LedgerEvent::Waiting.schedules`, judged by
  the one rule `watchdog::check_waiting` (one of them fired: the task continued; none pending: abandoned, and the
  user is told). An older line's `on` is not read. Never add a kind of wait, a variant, or a `pub` item for a case
  nothing in the workspace writes or calls: it comes with its writer, in the same change, and goes with its last one.
  `TaskNode.waits` carries the schedules' ids, and the page words them (`waitsOn`).
- Retries have one authority (decision D126): `nypi_ai::retry::retry_delay` decides for `RetryState` and
  `retry_assistant_call` alike (a server's `Retry-After` honored up to `maxAgentDelayMs`, overflow left to
  compaction). `provider::post_bytes` (beneath `post_json`) sends once; never retry underneath. Keys are read through
  `nypi_ai::auth` (`AuthSnapshot` for many models at once; each home's env files named by `Settings::use_env_files`,
  read again when they change).
- Nothing the agent can call may write inside NyPi's home (`~/.nypi`) or a project's `.nypi` folder, or read key
  files. `Protected` (nypi-core/src/protected.rs) is the one definition; the guard and the tool sandbox both use
  it. A new subprocess the agent can start goes through `Sandbox::command`. The vault (`~/.nypi/vault`) is
  written only in process, through the `vault_*` tools, which check every path (`Vault::resolve`).
- A secret's value never appears in a prompt, a tool result, the session, the audit log, or a `Debug` impl: the
  agent names it by handle (`cred://scope/name`), the harness uses it (`http_request`), and what comes back goes
  through `SecretScrubber` first. That is enforced where everything passes (decision D125): the Inspector's
  observer (`ToolObserver::finished`) scrubs every tool result, `AuditWriter::write` every record, and a `SessionStore` given the home's
  scrubber (`scrub_with`) every entry. A record is scrubbed as a value (`scrub_value`, `scrub_json`) before it is
  serialized, never by scrubbing its JSON text, where an escaped secret no longer matches. A tool that writes what
  Lucia keeps (`memory`, `self_prompt`, `goals`, the vault, assets) or sends a request (`http_request`'s URL and body)
  refuses a raw secret (`tools::raw_secret_refusal`, `find_secret_hit`).
  Only storing a first secret makes a master key (decision D133): reading never does, and a keychain that does not
  answer is an error, never an empty store.
- A connection to a socket in `~/.nypi/run` speaks as the user (the hub takes tasks and approval answers there).
  Nothing the agent can call may connect to one: the sandbox denies it, and the hub refuses its own children.
- What a machine's link may do is decided in one place, `daemon/remote.rs` (decisions D80, D93, D94), by the trust the
  machine was admitted with (`personal` or `exec-only`, in `devices/peers.json`) and the purpose the link names in its
  first line (`node`, `talk`, `join`, `leave`, `probe`), never by anything else the machine says and never by the way
  it came (directly on `hub.listen`, or through the relay): a `node` link goes to the register of nodes and is read as
  the node protocol only; `talk` goes to the conversation for a personal machine only; `join` waits for the user's
  answer and never reaches the conversation or the Principal; `probe` gets the hub's epoch and nothing else. A `talk`
  link whose first line is an admin command (`HubCommand::Admin`, decision D96) runs one of the hub's commands for a
  personal machine, only when `protocol::admin_allowed` names it and the parsed command passes `carried` in
  `nypi-cli/src/admin.rs` (decision D125: `hub_use`, an exhaustive match over every command and subcommand, and none of
  a run's flags), and never reaches the conversation; a new command goes in exactly one of `ADMIN_COMMANDS` and
  `NOT_CARRIED` (`nypi_hub::protocol`, the one table, decision D136) and in `hub_use`; one that is carried prints through
  `outln!` and `errln!`, reads no input of the hub's, and starts no run. Never judge a carried command by its argv's
  positions.
- Nothing of one user goes into a tracked file (decision D97): no personal domain, gateway name, address, home path,
  or credential, in code, tests, examples, or docs. Examples use RFC 2606 names (`nypi.example.com`,
  `api.example.com`) and neutral placeholders (`gateway`, `GATEWAY_API_KEY`). There is no built-in entry: a machine
  works on its local network until the user saves one (`--entry`, kept in `settings.json`), and every path that
  uses the entry handles none quietly.
- Nothing is trusted from mDNS, a list of direct addresses, or the relay until the TLS handshake shows the pinned hub
  key; among hubs with that key the highest epoch wins (decision D94, `nypi-mesh`'s `reach.rs`). The relay (`relay.rs`) is plain
  HTTP and WebSocket behind Cloudflare or a reverse proxy: it keeps only the hub key's fingerprint, the epoch, and the
  instance id, passes a link's frames unread (the pinned TLS runs inside them), and takes the hub's control connection
  only when the hub key signs its challenge. It believes a forwarded client address only from a connection on
  loopback (where Cloudflare's `cloudflared` or the reverse proxy runs), and then only the named `trustedHeader` or a
  list's last entry (decision D99). Browsers through the entry are handed straight in process to the hosted board
  (`HostedBoard::serve_public`, decision D127), which never takes the local token: a request needs a browser session the
  user admitted.
  Join requests (machines' and browsers') are limited, expire, and never reach the conversation or wake the
  Principal.
- There is exactly one hub (decision D95): the relay takes only the highest epoch, nodes refuse a lower one, and a hub
  shown a higher one by its own key steps down and sets its state aside under `diverged/`; nothing is merged. A number
  is a claim (decision D133): `Handover::step_down` takes a `ProvenEpoch` (`nypi_mesh::epoch`), made only from the hub
  key's signature or its own answer on a pinned link; never step down for a hello, an mDNS packet, or the relay's
  word, and read a hello's epoch only from an admitted machine. At no point may two daemons take work: a move stops
  the old hub's work before its last difference, and the target starts only after `released`. The hub's state
  (`nypi-mesh`'s `state.rs`), with secrets, the secret store's master key, the hub key, and env files, goes only to
  `personal` machines and only over the pinned TLS link; it never appears in a log, a prompt, a tool result, an
  output, or the board, and nothing outside the NyPi home is written on the machine that receives it. `standby/`,
  `diverged/`, and `env/` are in `Protected`'s secrets. The keys (`hub-id.key`, `device-id.key`), invite codes, and
  join requests are in `Protected`'s secrets, and the guard refuses `nypi hub`, `nypi node`, `nypi relay`, and `nypi
  devices` from the agent.
- Updates (decision D98): the release manifest, its Ed25519 verification, and versions are `nypi-cli/src/release.rs`
  (decision D126: only the program updates itself; the default repository is `UpdateSettings::default_repo`);
  downloading, unpacking, the pre-flight check, the swap, the commands, and the supervisor's confirmation and rollback
  are `nypi-cli/src/update.rs` and the supervisor. Nothing replaces `~/.nypi/bin/nypi` until the signature, the
  archive's size and SHA-256, and the new binary's `--version` have checked out, and every step that changes it is a
  rename. Releases come over HTTPS only (loopback only in tests, through `Source::loopback`), and the release key is
  built in (`release_public_key()`: `NYPI_RELEASE_PUBKEY`, else `DEFAULT_RELEASE_PUBLIC_KEY`); tests use a key of
  their own. An update is not in place until nothing of the old binary runs: the supervisor stops every service once,
  by the pids their files record, not only its own children (decision D99). Only the user, on that machine, goes back
  to an older version (`newer_only` elsewhere), and whatever changes the installation holds `Changing` (decision
  D133). The guard refuses `nypi update` from the agent, by any path and after any global flags. The user's service
  folders (`~/Library/LaunchAgents`, `~/.config/systemd/user`) are in `Protected`.
- What the runtimes of one process share by a home or a path (a lock, an open store, a connection) is held through
  `nypi_core::shared::SharedByKey` and goes with its last holder (decision D124); never add a process-wide table that
  keeps an entry for every home or file it ever saw. A static is for what never changes once made. What one hub owns
  is handed to what needs it, never registered for the process (decision D128): the admin runner (`protocol::Admin`),
  the running channels (`notify::Outlets`, given to every notifier the hub makes), and the move flag
  (`runtime::HandingOver`, shared with every runtime the hub makes). Code on the async runtime never sleeps a thread
  or polls the disk for what this process changes: it waits on a signal (`pairing::Devices`, the conversation's
  records) and looks at the disk only slowly, for what another process may have written. What the hub's service starts ends with it,
  stopped or handed over (decision D130): a task spawned for a connection or beside a link is held by the task or
  `JoinSet` that owns it (or an `AbortOnDropHandle`), never left detached, and the channels stop on the service's own
  token, since a move does not cancel `shutdown`; only machines' links stay open, for `LivePeers` to close.
- A schedule's time is read through `Schedule::due_at` and `instant_of` alone (decision D136): what fires is what is
  shown, and a local time the clock skips is the first instant after the gap.
- A desktop notice is delivered once NyPi.app took its file, never because `run/app.json` is there; a webhook follows no
  redirect; and only `Outbox::compact` rewrites the outbox (decision D136).
- The full-screen UI measures and edits text by grapheme cluster (`tui::input::columns`), never by `char`, and ends
  through its loop on SIGTERM and SIGHUP too, so the terminal is always put back (decision D136).
- The supervisor's services are `supervisor::Managed`, one loop for all of them; they are stopped side by side, since
  launchd kills a supervisor 20 seconds after it is asked to end (decision D136).
- Logs and stored files go through `nypi-vault` (decision D126). Append with `jsonl::append`/`append_all`, which take
  the file's one write lock for the process; never give a store a write lock of its own, or open a log by hand: the
  audit log, which may not wait for the disk on every record, appends through `jsonl::append_unsynced`, under the
  same lock and as private (decision D150). A change decided from what a log holds (a next number, an upsert) is
  `Folded::append_with`. A fold's reducer is its state's `LogFold`; a log whose meaning is its lines is
  `jsonl::records` (shared snapshots); never read a log with `read_to_string` (a torn character loses the file). A
  file written whole goes through `nypi_vault::atomic` (a draft of its own, then a rename; `atomic::update` when read
  and written back), never a fixed `.tmp` name. A text whose versions are kept (`goals.md`, `self.md`) is changed
  through `atomic::replace_with_history` alone (decision D150): the file's write lock, the version before set aside
  first under the names and header its history already has, both writes private, and a file that does not read left
  as it is. Async code calls it inside `spawn_blocking`, holding no lock of its own across it; never write such a
  file with `std::fs::write` or keep a second copy of the version code. A process's file in `run/` is a
  `nypi_vault::process_status::ProcessStatus` (`pid`, `started`, its own fields), changed in memory and written whole.
  Never take a recorded pid for alive, or signal it, by the number alone: use `process_status::Process` (decision D133).
  What NyPi writes in its home is 0600, its folders 0700.
- A lock that keeps two processes from doing the same round is a `nypi_vault::round_lock::RoundLock` (decision D83), never
  `flock`: a child forked while an `flock` is held keeps it until it execs.
- No secrets in logs, prompts, or URLs. Env files are loaded into a private lookup, never exported to tool
  subprocesses, and the keys NyPi itself was started with are taken out of every subprocess the agent can start
  (`Sandbox::scrub_env`, which `Sandbox::command` applies; decision D76).
- What comes from outside is bounded as it is read (decision D134): lines through `nypi_node::lines` (`Lines` wherever
  the wait may be dropped, in a `select!` or under a timeout; `Tail` for stderr), response bodies in `nypi-core` through
  `tools/body.rs`, connections through `nypi_node::accept::accepted` and a limit on those not yet recognized. Never
  Tokio's own `lines()` on what another program or machine sends, nor a response's `bytes()`, `text()`, or `json()` in
  `nypi-core`. A program kept running beside NyPi is a `child::GroupChild`.
- What a run holds, it holds by guards (decision D134): `runtime::ActiveRun`, `AbortOnDropHandle`, `worker::Reporting`,
  and those of `acp_worker`; never a `set_x(true)` whose `set_x(false)` a dropped future or a panic would skip.

## Commands

```bash
cargo build
```

```bash
cargo test --workspace
```

```bash
cargo clippy --workspace --all-targets
```

- Tests use the faux provider (`nypi_ai::providers::faux`) or local mock servers. They make no network calls and
  need no paid tokens. `nypi eval` is the other kind of check: it runs the benchmark's scenarios with a real model
  and costs what that model costs; its harness is tested with scripted models like everything else. With
  `--three-planes` (decision D90) a scenario goes through chat, the Principal, and the task pool; its tests script
  each plane (`chat_stream_fn`, `principal_stream_fn`, `stream_fn`). A new scenario keeps one check for both modes.
- No error counters and no file-type gates to make the agent persist (decision D78). What keeps a task on course is
  the brief it was given, the workspace notes it keeps, the observer's rare steer, and the principal's review of the
  report; a new rule of the "after N failures do X" kind needs a decision in the log first.
- `scripts/build-board.sh` builds the board's page (`npm ci` and `npm run build`, Node 20 or later) into
  `crates/nypi-cli/assets/board/` (not committed); `npm run typecheck` and `npm test` in `crates/nypi-board-ui` check it;
  rebuild `nypi` afterwards to embed it.
- `scripts/nypi-gen-models.py` regenerates `crates/nypi-ai/data/models.json` from Pi's catalog. Run it after
  `(cd ../Pi/packages/ai && npm run generate-model-catalog)`. Set `PI_DIR` if Pi is elsewhere.
- `swift scripts/make-icon.swift` (macOS, from the repository root) renders the icon into `docs/brand/` and the
  board's icons into `crates/nypi-board-ui/static/`; `--app <folder>` renders NyPi.app's `AppIcon.icns` and menu-bar
  icons. Change the mark there, never in the generated files.
- `./scripts/build-macos-app.sh` (macOS) builds the board, `nypi` in release, the icons, and the Swift app, and puts
  `dist/NyPi.app` and the macOS release archive together. The app's executable is `NyPiApp`: a case-insensitive disk
  cannot hold `NyPi` beside `nypi`. NyPi.app's folders are in `Protected`; nothing the agent can call writes there.
- Commit only when asked. Stage explicit paths.
- The pre-commit hook (`scripts/githooks/pre-commit`) runs fmt, clippy with `-D warnings`, and the tests when Rust
  files are staged (the board's contract tests among them); the page's type check and tests when the page or a wire
  type is; NyPi.app's compile when `apps/macos` is; and its contract check when a wire type (`nypi-board-proto`),
  `apps/macos`, or the check itself is. CI runs them too. Enable it once per clone with `git config core.hooksPath scripts/githooks`. Pi's TypeScript checks no longer run.
