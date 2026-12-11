//! `nypi`'s command line as clap reads it: every command, subcommand, and flag, and nothing of
//! what they do. What a parsed line is to the hub is `admin.rs`'s; where it runs is `dispatch.rs`'s.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// `nypi --version`: `nypi <version> (<target> <commit>)`; a new binary is checked by it before
/// it replaces the old one (decision D98).
const VERSION_LINE: &str =
    concat!(env!("CARGO_PKG_VERSION"), " (", env!("NYPI_TARGET"), " ", env!("NYPI_GIT_SHA"), ")");

#[derive(Parser)]
#[command(
    name = "nypi",
    version = VERSION_LINE,
    about = "NyPi: a compiled, extensible personal agent",
    args_conflicts_with_subcommands = true
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
    /// Prompt text. With --print, run it and exit; otherwise it is the first interactive message.
    pub(crate) prompt: Vec<String>,
    /// Run the prompt non-interactively and print the final answer.
    #[arg(short, long)]
    pub(crate) print: bool,
    /// Emit every event as a JSON line (implies --print).
    #[arg(long)]
    pub(crate) json: bool,
    /// Output mode, as in Pi: `rpc` (same as the rpc subcommand), `json`, or `text`.
    #[arg(long)]
    pub(crate) mode: Option<String>,
    #[command(flatten)]
    pub(crate) common: CommonArgs,
}

#[derive(clap::Args, Clone)]
pub(crate) struct CommonArgs {
    /// Model as provider/id (or a bare id).
    #[arg(short, long, global = true)]
    pub(crate) model: Option<String>,
    /// Thinking level: off, minimal, low, medium, high, xhigh, max.
    #[arg(short, long, global = true)]
    pub(crate) thinking: Option<String>,
    /// Models to cycle through, as Pi's --models: comma-separated provider/id, ids, or globs, each with an
    /// optional :level. Replaces the enabledModels setting; a new session starts on one of them.
    #[arg(long, global = true, value_delimiter = ',')]
    pub(crate) models: Option<Vec<String>>,
    /// Comma-separated tool names (read,bash,edit,write,grep,find,ls).
    #[arg(long, global = true, value_delimiter = ',')]
    pub(crate) tools: Option<Vec<String>>,
    /// Continue the most recent session in this directory.
    #[arg(short = 'c', long = "continue", global = true)]
    pub(crate) continue_session: bool,
    /// Open a specific session file.
    #[arg(long, global = true)]
    pub(crate) session: Option<PathBuf>,
    /// Do not persist this session.
    #[arg(long, global = true)]
    pub(crate) no_session: bool,
    /// Hide model thinking output.
    #[arg(long, global = true)]
    pub(crate) hide_thinking: bool,
    /// Put a fast chat module on this model in front of the worker.
    #[arg(long, global = true)]
    pub(crate) chat_model: Option<String>,
    /// One agent does everything, even when settings name a chat model.
    #[arg(long, global = true)]
    pub(crate) no_chat: bool,
    /// Full-screen terminal UI with a live task panel (or set "tui": true in settings).
    #[arg(long, global = true)]
    pub(crate) tui: bool,
    /// Line-based interactive mode, even when settings ask for the full-screen UI.
    #[arg(long, global = true)]
    pub(crate) no_tui: bool,
    /// Nobody is watching this run (cron or launchd started it): its result, or its failure to
    /// start, always goes to the user through the outbox.
    #[arg(long, global = true, hide = true)]
    pub(crate) unattended: bool,
    /// Run with a session of its own in this process, even when the hub is running.
    #[arg(long, global = true)]
    pub(crate) standalone: bool,
    /// Work on another device: the conversation is the hub's, and its files and shell are that
    /// device's node's (nypi devices lists them).
    #[arg(long, global = true, value_name = "DEVICE")]
    pub(crate) on: Option<String>,
    /// With --on: the folder on that device (default: this folder's path).
    #[arg(long, global = true, value_name = "FOLDER", requires = "on")]
    pub(crate) at: Option<String>,
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Telegram is a channel of the hub (it needs a bot token: channels.telegram.botTokenSecret
    /// or TELEGRAM_BOT_TOKEN): how to pair a chat when the hub runs, and otherwise the hub
    /// itself, here in the foreground, with the channel on.
    Telegram,
    /// Let another program drive the agent: JSONL commands on stdin, responses and events on stdout.
    Rpc,
    /// List known models, optionally filtered.
    Models { filter: Option<String> },
    /// List sessions for the current directory.
    Sessions,
    /// Lucia's long-term memory: the newest memories, search, add, or forget.
    Memory {
        #[command(subcommand)]
        action: Option<MemoryCommand>,
    },
    /// The Global Duty Review, Lucia's own look at her duties: its switch and recent reviews, or
    /// ask for one now.
    // `dmn` is the name it had before decision D149: kept so what is typed or scripted still runs.
    #[command(alias = "dmn")]
    Review {
        #[command(subcommand)]
        action: Option<ReviewCommand>,
    },
    /// Timers and condition triggers: list them, add one, cancel one, or check once now.
    Schedule {
        #[command(subcommand)]
        action: Option<ScheduleCommand>,
        /// Include finished ones.
        #[arg(long)]
        all: bool,
    },
    /// What Lucia has learned about you: traits with the words behind them, or forget one.
    Portrait {
        #[command(subcommand)]
        action: Option<PortraitCommand>,
    },
    /// Run the offline benchmark: tasks with one hurdle each, in a temporary home and folder,
    /// judged by what was really done. Uses your model (`--model` picks another) and so costs
    /// what its requests cost.
    Eval {
        /// Run only this scenario (repeatable); all of the suite without it.
        #[arg(long = "scenario")]
        scenarios: Vec<String>,
        /// List the scenarios of every suite and what stands in the way in each.
        #[arg(long)]
        list: bool,
        /// Print the report as JSON.
        #[arg(long = "json")]
        as_json: bool,
        /// Run each scenario through chat, the Principal, and the task pool instead of a worker
        /// alone. The chat model is `--chat-model`, else your settings' `chat.model`, else the
        /// worker's; the Principal's likewise.
        #[arg(long)]
        three_planes: bool,
        /// The Principal's model on a three-plane run (`provider/id`).
        #[arg(long, value_name = "MODEL")]
        principal_model: Option<String>,
        /// Which scenarios: `worker` (the twelve hurdles for one worker), `planes` (the four of
        /// the three planes' way of working), or `all`. Default: `worker`, and `all` with
        /// `--three-planes`.
        #[arg(long, value_name = "SUITE")]
        suite: Option<String>,
    },
    /// The secrets Lucia may use but never sees: store one under a handle, list the handles,
    /// or remove one.
    Secrets {
        #[command(subcommand)]
        action: SecretsCommand,
    },
    /// Check the notification channels: list them and send a test notice.
    Notify {
        #[command(subcommand)]
        action: NotifyCommand,
    },
    /// Recent post-task reflections: lessons learned and skill proposals to review.
    Reflections {
        /// How many to list.
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Show or edit the goals Lucia keeps advancing, or run a review now that takes them first.
    Goals {
        #[command(subcommand)]
        action: Option<GoalsCommand>,
    },
    /// Relay a coding agent's stdio to the task's Fabric MCP endpoint (decision D110). Started by
    /// an agent set up with `mcpTransport: "stdio"`, never by hand.
    #[command(name = "mcp-bridge", hide = true)]
    McpBridge {
        /// The endpoint: http://127.0.0.1:<port>/mcp.
        #[arg(long)]
        url: String,
    },
    /// The coding agents that carry out tasks over ACP (agy by default): list them, or check one.
    Acp {
        #[command(subcommand)]
        action: Option<AcpCommand>,
    },
    /// List specialists, show or create one, or give one a task.
    Specialists {
        #[command(subcommand)]
        action: Option<SpecialistsCommand>,
    },
    /// List tasks from the ledger, show one, or resume an interrupted one.
    Tasks {
        #[command(subcommand)]
        action: Option<TasksCommand>,
        /// Include finished tasks.
        #[arg(long)]
        all: bool,
    },
    /// Say how a task's result was: good, fixed (you had to push or correct), wrong, or silent
    /// (it stopped without telling you). With nothing named, go through the tasks without a
    /// verdict, one key each.
    Rate {
        /// The task (nypi tasks --all lists them).
        task: Option<String>,
        /// good, fixed, wrong, or silent (or g, f, w, s).
        verdict: Option<String>,
        /// Why, in a few words.
        note: Vec<String>,
        /// With nothing named: how many days back to go.
        #[arg(long, default_value_t = crate::rate::REVIEW_DAYS)]
        days: i64,
    },
    /// How NyPi served you this week, against your bars, from its own records and your verdicts.
    Scorecard {
        /// How many weeks to show, this one included.
        #[arg(long, default_value_t = 4)]
        weeks: u32,
        /// Print the numbers as JSON.
        #[arg(long = "json")]
        as_json: bool,
    },
    /// Check the task ledger once: flag stalled tasks, resume interrupted ones, fail hopeless ones.
    Watchdog,
    /// Give the hub a message and print the result. While she is working, it steers her.
    Send {
        text: Vec<String>,
        /// Return once the message is taken; the result reaches you as a notice.
        #[arg(long)]
        no_wait: bool,
    },
    /// Talk with the hub: see what she is doing, steer, approve, stop. Leaving does not stop her.
    Attach,
    /// This machine as the hub (decision D93): `up` sets it up and keeps it running, `run`
    /// runs it in the foreground (what the supervisor starts), `down` stops it and keeps its data.
    Hub {
        #[command(subcommand)]
        action: HubAction,
    },
    /// This machine as a node of a hub: `up` asks the hub to admit it (with a six-digit code
    /// you confirm on a machine you already trust) and keeps it running; `run` runs it in the
    /// foreground; `down` stops it; `leave` unpairs it.
    Node {
        #[command(subcommand)]
        action: NodeAction,
    },
    /// The relay behind the entry (decision D94): `up` sets it up beside whatever this machine
    /// is, `run` runs it in the foreground, `down` stops it.
    Relay {
        #[command(subcommand)]
        action: RelayAction,
    },
    /// Update NyPi from the public repository's signed releases (decision D98): this machine,
    /// one node, or every machine of the hub in turn.
    Update {
        #[command(subcommand)]
        action: Option<UpdateAction>,
        /// Only say whether a newer release exists.
        #[arg(long)]
        check: bool,
        /// This version (vX.Y.Z), older ones too; else the latest, when it is newer.
        #[arg(long)]
        version: Option<String>,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
        /// Update the connected node of this name instead of this machine.
        #[arg(long)]
        node: Option<String>,
        /// Update every machine of the hub: the nodes one by one, then the hub.
        #[arg(long)]
        all: bool,
        /// With --all, also the machines that run the relay.
        #[arg(long)]
        include_relay: bool,
        /// A development build without a release key: take an unsigned manifest (by hand only).
        #[arg(long)]
        allow_unsigned: bool,
    },
    /// What this machine is (hub or node), whether its service runs, and how it is linked.
    Status,
    /// The machines and browsers admitted to the hub, and the requests waiting for an answer.
    Devices {
        #[command(subcommand)]
        action: Option<DevicesAction>,
    },
    /// The service that keeps this machine's hub or node running (started by `hub up` and
    /// `node up`; not run by hand).
    #[command(hide = true)]
    Supervisor,
    /// Whether this folder's own NyPi configuration is loaded: show it, or decide.
    Trust {
        #[command(subcommand)]
        action: Option<TrustCommand>,
    },
    /// What NyPi tried to tell you while you were away, and whether it arrived.
    Notices {
        /// Include the ones that reached you.
        #[arg(long)]
        all: bool,
    },
    /// Open the board the hub serves: a web page showing what needs you, what runs now, and what
    /// happened, with approve, deny, stop, and message. With no hub running, serve it on its own,
    /// to look at what is kept and change the settings and prompts. Reachable from this network
    /// with the token it prints.
    Board {
        /// Keep the page on this machine (127.0.0.1) instead of the local network.
        #[arg(long)]
        local: bool,
        /// The port to serve on (7878). Without it, a board that already runs is opened instead.
        #[arg(long)]
        port: Option<u16>,
        /// Make a new token; links with the old one stop working.
        #[arg(long)]
        new_token: bool,
        /// Print the addresses of the board that is already running, and exit.
        #[arg(long)]
        link: bool,
    },
    /// Show recent pulses, or the causal chain and effects of one pulse, from the audit log; or,
    /// given a chat turn, an activation, or a task (`c-…`, `a-…`, `t-…`), the trace through the
    /// planes it is in.
    Trace {
        /// Pulse ID (RPC `agent_settled.pulse`, or from the list), or a turn, activation, or task.
        id: Option<String>,
        /// How many days of audit log to search.
        #[arg(long, default_value_t = 7)]
        days: usize,
    },
}

#[derive(Subcommand)]
pub(crate) enum TrustCommand {
    /// Load this folder's NyPi configuration from now on.
    Yes,
    /// Trust the parent folder, and with it everything under it.
    Parent,
    /// Never load this folder's NyPi configuration, and stop asking.
    No,
    /// Forget the decision for this folder.
    Forget,
}

#[derive(Subcommand)]
pub(crate) enum HubAction {
    /// Make this machine the hub, or start it again if it is stopped. Shows join requests
    /// until Ctrl-C (the hub keeps running).
    Up {
        /// The entry machines first find the hub at (`host:port`, `https://…`, or `http://host:port`).
        #[arg(long)]
        entry: Option<String>,
        /// What the hub's own machine is called.
        #[arg(long)]
        name: Option<String>,
    },
    /// Move the hub to this machine (a personal node): the hub stops its work, sends what is new
    /// since this machine's standby copy, and becomes a node of this one.
    Here {
        /// The hub is gone: take over from the standby copy, losing what it did after the copy.
        #[arg(long)]
        force: bool,
        /// With --force: do not ask.
        #[arg(long)]
        yes: bool,
    },
    /// Run the hub here in the foreground: Lucia's conversation, the place machines link to.
    Run,
    /// Stop the hub and keep all its data.
    Down,
}

#[derive(Subcommand)]
pub(crate) enum UpdateAction {
    /// Put the previous binary back.
    Rollback,
    /// Make a release signing key: the private half to a file, the public half printed.
    Keygen {
        #[arg(long, default_value = "nypi-release.key")]
        out: PathBuf,
    },
    /// Sign a release manifest: writes <manifest>.sig.
    Sign {
        manifest: PathBuf,
        /// The private key's file; else NYPI_RELEASE_SIGNING_KEY.
        #[arg(long)]
        key: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
pub(crate) enum RelayAction {
    /// Run the relay here, kept by the supervisor.
    Up {
        /// The fingerprint of the only hub key the relay takes (what nypi hub up showed).
        #[arg(long)]
        hub_key: Option<String>,
        /// Where it listens (default 127.0.0.1:7682, behind Cloudflare Tunnel or a reverse proxy).
        #[arg(long)]
        listen: Option<String>,
    },
    /// Run the relay here in the foreground.
    Run,
    /// Stop the relay.
    Down,
}

#[derive(Subcommand)]
pub(crate) enum NodeAction {
    /// Join the hub and keep this machine linked to it.
    Up {
        /// What the hub calls this machine (default: its host name).
        #[arg(long)]
        name: Option<String>,
        /// An invite code (`nypi devices invite` on the hub): admitted with no question.
        #[arg(long)]
        code: Option<String>,
        /// The entry the hub is found at (`host:port`).
        #[arg(long)]
        entry: Option<String>,
    },
    /// Run the node here in the foreground: carry out the hub's calls, under this machine's rules.
    Run,
    /// Stop the node and keep its data.
    Down,
    /// Unpair this machine: tell the hub, and forget its key and the hub.
    Leave,
}

#[derive(Subcommand)]
pub(crate) enum DevicesAction {
    /// Join requests waiting for an answer.
    Pending,
    /// Admit the request with this code.
    Admit {
        code: String,
        /// It carries out calls only, and cannot talk to the hub.
        #[arg(long)]
        exec_only: bool,
    },
    /// Refuse the request with this code.
    Refuse { code: String },
    /// Unpair the machine or browser of this name; its open links close at once.
    Remove { name: String },
    /// A one-time code for a machine nobody watches: `nypi node up --code <code>` admits it.
    Invite {
        name: String,
        #[arg(long)]
        exec_only: bool,
        /// How long it works: `30m`, `1h`, `2d`.
        #[arg(long, default_value = "1h")]
        expires: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum ReviewCommand {
    /// Ask the hub's Principal for one review now, whatever the clocks say.
    Run {
        /// Kept so older invocations still parse; a review started here is always asked for by hand.
        #[arg(long, default_value = "manual", hide = true)]
        why: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum ScheduleCommand {
    /// Add one: exactly one trigger and one action.
    Add {
        /// Once, at local "YYYY-MM-DD HH:MM" (or RFC 3339).
        #[arg(long)]
        at: Option<String>,
        /// Every this many minutes.
        #[arg(long)]
        every: Option<u64>,
        /// Every day at HH:MM.
        #[arg(long)]
        daily: Option<String>,
        /// With --daily: only these days (mon,tue,...).
        #[arg(long, value_delimiter = ',')]
        weekdays: Vec<String>,
        /// When this file changes.
        #[arg(long)]
        when_file: Option<String>,
        /// When this command succeeds (or, with --changes, when its output changes).
        #[arg(long)]
        when_command: Option<String>,
        #[arg(long)]
        changes: bool,
        /// Fire a condition every time, not once.
        #[arg(long)]
        repeat: bool,
        /// Send this notice.
        #[arg(long)]
        notify: Option<String>,
        /// Run this as a task for Lucia.
        #[arg(long)]
        prompt: Option<String>,
    },
    Cancel {
        id: String,
    },
    /// Fire whatever is due now and carry it out (for launchd or cron, when no hub runs).
    Tick,
}

#[derive(Subcommand)]
pub(crate) enum SecretsCommand {
    /// Store a secret as <scope>/<name> (for example github/lucia-bot). The value is typed
    /// unseen, or piped in; it is never an argument.
    Set { name: String },
    /// The handles and when each was set. Never a value.
    List,
    /// Remove a secret.
    Rm { name: String },
}

#[derive(Subcommand)]
pub(crate) enum PortraitCommand {
    /// A trait and the words of yours it rests on.
    Show { id: String },
    /// Remove a trait.
    Forget { id: String },
}

#[derive(Subcommand)]
pub(crate) enum MemoryCommand {
    Search {
        query: Vec<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Show the factors behind each score: relevance, importance, emotion, activation.
        #[arg(long)]
        explain: bool,
    },
    Add {
        text: Vec<String>,
        /// Comma-separated tags that help find it (synonyms, other languages, names).
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        /// fact, preference, decision, event, person, or commitment.
        #[arg(long, default_value = "fact")]
        kind: String,
    },
    /// Give every memory a vector from the active embedding source.
    Reembed,
    /// The embedding sources, and whether each can be used now.
    Model,
    Forget {
        id: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum NotifyCommand {
    /// Send a test notice to every configured channel and report which ones worked.
    Test { text: Vec<String> },
}

#[derive(Subcommand)]
pub(crate) enum GoalsCommand {
    /// Add a goal.
    Add {
        text: Vec<String>,
        /// short, medium, or long.
        #[arg(long, default_value = "short")]
        term: String,
        #[arg(long)]
        next: Option<String>,
        /// YYYY-MM-DD.
        #[arg(long)]
        due: Option<String>,
        /// The project folder the goal is about.
        #[arg(long)]
        dir: Option<String>,
    },
    Done {
        id: String,
    },
    Reopen {
        id: String,
    },
    /// Run a Global Duty Review now that takes the goals first.
    Review,
}

#[derive(Subcommand)]
pub(crate) enum AcpCommand {
    /// The agents, as the settings set them up, and which one tasks go to.
    List,
    /// Start an agent as a task would and check it works as NyPi uses it (run after it updates).
    Check {
        /// The agent: agy, or one under tasks.acpAgents; the default runner when left out.
        agent: Option<String>,
        /// Also check that it asks before writing a file and that a refusal holds.
        #[arg(long)]
        full: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum SpecialistsCommand {
    /// A specialist's profile, instructions, and recent experience.
    Show { name: String },
    /// Create a native specialist in ~/.nypi/specialists (coding agents are tasks.acpAgents).
    New {
        name: String,
        #[arg(long, default_value = "native")]
        from: String,
    },
    /// Give a specialist a task in this directory and print its answer.
    Run { name: String, task: Vec<String> },
}

#[derive(Subcommand)]
pub(crate) enum TasksCommand {
    /// Everything the ledger knows about one task.
    Show { id: String },
    /// Continue an interrupted task in its session and working directory, then print the result.
    Resume { id: String },
    /// Close a task that will not continue (it no longer counts as open).
    Cancel { id: String },
}
