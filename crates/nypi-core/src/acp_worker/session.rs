//! What every ACP session NyPi opens goes through, the Principal's (decision D137) and a task's
//! (decision D109) alike, `nypi acp check` included for the first step: `initialize`, one body
//! and one version check for all (decision D156); `session/new`, sent again when an agent that is still running failed it
//! for a moment, then the model and the thinking level the settings name, set as far as the agent
//! offers them, and the name of what the session then runs on.
//!
//! An agent offers models in one of two ways, or both (agy 1.5 does both):
//! - `configOptions`: an option of category `model` (`gemini-4-neon`) beside one of category
//!   `thought_level` (`high`, `xhigh`), each set with `session/set_config_option`;
//! - `models.availableModels`: ids set with `session/set_model`, whose names may carry the level
//!   (`gemini-4-neon-xhigh`).
//!
//! A model named among the option's values is set there, and the thinking level after it. One named
//! only in the list is set with `session/set_model`; when its id ends in a level the agent offers,
//! the user chose that level with it, and the thinking setting does not undo it.
//!
//! Each plane names a level per harness (decision D219): a task's in its agent's profile
//! (`tasks.agy.thinking`), the Principal's in `principal.runnerThinking`, else `principal.thinking`.

use std::time::Duration;

use nypi_ai::ThinkingLevel;
use serde_json::{Value, json};

use crate::acp::{AcpClient, RequestError};
use crate::config::{AcpAgentSettings, Settings};

/// How long an agent may take to end a prompt after it was asked to cancel it, before its session
/// is given up: a task's and the Principal's alike.
pub(crate) const CANCEL_GRACE: Duration = Duration::from_secs(10);

/// How many times `session/new` is sent at most.
const NEW_SESSION_TRIES: u32 = 3;
/// The pause before it is sent again, longer each time. All of it is within the startup timeout
/// every caller holds the opening to.
const NEW_SESSION_PAUSE: Duration = Duration::from_millis(250);

/// JSON-RPC's codes for a request that is wrong, and ACP's for an agent that is not signed in:
/// asked again, the agent would say the same.
const REFUSALS: [i64; 4] = [-32600, -32601, -32602, -32000];

/// Send `initialize` as NyPi always does: protocol version 1, no file system or terminal of
/// NyPi's own (the agent uses its own tools, inside NyPi's sandbox), and who the client is. The
/// agent's answer, its version not looked at yet.
pub(crate) async fn initialize(client: &AcpClient) -> Result<Value, RequestError> {
    client
        .request_with_code(
            "initialize",
            json!({
                "protocolVersion": super::PROTOCOL_VERSION,
                "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                "clientInfo": { "name": "nypi", "version": env!("CARGO_PKG_VERSION") },
            }),
        )
        .await
}

/// The protocol version an answer to `initialize` names; 0 when it names none.
pub(crate) fn version_of(answer: &Value) -> u64 {
    answer["protocolVersion"].as_u64().unwrap_or(0)
}

/// `initialize`, and the agent `agent` speaks NyPi's version of the protocol: its answer, or why
/// a session cannot be opened with it.
pub(crate) async fn handshake(client: &AcpClient, agent: &str) -> Result<Value, RequestError> {
    let answer = initialize(client).await.map_err(|mut error| {
        error.message = format!("{agent} did not start its protocol: {}", error.message);
        error
    })?;
    match version_of(&answer) {
        super::PROTOCOL_VERSION => Ok(answer),
        version => Err(RequestError {
            dispatch: crate::acp::Dispatch::Answered,
            code: None,
            message: format!("{agent} speaks ACP version {version}; NyPi speaks version {}", super::PROTOCOL_VERSION),
        }),
    }
}

/// A session the agent opened.
pub(crate) struct NewSession {
    pub(crate) answer: Value,
    /// What it failed with before, each time it was sent again. Not scrubbed.
    pub(crate) passed: Vec<String>,
}

/// What is said of a session whose agent advertised a model catalog with no model in it.
const EMPTY_CATALOG: &str = "the agent advertised a model catalog with no models in it";

/// Send `session/new`; again, after a pause, when the agent failed it for a moment and is still
/// running (agy fails one now and then while another program holds its new database). A refusal,
/// or an agent that has ended, is not asked again: the error is how it ended.
///
/// A session whose agent advertises a model catalog that holds no model (a harness whose own
/// model list failed to load as it started) is not a session to prompt: it is closed and asked
/// for again within the same tries, and fails as a session that could not be opened, so every
/// caller (a task, the Principal, discovery, `nypi acp check`) moves on before any prompt.
pub(crate) async fn new_session(client: &AcpClient, params: Value) -> Result<NewSession, RequestError> {
    new_session_paced(client, params, NEW_SESSION_PAUSE).await
}

async fn new_session_paced(client: &AcpClient, params: Value, pause: Duration) -> Result<NewSession, RequestError> {
    let mut passed = Vec::new();
    let mut tries = 1;
    loop {
        let (error, may_pass) = match client.request_with_code("session/new", params.clone()).await {
            Ok(answer) if !catalog_is_empty(&answer) => return Ok(NewSession { answer, passed }),
            Ok(answer) => {
                // A multi-session program (the Principal's warm agent) keeps what is not closed.
                if let Some(id) = answer["sessionId"].as_str().filter(|id| !id.is_empty()) {
                    client.request_unheard("session/close", json!({ "sessionId": id }));
                }
                let dispatch = crate::acp::Dispatch::Answered;
                (RequestError { dispatch, code: None, message: EMPTY_CATALOG.into() }, true)
            }
            Err(error) => {
                let may_pass = passing(&error);
                (error, may_pass)
            }
        };
        if tries >= NEW_SESSION_TRIES || !may_pass || !client.is_alive() {
            return Err(error);
        }
        tokio::time::sleep(pause * tries).await;
        // Ended meanwhile: what it last said is more use than the end of its connection.
        if !client.is_alive() {
            return Err(error);
        }
        passed.push(error.message);
        tries += 1;
    }
}

/// Whether `answer` (to `session/new`) advertises a model catalog, as a `models` object or a
/// `configOptions` entry of category `model`, and names no model anywhere in it: no listed id,
/// no option value, and no current one. An agent that advertises no catalog chooses its model
/// itself, and is not this.
fn catalog_is_empty(answer: &Value) -> bool {
    let offer = Offer::of(answer);
    let model = offer.option("model");
    let advertised = answer["models"].is_object() || model.is_some();
    advertised
        && offer.available.is_empty()
        && offer.current.is_none()
        && model.is_none_or(|option| offered(option).is_empty() && offer.value("model").is_none())
}

/// Whether an error may pass: the agent answered it (a connection that ended has no code), and it
/// is neither a request it refuses nor a sign-in it wants.
fn passing(error: &RequestError) -> bool {
    let Some(code) = error.code else { return false };
    let said = error.message.to_ascii_lowercase();
    let signing_in =
        ["auth", "sign in", "signed in", "log in", "logged in", "login"].iter().any(|word| said.contains(word));
    super::availability::rpc_refusal(Some(code)).is_none() && !REFUSALS.contains(&code) && !signing_in
}

/// What the settings ask of a session, and which settings asked it, for what is said when the agent
/// does not offer it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionWants {
    /// The agent's own model id, as it names it; what it chooses itself without one.
    pub model: Option<String>,
    pub model_setting: String,
    pub thinking: Option<ThinkingLevel>,
    pub thinking_setting: String,
    /// The level is the plane's own (the Principal's slot always names one), not one the user
    /// wrote for this agent: an agent that offers no levels is left to its own without a word.
    pub thinking_by_default: bool,
    /// What the settings say that NyPi cannot read (a thinking level it does not know).
    pub unreadable: Vec<String>,
}

impl SessionWants {
    /// What a task asks of the agent `name` (`tasks.agy`, `tasks.codex`, or one under `tasks.acpAgents`).
    pub fn for_task(name: &str, profile: &AcpAgentSettings) -> SessionWants {
        let at = match name {
            "agy" | "codex" => format!("tasks.{name}"),
            other => format!("tasks.acpAgents.{other}"),
        };
        let thinking_setting = format!("{at}.thinking");
        let (thinking, unreadable) = level_of(named(&profile.thinking), &thinking_setting);
        SessionWants {
            model: named(&profile.model),
            model_setting: format!("{at}.model"),
            thinking,
            thinking_setting,
            thinking_by_default: false,
            unreadable,
        }
    }

    /// What a Principal's activation asks of the agent `name` (decisions D170, D219): its model in
    /// `principal.runnerModels`, its level in `principal.runnerThinking`, and without one the
    /// plane's own `plane` (`principal.thinking`), which an agent that offers no levels is left
    /// without a word.
    pub fn for_principal(name: &str, settings: &Settings, plane: ThinkingLevel) -> SessionWants {
        let principal = &settings.principal;
        let own_setting = format!("principal.runnerThinking.{name}");
        let (own, unreadable) = level_of(principal.thinking_for(name), &own_setting);
        let (thinking, thinking_setting, thinking_by_default) = match own {
            Some(level) => (level, own_setting, false),
            None => (plane, "principal.thinking".to_string(), true),
        };
        SessionWants {
            model: principal.model_for(name, &settings.tasks),
            model_setting: format!("principal.runnerModels.{name}"),
            thinking: Some(thinking),
            thinking_setting,
            thinking_by_default,
            unreadable,
        }
    }
}

fn named(text: &Option<String>) -> Option<String> {
    text.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(str::to_string)
}

/// A level as the user wrote it at `setting`, and what is said when NyPi does not know it.
fn level_of(written: Option<String>, setting: &str) -> (Option<ThinkingLevel>, Vec<String>) {
    let level = written.as_deref().and_then(|level| ThinkingLevel::parse(&level.to_ascii_lowercase()));
    match (written, level) {
        (Some(written), None) => (None, vec![format!("{setting}: {written} is not a thinking level")]),
        _ => (level, Vec::new()),
    }
}

/// What a session was set to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Configured {
    /// What it runs on, as the agent names it (`gemini-4-neon-xhigh`); the agent's name when it
    /// names none.
    pub(crate) model: String,
    /// What was asked and the agent does not offer, or would not set. Not scrubbed.
    pub(crate) unmet: Vec<String>,
}

/// Set the model and the thinking level `wants` names in the session `id` that `answer` (to
/// `session/new`) describes, as far as the agent offers them. Nothing here fails the session: what
/// could not be set is in `unmet`.
pub(crate) async fn configure(
    client: &AcpClient,
    id: &str,
    agent: &str,
    answer: &Value,
    wants: &SessionWants,
) -> Configured {
    let mut offer = Offer::of(answer);
    let mut unmet = wants.unreadable.clone();
    // The level the chosen model's id carries, when it carries one.
    let mut pinned = false;
    if let Some(wanted) = wants.model.as_deref().map(str::trim).filter(|wanted| !wanted.is_empty()) {
        let setting = &wants.model_setting;
        let option = offer.option("model").filter(|option| offered(option).iter().any(|value| value == wanted));
        if let Some(option) = option.cloned() {
            if offer.value("model").as_deref() != Some(wanted) {
                match set_option(client, id, &option, wanted).await {
                    Ok(said) => offer.option_set(&option, wanted, &said),
                    Err(error) => unmet.push(format!("{setting} {wanted}: {error}")),
                }
            }
        } else if offer.available.iter().any(|model| model == wanted) {
            let set = match offer.current.as_deref() == Some(wanted) {
                true => Ok(()),
                false => {
                    let params = json!({ "sessionId": id, "modelId": wanted });
                    client.request("session/set_model", params).await.map(|said| offer.model_set(wanted, &said))
                }
            };
            match set {
                Ok(()) => pinned = offer.pinned(wanted).is_some(),
                Err(error) => unmet.push(format!("{setting} {wanted}: {error}")),
            }
        } else {
            unmet.push(format!("{setting}: {agent} offers no model {wanted}; it runs on {}", offer.name(agent)));
        }
    }
    if let Some(level) = wants.thinking.filter(|_| !pinned) {
        let (setting, asked) = (&wants.thinking_setting, level.as_str());
        match offer.option("thought_level").cloned() {
            Some(option) => {
                let values = offered(&option);
                match nearest_level(level, &values) {
                    Some(value) if option["currentValue"] != value.as_str() => {
                        match set_option(client, id, &option, &value).await {
                            Ok(said) => offer.option_set(&option, &value, &said),
                            Err(error) => unmet.push(format!("{setting} {value}: {error}")),
                        }
                    }
                    Some(_) => {}
                    None if wants.thinking_by_default => {}
                    None => unmet.push(format!(
                        "{setting} {asked}: {agent} offers no thinking level NyPi knows ({})",
                        values.join(", ")
                    )),
                }
            }
            None if wants.thinking_by_default => {}
            None => unmet.push(format!("{setting} {asked}: {agent} offers no thinking levels")),
        }
    }
    Configured { model: offer.name(agent), unmet }
}

async fn set_option(client: &AcpClient, id: &str, option: &Value, value: &str) -> Result<Value, String> {
    let params = json!({ "sessionId": id, "configId": option["id"], "value": value });
    client.request("session/set_config_option", params).await
}

/// What a fresh session offers to choose, read without prompting the agent (decisions D170, D219).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Discovered {
    /// The model ids session configuration can select: the model option's values, then the list's.
    pub(crate) models: Vec<String>,
    /// The thinking levels it offers that NyPi can ask for, lowest first.
    pub(crate) levels: Vec<String>,
    /// A listed model whose id carries a level it offers, and that level: `configure` keeps it
    /// over any thinking setting.
    pub(crate) pinned: std::collections::BTreeMap<String, String>,
}

impl Discovered {
    fn of(answer: &Value) -> Discovered {
        let offer = Offer::of(answer);
        let mut models = offer.option("model").map(offered).unwrap_or_default();
        let options = models.clone();
        for id in &offer.available {
            if !models.contains(id) {
                models.push(id.clone());
            }
        }
        let offered_levels = offer.levels();
        let levels = ThinkingLevel::ALL
            .iter()
            .map(|level| level.as_str())
            .filter(|level| offered_levels.iter().any(|offered| offered == level))
            .map(str::to_string)
            .collect();
        // Only a model set by `session/set_model` keeps the level its id names (`configure`).
        let pinned = offer
            .available
            .iter()
            .filter(|id| !options.contains(id))
            .filter_map(|id| Some((id.clone(), offer.pinned(id)?)))
            .collect();
        Discovered { models, levels, pinned }
    }
}

/// Return the same model ids and levels that session configuration can select, without prompting
/// the agent.
pub(super) async fn discover_models(
    client: &AcpClient,
    name: &str,
    cwd: &std::path::Path,
) -> Result<Discovered, RequestError> {
    handshake(client, name).await?;
    let opened = new_session(client, json!({"cwd": cwd, "mcpServers": []})).await?;
    if opened.answer["sessionId"].as_str().filter(|id| !id.is_empty()).is_none() {
        return Err(RequestError {
            dispatch: crate::acp::Dispatch::Answered,
            code: None,
            message: "harness opened a session without an id".into(),
        });
    }
    Ok(Discovered::of(&opened.answer))
}

/// What the session offers and is set to, as far as it is known.
struct Offer {
    /// `configOptions`.
    options: Vec<Value>,
    /// `models.currentModelId`.
    current: Option<String>,
    /// `models.availableModels`' ids.
    available: Vec<String>,
    /// The options were changed last, so they, not `current`, say what it runs on.
    by_options: bool,
}

impl Offer {
    fn of(answer: &Value) -> Offer {
        let models = &answer["models"];
        let available = models["availableModels"].as_array().into_iter().flatten();
        Offer {
            options: answer["configOptions"].as_array().cloned().unwrap_or_default(),
            current: id_of(&models["currentModelId"]),
            available: available.filter_map(|model| id_of(&model["modelId"])).collect(),
            by_options: false,
        }
    }

    fn option(&self, category: &str) -> Option<&Value> {
        self.options.iter().find(|option| option["category"] == category)
    }

    fn value(&self, category: &str) -> Option<String> {
        id_of(&self.option(category)?["currentValue"])
    }

    fn levels(&self) -> Vec<String> {
        self.option("thought_level").map(offered).unwrap_or_default()
    }

    /// The offered level a model's id ends in (`gemini-4-neon-xhigh`), when it ends in one.
    fn pinned(&self, model: &str) -> Option<String> {
        self.levels().into_iter().find(|level| model.ends_with(&format!("-{level}")))
    }

    /// `option` was set to `value`; `said` is the agent's answer, which holds every option as it
    /// now is (a model may come with levels of its own) when the agent sends them.
    fn option_set(&mut self, option: &Value, value: &str, said: &Value) {
        match said["configOptions"].as_array() {
            Some(options) => self.options = options.clone(),
            None => {
                if let Some(set) = self.options.iter_mut().find(|known| known["id"] == option["id"]) {
                    set["currentValue"] = json!(value);
                }
            }
        }
        self.by_options = true;
    }

    /// The session runs on `model` now. What the model option said before is not known any more,
    /// unless the agent sent its options again or `model` is one of its values.
    fn model_set(&mut self, model: &str, said: &Value) {
        // A blank id in the reply says nothing: the model asked for stands.
        self.current = Some(id_of(&said["models"]["currentModelId"]).unwrap_or_else(|| model.to_string()));
        self.by_options = false;
        if let Some(options) = said["configOptions"].as_array() {
            self.options = options.clone();
            return;
        }
        if let Some(option) = self.options.iter_mut().find(|option| option["category"] == "model") {
            match offered(option).iter().any(|value| value == model) {
                true => option["currentValue"] = json!(model),
                false => {
                    if let Some(option) = option.as_object_mut() {
                        option.remove("currentValue");
                    }
                }
            }
        }
    }

    /// What the session runs on, by the agent's own names: the list's id for the model and level
    /// the options are set to (`gemini-4-neon` at `xhigh` is `gemini-4-neon-xhigh`) when the list
    /// has one, else the model option's value, else the list's current id, else the agent's name.
    fn name(&self, agent: &str) -> String {
        let model = self.value("model");
        if self.by_options {
            if let (Some(model), Some(level)) = (&model, self.value("thought_level")) {
                let combined = format!("{model}-{level}");
                if self.available.contains(&combined) {
                    return combined;
                }
            }
            if let Some(model) = &model {
                return model.clone();
            }
        }
        self.current.clone().or(model).unwrap_or_else(|| agent.to_string())
    }
}

/// An id or value as the agent wrote it, unless it is blank: a blank one names nothing that can
/// be set, so it is read as not given.
fn id_of(value: &Value) -> Option<String> {
    value.as_str().filter(|text| !text.trim().is_empty()).map(str::to_string)
}

/// The values a session's option offers, whether the agent lists them flat or in groups. A blank
/// value is left out.
pub(crate) fn offered(option: &Value) -> Vec<String> {
    let mut values = Vec::new();
    for choice in option["options"].as_array().into_iter().flatten() {
        match choice["value"].as_str() {
            Some(_) => values.extend(id_of(&choice["value"])),
            None => values.extend(offered(choice)),
        }
    }
    values
}

/// The offered level nearest to `wanted`: the highest not above it, else the lowest there is.
pub(crate) fn nearest_level(wanted: ThinkingLevel, offered: &[String]) -> Option<String> {
    let rank = |level: &str| ThinkingLevel::ALL.iter().position(|known| known.as_str() == level);
    let wanted = rank(wanted.as_str())?;
    let mut known: Vec<(usize, &String)> = offered.iter().filter_map(|level| Some((rank(level)?, level))).collect();
    known.sort_by_key(|(rank, _)| *rank);
    let at_most = known.iter().rev().find(|(rank, _)| *rank <= wanted);
    at_most.or(known.first()).map(|(_, level)| (*level).clone())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use nypi_node::AcpIncoming;
    use tokio::sync::mpsc;

    use super::*;
    use crate::acp::AcpConnection;

    /// How the played agent answers one request.
    enum Reply {
        Result(Value),
        Error(i64, &'static str),
        /// It answers with this error and then ends.
        ErrorAndEnd(i64, &'static str),
        /// It answers with this result and then ends.
        ResultAndEnd(Value),
    }

    type Heard = Arc<Mutex<Vec<(String, Value)>>>;

    /// A client of an agent played in memory by `answer`, and what it was asked, in order.
    fn played(answer: impl Fn(&str, &Value) -> Reply + Send + 'static) -> (AcpClient, Heard) {
        let (say, incoming) = mpsc::unbounded_channel();
        let (outgoing, mut lines) = mpsc::unbounded_channel::<String>();
        let heard: Heard = Arc::default();
        let log = heard.clone();
        tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                let message: Value = serde_json::from_str(&line).unwrap();
                let (id, method, params) =
                    (message["id"].clone(), message["method"].as_str().unwrap_or_default(), &message["params"]);
                log.lock().unwrap().push((method.to_string(), params.clone()));
                let (line, ends) = match answer(method, params) {
                    Reply::Result(result) => (json!({ "jsonrpc": "2.0", "id": id, "result": result }), false),
                    Reply::Error(code, message) => (error(&id, code, message), false),
                    Reply::ErrorAndEnd(code, message) => (error(&id, code, message), true),
                    Reply::ResultAndEnd(result) => (json!({ "jsonrpc": "2.0", "id": id, "result": result }), true),
                };
                let _ = say.send(AcpIncoming::Line(line.to_string()));
                if ends {
                    let _ = say.send(AcpIncoming::Closed { reason: Some("it crashed".into()), stderr_tail: None });
                    return;
                }
            }
        });
        let connection = AcpConnection {
            incoming: nypi_node::AcpInput::Registered(incoming),
            outgoing,
            mcp_servers: Vec::new(),
            behind: Box::new(()),
        };
        let (client, _incoming) = AcpClient::start(connection);
        (client, heard)
    }

    fn error(id: &Value, code: i64, message: &str) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
    }

    fn asked(heard: &Heard, method: &str) -> Vec<Value> {
        heard.lock().unwrap().iter().filter(|(name, _)| name == method).map(|(_, params)| params.clone()).collect()
    }

    const PAUSE: Duration = Duration::from_millis(1);

    /// Decision D156: one `initialize` for a task's agent, the Principal's, and `nypi acp check`:
    /// the same body, who the client is included, and the same version check.
    #[tokio::test]
    async fn every_session_starts_with_the_one_handshake() {
        let (client, heard) =
            played(|_, _| Reply::Result(json!({ "protocolVersion": 1, "agentInfo": { "name": "a" } })));
        let answer = handshake(&client, "agy").await.unwrap();
        assert_eq!(answer["agentInfo"]["name"], "a");
        let sent = asked(&heard, "initialize");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["protocolVersion"], 1);
        assert_eq!(sent[0]["clientInfo"]["name"], "nypi");
        assert_eq!(
            sent[0]["clientCapabilities"],
            json!({ "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false })
        );
        let (client, checked) = played(|_, _| Reply::Result(json!({ "protocolVersion": 2 })));
        let answer = initialize(&client).await.unwrap();
        assert_eq!((version_of(&answer), asked(&checked, "initialize")), (2, sent), "the check sends the same");

        let (client, _) = played(|_, _| Reply::Result(json!({ "protocolVersion": 2 })));
        let refused = handshake(&client, "agy").await.unwrap_err();
        assert_eq!(refused.message, "agy speaks ACP version 2; NyPi speaks version 1");
        let (client, _) = played(|_, _| Reply::Error(-32603, "no"));
        let failed = handshake(&client, "agy").await.unwrap_err();
        assert_eq!(failed.message, "agy did not start its protocol: no");
    }

    #[tokio::test]
    async fn a_session_that_failed_for_a_moment_is_asked_for_again() {
        let failed = Arc::new(Mutex::new(false));
        let (client, heard) = played(move |_, _| match std::mem::replace(&mut *failed.lock().unwrap(), true) {
            false => Reply::Error(-32603, "Failed to start Antigravity conversation"),
            true => Reply::Result(json!({ "sessionId": "s1" })),
        });
        let opened = new_session_paced(&client, json!({ "cwd": "/" }), PAUSE).await.unwrap();
        assert_eq!(opened.answer["sessionId"], "s1");
        assert_eq!(opened.passed, ["Failed to start Antigravity conversation"]);
        assert_eq!(asked(&heard, "session/new").len(), 2);
    }

    #[tokio::test]
    async fn it_is_asked_three_times_at_most() {
        let (client, heard) = played(|_, _| Reply::Error(-32603, "Failed to start Antigravity conversation"));
        let error = new_session_paced(&client, json!({}), PAUSE).await.err().unwrap();
        assert_eq!(error.message, "Failed to start Antigravity conversation");
        assert_eq!(asked(&heard, "session/new").len(), 3);

        let left = Arc::new(Mutex::new(2));
        let (client, heard) = played(move |_, _| {
            let mut left = left.lock().unwrap();
            match *left {
                0 => Reply::Result(json!({ "sessionId": "s3" })),
                _ => {
                    *left -= 1;
                    Reply::Error(-32603, "busy")
                }
            }
        });
        let opened = new_session_paced(&client, json!({}), PAUSE).await.unwrap();
        assert_eq!((opened.answer["sessionId"].as_str(), opened.passed.len()), (Some("s3"), 2));
        assert_eq!(asked(&heard, "session/new").len(), 3);
    }

    #[tokio::test]
    async fn a_refusal_or_a_sign_in_is_not_asked_again() {
        for (code, message) in [
            (-32000, "Authentication required"),
            (-32602, "invalid params"),
            (-32601, "no such method"),
            (-32603, "Error: authentication required. Run 'agy' to log in."),
        ] {
            let (client, heard) = played(move |_, _| Reply::Error(code, message));
            let error = new_session_paced(&client, json!({}), PAUSE).await.err().unwrap();
            assert_eq!(error.code, Some(code));
            assert_eq!(error.message, message);
            assert_eq!(asked(&heard, "session/new").len(), 1, "{message}");
        }
    }

    #[tokio::test]
    async fn an_agent_that_ended_is_not_asked_again() {
        let (client, heard) = played(|_, _| Reply::ErrorAndEnd(-32603, "Failed to start Antigravity conversation"));
        let error = new_session_paced(&client, json!({}), PAUSE).await.err().unwrap();
        assert_eq!(error.message, "Failed to start Antigravity conversation", "what it said, not that it ended");
        assert_eq!(asked(&heard, "session/new").len(), 1);
        assert!(!client.is_alive());
    }

    /// A minimal agent advertises no catalog and chooses its model itself; one current id is a
    /// catalog with a model in it. Neither is asked for again.
    #[tokio::test]
    async fn a_session_without_a_catalog_or_with_one_model_opens_at_once() {
        for answer in [
            json!({ "sessionId": "s1" }),
            json!({ "sessionId": "s1", "models": null }),
            json!({ "sessionId": "s1", "models": { "currentModelId": "m1" } }),
            json!({ "sessionId": "s1", "configOptions": [{ "id": "model", "category": "model", "currentValue": "m1" }] }),
            json!({ "sessionId": "s1", "configOptions": [{ "id": "effort", "category": "thought_level", "options": [] }] }),
        ] {
            let (client, heard) = played(move |_, _| Reply::Result(answer.clone()));
            let opened = new_session_paced(&client, json!({}), PAUSE).await.unwrap();
            assert_eq!((opened.answer["sessionId"].as_str(), opened.passed.len()), (Some("s1"), 0));
            assert_eq!((asked(&heard, "session/new").len(), asked(&heard, "session/close").len()), (1, 0));
        }
    }

    /// A catalog advertised with nothing in it (blank ids are nothing) is a session that cannot be
    /// prompted: it is closed, asked for again within the same tries, and then fails, so no caller
    /// ever sends it a prompt.
    #[tokio::test]
    async fn an_empty_model_catalog_is_closed_asked_for_again_and_then_fails() {
        let empties = [
            json!({ "models": { "currentModelId": "", "availableModels": [] } }),
            json!({ "models": { "currentModelId": "  ", "availableModels": [{ "modelId": " " }] } }),
            json!({ "models": {} }),
            json!({ "configOptions": [{ "id": "model", "category": "model", "currentValue": " ",
                "options": [{ "value": "" }, { "group": "g", "options": [{ "value": "\t" }] }] }] }),
        ];
        for empty in empties {
            let sessions = Arc::new(Mutex::new(0));
            let (client, heard) = played(move |method, _| {
                if method != "session/new" {
                    return Reply::Result(json!({}));
                }
                let mut answer = empty.clone();
                let mut n = sessions.lock().unwrap();
                *n += 1;
                answer["sessionId"] = json!(format!("s{n}"));
                Reply::Result(answer)
            });
            let error = new_session_paced(&client, json!({}), PAUSE).await.err().unwrap();
            assert_eq!((error.code, error.message.as_str()), (None, EMPTY_CATALOG));
            assert_eq!(error.dispatch, crate::acp::Dispatch::Answered);
            assert_eq!(asked(&heard, "session/new").len(), NEW_SESSION_TRIES as usize);
            // Every session it opened is closed; the requests are sent before the call returns.
            tokio::task::yield_now().await;
            let closed: Vec<Value> = asked(&heard, "session/close");
            assert_eq!(
                closed,
                [json!({ "sessionId": "s1" }), json!({ "sessionId": "s2" }), json!({ "sessionId": "s3" })]
            );
            assert!(asked(&heard, "session/prompt").is_empty());
        }

        // Recovered on the next try: the failed one is said, and closed.
        let tries = Arc::new(Mutex::new(0));
        let (client, heard) = played(move |method, _| {
            if method != "session/new" {
                return Reply::Result(json!({}));
            }
            let mut tries = tries.lock().unwrap();
            *tries += 1;
            match *tries {
                1 => Reply::Result(json!({ "sessionId": "cold", "models": { "availableModels": [] } })),
                _ => Reply::Result(json!({ "sessionId": "warm", "models": { "currentModelId": "m1" } })),
            }
        });
        let opened = new_session_paced(&client, json!({}), PAUSE).await.unwrap();
        assert_eq!(
            (opened.answer["sessionId"].as_str(), opened.passed.as_slice()),
            (Some("warm"), &[EMPTY_CATALOG.to_string()][..])
        );
        tokio::task::yield_now().await;
        assert_eq!(asked(&heard, "session/close"), [json!({ "sessionId": "cold" })]);

        // Without an id there is nothing to close; an agent that ended is not asked again.
        let (client, heard) =
            played(|_, _| Reply::ResultAndEnd(json!({ "models": { "currentModelId": "", "availableModels": [] } })));
        let error = new_session_paced(&client, json!({}), PAUSE).await.err().unwrap();
        assert_eq!(error.message, EMPTY_CATALOG);
        assert_eq!((asked(&heard, "session/new").len(), asked(&heard, "session/close").len()), (1, 0));
    }

    /// Discovery fails on an empty catalog rather than reporting nothing to choose.
    #[tokio::test]
    async fn discovery_of_an_empty_catalog_fails() {
        let (client, _) = played(|method, _| match method {
            "initialize" => Reply::Result(json!({ "protocolVersion": 1 })),
            _ => Reply::Result(json!({ "sessionId": "s1", "models": { "availableModels": [{ "modelId": "" }] } })),
        });
        let error = discover_models(&client, "test", std::path::Path::new("/")).await.err().unwrap();
        assert_eq!(error.message, EMPTY_CATALOG);
    }

    /// agy 1.5.26's answer to `session/new`, which `wants` nothing of yet.
    fn agy_session() -> Value {
        let model = |id: &str| json!({ "modelId": id, "name": id });
        json!({
            "sessionId": "s1",
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [model("gemini-4-neon-high"), model("gemini-4-neon-xhigh"), model("gemini-4-neon-low"), model("gemini-3.8-flash-medium")],
            },
            "configOptions": [
                { "id": "model", "category": "model", "currentValue": "gemini-4-neon",
                  "options": [{ "value": "gemini-4-neon" }, { "value": "gemini-3.8-flash" }] },
                { "id": "thought_level", "category": "thought_level", "currentValue": "high",
                  "options": [{ "value": "low" }, { "value": "medium" }, { "value": "high" }, { "value": "xhigh" }] },
            ],
        })
    }

    /// Two settings visits each open a fresh session and only request metadata.
    #[tokio::test]
    async fn discovery_reads_fresh_session_models_without_inference() {
        for last in ["first-visit", "second-visit"] {
            let (client, heard) = played(move |method, params| match method {
                "initialize" => Reply::Result(json!({"protocolVersion": 1})),
                "session/new" => {
                    assert_eq!(params["mcpServers"], json!([]));
                    let mut answer = agy_session();
                    answer["models"]["availableModels"] = json!([{"modelId":"gemini-4-neon"},{"modelId":last}]);
                    Reply::Result(answer)
                }
                _ => panic!("unexpected discovery request {method}"),
            });
            let found = discover_models(&client, "test", std::path::Path::new("/")).await.unwrap();
            assert_eq!(found.models, ["gemini-4-neon", "gemini-3.8-flash", last]);
            assert_eq!(found.levels, ["low", "medium", "high", "xhigh"]);
            assert_eq!(heard.lock().unwrap().len(), 2);
        }
    }

    fn agy() -> (AcpClient, Heard) {
        played(|method, params| match method {
            "session/set_config_option" if params["configId"] == "thought_level" && params["value"] == "max" => {
                Reply::Error(-32602, "no such level")
            }
            _ => Reply::Result(json!({})),
        })
    }

    fn wants(model: Option<&str>, thinking: Option<ThinkingLevel>) -> SessionWants {
        SessionWants {
            model: model.map(str::to_string),
            model_setting: "tasks.agy.model".into(),
            thinking,
            thinking_setting: "tasks.agy.thinking".into(),
            ..SessionWants::default()
        }
    }

    fn sets(heard: &Heard) -> Vec<(String, String)> {
        let mut sets = Vec::new();
        for (method, params) in heard.lock().unwrap().iter() {
            match method.as_str() {
                "session/set_config_option" => {
                    sets.push((params["configId"].as_str().unwrap().into(), params["value"].as_str().unwrap().into()))
                }
                "session/set_model" => sets.push(("set_model".into(), params["modelId"].as_str().unwrap().into())),
                _ => {}
            }
        }
        sets
    }

    #[tokio::test]
    async fn a_model_and_a_level_are_set_as_options_and_named_as_the_list_names_them() {
        let (client, heard) = agy();
        let wants = wants(Some("gemini-4-neon"), Some(ThinkingLevel::Xhigh));
        let configured = configure(&client, "s1", "agy", &agy_session(), &wants).await;
        assert_eq!(configured, Configured { model: "gemini-4-neon-xhigh".into(), unmet: vec![] });
        assert_eq!(sets(&heard), [("thought_level".to_string(), "xhigh".to_string())], "the model was set already");

        let (client, heard) = agy();
        let wants = super::tests::wants(Some("gemini-3.8-flash"), Some(ThinkingLevel::Medium));
        let configured = configure(&client, "s1", "agy", &agy_session(), &wants).await;
        assert_eq!(configured.model, "gemini-3.8-flash-medium");
        assert_eq!(
            sets(&heard),
            [("model".into(), "gemini-3.8-flash".into()), ("thought_level".into(), "medium".into())]
        );
    }

    #[tokio::test]
    async fn a_model_of_the_list_is_set_whole_and_keeps_the_level_its_id_names() {
        let (client, heard) = agy();
        // The Principal's slot always names a level; the id's is the user's choice.
        let wants = wants(Some("gemini-4-neon-xhigh"), Some(ThinkingLevel::High));
        let configured = configure(&client, "s1", "agy", &agy_session(), &wants).await;
        assert_eq!(configured, Configured { model: "gemini-4-neon-xhigh".into(), unmet: vec![] });
        assert_eq!(sets(&heard), [("set_model".to_string(), "gemini-4-neon-xhigh".to_string())]);
        assert_eq!(
            asked(&heard, "session/set_model")[0],
            json!({ "sessionId": "s1", "modelId": "gemini-4-neon-xhigh" })
        );

        // The one it runs on already is not set again, and still keeps its level.
        let (client, heard) = agy();
        let configured = configure(
            &client,
            "s1",
            "agy",
            &agy_session(),
            &super::tests::wants(Some("gemini-4-neon-high"), Some(ThinkingLevel::Low)),
        )
        .await;
        assert_eq!(configured.model, "gemini-4-neon-high");
        assert!(sets(&heard).is_empty());
    }

    #[tokio::test]
    async fn a_model_of_the_list_without_a_level_in_its_id_takes_the_thinking_level() {
        let mut answer = agy_session();
        answer["models"]["availableModels"].as_array_mut().unwrap().push(json!({ "modelId": "nova" }));
        let (client, heard) = agy();
        let configured = configure(&client, "s1", "agy", &answer, &wants(Some("nova"), Some(ThinkingLevel::Low))).await;
        assert_eq!(sets(&heard), [("set_model".into(), "nova".into()), ("thought_level".into(), "low".into())]);
        // What the model option says now is not known: the list's id names it.
        assert_eq!(configured.model, "nova");
    }

    #[tokio::test]
    async fn what_the_agent_sends_back_is_what_it_runs_on() {
        let (client, heard) = played(|method, params| match method {
            "session/set_config_option" if params["configId"] == "model" => Reply::Result(json!({ "configOptions": [
                { "id": "model", "category": "model", "currentValue": "gemini-3.8-flash",
                  "options": [{ "value": "gemini-4-neon" }, { "value": "gemini-3.8-flash" }] },
                { "id": "thought_level", "category": "thought_level", "currentValue": "medium",
                  "options": [{ "value": "low" }, { "value": "medium" }] },
            ]})),
            _ => Reply::Result(json!({})),
        });
        let wants = wants(Some("gemini-3.8-flash"), Some(ThinkingLevel::Xhigh));
        let configured = configure(&client, "s1", "agy", &agy_session(), &wants).await;
        assert_eq!(sets(&heard), [("model".to_string(), "gemini-3.8-flash".to_string())], "medium is its highest");
        assert_eq!(configured.model, "gemini-3.8-flash-medium");
    }

    #[tokio::test]
    async fn what_is_not_offered_is_said_and_the_rest_is_still_set() {
        let (client, heard) = agy();
        let configured =
            configure(&client, "s1", "agy", &agy_session(), &wants(Some("gpt-9"), Some(ThinkingLevel::Xhigh))).await;
        assert_eq!(configured.model, "gemini-4-neon-xhigh");
        assert_eq!(configured.unmet, ["tasks.agy.model: agy offers no model gpt-9; it runs on gemini-4-neon-high"]);
        assert_eq!(sets(&heard), [("thought_level".to_string(), "xhigh".to_string())]);

        // A level it refuses to set is said too; the model it runs on is named as before.
        let mut answer = agy_session();
        answer["configOptions"][1]["options"].as_array_mut().unwrap().push(json!({ "value": "max" }));
        let (client, _) = agy();
        let configured = configure(&client, "s1", "agy", &answer, &wants(None, Some(ThinkingLevel::Max))).await;
        assert_eq!(configured.model, "gemini-4-neon-high");
        assert_eq!(configured.unmet, ["tasks.agy.thinking max: no such level"]);
    }

    #[tokio::test]
    async fn an_agent_without_levels_is_told_of_only_when_the_user_named_one() {
        let answer = json!({ "sessionId": "s1", "models": { "currentModelId": "m1" } });
        let (client, heard) = agy();
        let asked = wants(None, Some(ThinkingLevel::High));
        let configured = configure(&client, "s1", "other", &answer, &asked).await;
        assert_eq!(
            configured,
            Configured {
                model: "m1".into(),
                unmet: vec!["tasks.agy.thinking high: other offers no thinking levels".into()],
            }
        );
        let by_default = SessionWants { thinking_by_default: true, ..asked };
        assert!(configure(&client, "s1", "other", &answer, &by_default).await.unmet.is_empty());
        assert!(sets(&heard).is_empty());

        // Nothing asked: named as the agent names it, or by the agent's own name.
        let (client, _) = agy();
        assert_eq!(
            configure(&client, "s1", "agy", &agy_session(), &SessionWants::default()).await.model,
            "gemini-4-neon-high"
        );
        assert_eq!(configure(&client, "s1", "agy", &json!({}), &SessionWants::default()).await.model, "agy");
    }

    #[test]
    fn a_tasks_wants_come_from_its_agents_profile() {
        let profile = AcpAgentSettings {
            model: Some(" gemini-4-neon ".into()),
            thinking: Some("XHigh".into()),
            ..AcpAgentSettings::agy()
        };
        let wants = SessionWants::for_task("agy", &profile);
        assert_eq!(
            (wants.model.as_deref(), wants.thinking, wants.model_setting.as_str()),
            (Some("gemini-4-neon"), Some(ThinkingLevel::Xhigh), "tasks.agy.model")
        );
        assert!(!wants.thinking_by_default && wants.unreadable.is_empty());

        let profile = AcpAgentSettings { model: Some(" ".into()), thinking: Some("hard".into()), ..Default::default() };
        let wants = SessionWants::for_task("coder", &profile);
        assert_eq!((wants.model, wants.thinking), (None, None));
        assert_eq!(wants.unreadable, ["tasks.acpAgents.coder.thinking: hard is not a thinking level"]);
        assert_eq!(SessionWants::for_task("agy", &AcpAgentSettings::agy()).model, None);
    }

    /// Decision D219: the Principal's harness thinks at its own level when the user gave it one,
    /// and at the plane's otherwise, which an agent without levels is left without a word.
    #[test]
    fn a_principal_harness_takes_its_own_level_or_the_planes() {
        let mut settings: Settings = serde_json::from_value(json!({ "principal": {
            "runnerModels": { "codex": "gpt-test" },
            "runnerThinking": { "codex": "Low", "coder": "hard" },
        }}))
        .unwrap();
        let own = SessionWants::for_principal("codex", &settings, ThinkingLevel::High);
        assert_eq!(
            (own.model.as_deref(), own.thinking, own.thinking_setting.as_str(), own.thinking_by_default),
            (Some("gpt-test"), Some(ThinkingLevel::Low), "principal.runnerThinking.codex", false)
        );
        assert_eq!(own.model_setting, "principal.runnerModels.codex");
        let plane = SessionWants::for_principal("agy", &settings, ThinkingLevel::High);
        assert_eq!(
            (plane.thinking, plane.thinking_setting.as_str(), plane.thinking_by_default),
            (Some(ThinkingLevel::High), "principal.thinking", true)
        );
        let unread = SessionWants::for_principal("coder", &settings, ThinkingLevel::Medium);
        assert_eq!((unread.thinking, unread.thinking_by_default), (Some(ThinkingLevel::Medium), true));
        assert_eq!(unread.unreadable, ["principal.runnerThinking.coder: hard is not a thinking level"]);
        settings.principal.runner_thinking.clear();
        assert_eq!(
            SessionWants::for_principal("codex", &settings, ThinkingLevel::Xhigh).thinking,
            Some(ThinkingLevel::Xhigh)
        );
    }

    /// A settings visit sees the levels a fresh session offers that NyPi can ask for, in NyPi's
    /// order, and which listed models carry their own level, as `configure` would keep it.
    #[test]
    fn discovery_reports_the_offered_levels_and_the_models_that_pin_one() {
        let found = Discovered::of(&agy_session());
        assert_eq!(found.models[..3], ["gemini-4-neon", "gemini-3.8-flash", "gemini-4-neon-high"]);
        assert_eq!(found.levels, ["low", "medium", "high", "xhigh"]);
        assert_eq!(found.pinned.get("gemini-4-neon-xhigh").map(String::as_str), Some("xhigh"));
        assert_eq!(found.pinned.get("gemini-3.8-flash-medium").map(String::as_str), Some("medium"));
        assert!(!found.pinned.contains_key("gemini-4-neon"), "an option's value takes the level beside it");
        // Codex's effort option, as its adapter answers `session/new`: one it does not know is left out.
        let codex = json!({
            "models": { "currentModelId": "gpt-test", "availableModels": [{ "modelId": "gpt-test" }] },
            "configOptions": [{ "id": "effort", "category": "thought_level", "currentValue": "medium",
                "options": [{ "value": "none" }, { "value": "xhigh" }, { "value": "low" }, { "value": "medium" }] }],
        });
        let found = Discovered::of(&codex);
        assert_eq!(
            (found.models, found.levels),
            (vec!["gpt-test".to_string()], vec!["low", "medium", "xhigh"].into_iter().map(String::from).collect())
        );
        assert!(found.pinned.is_empty());
        assert_eq!(Discovered::of(&json!({})), Discovered::default());
    }

    #[test]
    fn the_nearest_thinking_level_offered_is_chosen() {
        let offered: Vec<String> = ["low", "medium", "high", "xhigh"].map(String::from).into();
        let nearest = |level| nearest_level(level, &offered).unwrap();
        assert_eq!(nearest(ThinkingLevel::Off), "low");
        assert_eq!(nearest(ThinkingLevel::Minimal), "low");
        assert_eq!(nearest(ThinkingLevel::High), "high");
        assert_eq!(nearest(ThinkingLevel::Xhigh), "xhigh");
        assert_eq!(nearest_level(ThinkingLevel::Max, &offered).unwrap(), "xhigh");
        assert_eq!(nearest_level(ThinkingLevel::High, &["fast".into()]), None, "none it knows");
    }

    /// Blank ids and values name nothing that can be set: left out of what is offered and found,
    /// and a blank current id is no current id (D219's levels and pins are read as before).
    #[test]
    fn blank_model_ids_and_values_are_left_out() {
        let mut answer = agy_session();
        answer["models"]["currentModelId"] = json!(" ");
        answer["models"]["availableModels"].as_array_mut().unwrap().push(json!({ "modelId": "" }));
        answer["configOptions"][0]["options"].as_array_mut().unwrap().push(json!({ "value": "  " }));
        answer["configOptions"][1]["options"].as_array_mut().unwrap().push(json!({ "value": "" }));
        let found = Discovered::of(&answer);
        assert_eq!(
            found.models,
            [
                "gemini-4-neon",
                "gemini-3.8-flash",
                "gemini-4-neon-high",
                "gemini-4-neon-xhigh",
                "gemini-4-neon-low",
                "gemini-3.8-flash-medium"
            ]
        );
        assert_eq!(found.levels, ["low", "medium", "high", "xhigh"]);
        assert_eq!(found.pinned.get("gemini-4-neon-xhigh").map(String::as_str), Some("xhigh"));
        let offer = Offer::of(&answer);
        assert_eq!(offer.current, None);
        assert_eq!(offer.name("agy"), "gemini-4-neon");
        let blank = json!({ "configOptions": [{ "id": "model", "category": "model", "currentValue": "" }] });
        assert_eq!(Offer::of(&blank).value("model"), None);
        // A `session/set_model` reply with a blank current id leaves the model asked for.
        let mut offer = Offer::of(&agy_session());
        offer.model_set("gemini-3.8-flash", &json!({ "models": { "currentModelId": "  " } }));
        assert_eq!(offer.current.as_deref(), Some("gemini-3.8-flash"));
        offer.model_set("gemini-4-neon", &json!({ "models": { "currentModelId": "gemini-4-neon-low" } }));
        assert_eq!(offer.current.as_deref(), Some("gemini-4-neon-low"));
    }

    #[test]
    fn offered_values_are_read_flat_or_in_groups() {
        let flat = json!({ "options": [{ "value": "a" }, { "value": "b" }] });
        let grouped = json!({ "options": [{ "group": "g", "options": [{ "value": "a" }] }, { "value": "b" }] });
        assert_eq!(offered(&flat), ["a", "b"]);
        assert_eq!(offered(&grouped), ["a", "b"]);
        assert!(offered(&json!({})).is_empty());
    }
}
