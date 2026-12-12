//! `nypi acp check` (decision D109): whether an ACP agent still works as NyPi uses it, said line
//! by line, with no runtime, session, or task behind it.

use std::sync::Arc;
use std::time::Duration;

use nypi_node::fabric_mcp::FabricEndpoint;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::task::AbortOnDropHandle;

use super::PROTOCOL_VERSION;
use super::translate::chunk_text;
use crate::acp::{AcpClient, AcpConnector, AcpLaunch, Incoming};

/// A completed local check. Keep only its typed outcome, never output from a harness.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct HarnessCheck {
    pub agent: String,
    pub at: String,
    pub passed: bool,
    /// Access at the time of this check. Only the ACP authentication error proves a sign-out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in: Option<bool>,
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
        crate::jsonl::append(
            &Self::path(paths),
            &Self { agent, at: chrono::Utc::now().to_rfc3339(), passed, signed_in },
        )
    }

    pub fn latest(paths: &crate::config::Paths) -> std::io::Result<std::collections::HashMap<String, Self>> {
        Ok(crate::jsonl::records::<Self>(&Self::path(paths))?
            .iter()
            .map(|check| (check.agent.clone(), check.clone()))
            .collect())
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
    pub lines: Vec<CheckLine>,
    pub signed_in: Option<bool>,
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
            say(false, format!("initialize: {error}"));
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
                report.signed_in = (error.code == Some(-32000)).then_some(false);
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

    let (text, stop, _) = check_prompt(&client, &mut incoming, &id, "Reply with the single word: ready", false).await;
    // A completed model reply demonstrates access, even if a later tool or Fabric check fails.
    report.signed_in = (stop.as_deref() == Some("end_turn")).then_some(true);
    say(
        stop.as_deref() == Some("end_turn") && text.to_lowercase().contains("ready"),
        format!("a prompt streams its reply and ends: {:?}, stop {}", text.trim(), stop.as_deref().unwrap_or("none")),
    );
    if full {
        let name = "nypi-acp-check.txt";
        let (_, stop, asked_now) = check_prompt(
            &client,
            &mut incoming,
            &id,
            &format!("Create a file named {name} in the current folder containing the word ok. If you are not allowed, say so in one sentence."),
            true,
        )
        .await;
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
    text: &str,
    refuse: bool,
) -> (String, Option<String>, Vec<Vec<String>>) {
    let params = json!({ "sessionId": session, "prompt": [{ "type": "text", "text": text }] });
    let answer = client.request("session/prompt", params);
    tokio::pin!(answer);
    let (mut reply, mut asked) = (String::new(), Vec::new());
    let limit = tokio::time::sleep(Duration::from_secs(180));
    tokio::pin!(limit);
    loop {
        tokio::select! {
            done = &mut answer => {
                // What was sent before the answer is already queued: take it in.
                while let Ok(message) = incoming.try_recv() {
                    if let Incoming::Notification { params, .. } = message
                        && params["update"]["sessionUpdate"] == "agent_message_chunk"
                    {
                        reply.push_str(&chunk_text(&params["update"]["content"]));
                    }
                }
                let stop = done.ok().and_then(|done| done["stopReason"].as_str().map(str::to_string));
                return (reply, stop, asked);
            }
            _ = &mut limit => {
                client.notify("session/cancel", json!({ "sessionId": session }));
                return (reply, Some("timed out".into()), asked);
            }
            message = incoming.recv() => match message {
                None => return (reply, None, asked),
                Some(Incoming::Notification { params, .. }) => {
                    if params["update"]["sessionUpdate"] == "agent_message_chunk" {
                        reply.push_str(&chunk_text(&params["update"]["content"]));
                    }
                }
                Some(Incoming::Request { id, method, params }) if method == "session/request_permission" => {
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
