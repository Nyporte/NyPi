//! Translate the node's ACP stream to Codex app-server v2. Each ACP session owns one thread,
//! and a prompt's request stays outstanding until that exact turn completes.

use nypi_node::{HarnessProcess, lines::Lines};
use serde_json::{Value, json};
use std::collections::HashMap;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};

use crate::acp::CodexMode;
mod wire;

/// Keep the actual process group and the protocol pump under the harness's ordinary lifetime.
pub(crate) fn adapt(mut process: HarnessProcess, mode: CodexMode) -> HarnessProcess {
    let (near, far) = tokio::io::duplex(64 << 10);
    let (reader, writer) = tokio::io::split(near);
    let stderr = process.stderr.take();
    let kill = process.killer.take();
    let pump = tokio::spawn(async move {
        let (input, mut output) = tokio::io::split(far);
        let mut acp = Lines::new(BufReader::new(input), nypi_node::link::MAX_LINE);
        let mut codex = Lines::new(BufReader::new(&mut process.reader), nypi_node::link::MAX_LINE);
        let mut bridge = Bridge::new(mode);
        loop {
            let frames = tokio::select! {
                line = acp.next_line() => match parsed(line) { Some(msg) => bridge.client(msg), None => break },
                line = codex.next_line() => match parsed(line) { Some(msg) => bridge.server(msg), None => break },
            };
            for frame in frames {
                let result = match frame {
                    Frame::Client(value) => write(&mut output, value).await,
                    Frame::Server(value) => write(&mut process.writer, value).await,
                };
                if result.is_err() {
                    return;
                }
            }
        }
    });
    HarnessProcess {
        reader: Box::new(reader),
        writer: Box::new(writer),
        stderr,
        killer: Some(Box::new(move || {
            pump.abort();
            if let Some(kill) = kill {
                kill();
            }
        })),
    }
}

fn parsed(line: std::io::Result<Option<String>>) -> Option<Value> {
    serde_json::from_str(&line.ok()??).ok()
}

async fn write(out: &mut (impl AsyncWrite + Unpin), value: Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    out.write_all(&bytes).await
}

#[derive(Debug)]
enum Frame {
    Client(Value),
    Server(Value),
}

fn result(id: Value, value: Value) -> Frame {
    Frame::Client(json!({"jsonrpc":"2.0","id":id,"result":value}))
}

fn error(id: Value, why: &str) -> Frame {
    Frame::Client(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":why}}))
}

/// Private client request supported only by the in-process Codex adapter. No identity or credential crosses it.
const PROBE_ACCOUNT: &str = "_nypi/account/read";
const PROBE_LIMITS: &str = "_nypi/account/limits";

/// The account discriminator retained from app-server. Names, email and credentials stay out of ACP.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum SignIn {
    SignedOut,
    Subscription,
    Other,
}

/// Optional reads share the remaining discovery deadline. Receiving account status before a
/// slow limits response still lets the settings page show that the user is signed in.
pub(crate) async fn probe_account(
    client: &crate::acp::AcpClient,
    deadline: tokio::time::Instant,
) -> Option<crate::acp_worker::ProbeAccount> {
    use crate::acp_worker::ProbeAccount;
    let deadline = deadline.min(tokio::time::Instant::now() + std::time::Duration::from_secs(3));
    let read = |method| tokio::time::timeout_at(deadline, client.request(method, json!({})));
    let state: SignIn = serde_json::from_value(read(PROBE_ACCOUNT).await.ok()?.ok()?).ok()?;
    let signed_in = ProbeAccount { signed_in: true, ..Default::default() };
    match state {
        SignIn::SignedOut => Some(ProbeAccount {
            unavailable: Some(nypi_node::proto::HarnessUnavailable::SignedOut),
            ..Default::default()
        }),
        SignIn::Other => Some(signed_in),
        SignIn::Subscription => {
            let limits =
                read(PROBE_LIMITS).await.ok().and_then(Result::ok).and_then(|value| serde_json::from_value(value).ok());
            Some(limits.unwrap_or(signed_in))
        }
    }
}

enum Pending {
    ProbeAccount(Value),
    ProbeLimits(Value),
    Init(Value),
    Models(Value),
    Config(Value, Value),
    Open(Value),
    Turn(String, Value),
    Forward(Value),
}

#[derive(Default)]
struct Thread {
    model: String,
    effort: Option<String>,
    prompt: Option<Value>,
    turn: Option<String>,
    cancelled: bool,
    usage: Value,
    // Started items supply the paths and command when an approval names only the item id.
    calls: HashMap<String, Value>,
    streamed: std::collections::HashSet<String>,
}

/// Codex uses distinct response contracts for tool decisions, MCP forms and turn grants.
enum ApprovalReply {
    Decision,
    Elicitation,
    Permissions(Value),
}

impl ApprovalReply {
    fn answer(&self, id: &Value, allowed: bool) -> Frame {
        let decision = if allowed { "accept" } else { "decline" };
        let result = match self {
            Self::Decision => json!({"decision":decision}),
            Self::Elicitation => json!({"action":decision,"content":if allowed {json!({})} else {Value::Null}}),
            Self::Permissions(requested) => json!({"permissions":if allowed {requested.clone()} else {json!({})},
                "scope":"turn","strictAutoReview":true}),
        };
        Frame::Server(json!({"id":id,"result":result}))
    }
}

struct Bridge {
    mode: CodexMode,
    next: u64,
    pending: HashMap<u64, Pending>,
    models: Vec<Value>,
    threads: HashMap<String, Thread>,
    // Only a real server question gets an answer from NyPi, at most once.
    questions: HashMap<String, (String, Value, ApprovalReply)>,
}

impl Bridge {
    fn new(mode: CodexMode) -> Self {
        Self {
            mode,
            next: 0,
            pending: HashMap::new(),
            models: vec![],
            threads: Default::default(),
            questions: Default::default(),
        }
    }

    fn request(&mut self, method: &str, params: Value, pending: Option<Pending>) -> Frame {
        self.next += 1;
        if let Some(pending) = pending {
            self.pending.insert(self.next, pending);
        }
        Frame::Server(json!({"id":self.next,"method":method,"params":params}))
    }

    /// Requests from the ACP client use its own ids. App-server replies are correlated in
    /// `pending`; approval replies travel in the opposite direction through `questions`.
    fn client(&mut self, message: Value) -> Vec<Frame> {
        let params = &message["params"];
        let id = message["id"].clone();
        let session = params["sessionId"].as_str().unwrap_or_default();
        let frame = match message["method"].as_str() {
            None => {
                let Some((_, original, reply)) = id.as_str().and_then(|id| self.questions.remove(id)) else {
                    return Vec::new();
                };
                let outcome = &message["result"]["outcome"];
                let allowed = outcome["outcome"] == "selected" && outcome["optionId"] == "allow";
                reply.answer(&original, allowed)
            }
            Some("initialize") => {
                let client = json!({"name":"nypi", "version":env!("CARGO_PKG_VERSION")});
                let params = json!({"clientInfo":client,"capabilities":{"experimentalApi":true}});
                self.request("initialize", params, Some(Pending::Init(id)))
            }
            Some(PROBE_ACCOUNT) => {
                self.request("account/read", json!({"refreshToken":false}), Some(Pending::ProbeAccount(id)))
            }
            Some(PROBE_LIMITS) => self.request("account/rateLimits/read", Value::Null, Some(Pending::ProbeLimits(id))),
            Some("session/new") => match wire::thread_start(params, self.mode) {
                Ok(start) => {
                    self.request("config/read", json!({"cwd":params["cwd"]}), Some(Pending::Config(id, start)))
                }
                Err(why) => error(id, &why),
            },
            Some("session/close") => {
                let thread = self.threads.remove(session);
                self.questions.retain(|_, (owner, _, _)| owner != session);
                let mut frames = Vec::new();
                if let Some(turn) = thread.and_then(|thread| thread.turn) {
                    frames.push(self.request("turn/interrupt", json!({"threadId":session,"turnId":turn}), None));
                }
                frames.push(self.request(
                    "thread/unsubscribe",
                    json!({"threadId":session}),
                    Some(Pending::Forward(id)),
                ));
                return frames;
            }
            Some(method) => {
                let Some(thread) = self.threads.get_mut(session) else {
                    return vec![error(id, "unknown Codex thread")];
                };
                match method {
                    "session/set_model" => {
                        thread.model = params["modelId"].as_str().unwrap_or_default().into();
                        thread.effort = None;
                        result(id, wire::offer(&self.models, thread))
                    }
                    "session/set_config_option" if params["configId"] == "effort" => {
                        thread.effort = params["value"].as_str().map(str::to_owned);
                        result(id, wire::offer(&self.models, thread))
                    }
                    "session/prompt" if thread.prompt.is_none() => {
                        let input = match wire::input(&params["prompt"]) {
                            Ok(input) => input,
                            Err(why) => return vec![error(id, why)],
                        };
                        thread.prompt = Some(id.clone());
                        thread.cancelled = false;
                        thread.calls.clear();
                        thread.streamed.clear();
                        thread.usage = Value::Null;
                        let params =
                            json!({"threadId":session, "input":input, "model":thread.model, "effort":thread.effort});
                        self.request("turn/start", params, Some(Pending::Turn(session.into(), id)))
                    }
                    "session/cancel" => {
                        thread.cancelled = true;
                        let Some(turn) = thread.turn.clone() else { return Vec::new() };
                        self.request("turn/interrupt", json!({"threadId":session,"turnId":turn}), None)
                    }
                    "_nypi/steer" => {
                        let Some(turn) = thread.turn.clone() else { return vec![error(id, "turn not active")] };
                        let input = match wire::input(&params["prompt"]) {
                            Ok(input) => input,
                            Err(why) => return vec![error(id, why)],
                        };
                        let params = json!({"threadId":session, "expectedTurnId":turn, "input":input});
                        self.request("turn/steer", params, Some(Pending::Forward(id)))
                    }
                    _ => error(id, "unsupported ACP request"),
                }
            }
        };
        vec![frame]
    }

    fn server(&mut self, msg: Value) -> Vec<Frame> {
        let p = &msg["params"];
        let sid = p["threadId"].as_str().unwrap_or_default();
        if let Some(method) = msg["method"].as_str() {
            if !msg["id"].is_null() {
                return vec![self.approval(method, p, &msg["id"])];
            }
            let Some(thread) = self.threads.get_mut(sid) else { return vec![] };
            if thread.prompt.is_none() {
                return vec![];
            }
            if method == "turn/started" {
                thread.turn = p["turn"]["id"].as_str().map(str::to_owned);
                return vec![];
            }
            if method == "turn/completed" {
                if thread.turn.is_none() || p["turn"]["id"].as_str() != thread.turn.as_deref() {
                    return vec![];
                }
                thread.turn = None;
                self.questions.retain(|_, (thread, _, _)| thread != sid);
                let id = thread.prompt.take().expect("active prompt");
                return vec![match p["turn"]["status"].as_str() {
                    Some("completed") => result(id, json!({"stopReason":"end_turn","usage":thread.usage})),
                    Some("interrupted") => result(id, json!({"stopReason":"cancelled","usage":thread.usage})),
                    _ => wire::failure(id, &p["turn"]["error"]),
                }];
            }
            if p["turnId"].as_str() != thread.turn.as_deref() {
                return vec![];
            }
            return wire::update(method, p, thread)
                .into_iter()
                .map(|update| {
                    Frame::Client(json!({
                        "jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":update}
                    }))
                })
                .collect();
        }
        let Some(pending) = msg["id"].as_u64().and_then(|id| self.pending.remove(&id)) else { return vec![] };
        let r = &msg["result"];
        let failure = msg.get("error");
        match pending {
            Pending::ProbeAccount(id) => {
                let state = match r["account"]["type"].as_str() {
                    Some("chatgpt") => Some(SignIn::Subscription),
                    Some("apiKey" | "amazonBedrock") => Some(SignIn::Other),
                    _ if r.get("account") == Some(&Value::Null) && r["requiresOpenaiAuth"] == true => {
                        Some(SignIn::SignedOut)
                    }
                    // A terminal authentication error is also conclusive. An unsupported method gives no status.
                    _ if failure.and_then(wire::account_error)
                        == Some(nypi_node::proto::HarnessUnavailable::SignedOut) =>
                    {
                        Some(SignIn::SignedOut)
                    }
                    _ => None,
                };
                vec![result(id, json!(state))]
            }
            Pending::ProbeLimits(id) => vec![result(id, json!(wire::account_limits(r)))],
            Pending::Turn(sid, prompt) => {
                let Some(thread) = self.threads.get_mut(&sid) else {
                    // The session closed while turn/start was in flight. Its new turn still needs stopping.
                    return r["turn"]["id"]
                        .as_str()
                        .map(|turn| self.request("turn/interrupt", json!({"threadId":sid,"turnId":turn}), None))
                        .into_iter()
                        .collect();
                };
                if thread.prompt.as_ref() != Some(&prompt) {
                    return vec![];
                }
                if failure.is_some() || r["turn"]["id"].as_str().is_none() {
                    return thread.prompt.take().map(|id| wire::failure(id, &msg["error"])).into_iter().collect();
                }
                let turn = r["turn"]["id"].clone();
                thread.turn = turn.as_str().map(str::to_owned);
                if thread.cancelled {
                    vec![self.request("turn/interrupt", json!({"threadId":sid,"turnId":turn}), None)]
                } else {
                    vec![Frame::Client(
                        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":{"sessionUpdate":"_nypi_turn_started"}}}),
                    )]
                }
            }
            Pending::Init(id)
            | Pending::Models(id)
            | Pending::Config(id, _)
            | Pending::Open(id)
            | Pending::Forward(id)
                if failure.is_some() =>
            {
                use nypi_node::proto::HarnessUnavailable::*;
                let mut error = msg["error"].clone();
                // Carry account refusals across the same ACP boundary used by other harnesses.
                if let Some(reason) = wire::account_error(&error) {
                    error["code"] = json!(match reason {
                        Quota => 402,
                        RateLimited => 429,
                        SignedOut => -32000,
                    });
                }
                vec![Frame::Client(json!({"jsonrpc":"2.0","id":id,"error":error}))]
            }
            Pending::Init(id) => vec![
                Frame::Server(json!({"method":"initialized","params":{}})),
                self.request("model/list", json!({}), Some(Pending::Models(id))),
            ],
            Pending::Models(id) => {
                self.models.extend(r["data"].as_array().into_iter().flatten().cloned());
                if let Some(cursor) = r["nextCursor"].as_str() {
                    return vec![self.request("model/list", json!({"cursor":cursor}), Some(Pending::Models(id)))];
                }
                vec![result(
                    id,
                    json!({"protocolVersion":1,"agentInfo":{"name":"codex"},"agentCapabilities":{"promptCapabilities":{"image":true},"_meta":{"nypiSteer":true}}}),
                )]
            }
            Pending::Config(id, mut params) => {
                // Codex merges MCP tables across config layers. An empty table alone leaves
                // inherited servers enabled. Resolve the thread's own cwd and disable each by name.
                let Some(config) = r["config"].as_object() else {
                    return vec![error(id, "missing Codex configuration")];
                };
                if let Some(inherited) = config.get("mcp_servers") {
                    let Some(servers) = inherited.as_object() else {
                        return vec![error(id, "invalid Codex MCP inventory")];
                    };
                    for name in servers.keys() {
                        if !params["config"]["mcp_servers"][name].is_null() {
                            return vec![error(id, "session MCP name already configured")];
                        }
                        // Principal threads inherit the user's servers alongside their own bridge.
                        if self.mode != CodexMode::Principal {
                            params["config"]["mcp_servers"][name] = json!({"enabled":false});
                        }
                    }
                }
                vec![self.request("thread/start", params, Some(Pending::Open(id)))]
            }
            Pending::Open(id) => {
                let Some(sid) = r["thread"]["id"].as_str() else { return vec![error(id, "missing Codex thread id")] };
                // Verify effective policy before accepting a thread. Managed requirements and older
                // binaries can change or reject requested settings.
                let (approval, sandbox) = if self.mode == CodexMode::Skip {
                    ("never", "dangerFullAccess")
                } else {
                    ("untrusted", "readOnly")
                };
                if r["approvalPolicy"] != approval
                    || r["sandbox"]["type"] != sandbox
                    || r["approvalsReviewer"] != "user"
                {
                    return vec![
                        self.request("thread/unsubscribe", json!({"threadId":sid}), None),
                        error(id, "Codex did not confirm the requested approval and sandbox policies"),
                    ];
                }
                let thread = Thread {
                    model: r["model"].as_str().unwrap_or_default().into(),
                    effort: r["reasoningEffort"].as_str().map(str::to_owned),
                    ..Default::default()
                };
                let mut answer = wire::offer(&self.models, &thread);
                answer["sessionId"] = json!(sid);
                self.threads.insert(sid.into(), thread);
                vec![result(id, answer)]
            }
            Pending::Forward(id) => vec![result(id, r.clone())],
        }
    }

    /// Missing targets, additional privileges and unknown server requests fail closed.
    fn approval(&mut self, method: &str, p: &Value, id: &Value) -> Frame {
        let (kind, reply) = match method {
            "item/commandExecution/requestApproval" => ("execute", ApprovalReply::Decision),
            "item/fileChange/requestApproval" => ("edit", ApprovalReply::Decision),
            "item/permissions/requestApproval" => ("other", ApprovalReply::Permissions(p["permissions"].clone())),
            "mcpServer/elicitation/request" => ("other", ApprovalReply::Elicitation),
            _ => return Frame::Server(json!({"id":id,"error":{"code":-32601,"message":"unsupported server request"}})),
        };
        let deny = || reply.answer(id, false);
        let sid = p["threadId"].as_str().unwrap_or_default();
        let Some(thread) = self.threads.get(sid) else { return deny() };
        let uncorrelated = p["turnId"].is_null() && matches!(reply, ApprovalReply::Elicitation);
        if thread.turn.is_none()
            || thread.prompt.is_none()
            || (!uncorrelated && thread.turn.as_deref() != p["turnId"].as_str())
        {
            return deny();
        }
        let item = p["itemId"].as_str().unwrap_or_default();
        let mut call =
            thread.calls.get(item).cloned().unwrap_or_else(|| json!({"toolCallId":item,"name":kind,"kind":kind}));
        if matches!(reply, ApprovalReply::Elicitation) {
            // Only the harness-generated confirmation is an approval. Forms asking for data
            // and browser sign-ins need actual user input.
            let meta = &p["_meta"];
            if !matches!(p["mode"].as_str(), Some("form" | "openai/form"))
                || meta["codex_approval_kind"] != "mcp_tool_call"
                || meta["codex_requires_user_input"] == true
                || p["requestedSchema"]["properties"].as_object().is_none_or(|fields| !fields.is_empty())
                || p["requestedSchema"]["required"].as_array().is_some_and(|keys| !keys.is_empty())
            {
                return deny();
            }
            let (Some(server), Some(tool)) = (p["serverName"].as_str(), meta["tool_name"].as_str()) else {
                return deny();
            };
            // Keep server and tool separate so a crafted name cannot look like the nonce server.
            let eager = format!("mcp__{server}__{tool}");
            let mut matches = thread
                .calls
                .iter()
                .filter(|(_, call)| call["name"] == eager && call["rawInput"] == meta["tool_params"]);
            let item = matches.next().map(|(id, _)| id).filter(|_| matches.next().is_none());
            if uncorrelated && item.is_none() {
                return deny();
            }
            let call_id = item.cloned().unwrap_or_else(|| format!("mcp-{id}"));
            call = json!({"toolCallId":call_id, "kind":"other","name":"call_mcp_tool",
                "rawInput":{"ServerName":server,"ToolName":tool,"Arguments":meta["tool_params"]}});
        } else if let ApprovalReply::Permissions(profile) = &reply {
            let Some(paths) = wire::permission_paths(profile) else { return deny() };
            call = json!({"toolCallId":item,"name":"permissions","kind":"edit","locations":paths,"rawInput":profile});
        } else if kind == "execute" {
            if let Some(command) = p["command"].as_str() {
                call["rawInput"] = json!({"command":command,"cwd":p["cwd"]});
            }
            if call["rawInput"]["command"].as_str().is_none() {
                return deny();
            }
            if let Some(profile) = p.get("additionalPermissions").filter(|value| !value.is_null()) {
                let Some(paths) = wire::permission_paths(profile) else { return deny() };
                call["locations"] = json!(paths);
                call["rawInput"]["additionalPermissions"] = profile.clone();
            }
            if let Some(network) = p.get("networkApprovalContext").filter(|value| !value.is_null()) {
                if network["host"].as_str().is_none() || network["protocol"].as_str().is_none() {
                    return deny();
                }
                call["rawInput"]["networkApprovalContext"] = network.clone();
            }
        } else if !p["grantRoot"].is_null() || call["locations"].as_array().is_none_or(Vec::is_empty) {
            return deny();
        }
        self.next += 1;
        let key = format!("ask-{}", self.next);
        self.questions.insert(key.clone(), (sid.into(), id.clone(), reply));
        Frame::Client(json!({"jsonrpc":"2.0","id":key,"method":"session/request_permission","params":{
            "sessionId":sid,"toolCall":call,"options":[{"kind":"allow_once","optionId":"allow"},{"kind":"reject_once","optionId":"deny"}]
        }}))
    }
}

#[cfg(test)]
mod tests;
