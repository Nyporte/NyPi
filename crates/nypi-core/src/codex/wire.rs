//! Codex thread policy, model offers, prompt blocks and item updates in the ACP vocabulary.

use super::{CodexMode, Thread};
use nypi_node::proto::{McpServerConfig, NamedValue};
use serde_json::{Map, Value, json};

fn named(values: Vec<NamedValue>) -> Map<String, Value> {
    values.into_iter().map(|v| (v.name, Value::String(v.value))).collect()
}

/// Add the session's bridge to the Codex thread. Inspected tools ask for one-off approval.
pub(super) fn thread_start(p: &Value, mode: CodexMode) -> Result<Value, String> {
    let mut servers = Map::new();
    for server in p["mcpServers"].as_array().into_iter().flatten() {
        let server: McpServerConfig =
            serde_json::from_value(server.clone()).map_err(|_| "invalid session MCP server")?;
        let (name, config) = match server {
            McpServerConfig::Http { name, url, headers, .. } => {
                (name, json!({"url":url,"http_headers":named(headers)}))
            }
            McpServerConfig::Stdio { name, command, args, env } => {
                (name, json!({"command":command,"args":args,"env":named(env)}))
            }
        };
        servers.insert(name, config);
    }
    let (approval, sandbox) = match mode {
        CodexMode::Principal | CodexMode::Inspect => ("untrusted", "read-only"),
        CodexMode::Skip => ("never", "danger-full-access"),
    };
    Ok(json!({"cwd":p["cwd"],"ephemeral":true,"approvalPolicy":approval,"sandbox":sandbox,
        "approvalsReviewer":"user","config":{"mcp_servers":servers}}))
}

/// The session's models and efforts in ACP's terms. The current effort is the one a turn sends
/// (`turn/start`), or none while it sends none and Codex chooses: never a default the turn would
/// not send, which would keep `session::configure` from setting the level asked for.
pub(super) fn offer(models: &[Value], thread: &Thread) -> Value {
    let available: Vec<_> = models.iter().map(|m| json!({"modelId":m["model"],"name":m["displayName"]})).collect();
    let options: Vec<_> = efforts(models, &thread.model)
        .unwrap_or_default()
        .into_iter()
        .map(|effort| json!({"value":effort,"name":effort}))
        .collect();
    json!({"models":{"currentModelId":thread.model,"availableModels":available},
        "configOptions":[{"id":"effort","category":"thought_level","type":"select","currentValue":thread.effort,"options":options}]})
}

/// The efforts `model` supports, when app-server listed the model with its efforts: an empty list
/// is a model that takes none, so every effort is refused. None when the model or its list is not
/// there, or the list holds nothing readable, and app-server judges what is sent.
pub(super) fn efforts<'a>(models: &'a [Value], model: &str) -> Option<Vec<&'a str>> {
    let listed = models.iter().find(|m| m["model"] == model)?["supportedReasoningEfforts"].as_array()?;
    let efforts: Vec<&str> = listed
        .iter()
        .filter_map(|v| v["reasoningEffort"].as_str())
        .filter(|effort| !effort.trim().is_empty())
        .collect();
    (listed.is_empty() || !efforts.is_empty()).then_some(efforts)
}

pub(super) fn input(blocks: &Value) -> Result<Vec<Value>, &'static str> {
    blocks
        .as_array()
        .ok_or("missing prompt blocks")?
        .iter()
        .map(|block| match block["type"].as_str() {
            Some("text") => Ok(json!({"type":"text","text":block["text"]})),
            Some("image") => {
                let mime = block["mimeType"].as_str().ok_or("missing image type")?;
                let data = block["data"].as_str().ok_or("missing image")?;
                Ok(json!({"type":"image","url":format!("data:{mime};base64,{data}")}))
            }
            _ => Err("unsupported Codex input block"),
        })
        .collect()
}

fn chunk(kind: &str, text: &Value) -> Option<Value> {
    text.as_str().filter(|s| !s.is_empty()).map(|s| json!({"sessionUpdate":kind,"content":{"type":"text","text":s}}))
}

/// Unknown tool-bearing items are reported as foreign tools so the Inspector can judge the reported action.
pub(super) fn update(method: &str, p: &Value, thread: &mut Thread) -> Option<Value> {
    match method {
        "thread/tokenUsage/updated" => {
            let last = &p["tokenUsage"]["last"];
            let cached = last["cachedInputTokens"].as_u64().unwrap_or_default();
            thread.usage = json!({"inputTokens":last["inputTokens"].as_u64().unwrap_or_default().saturating_sub(cached),
                "cachedReadTokens":cached,"outputTokens":last["outputTokens"],"totalTokens":last["totalTokens"]});
            return None;
        }
        "item/agentMessage/delta" => {
            thread.streamed.insert(p["itemId"].as_str()?.into());
            return chunk("agent_message_chunk", &p["delta"]);
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            return chunk("agent_thought_chunk", &p["delta"]);
        }
        "item/started" | "item/completed" => {}
        _ => return None,
    }
    let item = &p["item"];
    let id = item["id"].as_str()?;
    let ended = method == "item/completed";
    let kind = item["type"].as_str()?;
    let (name, kind, input, output) = match kind {
        "agentMessage" => {
            return if ended && !thread.streamed.remove(id) {
                chunk("agent_message_chunk", &item["text"])
            } else {
                None
            };
        }
        "reasoning" | "userMessage" | "contextCompaction" | "plan" => return None,
        "commandExecution" => (
            "commandExecution".into(),
            "execute",
            json!({"command":item["command"],"cwd":item["cwd"]}),
            // A process exit distinguishes execution from a rejected declaration.
            if item["exitCode"].is_number() {
                json!({"output":item["aggregatedOutput"],"exitCode":item["exitCode"]})
            } else {
                item["aggregatedOutput"].clone()
            },
        ),
        "fileChange" => ("fileChange".into(), "edit", json!({"changes":item["changes"]}), Value::Null),
        "mcpToolCall" => (
            format!("mcp__{}__{}", item["server"].as_str()?, item["tool"].as_str()?),
            "other",
            item["arguments"].clone(),
            item["result"].clone(),
        ),
        other => (other.to_string(), "other", item.clone(), Value::Null),
    };
    let failed =
        matches!(item["status"].as_str(), Some("failed" | "declined" | "cancelled")) || !item["error"].is_null();
    let mut call = json!({"sessionUpdate":if ended {"tool_call_update"} else {"tool_call"},"toolCallId":id,
        "name":name,"title":name,"kind":kind,"rawInput":input,"status":if !ended {"in_progress"} else if failed {"failed"} else {"completed"}});
    if kind == "edit" {
        let paths: Vec<_> = item["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["path"].as_str())
            .map(|path| json!({"path":path}))
            .collect();
        call["locations"] = json!(paths);
    }
    if ended {
        thread.calls.remove(id);
        call["rawOutput"] = output;
    } else {
        thread.calls.insert(id.into(), call.clone());
    }
    Some(call)
}

/// Only Codex's general bucket describes this runner. Other model-specific windows may be exhausted independently.
pub(super) fn account_limits(answer: &Value) -> crate::acp_worker::ProbeAccount {
    use nypi_node::proto::HarnessUnavailable::{Quota, RateLimited};
    let legacy = &answer["rateLimits"];
    let named = answer["rateLimitsByLimitId"].as_object();
    let bucket = named.and_then(|rows| rows.get("codex")).filter(|row| row.is_object()).or_else(|| {
        // Old servers have only an unnamed legacy snapshot. When multiple named buckets exist,
        // an unnamed legacy mirror cannot identify which workload incurred the usage.
        let global = match legacy["limitId"].as_str() {
            Some(id) => id == "codex",
            None => named.is_none_or(|rows| rows.is_empty()),
        };
        (global && legacy.is_object()).then_some(legacy)
    });
    let percent =
        |window: &str| bucket.and_then(|b| b[window]["usedPercent"].as_u64()).and_then(|v| u32::try_from(v).ok());
    // A full window alone is not a refusal. An account can have extra credits.
    let unavailable = match bucket.and_then(|b| b["rateLimitReachedType"].as_str()) {
        Some("rate_limit_reached") => Some(RateLimited),
        Some(
            "workspace_owner_credits_depleted"
            | "workspace_member_credits_depleted"
            | "workspace_owner_usage_limit_reached"
            | "workspace_member_usage_limit_reached",
        ) => Some(Quota),
        _ => None,
    };
    crate::acp_worker::ProbeAccount {
        signed_in: true,
        unavailable,
        primary_used_percent: percent("primary"),
        secondary_used_percent: percent("secondary"),
    }
}

/// Both prompt completion and startup RPC failures carry the same CodexErrorInfo.
pub(super) fn account_error(error: &Value) -> Option<nypi_node::proto::HarnessUnavailable> {
    use nypi_node::proto::HarnessUnavailable::*;
    let info = error.get("codexErrorInfo").unwrap_or(&error["data"]["codexErrorInfo"]);
    let status = info["httpConnectionFailed"]["httpStatusCode"]
        .as_i64()
        .or_else(|| info["responseStreamConnectionFailed"]["httpStatusCode"].as_i64())
        .or_else(|| error["code"].as_i64());
    match (info.as_str(), status) {
        (Some("usageLimitExceeded" | "sessionBudgetExceeded"), _) | (_, Some(402)) => Some(Quota),
        (Some("unauthorized"), _) | (_, Some(401)) => Some(SignedOut),
        (_, Some(429)) => Some(RateLimited),
        _ => None,
    }
}

/// Preserve an unclassified failure as an error. Only account refusals prove non-service.
pub(super) fn failure(id: Value, error: &Value) -> super::Frame {
    use nypi_node::proto::HarnessUnavailable::*;
    let info = error.get("codexErrorInfo").unwrap_or(&error["data"]["codexErrorInfo"]);
    if error.is_null()
        || info.get("responseStreamDisconnected").is_some()
        || info.get("responseTooManyFailedAttempts").is_some()
    {
        // A stream lost after dispatch can have unreported effects even without a completed item.
        return super::Frame::Client(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,
            "message":error["message"].as_str().unwrap_or("Codex turn outcome unknown"),
            "data":{"nypiDispatch":"outcomeUnknown"}}}));
    }
    let stop = match account_error(error) {
        Some(Quota) => "quota_exceeded",
        Some(RateLimited) => "rate_limited",
        Some(SignedOut) => "authentication_required",
        None => return super::error(id, error["message"].as_str().unwrap_or("Codex turn failed")),
    };
    super::result(id, json!({"stopReason":stop}))
}

/// Only concrete grants whose entire scope the Inspector can inspect are expressible.
/// Enforce subsequent command review even after a turn-scoped grant.
pub(super) fn permission_paths(profile: &Value) -> Option<Vec<Value>> {
    let object = profile.as_object()?;
    if object.keys().any(|key| key != "fileSystem" && key != "network") {
        return None;
    }
    if let Some(network) = profile.get("network").filter(|v| !v.is_null())
        && (network.as_object()?.keys().any(|key| key != "enabled")
            || !(network["enabled"].is_boolean() || network["enabled"].is_null()))
    {
        return None;
    }
    let mut paths = Vec::new();
    let mut add = |path: &Value| {
        let path = path.as_str()?;
        std::path::Path::new(path).is_absolute().then(|| paths.push(json!({"path":path})))
    };
    if let Some(fs) = profile.get("fileSystem").filter(|v| !v.is_null()) {
        for (key, value) in fs.as_object()? {
            if value.is_null() {
                continue;
            }
            match key.as_str() {
                "read" | "write" => {
                    for path in value.as_array()? {
                        add(path)?;
                    }
                }
                "entries" => {
                    for entry in value.as_array()? {
                        if entry["path"]["type"] != "path"
                            || !matches!(entry["access"].as_str(), Some("read" | "write"))
                        {
                            return None;
                        }
                        add(&entry["path"]["path"])?;
                    }
                }
                _ => return None,
            }
        }
    }
    Some(paths)
}
