//! The commands a thread of the hub takes, typed once where they arrive (decision D72). An
//! interface sends one JSON object per line (Pi's RPC command records, plus NyPi's own); `parse`
//! turns it into a `HubCommand`, and the hub's one protocol shell (`shell`, decision D123)
//! handles it, whatever planes are behind it. The runtime's own commands (models, the session
//! tree, compaction, statistics) are carried out by one function, `RuntimeCommand::run`, on
//! whichever runtime the planes hold: directly between runs, or on the worker once it is idle.
//! JSON stays at the edge: records going out are built, typed, in `shell` (decision D128).

use std::path::Path;

use nypi_agent::QueueMode;
use nypi_ai::{Message, ThinkingLevel};
use nypi_core::place::Focus;
use nypi_core::runtime::Runtime;
use serde_json::{Value, json};

/// How a prompt sent while a run is under way joins it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Behavior {
    /// Into the next turn.
    Steer,
    /// When the run would otherwise end.
    FollowUp,
}

/// A prompt that is not the user's own words: a fired schedule, a review asked for by hand, a
/// module's (`"source"` on a `prompt` command). It runs as a task of its own, named for where it
/// came from, after whatever is running, unless it is the Principal's to decide.
#[derive(Debug)]
pub(crate) struct Sourced {
    /// Its words. Only a Global Duty Review may come without any (decision D145): the review has
    /// instructions of its own, and what is handed in follows them.
    pub(crate) text: String,
    pub(crate) source: nypi_core::pulse::PulseSource,
    /// The task's origin in the ledger (`timer`, `goals`), when it differs from the front end's.
    pub(crate) origin: Option<String>,
    /// The pulse that led to it (`"cause"`): the timer firing in the hub, for the causal chain.
    pub(crate) cause: Option<nypi_core::pulse::PulseId>,
    /// Where it works (`"focus"`): the place its schedule or task recorded.
    pub(crate) focus: Option<Focus>,
    /// The vault note material handed in was saved as (`"note"`, the inbound webhook's).
    pub(crate) note: Option<String>,
}

impl Sourced {
    pub(crate) fn read(command: &Value) -> Result<Self, String> {
        use nypi_core::pulse::PulseSource;
        let source = serde_json::from_value::<PulseSource>(command["source"].clone())
            .map_err(|error| format!("source is not a pulse source: {error}"))?;
        if matches!(source, PulseSource::UserInput { .. } | PulseSource::UserTyping { .. }) {
            return Err("a sourced prompt cannot claim to be the user's".into());
        }
        let text = command["message"].as_str().unwrap_or_default().to_string();
        let origin = command["origin"].as_str().map(str::to_string);
        if text.trim().is_empty() && !nypi_core::principal::handed::asks_review(origin.as_deref()) {
            return Err("message is required".into());
        }
        let cause = command["cause"].as_str().map(|id| nypi_core::pulse::PulseId(id.to_string()));
        Ok(Sourced {
            text,
            source,
            origin,
            cause,
            focus: focus_of(command),
            note: command["note"].as_str().map(str::to_string),
        })
    }
}

/// One command, as the shell handles it.
#[derive(Debug)]
pub(crate) enum HubCommand {
    /// The owner's words, and where they were when they said them (decision D79).
    Prompt {
        text: String,
        behavior: Option<Behavior>,
        focus: Option<Focus>,
        /// What the user attached (decision D141), by vault path; why not, when the line's list
        /// does not read. The shell checks each against the vault before anything is said.
        attachments: Result<Vec<nypi_core::attachments::UserAttachment>, String>,
    },
    /// A prompt that is not the owner's words (`"source"`): a fired schedule, a review asked for.
    Sourced(Result<Sourced, String>),
    Steer(String),
    FollowUp(String),
    ClearQueue,
    Abort,
    AbortRetry,
    AbortBash,
    /// The user's own shell command (`bash`), shown to the model unless excluded.
    Bash {
        command: Option<String>,
        exclude: bool,
        /// Where its sender is: the command runs there.
        focus: Option<Focus>,
    },
    Answer {
        id: String,
        approved: bool,
        reason: Option<String>,
    },
    /// The draft being typed, for recall.
    Typing(String),
    GetState,
    Runtime(RuntimeCommand),
    /// One of the hub's own commands (decision D96), on a connection of its own: from a personal
    /// machine's talk link (`daemon/remote.rs`) or this machine's socket (decision D153), run
    /// before anything reaches the conversation; a loop that gets one refuses it. `cwd` is the
    /// folder it was typed in, read only from this machine's socket.
    Admin {
        argv: Vec<String>,
        input: Option<Hidden>,
        cwd: Option<std::path::PathBuf>,
    },
    Unknown,
}

/// What an admin command reads in place of a terminal (the value of `secrets set`): never shown,
/// not even by `Debug`.
#[derive(Clone)]
pub struct Hidden(pub String);

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hidden(..)")
    }
}

/// The hub's commands a personal machine may have run on the hub (decision D96), by the name
/// after `nypi`. Each runs there with the same code as on the hub, its text sent back.
///
/// This and `NOT_CARRIED` are the one table of what is carried. Between them they name every
/// command `nypi` has, each once: a new one is put in one of the two, or `nypi-cli`'s
/// `every_command_is_carried_or_not` fails.
pub const ADMIN_COMMANDS: &[&str] = &[
    "tasks",
    "goals",
    "memory",
    "portrait",
    "schedule",
    "specialists",
    "reflections",
    "review",
    "notices",
    "trace",
    "eval",
    "devices",
    "secrets",
    "update",
];

/// What is not carried, as (command, subcommand). A whole command (no subcommand) is about the
/// machine it is typed on, or talks to the hub in another way; a subcommand of one of
/// `ADMIN_COMMANDS` starts a run of its own, or works on that machine rather than the stores.
pub const NOT_CARRIED: &[(&str, &str)] = &[
    ("acp", ""),
    ("attach", ""),
    ("board", ""),
    ("hub", ""),
    ("mcp-bridge", ""),
    ("models", ""),
    ("node", ""),
    ("notify", ""),
    ("relay", ""),
    ("rpc", ""),
    ("send", ""),
    ("sessions", ""),
    ("status", ""),
    ("supervisor", ""),
    ("trust", ""),
    ("goals", "review"),
    ("memory", "model"),
    ("review", "run"),
    ("specialists", "run"),
    ("tasks", "resume"),
    ("update", "keygen"),
    ("update", "rollback"),
    ("update", "sign"),
];

/// The names a command had before, each with the one it has now. A machine whose program is
/// older sends the old word, and a hand still types it: both reach the command (the program
/// keeps each as a hidden alias, which `nypi-cli`'s `every_command_is_carried_or_not` holds).
/// `nypi dmn` is `nypi review` since decision D149.
pub const OLDER_NAMES: &[(&str, &str)] = &[("dmn", "review")];

/// The command `word` names, by its own name or one it had before.
pub fn command_named(word: &str) -> &str {
    OLDER_NAMES.iter().find(|(older, _)| *older == word).map_or(word, |(_, now)| now)
}

/// Whether `argv` (the words after `nypi`) may be a command the hub runs for a personal machine,
/// with what it needs: why not, when it is not.
///
/// A first filter only, on words by position: it turns away what is plainly not one of the hub's
/// commands before anything is parsed. The check that counts is the program's own, on the
/// command as parsed (`Admin`): a flag put between these words (`specialists --no-session
/// run`) slips past this one, never past that.
pub fn admin_allowed(argv: &[String], input: bool) -> Result<(), String> {
    let first = command_named(argv.first().map(String::as_str).unwrap_or_default());
    if !ADMIN_COMMANDS.contains(&first) {
        return Err(format!("`nypi {first}` is not one of the hub's commands; it runs on the machine it is about"));
    }
    let second = argv.get(1).map(String::as_str).unwrap_or_default();
    if NOT_CARRIED.contains(&(first, second)) {
        return Err(format!("`nypi {first} {second}` runs on the hub itself, not from another machine"));
    }
    if first == "eval" && !argv.iter().any(|word| word == "--list") {
        return Err("a benchmark run uses this machine's model keys: run it here, or on the hub".into());
    }
    if first == "secrets" && second == "set" && !input {
        return Err("`secrets set` sends the value it read on this machine".into());
    }
    // Plain `nypi update` is about the machine it is typed on; the hub updates others (D98).
    if first == "update" && !argv.iter().any(|word| word == "--all" || word == "--node" || word.starts_with("--node="))
    {
        return Err("`nypi update` updates the machine it is typed on; --node <name> or --all go to the hub".into());
    }
    Ok(())
}

/// What the hub gives a command it runs: the register of its nodes, for `update --node` and
/// `update --all` (decision D98), and the folder a command typed on this machine was typed in
/// (decision D153), which a personal machine's never names.
#[derive(Clone, Default)]
pub struct AdminContext {
    pub nodes: Option<std::sync::Arc<crate::nodes::Nodes>>,
    pub cwd: Option<std::path::PathBuf>,
}

/// How the hub runs an admin command: the program registers it at start (it holds the
/// commands' code), with the hub's NyPi home. Its text and exit code. It parses `argv` and
/// refuses, on the parsed command, whatever may not be carried (decision D96): this crate cannot
/// see the program's commands, so that judgement is the runner's.
pub type AdminRunner = std::sync::Arc<
    dyn Fn(
            nypi_core::config::Paths,
            Vec<String>,
            Option<Hidden>,
            AdminContext,
        ) -> futures::future::BoxFuture<'static, (String, i32)>
        + Send
        + Sync,
>;

/// How this hub runs its commands for the user (decision D96), handed to it by the program that
/// starts it (decision D128): this crate cannot see the program's commands. Without a runner
/// the hub runs none.
#[derive(Clone, Default)]
pub struct Admin(Option<AdminRunner>);

impl Admin {
    pub fn new(runner: AdminRunner) -> Admin {
        Admin(Some(runner))
    }

    /// Run an admin command with the hub's home `paths`, after `admin_allowed`.
    pub async fn run(
        &self,
        paths: &nypi_core::config::Paths,
        argv: Vec<String>,
        input: Option<Hidden>,
        context: AdminContext,
    ) -> (String, i32) {
        match &self.0 {
            Some(runner) => runner(paths.clone(), argv, input, context).await,
            None => ("this hub cannot run commands for other machines".into(), 1),
        }
    }

    /// One command as the hub answers it, from wherever it came (its own socket, a personal
    /// machine's talk link): checked by `admin_allowed`, run only when `may_run` (the asker is
    /// the user's own), its text and exit code.
    pub async fn answer(
        &self,
        paths: &nypi_core::config::Paths,
        argv: Vec<String>,
        input: Option<Hidden>,
        context: AdminContext,
        may_run: bool,
    ) -> (String, i32) {
        match admin_allowed(&argv, input.is_some()) {
            Ok(()) if may_run => self.run(paths, argv, input, context).await,
            Ok(()) => ("the hub's commands are for the user's own machines".to_string(), 1),
            Err(why) => (why, 2),
        }
    }
}

/// A command the runtime itself carries out, with nothing running.
#[derive(Debug)]
pub(crate) enum RuntimeCommand {
    NewSession,
    SetModel { provider: String, model_id: String },
    GetAvailableModels,
    SetThinkingLevel(Option<ThinkingLevel>),
    GetAvailableThinkingLevels,
    Compact,
    SetAutoRetry(Option<bool>),
    SetAutoCompaction(Option<bool>),
    SetQueueMode { follow_up: bool, mode: Option<QueueMode> },
    CycleModel,
    CycleThinkingLevel,
    GetSessionStats,
    ExportHtml(Option<String>),
    SwitchSession(Option<String>),
    Fork(Option<String>),
    Clone,
    GetForkMessages,
    GetEntries(Option<String>),
    GetTree,
    SetSessionName(String),
    GetMessages,
    GetLastAssistantText,
    GetCommands,
}

impl RuntimeCommand {
    /// Whether it leaves the runtime on another conversation, which chat must not go on
    /// remembering as the same one.
    pub(crate) fn changes_conversation(&self) -> bool {
        matches!(
            self,
            RuntimeCommand::NewSession
                | RuntimeCommand::SwitchSession(_)
                | RuntimeCommand::Fork(_)
                | RuntimeCommand::Clone
        )
    }

    /// Carry it out; the response's data, or the error the interface is told.
    pub(crate) async fn run(self, runtime: &mut Runtime) -> Result<Option<Value>, String> {
        let failed = |error: anyhow::Error| format!("{error:#}");
        match self {
            RuntimeCommand::NewSession => {
                runtime.new_session().map_err(failed)?;
                Ok(Some(json!({ "cancelled": false })))
            }
            RuntimeCommand::SetModel { provider, model_id } => {
                match runtime.set_model(&format!("{provider}/{model_id}")) {
                    Ok(()) => Ok(Some(json!(runtime.model()))),
                    Err(_) => Err(format!("Model not found: {provider}/{model_id}")),
                }
            }
            RuntimeCommand::GetAvailableModels => {
                // One reading of the keys for the whole catalog (decision D126).
                let auth = nypi_ai::auth::AuthSnapshot::read(&runtime.paths.auth());
                let models: Vec<_> = runtime.registry.all().iter().filter(|m| auth.model_key(m).is_some()).collect();
                Ok(Some(json!({ "models": models })))
            }
            RuntimeCommand::SetThinkingLevel(Some(level)) => runtime.set_thinking(level).map(|_| None).map_err(failed),
            RuntimeCommand::SetThinkingLevel(None) => Err("Unknown thinking level".into()),
            RuntimeCommand::GetAvailableThinkingLevels => {
                let levels: Vec<&str> =
                    runtime.model().supported_thinking_levels().iter().map(|l| l.as_str()).collect();
                Ok(Some(json!({ "levels": levels })))
            }
            RuntimeCommand::Compact => {
                let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
                runtime.compact("rpc", &tx).await.map_err(failed)?;
                Ok(Some(json!({ "messageCount": runtime.agent.messages.len() })))
            }
            RuntimeCommand::SetAutoRetry(Some(enabled)) => {
                runtime.set_auto_retry(enabled).map(|()| None).map_err(failed)
            }
            RuntimeCommand::SetAutoCompaction(Some(enabled)) => {
                runtime.set_auto_compaction(enabled).map(|()| None).map_err(failed)
            }
            RuntimeCommand::SetAutoRetry(None) | RuntimeCommand::SetAutoCompaction(None) => {
                Err("enabled must be true or false".into())
            }
            RuntimeCommand::SetQueueMode { follow_up, mode: Some(mode) } => {
                runtime.set_queue_mode(follow_up, mode).map(|()| None).map_err(failed)
            }
            RuntimeCommand::SetQueueMode { mode: None, .. } => Err("mode must be \"all\" or \"one-at-a-time\"".into()),
            RuntimeCommand::CycleModel => {
                let cycled = runtime.cycle_model().map_err(failed)?;
                Ok(Some(cycled.map_or(Value::Null, |(model, level, scoped)| {
                    json!({ "model": model, "thinkingLevel": level.as_str(), "isScoped": scoped })
                })))
            }
            RuntimeCommand::CycleThinkingLevel => {
                let level = runtime.cycle_thinking().map_err(failed)?;
                Ok(Some(level.map_or(Value::Null, |l| json!({ "level": l.as_str() }))))
            }
            RuntimeCommand::GetSessionStats => Ok(Some(json!(runtime.session_stats()))),
            RuntimeCommand::ExportHtml(path) => {
                let path = runtime.export_html(path.as_deref()).map_err(failed)?;
                Ok(Some(json!({ "path": path })))
            }
            RuntimeCommand::SwitchSession(Some(path)) => {
                runtime.switch_session(Path::new(&path)).map_err(failed)?;
                Ok(Some(json!({ "cancelled": false })))
            }
            RuntimeCommand::SwitchSession(None) => Err("sessionPath is required".into()),
            RuntimeCommand::Fork(Some(entry)) => {
                let text = runtime.fork(&entry).map_err(failed)?;
                Ok(Some(json!({ "text": text, "cancelled": false })))
            }
            RuntimeCommand::Fork(None) => Err("entryId is required".into()),
            RuntimeCommand::Clone => {
                runtime.clone_session().map_err(failed)?;
                Ok(Some(json!({ "cancelled": false })))
            }
            RuntimeCommand::GetForkMessages => {
                let messages: Vec<Value> = runtime
                    .fork_messages()
                    .into_iter()
                    .map(|(entry, text)| json!({ "entryId": entry, "text": text }))
                    .collect();
                Ok(Some(json!({ "messages": messages })))
            }
            RuntimeCommand::GetEntries(since) => {
                let (entries, leaf) = runtime.session_entries(since.as_deref()).map_err(failed)?;
                Ok(Some(json!({ "entries": entries, "leafId": leaf })))
            }
            RuntimeCommand::GetTree => {
                let (tree, leaf) = runtime.session_tree();
                // Built by hand: `json!` would copy the tree, recursively.
                let mut data = serde_json::Map::new();
                data.insert("tree".into(), Value::Array(tree));
                data.insert("leafId".into(), json!(leaf));
                Ok(Some(Value::Object(data)))
            }
            RuntimeCommand::SetSessionName(name) => runtime.set_session_name(&name).map(|()| None).map_err(failed),
            RuntimeCommand::GetMessages => Ok(Some(json!({ "messages": runtime.agent.messages }))),
            RuntimeCommand::GetLastAssistantText => {
                let text = runtime.agent.messages.iter().rev().find_map(|m| match m {
                    Message::Assistant(a) if !a.text().trim().is_empty() => Some(a.text()),
                    _ => None,
                });
                Ok(Some(json!({ "text": text })))
            }
            RuntimeCommand::GetCommands => {
                let mut commands: Vec<Value> = runtime
                    .skills
                    .iter()
                    .map(|s| json!({ "name": format!("skill:{}", s.name), "description": s.description, "source": "skill" }))
                    .collect();
                commands.extend(runtime.mcp_prompts().iter().map(|p| {
                    json!({
                        "name": format!("mcp:{}:{}", p.server, p.name),
                        "description": p.description,
                        "source": "mcp",
                        "arguments": p.arguments,
                    })
                }));
                Ok(Some(json!({ "commands": commands })))
            }
        }
    }
}

fn text(command: &Value, key: &str) -> Option<String> {
    command[key].as_str().map(str::to_string)
}

/// Where a command was sent from (`"focus"`, nypi-hub-proto), as the place a run works at.
pub(crate) fn focus_of(command: &Value) -> Option<Focus> {
    let focus: nypi_hub_proto::AmbientFocus = serde_json::from_value(command.get("focus")?.clone()).ok()?;
    Some(Focus { device: focus.device, folder: focus.cwd.display().to_string() })
}

/// What a prompt's line says the user attached (`"attachments"`, decision D141): none when it says
/// nothing, and why not when what it says does not read as a list of them.
fn attachments_of(command: &Value) -> Result<Vec<nypi_core::attachments::UserAttachment>, String> {
    match command.get("attachments") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(list) => serde_json::from_value(list.clone())
            .map_err(|error| format!("attachments is a list of {{ path, name }}: {error}")),
    }
}

/// The command in a record an interface sent. Its `type` is the name a response repeats.
pub(crate) fn parse(command: &Value) -> HubCommand {
    let kind = command["type"].as_str().unwrap_or_default();
    let message = || text(command, "message").unwrap_or_default();
    match kind {
        "prompt" if command.get("source").is_some() => HubCommand::Sourced(Sourced::read(command)),
        "prompt" => HubCommand::Prompt {
            text: message(),
            behavior: match command["streamingBehavior"].as_str() {
                Some("steer") => Some(Behavior::Steer),
                Some("followUp") => Some(Behavior::FollowUp),
                _ => None,
            },
            focus: focus_of(command),
            attachments: attachments_of(command),
        },
        "steer" => HubCommand::Steer(message()),
        "follow_up" => HubCommand::FollowUp(message()),
        "clear_queue" => HubCommand::ClearQueue,
        "abort" => HubCommand::Abort,
        "abort_retry" => HubCommand::AbortRetry,
        "abort_bash" => HubCommand::AbortBash,
        "bash" => HubCommand::Bash {
            command: text(command, "command"),
            exclude: command["excludeFromContext"].as_bool().unwrap_or(false),
            focus: focus_of(command),
        },
        "approval_response" => HubCommand::Answer {
            id: text(command, "id").unwrap_or_default(),
            approved: command["approved"].as_bool() == Some(true),
            reason: text(command, "reason"),
        },
        "typing" => HubCommand::Typing(text(command, "text").unwrap_or_default()),
        "get_state" => HubCommand::GetState,
        "admin" => HubCommand::Admin {
            argv: command["argv"]
                .as_array()
                .map(|words| words.iter().filter_map(|word| word.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
            input: text(command, "input").map(Hidden),
            cwd: text(command, "cwd").map(Into::into),
        },
        _ => match runtime_command(kind, command) {
            Some(command) => HubCommand::Runtime(command),
            None => HubCommand::Unknown,
        },
    }
}

fn runtime_command(kind: &str, command: &Value) -> Option<RuntimeCommand> {
    let enabled = || command["enabled"].as_bool();
    Some(match kind {
        "new_session" => RuntimeCommand::NewSession,
        "set_model" => RuntimeCommand::SetModel {
            provider: text(command, "provider").unwrap_or_default(),
            model_id: text(command, "modelId").unwrap_or_default(),
        },
        "get_available_models" => RuntimeCommand::GetAvailableModels,
        "set_thinking_level" => {
            RuntimeCommand::SetThinkingLevel(command["level"].as_str().and_then(ThinkingLevel::parse))
        }
        "get_available_thinking_levels" => RuntimeCommand::GetAvailableThinkingLevels,
        "compact" => RuntimeCommand::Compact,
        "set_auto_retry" => RuntimeCommand::SetAutoRetry(enabled()),
        "set_auto_compaction" => RuntimeCommand::SetAutoCompaction(enabled()),
        "set_steering_mode" | "set_follow_up_mode" => RuntimeCommand::SetQueueMode {
            follow_up: kind == "set_follow_up_mode",
            mode: serde_json::from_value::<QueueMode>(command["mode"].clone()).ok(),
        },
        "cycle_model" => RuntimeCommand::CycleModel,
        "cycle_thinking_level" => RuntimeCommand::CycleThinkingLevel,
        "get_session_stats" => RuntimeCommand::GetSessionStats,
        "export_html" => RuntimeCommand::ExportHtml(text(command, "outputPath")),
        "switch_session" => RuntimeCommand::SwitchSession(text(command, "sessionPath")),
        "fork" => RuntimeCommand::Fork(text(command, "entryId")),
        "clone" => RuntimeCommand::Clone,
        "get_fork_messages" => RuntimeCommand::GetForkMessages,
        "get_entries" => RuntimeCommand::GetEntries(text(command, "since")),
        "get_tree" => RuntimeCommand::GetTree,
        "set_session_name" => RuntimeCommand::SetSessionName(text(command, "name").unwrap_or_default()),
        "get_messages" => RuntimeCommand::GetMessages,
        "get_last_assistant_text" => RuntimeCommand::GetLastAssistantText,
        "get_commands" => RuntimeCommand::GetCommands,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_become_commands_once_at_the_edge() {
        let prompt = parse(&json!({ "type": "prompt", "message": "hi", "streamingBehavior": "followUp" }));
        assert!(
            matches!(prompt, HubCommand::Prompt { text, behavior: Some(Behavior::FollowUp), focus: None, attachments: Ok(none) } if text == "hi" && none.is_empty())
        );
        // What the user attached comes by vault path (decision D141); a list that does not read is
        // refused, never taken for none.
        let attached = parse(&json!({ "type": "prompt", "message": "", "attachments": [
            { "path": "attachments/shot.png", "name": "shot.png", "mimeType": "image/png", "bytes": 12 }
        ] }));
        let HubCommand::Prompt { attachments: Ok(attachments), text, .. } = attached else { panic!("a prompt") };
        assert_eq!((text.as_str(), attachments.len(), attachments[0].path.as_str()), ("", 1, "attachments/shot.png"));
        let broken = parse(&json!({ "type": "prompt", "message": "x", "attachments": "attachments/shot.png" }));
        assert!(matches!(broken, HubCommand::Prompt { attachments: Err(_), .. }));
        let from = json!({ "type": "prompt", "message": "hi", "focus": { "device": "mini", "cwd": "/srv/app" } });
        let HubCommand::Prompt { focus: Some(focus), .. } = parse(&from) else { panic!("a prompt with its focus") };
        assert_eq!(focus.to_string(), "/srv/app on mini");
        let forged =
            parse(&json!({ "type": "prompt", "message": "x", "source": { "type": "userInput", "channel": "cli" } }));
        assert!(matches!(forged, HubCommand::Sourced(Err(why)) if why.contains("cannot claim")));
        // Only a Global Duty Review asked for by hand may come without words (decision D145).
        let review =
            |origin: &str| json!({ "type": "prompt", "message": "", "source": { "type": "dmn" }, "origin": origin });
        for origin in ["dmn", "goals"] {
            assert!(
                matches!(parse(&review(origin)), HubCommand::Sourced(Ok(sourced)) if sourced.text.is_empty()),
                "{origin}"
            );
        }
        assert!(matches!(parse(&review("timer")), HubCommand::Sourced(Err(why)) if why == "message is required"));
        let answer = parse(&json!({ "type": "approval_response", "id": "a1b2", "approved": true }));
        assert!(matches!(answer, HubCommand::Answer { id, approved: true, reason: None } if id == "a1b2"));
        assert!(matches!(
            parse(&json!({ "type": "set_follow_up_mode", "mode": "all" })),
            HubCommand::Runtime(RuntimeCommand::SetQueueMode { follow_up: true, mode: Some(QueueMode::All) })
        ));
        assert!(matches!(parse(&json!({ "type": "fork" })), HubCommand::Runtime(RuntimeCommand::Fork(None))));
        assert!(matches!(parse(&json!({ "type": "nonsense" })), HubCommand::Unknown));
        assert!(RuntimeCommand::Clone.changes_conversation() && !RuntimeCommand::GetTree.changes_conversation());
    }
}
