//! Codex thread policy, model offers, prompt blocks and item updates in the ACP vocabulary.

use super::{CodexMode, Thread};
use nypi_node::proto::{McpServerConfig, NamedValue};
use serde_json::{Map, Value, json};

fn named(values: Vec<NamedValue>) -> Map<String, Value> {
    values.into_iter().map(|v| (v.name, Value::String(v.value))).collect()
}

/// A thread gets only the servers supplied with its session. A Principal thread has no
/// execution environment. Command and file approvals still pass through the shared lockdown.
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
        CodexMode::Principal => ("untrusted", "read-only"),
        CodexMode::Inspect => ("untrusted", "read-only"),
        CodexMode::Skip => ("never", "danger-full-access"),
    };
    let mut start = json!({"cwd":p["cwd"],"ephemeral":true,"approvalPolicy":approval,"sandbox":sandbox,
        "approvalsReviewer":"user","config":{"mcp_servers":servers}});
    if mode == CodexMode::Principal {
        start["environments"] = json!([]);
        start["selectedCapabilityRoots"] = json!([]);
        start["config"]["web_search"] = json!("disabled");
        start["config"]["features"] = json!({"shell_tool":false,"unified_exec":false,"apply_patch_freeform":false,
            "multi_agent":false,"multi_agent_v2":false,"plugins":false,"apps":false,"hooks":false,
            "browser_use":false,"computer_use":false,"image_generation":false,"js_repl":false});
    }
    Ok(start)
}

pub(super) fn offer(models: &[Value], thread: &Thread) -> Value {
    let available: Vec<_> = models.iter().map(|m| json!({"modelId":m["model"],"name":m["displayName"]})).collect();
    let model = models.iter().find(|m| m["model"] == thread.model);
    let options: Vec<_> = model
        .and_then(|m| m["supportedReasoningEfforts"].as_array())
        .into_iter()
        .flatten()
        .map(|v| json!({"value":v["reasoningEffort"],"name":v["reasoningEffort"]}))
        .collect();
    let effort = thread.effort.as_deref().or_else(|| model.and_then(|m| m["defaultReasoningEffort"].as_str()));
    json!({"models":{"currentModelId":thread.model,"availableModels":available},
        "configOptions":[{"id":"effort","category":"thought_level","type":"select","currentValue":effort,"options":options}]})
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

/// Unknown tool-bearing items are reported as foreign tools so the Principal's lockdown can judge them.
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
            item["aggregatedOutput"].clone(),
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
