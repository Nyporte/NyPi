//! An ACP agent's updates turned into the shape of a NyPi run: an assistant message per step, its
//! tool calls' events, and their results, with the transcript they are added to. Nothing here
//! waits, judges, or speaks to the agent: the driver (`mod.rs`) does.

use std::collections::HashMap;
use std::time::Instant;

use nypi_agent::{AgentEvent, EventSink, ToolOutput};
use nypi_ai::{AssistantMessage, ContentBlock, Message, StopReason, StreamEvent, ToolCall, ToolResultMessage};
use nypi_vault::secrets::LiveScrubber;
use serde_json::{Value, json};

/// Where a result's details keep the arguments the evidence reads a call by, when the transcript's
/// call does not hold them: those an agent gave after it announced the call, or a Fabric tool's
/// own arguments, which a lazy call (`call_mcp_tool`) carries inside its input (decision D140).
pub(crate) const ARGUMENTS_DETAIL: &str = "acpArguments";

/// One run of the agent, as the runtime's events and transcript see it.
pub(crate) struct AcpTurn<'a> {
    pub(crate) messages: &'a mut Vec<Message>,
    pub(crate) new_messages: Vec<Message>,
    pub(crate) sink: &'a EventSink,
    /// A turn was opened (`TurnStart`) and not closed yet: one owner of every turn's bounds.
    pub(crate) turn_open: bool,
}

impl AcpTurn<'_> {
    pub(crate) fn emit(&self, event: AgentEvent) {
        let _ = self.sink.send(event);
    }

    /// Open a turn unless one is open.
    pub(crate) fn open_turn(&mut self) {
        if !self.turn_open {
            self.emit(AgentEvent::TurnStart);
            self.turn_open = true;
        }
    }

    /// Close the open turn with `message` and its results.
    fn end_turn(&mut self, message: AssistantMessage, tool_results: Vec<ToolResultMessage>) {
        self.emit(AgentEvent::TurnEnd { message, tool_results });
        self.turn_open = false;
    }

    /// Add a message to the transcript and the run, as the loop's own messages are added.
    pub(crate) fn append(&mut self, message: Message) {
        self.emit(AgentEvent::MessageStart { message: message.clone() });
        self.emit(AgentEvent::MessageEnd { message: message.clone() });
        self.messages.push(message.clone());
        self.new_messages.push(message);
    }

    /// Add a message that was already shown streaming (its start and updates were emitted).
    fn finish(&mut self, message: Message) {
        self.emit(AgentEvent::MessageEnd { message: message.clone() });
        self.messages.push(message.clone());
        self.new_messages.push(message);
    }
}

/// A tool call the agent is carrying out.
pub(crate) struct ToolRun {
    pub(super) name: String,
    pub(super) kind: String,
    title: String,
    /// As the agent last gave them, scrubbed: some agents announce a call before they have
    /// written its arguments, and send those in the updates that follow.
    pub(super) arguments: Value,
    /// The arguments changed after the call was announced, so the transcript's call has older ones.
    refined: bool,
    pub(super) locations: Vec<String>,
    started: Instant,
}

impl ToolRun {
    fn of(call: &ToolCall) -> ToolRun {
        ToolRun {
            name: call.name.clone(),
            kind: "other".into(),
            title: String::new(),
            arguments: call.arguments.clone(),
            refined: false,
            locations: Vec::new(),
            started: Instant::now(),
        }
    }
}

/// Turns the agent's updates into the shape of a NyPi run: an assistant message per step, its
/// tool call's events, and its result.
pub(crate) struct Translate {
    model: String,
    agent: String,
    /// The assistant message being written, shown streaming.
    open: Option<AssistantMessage>,
    last: Option<AssistantMessage>,
    pub(super) tools: HashMap<String, ToolRun>,
    /// The results of the calls of the turn under way: the turn ends, with all of them, when
    /// the last call open at once has ended (an agent may run calls side by side).
    results: Vec<ToolResultMessage>,
    /// The session's Fabric server name and the calls the hub carried out through it.
    fabric: Option<(String, crate::fabric::FabricCallLog)>,
}

impl Translate {
    pub(crate) fn new(model: &str, agent: &str) -> Translate {
        Translate {
            model: model.to_string(),
            agent: agent.to_string(),
            open: None,
            last: None,
            tools: HashMap::new(),
            results: Vec::new(),
            fabric: None,
        }
    }

    pub(super) fn with_fabric(mut self, server: Option<&str>, log: Option<&crate::fabric::FabricCallLog>) -> Translate {
        if let (Some(server), Some(log)) = (server, log) {
            self.fabric = Some((server.to_string(), log.clone()));
        }
        self
    }

    fn open(&mut self, turn: &mut AcpTurn<'_>) -> &mut AssistantMessage {
        if self.open.is_none() {
            turn.open_turn();
            let message = AssistantMessage::empty("acp", &self.agent, &self.model);
            turn.emit(AgentEvent::MessageStart { message: Message::Assistant(message.clone()) });
            self.open = Some(message);
        }
        self.open.as_mut().unwrap()
    }

    pub(crate) fn delta(&mut self, turn: &mut AcpTurn<'_>, thinking: bool, text: &str) {
        if text.is_empty() {
            return;
        }
        let message = self.open(turn);
        let index = match (message.content.last_mut(), thinking) {
            (Some(ContentBlock::Thinking { thinking, .. }), true) => {
                thinking.push_str(text);
                message.content.len() - 1
            }
            (Some(ContentBlock::Text { text: current, .. }), false) => {
                current.push_str(text);
                message.content.len() - 1
            }
            _ => {
                message.content.push(if thinking {
                    ContentBlock::Thinking { thinking: text.to_string(), signature: None, redacted: false }
                } else {
                    ContentBlock::Text { text: text.to_string(), text_signature: None }
                });
                message.content.len() - 1
            }
        };
        let event = if thinking {
            StreamEvent::ThinkingDelta { index, delta: text.to_string() }
        } else {
            StreamEvent::TextDelta { index, delta: text.to_string() }
        };
        turn.emit(AgentEvent::MessageUpdate { event });
    }

    /// A call was announced: the step's message ends with it. Returns it for the run's observers.
    pub(super) fn start_tool(
        &mut self,
        turn: &mut AcpTurn<'_>,
        id: &str,
        update: &Value,
        scrubber: &LiveScrubber,
    ) -> ToolCall {
        let mut arguments = arguments_of(update);
        scrubber.scrub_value(&mut arguments);
        let call = ToolCall { id: id.to_string(), name: tool_name(update), arguments, arguments_error: None };
        let run = ToolRun {
            kind: update["kind"].as_str().unwrap_or("other").to_string(),
            title: update["title"].as_str().unwrap_or_default().to_string(),
            locations: locations_of(update),
            ..ToolRun::of(&call)
        };
        self.announce(turn, &call, run);
        call
    }

    /// Record a harness call once its identity and result are known. A Principal bridge
    /// result can never collide with a harness name or a harness-supplied id.
    pub(crate) fn harness_result(
        &mut self,
        turn: &mut AcpTurn<'_>,
        mut call: Value,
        started: Instant,
        failed: bool,
        scrubber: &LiveScrubber,
    ) {
        scrubber.scrub_value(&mut call);
        let id = format!("acp-{}", call["toolCallId"].as_str().unwrap_or_default());
        // The same transcript can reach a provider with a 64-character tool-name limit.
        let native: String = tool_name(&call)
            .chars()
            .take(60)
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
            .collect();
        call["name"] = json!(format!("acp_{native}"));
        self.start_tool(turn, &id, &call, scrubber);
        if let Some((mut run, output)) = self.end_tool(&id, &call, failed, scrubber) {
            run.started = started;
            self.finish_tool(turn, &id, run, output);
        }
    }

    /// Begin a call this side carries out itself (the Principal's, over MCP), so nothing of it is
    /// read from the agent's updates. `end_own` ends it.
    pub(crate) fn begin_own(&mut self, turn: &mut AcpTurn<'_>, call: &ToolCall) {
        self.announce(turn, call, ToolRun::of(call));
    }

    /// End a call begun with `begin_own`, with what it really gave.
    pub(crate) fn end_own(&mut self, turn: &mut AcpTurn<'_>, id: &str, output: ToolOutput) {
        if let Some(run) = self.tools.remove(id) {
            self.finish_tool(turn, id, run, output);
        }
    }

    fn announce(&mut self, turn: &mut AcpTurn<'_>, call: &ToolCall, run: ToolRun) {
        // The step's message ends with its call, as a model's reply does.
        let mut message = self.open(turn).clone();
        self.open = None;
        message.content.push(ContentBlock::ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
            arguments_error: None,
            thought_signature: None,
        });
        message.stop_reason = StopReason::ToolUse;
        turn.finish(Message::Assistant(message.clone()));
        self.last = Some(message);
        turn.emit(AgentEvent::ToolExecutionStart {
            call_id: call.id.clone(),
            tool_name: call.name.clone(),
            arguments: call.arguments.clone(),
        });
        self.tools.insert(call.id.clone(), run);
    }

    /// Later updates may fill in what the first left out, or give it whole where the first had
    /// only its beginning.
    pub(super) fn refresh_tool(&mut self, id: &str, update: &Value, scrubber: &LiveScrubber) {
        let Some(run) = self.tools.get_mut(id) else { return };
        if let Some(mut arguments) = raw_input(update).cloned() {
            scrubber.scrub_value(&mut arguments);
            run.refined |= arguments != run.arguments;
            run.arguments = arguments;
        }
        if let Some(kind) = update["kind"].as_str() {
            run.kind = kind.to_string();
        }
        if let Some(title) = update["title"].as_str() {
            run.title = title.to_string();
        }
        let more = locations_of(update);
        if !more.is_empty() {
            run.locations = more;
        }
    }

    pub(super) fn progress(&mut self, turn: &AcpTurn<'_>, id: &str, partial: &str) {
        let Some(run) = self.tools.get(id) else { return };
        turn.emit(AgentEvent::ToolExecutionUpdate {
            call_id: id.to_string(),
            tool_name: run.name.clone(),
            partial: ToolOutput::text(partial),
        });
    }

    /// A call ended: it is no longer open, and this is its result as the agent, or the fabric's
    /// own record of the call, tells it. `finish_tool` adds it once the run's observers saw it.
    pub(super) fn end_tool(
        &mut self,
        id: &str,
        update: &Value,
        mut failed: bool,
        scrubber: &LiveScrubber,
    ) -> Option<(ToolRun, ToolOutput)> {
        let run = self.tools.remove(id)?;
        let reported = output_text(update).filter(|text| !text.trim().is_empty());
        let mut details = json!({ "acpKind": run.kind, "acpTitle": run.title, "agent": self.agent });
        if run.refined {
            // The transcript's call was written when it was announced; evidence reads these.
            details[ARGUMENTS_DETAIL] = run.arguments.clone();
        }
        // A Fabric call an agent reports without its output (agy 1.5.13 does): what the hub
        // carried out and kept is the evidence. A lazy one is found by the tool and the
        // arguments inside its wrapper, which are what the evidence shows of it.
        let mut text = reported.map(|text| scrubber.scrub(&text));
        let fabric = self.fabric.as_ref().and_then(|(server, log)| {
            crate::fabric::fabric_call(&run.name, &run.arguments, server).map(|call| (call, log))
        });
        if let Some(((tool, arguments), log)) = fabric {
            if run.name == super::mcp_call::CALL_MCP_TOOL {
                details[ARGUMENTS_DETAIL] = arguments.clone();
            }
            if let Some(record) = crate::fabric::take_record(log, &tool, &arguments) {
                if text.is_none() {
                    text = Some(record.output.clone());
                    failed = failed || record.is_error;
                }
                details["fabricTool"] = json!(record.tool);
                details["fabricDevice"] = json!(record.device);
            }
        }
        let text = match text {
            Some(text) => text,
            None if failed => "The call failed.".to_string(),
            None => "Done.".to_string(),
        };
        let mut output = if failed { ToolOutput::error(text) } else { ToolOutput::text(text) };
        output.details = Some(details);
        Some((run, output))
    }

    /// The oldest call still open, taken off: the prompt ended without finishing it.
    pub(super) fn take_open(&mut self) -> Option<(String, ToolRun)> {
        let id = self.tools.iter().min_by_key(|(_, run)| run.started)?.0.clone();
        self.tools.remove_entry(&id)
    }

    /// Add one call's result, as the run's observers left it, to the transcript. When it was the
    /// last call open, the turn ends with every result it had.
    pub(crate) fn finish_tool(&mut self, turn: &mut AcpTurn<'_>, id: &str, run: ToolRun, output: ToolOutput) {
        let duration = Some(run.started.elapsed().as_millis() as u64);
        turn.emit(AgentEvent::ToolExecutionEnd {
            call_id: id.to_string(),
            tool_name: run.name.clone(),
            output: output.clone(),
            duration_ms: duration,
        });
        let result = ToolResultMessage {
            tool_call_id: id.to_string(),
            tool_name: run.name,
            content: output.content,
            details: output.details,
            is_error: output.is_error,
            timestamp: nypi_ai::now_ms(),
            duration_ms: duration,
        };
        turn.append(Message::ToolResult(result.clone()));
        self.results.push(result);
        if self.tools.is_empty() {
            self.end_step(turn);
        }
    }

    /// The calls of a step have all ended: its turn ends with their results, and what the agent
    /// writes from here on opens the next one.
    fn end_step(&mut self, turn: &mut AcpTurn<'_>) {
        let results = std::mem::take(&mut self.results);
        if let Some(message) = self.last.clone()
            && turn.turn_open
        {
            turn.end_turn(message, results);
        }
        // A message the agent began while its calls ran belongs to the next turn.
        if self.open.is_some() {
            turn.open_turn();
        }
    }

    /// Agy reports its account notice in a single text block, sometimes split into deltas.
    /// A quoted notice in a longer reply, thinking, or a turn with tools is ordinary content.
    pub(crate) fn refusal(&self, answer: &Value) -> Option<nypi_node::proto::HarnessUnavailable> {
        let text = match self.open.as_ref().map(|m| m.content.as_slice()) {
            Some([ContentBlock::Text { text, .. }]) if self.last.is_none() => Some(text.as_str()),
            _ => None,
        };
        super::availability::refusal(&self.agent, answer, text)
    }

    /// A harness that could not build what carries a turn out ends that turn with the failure as
    /// its only words: `⚠ failed to construct executor: <why>`, on one line. The banner, without
    /// its warning sign, when the turn said that alone. A turn with a call or a thought, a reply
    /// of more lines, or one that only mentions the banner is ordinary content. Ask only after
    /// `refusal`, which an account notice of the same shape is.
    pub(crate) fn executor_failure(&self) -> Option<String> {
        match self.open.as_ref().map(|m| m.content.as_slice()) {
            Some([ContentBlock::Text { text, .. }]) if self.last.is_none() => executor_banner(text).map(str::to_string),
            _ => None,
        }
    }

    /// End the prompt's last message.
    pub(crate) fn close(
        &mut self,
        turn: &mut AcpTurn<'_>,
        reason: StopReason,
        error: Option<String>,
        usage: nypi_ai::Usage,
    ) {
        let mut message = match self.open.take() {
            Some(message) => message,
            None => {
                turn.open_turn();
                let message = AssistantMessage::empty("acp", &self.agent, &self.model);
                turn.emit(AgentEvent::MessageStart { message: Message::Assistant(message.clone()) });
                message
            }
        };
        message.stop_reason = reason;
        message.error_message = error;
        message.usage = usage;
        turn.finish(Message::Assistant(message.clone()));
        turn.end_turn(message, vec![]);
    }
}

/// How the banner of a harness that could not build its executor begins.
const EXECUTOR_FAILURE: &str = "failed to construct executor:";

/// `text` as `⚠ failed to construct executor: <why>` and nothing else: one line once its outer
/// space is trimmed, the warning sign (with or without its emoji selector, then a space) optional.
/// The banner from its first word on.
fn executor_banner(text: &str) -> Option<&str> {
    let line = text.trim();
    if line.contains(['\n', '\r']) {
        return None;
    }
    let banner = match line.strip_prefix('\u{26A0}') {
        Some(rest) => {
            let rest = rest.strip_prefix('\u{FE0F}').unwrap_or(rest);
            let words = rest.trim_start();
            if words.len() == rest.len() {
                return None;
            }
            words
        }
        None => line,
    };
    banner.starts_with(EXECUTOR_FAILURE).then_some(banner)
}

pub(super) fn finish_failed(turn: &mut AcpTurn<'_>, model: &str, error: &str) {
    let mut tr = Translate::new(model, model);
    tr.close(turn, StopReason::Error, Some(error.to_string()), nypi_ai::Usage::default());
}

/// The text of an ACP content block (`{ "type": "text", "text": ... }`).
pub(crate) fn chunk_text(content: &Value) -> String {
    content["text"].as_str().map(str::to_string).unwrap_or_default()
}

/// What a tool call is called: the agent's own name for it when it gives one (agy does, beyond
/// the protocol), else its ACP kind.
pub(crate) fn tool_name(call: &Value) -> String {
    call["name"]
        .as_str()
        .or_else(|| call["kind"].as_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("tool")
        .to_string()
}

/// The arguments an agent gives a call: the protocol's `rawInput`, else what the agent adds.
pub(crate) fn raw_input(call: &Value) -> Option<&Value> {
    ["rawInput", "arguments", "args"]
        .map(|key| &call[key])
        .into_iter()
        .find(|given| given.as_object().is_some_and(|m| !m.is_empty()))
}

/// A call's arguments, or its title while it has none.
pub(crate) fn arguments_of(call: &Value) -> Value {
    raw_input(call).cloned().unwrap_or_else(|| json!({ "title": call["title"].as_str().unwrap_or_default() }))
}

pub(crate) fn locations_of(call: &Value) -> Vec<String> {
    call["locations"]
        .as_array()
        .map(|items| items.iter().filter_map(|item| item["path"].as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

pub(super) fn summary_of(call: &Value, tool: &str, arguments: &Value) -> String {
    match call["title"].as_str().filter(|title| !title.trim().is_empty()) {
        Some(title) => title.chars().take(200).collect(),
        None => crate::inspector::call_summary(tool, arguments).chars().take(200).collect(),
    }
}

/// What a call produced: the protocol's `content` (text, diffs), else `rawOutput` in whatever
/// shape the agent gives it.
pub(super) fn output_text(update: &Value) -> Option<String> {
    let mut parts = Vec::new();
    for item in update["content"].as_array().into_iter().flatten() {
        match item["type"].as_str().unwrap_or_default() {
            "content" => {
                if let Some(text) = item["content"]["text"].as_str() {
                    parts.push(text.to_string());
                }
            }
            "diff" => {
                let path = item["path"].as_str().unwrap_or_default();
                let new = item["newText"].as_str().unwrap_or_default();
                parts.push(format!("Changed {path}:\n{new}"));
            }
            _ => {}
        }
    }
    if !parts.is_empty() {
        return Some(parts.join("\n"));
    }
    let raw = &update["rawOutput"];
    match raw {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Object(map) => {
            let text = ["output", "stdout", "result", "text", "content"]
                .iter()
                .find_map(|key| map.get(*key).and_then(Value::as_str))
                .map(str::to_string);
            Some(text.unwrap_or_else(|| serde_json::to_string_pretty(raw).unwrap_or_default()))
        }
        other => Some(other.to_string()),
    }
}

pub(crate) fn usage_of(usage: &Value) -> nypi_ai::Usage {
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    let (input, output, read, write) =
        (count("inputTokens"), count("outputTokens"), count("cachedReadTokens"), count("cachedWriteTokens"));
    nypi_ai::Usage {
        input,
        output,
        cache_read: read,
        cache_write: write,
        total_tokens: usage["totalTokens"].as_u64().unwrap_or(input + output + read + write),
        // The agent's own plan pays; NyPi records no price for it.
        cost: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_read_from_the_protocol_first_and_any_raw_shape_after() {
        let standard = json!({ "content": [{ "type": "content", "content": { "type": "text", "text": "ok" } }] });
        assert_eq!(output_text(&standard).as_deref(), Some("ok"));
        assert_eq!(output_text(&json!({ "rawOutput": { "output": "total 8" } })).as_deref(), Some("total 8"));
        assert_eq!(output_text(&json!({ "rawOutput": "plain" })).as_deref(), Some("plain"));
        assert!(output_text(&json!({ "rawOutput": { "exit": 0 } })).unwrap().contains("\"exit\""));
        assert_eq!(output_text(&json!({})), None);
    }

    #[test]
    fn the_executor_failure_banner_is_one_line_said_alone() {
        let why = "failed to construct executor: sandbox profile /etc/x could not load (exit 1)";
        for text in [
            why.to_string(),
            format!("\u{26A0} {why}"),
            format!("\u{26A0}\u{FE0F} {why}"),
            format!("  \n\u{26A0}\u{FE0F}\t{why}\n "),
        ] {
            assert_eq!(executor_banner(&text), Some(why), "{text:?}");
        }
        for text in [
            format!("\u{26A0}{why}"),
            format!("{why}\nretrying"),
            format!("The log said \"{why}\""),
            format!("> {why}"),
            "Failed to construct executor: x".to_string(),
            "failed to construct executors".to_string(),
            String::new(),
        ] {
            assert_eq!(executor_banner(&text), None, "{text:?}");
        }
    }

    /// Only a turn that said the banner alone: no thought beside it, no call before it.
    #[test]
    fn a_turn_ended_by_the_banner_alone_is_an_executor_failure() {
        let (sink, _events) = tokio::sync::mpsc::unbounded_channel();
        let mut messages = Vec::new();
        let mut turn = AcpTurn { messages: &mut messages, new_messages: Vec::new(), sink: &sink, turn_open: false };
        let scrubber = LiveScrubber::fixed(Default::default());
        let banner = "\u{26A0} failed to construct executor: no such profile";

        let mut alone = Translate::new("m", "codex");
        alone.delta(&mut turn, false, "\u{26A0} failed to construct");
        alone.delta(&mut turn, false, " executor: no such profile\n");
        assert_eq!(alone.executor_failure().as_deref(), Some("failed to construct executor: no such profile"));

        let mut thought = Translate::new("m", "codex");
        thought.delta(&mut turn, true, "The executor failed.");
        thought.delta(&mut turn, false, banner);
        assert_eq!(thought.executor_failure(), None);

        let mut called = Translate::new("m", "codex");
        let call = json!({ "toolCallId": "c1", "kind": "read", "rawInput": { "path": "a" } });
        called.start_tool(&mut turn, "c1", &call, &scrubber);
        let _ = called.end_tool("c1", &call, false, &scrubber);
        called.delta(&mut turn, false, banner);
        assert_eq!(called.executor_failure(), None);

        assert_eq!(Translate::new("m", "codex").executor_failure(), None, "a turn that said nothing");
    }

    #[test]
    fn a_call_is_named_by_the_agent_or_by_its_kind() {
        assert_eq!(tool_name(&json!({ "name": "run_command", "kind": "execute" })), "run_command");
        assert_eq!(tool_name(&json!({ "kind": "edit" })), "edit");
        assert_eq!(tool_name(&json!({})), "tool");
        assert_eq!(arguments_of(&json!({ "rawInput": { "a": 1 }, "args": { "b": 2 } })), json!({ "a": 1 }));
        assert_eq!(arguments_of(&json!({ "title": "ls" })), json!({ "title": "ls" }));
    }
}
