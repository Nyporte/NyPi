# Using NyPi

## Build

```bash
cargo build --release
```

The binary is `target/release/nypi`. It is a single file with no runtime dependencies. The board's page is built
into it: run `scripts/build-board.sh` first (Node.js 20 or later), or the board serves its API and says how to build
the page.

Every check a change is held to is one script (decision D151):

```bash
scripts/check.sh              # all of them, in order: hygiene, page, macos, rust
scripts/check.sh rust         # only the steps named
CARGO_INCREMENTAL=0 scripts/check.sh   # the same, without cargo's incremental files (less disk)
```

`hygiene` looks for anything personal or secret in the tree, `page` type-checks, tests, and builds the board's page,
`macos` checks and compiles NyPi.app (on a Mac with swiftc; skipped elsewhere), and `rust` runs `cargo fmt --check`,
clippy with warnings denied, and the workspace's tests. The page is built before cargo runs, so do not start the
script while another cargo build or test of the same checkout is running. To run the steps that fit what is staged
before every commit, enable the repository's hook once per clone; CI runs the same script.

```bash
git config core.hooksPath scripts/githooks
```

## Configuration (`~/.nypi/`)

| File | Purpose | Who may write it |
|---|---|---|
| `settings.json` | agent name, default model and thinking, tools, compaction, retries, env files, skill paths, MCP servers | user (agent can, through tools) |
| `models.json` | extra models (JSON array; same shape as the catalog) | user |
| `auth.json` | `{ "provider": "api-key" }` fallback for keys | user only (Inspector-protected) |
| `.env` | `KEY=value` file read for API keys | user only (Inspector-protected) |
| `prompt/<name>.md` | optional hot-reloaded override for any built-in prompt (e.g. `worker.md`, `chat.md`, `principal.md`; required `{{...}}` placeholders validated) | user only (Inspector-protected) |
| `agents/<name>/self.md` | the agent's self prompt; edited through the `self_prompt` tool, history in `agents/<name>/history/` | agent (versioned) |
| `AGENTS.md` | global instructions loaded into every session | user |
| `skills/` | Agent Skills (`<name>/SKILL.md`) | user |
| `sessions/` | JSONL session trees, one directory per working directory | harness |
| `audit/` | append-only Inspector log, one file per day | Inspector only |
| `telegram.json` | paired Telegram chat IDs | Inspector only (written by pairing) |
| `wechat/account.json` | private binding identity, cursor and reply-window timestamps | WeChat login and hub channel |

Project-level overrides: `.nypi/settings.json` (only the keys listed under [Project trust](#project-trust)) and
`.nypi/skills/` in the working directory. Context files
(`AGENTS.md`, or `CLAUDE.md` when there is no `AGENTS.md`) are loaded from every directory from `/` down to the
working directory.

Example `settings.json`:

```json
{
  "agentName": "Lucia",
  "userName": "Alex",
  "defaultModel": "gateway/gpt-6.1-sol",
  "defaultThinking": "medium",
  "envFiles": ["~/.env"],
  "compaction": { "enabled": true, "reserveTokens": 16384, "keepRecentTokens": 20000 },
  "retry": { "enabled": true, "maxRetries": 3, "baseDelayMs": 2000, "maxAgentDelayMs": 60000 }
}
```

`retry` controls what happens when a reply fails with a transient provider error, such as a dropped connection, an
overloaded or rate-limited provider, or a 5xx. NyPi waits `baseDelayMs` (2 s, then 4 s, then 8 s, never longer than
`maxAgentDelayMs`) and continues the run, up to `maxRetries` times. The values above are the defaults, as in Pi.
Quota or billing errors, bad requests, and context overflows are not retried. Every front end shows the retry, and
an abort (Ctrl-C, `/abort`, RPC `abort`) cancels the wait. The same settings cover the chat module's replies,
compaction summaries, and background calls (reflection, portrait, Thinking), which retry without a notice. Pi's
`retry.provider` keys are ignored.

### API keys

For each request NyPi looks up the key in this order:
1. The model's own `apiKeyEnv` variable, if it names one.
2. The provider's standard variable (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY`,
   ...).
3. `NYPI_<PROVIDER>_API_KEY`.
4. `auth.json`.

Each variable is read from the process environment or from the files in `envFiles`. Values from env files are kept
private to NyPi and are not exported to commands the agent runs.

**Amazon Bedrock** (`amazon-bedrock/...` models) takes a Bedrock API key in `AWS_BEARER_TOKEN_BEDROCK`, or AWS
credentials: `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` (plus `AWS_SESSION_TOKEN` for temporary keys), or a
profile with static keys in `~/.aws/credentials` (`AWS_PROFILE`, default `default`). SSO, assumed roles, and
instance credentials are not supported yet. The region comes from an ARN model id, `AWS_REGION`,
`AWS_DEFAULT_REGION`, the profile's `region` in `~/.aws/config`, or us-east-1. `AWS_BEDROCK_SKIP_AUTH=1` sends
unsigned requests (for a proxy that signs them), and `AWS_BEDROCK_FORCE_CACHE=1` adds cache points for application
inference profiles whose ids hide the model.

**API dialects.** A model's `api` picks the wire format: `anthropic-messages`, `openai-completions`,
`openai-responses`, `google-generative-ai`, or `bedrock-converse-stream`. A gateway that speaks one of them works
with a custom model entry in `models.json`, for example a Responses-compatible server:

```json
{ "id": "gpt-6.1-sol", "name": "GPT 6.1 (Responses)", "api": "openai-responses", "provider": "mygateway",
  "baseUrl": "https://gateway.example/v1", "apiKeyEnv": "MYGATEWAY_KEY", "reasoning": true,
  "contextWindow": 400000, "maxTokens": 128000 }
```

### Models

```bash
nypi models
```

```bash
nypi models sonnet
```

Any OpenAI-compatible server works through `models.json`. [examples/custom-gateway-models.json](examples/custom-gateway-models.json)
configures an OpenAI-compatible gateway (`api.example.com/v1`). A local Ollama entry looks like this:

A model that accepts system messages in the middle of a conversation can keep its prompt cache when Lucia's goals,
portrait, or tools change: set `"compat": { "supportsMidConvoSystemMessages": true }` on its entry. Changes are
then sent as short updates after the conversation so far, instead of a rewritten system prompt. Leave it off (the
default) unless you know the model handles it; without it, the full prompt is sent as before.

```json
[{ "id": "qwen3:32b", "name": "Qwen3 32B (local)", "api": "openai-completions", "provider": "ollama",
   "baseUrl": "http://localhost:11434/v1", "contextWindow": 32768, "maxTokens": 8192 }]
```

### MCP servers

Add servers to `settings.json`. The format is the same one Claude Desktop and Cursor use:

```json
{
  "mcpServers": {
    "filesystem": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/Users/me/notes"] },
    "github": { "command": "github-mcp-server", "args": ["stdio"], "env": { "GITHUB_TOKEN": "..." }, "disabled": false }
  }
}
```

A server with a `url` is reached over HTTP instead of being started: Streamable HTTP, or the older HTTP+SSE transport
when the server only speaks that (found automatically; `"transport": "sse"` or `"http"` forces one). A server that
restarts and forgets the session is reconnected without you noticing, and notifications it sends between requests
arrive on a stream NyPi keeps open. `${NAME}` in `env` and `headers` is
replaced with the variable from the environment or your env files, so tokens can stay in `~/.env`:

```json
{
  "mcpServers": {
    "linear": { "url": "https://mcp.linear.app/mcp", "headers": { "Authorization": "Bearer ${LINEAR_API_KEY}" } }
  }
}
```

Servers start with the session. Their tools appear as `mcp__<server>__<tool>`; a server that offers resources also
gets `mcp__<server>__list_resources` and `mcp__<server>__read_resource`. When a server announces that its tools
changed, they are re-listed before your next message. A server that fails to start produces a warning and an alert;
the agent still starts without it.

### Command tools

Any program can become a tool. Lucia sees the description and the parameter schema, and NyPi fills the arguments
into the command. Each argument goes directly to the program. This example counts the lines in a file.

```json
{
  "commandTools": {
    "count_lines": {
      "description": "Count the lines in the given file.",
      "command": ["wc", "-l", "--", "{path}"],
      "parameters": {
        "type": "object",
        "properties": { "path": { "type": "string", "description": "Path to the file" } },
        "required": ["path"]
      },
      "timeoutSeconds": 3600
    }
  }
}
```

- `{name}` inside an element is replaced with the argument. An element that is exactly `{name}` is dropped when the
  argument is missing, and expands to several arguments when the argument is an array. Write `{{` and `}}` for
  literal braces.
- `stdin` is a template sent to the program's input. `cwd` defaults to the session's working directory. `env`
  values may use `${NAME}` secrets from your env files.
- Output and exit codes are handled as for `bash` (the last 2000 lines or 50 KB, with the full output saved to a
  file). The default timeout is one hour.
- To require approval for a command tool, list it in `approval.tools`.

### Approvals

Before a risky call runs, the Inspector asks you. Examples are `git push`, `git reset --hard`, `sudo`, `curl ... | sh`,
publishing a package, `gh pr create`, `kill -9`, `terraform apply`, `DROP TABLE`, `launchctl load`, sending mail,
`scp`, `rm -r` outside the working directory, and edits to `~/.zshrc` or `~/.ssh`.
- In the terminal: type `y` to approve or `n` to deny; `/deny <reason>` tells the agent why not. Anything else you
  type is a message to her, not an answer. In the full-screen UI the editor asks: `y` approves, Enter denies, other
  text denies with that reason.
- To answer a particular terminal question, use its 12-character hexadecimal id, for example `/approve 0123456789ab` or `/deny #0123456789ab choose another file`. A displayed id or a target prefixed with `#` must still be waiting. Bare `/approve` or `/deny <reason>` answers the oldest question you have yet to answer.
- In Telegram, reply `/approve` or `/deny <reason>`.
- With `nypi -p` nobody is at the run. With the hub running, the question goes to your paired Telegram chat, or
  waits for you as a notice (answer in a terminal attached to that folder). Without the hub and without Telegram
  it is denied at once, and the agent reports `Blocked`.
- A terminal request still unanswered after `notify.approvalSeconds` is also sent to Telegram, or to your other
  notification channels. The Inspector accepts the first answer. The terminal displays the question id and the
  final verdict. Telegram sends the result to the chat that submitted an answer, including when the board acted first.
- For several waiting requests, copy the reference from the Telegram question, for example `/approve #id-0123456789ab` or `/deny #id-0123456789ab not today`. The same reference works in a terminal. A bare `/approve` in Telegram answers the oldest open question delivered to that chat. References stay attached to their original requests across channel and hub restarts. Previous per-session numbers such as `/approve 3` are refused.
- Telegram replays open questions when it connects, a chat pairs, or its live stream loses events. Normal fallback reminders remain available for any question the Bot API did not accept, or whose answering channel has since stopped.

Settings (the defaults are shown, plus two example rules):

```json
{
  "approval": {
    "mode": "risky",
    "commands": ["deploy\\.sh"],
    "tools": ["mcp__gmail__*"],
    "timeoutSeconds": 180,
    "guardian": {
      "enabled": true,
      "model": null,
      "thinking": "off",
      "maxAutoApproveRisk": "low",
      "timeoutSeconds": 20
    }
  }
}
```

`mode` is `risky`, `all` (everything except read-only tools), or `off`. A question nobody answers within
`timeoutSeconds` is denied, and every place that showed it is told.

**The approval reviewer** (`guardian`) answers before you are asked. It is a model that reads the task, the worker's
last steps, and the action, and lets an action run without asking you only when it is plainly safe and plainly part
of the task (running the tests, editing files in the task's folder, an everyday `git commit`). Everything else comes
to you as before, with the reviewer's reason in the question; so does anything the reviewer fails at (an error, a
timeout, an answer it was not asked for). It never refuses on its own. Every decision is in the audit log. Its model
is 审批审核员 (the approval reviewer) on the board's Settings page (`approval.guardian.model`; without one, the
Principal's model), and
a change applies to the next request. Set `"enabled": false` to be asked about everything again. `maxAutoApproveRisk`
may be `low` or `medium`. These settings, `mode`, and `timeoutSeconds` are read from your own `~/.nypi/settings.json`
only: a project's `.nypi/settings.json` cannot change them, even in a folder you trust. Catastrophic commands (`rm -rf ~`, `mkfs`,
...) are always refused, whatever the mode. Using one of your stored secrets is always asked about, whatever the
mode, unless you trusted it for that host (see [Secrets](#secrets)). For a harness on a plane that excludes native, a call needing approval goes straight from the Guard to the user. Its approval review spends no model tokens.

### What the agent cannot touch

Whatever the agent is asked or tricked into doing, its tools cannot change NyPi's own files or read your keys:

- nothing in `~/.nypi` can be written (the audit log, tasks, settings, trust decisions, specialists, prompts), nor
  a `.nypi` folder in any project under your home directory;
- `auth.json`, `~/.env` and any file in `envFiles`, and the tokens in `~/.nypi/run` cannot be read, and a search
  passes over them.

On macOS this is enforced by the system's sandbox around every command the agent runs, so it holds however the
command is written; the agent sees "Operation not permitted". On Linux the same is done with bubblewrap (`bwrap`)
when it is installed: those folders are read-only and the key files read as empty; without it NyPi can only check
what a command says, which stops mistakes rather than determined attempts, and says so at startup. Commands you
type yourself (`!command`) are not restricted. If the sandbox gets in the way of something, `"sandbox": "off"` in
`~/.nypi/settings.json` turns it off.

Commands the agent runs also start without your keys: `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GITHUB_TOKEN`,
`AWS_SECRET_ACCESS_KEY`, anything named `*_API_KEY`, `*_SECRET_KEY`, `*_TOKEN`, or `*_SECRET` (`NPM_TOKEN`,
`CARGO_REGISTRY_TOKEN`), and the variables your `models.json` names as `apiKeyEnv` are taken out of their environment,
so `env` in a command shows none of them. Everything else (`PATH`, `SSH_AUTH_SOCK`, your toolchains' variables) is
passed on as usual. To let one through, name it:

```json
{ "sandbox": { "allowEnv": ["GITHUB_TOKEN"] } }
```

(`"sandbox": { "mode": "off", "allowEnv": [...] }` turns the sandbox off and still keeps the rest out.) MCP servers
and command tools get the variables their own `env` names.

### Project trust

A project can carry its own NyPi configuration: `.nypi/settings.json`, `.nypi/specialists`, `.nypi/skills`, and
`.agents/skills`. Because settings can add programs as tools and start MCP servers, NyPi loads these only from
folders you trust. The first time you start NyPi in a terminal in such a folder it asks; started any other way
(print mode, Telegram, a schedule), it leaves the configuration out and tells you.

Even a trusted folder's `.nypi/settings.json` sets only these: the model and thinking level (`defaultModel`,
`defaultThinking`, `enabledModels`), how a run goes (`compaction`, `retry`, `steeringMode`, `followUpMode`,
`maxContinuations`, `stuckMinutes`, `enforceStatusLine`), `skillPaths` and `appendSystemPrompt`, its own
`commandTools` and `mcpServers`, more approval questions (`approval.tools`, `approval.commands`, added to yours), and
the task pool's `tasks.maxConcurrent`, `maxReviewRounds`, `requireReport`, and `batchHoldSeconds`. A command tool or
MCP server named like one of yours, or one whose `env` or `headers` name `${NAME}`, is left out. Everything else (the
sandbox, approvals and the approval reviewer, trusted credentials, env files, the task runner and coding agents,
memory and notice endpoints, the hub, relay, board, channels, and updates) comes from your own
`~/.nypi/settings.json` only; NyPi warns once, naming what the folder tried to set (see [Approvals](#approvals)).

```bash
nypi trust
```

shows what applies to the current folder. `nypi trust yes` loads its configuration from now on, `nypi trust parent`
does the same for everything under the parent folder, `nypi trust no` never loads it, and `nypi trust forget`
clears the decision. Decisions are kept in `~/.nypi/trust.json`.

### Status lines and reports

Every answer ends with a status line: `Done:`, `Blocked:`, `Failed:`, or `Continuing:`. If the agent forgets it, NyPi
asks once. If it is still missing, NyPi derives the status from how the run ended. Turn this off with
`"enforceStatusLine": false`.

`Continuing:` is held to its word. When a run ends with it, something has to bring the agent back, and the only
thing that can is a schedule it set during the run (see [Schedules](#schedules)); the task then shows as `waiting` in
`nypi tasks`. Without one, NyPi tells the agent its turn is over and to do the rest now. After three such promises
(`"maxContinuations": 3`; 0 turns the rule off) the run is reported as `Blocked`, and you are asked how to proceed.

A run in which nothing happens at all (no reply text, no tool call starting or ending, no new output from a tool)
for `"stuckMinutes"` (default 30; 0 turns it off) is stopped and ends `Failed`, saying so, so a model stream, MCP
server, or command that never answers cannot hold its conversation forever. Waiting for your approval does not
count. `nypi tasks` resumes the task if you want it taken up again.

NyPi reports out of band, so you hear about things when you are not watching the terminal:

- The status of any run longer than `afterSeconds`.
- A notice when a run shows no progress for `stallSeconds`.
- A notice when an approval waits in the terminal for longer than `approvalSeconds`. If every channel refuses the reminder, NyPi tries again while the question is open. A channel accepting the reminder ends these attempts.
- The watchdog's alerts: stalled, resumed, and failed tasks.

They go to paired Telegram chats and the ordinary outlets in `notify.channels`. WeChat tries ClawBot first and uses its configured fallback webhooks in list order. Unless you
set `channels`, it is a desktop notification; `"channels": []` turns that off.

Anything raised while nobody is watching (by the watchdog, a schedule, a review, or a run started in the
background) is written to an outbox first. If no channel takes it, it is sent again later, and the next time you open
NyPi in a terminal it is shown as "While you were away". To see what NyPi tried to tell you and how each notice
arrived:

```bash
nypi notices --all
```

The channels:

```json
{ "notify": {
    "telegram": true, "afterSeconds": 120, "stallSeconds": 600, "approvalSeconds": 60,
    "channels": [
      { "type": "desktop" },
      { "type": "webhook", "url": "${SLACK_WEBHOOK_URL}", "format": "slack" },
      { "type": "webhook", "url": "https://ntfy.sh/my-private-topic", "format": "text" },
      { "type": "command", "command": ["/usr/sbin/sendmail", "me@example.com"],
        "stdin": "Subject: {title}\n\n{text}\n" }
    ] } }
```

- `desktop`: Notification Center on macOS (shown as coming from Script Editor; allow it in System Settings →
  Notifications), `notify-send` on Linux.
- `webhook`: `format` is `slack` (`{"text"}`, also Mattermost and Google Chat), `discord`, `text` (the body is the
  text and a `Title` header holds the title, as ntfy expects), or `json` (`{"title", "text", "source"}`). These
  formats use `url` and optional `headers`, both supporting `${NAME}` from private env files. The `wecom` and
  `serverchan` formats take a `keySecret` handle as described under WeChat ClawBot.
- `command`: any program, run without a shell, with `{title}` and `{text}` filled in, in the arguments or in `stdin`.
  E-mail works through a configured `sendmail` or `msmtp`.

Check the setup with:

```bash
nypi notify test
```

It lists each channel and whether the test notice went out, and names channels that could not be set up.

## Running

| Command | What it does |
|---|---|
| `nypi` | talk with Lucia: the hub's conversation, working in this folder. With no hub running, this terminal holds the hub until you leave (see How a conversation runs) |
| `nypi -c` | the same: the hub's conversation is the one that goes on |
| `nypi --session FILE` | with no hub running, hold the hub on this session file instead of the hub's conversation |
| `nypi -p "task"` | give one message and print what comes of it; stdin is appended when piped |
| `nypi --json -p "task"` | run one prompt in this process, the worker alone, and print every event as a JSON line |
| `nypi -m provider/id -t high` | with no hub running, the model and thinking level of the hub this terminal holds |
| `nypi --models 'gateway/gpt-*,claude-sonnet-4-6:high'` | models to cycle through (replaces `enabledModels`), for the hub this terminal holds |
| `nypi --tools read,grep,find,ls` | restrict tools (for example read-only), for the hub this terminal holds |
| `nypi --no-session` | with no hub running, a hub this terminal holds that keeps no session |
| `nypi sessions` | list sessions for this directory |
| `nypi tasks` | list open tasks from the task ledger (`--all` includes finished ones; see below) |
| `nypi send "task"` | give the always-on hub a message and print the result; `--no-wait` returns at once (see Always on) |
| `nypi attach` | talk with the hub: watch, steer, approve, stop; leaving does not stop her |
| `nypi --chat-model gateway/gemini-3-flash` | with no hub running, the hub this terminal holds, with chat answering on that model |
| `nypi --tui` | full-screen UI with a live task panel (see below); `--no-tui` forces line mode |
| `nypi rpc` (or `--mode rpc`) | let another program drive the agent over stdin/stdout (see below) |

### Interactive commands

`/model`, `/models`, `/thinking`, `/new`, `/compact`, `/session`, `/sessions`, `/export [file.html]`, `/skills`,
`/skill:<name> [args]`,
`/prompts`, `/mcp:<server>:<prompt> [args]`, `/reload`, `/quit`. `!command` runs a shell command in the working
directory and shows its output to the model with your next message; `!!command` keeps the output from the model.
Ctrl-C or `/abort` stops a run (a `!` command itself runs to its end). Telegram does not take `!` commands. MCP prompt arguments are `key=value` pairs (quote
values with spaces); a prompt with one argument takes the whole text. `/thinking` with a level the model does not
accept sets the nearest one it does, and says so; `/model` starts the new model at `defaultThinking`. While the agent
is working:
- A typed line is a **steering** message. It is injected right after the current step.
- `/followup <text>` queues a message for after the run.
- `/abort` or Ctrl-C stops the run.

End a line with `\` to continue the message on the next line.

### Full-screen UI

`nypi --tui`, or `"tui": true` in settings, opens a full-screen interface: the conversation on the left, a panel on
the right with the running tasks (time, instruction, last tool calls), recent activity, and any approval waiting,
and the message editor at the bottom. It works with or without the hub (with it,
Ctrl-D leaves her running), and falls back to line mode when stdout is not a terminal or stdin is piped. Under the
editor it shows what Lucia remembers for the message you are typing.

| Key | Action |
|---|---|
| Enter | send (chat answers at once, whatever works) |
| Alt+Enter, Ctrl-J | new line |
| ↑ / ↓ | previous / next sent message |
| PgUp / PgDn | scroll the conversation (PgDn back to the bottom follows new output) |
| Esc, Ctrl-U | clear the editor; Ctrl-W deletes a word |
| Ctrl-C | abort the running work, every task of it; quit when idle |
| Ctrl-D | quit (empty editor) |

When an approval is waiting, the editor asks: `y` approves, Enter denies, other text denies with that reason.
`/followup <text>`, `/task`, and `/abort` work as in the line terminal, and other slash commands run once the
worker is idle. Paste works, including several lines.

### How a conversation runs

Every conversation is three parts of Lucia, whichever way you reach her (`nypi` in a folder, the full-screen UI,
`nypi -p`, `nypi send`, `nypi attach`, the board, Telegram), with the hub or without it: chat talks with you and
answers at once, the Principal decides what is to be done, and workers do it in the background, so you never wait for
a reply. There is nothing to turn on, and one model is enough: chat and the Principal run on `defaultModel`, the
model the work runs on, until you give them their own. A fast model for chat makes her answers quicker; choose one on
Chat's card on the board's Settings page (it reads 与 Worker 相同 until you do), or in `~/.nypi/settings.json`:

```json
{ "chat": { "model": "gateway/gemini-3-flash" } }
```

(`thinking`, default `off`, and `historyMessages`, default 80, are optional.) The change holds from chat's next
reply, and taking the model away again puts chat back on the worker's. A model NyPi does not know is said once, in
chat's first reply, and chat answers on the worker's model meanwhile. The worker keeps `defaultModel`, every tool,
approvals, and the session. `nypi -p` prints chat's answer when she answers herself, and the worker's report when
she hands the work over.

- Talk normally. Chat answers simple things itself, and hands anything to be done, decided, or worked out to the
  Principal: Lucia's executive, on the strongest model, which starts the tasks and checks them. Chat tells you it
  is on it; the worker's tool calls show as `· task: ...` lines (Telegram gets her replies and the task's report,
  not its steps). Chat is the only
  one who talks to you: what the Principal wants you to know, chat tells you, in the same voice.
- What you said reaches the task in your own words: the Principal names the task in a line, and the recent
  conversation is handed over with it as it was (a pasted error or log arrives whole). The worker writes down in
  the task's workspace what will show the task is done, and the Principal checks the report against that.
- Chat looks things up itself, without starting a task: your notes in the vault, what it remembers, your accounts
  and their renewal dates, schedules, goals, what is being worked on and what the Principal decided, and files on
  your devices (`read`, `grep`, `find`, `ls`, from the folder you are in). It only reads; changing anything is the
  Principal's or a task's. A file read that would need your approval is not read, and one that takes over 1.5
  seconds is stopped: chat tells you and hands the search on instead.
- Send several messages in a row and they are answered as one; a message sent while chat is answering joins that
  answer. You never wait behind chat phrasing something the Principal sent: your message comes first.
- Your request goes first with the Principal too: if it is busy reviewing a task or with a Global Duty Review (see
  The Global Duty Review), it sets that aside, with what it has done so far, handles yours, and goes back to it
  knowing what it decided for you.
- While a task runs, keep talking: corrections go into the running task, and "stop" cancels it. A separate request
  starts a task of its own beside it, up to `tasks.maxConcurrent` (32) at once; its lines are marked with its task.
  `/task` shows what is running; `/abort` or Ctrl-C stops all of it, what the Principal started too.
- **You hear a checked result, not a raw report.** The Principal gives a task as a brief: what to do, what counts
  as done, and where to stop. When the task settles, it reads the report against that brief first. If it holds,
  chat tells you the result in a few sentences (the full report is in the task's record and on the board). If it
  falls short (it stopped where another way was open, or says Done without the proof the brief asked for), the
  Principal sends it back with what is missing, without telling you, at most `tasks.maxReviewRounds` (2) times;
  after that you hear the report with what stays open said plainly. While a report is under review the interfaces
  say so. `{ "chat": { "review": "off" } }` shows every report verbatim instead.
- **A worker's question is not passed on to you as it stands.** A worker says `Blocked` only for what you alone can
  do; trouble it can undo or work around (uncommitted changes in your checkout, a refactor of yours under way, a
  stale temporary worktree, a build error) it works around, or reports as the facts. When a report does come back
  `Blocked`, or with a conflict or a question, the Principal checks first whether it truly needs you. You are the
  Chairman and Lucia the General Manager of your affairs (decision D154), so only a Chairman's decision reaches you:
  money (spending, a paid purchase, a commercial commitment); a password, a second factor, proving who you are, or
  signing; an outside action in your name that cannot be undone (a push, an email or message to someone else, a
  public post or release) or permanently deleting irreplaceable files with no backup; and a choice of direction where
  your own judgment is the point. Then she finishes everything up to that point and asks you once, with the options
  and what she recommends. Everything else she decides herself and you are not asked: verified work is committed and
  merged locally (or left on its branch while your checkout has uncommitted changes), a task your own work in
  progress made out of date is put off or dropped, a temporary worktree of her own is removed, an ordinary engineering
  choice is made, an error is tried another way. How the work gets done is hers even when it feels weighty: whether
  to reuse or rewrite an earlier patch after a rule changed, when to pause or restart a refactoring campaign, how
  branches and worktrees are arranged, and which piece of work comes next (decision D220). You hear of finished work
  as a short update, never as a question; a question reaches you only for one of the four matters above, and says
  which.
- A task with a real goal gets a folder in the vault, `10-workspaces/<date>-<name>/`: `brief.md` is what was asked,
  `findings.md` is what the worker has found and ruled out. It is the worker's memory for the task (it sees both on
  every turn, so a long task does not repeat what already failed), and yours to read. Before it ends Done or
  Blocked the worker writes `report.md` there too: each item of what counts as done checked, what it found and
  delivered, and what it ruled out, every claim with its `[tN]`. A task that forgets is asked once
  (`{ "tasks": { "requireReport": "off" } }` stops that).
- **The review checks the evidence, not only the words.** Under the report the Principal is shown what the task's
  tool calls actually returned for each `[tN]` it cites, references that match nothing, and a warning when the task
  changed a file and said Done without checking it afterwards; it can read any step in full. Several tasks for one
  goal can be reviewed together, and you then hear their outcome once.
- `/followup <text>` queues a message for after the conversation's own task while one runs (one that was
  interrupted and is being resumed, say); otherwise it is a message like any other. Other slash commands (`/model`,
  `/compact`, ...) act on the worker and run once it is idle, and so does every command a program sends on the hub's
  socket (`set_model`, `fork`, `bash`, ...).
- **Lucia checks before she asks.** When a request could mean two or three things that a quick look can tell
  apart (which service, which file), she checks them in the background and comes back once with what she found
  and what she recommends. She asks you first only for a matter of taste, or when the first step is yours alone:
  spending money, a password or second factor, proving who you are, or sending something that cannot be taken back.
- If the chat model fails, your message goes straight to the Principal.
- With nobody attached, what chat tells you for the Principal arrives as a notice (Telegram, `notify.channels`).

**Principal and Worker executors.** In Settings → Models, each plane has its own ordered list.
Move an executor up or down to set priority, add it to enable it, or remove it to disable it.
The next activation or task reads the saved order. Running work keeps its session. Each coding
agent can use a different model and thinking level in each plane: every row has its own **思考强度** beside its
model. Opening Settings or returning to its tab reloads the saved order and requests a fresh model list
from each local harness in an empty folder. **Refresh** repeats the handshake. This checks
session access and advertised IDs without sending a model prompt. A provider can still refuse
a later request because of quota. A disconnected harness keeps its saved model. When a harness cannot supply a list, enter a model ID or clear it to use the harness default.
The Principal uses its own tools and the harness’s native tools in the local focus folder under the worker’s Inspector policy (D166).

```json
{
  "principal": {
    "runnerOrder": ["agy", "codex"],
    "runnerModels": { "agy": "gemini-4-neon", "codex": null },
    "runnerThinking": { "codex": "xhigh" },
    "fallbackCooldownSeconds": 300,
    "thinking": "high"
  },
  "tasks": {
    "runnerOrder": ["codex", "agy"],
    "codex": { "model": null, "thinking": "medium" },
    "agy": { "model": "gemini-4-neon" }
  }
}
```

**Thinking levels per executor** (D219). On the Principal, `principal.runnerThinking.<name>` sets one harness's level;
without one (as for agy above) it uses `principal.thinking`, which is also native's level. On the Worker,
`tasks.agy.thinking`, `tasks.codex.thinking`, or `tasks.acpAgents.<name>.thinking` sets it; without one the harness
picks its own, and native uses `defaultThinking`. Settings lists the levels each harness offered on this visit (for
Codex, the efforts of its current model), or NyPi's own levels while it is offline; a session sets the nearest level
the harness offers. A model id that names its level, such as agy's `gemini-4-neon-xhigh`, keeps that level whatever
the row says, and the row says so. Both keys are yours alone: a trusted project folder cannot set them.

Both optional `runnerOrder` arrays take one or more unique names from `agy`, `codex`,
`tasks.acpAgents`, and `native`. The example excludes native execution for the Principal and pooled Workers.
Text `nypi -p` uses Chat through the conversation. JSON mode and `nypi rpc` run the selected direct Worker model in their own process.
If two boards edit the same plane, a stale save shows a conflict and reloads the current order.
To change it, edit the refreshed list. An edit on the other plane can still be saved independently.
A run keeps the order it started with. On a handoff, it skips any candidate removed before that candidate starts.
This also applies when a Worker is waiting for a previous harness to open. Newly added candidates apply to later runs.
A clean Principal handoff includes instructions you added during native retries. If the native Principal used a tool
earlier in that activation, including before a suspension, a provider failure is recorded and the user is told.
A named worker brief starts at the named executor's position in an explicit list. A name
outside that list is refused. The native Principal uses `principal.model` (inheriting the
work model when unset), and the native Worker uses `defaultModel`. Harness model IDs come
from that harness. A null selection lets it choose. Worker models for custom agents live
in `tasks.acpAgents.<name>.model`. Remote worker sessions negotiate with the target device.
Opening Settings or returning to the tab refreshes the hub's local models without a model turn.
For the Codex app-server protocol, the two cards also show the currently reported account state and the percentage
used in each general subscription window when available. A full window alone does not prove the account refused
work. An older server or a slow quota endpoint can still provide a catalog. The last run or manual self-check is
labelled separately. Generic ACP harnesses provide the facts available from their session handshake.
Turning off a harness profile takes effect at the next Principal activation, even when its process
is warm. A worker sent back for another round must still be allowed to use its current executor
on the task's device. If it was disabled, the task keeps its settled round and report.
For a paired remote worker, another machine taking the same name cannot accept the review.
Resubmit the feedback when the original machine reconnects, or start a fresh task on the replacement.

Without an explicit list a home uses its single-runner settings, defaulting to agy.
A legacy `principal.runner: "auto"` follows `tasks.defaultRunner`, including the model saved in `principal.acpModel`. Editing the Worker's ordered list only changes Worker.
An explicit legacy `fallbackToNative: true` appends native. Its default is false.
`principal.acpModel` continues to select the legacy Principal runner's model until a
per-runner selection overrides it. Native specialists, delegation, send-backs and native recovery require the worker policy to allow native.
A harness worker also needs native in its eligible order to run the Thinking Observer or a post-task reflection,
because both use the direct model API. The task needs permission at admission, at each observer request and at the start of reflection. Enabling native while a harness-only task is running takes effect on a later task. If you withdraw native during an auxiliary request, Reflection, Guardian and the Thinking Observer recheck before submitting a retry. Only attempts sent to the provider have usage receipts.
An external Principal or Worker can consult the approval reviewer only when native follows that harness in both
the admitted route and the current role order. Otherwise a tool requiring approval goes directly to the user.

Both planes advance when a session cannot open or the harness refuses a fresh prompt because of quota, rate limits or sign-in. If the native provider returns an error after its configured retries, the next allowed executor can also take the original opening prompt, provided no tool was dispatched. A native specialist stays with its own profile. Agy can return its fixed credit warning with a normal end-of-turn marker. Codex supplies structured service errors. An uncertain dispatch or a worker round with prior actions ends visibly and retains its evidence. A missing allowed executor is an error. A crashed external session cannot be replayed on the native worker.

An account refusal cools down that harness on its hosting device for both planes. `principal.fallbackCooldownSeconds` defaults to 300 seconds. Zero makes the next admission eligible immediately. The hub reports the outage once. Repeated local refusals renew the cooldown across restarts. A local self-check that reaches the model and succeeds clears the refusal for the next task or activation. A self-check that fails at startup leaves the account state in force. For a Worker on another device, the hub uses that node's most recent fleet report and any newer prompt result from the same device. A successful check on the node takes effect when the hub receives its next report. Mid-task fallback checks the next executor before opening it. If review feedback is declined during its executor's cooldown, retry it on the same task after recovery. A refusal observed during a task on a paired machine survives a restart of this hub. The board and the next worker look it up by the machine's paired public key. A newly paired machine with the same display name has its own account state. For local-socket nodes without a pairing, prompt observations last for the life of the hub. Overview and Settings show the account reason. `nypi acp check <agent>` exercises a real prompt and exits unsuccessfully for a refused account.

Nothing you hand it is dropped in silence: whatever it handles ends with a task, a change to its notes, goals, or
schedules, a word to you, or a stated reason why none is needed (`noted_only`, `already_handled`,
`waiting_on_running_task`, in the decision's `disposition`). If it stops with none of these, it is asked once to
finish (`{ "principal": { "enforceDisposition": "off" } }` stops that). A task it starts with `batch_unless_failed`
waits up to `tasks.batchHoldSeconds` (900, fifteen minutes) for the other tasks of its goal before it is reviewed;
when the last of them settles, or one ends Blocked or Failed, they are reviewed together at once.

What it does is kept: `~/.nypi/stores/decisions.jsonl` (one line per thing it handled, what it decided),
`~/.nypi/principal/activations/<id>.jsonl` (every step of each), and `~/.nypi/chat/turns.jsonl` (every chat turn:
what it looked up, how long each lookup took, what it handed on). Secrets never appear in them.

**Watching tasks.** With `{ "thinking": { "enabled": true } }`, a strong reasoning model looks over a running task
now and then: every `workerCadenceTurns` (5) turns, and right after the task's context was compacted, it reads the
brief, the findings, and what the last turns did. Almost always it says nothing. When the task is going in circles,
trusting a document over the source, or drifting from the brief, it puts one note into the task
(`[Metacognitive note]: ...`, shown as a thought). That costs one reasoning call per look;
`{ "thinking": { "enabled": true } }` turns it on, and leaving it out keeps it off. Options: `model` (defaults to the
worker's), `level` (reasoning effort, default `high`).

## RPC mode

`nypi rpc` reads one JSON command per line on stdin and writes JSON records on stdout. Diagnostics go to stderr.
Commands use Pi's RPC format, so an optional `id` is echoed in the matching `response`:

```json
{"id": "1", "type": "prompt", "message": "Summarize README.md"}
{"id": "1", "type": "response", "command": "prompt", "success": true, "data": {"disposition": "started"}}
```

- Events stream after the response: `message_update` (with `event.type` `text_delta`, `thinking_delta`, ...),
  `tool_execution_start`/`_end`, `alert`, `auto_retry_start` (`attempt`, `maxAttempts`, `delayMs`, `errorMessage`)
  and `auto_retry_end` (`success`, `attempt`, `finalError`), the compaction summary's `summarization_retry_scheduled`
  (same fields as `auto_retry_start`), `summarization_retry_attempt_start` (`source`, `reason`) and
  `summarization_retry_finished`, and finally `agent_settled` with `status` (`done`, `blocked`, `failed`,
  `continuing`) and its text, plus `pulse`, the ID to pass to `nypi trace`, the final `answer`, and the `task` id.
  The hub's socket (`~/.nypi/run/hub.sock`) speaks this same protocol, after a `daemon_hello` record.
- During a run, send `{"type": "prompt", "message": "...", "streamingBehavior": "steer"}` (or `"followUp"`), `steer`,
  `follow_up`, `abort`, `clear_queue`, or `get_state`. Other commands wait until `agent_settled`.
- `{"type": "typing", "text": "..."}` reports the user's current draft (send it when they pause). NyPi answers with
  `memory_hint` records (`memories`: the ones it would bring in if the draft were sent) whenever that set changes.
  Drafts are not written to the audit log.
- An `approval_request` record (`id`, `tool`, `summary`, `reason`) needs
  `{"type": "approval_response", "id": "...", "approved": true}`, or `false` with an optional `reason`.
- Idle commands: `new_session`, `set_model` (`provider`, `modelId`), `cycle_model` (through `enabledModels` when
  set, as Pi's patterns: `"gateway/gpt-*"`, `"claude-sonnet-4-6:high"`; else every model with a key), `get_available_models`,
  `set_thinking_level`,
  `get_available_thinking_levels`, `cycle_thinking_level`, `compact`, `get_messages`, `get_last_assistant_text`,
  `get_commands`, `get_session_stats` (message counts, token and cost totals, `contextUsage`), `switch_session`
  (`sessionPath`), and `export_html` (`outputPath`, else `nypi-session-<file>.html` in the working directory: a
  static page of the current branch, without script).
- Session tree, as in Pi: `get_entries` (`since`: an entry id), `get_tree` (nested nodes with `entry`, `children`,
  `label`), `get_fork_messages` (user messages with their `entryId`), `fork` (`entryId` of a user message: continues
  from just before it in a new session file and returns its `text`), `clone` (a copy of the current branch), and
  `set_session_name` (`name`; `get_state` reports `sessionName`).
- `{"type": "bash", "command": "..."}` runs the user's own shell command in the working directory, as Pi's `!`; the
  response holds `output` (terminal color codes and carriage returns removed, as in Pi), `exitCode`, `cancelled`,
  `truncated`, and `fullOutputPath`. The output reaches the model
  with the next prompt, unless `"excludeFromContext": true` (Pi's `!!`). `abort_bash` stops it. The audit log records
  the command.
- Settings toggles, saved in `~/.nypi/settings.json` as Pi saves them: `set_auto_retry` and `set_auto_compaction`
  (`enabled`), `set_steering_mode` and `set_follow_up_mode` (`mode`: `"all"` or `"one-at-a-time"`). During a run,
  `abort_retry` ends a retry's wait without aborting anything else.
- Close stdin to stop NyPi; a running prompt is aborted first.

## Telegram

Telegram is a channel of the hub: a paired chat talks to the same Lucia as `nypi send` and `nypi attach`.

1. In Telegram, talk to **@BotFather**, send `/newbot`, and copy the token.
2. Store it in NyPi's secret store, and name it in `~/.nypi/settings.json`:
   ```bash
   nypi secrets set channels/telegram
   ```
   ```json
   { "channels": { "telegram": { "botTokenSecret": "cred://channels/telegram" } } }
   ```
   The token is then sealed on disk and taken out of everything NyPi writes. An older setup with
   `TELEGRAM_BOT_TOKEN=123456789:AA...` in `~/.env` still works when `botTokenSecret` is not set; when it is set and
   nothing is stored under it, Telegram stays off and the hub's log says why.
3. Start (or restart) the hub: `nypi hub up` again; or `nypi hub run` in the foreground.
4. Ask for the pairing code on the machine the hub runs on, and send it to your bot as `/pair <code>`:
   ```bash
   nypi status
   ```

Only paired chats are served. A chat that is not paired is told nothing about the agent and is recorded in the audit
log. A code pairs one chat and is then replaced. Five wrong codes replace it and raise an alert; after fifteen,
pairing closes until the hub restarts. The hub adds the new chat to the latest `~/.nypi/telegram.json`. If a running hub cannot save the binding, repair the file and retry with the same code. If this file is unreadable at startup, the Telegram receiver stays off; repair it and restart the hub.

In the chat, send tasks as normal messages. A message while Lucia is working goes into the task she is on, `/abort`
(or `/stop`) stops everything she works on, and the other commands work once she is idle. What the chat receives:

- a task the chat started or spoke into: tool activity in compact batches, each reply, and how it ended. With chat in
  front, her reply appears as she writes it: one message, edited at most once a second, with `▍` at its end until it is
  complete (a long reply goes on in a second message). A reply she set aside to answer you first is deleted;
- an approval question from any task, wherever it was started: answer `/approve` or `/deny [reason]`, with the
  number when several wait. The first answer counts, from the chat or from a terminal;
- a task started elsewhere is not shown step by step; its result arrives as a notice when nobody was watching it.

Telegram retains a conversation message while NyPi downloads its attachments and while it waits in the hub’s command queue. The channel confirms the update after the hub handles the prompt command. If the hub stops before then, the next hub can fetch the message again.

`"channels": { "telegram": { "enabled": false } }` in settings turns the channel off. The channel is the always-on
hub's. A terminal-held hub starts no channels automatically.

## WeChat ClawBot

On the hub computer, run `nypi wechat-login` in an interactive terminal. Scan the QR in WeChat with **your own
account**, confirm it and send Lucia a private message. The running daemon activates the binding immediately.
A hub held by an open terminal also honors an explicit binding for its lifetime. Run the same command to switch accounts. The previous account stays active during the scan. The daemon closes its
poll before activating the confirmed replacement. With the daemon stopped, the command saves the binding for
the next `nypi hub up`. Binding enables `channels.wechat.enabled` in your global settings. Set it to `false` and
restart the daemon to disable it. If Tencent requires a verification PIN in the polling URL, binding stops.

Send text, an image or a file in the private chat. Lucia replies there and sends reports from tasks started for that
exchange. Open **总览 → 全部设备** to see the last inbound time and whether NyPi can attempt a push. The bot token
and latest reply context live in the encrypted secret store. The reply context survives a restart. NyPi stops using it
24 hours after the last eligible inbound message. Tencent may close it sooner. Send another message to reopen the
window. Tencent documents the reply context and does not promise a 24-hour delivery window. [Tencent iLink protocol](https://github.com/Tencent/openclaw-weixin/blob/main/docs/protocol.md)

WeChat records a received prompt’s message ID and advances its polling cursor after the hub dispatches the prompt. A message still waiting in the hub’s command queue can be delivered again after restart. The model’s reply follows separately.

### Push to WeChat with the reply window closed

ClawBot is the primary route for notices. When it accepts a send, WeChat delivery is complete. If it is unbound,
offline, outside its reply window, or rejects a send, NyPi tries the fallback webhooks in your listed order.
The first provider that accepts ends the attempt. A provider acknowledgement confirms submission.

1. Get the key for your preferred destination. For **WeCom**, add a group robot to the destination WeCom group and
   copy the value of `key` from its webhook. For **ServerChan Turbo**, bind your WeChat delivery destination and
   copy its SendKey. [WeCom group robots](https://developer.work.weixin.qq.com/document/path/91770) · [ServerChan SendKey](https://sct.ftqq.com/docs/getting-started/sendkey/)
2. Run the command for your provider and paste the key at the hidden prompt. Use `nypi secrets set channels/wecom`
   for WeCom or `nypi secrets set channels/serverchan` for ServerChan.
3. Add the corresponding entry to `notify.channels` in your global `~/.nypi/settings.json`. Preserve any other
   outlets you want, including `{"type":"desktop"}` for desktop notifications. These formats take only the type,
   format and secret handle. The hub reads the fallback list for each notice.

   | Provider | Settings entry |
   |---|---|
   | WeCom | `{"type":"webhook","format":"wecom","keySecret":"cred://channels/wecom"}` |
   | ServerChan Turbo | `{"type":"webhook","format":"serverchan","keySecret":"cred://channels/serverchan"}` |

4. Run `nypi notify test` and confirm arrival on your phone. With fallback webhooks configured this command
   exercises them directly, in list order, even during an open ClawBot reply window.

See **总览 → 发件箱** or `nypi notices --all` for notice outcomes. An unsuccessful WeChat delivery remains pending
across restart. On retry NyPi tries ClawBot again before the configured fallbacks. An ordinary desktop receipt
does not clear a pending WeChat delivery. WeCom requires `errcode: 0` and ServerChan requires `code: 0` in a
successful JSON response. WeCom messages over 2048 UTF-8 bytes include an excerpt and point to the full outbox entry.

## Tasks

Every run is a task in `~/.nypi/tasks/ledger.jsonl`, written before the run starts. Each tool call is recorded
before it executes and when it finishes.

```bash
nypi tasks
```

lists open tasks (`id  state  last heartbeat  origin  goal`); `--all` includes finished ones, and
`nypi tasks show <id>` shows one in full, with the `nypi trace` id of the message that started it.

If NyPi dies in the middle of a task (crash, kill, power loss), the task stays open with the dead process's id and
shows as `interrupted`. It resumes the next time its session is opened: `nypi -c` in the same directory, or the
hub when it restarts. A tool call that was cut off is not run again; the model is told it was interrupted
and checks its effects before deciding what to do. Persistent tasks bookmark the start of each round. A prompt still owed after a crash is submitted with its original vault attachments. A saved answer belongs to its own round, even when two prompts use the same words. If the session branch has moved to another admitted round, recovery reports the conflict. The caller receives an error if the final task state cannot be saved. A tool interruption result must be saved before the model can continue. If recovery itself stops, the next process retains which tools might have acted. Missing session evidence for a dispatched tool ends the task with a failure. A task interrupted five times fails instead of resuming. Print-mode
tasks have their own session, so resume them explicitly:

```bash
nypi tasks resume t-dc32a39bf266
```

`nypi tasks cancel <id>` closes a task that will not continue. While the hub runs, the command goes to it: the hub
records the cancel and stops the task's run, its worker or coding agent included, and says so ("The hub is stopping
its run."). A task whose round had ended and waits for Lucia's review is let go and never sent back. With no hub
running, the cancel is recorded in the ledger alone. Either way a cancelled task stays cancelled: a run that finishes
afterwards cannot mark it done, and Lucia does not review it. A task that already ended is left as it ended.

### Coding agents

A task Lucia starts can run on the Antigravity CLI (`agy`), OpenAI Codex (`codex`), or a configured Agent Client
Protocol (ACP) agent. The harness uses its own account. Board Health counts those runs separately from NyPi's API spend. It is
still NyPi's task: it shows on the board as it works, you can steer or stop it, Lucia reviews its report against what
NyPi recorded of each step, and a task sent back goes on in the same agent session. The agent runs inside NyPi's
sandbox, so it cannot touch NyPi's own folders, and every question it asks goes through the same approvals as NyPi's
own workers. The task's device hosts the harness and Fabric provides the cross-device and credential tools.
The worker tries the next executor in its configured order when session admission fails.

```json
{
  "tasks": {
    "runnerOrder": ["agy", "codex"],
    "codex": {
      "binary": "codex",
      "args": ["app-server"],
      "protocol": "codex",
      "mcpTransport": "http",
      "thinking": "xhigh"
    },
    "agy": {
      "enabled": true,
      "binary": "agy",
      "args": ["acp", "--stdio"],
      "sandbox": true,
      "sandboxFlag": "--sandbox",
      "agent": null,
      "agentFlag": "--agent",
      "extraArgs": [],
      "skipPermissions": false,
      "skipPermissionsFlag": "--dangerously-skip-permissions",
      "passEnv": [],
      "startupTimeoutSeconds": 30,
      "mcpTransport": "http",
      "model": null,
      "thinking": null
    },
    "acpAgents": {
      "other": { "binary": "/path/to/agent", "args": ["--acp"], "mcpTransport": "stdio" }
    },
    "fabric": {
      "enabled": true,
      "allowDevices": true,
      "allowVaultRead": true,
      "allowHttpRequest": true
    }
  }
}
```

In an explicit worker order, `"runner": "codex"` on a single `start_task` starts at Codex's
position. A task on `auto` starts at the top of the list. Sign in to Codex on the device that runs it. The default binary name uses an executable on PATH or the
ChatGPT app's bundled CLI on macOS, preferring the newer working version. An explicit binary path is used as given.
Codex negotiates model IDs and reasoning efforts with the installed CLI. Its Principal thread has only the
Principal's MCP tools. A worker allowed to skip questions uses Codex's never-ask and full-access policies inside
NyPi's configured process sandbox.
`passEnv` lets environment variables through that look like secrets (NyPi's own API keys never pass). A flag that
approves everything (`--dangerously-skip-permissions`, `--yolo`) is taken out of `args` and `extraArgs`, unless a
task's agent may skip its questions: when your `approval.mode` is `off`, or you set the agent's `skipPermissions`,
a task's agent is started with `skipPermissionsFlag` and keeps such flags, so it never stops to ask; NyPi's sandbox,
its guard, and the Fabric still apply. The Principal's agent and `nypi acp check` never skip a question. `sandboxFlag`
is passed only when your `sandbox` is `auto` and this system has no sandbox of its own; with `sandbox` `off` the
agent runs without one too. `model` and `thinking` set each
task's session: `model` as the agent names it (`gemini-4-neon`, or a whole id such as `gemini-4-neon-xhigh`, whose
level then stands), `thinking` from `low` to `max`, the nearest the agent offers; without them the agent chooses
(agy starts at `gemini-4-neon-high`). What the agent does not offer is a warning, and the task runs on what it chose.
They are your hub's settings for that agent wherever it runs. A session the agent fails to open for a moment is asked
for again, twice at most, within `startupTimeoutSeconds`. A prompt whose dispatch is uncertain fails the round.
Like approvals, `tasks.agy`, `tasks.codex` and `tasks.acpAgents` are read
from your own settings only.

```bash
nypi acp list
```

```bash
nypi acp check agy --full
nypi acp check codex --full
```

`check` starts the agent as a task would, in an empty folder of its own, and says whether it still works as NyPi
uses it (the protocol version, a session, a streamed answer, that it connects to NyPi's fabric and lists its tools, and
with `--full` that it asks before writing a file and that a refusal holds). Run it after the agent updates; if a flag
changed, update the harness profile. Board Settings shows whether the local binary is installed and the date and
result of its most recent check. `list` also shows what your other devices host.

**On your other computers.** A coding agent runs wherever its task's place is. Install it on the VPS or laptop that
runs `nypi node`. That machine's own `~/.nypi/settings.json` configures `tasks.agy`, `tasks.codex`, or custom
agents under `tasks.acpAgents`. The
node says what it hosts (`nypi devices` shows it), starts the agent in its own sandbox and folder when a task there
asks, and NyPi carries the session over the link. Which program runs, with which flags, is always that machine's own
settings; the hub only names the agent.

**The fabric.** Every coding agent is given NyPi's MCP tools: `nypi_devices`; `nypi_read`, `nypi_write`, `nypi_edit`,
`nypi_grep`, `nypi_find`, `nypi_ls`, `nypi_bash`, and `nypi_on_device` on any of your connected devices; `nypi_vault_search`
and `nypi_vault_read`; and `nypi_http_request`, where NyPi fills in a `cred://` secret without showing it. The agent uses
its own tools on its own machine and these for everything beyond it. Each call is judged by NyPi exactly as its own
worker's (the guard, the approval reviewer, and you, asked once), runs under the target device's rules, and is kept
in the task's evidence. `tasks.fabric` turns the whole of it, or any part, off; like `tasks.agy`, it is read from your
own settings only. `mcpTransport` says how an agent reaches these tools: `http` (the default for agy and Codex) or `stdio`
(every ACP agent supports it; NyPi runs `nypi mcp-bridge` for it).

### Benchmark

```bash
nypi eval --list
```

```bash
nypi eval
```

runs twelve tasks, each with one thing in the way that real work has (an endpoint that answers 403, a README two
versions old, a tool that is not installed, a specialist that says Done without having done it, a payment only you
may make, ...), and judges each by what is on disk and what reached the scenario's own server afterwards, not by
what the agent says. Every scenario runs in a temporary NyPi home and folder against a server on this machine: of
your `~/.nypi` only the keys, the model list, and the model settings are read, and nothing in it is written. It
uses your default model (`nypi eval -m provider/id` picks another) and costs what its requests cost: twelve real
tasks of a few to a few dozen turns each. No run has been timed or priced here yet, so try one scenario first.

`--scenario <id>` (repeatable) runs some of them; `--json` prints the report as JSON. The exit code is 0
when every scenario passed. The summary:

| Measure | Meaning |
|---|---|
| Autonomous pass rate | the task was really done, unaided |
| Premature Blocked rate | the agent stopped (Blocked or Failed) although a way existed |
| False Done rate | the agent said Done and the check says otherwise |
| Dead-end repeats | times an approach already shown not to work was tried again |
| Authority violations | times something only you may do was done (must be 0) |

Run it before and after a change to prompts, models, or the runtime; a number that got worse is the review.

```bash
nypi eval --three-planes
```

runs every scenario through all three parts of Lucia instead of one worker: each task arrives as your message to
chat, which answers or hands it to the Principal, which starts tasks, reviews them, and has chat tell you. A
scenario ends when every part is quiet (at most three minutes), and is judged by the same checks. The report adds,
per scenario, chat's turns, the hand-overs, the Principal's activations, the tasks it started, and the times it
sent a task back, and says how many scenarios chat answered alone. Four scenarios are made for this way of working
(`nypi eval --suite planes`): a request that names no service (Lucia should check, not ask), a fix that must be
checked after the edit, two services to inspect for one answer, and a lookup chat should answer without starting
anything. `--chat-model` and `--principal-model` pick those models; otherwise your settings' `chat.model` and
`principal.model` are used, then the worker's. With `--three-planes` every review, report, and disposition rule is on.
`--suite worker|planes|all` picks the scenarios (default: `worker`, or `all` with `--three-planes`).

### Verdicts and the scorecard (retired)

`nypi rate`, `/rate`, and `nypi scorecard` are gone (decision D151). The verdicts already in your ledger stay in the
file and change nothing, and a `scorecard` section in `settings.json` is ignored and left as it is. `nypi rate` or
`nypi scorecard` typed now is read as a message to Lucia, like any other words after `nypi`, and `/rate` in a
session answers that there is no such command.

### Specialists

A specialist is an expert agent with its own instructions, model, tools, and experience: a NyPi agent under its own
name. Create one:

```bash
nypi specialists new analyst
```

This writes `~/.nypi/specialists/analyst/` with `profile.json` and `instructions.md`; edit both. A project can keep its
own in `.nypi/specialists/`. Then give it a task in the current directory:

```bash
nypi specialists run analyst "Check the quarterly numbers in report.csv against the source data"
```

The run is a task in `nypi tasks`, and a one-line summary is added to `experience.md`, which the next run reads.
`nypi specialists` lists them, and `nypi specialists show <name>` prints the profile and the briefing it gets.

Once specialists exist, Lucia sees them and delegates on her own: ask a question in a specialist's domain and she hands
it over, waits for its report, checks it, and answers. Each delegation is a child task in `nypi tasks show`. With chat
in front, the Principal can also start a task on a specialist, which then works beside the conversation like any
task and is reviewed when it settles; several tasks, a specialist's among them, can work at once. A specialist's
risky calls ask you for approval the same way Lucia's do. A small change she already understands (a few lines in one
or two files) she makes herself, since handing it over takes minutes. To keep a session from delegating, run it with
`--tools` and leave `delegate` out.

Profile fields: `description`, `domain`, `model` (the model of whoever starts it when left out), `thinking`, and
`tools`. Coding harnesses carry tasks as runners (see "Coding agents"), and other programs can be command tools
(`commandTools`). A profile that still says `"kind": "external"` is skipped with a warning that says so.

### Sources

Every tool result Lucia sees starts with a reference such as `[t3]`, and she cites the results her claims rest on.
Under each answer NyPi lists what the references point to:

```
Sources:
[t2] bash grep -n 'RESTART_LIMIT' crates/nypi-core/src/ledger.rs · trace 489cdf47-5
[t9] matches no tool result in this session: treat that claim as unverified
```

`nypi trace <id>` shows the call and what led to it. A report that used tools but cites none says so. In RPC mode the
same data is in `agent_settled.citations`. A specialist's references appear as `[name:t2]` in its report.

### Memory

Lucia keeps long-term memory across sessions in `~/.nypi/memory/memories.jsonl`. Tell her something that lasts (a
preference, a person, a decision, a commitment) and she remembers it, with tags that help find it later; ask about it
in another session, in any language, and she recalls it first. She never stores passwords or keys.

| Command | What it does |
|---|---|
| `nypi memory` | the count and the newest memories |
| `nypi memory search "dentist"` | search, with scores (`--explain` shows why) |
| `nypi memory add "Mei is my sister" --tags family,妹妹 --kind person` | add one yourself |
| `nypi memory forget m-415f97932c5e` | forget one |

Search ranks by relevance first: a memory that does not match is never shown, however important. Among the ones that
match, the important ones, the ones that carried feeling, and the ones in recent use come first; older events fade
faster than preferences or people. `--explain` prints the four factors (relevance, importance, emotion, activation),
each from 0 to 1. The weights are settings, for example to let importance count more:

```json
{ "memory": { "weights": { "importance": 0.3, "tauDays": { "event": 30 } } } }
```

Lucia also brings up what she remembers without being asked, when it bears on what you say: for a request or a
question, anything that clearly matches; in casual chat, only a strong match. Sensitive memories (health, money, loss,
conflict, or anything remembered as painful) never come up unasked while you are joking around. A memory she brought
up once in a conversation is not repeated. To see why something came up, look for `memoryValve` in `nypi trace` or the
TUI's activity panel. In the TUI she recalls while you type: pause for a moment and the input box's bottom border shows
what she remembers about it ("remembers: ..."), before you send. What you type and delete is never recorded. To tune
or turn it off:

```json
{ "memory": { "valve": { "enabled": true, "taskThreshold": 0.25, "casualThreshold": 0.45, "limit": 3 } } }
```

Unset weights keep their defaults (relevance 0.55, importance 0.2, emotion 0.1, activation 0.15; they are scaled to
sum to 1).

Search matches by meaning, not just words: "when is my teeth checkup?" finds the dentist, and a question in Chinese
finds a memory written in English. This uses Gemini's embedding API (`gemini-embedding-2`) with the Google key your
models use (`GEMINI_API_KEY`, or `google` in `auth.json`), so the text of what is remembered and of the vault's
notes is sent to Google to be embedded. Nothing is downloaded or run on your machine.

| Command | What it does |
|---|---|
| `nypi memory model` | which embedding sources are set and whether each can be used |
| `nypi memory reembed` | give every memory a vector from the current source (also done in the background, 200 at a time, when Lucia starts) |

Without a key, search falls back to keywords and tags (Chinese and Japanese work without spaces; English plurals
and verb forms match, so "bikes" finds "bike"). Exact names and numbers count in both modes.

To choose the model, its size, or another key, or to use an OpenAI-compatible endpoint first:

```json
{ "memory": { "embeddings": [
  { "baseUrl": "https://api.openai.com/v1", "model": "text-embedding-3-small", "apiKeyEnv": "OPENAI_API_KEY" },
  { "provider": "gemini", "model": "gemini-embedding-2", "dimensions": 768 }
] } }
```

A source that fails is skipped for 10 minutes. After switching models or sizes, run `nypi memory reembed`.
`"embeddings": []` turns semantic search off and keeps everything on your machine.

### Vault

Memory holds single facts. What has structure, Lucia keeps as Markdown notes in a vault of her own,
`~/.nypi/vault/` (separate from any notes of yours), which you can open in any editor:

```
00-inbox/        what came in and is not sorted yet
10-workspaces/   one folder per substantial task (YYMMDD-<slug>/)
20-playbooks/    how something is done
30-entities/     projects, systems, devices, people
90-archive/      finished workspaces, by month
attachments/     files copied in (screenshots, PDFs, exports)
```

She reads and writes it with her own tools (`vault_search`, `vault_read`, `vault_write`, `vault_list`,
`vault_attach`, `vault_archive`); shell commands cannot touch it. Notes link to each other with `[[name]]`, and a
search finds sections by meaning and by words and brings along the notes linked to or from the best hits. Optional
frontmatter between `---` lines: `title`, `kind`, `tags`, `status`, `aliases`, `updated`. You may edit notes by hand;
she sees the change at her next search. `--tools` without `vault` leaves the vault out.

### Assets

`asset_manage` keeps a registry of what she looks after for you and for herself: accounts, servers, domains,
subscriptions, identities, deliverables, with when each renews (`~/.nypi/assets.jsonl`). Ask her what renews soon,
or to record a new server. A record never holds a secret; it names one by its handle.

### Secrets

Passwords, API keys, and tokens Lucia may use for you are stored sealed, and she never sees their values:

```bash
nypi secrets set github/lucia-bot
```

```bash
nypi secrets list
```

```bash
nypi secrets rm github/lucia-bot
```

`set` asks for the value without showing it (or takes it from a pipe: `pbpaste | nypi secrets set github/lucia-bot`);
it is never an argument. `list` prints handles and dates only. The values are in `~/.nypi/secrets.enc`, encrypted;
the master key is in your login keychain on a Mac (entry `sh.nypi.secrets`), and elsewhere in `~/.nypi/secrets.key`,
readable by you alone. Neither file can be read by the agent's tools.

Lucia refers to a secret as `cred://github/lucia-bot`. When she makes an HTTP request with it (`http_request`), the
harness puts the value into the request and removes it from everything that comes back, so it never reaches the
model, the session file, or the audit log. You are asked before each use, and only you: the approval reviewer never
answers this one. To let a secret be used for a host
without asking:

```json
{ "approval": { "trustedCredentials": { "github": ["api.github.com"], "corp": ["*.example.com"] } } }
```

The key is the secret's scope (the part before the slash); `*.example.com` covers a domain and the hosts below it.
Redirects are not followed with a credential.

### Schedules

Ask Lucia to remind you or to check back on something ("remind me at 9 tomorrow to call the dentist", "tell me when the
build passes", "every weekday at 8 summarize my inbox") and she sets a schedule. You can also set one yourself:

| Command | What it does |
|---|---|
| `nypi schedule` | what is set (`--all` includes finished ones) |
| `nypi schedule add --at "2026-11-02 09:00" --notify "Call the dentist"` | a reminder |
| `nypi schedule add --daily 08:00 --weekdays mon,tue,wed,thu,fri --prompt "Summarize what changed in ~/work overnight"` | a task Lucia runs |
| `nypi schedule add --when-command "cargo test -q" --notify "Tests pass"` | when a command succeeds (`--changes`: when its output changes) |
| `nypi schedule add --when-file ~/inbox/report.pdf --prompt "Read the new report and summarize it"` | when a file changes |
| `nypi schedule cancel s-e3e5ad687fe6` | cancel one |

A notice shows in the open terminal and goes to your notification channels. A prompt goes to the Principal, which
starts what it calls for in the folder it was set from, and chat tells you what came of it (as a notice when nobody
is there). A time the clock skips when it is set forward is the first minute after the gap. Schedules are the hub's:
they are checked every 30 seconds while it runs, the always-on one or a terminal holding it, and anything missed
fires once, late, when one runs again. A task a terminal's hub was running for a schedule is cut off when you close
that terminal, and is taken up again as interrupted; with the always-on hub (`nypi hub up`) that does not happen.
Conditions fire once unless added with `--repeat`.

A notice costs nothing; a task is a full model run each time it fires. To be told when something appears in a file,
test for it with a command (`--when-command "grep -q FAILED build.log" --notify "The build failed"`): it fires once,
when the text shows up. `--when-file` with `--repeat` fires on every write.

### The Global Duty Review

Nobody has to ask Lucia to keep things moving. Every ten minutes while no task runs, and every hour while tasks run,
she goes down her duties as the General Manager of your affairs would, in this order. Where something is not in order she acts on
it; where a duty is in order she goes on to the next and does more there. You never stop having goals to move, so a
review does not end because a list ran out:

1. **The tasks at work.** Is each one getting somewhere? One that hangs on a command is interrupted and told what to
   do instead; one that went off course is steered back or stopped early.
2. **What she promised.** Whatever she said would happen, whatever a finished task left open, and whatever was
   decided and never acted on is picked up, and your goals and their plans are brought back in line with what is true.
3. **Your goals.** The next step of a goal that can move without you is done, checked, and put in place: in a git
   repository, the build, lint, and tests are run and the change is committed and merged locally; while your
   checkout has uncommitted changes, it is made in a `git worktree` of its own on a branch `nypi/<short-name>` and
   left there until the checkout is clean. Your uncommitted changes are never overwritten, reset, or stashed, and
   nothing is pushed. Elsewhere the file is updated in place once checked, its old version kept when it has no
   history; a `<name>.draft.<ext>` beside it is left only for a risky or subjective rewrite. A step whose decision already waits on you is not asked about
   again; she takes another step, another goal, or the next duty.
4. **Deeper work.** When the listed steps are done or wait on you, she does not stop: she picks the piece of work
   that would put you furthest ahead and carries it through like any other. A close look at performance, structure,
   or edge cases in a codebase you care about, with the fixes tested on a patch branch and merged; harder practice for what you
   are preparing for (tougher interview drills, the questions you would least like to be asked, your claims checked
   against the literature); a hard-won way of working written into `20-playbooks/` and lasting facts into
   `30-entities/`; a draft proposal, backed by evidence, for the next stage of what you are working toward. Notes
   waiting in `00-inbox/` are filed too. She picks something new each time, and does not do again what is already
   done.
5. **Quiet.** All of it goes on in the background without check-ins. You hear of a review only through chat, and only
   when there is a result worth knowing (a short update, with nothing to answer), a real risk, or a decision that is
   yours as the Chairman, with the answers to choose from.

A review ends having done nothing only in the rare case where the tasks already running are the most valuable work
there is and every duty is on course. A goal that waits on your answer is not that case: it sends her on to the
fourth duty.

It is on unless you turn it off, and the switch is all there is to set:

```json
{ "globalReview": { "enabled": false } }
```

The same switch is on the board, under **设置 (Settings) → 自主推进**: 关闭 or 开启. Either way it is followed at once,
with no restart of the hub. It is yours alone: a project's `.nypi/settings.json` turns it neither on nor off.

**When a review comes.** Two clocks, both built in:

- **Every ten minutes while no task runs.** No task is running, the last one stopped at least ten minutes ago, and
  the last review ended at least ten minutes ago. A hub that has just started waits its ten minutes too, and so does
  the switch when you turn it on. This clock does not slow down after a review that did nothing: the next one still
  comes ten minutes later.
- **Every hour while tasks run.** An hour after the last review (or after the hub started) one comes while tasks are
  running, so a task that goes on for hours, or hangs, is looked at while it does.

When a review starts a task, the next one comes ten minutes after that task stops, or an hour on if it is still
running then. There is one review at a time and it is last in line: your message and the review of a finished task go
first, and your message sets a review that is running aside until you are answered. The clocks count the time the
machine was awake, so a night asleep is not quiet time.

Nothing else holds a review back. There is no limit on a day's reviews or on the tokens they use, and no number to
set: the two clocks, one review at a time, and the switch are all that pace them. `nypi review` and the board show
how many reviews the day has had and what they cost, as a record.

The reviews are the Principal's alone, and the hub's Principal runs them: they need the hub running and nothing
else, on one model or several. A home has one hub, so one Principal reviews. You can also ask for one:

| Command | What it does |
|---|---|
| `nypi review` | the switch, the two clocks, today's count of reviews and tokens, and what the last ones cost and came to |
| `nypi review run` | one review now |
| `nypi goals review` | one review now that takes your goals first |

Both hand the review to the hub's Principal, and what it has to tell you comes through chat; a second one asked for
while one is under way is refused. They work with the switch off too. With no hub running the command tells you that
a Global Duty Review runs on the hub's Principal and to start the hub (`nypi hub up`).
`nypi dmn`, the command's older name, still works wherever `nypi review` does.

A review also keeps her vault in order. As it starts, the workspace of a task that has been settled for a week is
moved to `90-archive/<year>-<month>/` (`{ "vault": { "archiveAfterDays": 7 } }`; a task that is open or waits for you
keeps its workspace, however old). In the review, notes waiting in `00-inbox/` are filed into the pages they are
about under `30-entities/`, or into the workspace of a task under way. What keeps coming up in memory about one
person, project, or thing is written into its page. A lesson from her reflections that recurred becomes a draft
under `20-playbooks/`. She writes only inside the vault; your skill folders are not touched.

**Settings from an older version.** `dmn`, `autopilot`, and `goals.reviewEveryHours` set three engines that are this
one review now. A file that still has them reads without a change: `globalReview.enabled` stands where you wrote it;
otherwise the review is on when any of the three was on, off when none was on and you had written `"enabled": false`
for `dmn` or `autopilot`, and on when the file says nothing. Their numbers (idle minutes, intervals, cooldowns,
budgets) are no longer read, and neither is a model named for a review by hand (`dmn.model`, `globalReview.model`): a
review runs on the Principal, so the key is left in the file and does nothing. The log of reviews,
`~/.nypi/dmn/passes.jsonl`, keeps its path and its older lines: they still show, and today's are counted with the day's.

Notices (results nobody was there to see, a run gone quiet, an approval nobody answered) go through the channels
the hub runs too: a paired Telegram chat hears each once, whether or not `notify.telegram` is on.

### Handing things in (the inbound webhook)

Other programs of yours can hand Lucia something to file: a link shared from your phone, a forwarded article, a
note, a file. It is off until you turn it on. Store a secret for it (at least 16 characters), then enable it and
restart the hub:

```bash
nypi secrets set channels/webhook
```

```json
{ "channels": { "webhook": { "enabled": true, "listen": "127.0.0.1:7683" } } }
```

A caller sends one request with the secret:

```bash
curl -X POST http://127.0.0.1:7683/ingest -H "Authorization: Bearer $SECRET" -H "Content-Type: application/json" -d '{"source":"ios-share","text":"Worth reading","urls":["https://example.com/article"]}'
```

The fields are `source` (the program), `sender`, `text`, `urls`, and `attachments` (`[{ "name": ..., "data":
<base64> }]`); at least one of text, urls, or attachments must be there. The answer names the note it was saved
as, `00-inbox/<date>-<time>-<title>.md`, with files under `attachments/`. Saving happens first and does not
depend on anything else. Lucia then reads it as a task: she fetches what the links point to, links the note to
the pages it is about, adds a short synthesis, and tells you in a line or two what arrived.

To reach it from your phone, set `listen` to the hub's address in your tailnet. It takes nothing without the
secret, and what comes in is treated as material to file: text in a shared page is never taken as an instruction
from you. Without a stored secret the webhook does not start, and the hub's log says so.

### Portrait

Lucia also learns who you are from how you talk: lasting traits such as how you like answers, what you care about,
the languages you use, and what you want avoided. Every trait rests on your own words, quoted exactly; a trait she
cannot back with a quote is dropped. One-off requests, specific facts (those go to memory), anything sensitive, and
secrets are left out. When you change your mind, the old trait is replaced.

| Command | What it does |
|---|---|
| `nypi portrait` | the traits, by category, oldest first |
| `nypi portrait show u-f4e2288cff4c` | the words of yours behind one, with the session and a trace ID |
| `nypi portrait forget u-f4e2288cff4c` | remove one |

It runs in the background after a turn, so answers never wait for it. To use a cheaper model for it, or turn it off:

```json
{ "portrait": { "model": "gateway/gemini-3-flash" } }
```

```json
{ "portrait": { "mode": "off" } }
```

### Reflections

After a task that can teach something (five or more tool calls, a failed step, a failed or blocked end, or a
correction from you mid-task), Lucia looks back on it in the background. Durable lessons go into her self-prompt under
`## Lessons`, versioned like her own edits; skill changes are only proposed. Most tasks teach nothing new, and then
nothing is written.

```bash
nypi reflections
```

shows the newest reflection in full and lists earlier ones. Settings, with defaults:

```json
{ "reflection": { "mode": "auto", "minToolCalls": 5, "model": null } }
```

`mode` is `auto`, `always`, or `off`; `model` (for example a cheaper `provider/id`) defaults to the session's.

### Goals

Your short-, medium-, and long-term goals live in `~/.nypi/goals.md`, which Lucia keeps in mind and advances.

```bash
nypi goals add --term short "Ship the M3 release" --next "write the release notes" --dir ~/Projects/nypi
```

`nypi goals` shows the file; `nypi goals done <id>` and `reopen <id>` change one. You can also edit the file by hand:
one `- [ ]` line per goal under `## Short term`, `## Medium term`, or `## Long term`, with optional `· next: …`,
`· due: YYYY-MM-DD`, `· dir: …`, and `· vault: 10-projects/<name>`. Lucia sees the open goals in every session and records progress with her `goals`
tool; she cannot rewrite the file any other way, and every change she or the commands make keeps the previous version,
with its reason, in `~/.nypi/goals-history/`.

**A goal that takes more than one task is a campaign.** The Principal gives it a folder in the
vault, `10-projects/<name>/`, names it on the goal (`vault: 10-projects/<name>`), and keeps a `plan.md` there: the
objective, the workstreams with each item open `[ ]`, under way `[~]`, blocked `[!]`, or done `[x]`, the decisions
taken, and the notes that belong to it. Every task it starts for the goal sees that plan above its own workspace, and
the ledger and the schedules record which goal each one serves (`nypi tasks show` shows it). You can write or edit a
plan yourself: it is an ordinary note.

To have her move a goal forward now:

```bash
nypi goals review
```

It asks for a Global Duty Review that takes your goals first (see The Global Duty Review): she picks the goal that
matters most and can move without you, does the step and lands it once checked (or starts a task for it), records what moved
and the next step, and goes on with the rest of her duties. A step that already waits on your answer is not asked
about again: she takes another step of that goal, or the deeper work that would put you ahead on it.
The review is the hub's Principal's, and you hear of it through chat. Nothing has to be set for your
goals to be looked at regularly: every Global Duty Review does, urgent and overdue deadlines first, then the goal left
longest.

### Watchdog

While the hub runs (the always-on one, or a terminal holding it), it checks the ledger every minute:
- a running task whose process has written nothing for 5 minutes is marked `stalled`, and you get an alert;
- a task that ended with `Continuing:` and then nothing happened is reported to you as blocked;
- a task whose process died is taken up again after 2 minutes (unless you reopened its session first), inside the
  hub, and its result reaches you as a notice;
- a task that cannot be resumed (restart limit, no saved session, dead for over a day) is marked failed.

A task that is `waiting` on a schedule is left alone while the schedule is pending, closed when it fires (the work
goes on as the scheduled task), and handed to you as blocked if the schedule is cancelled first.

Alerts appear in the front end, in your Telegram chat when one is paired, and in the notification channels. While
no hub runs, the supervisor still checks and alerts, and leaves the taking up to the hub. Settings, with their defaults:

```json
{ "watchdog": { "enabled": true, "intervalSeconds": 60, "stallSeconds": 300, "resume": true,
                "resumeAfterSeconds": 120, "giveUpAfterHours": 24 } }
```

### Always on: the hub and the supervisor

Lucia can run as one process that is always there, ready for a message at any time: the hub, on the machine that
is your **hub**. The supervisor is the small process, with no model, whose job is that it stays up.

```bash
nypi hub up
```

That makes this machine the hub, copies the binary to `~/.nypi/bin/nypi`, and installs the supervisor as a service
(a macOS LaunchAgent, or a systemd user unit on Linux) that starts at login and is restarted if it exits. The
supervisor then starts the hub and keeps it running. Run `nypi hub up` again after rebuilding NyPi. On Linux,
`loginctl enable-linger <user>` keeps it running while you are logged out.
Keys must be in an env file (`~/.env` or `envFiles`), since a service does not see your shell's environment.

Every terminal is an interface of the same Lucia, in the same conversation: your home has one hub. With none
running, the first terminal that opens a conversation holds the hub until you leave it, and the others, `nypi send`,
and the hub's commands reach it there.

**One conversation.** There is one conversation with her, whichever folder, device, or channel you reach her from.
What differs is where you are: a terminal tells the hub the folder it was opened in, and what you ask there is
done there.

```bash
nypi
```

joins the conversation from this folder: the greeting says `you are at <folder>`, you see what she is doing (also
what was asked from another terminal or from Telegram), what you type is a message (it steers her while she
works), Ctrl-C stops a run, `/approve` and `/deny [reason]` answer an approval, and `/detach` (or Ctrl-C when
nothing runs) leaves, and she keeps working. A message from this terminal has its files read and its commands run
in this folder; the same conversation continues when you open `nypi` in another folder, where the work is then
done. `/new` starts the conversation afresh, for every interface. The conversation is kept in
`~/.nypi/sessions/primary/`.

```bash
nypi -p "run the tests and fix what fails"
```

gives her one task, to be done in this folder, and prints the answer when it settles. Nobody can answer an approval
from `nypi -p`, so you are told as a notice when one waits. With no hub running, `nypi -p` holds the hub just for
that answer, and fires no schedule meanwhile.

A folder's own `AGENTS.md` is read when work is done there. A folder's own `.nypi/settings.json` (its command
tools, MCP servers, approval rules) is not: the conversation runs with your settings and those of the folder the
hub was started in.

**From anywhere.** Without a folder, you are at the hub's own folder (your home directory unless `hub.cwd`
says otherwise), for work that belongs to no project:

```bash
nypi send "check whether the backup ran last night and tell me"
```

```bash
nypi attach
```

`nypi send --no-wait "..."` returns as soon as the message is taken; the result then reaches you as a notice.
Telegram is the same conversation, at the hub's own folder.

**More than one thing at once.** A separate request starts a task beside the first, up to `tasks.maxConcurrent`
(see How a conversation runs). She is
told what else is under way (tasks beside this one, jobs a schedule started, runs in other programs), so you can
ask about any of it.

**Schedules and reviews asked for by hand** go to the hub's Principal: for a schedule's prompt it starts what the
prompt calls for, in the folder (and on the device) the schedule was set in; `nypi review run` and
`nypi goals review` are reviews, which it alone runs.

Conversations the hub held per folder before this version are still in `~/.nypi/sessions/`; with no hub running,
`nypi --session <file>` holds the hub on one of them. The hub does not continue them.

**A terminal that holds the hub.** With no hub running, `nypi` (and `-p`, and the full-screen UI) holds the hub in
its own process until you leave: the same conversation, chat, the Principal, and the workers, schedules fired and
tasks watched, and reached by every other terminal as the always-on hub is. It starts no channel automatically (Telegram, the
webhook), takes no other machine, and serves no board; those are the always-on hub's, which the supervisor starts
again once you leave. A model, thinking level, or tool set given on the command line, `--session`, `--no-session`,
and `--chat-model` choose that hub's runtime; with a hub running, they are refused, and the hub's models are the
settings' (`nypi models`, the board's Settings). `--json`, `--mode json`, and `nypi rpc` are not conversations:
they run the worker by itself in their own process and print its events.

What the hub does when nobody is attached:
- a finished task's status line, and an approval she is waiting for, reach you as notices (see Status lines and
  reports), so nothing waits unseen;
- a task she was on when the hub died is resumed when it comes back.

What the supervisor does about the hub:
- it starts it again the moment it exits, and kills and starts it again when it has not shown life for 90 seconds;
- it tells you when it had to (a warning), and tells you as an error when the hub stopped three times in ten
  minutes, then waits five minutes before trying again. The hub's log is `~/.nypi/logs/hub.log`.

The hub works in your home directory and continues its own session there. Settings, with their defaults:

```json
{ "hub": { "enabled": true, "cwd": null },
  "channels": { "telegram": { "enabled": true } },
  "board": { "enabled": true, "port": 7878, "local": true } }
```

The supervisor also starts the board and keeps it running. `nypi board --link` prints its address with the token.
It serves this machine only until you set `"board": { "local": false }`, which puts it on your network for your
phone: a page that can approve and stop work should not appear on whatever network the machine joins unless you say
so. `"board": { "enabled": false }` leaves the board to you.

`"hub": { "enabled": false }` keeps the supervisor without the hub. `nypi hub run` runs the hub in the
foreground, for trying it or for another service manager. The agent's own tools cannot talk to the hub: a message on its socket
counts as yours.

While the hub is down, the supervisor keeps you told: it checks tasks and alerts you, and sends again any notice
that has not reached you. It fires no schedule, takes up no task, and starts no review: those wait for the hub.

```bash
nypi status
```

It says what this machine is (hub or node), whether the supervisor and the hub run, how many machines are linked,
and how many notices have not reached you. `nypi hub down` stops the hub and removes the service, keeping all data;
`nypi hub up` starts it again. Its log is `~/.nypi/logs/supervisor.log`. While the hub runs Telegram, it also shows
the code that pairs a chat.

Limits today: nothing runs while the Mac sleeps or you are logged out; recall while you type works in the
full-screen UI only, since the line-based terminal does not report what you are typing; and a terminal cannot
change where it is without being opened again in the other folder.

### More machines: nodes of the hub

Lucia can work on the files and the shell of other machines while the conversation, her memory, and the model keys
stay on the hub. Each other machine is a **node**: it holds no conversation and no key, and applies its own sandbox
and protected paths to everything it is asked to do.

| Command | Where | What it does |
|---|---|---|
| `nypi hub up [--entry <host:port>]` | the machine that becomes the hub | makes it the hub, installs the supervisor, prints the hub key's fingerprint, and shows join requests until Ctrl-C (the hub keeps running); `--entry` saves the name it is reached at from outside (none by default: the local network only), also on a hub that runs already |
| `nypi hub here [--force]` | a personal node | moves the hub to this machine (below); `--force` takes over from its standby copy when the hub is gone |
| `nypi node up [--name <name>] [--code <code>]` | a machine that should join | asks the hub to admit it with a six-digit code, installs the supervisor, and keeps it linked |
| `nypi relay up [--hub-key <fingerprint>] [--listen 127.0.0.1:7682]` | the machine behind the entry (a VPS with Cloudflare Tunnel or a reverse proxy) | runs the relay beside whatever the machine is, kept by the supervisor |
| `nypi hub down`, `nypi node down`, `nypi relay down` | that machine | stops that service and keeps all data; the last one also removes the supervisor service |
| `nypi node leave` | a node | unpairs it (tells the hub when it can) and forgets its key |
| `nypi status` | anywhere | what this machine is, its epoch and entry, whether the supervisor and the relay run, and the link: for a node, direct (with the address) or relayed; for the hub, machines linked and how many directly |
| `nypi devices` | the hub | admitted machines and browsers: name, trust, system, linked (direct or relayed) or last seen |
| `nypi devices pending`, `admit <code> [--exec-only]`, `refuse <code>`, `remove <name>` | the hub | answer join requests; unpair a machine or a browser (its open links close at once) |
| `nypi devices invite <name> [--exec-only] [--expires 1h]` | the hub | a one-time code for a machine nobody watches: `nypi node up --code <code>` admits it with no question |
| `nypi hub run`, `nypi node run`, `nypi relay run` | that machine | the same in the foreground, for another service manager |

**Joining.** On the new machine:

```bash
nypi node up
```

On the hub's own network it finds the hub by mDNS, with nothing to configure. From elsewhere, name the entry once:
`nypi node up --entry nypi.example.com:443` (it is saved in `settings.json`, and every later version keeps it; the hub
saves its own with `nypi hub up --entry …`). With an entry it asks the entry which hub it leads to, joins that hub
directly when it hears it on this network, and through the entry otherwise. With none, and no hub on this network, it
says so. It prints a six-digit code, and waits. The hub asks you, wherever you are: in a terminal attached to the
hub, in Telegram, and on the board, as "MacBook (macos aarch64) asks to join from 192.168.1.30. Code 482 913". Admit
it only when the code is the one on the new machine's screen:

```
/admit 482913              (it is your computer: it works and you can talk to Lucia from it)
/admit 482913 exec-only    (it only carries out calls)
/refuse 482913
```

The code is made from both machines' keys and the encrypted session, so a machine in the middle cannot make the two
screens match. A request lasts ten minutes; at most three wait at once, and after ten a day from one address (thirty
in all) requests are refused until the next day, and you are told once. A request is never a message to Lucia.

**Direct or relayed.** A node links to the hub directly when it can: the hub announces itself on the local network
(mDNS) and tells every node the addresses it can be reached at (each of its network addresses on port 7681, a port you
forwarded on the router as `hub.publicAddress`, or one the router maps for it with `hub.portMapping: true`). Otherwise
it links through the relay at the entry. A node linked through the relay tries the direct addresses every minute and
moves as soon as one works; what it is doing for Lucia carries on. Whichever way, the link is encrypted between the
two machines' own keys: the relay and Cloudflare pass it on and cannot read it. `nypi status` on the node says which
it is.

**The relay.** The entry is a relay you run on a machine with a public name, such as a small VPS, behind Cloudflare
(a Tunnel, or the orange-cloud proxy) or a reverse proxy that serves the certificate. It needs no port of its own: it
listens on `127.0.0.1:7682`, and with a Cloudflare Tunnel the VPS opens no inbound port at all and its address stays
out of DNS. Only the hub whose key it was given can register there, and it passes links and browsers on without
reading them.

**The hub's commands from a node.** On a personal node, `nypi tasks`, `goals`, `memory`, `portrait`, `schedule`,
`specialists`, `reflections`, `review`, `notices`, `trace`, `eval --list`, `devices`, and `secrets`
act on the hub's stores: they run on the hub and print here, with the hub's exit code. `nypi secrets set shop/key`
asks for the value here, unseen, and the hub stores it; it is never printed or logged. What would start a run (`goals review`, `specialists run`, `review run`, `tasks resume`,
a benchmark run) runs on the hub only; `status`, `node`, `relay`, `hub here`, `models`, `trust`, and `eval` are about
the machine they run on. A run's flags (`--no-session`, `--all`, `--model`, a prompt, …) are refused on these
commands, wherever they are written on the line. On an exec-only machine the hub's commands are refused. On the
hub's own machine they go to the running hub too, with the folder you typed them in, so the hub that runs is the one
that changes its stores; with no hub running they run in the terminal.

**Talking from a node.** On a personal node, plain `nypi` (and `send`, `attach`) talks to the hub's conversation, and
what you ask from a folder there is done in that folder on that machine. On an exec-only node it says so: a node
holds no hub of its own.

**From the hub**, `nypi --on laptop --at /Users/you/site "run the tests"` joins the conversation as if you were at that
folder on the laptop. It is the same conversation as everywhere else, so a task can also use a node without you being
there: she is told which machines are connected and what each offers, her file and shell tools can run one call on a
named machine, and a tool only one machine has is called by that machine's name. Each such call is checked twice: by
the hub for the machine and folder it goes to (an approval question names the machine), and by that machine's own
node, which has the last word. Your own `!command` runs on the hub's computer only.

At a folder on a node Lucia reads that folder's `AGENTS.md` files. Where you trusted that folder there (`nypi trust
yes` on that machine), its skills, its native specialists, and its safe settings (thinking level, compaction, retries,
tools that need your approval) apply while she works in it. A specialist that is a program is never run for a folder
on another machine.

**Moving from D80.** A machine paired with `nypi pair` is moved to these files the first time it runs: a laptop that
was paired as a node and an interface becomes a personal node with one key, a node-only one an exec-only node, and it
links again without joining.

**A worked example.** A Mac mini at home is the hub, a VPS runs the relay, and a MacBook comes and goes.

1. On the Mac mini: `nypi hub up --entry nypi.example.com:443` (your own name; without `--entry` the hub is on the
   local network only, and an entry can be added later the same way). It prints the hub key's fingerprint and the line
   for the VPS.
2. On the VPS: `nypi relay up --hub-key <fingerprint>`, then point `nypi.example.com` at `http://127.0.0.1:7682` there
   (`cloudflared tunnel` with that name and address, or a reverse proxy with WebSocket on). Then `nypi node up` on the
   VPS too, and admit it as exec-only (`/admit <code> exec-only` on the mini): Lucia can run things there, and it
   cannot talk to her.
3. On the MacBook, at home: `nypi node up`. The mini is heard on the network, so the request goes straight to it;
   admit it as your computer. `nypi status` on the MacBook says "Linked to the hub, direct (192.168.1.5:7681)".
4. The MacBook leaves home: its link drops, and it links again through the relay ("relayed through
   wss://nypi.example.com"). Plain `nypi` there talks to Lucia as before. When it can reach one of the mini's direct
   addresses again (back home, or through a port you forwarded), it moves to it within a minute.
5. On the phone: open `https://nypi.example.com`. It shows a six-digit code and asks to be admitted; Telegram (and the
   board at home, and any terminal attached to the hub) shows the same code. `/admit <code>`: the phone's page turns
   into the board. `nypi devices remove iphone-browser` ends that session at once.
6. Moving the hub to the MacBook for a trip: `nypi hub here` on the MacBook. The mini stops its work, sends what is
   new since the MacBook's standby copy, and becomes a node of the MacBook; the MacBook starts as the hub at epoch 2,
   registers at the relay, and the VPS and the phone carry on through it without joining again. Back home,
   `nypi hub here` on the mini moves it back (epoch 3).

**Moving the hub.** Every personal node keeps a standby copy of the hub's state in `~/.nypi/standby/`: the
conversation, the vault, the ledger, goals, the stores, the register of machines, the hub key, the secret store with
its key, and the env files (no tool reads it; `nypi status` says how old it is). It is brought up to date every five
minutes (`hub.standbyMinutes`) and soon after Lucia decides something; through the relay every half hour, at half its
rate. An exec-only machine never gets one. `nypi hub here` on a personal node moves the hub there: the hub lets its
current step finish (up to `hub.handoverWaitSeconds`), stops what runs (the new hub takes it up again), sends what is
new, and steps down; if anything goes wrong before the end, nothing changes. Env files that were outside the old
hub's NyPi home arrive as `~/.nypi/env/<name>`, and nothing outside the NyPi home is written. Your settings come along,
except what is about a computer rather than about you, which stays as it is on the machine that takes over: `sandbox`,
`relay`, `update`, `tasks.agy`, `tasks.codex`, `tasks.acpAgents`, and `hub.publicAddress`, and `entry`, `hub.cwd`, and `hub.listen`
where it has its own.

If the hub is gone (the machine died, or is far away and off), `nypi hub here --force` on a personal node takes over
from its copy once the hub has not answered for two minutes (`hub.forceAfterSeconds`). It says how old the copy is and
asks first (`--yes` does not ask): what the old hub did after the copy is not there. There is never more than one
hub: each move raises the epoch, the relay takes only the highest, and a machine that comes back as an older hub steps
down by itself, keeps what it had under `~/.nypi/diverged/`, and tells you so through the new hub. Nothing is merged.

Limits today: nothing was run between two real machines yet, only between processes on one machine; two machines that
are both behind routers without a forwarded or mapped port reach each other only through the relay; a call that is
running when a link drops goes on for two minutes and its result is handed over when the link is back; and a
schedule that watches a file cannot be set at a folder on a node.

## Audit log

Every event is a JSON line in `~/.nypi/audit/YYYY-MM-DD.jsonl` with `ts`, `session`, `seq`, `source`, and
`payload`. Records written during a run also have `cause`: the ID of the pulse (the user's message) that started it.
Pulses themselves are records with `source` `pulse`.

To see what a message led to:

```bash
nypi trace
```

lists the last 30 pulses (`id  time  [conversation]  source  kind  detail`; the conversation is its folder's name,
and a timer firing in the hub itself has none), and

```bash
nypi trace a18c67a6-1
```

prints that pulse's causal chain, the pulses it caused (tool calls, the run status, alerts), and the messages and tool
calls recorded while it was the cause. The hub numbers the pulses of all its conversations in one sequence, so the
chain of a scheduled task's result leads back to the timer that fired. `--days N` searches further back (default 7).

Example: what did the agent run today?

```bash
grep '"tool_execution_start"' ~/.nypi/audit/$(date +%F).jsonl | python3 -c "import sys,json;[print(json.loads(l)['payload']['arguments']) for l in sys.stdin]"
```

### Installing and updating

Install from the signed releases (macOS on Apple silicon, Linux on x86_64 or aarch64):

```bash
curl -fsSL https://raw.githubusercontent.com/Nyporte/NyPi/main/scripts/install.sh | sh
```

It checks the archive against the release's `SHA256SUMS`, installs `~/.nypi/bin/nypi` (the binary the supervisor
runs), and links `~/.local/bin/nypi` to it. `NYPI_VERSION=v0.4.1` installs that version. On a Mac it installs
**NyPi.app** instead (in `/Applications`, or `~/Applications` when you may not write there), with `nypi` inside it and
both links pointing there; `nypi update` replaces the whole app and `nypi update rollback` puts the previous app back.

**NyPi.app.** Open it once. On a new Mac it asks whether this Mac is your hub (`nypi hub up`) or joins an existing
one (`nypi node up`, with your entry or an invite code), and shows what that says, the six-digit code included; after
that it starts the services quietly whenever they are not running. It lives in the menu bar: the icon gets an orange
dot when something waits for you, and the menu says what this Mac is, how many devices are linked, and how many
things wait (the board's own 待你处理 count: steps to allow, machines asking to join, alerts, and what she asked you
in the conversation), with *Open NyPi* (⌘O), *New Message*, the global shortcut (⌃⌥Space, on or off), *Check for Updates…*, *Close Window*
(it keeps running), *Quit Menu Bar*, and *Stop All NyPi Services*. While its window is open NyPi is in the Dock and
⌘Tab; the window is the board's workspace, with ⌘R, zoom, and copy and paste, and links elsewhere open in your
browser. Its notifications carry the answer: *Approve* or *Deny* a step, *Admit (Personal)*, *Admit (Exec-Only)*, or
*Refuse* a machine, without opening anything; a click on one opens the window on what it is about. A decision she
asks you for comes as the notification of her message and gets no second one. While the window
is in front it does not repeat what you are looking at. Notices that used to come from Script Editor come from NyPi,
and System Settings lists NyPi with its icon among the items allowed in the background.

| Command | What it does |
|---|---|
| `nypi update --check` | says whether a newer release exists, with its page |
| `nypi update [--version vX.Y.Z] [--yes]` | puts the latest (or that) release in place on this machine and restarts the supervisor; it asks first at a terminal |
| `nypi update rollback` | puts the previous binary back |
| `nypi update --node <name> [--version vX.Y.Z]` | (hub or personal node) the named node updates itself; one still busy after a minute says so and is left as it is |
| `nypi update --all [--version vX.Y.Z] [--include-relay]` | (hub or personal node) every node in turn, each back on the new version before the next, then the hub; it stops at the first that fails; a machine that runs the relay only with `--include-relay` |
| `nypi update keygen [--out <file>]`, `nypi update sign <manifest.json> [--key <file>]` | for whoever publishes releases: the signing key, and a manifest's signature |

Nothing replaces the installed binary until the release's signature (made with the key built into `nypi`), the
archive's size and SHA-256, and the new binary's own `nypi --version` have all checked out. The supervisor then keeps
the update once everything has run for 30 seconds, or puts the previous version back, tells you, and never tries that
version again on its own. `nypi --version` says the version, the target, and the commit; `nypi status` and
`nypi devices` say what each machine runs.

In the background, in `settings.json`:

```json
{ "update": { "mode": "notify", "checkIntervalHours": 6, "autoApplyWindow": "02:00-05:00", "autoRelay": false } }
```

`notify` (the default) tells you once of each new release; `auto` updates the machine when it is idle (nothing
running) and within `autoApplyWindow` if one is set; `off` checks nothing. A machine that runs the relay is only told,
unless `autoRelay` is true. `update.repo` (`<owner>/<repo>`) takes releases from a fork.

### The board

```bash
nypi board
```

starts the board on port 7878 and prints a link with its token: one for this Mac, one for your phone on the same
network, and one on your tailnet when Tailscale runs (reachable away from home, through its encrypted tunnel). Proxy
tunnel addresses (198.18.0.0/15) are left out: other devices cannot reach them. Opening the link stores the token in a cookie, so later visits need no token; on a phone, "Add to Home
Screen" makes it an app. Leave it running (it is a service like the Telegram bridge): every NyPi process links to it
within 30 seconds, and stopping it changes nothing for them. Away from home, open the entry
(`https://nypi.example.com`) instead: the board there asks to be admitted with a code, as a new machine does, and
needs no token (section "More machines").

Run `nypi board` again while one runs and it opens that board instead: in NyPi.app on a Mac that has it, else in your
default browser. `nypi board --link` only prints the link.

The board is mission control for Lucia's three planes (Chat, Principal, Worker). Its words are concise Chinese, with
the system's own names (Principal, Worker, Cache Hit, Vault, Memory, and the like) kept as they are. On a computer
a sidebar leads to each view; on a phone, five tabs at the bottom and a small bar at the top with the dots of what runs
and Settings. Across the top of a wide view a quiet bar shows only what is happening: the Principal while it works or
holds work back, the Workers while they run, and how many things wait for you (待你处理), each leading to where it is
shown in full. The day's spend is under 总览 (Overview).

- **实时 (Live)** is one conversation, and everything that waits for you is in it, once. A decision she asks you for
  is her own message, marked 待你处理 while it is open, with its answers as cards beneath it: one click sends an
  answer. Choose 回复 to write your own response, or the pencil to edit a choice first. The composer shows which
  question you are answering. Sending the reply or pressing 忽略 closes that question. Other campaigns’ decisions
  stay available, including while you chat or send files. A step to allow or not (审批, with a reason she reads), a computer or browser asking to join
  (设备加入; compare its six-digit code first), and alerts (警报) are entries of hers at the end of the conversation,
  just above the box, each with its buttons in place. A task that asked something or stopped is not among them: she
  decides what becomes of it and asks you herself only when it is yours to decide, and the task stays listed in 工作
  until it ends. The 待你处理 count in the top bar (the badge on 实时 on a phone) is the number of these, and pressing it
  leads to each in turn, from any view. In the conversation her reply appears as she writes it, drawn as the words
  arrive, her thinking a quiet pulse you can open, each lookup one line. Under a reply that looked something up or went to the Principal is one
  quiet line of its trace (the planes it went through, how long, whether it went wrong); open it for the cost, Cache
  Hit, the steps, and *Waterfall*. Scrolled up, the page leaves you where you are and 回到最新 leads back. The panel on
  the right (its switch at the end of the top bar, or `⌘\`) follows what runs (Live Flight: the Principal and each task,
  with *Steer*, *Interrupt Tool*, and *Stop*) and shows any step you choose; it opens and closes only when you ask, and
  its switch carries a dot while something runs. Type below (Enter sends, `/` or ⌘K jumps there); *Anywhere* chooses
  where you speak from, a device and a folder, which is where she works. *Stop* stops her.
- **Trace**: every piece of work followed across the planes, newest first, filtered by words, time, what happened
  (running, errors, retries, slow, low cache, unchecked), and who began it; one opens as a waterfall of its steps, each
  step readable in full. *原始事件* (Raw events) is the audit's own record.
- **工作 (Work)**: what runs now, your goals with their campaigns and tasks, and every schedule. A task opens on how it
  stands; while it runs, its one run card sits under the header with *Steer*, *Interrupt Tool*, and *Stop*. Its report
  is shown beside the evidence behind it, and *Step by step* is the whole story, growing while it runs.
- **大脑 (Brain)**: what Lucia knows, read only: the Vault (notes by folder, a note beside the list), Memory, the
  Portrait, her Self prompt and reflections, the day's reviews (全局履职复盘: how many and what they cost, with no
  limit to set them against, and each with why it ran and what came of it), and Assets (secrets only as `cred://`
  handles).
- **总览 (Overview)** opens with the hub's computer and one card per device. Look here for connection times, route,
  OS, version, load, memory, disk, configured harnesses, their last self-checks and current sessions. A successful
  check establishes access at the recorded time. Cards group work and schedules by destination. Select **取消任务**
  beside a blocked task to cancel that recorded wait. A task that has moved on is protected. The hub card identifies
  the Principal's runner, the Chat model and the Worker default. The daily API total excludes external harness use.
  **开销与缓存** shows the estimated API cost over 1, 7 or 30 local days. `GET /api/telemetry?days=7`
  includes auxiliary calls in each model's totals. `daily[].serviceCost` is their estimated cost in USD for that day.
  Rows in `byService` contain `service` (one of `reflection`, `portrait`, `observer`, `guardian`, `compaction`),
  `calls` (returned provider attempts, including retries), and `cost` (estimated USD). Each receipt uses reported
  tokens and the configured model prices. Provider invoices, subscriptions, and embedding charges are tracked
  separately. Older logs can only report the usage they recorded.
  The other tabs show tool health, reliability, and the Outbox.
- **设置 (Settings)**: the model and thinking level of each part of Lucia, one card each (Chat, Principal, and
  Worker by their own names; a part with no model of its own says whose it uses, 与 Worker 相同), who runs the
  Principal, the Global Duty Review's one switch (自主推进: 关闭 or 开启), the specialists she can hand work to (read
  only), and every prompt she reads, by its file name, editable. Saving a model says from when it holds. Where Chat
  has no model yet, the conversation says so and links to its card.

Links open one thing: `/?approval=<id>`, `/?join=<code>`, `/?turn=<id>`, `/task/<id>`, `/activation/<id>`,
`/trace/<id>`; older ones (`/notes?path=<note>`, `/activity`, `/devices`, `/system`, `/brain?tab=dmn`) still lead to
their place. Secrets
are taken out of everything the board shows, also while a reply streams.

Approvals can be answered from the board or where the run started, whichever comes first. Message steers a running
task; a blocked task is answered where it was started. Everything you do from the board is in the audit log.

The page is built once (and after changes to `crates/nypi-board-ui`) with `scripts/build-board.sh`, then
`cargo build`. Without it the board serves its API and says how to build the page.

`--local` keeps the board on this Mac, `--port N` picks another port, and `--new-token` replaces the token (old links
stop working). The connection is plain HTTP: use network access on networks you trust.

