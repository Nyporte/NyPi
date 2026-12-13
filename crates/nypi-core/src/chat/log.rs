//! Chat's turn log, `chat/turns.jsonl` (decision D84): one record per turn, its steps read
//! from the turn's events (each read with its arguments and time, the reasoning, the tokens as
//! billed), scrubbed of secrets before it is written, and read back by the read model and the
//! board.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use nypi_agent::AgentEvent;
use nypi_ai::{ContentBlock, Message};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::render::clip;
use crate::principal::Stimulus;

/// A read's output, as the turn log and a signal's digest keep it.
const LOGGED_OUTPUT_CHARS: usize = 2000;

/// New user turns record their intent even for ordinary messages. Missing metadata on disk
/// identifies a legacy turn whose words or attachments advanced every preceding decision.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInput {
    pub reply_to: Option<String>,
    /// This answer still needs a completed lookup or an accepted Principal handoff.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

/// One turn of chat's, as `chat/turns.jsonl` keeps it (decision D84).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TurnRecord {
    pub turn_id: String,
    pub at: String,
    /// `userSay`, `chatLookup` (decision D114), or `principalStimulus`.
    pub origin: String,
    /// A `chatLookup` turn's `userSay` turn, whose reply it follows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_turn_id: Option<String>,
    pub focus: Option<crate::place::Focus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<UserInput>,
    pub user_text: Option<String>,
    /// What the user attached to their message (decision D141), named, never its bytes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub user_attachments: Vec<crate::attachments::UserAttachment>,
    pub stimulus: Option<Stimulus>,
    pub recalled_memories: Vec<String>,
    pub thinking: String,
    pub tool_calls: Vec<ToolStep>,
    pub signals_fired: Vec<SignalFired>,
    pub reply_text: String,
    pub skipped: bool,
    pub tokens: u64,
    pub cost: f64,
    /// How the turn's model calls were spent (decision D107): the model, the turn's time from
    /// its first message to its log line, and the tokens as the provider bills them (`input`
    /// is what was not read from its cache). Zero in turns logged before D107.
    pub model: String,
    pub duration_ms: u64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    /// From the turn's start to the first character the user saw (decision D114); the whole
    /// turn when none was shown. Zero in turns logged before.
    pub ttft_ms: u64,
    /// The causal trace it belongs to (decision D121): a user's turn begins one under its own
    /// id, a lookup is of its turn's, and a stimulus turn of the trace the Principal's work was
    /// of. None in turns logged before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

/// When a message was made, in milliseconds since the epoch.
fn message_time(message: &Message) -> i64 {
    match message {
        Message::System(m) => m.timestamp,
        Message::User(m) => m.timestamp,
        Message::Assistant(m) => m.timestamp,
        Message::ToolResult(m) => m.timestamp,
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolStep {
    pub name: String,
    pub arguments: Value,
    pub duration_ms: u64,
    pub output_excerpt: String,
    pub timed_out: bool,
    pub is_error: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SignalFired {
    pub topic: String,
    pub urgency: String,
    pub activation_id: String,
}

/// Chat's causal links are indexed as each complete canonical turn arrives.
#[derive(Clone, Default)]
pub struct TurnKeys {
    /// First recorded handoff for a decision, including activations accepted by an older hub.
    decisions_handed: HashMap<String, usize>,
    pub turn_index: HashMap<String, usize>,
    pub(crate) signalled: HashMap<String, usize>,
    pub(crate) times: BTreeMap<i64, Vec<usize>>,
    pub(crate) traces: HashMap<String, Vec<usize>>,
    pub(crate) legacy: BTreeMap<i64, Vec<usize>>,
    pub(crate) legacy_stimuli: Vec<usize>,
}

/// How a queued stimulus already on record should settle after an interrupted acknowledgement.
pub(super) enum RecordedStimulus {
    Quiet,
    Tell(String),
}

/// Chat's records and the positions of unanswered decisions, folded together. A refresh
/// only visits appended lines; an old question stays reachable outside the conversation tail.
#[derive(Clone, Default)]
pub struct ChatLog {
    pub(crate) keys: Arc<TurnKeys>,
    records: std::sync::Arc<Vec<TurnRecord>>,
    open: HashMap<String, usize>,
}

impl crate::jsonl::LogFold for ChatLog {
    fn apply(&mut self, line: &str, _: u64) {
        if let Ok(turn) = serde_json::from_str::<TurnRecord>(line) {
            self.push(turn);
        }
    }
}

impl ChatLog {
    /// Same fold for a fresh reader and an incremental log refresh.
    pub fn push(&mut self, turn: TurnRecord) {
        if turn.origin == "principalStimulus"
            && !turn.skipped
            && !turn.reply_text.trim().is_empty()
            && turn.stimulus.as_ref().is_some_and(Stimulus::asks_user)
        {
            self.open.insert(turn.turn_id.clone(), self.records.len());
        } else if (turn.origin == "userSay"
            && (turn.user_text.as_ref().is_some_and(|s| !s.trim().is_empty()) || !turn.user_attachments.is_empty()))
            || (turn.origin == "chatLookup" && turn.input.is_some())
        {
            match &turn.input {
                Some(UserInput { reply_to: Some(id), pending: false }) => {
                    self.open.remove(id);
                }
                Some(_) => {}
                None => self.open.clear(), // Older writers recorded no target.
            }
        }
        let pos = self.records.len();
        let keys = Arc::make_mut(&mut self.keys);
        if !turn.signals_fired.is_empty() {
            // A lookup hands up the request of its parent, which owns the decision target.
            let input = match turn.origin.as_str() {
                "userSay" => Some(&turn),
                "chatLookup" => turn
                    .parent_turn_id
                    .as_ref()
                    .and_then(|id| keys.turn_index.get(id))
                    .and_then(|&i| self.records.get(i)),
                _ => None,
            };
            if let Some(target) = input.and_then(|t| t.input.as_ref()).and_then(|i| i.reply_to.as_ref()) {
                keys.decisions_handed.entry(target.clone()).or_insert(pos);
            }
        }
        keys.turn_index.insert(turn.turn_id.clone(), pos);
        keys.times.entry(crate::read_model::traces::turn_end(&turn)).or_default().push(pos);
        if let Some(trace) = &turn.trace_id {
            keys.traces.entry(trace.clone()).or_default().push(pos);
        } else {
            keys.legacy.entry(crate::read_model::traces::turn_end(&turn)).or_default().push(pos);
            if turn.origin == "principalStimulus" {
                keys.legacy_stimuli.push(pos);
            }
        }
        for signal in &turn.signals_fired {
            keys.signalled.entry(signal.activation_id.clone()).or_insert(pos);
        }
        Arc::make_mut(&mut self.records).push(turn);
    }

    /// Recover the first successful handoff even when its activation predates stable decision ids.
    pub(super) fn decision_receipt(&self, target: &str) -> Option<(String, SignalFired)> {
        let turn = self.records.get(*self.keys.decisions_handed.get(target)?)?;
        let trace = turn.trace_id.as_ref().or(turn.parent_turn_id.as_ref()).unwrap_or(&turn.turn_id);
        Some((trace.clone(), turn.signals_fired.first()?.clone()))
    }

    /// Whether an addressed reply still has an unanswered question in the conversation.
    pub fn decision_open(&self, id: &str) -> bool {
        self.open.contains_key(id)
    }

    /// Recover the original words from the indexed turn, respecting a decision already answered.
    pub(super) fn recorded_stimulus(&self, id: &str) -> Option<RecordedStimulus> {
        let turn = self.records.get(*self.keys.turn_index.get(id)?)?;
        let stimulus = turn.stimulus.as_ref()?;
        Some(if turn.skipped || (stimulus.asks_user() && !self.decision_open(id)) {
            RecordedStimulus::Quiet
        } else {
            RecordedStimulus::Tell(turn.reply_text.clone())
        })
    }

    /// Open questions in conversation order, plus a recent tail when requested.
    pub fn visible(&self, tail: usize, include: impl Fn(&str) -> bool) -> Vec<&TurnRecord> {
        let from = self.records.len().saturating_sub(tail);
        let mut old: Vec<_> = self.open.iter().filter_map(|(id, &i)| (i < from && include(id)).then_some(i)).collect();
        old.sort_unstable();
        old.into_iter().map(|i| &self.records[i]).chain(&self.records[from..]).collect()
    }

    /// Immutable snapshot for readers of the full conversation.
    pub fn snapshot(&self) -> std::sync::Arc<Vec<TurnRecord>> {
        self.records.clone()
    }
}

/// The home's one incremental interpretation of the turn log.
pub fn turn_log(paths: &crate::config::Paths) -> crate::jsonl::Folded<ChatLog> {
    crate::jsonl::Folded::shared(&paths.chat_turns())
}

/// Every turn of the log, oldest first, as a snapshot shared with other readers: only what was
/// appended since this process last read it is parsed, and a line torn by a crash costs only
/// itself (jsonl.rs).
pub fn turns(paths: &crate::config::Paths) -> std::sync::Arc<Vec<TurnRecord>> {
    turn_log(paths).last_good(ChatLog::snapshot)
}

/// Billing readers must distinguish a quiet home from a turn log they could not read.
pub fn try_turns(paths: &crate::config::Paths) -> std::io::Result<std::sync::Arc<Vec<TurnRecord>>> {
    turn_log(paths).read(ChatLog::snapshot)
}

/// Every turn of the log, oldest first, as a copy to keep.
pub fn read_turns(paths: &crate::config::Paths) -> Vec<TurnRecord> {
    turns(paths).as_ref().clone()
}

/// A new chat turn's id.
pub(super) fn new_turn_id() -> String {
    format!("c-{}", &uuid::Uuid::now_v7().simple().to_string()[16..])
}

impl TurnRecord {
    /// Fill in what the turn's events and messages say: each read with its arguments and time,
    /// the reasoning, the model, the time the turn took, and the tokens as billed.
    pub(super) fn take_steps(&mut self, added: &[Message], seen: &[AgentEvent]) {
        let mut started: HashMap<String, Value> = HashMap::new();
        for event in seen {
            match event {
                AgentEvent::ToolExecutionStart { call_id, arguments, .. } => {
                    started.insert(call_id.clone(), arguments.clone());
                }
                AgentEvent::ToolExecutionEnd { call_id, tool_name, output, duration_ms } => {
                    let text = nypi_ai::text_of(&output.content);
                    self.tool_calls.push(ToolStep {
                        name: tool_name.clone(),
                        arguments: started.remove(call_id).unwrap_or(Value::Null),
                        duration_ms: duration_ms.unwrap_or(0),
                        // A fact of the result (decision D150), never looked for in its words.
                        timed_out: output.ran_over(),
                        output_excerpt: clip(&text, LOGGED_OUTPUT_CHARS),
                        is_error: output.is_error,
                    });
                }
                _ => {}
            }
        }
        let mut thinking = Vec::new();
        let began = added.iter().map(message_time).filter(|at| *at > 0).min();
        if let Some(began) = began {
            self.duration_ms = u64::try_from(nypi_ai::now_ms() - began).unwrap_or(0);
        }
        for message in added {
            if let Message::Assistant(reply) = message {
                self.tokens += reply.usage.input + reply.usage.output;
                self.cost += reply.usage.cost.total;
                self.input_tokens += reply.usage.input;
                self.cache_read_tokens += reply.usage.cache_read;
                self.cache_write_tokens += reply.usage.cache_write;
                self.output_tokens += reply.usage.output;
                if !reply.model.is_empty() {
                    self.model = format!("{}/{}", reply.provider, reply.model);
                }
                thinking.extend(reply.content.iter().filter_map(|block| match block {
                    ContentBlock::Thinking { thinking, .. } => Some(thinking.clone()),
                    _ => None,
                }));
            }
        }
        self.thinking = thinking.join("\n\n");
    }
}

/// Append `record` to the turn log of `paths`, scrubbed, and tell the board it is there.
/// The record is scrubbed as a value, before it is JSON text: in the text a secret holding a
/// newline or a quote is escaped and no longer matches.
pub(super) fn append(
    paths: &crate::config::Paths,
    scrubber: &nypi_vault::secrets::LiveScrubber,
    record: &TurnRecord,
) -> std::io::Result<()> {
    let mut clean = serde_json::to_value(record)?;
    scrubber.scrub_value(&mut clean);
    let turns = paths.chat_turns();
    crate::jsonl::append(&turns, &clean)?;
    // The turn's id says which trace moved (decision D127).
    crate::board_link::committed(&turns, crate::board_link::CommittedLog::ChatTurn, vec![record.turn_id.clone()]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decision D150: that a read ran over its time is a fact of its result, kept with the
    /// step; the words the model was told are never looked through for it.
    #[test]
    fn a_step_that_ran_over_is_told_by_its_result_not_its_words() {
        use nypi_agent::ToolOutput;
        let end = |call: &str, output: ToolOutput| AgentEvent::ToolExecutionEnd {
            call_id: call.into(),
            tool_name: "read".into(),
            output,
            duration_ms: Some(1500),
        };
        let seen = [
            end("c1", ToolOutput::timed_out("Stopped: the read took too long.")),
            end("c2", ToolOutput::error("No such file: notes/Read timed out.md")),
            end("c3", ToolOutput::text("The log says: Read timed out (>1.5s)")),
        ];
        let mut record = TurnRecord::default();
        record.take_steps(&[], &seen);
        let steps: Vec<(bool, bool)> = record.tool_calls.iter().map(|step| (step.timed_out, step.is_error)).collect();
        assert_eq!(steps, [(true, true), (false, true), (false, false)]);
        assert_eq!(record.tool_calls[0].output_excerpt, "Stopped: the read took too long.");
    }

    /// Older hubs used random activation ids. A lookup's first accepted reply belongs to its parent input.
    #[test]
    fn decision_receipts_recover_direct_and_lookup_handoffs_from_older_turns() {
        let mut log = ChatLog::default();
        let input = |id: &str, target: &str| TurnRecord {
            turn_id: id.into(),
            origin: "userSay".into(),
            input: Some(UserInput { reply_to: Some(target.into()), pending: false }),
            ..Default::default()
        };
        let signal = |id: &str| vec![SignalFired { activation_id: id.into(), ..Default::default() }];
        log.push(TurnRecord { signals_fired: signal("a-old-first"), ..input("c-one", "q-one") });
        log.push(input("c-two", "q-two"));
        assert!(log.decision_receipt("q-two").is_none());
        log.push(TurnRecord {
            turn_id: "c-lookup".into(),
            origin: "chatLookup".into(),
            parent_turn_id: Some("c-two".into()),
            signals_fired: signal("a-old-lookup"),
            ..Default::default()
        });
        log.push(TurnRecord { signals_fired: signal("a-later"), ..input("c-three", "q-one") });
        for (target, trace, activation) in [("q-one", "c-one", "a-old-first"), ("q-two", "c-two", "a-old-lookup")] {
            let (recorded_trace, fired) = log.decision_receipt(target).unwrap();
            assert_eq!(recorded_trace, trace);
            assert_eq!(fired.activation_id, activation);
        }
    }

    /// A secret that JSON text escapes (a newline, a quote, a backslash, a tab) is still taken
    /// out of a turn, and the line still reads.
    #[test]
    fn a_turn_with_an_escaped_secret_is_scrubbed_and_still_reads() {
        use nypi_vault::secrets::{Handle, LiveScrubber, Secret, SecretScrubber};
        let home = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths { home: home.path().to_path_buf() };
        let pem = "-----BEGIN KEY-----\nQx7\"Zr8\\Wv5\tKp3\n-----END KEY-----";
        let scrubber =
            LiveScrubber::fixed(SecretScrubber::new([(Handle::parse("cred://tls/key").unwrap(), Secret::new(pem))]));
        let record = TurnRecord {
            turn_id: "c-1".into(),
            user_text: Some(format!("here it is: {pem}")),
            reply_text: format!("got {pem}"),
            ..Default::default()
        };
        append(&paths, &scrubber, &record).unwrap();
        let text = std::fs::read_to_string(paths.chat_turns()).unwrap();
        assert!(!text.contains("Qx7") && !text.contains("Kp3"), "{text}");
        let back: TurnRecord = serde_json::from_str(text.lines().next().unwrap()).expect("the line still reads");
        assert_eq!(back.turn_id, "c-1");
        assert_eq!(back.user_text.as_deref(), Some("here it is: [REDACTED:cred://tls/key]"));
        assert_eq!(back.reply_text, "got [REDACTED:cred://tls/key]");
    }

    /// A decision's choices are kept with the turn (decision D144), scrubbed like the rest of
    /// it; a turn logged before has none and reads as before.
    #[test]
    fn a_turns_choices_are_kept_scrubbed_and_older_turns_read_without_them() {
        use nypi_vault::secrets::{Handle, LiveScrubber, Secret, SecretScrubber};
        let home = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths { home: home.path().to_path_buf() };
        let scrubber = LiveScrubber::fixed(SecretScrubber::new([(
            Handle::parse("cred://shop/key").unwrap(),
            Secret::new("tok-4f9a-very-secret"),
        )]));
        let choice = |label: &str, reply: &str| crate::principal::DecisionChoice {
            label: label.into(),
            reply: reply.into(),
            ..Default::default()
        };
        let record = TurnRecord {
            turn_id: "c-1".into(),
            origin: "principalStimulus".into(),
            stimulus: Some(Stimulus {
                headline: "Pick one".into(),
                choices: vec![choice("Use the key", "Use tok-4f9a-very-secret."), choice("Not now", "Not now.")],
                ..Default::default()
            }),
            ..Default::default()
        };
        append(&paths, &scrubber, &record).unwrap();
        let text = std::fs::read_to_string(paths.chat_turns()).unwrap();
        assert!(!text.contains("tok-4f9a"), "{text}");
        let back: TurnRecord = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        let choices = back.stimulus.unwrap().choices;
        assert_eq!(choices[0].reply, "Use [REDACTED:cred://shop/key].");
        assert_eq!(choices[1].label, "Not now");
        let old: TurnRecord = serde_json::from_str(
            r#"{"turnId":"c-0","origin":"principalStimulus","stimulus":{"activation":"a-1","kind":"result","headline":"Done","mustConvey":["x"]}}"#,
        )
        .unwrap();
        assert!(old.stimulus.unwrap().choices.is_empty());
    }

    /// A turn logged before decision D107 reads with its spending at zero; a new one keeps
    /// the model, the time, and the tokens as the provider billed them.
    #[test]
    fn turns_from_before_the_spending_fields_still_read() {
        let old: TurnRecord =
            serde_json::from_str(r#"{"turnId":"c-1","origin":"userSay","replyText":"hi","tokens":40,"cost":0.1}"#)
                .unwrap();
        assert_eq!((old.tokens, old.input_tokens, old.duration_ms, old.model.as_str()), (40, 0, 0, ""));
        let new = TurnRecord {
            model: "faux/faux-1".into(),
            duration_ms: 950,
            input_tokens: 12,
            cache_read_tokens: 3000,
            cache_write_tokens: 100,
            output_tokens: 28,
            ..old
        };
        let line = serde_json::to_string(&new).unwrap();
        let back: TurnRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(
            (back.model.as_str(), back.duration_ms, back.input_tokens, back.cache_read_tokens, back.output_tokens),
            ("faux/faux-1", 950, 12, 3000, 28)
        );
    }
}
