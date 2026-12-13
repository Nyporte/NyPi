# NyPi Board: product design

Status: **accepted** as decision D56; phase 1 is built (it supersedes the read-only viewer of decision D55), and the
mission control of decision D107 (§2), which replaced D102's workspace (itself in place of the six screens of D86).
The System screen of decision D65 was retired by decision D151. Serves principles A1
(observability), A2 (comprehensibility), A3 (alertability), A4 (traceability), A5 (priority response), and B6 (the
action chain never breaks silently).

## 1. Who it is for, and what they need

One user: the chairman of a long-lived general manager. They hand Lucia work from the terminal, the TUI, Telegram, and
schedules; Lucia hands parts of it to specialists, reflects, remembers, and looks over her duties on her own (the
Global Duty Review). The
user is often away from the machine, and checks in from a phone.

The board answers, in this order of urgency:

| # | The user's question | Why it matters | Principle |
|---|---|---|---|
| Q1 | Does anything need me right now? | An approval or a decision Lucia asked for waits on them; nothing else moves until they act | A3, A5, B6 |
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
5. **Never the bottleneck.** Watching must not slow a run. A runtime reports only while its process hosts a board,
   never waits on it, and drops what the board cannot take.
6. **Phone first for the inbox and the live view; desk first for evidence.**

## 2. Mission control (decision D107)

The board is mission control for the three planes: one page, a React + TypeScript app built with Vite
(`crates/nypi-board-ui`), in NyPi.app's window on a Mac (decision D103), in a desktop browser, and on a phone through
the entry. It names the parts of the system as they are (§2.8), so the question the user asks of it (what is each
plane doing, why did this cost that, which step failed, did the cache hold) is answered on the screen it is asked on.
It keeps one live stream (`/api/live?chat=1&watch=*&traces=1`) at its root; every view reads from it and from the API, and acts
only through the actions in `nypi-board-proto`.

### 2.1 Shape

- **Plane Pulse Strip.** Across the top of every wide view, quiet while nothing happens: a capsule appears only when
  there is something to see, *Principal* while it works or holds work (its step, the priority it runs at, and how
  many activations are suspended, 挂起, and queued, 排队), *Worker* while tasks run (how many, and how many retry), and
  *待你处理* (Needs You: how many wait on the user, in the spark colour). Idle planes and the day's spend are not here
  (the spend is on Health). On Live a plane's capsule opens Live Flight in the drawer, elsewhere it leads to Work; the
  Needs You capsule leads, from any view, to the conversation on Live and to the next thing that waits there, gliding
  to it and lighting it for a moment, one after the other on each press and round again (decision D146). At its end,
  whether the page is live and the drawer's switch, which carries a dot while something runs that the shut drawer
  would show.
- **Navigation.** On a wide screen a sidebar: *实时* (Live), *Trace*, *工作* (Work), *大脑* (Brain), *健康* (Health),
  and *设置* (Settings) below. Live carries the Needs You count; Work a pulse while a Worker runs. On a phone a compact
  bar at the top with the running planes' dots (none while all is idle) and Settings, and five tabs at the bottom,
  where 实时 carries the count and, while it does, leads to the next thing that waits as the capsule does. The
  window's title carries the count too. It is one number everywhere (decision D146): the length of the home screen's
  inbox, less what the page already knows is settled, and NyPi.app's menu shows the same.
- **The drawer** (on Live, ⌘\ to open or close): *Live Flight*, the Principal's current activation as it is written
  and every running task (its step, the command's output tail, its Context gauge, *Steer*, *Interrupt Tool*, and
  *Stop*, asked twice); and the *Inspector*, which shows whatever span, turn, or step was selected. It opens and
  closes only when the user asks (its switch, `⌘\`, a running plane's capsule, or a step, turn, chip, or citation
  chosen for the Inspector); nothing a plane does opens it, shuts it, or changes its width, so the conversation never
  reflows under the reader (decision D138). On a phone it is a bottom sheet dragged down by its handle.
- **Look.** An editorial page rather than a dashboard: each view on a white sheet over a warm ivory canvas (deep
  graphite in dark, `prefers-color-scheme`), with soft depth and hairline borders. One sans-serif family for
  everything, Inter (bundled with the page, tabular figures) for Latin beside the system's own CJK sans, so Chinese and
  English read as one voice; monospace only for code and identifiers. Cobalt marks what is
  Lucia's and the spark only what needs the user. Each plane has one colour wherever it appears (Chat blue, Principal
  plum, Worker teal, chosen to stay apart for colour-blind readers). Technical text sits on a light code surface,
  not a dark terminal. Charts are drawn as SVG by the page. Motion only where something is under way, and none when
  the user asks for less (`prefers-reduced-motion`). Every view except Live loads when first opened.
- **In NyPi.app** (decision D103; its user agent names `NyPiApp`) the page marks itself `in-app`. The app opens the
  page with the board's token once, so the cookie is set and the token leaves the address. Its window is one surface:
  the title bar is transparent over the page, which keeps its top strip free of controls there, and the window has
  the page's canvas colour (`#FAF9F6`, `#0B0C0F` in dark), so nothing flashes white while the page loads. The
  composer is the page's first text area, where the app's *New message* (新消息) puts the cursor. Everything it says
  is in Chinese, in one file (`apps/macos/Words.swift`), with the page's words for the same thing (decision D158).
  Its notifications answer an approval (允许, 拒绝) or a join request (作为我的电脑接纳, 仅执行任务, 拒绝; a browser's:
  允许访问, 拒绝) from the banner through the same actions, say what came of an answer as the page does, and a click on a banner opens the page on its deep link (§2.7). Its menu-bar count is the
  inbox's length, every kind counted, as the page's badges count it (decision D146); a decision Lucia asked for is
  counted and gets no banner of its own, since the reply that asked it already has one. While its window is in
  front it posts nothing the page already shows. What it follows from the menu bar comes over a passive stream
  (`/api/live?chat=1&passive=1`), and a closed, minimized, or hidden window leaves the page hidden, so neither counts
  as the user watching. A board that answers 401 (it started again with a new token) makes the app read
  `run/board.json` and `run/board.token` again before it opens the page anew. A link in the page opens outside the app
  only as a web page or mail (`http`, `https`, `mailto`, also for links that open a new window), and the window
  never navigates to a `data:` address. An answer sent from a banner while the app is otherwise closed gets up to a
  minute to go through before the app quits again (decision D132).

### 2.2 Live (`/`)

The conversation with Chat, with everything that waits on the user in it, and the box to talk to her.

- **The conversation.** The user's words on the right, with where they spoke from; Lucia's on the left, set as
  prose. What the user sends shows at once, until the conversation's record of it arrives (and goes back into the
  box, with the error, if the hub did not take it). A stimulus the Principal had her give is marked, with its
  activation. A citation in a reply opens in the drawer on the cited tool call, looked for first among the tasks the
  stimulus names (`stimulus.taskIds`), else those its activation touched, else one chat looked up: up to 32 tasks,
  read six at a time, stopping at the first whose 核验记录 verifies it. Under each reply that looked something up or went to the Principal, its trace as one quiet line with no
  border, part of the reply's prose: the planes it went through (Chat → Principal → Worker), how long it took, and
  whether it still runs, retried, or went wrong. Opened, it is a card with its cost, its Cache Hit, a *Waterfall* link
  to the whole trace, and its spans; a span opens in the Inspector. A reply is read, not billed: cost and cache are
  only in the open card. A reply the user stops is taken away at once, never shown as done (decision D132). A reply
  being written streams in place (decision D101): its thinking, its lookups as one line (those running beneath it,
  the finished ones folded into a count), and the text as it arrives, drawn once a frame with no pacing and no fade
  (decision D138); its finished Markdown blocks keep what they drew and only the last is parsed again. The page follows
  what the conversation writes only while the user is at the bottom, never growth the user caused by opening
  something; scrolled up, *回到最新* (Jump to latest) leads back. An empty conversation offers a few ways to begin;
  in a home where no model was chosen yet it says so and leads to the Worker's model card, since Chat and the
  Principal run on that model until they are given their own (decision D152).
  A reply that asks the user to decide (decision D144) carries its choices beneath it as cards, the recommended one
  marked *推荐*: a click sends the choice's words as the user's message (once, however often it is clicked), the
  pencil beside it puts them in the box to be changed first. The reply button addresses free text to the same question.
  Answered or dismissed choices settle into one line with the chosen answer marked when known (D162).
- **What waits on the user is in the conversation, once** (decision D146). There is no box of cards beside the
  conversation: every item of the inbox is one entity of Lucia's in it.
  - *A decision she asked for* (with choices, or a question in words) is the bubble of the turn that asked it and
    nothing else. While it waits, its header carries a small *待你处理* mark with the capsule's orange dot and a quiet
    *忽略* (Dismiss) at its end. Its choices are the cards beneath its words. The mark clears and the count goes
    down when Chat finishes the addressed reply, the Principal accepts the work, or the board saves a dismissal. A failed save leaves the action
    available. A pending lookup or a failed handoff keeps the question open for a retry.
    Submitting a draft for a closed question shows that it has ended and makes no Chat request. The box lets go of
    its target as soon as the record shows the question answered or dismissed, and a refused send puts the draft back
    without one when the board says the decision closed (`decisionClosed`); a decision the user picked to answer
    meanwhile stays the box's target. The
    pencil on an answered question's choice fills the box as a new message, addressed to nothing.
    While a reply to a question is accepted but Chat has not yet answered it, the turn's header carries a calm *受理中*
    in place of the orange mark; it goes from the question and that reply once the question is dismissed or leaves
    the inbox.
    If the dismissal history cannot be read, the inbox reports the fault until the file reads again. Other decisions stay in the inbox and
    remain reachable in the conversation beyond its recent 200 turns. The composer shows the targeted decision
    and lets the user clear it before sending an independent message.
  - *An approval, a join request, and alerts* stand at the end of the conversation, just above the box, in the
    bubbles' shape: Lucia's name, a pill for the kind (*审批*, *设备加入*, *警报*), the same mark, and the answer on
    it: a tool call to *允许* or *拒绝* (with a reason Lucia reads), a computer asking to join (*作为我的电脑接纳*,
    *仅执行任务*, *拒绝*, with its six-digit code as six large tiles) or a browser (*允许访问*, *拒绝*); several alerts are
    one entity with a row each, each with *忽略*. The button pressed says what is happening and then what was done.
    They stand in two groups: first what needs the user's decision (approvals, then join requests), then, below a thin
    rule, the routine alerts, so that a paused tool call or a person at another screen is never pushed down by a run
    of alerts.
  - *A task that asked something or stopped* is never one of these (decision D152): what becomes of its question
    is the Principal's to decide, and the user is asked, as a decision, only when it is theirs. The task itself
    stays in Work until it ends (§2.4), and the watchdog's alert for one that stalled or lost its process is an
    alert like any other.
  - The capsule, the phone's tab, and a deep link (§2.7) lead to an entity by its own id and light it for a moment.
- **The box.** Enter sends (not while an input method is composing), Shift+Enter is a new line, `/` or ⌘K puts the
  cursor there. *Anywhere* chooses where the user speaks from: the hub, or a connected device, a folder, a place of
  their last messages, or a goal's project folder (the `say` action's `device` and `folder`); the place chosen is kept
  for the next tab and the next start, and the `×` on the chip goes back to *Anywhere* in one click (decision D144).
  An `@` where a word begins opens a menu of goals, project folders, tasks, and vault notes, picked by the arrows and
  Enter or Tab, closed by Escape; a goal or folder picked becomes the place only when none is set, so a device or
  folder the user chose is never replaced by the hub's. *Stop* stops what Chat is doing, asked twice.

### 2.3 Traces (`/traces`, `/trace/:id`)

Causal traces (`/api/traces`, `/api/trace/:id`): one piece of work followed across the planes, from the chat turn or
the trigger that began it (a schedule, a webhook, a Global Duty Review, or a task started from a terminal), through the
Principal's activations and the Workers' tasks, to what Chat finally said. Nothing new is stored for them; the board
stitches them from the planes' logs (§3).

- **The list,** newest first, filtered by words, time (24 hours, 3, 7, or 30 days), what happened (*运行中*,
  *错误*, *重试*, *缓慢* over 30 s, *低缓存* under 50% Cache Hit, *未校验*), and what began it (*你发起*, *自主*),
  all kept in the address. Each row has its planes as dots, its origin, age, duration, cost, Cache Hit, and a mark
  when it failed. While another filter's answer is on its way, the list shown stays, dimmed.
- **A trace** opens beside the list on a wide screen (the newest by default) and in its place on a phone: its title,
  origin and status; its duration, cost, Cache Hit, tokens (input, output), and number of spans; then the waterfall,
  one row per span indented under its parent, each a bar in its plane's colour placed on the trace's time line, with
  the model, the briefing pack, each model call, tool call, approval, retry, compaction, review, and delivery. A span
  opens in the inspector below: a chat turn's thoughts, tool calls, and reply; an activation's trigger (as JSON),
  steps, and disposition; the Briefing Pack's items; a task's brief, plan, and story; the worker's report beside the
  核验记录 (the evidence manifest: the verified and unknown `[tN]` references, and a warning when it changed a file with nothing
  checking it); a tool call's arguments and output. `?span=` opens the page on one span.
- **Raw Events:** the audit's own record, newest first: tasks with how they ended, alerts, approvals, schedules that
  fired, reflections, reviews, and what the user did on the board.

### 2.4 Work (`/work`) and a task (`/task/:id`)

- Work groups tasks under their campaign goal. Open tasks and tasks awaiting review stay visible through bursts of completed work. The 40-task cap applies to recent settled history.
- **Active Pool:** a card per running task with what it is for, its id, Worker, place, and cost; its step, a
  running command's output tail (its last lines, scrubbed), the tool calls so far, its Context gauge, and *Steer*,
  *Interrupt Tool* (cuts short only the call under way), and *Stop*. Each goal also lists its waiting, blocked
  and interrupted tasks regardless of their age. Work without a goal appears under *其他任务*. A waiting task says the schedules it counts on to bring the agent back, by id (*等待定时任务 s-1、s-2*): a task waits on
  nothing else (decision D150).
- **Goals & Campaigns:** each goal with its horizon and due date, its campaign (`10-projects/<slug>/plan.md`), and its
  tasks, with the activation that started each.
- **Schedules** (`/api/schedules`): each schedule by what sets it off, drawn from the trigger's own parts (decision
  D148): a time once, an interval (*每 2 小时*), a time of day with its weekdays (*每周一、周五 08:00*), a watched
  file (*文件变化时*, the path beneath as code), or a command (*检查通过时* or *输出变化时*, the command beneath as
  code, whole, and how often it is checked); then what firing does (*提醒你*, or *交给 Lucia*), *单次* for one that
  does not fire again, when it next fires, its goal, and the activation and trace it last started.
- **A task** opens on how it stands and what it is for, then the report with its references checked against the
  核验记录, the goal's plan, its brief, and its findings; *Step by step* is the whole story as a timeline
  (open while it runs), with each step's input, output, and device, the observer's nudges, the Principal's review,
  and how it ended. While it runs, its one run card sits right under the header (its step, output, Context, and
  *Steer*, *Interrupt Tool*, and *Stop*), the one place to act on it; the report is drawn as Markdown throughout (lists,
  tables, links) with its `[tN]` marks lit against the 核验记录.
- **An activation** (`/activation/:id`) shows its priority and trigger, the Briefing Pack it was given, its
  thoughts, each step with its model, time, and tokens, where it was suspended and resumed, and its disposition. A
  Global Duty Review's pack holds the review's own material, each thing once (decision D149): the tasks not at work
  now (*近期任务*), the commitments, events, and decisions in memory (*Memory*), the Vault's inbox (*收件箱*), what
  keeping the Vault in order leaves to it (*Vault 整理*), and the reviews before it with the last thing one had the
  user told (*近期复盘*). Goals, running tasks, and near schedules are on the radar, as for every activation.
- A task's steps and its whole carry their tokens as the read model splits them (D121: uncached input, cache reads,
  cache writes, output, and cost, `usage`), shown as input with the share cached, output, and cost.

A report link identifies its task and round. The board resolves it under the active workspace or the monthly archive.
Evidence identifies a successful read of the changed file or a successful test/check in its folder. An oversized
session shows its byte count. The live stream sends current snapshots on every connection. An idle trace feed
retains no changed ids. NyPi.app keeps recent proactive-turn receipts across reconnects and offers system
notification settings in its menu when macOS disables banners.

### 2.5 Brain (`/brain`)

What Lucia knows and believes, read only (`/api/brain/*`):

- **Vault:** notes by folder with a filter; a note opens beside the list (`?path=`), its `[[links]]` followed in
  place. With none asked for, a wide window opens the note changed last, found in the list the view reads (of each
  folder, the 200 notes changed last). Typing a query searches the full vault with FTS5 via `/api/brain/vault?q=…`, including note bodies and custom folders.
- **Memory:** what Lucia remembers, searched and sorted by when, how important, or how often recalled; a sensitive
  one shows that it exists, not its text.
- **Portrait:** what Lucia has learned about the user, by category, each trait with the user's own words it
  rests on.
- **Self & Reflections:** her Self prompt as it reads now, and the Reflections written after finished tasks with
  the changes they propose.
- **全局履职复盘** (the Global Duty Review, decisions D145 and D149; `?tab=review`, read from `/api/brain/review`):
  how many reviews the day has had and what they cost (a count only: nothing limits them, decision D146), whether
  the switch is on, and each review with why it ran (no task was running, the hourly look while tasks ran, asked for
  by hand), what came of it, its tokens and cost, and its trace. The reason and the outcome come as the pass log's
  own tags and are worded by the page; passes the older engines wrote are listed with them, each marked as older.
- **Assets:** the asset registry (credentials as `cred://` handles only, never a value). On a phone Brain's tabs
  scroll sideways in one bar.

### 2.6 Health (`/health`)

Economics displays NyPi-metered API spend and a count of external harness runs in the selected period (D163).
A worker round or Principal activation counts once when it has a recorded ACP reply. The harness account handles
its own billing. A subscription run contributes zero to NyPi's API spend. Historical Principal replies without a
recorded execution source are excluded from the external run count. Each recorded Principal call also counts under
its model at the time it ran, including a call whose harness returned no token usage.

A home with no calls returns an empty bill. If a required journal cannot be read, `/api/telemetry` returns HTTP 500.
The Principal card on `/api/now` can still show work in progress. Its `costToday` is a number in dollars when known
and `null` while the spending records are unavailable.

The first three are read from what the planes log (`/api/telemetry`), over today, 7 days, or 30 days (another range
keeps the last numbers in view, dimmed, until its own arrive); the day's spend lives here, not in the top bar:

- **Economics & Cache:** cost, Cache Hit, tokens (uncached input, cache reads, cache writes, output), and errors;
  cost per plane per day and Cache Hit per day; then each plane and each model with its spend and Cache Hit.
- **Tool Health:** every tool the planes called, sortable by calls, errors, timeouts, and time (p50, p95,
  longest).
- **Reliability:** retries and how many recovered, compactions, the Principal's nudges, reviews and how often they
  sent work back, unchecked changes, and events dropped because the board fell behind.
- **Outbox:** the notices waiting to reach the user (Telegram, mail) and how each went: where it was delivered,
  where it failed, and how many tries it took (`?tab=outbox`).
- **全部设备** (the fleet Overview, decision D167, the default tab): the alerts standing now; today's estimated API
  cost (auxiliary services such as reflection, Portrait, the observer, the guard, and compaction included), a link to
  开销与缓存; WeChat ClawBot's binding (when unbound, a hint to run `nypi wechat-login` on the hub's computer); then each
  computer or browser linked to the hub, here or away and since when, its NyPi version, how it is linked, its coding
  agents with their model and thinking level, the tasks and schedules it runs, and what it can do. The Principal's and
  Worker's executor orders link to their cards in Settings. A blocked task is cancelled in two presses (*取消任务*,
  then *确认取消？*), through the board action against the record shown; *刷新* reads the overview and schedules
  again.

The System Map that was a sixth tab is gone (decision D151); `/system` and `?tab=system` open Health on its first.

### 2.6a Settings (`/settings`)

Local harnesses lists agy, Codex and configured ACP agents with their binary, installation state and last dated protocol or account observation. An account refusal identifies quota exhaustion, rate limits or required sign-in. Opening Settings starts a local discovery session to read the model catalog. Discovery sends no inference prompt. A successful prompt provides evidence that an account has recovered.

Each harness's card says how it is billed (*含内置直连与辅助 API* while the built-in loop is in the order, else
*仅外部执行器*); executor order, model, and thinking level save through `setRunnerOrder`, `setRunnerModel`, and
`setRunnerThinking`, and the toast says the outcome with from when it holds (a conflict reloads the card). A harness
the configuration turned off is still listed in the order's choices, marked *（已在配置中停用）*, and a long observation
is cut to a line with *展开*.

Decision D106. *Models*: one card per part of Lucia, worded by the page from the slot the board names (decision
D148): the planes by their own names (*Chat*, *Principal*, *Worker*), the rest by what they do (*Chat 查询*, chat's
lookup; *反思*, the look back after a task; *Portrait*; *任务观察*, the observer; *审批审核员*, the approval
reviewer). A Global Duty Review has no card: it runs on the Principal (decision D149). Each has what it does, the
model it runs on now,
and a choice of the models NyPi has a key for (those without one when asked, and the one chosen always), grouped by
provider, with a thinking level beside where the part has one, worded in Chinese (关闭, 极低, 低, 中, 高, 超高, 最高) and
marked *单独设定* or *默认继承*. A part that runs on another's model says so by that
part's name (*与 Worker 相同*): Chat does until it is given a model of its own, which is a choice of a faster
model and never what turns chat on (decision D152), so only the Worker's card can be the one that asks for a model.
Saving a model says from when it holds, by the slot's own fact (`appliesFrom`): the
next turn, lookup, activation, task, or approval request, the next run of a part that runs now and then, or, for a
Principal on a coding agent, when NyPi's own loop next takes over. Every card has an address
(`/settings#model-<slot>`) that opens the page on it and marks it; the notice that Chat has no model (on an empty
conversation, and under a message nobody answered) links to the Chat card. *Prompts*: every prompt by its file
(`chat.md`), with what it is read for in Chinese (the prompt book's English description in its tooltip, and shown as
it is for a prompt the page does not know), folded; open, it is an
editor with Save, Undo changes, Show the built-in text, and, for one the user changed, Restore the default (asked
twice). The page says that a change applies from the next turn, activation, or task, and that what is under way
finishes as it began. Between them, *自主推进*: the Global
Duty Review's one card (decision D145), with a two-state switch (关闭, 开启) that saves the moment it is pressed and
is followed at once, a sentence for the rule of its two clocks (every ten minutes while no task runs; every hour
while tasks run), and one line of standing (today's reviews and the last one; or that it is off, and `nypi review
run` asks the Principal for one, decision D149). There is no number to set and no limit to reach (decision D146). Then
*Specialists*: who Lucia can hand work to, each with its own model and tools, as configured (read only).

### 2.7 Deep links

`/?approval=<id>`, `/?join=<code>`, and `/?turn=<id>` open Live on that entity of the conversation (the approval,
the join request, or the turn's bubble, each by an id of its own), gliding to it and lighting it; `/task/<id>`,
`/activation/<id>`, and `/trace/<id>` (with `?span=<id>`) open those. NyPi.app's notifications and the notices link
here. Every earlier address still leads on: `/chat` to Live, `/vault` and `/notes` (with `?path=`) to Brain's Vault,
`/vault?goal=` to the goal under Work, `/principal` to Traces, `/activity` to the raw events there (`/traces?tab=raw`,
its `kind`, words, and hours kept; `?view=plans` to the traces), `/devices` and `/system` to Health, and Brain's
`?tab=dmn` to `?tab=review` (decision D149). What the older address asked for
(`?turn=`, `?approval=`, `?join=`, `?path=`) goes along; the board's `?token=` never does (decision D135).

### 2.8 Words

**The wire carries facts, the page carries words** (decision D148). What the board sends of a state is a typed
fact, a tag of a set the wire's types name (`nypi-board-proto`): which plane, a flight's or a process's step with
its parts, how a task stands, what began a trace and how it went, what a span is, an activation's kind, state, and
priority, a schedule's trigger in its parts and what firing does, a model slot with the slot it falls back to and
from when a change holds. It is never a sentence about that fact. The page says each one in one module
(`src/lib/words.ts`), in tables that name every tag of the set, so a tag with no word fails the page's type check
instead of showing as it came, and no view keeps words of its own. A tag in a log an older version wrote that no
set holds any more reads as the set's catch-all (*其他*, *未知*).

The board composes no sentence (decision D158). A span's label is its kind with its parts (a model call's number and
the tools it asked for, a retry's attempt and wait, a review's tasks sent back); an activation's topic is the user's
words as they were or what woke it in its parts (a task to review, a batch, material, a schedule's words, a Global
Duty Review and why it came); a raw event's row, a note in a task's story, and where a memory came from are typed the
same way; and an action or an upload answers with its outcome, a code with its parts. The page says them all in
`words.ts` (`spanWords`, `topicWords`, `activityWords`, `noteWords`, `provenanceWords`, `outcomeWords`), and NyPi.app
says the outcomes it can meet with the same words. Names, ids, commands, paths, and what somebody wrote stay as they
are. Free diagnostics remain the service's own, English, and are drawn as technical lines, never joined into a
Chinese sentence: an alert's message, an approval's reason, a read error, a prompt's description, and an outcome's
detail (the error NyPi met), shown in a toast or a banner on a line under the outcome's words.

**The names.** A few of the system's own names stay as they are, the same in the code, the docs, and the page:
*Chat*, *Principal*, *Worker* (the task pool), *Harness*, *P0* / *P1* / *P2* (an activation's priority: for the
user, on events, for a Global Duty Review), *Trace*, *Span*, *Briefing Pack*, *Cache Hit* (cache
reads over every prompt token, cache writes included; decision D121), *Context*, *Token*, *Vault*, *Memory*, and
*Portrait*. Everything else on the page is concise Chinese (decision D138), one word for one thing wherever it is
said:

- the views: 实时, 工作 (进行中, 目标, 定时任务), 大脑 (自省, 全局履职复盘, and 资产 beside the three kept names), 健康
  (全部设备, 开销与缓存, 工具状况, 可靠性, 发件箱), and 设置; Trace's second tab is 原始事件;
- what waits on the user: 待你处理; an approval: 审批; an alert: 警报; a join request: 设备加入; an activation: 激活;
- the Global Duty Review: 全局履职复盘 (decisions D145, D149), as Brain's tab, a trace's origin, and an activation's
  kind too; why one ran (没有任务运行时, 任务运行期间的定时复盘, 手动发起) and what came of it (无需处理, 已处理,
  未能完成);
- a schedule: 定时任务, which either tells the user (提醒你) or asks Lucia (交给 Lucia); what a waiting task counts
  on: 等待定时任务 and the schedules' ids (`waitsOn`, decision D150);
- how a task stands: 待开始, 运行中, 等待中, 受阻, 已完成, 失败, 已取消, 停滞, 已中断;
- a step: 等待模型, 思考中, 撰写中, 调用 `<tool>`, 重试 2/3, 压缩 Context, 等你允许 `<tool>`;
- what began a trace: 你, 定时任务, Webhook, 全局履职复盘, 直接启动;
- a task's evidence (decision D159): 核验记录 (系统独立采集) beside the worker's 执行报告 (由任务撰写); a cited step by
  what it did (命令, 写入, 编辑, 删除, 移动, 读取, 搜索, 请求, 其他), `✓ 268ms` or `✗ 失败`, and the filters 全部, 改动, 异常;
- a thinking level: 关闭, 极低, 低, 中, 高, 超高, 最高 (`THINKING_LEVEL`);
- Settings' cards: Chat, Chat 查询, Principal, Worker, 反思, Portrait, 任务观察, 审批审核员 (§2.6a);
- the actions, which speak plainly to the person pressing them: 允许, 拒绝, 允许访问, 作为我的电脑接纳, 仅执行任务,
  忽略, 引导, 中断工具, 停止; and what came of one: 已允许, 已拒绝, 正在停止, 引导已发送, 已接纳 `<name>`, 已不在等待,
  Hub 正在启动, 请重新载入看板后再试, 文件超过 20 MB, and the like.

Where this document names a view or a control in English for what it does (*Active Pool*, *Steer*, *Interrupt
Tool*, *Needs You*), the page shows the Chinese word above.

## 3. How the board gets its information

Two kinds of information, two paths.

**What NyPi stores** (sessions, the task ledger, the audit log, memory, goals, schedules, portrait, review passes,
reflections, specialists, the self-prompt history) is read from disk by the board, read-only. Since decision D84 that
includes the three planes' logs: every chat turn (`chat/turns.jsonl`), every step of each of the Principal's
activations (`principal/activations/<id>.jsonl`, indexed in `stores/activations.jsonl`), and the Principal's
decisions (`stores/decisions.jsonl`), each written scrubbed of secrets. The Principal also keeps
`principal/status.json` (its process id and its stack and queue) current, so a board in another process (`nypi board`
beside no hub) shows its activations as stopped when that process is gone, as does the next hub's. Every answer of
the API and every event of the live stream goes through the secret store's scrubber before it leaves the board:
what the board shows comes from models and tools, which may have written a secret. Since D125 the scrubber takes the
value before it is serialized, so a secret that holds a newline, a quote, or a backslash (which JSON would escape) is
caught too. A read that fails is never an empty or a default 200 (decision D135): what could not be read answers 500, a
path that may not be read 400, what is not there 404. A `settings.json` that does not read answers 500 where settings
matter, so no Save writes defaults over it; the home screen goes on with the settings it last read, and the inbox says
why. Since D87 that scrubber follows
the store (`LiveScrubber`): a secret set while the board runs is taken out of the next answer. Since D85 a task's record and a schedule
name the goal they serve and the activation that started them (`goalId`, `spawnedByActivation`), and a goal names
its project folder (`vault`), which is what ties goals to tasks on the board. The screens that show them are D86's.

**What waits on the user** (the home screen's inbox, decision D146) is read the same way and kept nowhere: the
approvals that wait now, the join requests, the alerts of the day not yet acknowledged (taken from the audit log
as its lines are read, so a look at a log nothing was appended to reads none of it again, decision D147), and
each decision Lucia asked for in the conversation that nobody answered: a turn of `chat/turns.jsonl` the
Principal had her give with `choices` or a question (`ask_user`), among the turns the page is sent, until a later
turn holds the user's words or files, or its key (`decision:<turn_id>`) is acknowledged. A task
that ended asking the user, stalled, or lost its process is never listed (decision D152: its note is a worker's
words before any review, and the Principal decides what becomes of it), and the inbox does not read the ledger.
The inbox's length is the one count the page's badges and NyPi.app's menu show.

**What only exists inside a running process** (the current step, the reply being generated, a pending approval, the
steering queue, context usage, a retry wait) is published directly in process (decision D127):

- When `nypi hub run` starts with `board.enabled`, it hosts `nypi-board` inside its own process on a dedicated Tokio
  runtime (`nypi_board::host`, implementing `nypi_hub::board_host::HostedBoard`) so heavy board reads never contend
  with the hub's agent loop. Standalone `nypi board` stays available as a read-only/settings recovery fallback when no
  hub is running.
- Every runtime in the hub reports live flights (`FlightTracker` + `FlightMeta` carrying explicit `turn_id`, `task_id`,
  `activation_id`, `trace_id`, `origin_kind`, and `brief`), pending approvals, and log commits directly to the home's
  in-process `Desk` (`board_link.rs`); no socket lies between them.
- **Non-interference**: reports ride a bounded in-process channel (`try_send`, drops counted); the agent never waits on
  the board.
- **Actions** run directly in process against the `Desk`'s `RunControl` (approve/deny, stop, steer, `interruptTool`) and
  `board_host::Voice` (`say`/`typing` straight into `PrimaryStream`, never counted as somebody reading). Tasks of a dead
  process are resumed or cancelled through the ledger, as `nypi tasks` does.

**Only what is read (decision D147).** A field, a type, or an endpoint is there for a reader, the page or NyPi.app,
and goes with its last one. The home screen (`/api/now`, and the stream's `now` event) is made again whenever what
it shows was written (decision D157: a runtime's report, a join request or its answer, the register of machines, a
goal or a project's plan, an alert, the settings) and, for what another process wrote, every 30 seconds inside the
hub or every five on its own, so it carries only what is drawn from it: the inbox, the runtimes that report, the
tree of tasks and the goals they serve, the devices, and the two planes in brief. Each audit file is read once,
the ledger is a shared snapshot, and the traces' links are kept until a file they come from changes. What one view shows, that view
reads where it is shown (the Vault its list, Health its telemetry).

**Facts, not sentences (decision D148).** What the API and the stream say of a state is a tag of a typed set, with
its parts beside it where it has any (§2.8). The tags are the ones the planes' logs and the page's addresses
already held, so nothing stored is rewritten; a set read from old logs ends in a catch-all, so a line of a kind no
version knows still reads; and a filter in an address that names no tag (`?origin=`, `?kind=`, `?state=`) matches
nothing. What a waiting task waits on is sent the same way (decision D150): `TaskNode.waits` is the ids of its
schedules, left out when it names none, where a phrase (`schedule s-1`, `all of 3`) was sent before; and the task
a `start_task` call started, which an activation's steps link to, is read from the story's own `task` field (an
older story's reply is read for it in one place, in core).

**The API (decision D86).** `/api/now` (with `planes` and `campaigns`), `/api/chat`,
`/api/activation/:id`, `/api/task/:id` (with the goal, activation, place, plan, brief, findings, rounds, steers, and
verdicts), `/api/vault` and `/api/vault?path=…` (a note, read through the vault's own path checks),
`/api/activity`, `/api/settings` (every model setting by its slot, with the slot it falls back to
and from when a change holds, the models there are, the executor orders, models, and thinking levels for Principal and Worker, and every prompt; decisions D106, D137,
D148, changed by the `setModel`, `setThinking`,
`setRunnerOrder`, `setRunnerModel`, `setRunnerThinking`, `savePrompt`, and `resetPrompt` actions). Opening Settings also reads
`/api/settings/runners` with the same-origin `x-nypi-probe: models` header for a fresh session's models and thinking levels. The live stream `/api/live` takes `chat=1` (a full `chat` followed by `chatTurns` carrying changed turns and removed ids) and `activation=<id>` (an `activation` event, with the Principal's card, while it grows),
besides `task=` and `watch=`. The planes' logs are files: the stream reads one when its writer says it wrote to it
(`Report::Committed`, decisions D122, D127), and looks at them itself every 30 seconds inside the hub, or every five on
its own, for what came without a word. `/api/chat` gives up to 200 recent turns plus any earlier unanswered, undismissed decisions and `/api/traces` at most 2,000
traces, whatever `limit=` asks (decision D135). `traces=1` adds `traces` events, the trace summaries that changed (D122).
Every stream sends its first `chat` (and `activation`) view as it opens, even on a new home with no turn yet, so the
page shows its welcome instead of waiting. A stream counts as somebody watching (the hub then sends no notice
elsewhere) unless it is opened with `passive=1` (D125): the same events, never counted. The page turns its streams
passive after it has been hidden for 20 seconds, and at once for one opened while hidden, and active again when it is
seen; NyPi.app's menu-bar stream is always passive. The
`say` action accepts optional `replyTo` (the decision turn id), `folder` and `device`. Recent places, goal
folders, tasks and activation details carry the folder and optional device as fields. A display label can
contain ` on ` anywhere in the path. The page sends the selected fields back directly. The action puts the user's words straight into the hub's conversation, in the process (`Voice`, D127). Since D88 every
stream also carries `plane` events (what chat or the Principal is doing, as it reports it to the desk: its step, the
typed `Step` a task's process has too, `idle` when it ends; decision D148), `/api/now` puts the current one on the planes' cards (`live`), `/api/task/:id` adds
`report`, `manifest`, `verifiedRefs`, `unknownRefs`, and `uncheckedChange`, and `/api/activation/:id` adds
`briefing`, `disposition` on its row, and `nudged` steps. Since D89 `/api/chat` and the `chat` event carry `live` too, so the Chat
screen opened in the middle of a turn shows it at once. Since D101 that is everything the turn wrote: `live` (and a
task's `flight`) holds what it answers, the model, its reasoning, its reply, and its tool calls so far; the stream opens
with the same and goes on with `planeDelta`, `planeTool`, and `planeEnd` events, each with a `seq`, so a page takes
every piece once. Pieces are scrubbed as they stream (`StreamScrub`): a secret split between two never shows. The
board sends them on two channels: the control channel (the home screen, chat, traces, activations, `plane` steps) and
the flight channel (`planeDelta`, `planeTool`, `planeEnd`), so a burst of pieces never holds back a decision or the
inbox. A stream opened with `flights=0` (a reader of the home screen alone, as NyPi.app's menu-bar stream) follows no
flight at all. The page applies a frame's pieces in one store update, and a gap in a flight's `seq` makes it read
the flight again. A task's
pieces go only to a stream that watches its process. A benchmark run (`nypi eval`, also with `--three-planes`, decision D90)
works in temporary homes of its own and never shows on the board.

## 4. Access

- Served on the LAN behind a token, as decided for D55 (HttpOnly cookie after a one-time link); `--local` for this
  Mac only. A page opened with `?token=` is sent on to the same address without it, with or without the cookie already
  there, the rest of the query kept, and never to another host (decision D133); the page drops a `token` from the
  addresses it keeps and makes, and NyPi.app opens a page with the token only until its cookie is set.
- Through the entry (decision D94, D127): a phone opens the user's own entry (`https://nypi.example.com` here; without one,
  decision D97, the board is on the LAN only); the relay passes the request to the hub,
  and the hub hands the stream straight in process to the hosted board (`HostedBoard::serve_public`), where the local token is never taken. A browser
  without a session sees only a page asking to be admitted, with a six-digit code; the user is asked wherever join
  requests go and admits it (always as their own) or refuses it; admitted, the page goes on by itself and keeps a
  session cookie (`HttpOnly`, `Secure`, `SameSite=Strict`) whose hash is in the register of peers. The live stream works
  through the entry too, unbuffered. `nypi devices remove <name>` ends a session at once, the live stream included.
  Every answer there goes through `Board::scrub`, as on the LAN.
- Each device card says the NyPi version the machine runs (decision D98), so a fleet update can be followed there.
- The board runs where the hub runs (decision D95): a move of the hub stops the old machine's board with it, and the new
  hub hosts its own. Browser sessions are in the register of peers, which moves with the hub, so an admitted
  phone needs no new code after a move.
- Actions additionally require the request to come from the board's own page (SameSite=Strict cookie, a per-run CSRF
  value, and, when the request says where it comes from, `Sec-Fetch-Site` or `Origin` naming this board; decision
  D135), since they change what the agent does. NyPi.app's own requests name neither header.
- On the LAN at most 64 connections that have not shown the token are open at once, a 401 closes its own, and every
  connection ends with the board (decision D135).
- The page's files are all behind the token or session, its manifest (`/assets/manifest.webmanifest`) included; the
  page's link to it says `crossorigin="use-credentials"`, since a browser asks for a manifest without its cookie
  otherwise and was answered 401 (decision D158).
- The notifier links to the board: a Telegram or desktop notice about an approval or a stall opens its card.

## 5. Delivery in phases

1. **Live core**: the board service, reports from every runtime, Home (inbox with approve/deny/stop, live work
   with streaming), the task view, and Activity. This is what makes the board worth opening.
2. **Agents and Health**: per-agent and cost views, retries and tool failures, MCP and watchdog state.
3. **Knowledge and Plans**: memory, portrait, self-prompt history, lessons, goals, schedules, the day's reviews.
4. **More actions**: resume/cancel from the inbox, edit goals and schedules, review skill proposals.

## 6. Decisions the user made

- **Front end**: a React + TypeScript app built with Vite (`crates/nypi-board-ui`, decision D107; at first Rust
  compiled to WebAssembly with Leptos), whose types are generated from the service's wire types
  (`crates/nypi-board-proto`, decision D123: `src/api/generated.ts`, drift-checked by `cargo test`); built by `scripts/build-board.sh` and embedded in `nypi`.
- **Actions in phase 1**: approve, deny, stop, and message (steering a running task), plus clearing inbox items.
- **Reply streaming**: yes, while a viewer watches; the Now screen watches every process while open, a task view
  watches the process running it.

## 7. What phase 1 left out, and what became of it

- Replying to a blocked task: the Principal decides what a task asks, or asks the user as a decision in the
  conversation (decisions D146, D152); the board has no card for the task's own question. Resume is still the
  ledger's (`nypi tasks resume`); `nypi tasks cancel` goes to the running hub, which stops the task's run as the
  board's Stop does (decision D221).
- The Evidence tab: a task's page shows its 核验记录 beside its 执行报告 (decision D87), and the raw events are
  under Traces (`/traces?tab=raw`). The story keeps tool output up to 20,000 characters.
- Notices link to the board: NyPi.app's notifications and the notices open their card by its deep link (§2.7).
