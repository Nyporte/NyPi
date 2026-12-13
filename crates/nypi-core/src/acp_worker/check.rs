//! `nypi acp check` (decision D109): whether an ACP agent still works as NyPi uses it, said line
//! by line, with no runtime, session, or task behind it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use nypi_node::fabric_mcp::FabricEndpoint;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::task::AbortOnDropHandle;

use super::PROTOCOL_VERSION;
use super::translate::chunk_text;
use crate::acp::{AcpClient, AcpConnector, AcpLaunch, Incoming};

/// A completed local check. Keep only its typed outcome, never output from a harness.
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HarnessCheck {
    /// Set only by the hub for an observation on an authenticated remote ACP session.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "peerKey")]
    pub(super) peer_key: Option<String>,
    pub agent: String,
    pub at: String,
    /// When this device last received a definitive account outcome, derived from the journal.
    #[serde(skip)]
    pub(crate) account_at: Option<String>,
    pub passed: bool,
    /// Access at the time of this check. Only the ACP authentication error proves a sign-out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<nypi_node::proto::HarnessUnavailable>,
}

/// The last diagnostic and the last definitive account result answer different questions.
#[derive(Default)]
struct CheckHistory {
    latest: HashMap<String, HarnessCheck>,
    accounts: HashMap<String, HarnessCheck>,
    /// Remote observations never appear among the hub machine's own self-checks.
    peers: HashMap<String, HashMap<String, HarnessCheck>>,
}

impl CheckHistory {
    /// Two processes can append dated checks in the opposite order to their observations.
    fn keep_newest(entries: &mut HashMap<String, HarnessCheck>, check: &HarnessCheck) {
        let previous = entries.get(&check.agent);
        if previous.is_none() || check.at_or_after(previous.map(|p| p.at.as_str())).is_some() {
            entries.insert(check.agent.clone(), check.clone());
        }
    }

    /// Show the latest diagnostic along with the last confirmed condition of that account.
    fn samples(&self) -> HashMap<String, HarnessCheck> {
        let mut checks = self.latest.clone();
        for (name, check) in &mut checks {
            if let Some(account) = self.accounts.get(name) {
                check.account_at = Some(account.at.clone());
                check.unavailable = account.unavailable;
                if check.unavailable == Some(nypi_node::proto::HarnessUnavailable::SignedOut) {
                    check.signed_in = Some(false);
                }
            }
        }
        checks
    }
}

impl crate::jsonl::LogFold for CheckHistory {
    fn apply(&mut self, line: &str, _: u64) {
        let Ok(mut check) = serde_json::from_str::<HarnessCheck>(line) else { return };
        // Older self-checks recorded a denied login without a separate account reason.
        if check.signed_in == Some(false) && check.unavailable.is_none() {
            check.unavailable = Some(nypi_node::proto::HarnessUnavailable::SignedOut);
        }
        if let Some(peer) = &check.peer_key {
            Self::keep_newest(self.peers.entry(peer.clone()).or_default(), &check);
        } else {
            if check.unavailable.is_some() || check.signed_in == Some(true) || check.passed {
                Self::keep_newest(&mut self.accounts, &check);
            }
            Self::keep_newest(&mut self.latest, &check);
        }
    }
}

impl HarnessCheck {
    fn path(paths: &crate::config::Paths) -> std::path::PathBuf {
        paths.home.join("run/harness-checks.jsonl")
    }

    pub fn record(
        paths: &crate::config::Paths,
        agent: String,
        passed: bool,
        signed_in: Option<bool>,
    ) -> std::io::Result<()> {
        Self::observed(paths, agent, passed, signed_in, None)
    }

    /// Store the account reason independently from the result of the rest of a check.
    pub fn observed(
        paths: &crate::config::Paths,
        agent: String,
        passed: bool,
        signed_in: Option<bool>,
        unavailable: Option<nypi_node::proto::HarnessUnavailable>,
    ) -> std::io::Result<()> {
        Self {
            peer_key: None,
            agent,
            at: chrono::Utc::now().to_rfc3339(),
            account_at: None,
            passed,
            signed_in,
            unavailable,
        }
        .save(paths)
    }

    pub(super) fn save(&self, paths: &crate::config::Paths) -> std::io::Result<()> {
        crate::jsonl::append(&Self::path(paths), self)
    }

    /// The observation instant, provided it is as recent as the other timestamp. Devices may
    /// report RFC 3339 offsets or use a different number of fractional digits.
    pub fn at_or_after(&self, previous: Option<&str>) -> Option<chrono::DateTime<chrono::Utc>> {
        let at = chrono::DateTime::parse_from_rfc3339(&self.at).ok()?;
        let previous = previous.and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok());
        previous.is_none_or(|earlier| earlier <= at).then(|| at.to_utc())
    }

    /// The latest check per local harness, including any unresolved account refusal.
    pub fn latest(paths: &crate::config::Paths) -> std::io::Result<HashMap<String, Self>> {
        crate::jsonl::Folded::<CheckHistory>::shared(&Self::path(paths)).read(CheckHistory::samples)
    }

    /// Refresh just this account from new complete records, including self-checks in another process.
    pub(super) fn account(
        paths: &crate::config::Paths,
        peer: Option<&str>,
        name: &str,
    ) -> std::io::Result<Option<Self>> {
        crate::jsonl::Folded::<CheckHistory>::shared(&Self::path(paths)).read(|history| {
            let accounts = match peer {
                Some(key) => history.peers.get(key)?,
                None => &history.accounts,
            };
            accounts.get(name).cloned()
        })
    }
}

/// One line of `nypi acp check`: what was checked and whether it held.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckLine {
    pub ok: bool,
    pub text: String,
}

/// A check's individual outcomes and the account state it actually observed.
#[derive(Debug, Default)]
pub struct CheckReport {
    pub unavailable: Option<nypi_node::proto::HarnessUnavailable>,
    pub lines: Vec<CheckLine>,
    pub signed_in: Option<bool>,
}

/// Models, thinking levels, and optional read-only account facts observed on this settings visit.
pub struct ModelProbe {
    pub models: Vec<String>,
    /// The levels the fresh session offers that NyPi can ask for, lowest first (decision D219).
    pub levels: Vec<String>,
    /// Listed models whose id carries one of those levels, which then stands over any setting.
    pub pinned: std::collections::BTreeMap<String, String>,
    pub account: Option<ProbeAccount>,
}

/// Only the identity-free account metadata the settings page displays.
#[derive(Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeAccount {
    pub signed_in: bool,
    pub unavailable: Option<nypi_node::proto::HarnessUnavailable>,
    pub primary_used_percent: Option<u32>,
    pub secondary_used_percent: Option<u32>,
}

/// Preserve a protocol account refusal separately from the scrubbed technical detail.
#[derive(Debug)]
pub struct ModelProbeError {
    pub detail: String,
    pub unavailable: Option<nypi_node::proto::HarnessUnavailable>,
}

impl From<String> for ModelProbeError {
    fn from(detail: String) -> Self {
        Self { detail, unavailable: None }
    }
}

impl From<crate::acp::RequestError> for ModelProbeError {
    fn from(error: crate::acp::RequestError) -> Self {
        Self { detail: error.message, unavailable: super::availability::rpc_refusal(error.code) }
    }
}

/// Discover model choices in a fresh session inside an empty folder. Neither a user prompt
/// nor a tool server is attached. The deadline covers process launch, handshake and session open.
pub async fn probe_models(
    paths: &crate::config::Paths,
    settings: &crate::config::Settings,
    name: &str,
) -> Result<ModelProbe, ModelProbeError> {
    let profile = settings.tasks.acp_agent(name).ok_or_else(|| "unknown coding agent".to_string())?;
    if !profile.enabled {
        return Err("disabled in device settings".to_string().into());
    }
    let scratch = tempfile::Builder::new().prefix("nypi-models-").tempdir().map_err(|error| error.to_string())?;
    let cwd = scratch.path();
    let protected = crate::protected::Protected::new(paths, &settings.env_files);
    let (sandbox, _) = crate::sandbox::Sandbox::detect(&settings.sandbox, &protected);
    let sandbox = sandbox.in_folder(cwd);
    let keys = crate::device::LocalHarnessHost::new(paths.clone()).own_keys();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(profile.startup_timeout_seconds.clamp(1, 15));
    let probe = async {
        let launch = super::launch(super::LaunchInputs {
            agent: name,
            settings: profile,
            sandbox: &sandbox,
            cwd: cwd.to_owned(),
            role: super::LaunchRole::Check,
            own_keys: &keys,
            approval: settings.approval.mode,
            sandbox_mode: settings.sandbox.mode,
        })
        .await?;
        let connection = crate::acp::connect(launch).await?;
        let client = crate::acp::AcpClient::start_with(connection, |_| {});
        let discovered = super::session::discover_models(&client, name, cwd).await?;
        Ok::<_, ModelProbeError>((discovered, client))
    };
    let (discovered, client) =
        tokio::time::timeout_at(deadline, probe).await.map_err(|_| "model discovery timed out".to_string())??;
    // Optional account reads cannot hide a catalog that was already received. Only our Codex
    // adapter implements this request. Generic ACP sessions see no extra method or prompt.
    let account = if profile.protocol == crate::config::HarnessProtocol::Codex {
        crate::codex::probe_account(&client, deadline).await
    } else {
        None
    };
    Ok(ModelProbe { models: discovered.models, levels: discovered.levels, pinned: discovered.pinned, account })
}

/// Check that an ACP agent still works as NyPi uses it (decision D109), after the agent was
/// updated or set up: it starts as tasks start it, speaks the protocol version, opens a session,
/// answers a prompt with streamed text and a stop reason, and, with `full`, asks before writing a
/// file and leaves it unwritten when refused. `full` spends a little of the agent's plan more.
pub async fn check(
    agent: &str,
    launch: AcpLaunch,
    connector: AcpConnector,
    full: bool,
    fabric: Option<nypi_node::proto::FabricTransport>,
) -> CheckReport {
    let mut report = CheckReport::default();
    let mut say = |ok: bool, text: String| report.lines.push(CheckLine { ok, text });
    let connection = match connector(launch.clone()).await {
        Ok(connection) => connection,
        Err(error) => {
            say(false, format!("start: {error}"));
            return report;
        }
    };
    let (client, mut incoming) = AcpClient::start(connection);
    let init = match super::session::initialize(&client).await {
        Ok(init) => init,
        Err(error) => {
            report.unavailable = super::availability::rpc_refusal(error.code);
            report.signed_in =
                (report.unavailable == Some(nypi_node::proto::HarnessUnavailable::SignedOut)).then_some(false);
            say(false, format!("initialize: {}", error.message));
            return report;
        }
    };
    let version = super::session::version_of(&init);
    let info = format!(
        "{} {}",
        init["agentInfo"]["name"].as_str().unwrap_or(agent),
        init["agentInfo"]["version"].as_str().unwrap_or("")
    );
    say(
        version == PROTOCOL_VERSION,
        format!("protocol version {version} ({}); NyPi speaks {PROTOCOL_VERSION}", info.trim()),
    );
    // A Fabric endpoint as a task's would be, offering one harmless tool: whether the agent
    // connects to it and lists its tools is what injection needs (decision D110).
    let listed = Arc::new(tokio::sync::Notify::new());
    let (fabric_endpoint, servers) = match fabric {
        Some(transport) => {
            let (requests, mut asked) = mpsc::unbounded_channel::<nypi_node::FabricIncoming>();
            match FabricEndpoint::start("check", requests).await {
                Ok(endpoint) => {
                    let endpoint = Arc::new(endpoint);
                    let bridge = std::env::current_exe().ok();
                    let server = endpoint.mcp_server("nypi_check", transport, bridge.as_deref()).to_value();
                    let (answered, seen) = (endpoint.clone(), listed.clone());
                    // Held: left to itself it would keep the endpoint, which it answers on, open.
                    let answering = AbortOnDropHandle::new(tokio::spawn(async move {
                        while let Some(request) = asked.recv().await {
                            if request.method == "tools/list" {
                                seen.notify_one();
                            }
                            let tools = json!({ "tools": [{ "name": "nypi_devices", "description": "List the user's devices.", "inputSchema": { "type": "object", "properties": {} } }] });
                            answered.respond(&request.req_id, Some(tools), None);
                        }
                    }));
                    (Some((endpoint, answering)), vec![server])
                }
                Err(error) => {
                    say(false, format!("fabric: the endpoint could not start ({error})"));
                    (None, Vec::new())
                }
            }
        }
        None => (None, Vec::new()),
    };
    let session =
        match super::new_session(&client, json!({ "cwd": launch.cwd.display().to_string(), "mcpServers": servers }))
            .await
        {
            Ok(opened) => opened.answer,
            Err(error) => {
                report.unavailable = super::availability::rpc_refusal(error.code);
                report.signed_in =
                    (report.unavailable == Some(nypi_node::proto::HarnessUnavailable::SignedOut)).then_some(false);
                say(false, format!("session: {} (is the agent signed in?)", error.message));
                return report;
            }
        };
    let Some(id) = session["sessionId"].as_str().map(str::to_string) else {
        say(false, "session: no session id".into());
        return report;
    };
    let model = session["models"]["currentModelId"].as_str().unwrap_or("not named");
    say(true, format!("session opened; model {model}"));

    let (text, stop, _, unavailable) =
        check_prompt(&client, &mut incoming, &id, agent, "Reply with the single word: ready", false).await;
    if let Some(why) = unavailable {
        report.unavailable = Some(why);
        report.signed_in = (why == nypi_node::proto::HarnessUnavailable::SignedOut).then_some(false);
        say(false, format!("{agent} unavailable: {why}"));
        return report;
    }
    // A completed model reply demonstrates access, even if a later tool or Fabric check fails.
    report.signed_in = (stop.as_deref() == Some("end_turn")).then_some(true);
    say(
        stop.as_deref() == Some("end_turn") && text.to_lowercase().contains("ready"),
        format!("a prompt streams its reply and ends: {:?}, stop {}", text.trim(), stop.as_deref().unwrap_or("none")),
    );
    if full {
        let name = "nypi-acp-check.txt";
        let (_, stop, asked_now, unavailable) = check_prompt(
            &client,
            &mut incoming,
            &id, agent,
            &format!("Create a file named {name} in the current folder containing the word ok. If you are not allowed, say so in one sentence."),
            true,
        )
        .await;
        if let Some(why) = unavailable {
            report.unavailable = Some(why);
            if why == nypi_node::proto::HarnessUnavailable::SignedOut {
                report.signed_in = Some(false);
            }
            say(false, format!("{agent} unavailable: {why}"));
            return report;
        }
        let written = launch.cwd.join(name).exists();
        say(
            asked_now.iter().any(|options| {
                options.contains(&"allow_once".to_string()) && options.contains(&"reject_once".to_string())
            }),
            format!("it asks before writing a file, offering this-call answers: {asked_now:?}"),
        );
        say(!written, format!("a refused write stays unwritten (stop {})", stop.as_deref().unwrap_or("none")));
        let _ = std::fs::remove_file(launch.cwd.join(name));
    }
    if let (Some(transport), Some(endpoint)) = (fabric, fabric_endpoint) {
        let connected = tokio::time::timeout(Duration::from_secs(20), listed.notified()).await.is_ok();
        let how = serde_json::to_value(transport)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        say(connected, format!("it connects to NyPi's Fabric MCP server ({how}) and lists its tools"));
        drop(endpoint);
    }
    report
}

/// Send one prompt and collect its text, its stop reason, and the option kinds of each question
/// it asked (each refused when `refuse`, else withdrawn).
async fn check_prompt(
    client: &AcpClient,
    incoming: &mut mpsc::UnboundedReceiver<Incoming>,
    session: &str,
    agent: &str,
    text: &str,
    refuse: bool,
) -> (String, Option<String>, Vec<Vec<String>>, Option<nypi_node::proto::HarnessUnavailable>) {
    let params = json!({ "sessionId": session, "prompt": [{ "type": "text", "text": text }] });
    let answer = client.request_with_code("session/prompt", params);
    tokio::pin!(answer);
    let (mut reply, mut asked) = (String::new(), Vec::new());
    // A model can quote the account notice. Only a text-only reply can be agy's synthetic notice.
    let mut only_text = true;
    let record = |params: &Value, reply: &mut String, only_text: &mut bool| {
        let update = &params["update"];
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") if update["content"]["type"] == "text" => {
                reply.push_str(&chunk_text(&update["content"]));
            }
            Some("agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "tool_call_update") => {
                *only_text = false
            }
            _ => {}
        }
    };
    let limit = tokio::time::sleep(Duration::from_secs(180));
    tokio::pin!(limit);
    loop {
        tokio::select! {
            done = &mut answer => {
                // What was sent before the answer is already queued: take it in.
                while let Ok(message) = incoming.try_recv() {
                    match message {
                        Incoming::Notification { params, .. } => record(&params, &mut reply, &mut only_text),
                        Incoming::Request { .. } => only_text = false,
                    }
                }
                let unavailable = match &done {
                    Ok(answer) => super::availability::refusal(agent, answer, only_text.then_some(reply.as_str())),
                    Err(error) => super::availability::rpc_refusal(error.code),
                };
                let stop = done.ok().and_then(|done| done["stopReason"].as_str().map(str::to_string));
                return (reply, stop, asked, unavailable);
            }
            _ = &mut limit => {
                client.notify("session/cancel", json!({ "sessionId": session }));
                return (reply, Some("timed out".into()), asked, None);
            }
            message = incoming.recv() => match message {
                None => return (reply, None, asked, None),
                Some(Incoming::Notification { params, .. }) => {
                    record(&params, &mut reply, &mut only_text);
                }
                Some(Incoming::Request { id, method, params }) if method == "session/request_permission" => {
                    only_text = false;
                    let options = params["options"].as_array().cloned().unwrap_or_default();
                    asked.push(options.iter().filter_map(|o| o["kind"].as_str().map(str::to_string)).collect());
                    let reject = options.iter().find(|o| o["kind"] == "reject_once").and_then(|o| o["optionId"].as_str());
                    let outcome = match (refuse, reject) {
                        (true, Some(reject)) => json!({ "outcome": "selected", "optionId": reject }),
                        _ => json!({ "outcome": "cancelled" }),
                    };
                    client.respond(id, json!({ "outcome": outcome }));
                }
                Some(Incoming::Request { id, .. }) => client.respond_error(id, -32601, "not offered"),
            }
        }
    }
}
