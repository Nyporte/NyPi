//! What the hub makes of the commands a thread takes (decisions D72, D155). Every command comes
//! typed (`nypi_hub_proto::Command`): built so by the hub's senders in process, read once where a
//! line arrives. The shell (`shell`, decision D123) matches on it, whatever planes are behind it;
//! here is what it needs beyond the wire: a prompt that is not the user's words as the hub takes
//! it (`Sourced`), the runtime's own commands read from Pi's lines and carried out by one
//! function, `RuntimeCommand::run`, on whichever runtime the planes hold, and the hub's own
//! commands for the user's machines (`Admin`). JSON stays at the edge: records going out are
//! built, typed, in `shell` (decision D128).

use std::path::Path;

use nypi_agent::QueueMode;
use nypi_ai::{Message, ThinkingLevel};
use nypi_core::attachments::UserAttachment;
use nypi_core::place::Focus;
use nypi_core::principal::handed::Kind;
use nypi_core::pulse::{PulseId, PulseSource};
use nypi_core::runtime::Runtime;
pub use nypi_hub_proto::Hidden;
use nypi_hub_proto::{AmbientFocus, Attachment, Origin, Prompt};
use serde::Deserialize;
use serde_json::{Value, json};

/// A prompt that is not the user's words (`source` on a `prompt`): a fired schedule, a review
/// asked for by hand, material handed in. It runs as a task of its own, named for where it came
/// from, after whatever is running, unless it is the Principal's to decide (`handed`).
#[derive(Debug)]
pub(crate) struct Sourced {
    /// Its words. Only a Global Duty Review may come without any (decision D145): the review has
    /// instructions of its own, and what is handed in follows them.
    pub(crate) text: String,
    pub(crate) source: PulseSource,
    /// Where it came from, as the ledger and the records name it.
    pub(crate) origin: Option<Origin>,
    /// The pulse that led to it: the timer firing in the hub, for the causal chain.
    pub(crate) cause: Option<PulseId>,
    pub(crate) occurrence: Option<u64>,
    /// Where it works: the place its schedule or task recorded.
    pub(crate) focus: Option<Focus>,
    /// The vault note material handed in was saved as (the inbound webhook's).
    pub(crate) note: Option<String>,
}

impl Sourced {
    /// The prompt, as from `source`; why not, when it may not run.
    pub(crate) fn read(prompt: Prompt, source: Value) -> Result<Self, String> {
        let source = serde_json::from_value::<PulseSource>(source)
            .map_err(|error| format!("source is not a pulse source: {error}"))?;
        if matches!(source, PulseSource::UserInput { .. } | PulseSource::UserTyping { .. }) {
            return Err("a sourced prompt cannot claim to be the user's".into());
        }
        let Prompt { message, focus, origin, cause, note, occurrence, .. } = prompt;
        let sourced = Sourced {
            text: message,
            source,
            origin,
            occurrence,
            cause: cause.map(PulseId),
            focus: focus.map(place),
            note,
        };
        if sourced.text.trim().is_empty() && sourced.handed() != Some(Kind::Review) {
            return Err("message is required".into());
        }
        Ok(sourced)
    }

    /// What it is to the Principal when it is the Principal's to decide (decision D85): a fired
    /// schedule, material handed in, a Global Duty Review asked for by hand. None for anything
    /// else, which runs as a task.
    pub(crate) fn handed(&self) -> Option<Kind> {
        match self.origin.as_ref()? {
            Origin::Timer => Some(Kind::Schedule { occurrence: self.occurrence }),
            Origin::Inbox => Some(Kind::Material),
            Origin::Review | Origin::GoalsReview => Some(Kind::Review),
            Origin::Other(_) => None,
        }
    }
}

/// Where a command was sent from, as the place a run works at.
pub(crate) fn place(focus: AmbientFocus) -> Focus {
    Focus { device: focus.device, folder: focus.cwd.display().to_string() }
}

/// A file the user attached, as the stores name it; the shell checks it against the vault.
pub(crate) fn attachment(attached: Attachment) -> UserAttachment {
    let Attachment { path, name, mime_type, bytes } = attached;
    UserAttachment { path, name, mime_type, bytes }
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
    ("wechat-login", ""),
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
/// `update --all` (decision D98), the folder a command typed on this machine was typed in
/// (decision D153), which a personal machine's never names, and the conversation's task pool,
/// for `tasks cancel` to stop the run of the task it cancels (decision D221).
#[derive(Clone, Default)]
pub struct AdminContext {
    pub nodes: Option<std::sync::Arc<crate::nodes::Nodes>>,
    pub cwd: Option<std::path::PathBuf>,
    pub pool: Option<nypi_core::task_pool::TaskPool>,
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

/// One of Pi's runtime commands, carried out with nothing running: read from the line as it came
/// (`Command::Runtime`), by Pi's names. A value that does not read is kept as none, for the
/// command to say what it needs.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum RuntimeCommand {
    NewSession,
    SetModel {
        #[serde(default)]
        provider: String,
        #[serde(default, rename = "modelId")]
        model_id: String,
    },
    GetAvailableModels,
    SetThinkingLevel {
        #[serde(default, deserialize_with = "lenient")]
        level: Option<ThinkingLevel>,
    },
    GetAvailableThinkingLevels,
    Compact,
    SetAutoRetry {
        #[serde(default, deserialize_with = "lenient")]
        enabled: Option<bool>,
    },
    SetAutoCompaction {
        #[serde(default, deserialize_with = "lenient")]
        enabled: Option<bool>,
    },
    SetSteeringMode {
        #[serde(default, deserialize_with = "lenient")]
        mode: Option<QueueMode>,
    },
    SetFollowUpMode {
        #[serde(default, deserialize_with = "lenient")]
        mode: Option<QueueMode>,
    },
    CycleModel,
    CycleThinkingLevel,
    GetSessionStats,
    ExportHtml {
        #[serde(default, rename = "outputPath", deserialize_with = "lenient")]
        output_path: Option<String>,
    },
    SwitchSession {
        #[serde(default, rename = "sessionPath", deserialize_with = "lenient")]
        session_path: Option<String>,
    },
    Fork {
        #[serde(default, rename = "entryId", deserialize_with = "lenient")]
        entry_id: Option<String>,
    },
    Clone,
    GetForkMessages,
    GetEntries {
        #[serde(default, deserialize_with = "lenient")]
        since: Option<String>,
    },
    GetTree,
    SetSessionName {
        #[serde(default, deserialize_with = "lenient")]
        name: Option<String>,
    },
    GetMessages,
    GetLastAssistantText,
    GetCommands,
    /// None of Pi's: the shell answers that it does not know it.
    #[serde(other)]
    Unknown,
}

/// A field read as what it should be, or as none (as the hub always read Pi's fields).
fn lenient<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).ok())
}

impl RuntimeCommand {
    /// Whether it leaves the runtime on another conversation, which chat must not go on
    /// remembering as the same one.
    pub(crate) fn changes_conversation(&self) -> bool {
        matches!(
            self,
            RuntimeCommand::NewSession
                | RuntimeCommand::SwitchSession { .. }
                | RuntimeCommand::Fork { .. }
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
            RuntimeCommand::SetThinkingLevel { level: Some(level) } => {
                runtime.set_thinking(level).map(|_| None).map_err(failed)
            }
            RuntimeCommand::SetThinkingLevel { level: None } => Err("Unknown thinking level".into()),
            RuntimeCommand::Unknown => Err("Unknown command".into()),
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
            RuntimeCommand::SetAutoRetry { enabled: Some(enabled) } => {
                runtime.set_auto_retry(enabled).map(|()| None).map_err(failed)
            }
            RuntimeCommand::SetAutoCompaction { enabled: Some(enabled) } => {
                runtime.set_auto_compaction(enabled).map(|()| None).map_err(failed)
            }
            RuntimeCommand::SetAutoRetry { enabled: None } | RuntimeCommand::SetAutoCompaction { enabled: None } => {
                Err("enabled must be true or false".into())
            }
            RuntimeCommand::SetSteeringMode { mode: Some(mode) } => {
                runtime.set_queue_mode(false, mode).map(|()| None).map_err(failed)
            }
            RuntimeCommand::SetFollowUpMode { mode: Some(mode) } => {
                runtime.set_queue_mode(true, mode).map(|()| None).map_err(failed)
            }
            RuntimeCommand::SetSteeringMode { mode: None } | RuntimeCommand::SetFollowUpMode { mode: None } => {
                Err("mode must be \"all\" or \"one-at-a-time\"".into())
            }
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
            RuntimeCommand::ExportHtml { output_path } => {
                let path = runtime.export_html(output_path.as_deref()).map_err(failed)?;
                Ok(Some(json!({ "path": path })))
            }
            RuntimeCommand::SwitchSession { session_path: Some(path) } => {
                runtime.switch_session(Path::new(&path)).map_err(failed)?;
                Ok(Some(json!({ "cancelled": false })))
            }
            RuntimeCommand::SwitchSession { session_path: None } => Err("sessionPath is required".into()),
            RuntimeCommand::Fork { entry_id: Some(entry) } => {
                let text = runtime.fork(&entry).map_err(failed)?;
                Ok(Some(json!({ "text": text, "cancelled": false })))
            }
            RuntimeCommand::Fork { entry_id: None } => Err("entryId is required".into()),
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
            RuntimeCommand::GetEntries { since } => {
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
            RuntimeCommand::SetSessionName { name } => {
                runtime.set_session_name(name.as_deref().unwrap_or_default()).map(|()| None).map_err(failed)
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sourced(line: Value) -> Result<Sourced, String> {
        let request = nypi_hub_proto::Request::from_value(line).unwrap();
        let nypi_hub_proto::Command::Prompt(mut prompt) = request.command else { panic!("a prompt") };
        let source = prompt.source.take().expect("a source");
        Sourced::read(prompt, source)
    }

    fn runtime(line: Value) -> RuntimeCommand {
        serde_json::from_value(line).unwrap()
    }

    #[test]
    fn a_prompt_nobody_typed_is_taken_for_what_it_is() {
        let forged =
            sourced(json!({ "type": "prompt", "message": "x", "source": { "type": "userInput", "channel": "cli" } }));
        assert!(matches!(forged, Err(why) if why.contains("cannot claim")));
        // Only a Global Duty Review asked for by hand may come without words (decision D145).
        let review =
            |origin: &str| json!({ "type": "prompt", "message": "", "source": { "type": "dmn" }, "origin": origin });
        for origin in ["dmn", "goals"] {
            let asked = sourced(review(origin)).unwrap();
            assert_eq!((asked.text.as_str(), asked.handed()), ("", Some(Kind::Review)), "{origin}");
        }
        assert!(matches!(sourced(review("timer")), Err(why) if why == "message is required"));
        // What is the Principal's to decide is told by its origin, read once.
        let fired = sourced(json!({ "type": "prompt", "message": "Check", "source": { "type": "timer", "schedule": "s-1" },
                                    "origin": "timer", "cause": "p-1", "focus": { "device": "mini", "cwd": "/srv/app" } }))
        .unwrap();
        assert_eq!(fired.handed(), Some(Kind::Schedule { occurrence: None }));
        assert_eq!(
            (fired.cause, fired.focus.unwrap().to_string()),
            (Some(PulseId("p-1".into())), "/srv/app on mini".into())
        );
        let filed = json!({ "type": "prompt", "message": "File it", "source": { "type": "dmn" }, "origin": "inbox" });
        assert_eq!(sourced(filed).unwrap().handed(), Some(Kind::Material));
        let other = json!({ "type": "prompt", "message": "x", "source": { "type": "dmn" }, "origin": "later" });
        assert_eq!(sourced(other).unwrap().handed(), None, "a task, not the Principal's");
    }

    #[test]
    fn the_runtimes_commands_are_read_by_pis_names() {
        assert!(matches!(
            runtime(json!({ "type": "set_follow_up_mode", "mode": "all" })),
            RuntimeCommand::SetFollowUpMode { mode: Some(QueueMode::All) }
        ));
        // A value that does not read is none, for the command to say what it needs.
        assert!(matches!(
            runtime(json!({ "type": "set_steering_mode", "mode": "sideways" })),
            RuntimeCommand::SetSteeringMode { mode: None }
        ));
        assert!(matches!(
            runtime(json!({ "type": "set_thinking_level", "level": "high" })),
            RuntimeCommand::SetThinkingLevel { level: Some(ThinkingLevel::High) }
        ));
        assert!(matches!(
            runtime(json!({ "type": "set_auto_retry", "enabled": "yes" })),
            RuntimeCommand::SetAutoRetry { enabled: None }
        ));
        assert!(matches!(
            runtime(json!({ "type": "set_model", "provider": "faux", "modelId": "faux-1" })),
            RuntimeCommand::SetModel { provider, model_id } if provider == "faux" && model_id == "faux-1"
        ));
        assert!(matches!(runtime(json!({ "type": "fork" })), RuntimeCommand::Fork { entry_id: None }));
        assert!(matches!(runtime(json!({ "type": "nonsense", "x": 1 })), RuntimeCommand::Unknown));
        assert!(RuntimeCommand::Clone.changes_conversation() && !RuntimeCommand::GetTree.changes_conversation());
    }
}
