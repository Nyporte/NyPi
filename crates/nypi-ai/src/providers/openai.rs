//! OpenAI Chat Completions adapter. Works with any OpenAI-compatible server through `base_url`
//! (OpenAI, OpenRouter, DeepSeek, Groq, Ollama, vLLM, llama.cpp, ...).

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::event::{EventSender, MessageBuilder};
use crate::models::Model;
use crate::provider::{StreamOptions, post_json};
use crate::providers::common::{self, Ended, Next};
use crate::types::{ContentBlock, Context, Message, StopReason, Usage, text_of};

/// Fields different servers use for streamed reasoning text. The field a block arrived in is
/// stored as its signature so replay sends it back the same way.
const REASONING_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_text"];

/// The content of a reply that was only reasoning.
const REASONING_ONLY: &str = "(no reply yet, only reasoning)";

pub(crate) async fn run(model: Model, ctx: Context, opts: StreamOptions, tx: EventSender) {
    let mut builder = MessageBuilder::start(&model, tx);
    let mut headers: Vec<(String, String)> = model.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    match &opts.api_key {
        Some(key) => headers.push(("authorization".into(), format!("Bearer {key}"))),
        // Local servers (Ollama, llama.cpp) usually need no key.
        None if !is_local(&model.base_url) => return common::no_key(builder, &model),
        None => {}
    }
    let body = build_request(&model, &ctx, &opts);
    let url = format!("{}/chat/completions", model.base_url.trim_end_matches('/'));
    let response = match post_json(&url, &headers, &body, &opts.cancel).await {
        Ok(response) => response,
        Err(failure) => return common::fail(builder, failure),
    };
    let mut state = StreamState::default();
    let ended = common::read_sse(response, &opts.cancel, |event| {
        if event.data.trim() == "[DONE]" {
            return Next::Finish(StopReason::Stop, None);
        }
        let Ok(chunk) = serde_json::from_str::<Value>(&event.data) else { return Next::Continue };
        if let Some(error) = chunk.get("error").filter(|e| !e.is_null()) {
            let message = error["message"].as_str().map(str::to_string).unwrap_or_else(|| error.to_string());
            return Next::Finish(StopReason::Error, Some(message));
        }
        state.apply(&mut builder, &chunk);
        Next::Continue
    })
    .await;
    match ended {
        Ok(Ended::Finished(StopReason::Error, error)) => builder.finish(StopReason::Error, error),
        // `[DONE]`, or a body that ended without it: the reply is what the chunks said.
        Ok(_) => state.finish(builder),
        Err(failure) => common::fail(builder, failure),
    }
}

/// Whether `base_url` names a server on this machine (a local model needs no key): its host as
/// the URL parses it, so `http://localhost.example.com` or a path holding `://127.0.0.1` is not.
fn is_local(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else { return false };
    let Some(host) = url.host_str() else { return false };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback() || ip.is_unspecified(),
        Err(_) => false,
    }
}

#[derive(Default)]
struct StreamState {
    /// Stream tool index -> builder content index.
    tools: HashMap<u64, usize>,
    finish_reason: Option<String>,
    received_any: bool,
}

impl StreamState {
    fn apply(&mut self, builder: &mut MessageBuilder, chunk: &Value) {
        if let Some(usage) = chunk.get("usage").filter(|u| u.is_object()) {
            // Where the cached count is differs by server: OpenAI and OpenRouter put it in the
            // details, DeepSeek and Kimi beside `prompt_tokens`. Writes are OpenRouter's, which
            // counts them inside `prompt_tokens` too (Pi's `parseChunkUsage`).
            let details = &usage["prompt_tokens_details"];
            let cached = [&details["cached_tokens"], &usage["prompt_cache_hit_tokens"], &usage["cached_tokens"]];
            *builder.usage_mut() = Usage::from_inclusive_prompt(
                usage["prompt_tokens"].as_u64().unwrap_or(0),
                usage["completion_tokens"].as_u64().unwrap_or(0),
                cached.into_iter().find_map(Value::as_u64).unwrap_or(0),
                details["cache_write_tokens"].as_u64().unwrap_or(0),
                usage["total_tokens"].as_u64(),
            );
        }
        let Some(choice) = chunk["choices"].get(0) else { return };
        self.received_any = true;
        let delta = &choice["delta"];
        for field in REASONING_FIELDS {
            if let Some(text) = delta[field].as_str().filter(|t| !t.is_empty()) {
                if !builder.last_is_thinking() {
                    builder.begin_thinking(false, Some(field.to_string()));
                }
                builder.thinking(text);
                // Some servers mirror the same text in two fields; take the first only.
                break;
            }
        }
        if let Some(text) = delta["content"].as_str() {
            builder.text(text);
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let stream_index = call["index"].as_u64().unwrap_or(0);
                let id = call["id"].as_str();
                let name = call["function"]["name"].as_str();
                let index = match self.tools.get(&stream_index) {
                    Some(index) => {
                        builder.tool_call_identity(*index, id, name);
                        *index
                    }
                    None => {
                        let fallback_id = format!("call_{}", uuid::Uuid::new_v4().simple());
                        let index = builder.tool_call_start(id.unwrap_or(&fallback_id), name.unwrap_or_default());
                        self.tools.insert(stream_index, index);
                        index
                    }
                };
                if let Some(arguments) = call["function"]["arguments"].as_str() {
                    builder.tool_call_delta(index, arguments);
                }
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish_reason = Some(reason.to_string());
        }
    }

    fn finish(self, builder: MessageBuilder) {
        let (stop, error) = match self.finish_reason.as_deref() {
            Some("length") => (StopReason::Length, None),
            Some("tool_calls") | Some("function_call") => (StopReason::ToolUse, None),
            Some("content_filter") => (StopReason::Error, Some("Response blocked by content filter".into())),
            Some(_) if builder.has_tool_calls() => (StopReason::ToolUse, None),
            Some(_) => (StopReason::Stop, None),
            None if builder.has_tool_calls() => (StopReason::ToolUse, None),
            None if self.received_any => (StopReason::Stop, None),
            None => (StopReason::Error, Some("Stream ended without a response".into())),
        };
        builder.finish(stop, error);
    }
}

pub(crate) fn build_request(model: &Model, ctx: &Context, opts: &StreamOptions) -> Value {
    let ctx = &crate::transcript::prepare(ctx, model);
    let compat = &model.compat;
    let mut messages = Vec::new();
    if !ctx.system_prompt.is_empty() {
        let role = if model.reasoning && compat.supports_developer_role { "developer" } else { "system" };
        messages.push(json!({ "role": role, "content": ctx.system_prompt }));
    }
    messages.extend(convert_messages(&ctx.messages, model));

    let mut body = json!({ "model": model.id, "messages": messages, "stream": true });
    if compat.supports_usage_in_streaming != Some(false) {
        body["stream_options"] = json!({ "include_usage": true });
    }
    if let Some(max_tokens) = opts.max_tokens {
        let field = compat.max_tokens_field.as_deref().unwrap_or("max_completion_tokens");
        body[field] = json!(max_tokens);
    }
    if !ctx.tools.is_empty() {
        body["tools"] = ctx
            .tools
            .iter()
            .map(|t| {
                json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": t.parameters } })
            })
            .collect();
    }
    if let Some(temperature) = common::temperature(model, opts) {
        body["temperature"] = json!(temperature);
    }
    apply_reasoning(&mut body, model, opts);
    body
}

/// Request reasoning in the dialect the server understands (Pi's `thinkingFormat`).
fn apply_reasoning(body: &mut Value, model: &Model, opts: &StreamOptions) {
    if !model.reasoning {
        return;
    }
    let effort = model.native_effort(opts.thinking);
    let on = effort.is_some();
    let off_value = model.thinking_level_map.get("off").cloned().unwrap_or(Some("none".into()));
    let compat = &model.compat;
    let set_effort = |body: &mut Value| {
        if let Some(effort) = &effort
            && compat.supports_reasoning_effort
        {
            body["reasoning_effort"] = json!(effort);
        }
    };
    match compat.thinking_format.as_deref() {
        Some("openrouter") => {
            if let Some(effort) = &effort {
                body["reasoning"] = json!({ "effort": effort });
            } else if let Some(off) = off_value {
                body["reasoning"] = json!({ "effort": off });
            }
        }
        Some("deepseek") | Some("zai") => {
            body["thinking"] = json!({ "type": if on { "enabled" } else { "disabled" } });
            set_effort(body);
        }
        Some("qwen") => {
            body["enable_thinking"] = json!(on);
            set_effort(body);
        }
        Some("together") => {
            body["reasoning"] = json!({ "enabled": on });
            set_effort(body);
        }
        _ => {
            if on {
                set_effort(body);
            } else if compat.supports_reasoning_effort
                && let Some(off) = off_value
            {
                body["reasoning_effort"] = json!(off);
            }
        }
    }
}

fn convert_messages(messages: &[Message], model: &Model) -> Vec<Value> {
    let mut out = Vec::new();
    // OpenAI tool messages cannot carry images; they follow the tool batch as a user message.
    let mut pending_images: Vec<Value> = Vec::new();
    let flush_images = |out: &mut Vec<Value>, images: &mut Vec<Value>| {
        if !images.is_empty() {
            let mut content = vec![json!({ "type": "text", "text": "Images from the tool results above:" })];
            content.append(images);
            out.push(json!({ "role": "user", "content": content }));
        }
    };
    for message in messages {
        match message {
            // Only for a model that takes updates in place (`transcript::prepare`); otherwise an
            // update is a user turn by now.
            Message::System(system) => {
                flush_images(&mut out, &mut pending_images);
                let text = crate::transcript::render_update(system);
                if !text.is_empty() {
                    let role =
                        if model.reasoning && model.compat.supports_developer_role { "developer" } else { "system" };
                    out.push(json!({ "role": role, "content": text }));
                }
            }
            Message::User(user) => {
                flush_images(&mut out, &mut pending_images);
                out.push(json!({ "role": "user", "content": user_content(&user.content) }));
            }
            Message::Assistant(assistant) => {
                flush_images(&mut out, &mut pending_images);
                let text = text_of(&assistant.content);
                let mut entry =
                    json!({ "role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) } });
                let mut reasoning: HashMap<&str, String> = HashMap::new();
                for block in &assistant.content {
                    if let ContentBlock::Thinking { thinking, signature: Some(field), .. } = block
                        && let Some(field) = REASONING_FIELDS.iter().find(|f| **f == field)
                    {
                        let text = reasoning.entry(field).or_default();
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(thinking);
                    }
                }
                let reasoned = reasoning.values().any(|text| !text.trim().is_empty());
                for (field, text) in reasoning {
                    entry[field] = json!(text);
                }
                if model.compat.requires_reasoning_content_on_assistant_messages
                    && entry.get("reasoning_content").is_none()
                {
                    entry["reasoning_content"] = json!("");
                }
                let calls: Vec<Value> = assistant
                    .tool_calls()
                    .into_iter()
                    .map(|call| {
                        json!({ "id": call.id, "type": "function", "function": { "name": call.name, "arguments": call.arguments.to_string() } })
                    })
                    .collect();
                let has_calls = !calls.is_empty();
                if has_calls {
                    entry["tool_calls"] = Value::Array(calls);
                }
                // Cut off (or stopped) while it was still thinking: left out, the model would lose
                // the thought it is asked to go on with, and two user turns would stand side by
                // side. Servers refuse an assistant message without content or calls, so it says
                // that there is none (decision D134; Pi leaves the message out).
                if text.is_empty() && !has_calls && reasoned {
                    entry["content"] = json!(REASONING_ONLY);
                }
                if !text.is_empty() || has_calls || reasoned {
                    out.push(entry);
                }
            }
            Message::ToolResult(result) => {
                let mut text = text_of(&result.content);
                if text.is_empty() {
                    text = "(empty result)".into();
                }
                out.push(json!({ "role": "tool", "tool_call_id": result.tool_call_id, "content": text }));
                for block in &result.content {
                    if let ContentBlock::Image { data, mime_type } = block {
                        pending_images.push(image_part(data, mime_type));
                    }
                }
            }
        }
    }
    flush_images(&mut out, &mut pending_images);
    out
}

fn user_content(blocks: &[ContentBlock]) -> Value {
    if blocks.iter().all(|b| matches!(b, ContentBlock::Text { .. })) {
        return json!(text_of(blocks));
    }
    Value::Array(
        blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(json!({ "type": "text", "text": text })),
                ContentBlock::Image { data, mime_type } => Some(image_part(data, mime_type)),
                _ => None,
            })
            .collect(),
    )
}

fn image_part(data: &str, mime_type: &str) -> Value {
    json!({ "type": "image_url", "image_url": { "url": format!("data:{mime_type};base64,{data}") } })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ModelRegistry, ThinkingLevel};

    #[test]
    fn deepseek_reasoning_is_requested_and_replayed() {
        let registry = ModelRegistry::builtin();
        let model = registry.all().iter().find(|m| m.provider == "deepseek" && m.reasoning).unwrap().clone();
        let mut assistant = crate::types::AssistantMessage::empty("openai-completions", &model.provider, &model.id);
        assistant.content = vec![
            ContentBlock::Thinking {
                thinking: "plan".into(),
                signature: Some("reasoning_content".into()),
                redacted: false,
            },
            ContentBlock::text("answer"),
        ];
        let ctx = Context {
            system_prompt: "sys".into(),
            messages: vec![Message::user_text("q"), Message::Assistant(assistant), Message::user_text("q2")],
            tools: vec![],
        };
        let opts = StreamOptions { thinking: ThinkingLevel::High, ..Default::default() };
        let body = build_request(&model, &ctx, &opts);
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["messages"][2]["reasoning_content"], "plan");
        assert_eq!(body["messages"][2]["content"], "answer");
    }

    #[test]
    fn prompt_updates_go_in_place_only_when_the_model_takes_them() {
        use crate::types::{Sections, SystemMessage};
        let registry = ModelRegistry::builtin();
        let mut model = registry.all().iter().find(|m| m.api == crate::models::Api::OpenAiCompletions).unwrap().clone();
        let section = |name: &str, text: &str| Sections(vec![(name.to_string(), Some(text.to_string()))]);
        let ctx = Context {
            system_prompt: String::new(),
            messages: vec![
                Message::System(SystemMessage {
                    sections: section("goals", "<goals>a</goals>"),
                    timestamp: 1,
                    ..Default::default()
                }),
                Message::user_text("q"),
                Message::System(SystemMessage {
                    sections: section("goals", "<goals>b</goals>"),
                    timestamp: 2,
                    ..Default::default()
                }),
                Message::user_text("q2"),
            ],
            tools: vec![],
        };
        let opts = StreamOptions::default();
        // Not verified to take them: the head stays as cached all the same (decision D104), and
        // the update is a user turn.
        model.compat.supports_mid_convo_system_messages = false;
        let as_user = build_request(&model, &ctx, &opts);
        assert_eq!(as_user["messages"][0]["content"], "<goals>a</goals>", "the head is never refolded");
        assert_eq!(as_user["messages"][2]["role"], "user");
        let update = as_user["messages"][2]["content"].as_str().unwrap_or_default();
        assert!(update.starts_with("[System update]\n") && update.contains("<goals>b</goals>"), "{update}");

        model.compat.supports_mid_convo_system_messages = true;
        let in_place = build_request(&model, &ctx, &opts);
        assert_eq!(in_place["messages"][0]["content"], "<goals>a</goals>", "the head stays as cached");
        assert_eq!(in_place["messages"][2]["content"], "Updated system prompt section \"goals\":\n\n<goals>b</goals>");
        assert_eq!(in_place["messages"][3]["role"], "user");
    }

    #[test]
    fn local_is_decided_by_the_parsed_host() {
        for url in [
            "http://localhost:11434/v1",
            "http://LOCALHOST/v1",
            "http://127.0.0.1:8080/v1",
            "http://127.0.0.2/v1",
            "http://[::1]:1234",
            "http://0.0.0.0:8000",
        ] {
            assert!(is_local(url), "{url}");
        }
        for url in [
            "http://localhost.evil.example.com",
            "https://api.example.com/v1?next=http://127.0.0.1",
            "https://api.example.com/://localhost",
            "http://user@api.example.com",
            "not a url",
        ] {
            assert!(!is_local(url), "{url}");
        }
    }

    /// A reply that was only reasoning goes back with its reasoning and valid content; one with
    /// nothing at all is still left out.
    #[test]
    fn a_reasoning_only_reply_is_replayed() {
        let registry = ModelRegistry::builtin();
        let model = registry.all().iter().find(|m| m.provider == "deepseek" && m.reasoning).unwrap().clone();
        let reply = |thinking: &str| {
            let mut reply = crate::types::AssistantMessage::empty("openai-completions", &model.provider, &model.id);
            let signature = Some("reasoning_content".to_string());
            reply.content = vec![ContentBlock::Thinking { thinking: thinking.into(), signature, redacted: false }];
            Message::Assistant(reply)
        };
        let messages = [Message::user_text("q"), reply("half a plan"), Message::user_text("go on"), reply(" ")];
        let sent = convert_messages(&messages, &model);
        assert_eq!(sent.len(), 3);
        assert_eq!((&sent[1]["role"], &sent[1]["reasoning_content"]), (&json!("assistant"), &json!("half a plan")));
        assert_eq!(sent[1]["content"], REASONING_ONLY);
    }

    /// Cached and written tokens are taken out of the prompt's, wherever the server says them.
    #[test]
    fn usage_is_split_by_cache() {
        let usage = |usage: Value| {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let mut builder = MessageBuilder::start(&crate::providers::faux::faux_model(), tx);
            StreamState::default().apply(&mut builder, &json!({ "usage": usage }));
            let usage = builder.usage_mut();
            (usage.input, usage.cache_read, usage.cache_write, usage.output, usage.total_tokens)
        };
        let details = json!({ "cached_tokens": 60, "cache_write_tokens": 30 });
        let counted = json!({ "prompt_tokens": 100, "completion_tokens": 5, "prompt_tokens_details": details });
        assert_eq!(usage(counted), (10, 60, 30, 5, 105));
        let beside = json!({ "prompt_tokens": 100, "completion_tokens": 5, "cached_tokens": 40, "total_tokens": 105 });
        assert_eq!(usage(beside), (60, 40, 0, 5, 105));
        // A server whose cached count is above its prompt's: no underflow.
        let odd = json!({ "prompt_tokens": 1, "prompt_cache_hit_tokens": 9, "completion_tokens": 2 });
        assert_eq!(usage(odd), (0, 9, 0, 2, 11));
    }
}
