//! Make a transcript safe to replay to a given model (ported from Pi's transform-messages.ts).

use crate::models::Model;
use crate::types::{ContentBlock, Message, StopReason, ToolResultMessage, now_ms};

const NON_VISION_IMAGE_PLACEHOLDER: &str = "(image omitted: model does not support images)";

/// Rules, each needed to avoid provider rejections or misleading the model:
/// - errored or aborted assistant messages are dropped: they are incomplete turns;
/// - thinking from a different model is dropped: signatures only verify for their producer;
/// - images become placeholders for non-vision models;
/// - tool calls without results get synthetic error results, since providers require pairs;
/// - a tool result without a call waiting for it is dropped (decision D134): its call was in a
///   dropped turn or compacted away, or was answered already, and providers refuse a transcript
///   with one in it, which would fail every request from then on.
pub fn prepare_for_model(messages: &[Message], model: &Model) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    let mut pending: Vec<(String, String)> = Vec::new();

    for message in messages {
        match message {
            Message::Assistant(assistant) => {
                close_pending(&mut out, &mut pending);
                if matches!(assistant.stop_reason, StopReason::Error | StopReason::Aborted) {
                    continue;
                }
                let same_model = assistant.provider == model.provider
                    && assistant.api == model.api.as_str()
                    && assistant.model == model.id;
                let mut assistant = assistant.clone();
                assistant.content.retain(|block| match block {
                    ContentBlock::Thinking { thinking, signature, redacted } => {
                        same_model && (*redacted || signature.is_some() || !thinking.trim().is_empty())
                    }
                    _ => true,
                });
                for block in &assistant.content {
                    if let ContentBlock::ToolCall { id, name, .. } = block {
                        pending.push((id.clone(), name.clone()));
                    }
                }
                out.push(Message::Assistant(assistant));
            }
            Message::ToolResult(result) => {
                let Some(call) = pending.iter().position(|(id, _)| *id == result.tool_call_id) else { continue };
                pending.remove(call);
                let mut result = result.clone();
                downgrade_images(&mut result.content, model);
                out.push(Message::ToolResult(result));
            }
            Message::System(system) => out.push(Message::System(system.clone())),
            Message::User(user) => {
                close_pending(&mut out, &mut pending);
                let mut user = user.clone();
                downgrade_images(&mut user.content, model);
                out.push(Message::User(user));
            }
        }
    }
    close_pending(&mut out, &mut pending);
    out
}

/// Answer the calls still in `pending`, which nothing answered.
fn close_pending(out: &mut Vec<Message>, pending: &mut Vec<(String, String)>) {
    for (id, name) in pending.drain(..) {
        out.push(Message::ToolResult(ToolResultMessage {
            tool_call_id: id,
            tool_name: name,
            content: vec![ContentBlock::text("No result provided")],
            details: None,
            is_error: true,
            timestamp: now_ms(),
            duration_ms: None,
        }));
    }
}

fn downgrade_images(content: &mut [ContentBlock], model: &Model) {
    if model.supports_images() {
        return;
    }
    for block in content.iter_mut() {
        if matches!(block, ContentBlock::Image { .. }) {
            *block = ContentBlock::text(NON_VISION_IMAGE_PLACEHOLDER);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ModelRegistry;
    use crate::types::AssistantMessage;
    use serde_json::json;

    #[test]
    fn drops_failed_turns_and_closes_orphaned_calls() {
        let model = ModelRegistry::builtin().find("anthropic/claude-sonnet-5-5").unwrap().clone();
        let mut failed = AssistantMessage::empty("anthropic-messages", "anthropic", &model.id);
        failed.stop_reason = StopReason::Error;
        let mut calling = AssistantMessage::empty("anthropic-messages", "other", "x");
        calling.stop_reason = StopReason::ToolUse;
        calling.content = vec![
            ContentBlock::Thinking { thinking: "secret".into(), signature: Some("s".into()), redacted: false },
            ContentBlock::ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: json!({}),
                arguments_error: None,
                thought_signature: None,
            },
        ];
        let messages = vec![
            Message::user_text("a"),
            Message::Assistant(failed),
            Message::Assistant(calling),
            Message::user_text("b"),
        ];
        let out = prepare_for_model(&messages, &model);
        let roles: Vec<&str> = out.iter().map(Message::role).collect();
        assert_eq!(roles, ["user", "assistant", "toolResult", "user"]);
        let Message::Assistant(kept) = &out[1] else { panic!() };
        assert_eq!(kept.content.len(), 1, "foreign thinking dropped");
    }

    /// A result whose call is in a dropped turn, was never there, or was answered already is
    /// dropped; the results that answer a call stay, in order.
    #[test]
    fn drops_results_no_call_waits_for() {
        let model = ModelRegistry::builtin().find("anthropic/claude-sonnet-5-5").unwrap().clone();
        let calling = |ids: &[&str], stop_reason: StopReason| {
            let mut reply = AssistantMessage::empty("anthropic-messages", "anthropic", &model.id);
            reply.stop_reason = stop_reason;
            let call = |id: &&str| ContentBlock::ToolCall {
                id: id.to_string(),
                name: "read".into(),
                arguments: json!({}),
                arguments_error: None,
                thought_signature: None,
            };
            reply.content = ids.iter().map(call).collect();
            Message::Assistant(reply)
        };
        let result = |id: &str, text: &str| {
            Message::ToolResult(ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: "read".into(),
                content: vec![ContentBlock::text(text)],
                details: None,
                is_error: false,
                timestamp: 0,
                duration_ms: None,
            })
        };
        let messages = [
            result("compacted", "orphan"),
            Message::user_text("a"),
            calling(&["failed"], StopReason::Error),
            result("failed", "orphan"),
            calling(&["c1", "c2"], StopReason::ToolUse),
            result("c2", "two"),
            result("c2", "two again"),
            result("c1", "one"),
            Message::user_text("b"),
            result("c1", "late"),
        ];
        let kept: Vec<String> = prepare_for_model(&messages, &model)
            .iter()
            .map(|message| match message {
                Message::ToolResult(result) => crate::types::text_of(&result.content),
                other => other.role().to_string(),
            })
            .collect();
        assert_eq!(kept, ["user", "assistant", "two", "one", "user"]);
    }
}
