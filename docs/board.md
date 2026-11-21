# NyPi Board: product design

Status: **accepted** as decision D56; phase 1 is built (it supersedes the read-only viewer of decision D55), the
System screen of decision D65, and the workspace of decision D102 (§2), which replaced the six screens of D86. Serves principles A1
(observability), A2 (comprehensibility), A3 (alertability), A4 (traceability), A5 (priority response), and B6 (the
action chain never breaks silently).

## 1. Who it is for, and what they need

One user: the user of a long-lived chief of staff. They hand Lucia work from the terminal, the TUI, Telegram, and
schedules; Lucia hands parts of it to specialists, reflects, remembers, and acts on her own when idle (DMN). The
user is often away from the machine, and checks in from a phone.

The board answers, in this order of urgency:

| # | The user's question | Why it matters | Principle |
|---|---|---|---|
| Q1 | Does anything need me right now? | An approval or a blocked task waits on them; nothing else moves until they act | A3, A5, B6 |
| Q2 | What is Lucia doing right now, and is it going well? | Trust: catching a wrong turn early is cheap, late is expensive | A1 |
| Q3 | What happened while I was away, and how did it end? | Every run ends Done, Blocked, Failed, or Continuing; none may end silently | B6 |
| Q4 | Why did she do that, and on what evidence? | Checking an answer means seeing its sources, steps, and the model's reasoning | A2, A4 |
| Q5 | Who did the work, and how well? | Lucia delegates to specialists and is accountable for them | B2 |
| Q6 | What does she know and believe, about the world and about me? | Memory, portrait, self-prompt, and lessons shape every future answer | A8 |
| Q7 | Where is she heading on her own? | Goals, schedules, and idle-time passes are how she uses time leverage | B4 |
| Q8 | What does it cost, and is the machinery healthy? | Tokens, retries, failing tools, MCP servers, the watchdog | A3 |

Design rules that follow from these:

1. **Act where you look.** A pending approval shows its context and the approve/deny buttons together. Seeing a
   problem without being able to stop it is the frustration this board exists to remove.
2. **Glance, story, evidence.** Every object has three zoom levels: a status line (glance), a narrative of steps
   (story), and the full payloads (evidence). Depth is chosen per object by expanding it, not by a global switch.
3. **Live by default.** What is running updates as it happens, including the reply as it is generated, without
   reloading.
4. **One timeline of cause and effect.** Everything links to what caused it and what it caused (pulse causation),
   across processes and agents.
5. **Never the bottleneck.** Watching must not slow a run. A process publishes to the board only while a board is
   connected, never blocks on it, and drops what the board cannot take.
6. **Phone first for the inbox and the live view; desk first for evidence.**

## 2. The workspace (decision D102)

The board is the user's workspace with Lucia, not a console of the program's parts: one page, written in Rust and
compiled to WebAssembly, in NyPi.app's window on a Mac (decision D103), in a desktop browser, and on a phone through
the entry. It is built around the conversation and what waits on the user; everything deeper is a step away, and
every screen speaks the user's words, not the program's (§2.8).

### 2.1 Shape

- **Navigation.** On a wide screen a sidebar: *Lucia*, *Work*, *Notes*, *Activity*, and, quieter below, *Devices*
  and *System*, with whether the page is live at its foot. On a phone a bar at the top with the screen's name, and
  tabs at the bottom (Lucia, Work, Notes, Activity, Devices). Lucia's tab carries the number of things that wait on
  the user, in the spark colour; Work's a pulse while something runs. The window's title says the same number.
- **Look.** Warm paper and navy ink in light, deep navy in dark (`prefers-color-scheme`), the brand's blue for what
  is Lucia's and its spark for what needs the user; the system's own typefaces; generous line height for reading;
  motion only where something is under way, and none when the user asks for less (`prefers-reduced-motion`).
- **In NyPi.app** (decision D103; its user agent names `NyPiApp`) the page marks itself `in-app`. The app opens the
  page with the board's token once, so the cookie is set and the token leaves the address; its notifications answer
  an approval (*Approve*, *Deny*) or a join request (*Admit (Personal)*, *Admit (Exec-Only)*, *Refuse*) from the
  banner through the same actions, and a click on a banner opens the page on its deep link (§2.7). While its window is
  in front it posts nothing the page already shows.

### 2.2 Lucia (`/`)

What needs the user comes first, then the conversation, then the box to talk to her.

- **Needs you.** One card per item, each with its answer on it: a tool call to *Allow* or *Don't allow* (with a
  reason Lucia reads), a computer asking to join (*Admit as my computer*, *Only to run work*, *Refuse*, with its
  six-digit code large) or a browser (*Let it in*, *Refuse*), a task that asked something or stopped moving (*See
  the task*), an alert (*Dismiss*). The card a link points at is brought into view and marked.
- **The conversation.** The user's words on the right, with where they spoke from; Lucia's on the left, as written.
  An update the Principal had her give is marked *update*, with *why* linking to the plan. Under each reply, *How
  she answered* opens her thoughts, what she remembered, each lookup (what it did, in plain words, how long it took,
  its output on a click), and what she handed on for planning. Replies she judged already said (`SKIP`) are not
  shown.
- **A reply being written** (decision D101) streams in place: her reasoning is a calm pulse, *Thinking*, that opens
  on a click to the thoughts as they come; each lookup is one quiet line with a spinner, then a mark and its time;
  the text appears with a caret. A reply set aside for the user's message disappears.
- **Planning in the background.** While the Principal works, one dashed line under the conversation says on what;
  it opens to the plan as it is written, and *Open* goes to its page.
- **The box.** Enter sends, Shift+Enter is a new line, `/` or ⌘K puts the cursor there. *Anywhere* opens where the
  user speaks from: the hub, or a connected device, and a folder; Lucia works there (the `say` action's `device` and
  `folder`). *Stop* stops what she is doing in the conversation.
- **Beside it,** on a wide screen: what runs now with its step, what comes next, and the day in numbers.

### 2.3 Work (`/work`) and a task (`/task/:id`)

- **Running now:** a card per run with what it is for, its step (*Thinking*, *Writing*, *Searched*, *Ran*, *Waiting
  for you to allow…*), where it came from, its cost, and *Tell her…* (steer) and *Stop*.
- **Goals:** each goal with its horizon (*This week*, *This quarter*, *Long run*), due date, next step, its tasks
  (state, step, place, and *why* to the plan that started it), and its plan in a drawer; goals with no task now are
  shown too, and tasks for no goal last. Then *Coming up* and *Today*.
- **A task** opens on how it stands and what it is for, then its report, the evidence NyPi itself recorded (which the
  task could not write), the steps it cites (green when they match a step, amber when nothing matches), and a warning
  when it changed a file and said it was done without checking. The goal's plan, its brief, and what it found are
  drawers. *Step by step* is the whole story (open while it runs): what was asked, what Lucia said and thought, each
  step with its input, output, and device, the observer's nudges, what was handed on, her review of the report, and
  how it ended. While it runs, its reply streams at the bottom (§2.2) and a bar at the top holds *Tell her* and
  *Stop*.

### 2.4 Notes (`/notes`)

Lucia's notes by folder (inbox, projects, task workspaces, playbooks, people and things), with a filter; a note opens
beside the list on a wide screen and in its place on a phone (`/notes?path=…`).

### 2.5 Activity (`/activity`)

Two views. *What happened*: every task with how it ended, alerts, permissions asked and answered, schedules that
fired, and what the user did on the board, by day, filtered by kind, time, and words. *How Lucia planned*
(`?view=plans`): what she is planning now (with the plan as it is written), what is set aside and what is next, then
every planning session, filtered by what it answered (*For you*, *On events*, *In idle time*), with what she decided
and how she disposed of it. A session's page (`/activation/:id`) shows what it answered, what was looked up for it,
her thoughts, each step, the updates she gave, where it was set aside and taken up again, and what she decided.

### 2.6 Devices (`/devices`) and System (`/system`)

*Devices*: each computer or browser linked to the hub, whether it is here or away and since when, what it runs (its
NyPi version), how it is linked, and what it can do; join requests on top; a note on linking another computer when
there is none. *System*: the whole program as a map (decision D65): modules in five regions with their connections,
each module's state read live, the connections work goes over moving. Pointing at a module lights its connections;
selecting one explains it. Below the map the same modules are a list by region, which is the map on a phone.

### 2.7 Deep links

`/?approval=<id>`, `/?join=<code>`, and `/?turn=<id>` open Lucia's screen on that card or turn; `/task/<id>`,
`/activation/<id>`, and `/notes?path=<note>` open those. NyPi.app's notifications and the notices link here. The
board's earlier addresses still lead on: `/chat` to `/`, `/vault` to Notes (and `?goal=` to the goal under Work),
`/principal` to *How Lucia planned*.

### 2.8 Words

| The program's | The workspace says |
|---|---|
| chat, the chat module | Lucia, the conversation |
| the Principal, an activation | planning, a planning session, "how Lucia planned" |
| P0 / P1 / P2 | for you / on events / in idle time |
| stimulus | update |
| worker, task pool | the task, Work |
| vault | Notes |
| inbox | needs you |
| approval | allow / don't allow |
| exec-only | only to run work |
| front end | where it came from (the conversation, Telegram, a terminal) |
| evidence manifest | evidence, what NyPi itself recorded |
| disposition | how she disposed of it (told you, started or steered tasks, only noted) |

## 3. How the board gets its information

Two kinds of information, two paths.

**What NyPi stores** (sessions, the task ledger, the audit log, memory, goals, schedules, portrait, DMN passes,
reflections, specialists, the self-prompt history) is read from disk by the board, read-only. Since decision D84 that
includes the three planes' logs: every chat turn (`chat/turns.jsonl`), every step of each of the Principal's
activations (`principal/activations/<id>.jsonl`, indexed in `stores/activations.jsonl`), and the Principal's
decisions (`stores/decisions.jsonl`), each written scrubbed of secrets. The Principal also keeps
`principal/status.json` (its process id and its stack and queue) current, so the board, in a process of its own,
shows what it is doing now; when that process is gone, the board shows its activations as stopped. Every answer of
the API and every event of the live stream goes through the secret store's scrubber before it leaves the board:
what the board shows comes from models and tools, which may have written a secret. Since D87 that scrubber follows
the store (`LiveScrubber`): a secret set while the board runs is taken out of the next answer. Since D85 a task's record and a schedule
name the goal they serve and the activation that started them (`goalId`, `spawnedByActivation`), and a goal names
its project folder (`vault`), which is what ties goals to tasks on the board. The screens that show them are D86's.

**What the program is made of** (the System screen) is written out in the board service
(`crates/nypi-cli/src/board/topology.rs`): the modules, their regions, and their connections. That structure lives
in the code, so it is kept honest by a test, not by discovery: every module names a source file that must exist,
every file of the core crate must be a module or be listed as part of one, and every connection must join two
modules. The state of each module is read fresh from the linked processes, the supervisor's and the hub's
heartbeats, the settings, the stores, and the last day of the audit log.

**What only exists inside a running process** (the current step, the reply being generated, a pending approval, the
steering queue, context usage, a retry wait, MCP connection state) is published by that process:

- The board service listens on `~/.nypi/run/board.sock` (owner-only, Inspector-protected, like the bridge socket).
- Every NyPi process with a runtime (terminal, TUI, RPC, Telegram, print runs, native specialists) has a **board
  link**: when the socket exists it connects and announces itself (pid, front end, agent, session, cwd); when it does
  not, the link does nothing.
- The link sends a **snapshot** on connect and then **events**: the runtime's existing events (agent events,
  pulses, retry and compaction notices, alerts), plus state changes the runtime already tracks (task started and
  settled, approval waiting and answered, queue changes, context usage after each turn).
- Streamed reply deltas are sent only while a board client is viewing that process (the board tells the link).
- **Non-interference**: the link is a bounded channel drained by its own task. A full channel drops events and
  counts the drops; the agent never waits on the board. No board, no cost beyond one failed connect at start and a
  retry every 30 s.
- **Actions** travel back on the same socket: approve or deny a pending approval, stop the run, steer it with a
  message, acknowledge an alert. Each is an explicit user action recorded in the audit log, routed into the
  mechanisms that already exist (the approval desk, the abort handle, the steering queue). Tasks of a dead process
  are resumed or cancelled through the ledger, as `nypi tasks` does.

The board is a long-lived service (`nypi board`, with a launchd script like the Telegram bridge's), so it is there
when processes start. It keeps a bounded in-memory index of recent activity, rebuilt from disk at start.

**The API (decision D86).** `/api/now` (with `planes` and `campaigns`), `/api/chat`, `/api/principal`,
`/api/activation/:id`, `/api/task/:id` (with the goal, activation, place, plan, brief, findings, rounds, steers, and
verdicts), `/api/vault` and `/api/vault?path=…` (a note, read through the vault's own path checks), `/api/system`
(the map; `/api/topology` is the same), `/api/activity`. The live stream `/api/live` takes `chat=1` (a `chat` event
when a turn is added) and `activation=<id>` (an `activation` event, with the Principal's card, while it grows),
besides `task=` and `watch=`; the planes' logs are files another process writes, so the stream looks at them every
0.9 s. The `say` action sends the user's words to the hub's conversation as an interface does. Since D88 every
stream also carries `plane` events (what chat or the Principal is doing, from the hub's board link, `idle` when
it ends), `/api/now` and `/api/principal` put the current one on the planes' cards (`live`), `/api/task/:id` adds
`report`, `manifest`, `verifiedRefs`, `unknownRefs`, and `uncheckedChange`, and `/api/activation/:id` adds
`briefing`, `disposition` on its row, and `nudged` steps. Since D89 `/api/chat` and the `chat` event carry `live` too, so the Chat
screen opened in the middle of a turn shows it at once. Since D101 that is everything the turn wrote: `live` (and a
task's `flight`) holds what it answers, the model, its reasoning, its reply, and its tool calls so far; the stream opens
with the same and goes on with `planeDelta`, `planeTool`, and `planeEnd` events, each with a `seq`, so a page takes
every piece once. Pieces are scrubbed as they stream (`StreamScrub`): a secret split between two never shows. A task's
pieces go only to a stream that watches its process. A benchmark run (`nypi eval`, also with `--three-planes`, decision D90)
works in temporary homes of its own and never shows on the board.

## 4. Access

- Served on the LAN behind a token, as decided for D55 (HttpOnly cookie after a one-time link); `--local` for this
  Mac only.
- Through the entry (decision D94): a phone opens the user's own entry (`https://nypi.example.com` here; without one,
  decision D97, the board is on the LAN only); the relay passes the request to the hub,
  and the hub to the board's public socket (`run/board-public.sock`), where the local token is never taken. A browser
  without a session sees only a page asking to be admitted, with a six-digit code; the user is asked wherever join
  requests go and admits it (always as their own) or refuses it; admitted, the page goes on by itself and keeps a
  session cookie (`HttpOnly`, `Secure`, `SameSite=Strict`) whose hash is in the register of peers. The live stream works
  through the entry too, unbuffered. `nypi devices remove <name>` ends a session at once, the live stream included.
  Every answer there goes through `Board::scrub`, as on the LAN.
- Each device card says the NyPi version the machine runs (decision D98), so a fleet update can be followed there.
- The board runs where the hub runs (decision D95): a move of the hub stops the old machine's board, and the new hub's
  supervisor starts its own. Browser sessions are in the register of peers, which moves with the hub, so an admitted
  phone needs no new code after a move.
- Actions additionally require the request to come from the board's own page (same-origin, SameSite=Strict cookie,
  and a per-session CSRF token), since they change what the agent does.
- The notifier links to the board: a Telegram or desktop notice about an approval or a stall opens its card.

## 5. Delivery in phases

1. **Live core**: the board service, the board link in every runtime, Home (inbox with approve/deny/stop, live work
   with streaming), the task view, and Activity. This is what makes the board worth opening.
2. **Agents and Health**: per-agent and cost views, retries and tool failures, MCP and watchdog state.
3. **Knowledge and Plans**: memory, portrait, self-prompt history, lessons, goals, schedules, DMN.
4. **More actions**: resume/cancel from the inbox, edit goals and schedules, review skill proposals.

## 6. Decisions the user made

- **Front end**: Rust compiled to WebAssembly (Leptos, `crates/nypi-board-ui`), sharing its wire types with the
  service (`crates/nypi-board-proto`); built by `scripts/build-board.sh` and embedded in `nypi`.
- **Actions in phase 1**: approve, deny, stop, and message (steering a running task), plus clearing inbox items.
- **Reply streaming**: yes, while a viewer watches; the Now screen watches every process while open, a task view
  watches the process running it.

## 7. What phase 1 left out

- Resume and cancel from the inbox, and replying to a blocked task, are phase 4: the inbox links to the task and
  says where to answer.
- The Evidence tab (raw records of a task) is not built; the story keeps tool output up to 20,000 characters.
- The notifier does not link to the board yet.
