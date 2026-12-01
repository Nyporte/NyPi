//! Transcript-carried system prompt and tools (decision D40), ported from Pi's
//! `packages/ai/src/utils/transcript.ts`. The leading system message holds the prompt and tools;
//! later ones patch sections and change the tool set, so a change appends to the transcript
//! instead of rewriting its start, and the provider's cached prefix survives.
//!
//! `prepare` is the one way every adapter turns a transcript into a request (decisions D104,
//! D126): the leading prompt is the transcript's first system message as it was written, on
//! every provider, never refolded with later updates (that rewrote the cached head whenever a
//! section changed); the transcript is made safe to replay (`transform::prepare_for_model`);
//! and each later update goes where the wire takes it, never between a tool call and its
//! results: in place as a system message where the API has a role for one there and the
//! catalog says the model accepts it (Chat Completions' `system`, Responses' `developer`), and
//! everywhere else as a user turn beginning `[System update]`. Tools always travel as the
//! current set in the top-level field. Session files are untouched: this shapes the wire only.

use std::collections::BTreeMap;

use crate::models::{Api, Model};
use crate::types::{
    ContentBlock, Context, Message, Sections, SystemMessage, ToolDefinition, ToolReference, UserMessage,
};

/// What begins an update sent as a user turn, so the model can tell it from the user's words.
pub const UPDATE_PREFIX: &str = "[System update]";

fn systems(messages: &[Message]) -> impl Iterator<Item = &SystemMessage> {
    messages.iter().filter_map(|m| match m {
        Message::System(system) => Some(system),
        _ => None,
    })
}

/// Whether the transcript starts with a system message: it carries its own prompt and tools.
pub fn has_leading_system(messages: &[Message]) -> bool {
    matches!(messages.first(), Some(Message::System(_)))
}

/// The tools available after applying every change in order.
pub fn current_tools(messages: &[Message]) -> Vec<ToolDefinition> {
    let mut order: Vec<String> = Vec::new();
    let mut tools: BTreeMap<String, ToolDefinition> = BTreeMap::new();
    for system in systems(messages) {
        for removed in &system.tools_removed {
            tools.remove(&removed.name);
            order.retain(|n| *n != removed.name);
        }
        for tool in &system.tools_added {
            if tools.insert(tool.name.clone(), tool.clone()).is_none() {
                order.push(tool.name.clone());
            }
        }
    }
    order.iter().filter_map(|n| tools.get(n).cloned()).collect()
}

/// Every system message replayed into one: the base prompt with later content appended,
/// sections patched by name, and the current tools.
pub fn current_system(messages: &[Message]) -> Option<SystemMessage> {
    let mut content: Vec<String> = Vec::new();
    let mut sections = Sections::default();
    let mut timestamp = None;
    for system in systems(messages) {
        timestamp.get_or_insert(system.timestamp);
        if !system.content.is_empty() {
            content.push(system.content.clone());
        }
        for (name, value) in &system.sections.0 {
            match value {
                Some(text) => sections.set(name, Some(text.clone())),
                None => sections.0.retain(|(n, _)| n != name),
            }
        }
    }
    let tools = current_tools(messages);
    if timestamp.is_none() && tools.is_empty() {
        return None;
    }
    Some(SystemMessage {
        content: content.join("\n\n"),
        sections,
        tools_added: tools,
        tools_removed: Vec::new(),
        timestamp: timestamp.unwrap_or(0),
    })
}

/// A system message as a complete prompt: its content, then its sections.
pub fn render(system: &SystemMessage) -> String {
    std::iter::once(system.content.as_str())
        .chain(system.sections.0.iter().filter_map(|(_, v)| v.as_deref()))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A later system message for APIs that accept it mid-conversation: changed sections framed
/// by name, so the model can relate them to the leading prompt.
pub fn render_update(system: &SystemMessage) -> String {
    let mut parts = Vec::new();
    if !system.content.is_empty() {
        parts.push(system.content.clone());
    }
    for (name, value) in &system.sections.0 {
        parts.push(match value {
            Some(text) => format!("Updated system prompt section \"{name}\":\n\n{text}"),
            None => format!("Removed system prompt section \"{name}\"."),
        });
    }
    parts.join("\n\n")
}

/// The changes from one complete tool state to another; a changed definition is a removal
/// followed by an addition.
pub fn tool_changes(
    previous: &[ToolDefinition],
    current: &[ToolDefinition],
) -> (Vec<ToolDefinition>, Vec<ToolReference>) {
    let added = current.iter().filter(|t| !previous.contains(t)).cloned().collect();
    let removed =
        previous.iter().filter(|t| !current.contains(t)).map(|t| ToolReference { name: t.name.clone() }).collect();
    (added, removed)
}

/// Sections that differ between what the transcript holds and what the prompt should be now:
/// changed or new ones with their text, dropped ones as `None`. Empty when nothing changed.
pub fn section_changes(held: &Sections, wanted: &[(String, String)]) -> Sections {
    let mut changes = Sections::default();
    for (name, text) in wanted {
        let same = held.0.iter().any(|(n, v)| n == name && v.as_deref() == Some(text.as_str()));
        if !same {
            changes.0.push((name.clone(), Some(text.clone())));
        }
    }
    for (name, _) in &held.0 {
        if !wanted.iter().any(|(n, _)| n == name) {
            changes.0.push((name.clone(), None));
        }
    }
    changes
}

/// Whether `model`'s wire takes a system update in place: Chat Completions (`system`) and
/// Responses (`developer`) have a role for one mid-conversation, and only a model the catalog
/// says accepts it gets one. Anthropic Messages, Bedrock Converse, and Gemini carry the system
/// prompt outside the conversation, so an update there is a user turn.
pub fn takes_updates_in_place(model: &Model) -> bool {
    model.compat.supports_mid_convo_system_messages
        && matches!(model.api, Api::OpenAiCompletions | Api::OpenAiResponses)
}

/// The request as a provider sends it to `model` (see the module's comment). A transcript
/// without a leading system message takes `system_prompt` and `tools` from the context, as
/// before decision D40, and any system message in it is left out.
pub fn prepare(ctx: &Context, model: &Model) -> Context {
    if !has_leading_system(&ctx.messages) {
        let messages: Vec<Message> =
            ctx.messages.iter().filter(|m| !matches!(m, Message::System(_))).cloned().collect();
        return Context {
            system_prompt: ctx.system_prompt.clone(),
            messages: crate::transform::prepare_for_model(&messages, model),
            tools: ctx.tools.clone(),
        };
    }
    let Some(Message::System(head)) = ctx.messages.first() else { unreachable!("checked above") };
    let messages = crate::transform::prepare_for_model(&ctx.messages[1..], model);
    Context {
        system_prompt: render(head),
        messages: place_updates(messages, takes_updates_in_place(model)),
        tools: current_tools(&ctx.messages),
    }
}

/// Each later system message as the wire takes it: rendered (`render_update`), in place or as a
/// `[System update]` user turn, and held back past an open tool call until its results are in,
/// since every API wants a call's results right after it. One that only changed tools carries
/// no text and is left out: the top-level field already holds the current tools.
fn place_updates(messages: Vec<Message>, in_place: bool) -> Vec<Message> {
    let mut out = Vec::with_capacity(messages.len());
    let mut held: Vec<Message> = Vec::new();
    // Whether a tool call's results may still follow.
    let mut open = false;
    for message in messages {
        match message {
            Message::System(system) => {
                let text = render_update(&system);
                if text.trim().is_empty() {
                    continue;
                }
                let update = if in_place {
                    Message::System(SystemMessage { content: text, timestamp: system.timestamp, ..Default::default() })
                } else {
                    Message::User(UserMessage {
                        content: vec![ContentBlock::text(format!("{UPDATE_PREFIX}\n{text}"))],
                        timestamp: system.timestamp,
                    })
                };
                if open { held.push(update) } else { out.push(update) }
            }
            Message::ToolResult(_) => out.push(message),
            other => {
                out.append(&mut held);
                open = matches!(&other, Message::Assistant(reply)
                    if reply.content.iter().any(|block| matches!(block, ContentBlock::ToolCall { .. })));
                out.push(other);
            }
        }
    }
    out.append(&mut held);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::text_of;
    use serde_json::json;

    fn tool(name: &str, description: &str) -> ToolDefinition {
        ToolDefinition { name: name.into(), description: description.into(), parameters: json!({}) }
    }

    fn system(
        content: &str,
        sections: &[(&str, Option<&str>)],
        added: Vec<ToolDefinition>,
        removed: &[&str],
    ) -> Message {
        Message::System(SystemMessage {
            content: content.into(),
            sections: Sections(sections.iter().map(|(n, v)| (n.to_string(), v.map(str::to_string))).collect()),
            tools_added: added,
            tools_removed: removed.iter().map(|n| ToolReference { name: n.to_string() }).collect(),
            timestamp: 1,
        })
    }

    #[test]
    fn replays_sections_and_tools_and_collapses_or_keeps_updates() {
        let messages = vec![
            system(
                "core",
                &[("goals", Some("<goals>a</goals>")), ("env", Some("<env>x</env>"))],
                vec![tool("read", "r"), tool("bash", "b")],
                &[],
            ),
            Message::user_text("hi"),
            system(
                "",
                &[("goals", Some("<goals>b</goals>")), ("portrait", Some("<portrait>p</portrait>"))],
                vec![tool("bash", "b2"), tool("grep", "g")],
                &["bash"],
            ),
            Message::user_text("again"),
            system("", &[("env", None)], vec![], &["read"]),
        ];
        let current = current_system(&messages).unwrap();
        assert_eq!(
            render(&current),
            "core\n\n<goals>b</goals>\n\n<portrait>p</portrait>",
            "patched in place, new ones last"
        );
        let names: Vec<&str> = current.tools_added.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["bash", "grep"]);
        assert_eq!(current.tools_added[0].description, "b2", "a redefinition replaces the old one");

        // The head is the transcript's first system prompt on every provider (decision D104):
        // an update is a `[System update]` user turn, or in place where the wire takes one.
        let mut model = crate::providers::faux::faux_model();
        let ctx = Context { system_prompt: "ignored".into(), messages: messages.clone(), tools: vec![] };
        let as_user = prepare(&ctx, &model);
        assert_eq!(
            as_user.system_prompt, "core\n\n<goals>a</goals>\n\n<env>x</env>",
            "the cached head stays as it was"
        );
        let names: Vec<&str> = as_user.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["bash", "grep"], "tools travel as the current set");
        assert!(as_user.messages.iter().all(|m| !matches!(m, Message::System(_))));
        let Message::User(update) = &as_user.messages[1] else { panic!("{:?}", as_user.messages[1]) };
        assert!(text_of(&update.content).starts_with("[System update]\nUpdated system prompt section \"goals\""));
        let Message::User(last) = &as_user.messages[3] else { panic!() };
        assert_eq!(text_of(&last.content), "[System update]\nRemoved system prompt section \"env\".");

        model.compat.supports_mid_convo_system_messages = true;
        model.api = crate::models::Api::OpenAiCompletions;
        let kept = prepare(&ctx, &model);
        assert_eq!(kept.system_prompt, as_user.system_prompt);
        let Message::System(update) = &kept.messages[1] else { panic!() };
        assert!(render_update(update).starts_with("Updated system prompt section \"goals\":\n\n<goals>b</goals>"));
        // Anthropic's wire has no system turn, whatever the catalog says.
        model.api = crate::models::Api::AnthropicMessages;
        assert!(prepare(&ctx, &model).messages.iter().all(|m| !matches!(m, Message::System(_))));

        let legacy = prepare(
            &Context {
                system_prompt: "old".into(),
                messages: vec![Message::user_text("x")],
                tools: vec![tool("ls", "l")],
            },
            &model,
        );
        assert_eq!((legacy.system_prompt.as_str(), legacy.tools.len()), ("old", 1), "old sessions work as before");
    }

    /// An update never lands between a tool call and its results: it waits until they are in.
    #[test]
    fn an_update_waits_until_a_calls_results_are_in() {
        use crate::types::{AssistantMessage, ToolResultMessage};
        let mut call = AssistantMessage::empty("faux", "faux", "faux-1");
        call.stop_reason = crate::types::StopReason::ToolUse;
        call.content = vec![ContentBlock::ToolCall {
            id: "c1".into(),
            name: "read".into(),
            arguments: json!({}),
            thought_signature: None,
            arguments_error: None,
        }];
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: "c1".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("ok")],
            details: None,
            is_error: false,
            timestamp: 2,
            duration_ms: None,
        });
        let messages = vec![
            system("core", &[], vec![], &[]),
            Message::user_text("go"),
            Message::Assistant(call.clone()),
            system("", &[("findings", Some("found"))], vec![], &[]),
            result,
        ];
        let model = crate::providers::faux::faux_model();
        let prepared = prepare(&Context { system_prompt: String::new(), messages, tools: vec![] }, &model);
        let roles: Vec<&str> = prepared.messages.iter().map(Message::role).collect();
        assert_eq!(roles, ["user", "assistant", "toolResult", "user"], "the update follows the results");
    }

    #[test]
    fn diffs_sections_and_tools_and_keeps_pi_json() {
        let held = Sections(vec![("goals".into(), Some("a".into())), ("env".into(), Some("x".into()))]);
        let changes = section_changes(&held, &[("goals".into(), "a".into()), ("portrait".into(), "p".into())]);
        assert_eq!(changes.0, [("portrait".to_string(), Some("p".to_string())), ("env".to_string(), None)]);
        assert!(section_changes(&held, &[("goals".into(), "a".into()), ("env".into(), "x".into())]).is_empty());
        let (added, removed) =
            tool_changes(&[tool("read", "r"), tool("bash", "b")], &[tool("read", "r"), tool("bash", "b2")]);
        assert_eq!((added.len(), removed[0].name.as_str()), (1, "bash"));

        let message = system("", &[("goals", Some("g")), ("env", None)], vec![], &["ls"]);
        let json = serde_json::to_value(&message).unwrap();
        assert_eq!(
            json,
            json!({ "role": "system", "content": "", "sections": { "goals": "g", "env": null }, "toolsRemoved": [{ "name": "ls" }], "timestamp": 1 })
        );
        let back: Message = serde_json::from_value(
            json!({ "role": "system", "content": [{ "type": "text", "text": "hi" }], "timestamp": 2 }),
        )
        .unwrap();
        assert!(matches!(back, Message::System(s) if s.content == "hi"));
    }
}
