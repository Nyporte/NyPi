//! What the Principal writes down (decision D84): the decision journal (`stores/decisions.jsonl`),
//! each activation's story (`principal/activations/<id>.jsonl`) and its index
//! (`stores/activations.jsonl`), and the status file the board reads (`principal/status.json`),
//! all through the secret scrubber.

use std::{io, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::runner::Activation;
use crate::config::Paths;

use super::*;

/// One entry of the decision journal: how an activation ended.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Decision {
    pub seq: u64,
    pub activation_id: String,
    pub at: String,
    pub priority: String,
    pub trigger_kind: String,
    pub topic: String,
    pub summary: String,
    pub tasks_touched: Vec<String>,
    pub goals_touched: Vec<String>,
    pub stimulated_chat: bool,
    /// How it was disposed of (decision D87): what it did (`stimulated_chat`, `tasks_touched`,
    /// `stores_changed`), or the disposition it concluded with and why.
    pub disposition: String,
    pub tokens: u64,
    pub cost: f64,
    /// How its model calls were spent (decision D107): the model, the time its runs took, and
    /// the tokens as the provider bills them (`input` not read from its cache). Zero in lines
    /// written before D107.
    pub model: String,
    pub duration_ms: u64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    /// The causal trace the activation was of (decision D121); None in lines written before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// For a request of the user's that joined an activation under way (decision D136): the trace
    /// of that activation, which carries it from there. Only told, never journaled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub joined_trace: Option<String>,
}

/// `stores/decisions.jsonl`: what the Principal decided, in order. Read through a fold shared
/// by the process, so a read takes in only what was appended since the last, and copies nothing
/// it does not hand out.
#[derive(Clone)]
pub struct DecisionJournal {
    pub(super) path: std::path::PathBuf,
    /// The NyPi home, whose secret store scrubs what is appended.
    home: std::path::PathBuf,
    fold: Arc<crate::jsonl::Folded<crate::jsonl::Records<Decision>>>,
}

impl DecisionJournal {
    pub fn new(paths: &Paths) -> Self {
        let path = paths.decisions();
        let fold = Arc::new(crate::jsonl::Folded::shared(&path));
        DecisionJournal { path, home: paths.home.clone(), fold }
    }

    /// Every decision, oldest first, as a snapshot shared with other readers.
    pub fn snapshot(&self) -> Arc<Vec<Decision>> {
        self.fold.last_good(crate::jsonl::Records::snapshot)
    }

    pub fn load(&self) -> Vec<Decision> {
        self.snapshot().as_ref().clone()
    }

    pub fn last_seq(&self) -> u64 {
        self.fold.last_good(|decisions| decisions.as_slice().last().map_or(0, |decision| decision.seq))
    }

    /// The newest `n`, oldest first.
    pub fn recent(&self, n: usize) -> Vec<Decision> {
        self.fold.last_good(|decisions| {
            let all = decisions.as_slice();
            all[all.len().saturating_sub(n)..].to_vec()
        })
    }

    /// Those after `seq`.
    pub fn after(&self, seq: u64) -> Vec<Decision> {
        self.fold
            .last_good(|decisions| decisions.as_slice().iter().filter(|decision| decision.seq > seq).cloned().collect())
    }

    /// Append `decision` under the next number; returns it. The number is taken and the line
    /// written under the journal's write lock, so two writers of this process never take one
    /// number twice (decision D126).
    pub fn append(&self, decision: Decision) -> std::io::Result<u64> {
        // Scrubbed whatever its writer took out already: a summary or a topic may quote a
        // tool's result or the user's words.
        let mut clean = serde_json::to_value(&decision).map_err(std::io::Error::other)?;
        crate::shared::live_scrubber(&self.home).scrub_value(&mut clean);
        let seq = self.fold.append_with(|decisions| {
            let seq = decisions.as_slice().last().map_or(0, |last| last.seq) + 1;
            clean["seq"] = serde_json::Value::from(seq);
            (vec![clean], seq)
        })?;
        crate::board_link::committed(&self.path, crate::board_link::CommittedLog::Decision, Vec::new());
        Ok(seq)
    }
}

/// One step of an activation's story, as its log keeps it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ActivationEvent {
    Created {
        at: String,
        priority: Priority,
        topic: String,
        trigger: Box<Trigger>,
        /// The causal trace it is of (decision D121): the trace its trigger came from, else its
        /// own id. None in logs written before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trace_id: Option<String>,
        /// Pulse that caused the accepted request, preserved when a hub resumes it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<PulseId>,
    },
    Started {
        at: String,
        /// This runner records dispatch before any tool can act. Older starts cannot prove this.
        #[serde(default)]
        guarded: bool,
    },
    Dispatching {
        at: String,
        tool: String,
        call_id: String,
    },
    AssistantTurn {
        #[serde(default)]
        external: bool,
        at: String,
        thinking: String,
        text: String,
        tool_calls: Vec<Value>,
        stop_reason: String,
        /// The model call's spending and time (decision D107); empty in logs before it.
        #[serde(default)]
        model: String,
        #[serde(default)]
        duration_ms: u64,
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        cache_read_tokens: u64,
        #[serde(default)]
        cache_write_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
        #[serde(default)]
        cost: f64,
    },
    ToolResult {
        at: String,
        tool: String,
        call_id: String,
        arguments: Value,
        output: String,
        duration_ms: u64,
        is_error: bool,
        /// The task a `start_task` call began, as the tool's own result named it (decision D150).
        /// A story kept before then has none on the line; `read_older` fills it in as that line is read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
    },
    /// This child belongs to its parent even if the hub stops before either index is updated.
    JoinedTo {
        at: String,
        parent: String,
    },
    /// A further signal of the user's joined this activation.
    Joined {
        at: String,
        activation: String,
        topic: String,
    },
    Suspended {
        at: String,
        by_activation: String,
        step_count: usize,
        at_decision_seq: u64,
    },
    Resumed {
        at: String,
        delta_summary: String,
    },
    StimulatedChat {
        at: String,
        stimulus: Stimulus,
    },
    /// It stopped having disposed of nothing, and the harness asked it to (decision D87).
    Nudged {
        at: String,
        text: String,
    },
    /// What was looked up for it before its first model call (decision D88).
    Briefed {
        at: String,
        pack: crate::briefing::BriefingPack,
    },
    Finished {
        at: String,
        summary: String,
        tokens: u64,
        cost: f64,
        #[serde(default)]
        model: String,
        #[serde(default)]
        duration_ms: u64,
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        cache_read_tokens: u64,
        #[serde(default)]
        cache_write_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
    },
}

impl ActivationEvent {
    /// An activation that ended having made no model call of its own.
    pub fn finished_unspent(summary: impl Into<String>) -> ActivationEvent {
        ActivationEvent::Finished {
            at: now(),
            summary: summary.into(),
            tokens: 0,
            cost: 0.0,
            model: String::new(),
            duration_ms: 0,
            input_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            output_tokens: 0,
        }
    }

    /// A line of a story kept before decision D150, made what is written now. A `start_task`
    /// result named the task it began only in its reply's words then (`Started task t-… (pulse
    /// …).`); the id is read out of them here, once, as the line is read, so whoever shows the
    /// call reads `task` and nothing else reads a reply for an id.
    fn read_older(mut self) -> ActivationEvent {
        if let ActivationEvent::ToolResult { tool, output, is_error: false, task: task @ None, .. } = &mut self
            && tool == "start_task"
        {
            *task = output
                .strip_prefix("Started task ")
                .and_then(|rest| rest.split_whitespace().next())
                .map(|id| id.trim_end_matches(['.', ',']).to_string());
        }
        self
    }
}

/// The story of activation `id`, as its log holds it. A line torn by a crash, even inside a
/// character, costs only itself.
pub fn read_activation(paths: &Paths, id: &str) -> io::Result<Vec<ActivationEvent>> {
    let records = crate::jsonl::records::<ActivationEvent>(&paths.activation_log(id))?;
    Ok(records.iter().cloned().map(ActivationEvent::read_older).collect())
}

/// One line of `stores/activations.jsonl`: an activation's life in brief.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ActivationLine {
    pub id: String,
    pub at: String,
    /// `created`, `started`, `suspended`, `resumed`, `joined`, `finished`.
    pub state: String,
    pub priority: Option<Priority>,
    pub kind: String,
    pub topic: String,
    pub summary: String,
    /// The tasks linked by a review, in host order. Older rows resolve these from the story.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reviewed_tasks: Vec<String>,
    /// The causal trace the activation is of (decision D121); None in lines written before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

/// Every line of the index, oldest first, as a snapshot shared with other readers: only what
/// was appended since this process last read it is parsed (jsonl.rs).
pub fn activation_index(paths: &Paths) -> Arc<Vec<ActivationLine>> {
    crate::jsonl::Folded::shared(&paths.activations_index()).last_good(crate::jsonl::Records::snapshot)
}

/// Every line of the index, oldest first, as a copy to keep.
pub fn activation_lines(paths: &Paths) -> Vec<ActivationLine> {
    activation_index(paths).as_ref().clone()
}

/// A step of an activation's life, as `Logs::moved` writes it to its story and the index.
pub(super) enum Transition {
    /// Made; `summary` says why, for one made again.
    Created {
        summary: String,
    },
    Started,
    /// Back from a suspension, with what was decided while it waited.
    Resumed {
        delta: String,
    },
    Suspended {
        by: String,
    },
    /// Ended, with what its model calls spent.
    Finished {
        summary: String,
    },
    /// Ended with no model call, for `why`.
    Unspent {
        why: String,
    },
    /// Reviewed in the activation `into`, with the task it was of.
    JoinedInto {
        into: String,
    },
}

/// Writes what an activation does, scrubbed of secrets.
#[derive(Clone)]
pub(super) struct Logs {
    pub(super) paths: Paths,
    pub(super) scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
}

/// Every record is scrubbed as a value, before it is JSON text: in the text a secret holding a
/// newline, a quote, or a backslash is escaped and no longer matches, and a replacement made
/// there could break the line.
impl Logs {
    /// `record` as a scrubbed value; None when it cannot be one, and then nothing is written.
    fn clean(&self, record: &impl Serialize) -> Option<Value> {
        let mut value = serde_json::to_value(record).ok()?;
        self.scrubber.scrub_value(&mut value);
        Some(value)
    }

    pub(super) fn event(&self, id: &str, event: &ActivationEvent) -> io::Result<()> {
        let clean = self.clean(event).ok_or_else(|| io::Error::other("cannot serialize activation event"))?;
        let log = self.paths.activation_log(id);
        crate::jsonl::append(&log, &clean)?;
        crate::board_link::committed(&log, crate::board_link::CommittedLog::Activation, vec![id.to_string()]);
        Ok(())
    }

    /// An activation moved on (decision D156): the event in its story and the line in the index,
    /// written together here and nowhere else, so neither is ever without the other.
    pub(super) fn moved(&self, activation: &Activation, transition: Transition) -> io::Result<bool> {
        let at = now();
        let (event, state, summary) = match transition {
            Transition::Created { summary } => (
                ActivationEvent::Created {
                    at: at.clone(),
                    priority: activation.priority,
                    topic: activation.topic.clone(),
                    trigger: Box::new(activation.trigger.clone()),
                    trace_id: Some(activation.trace_id.clone()),
                    cause: activation.cause.clone(),
                },
                "created",
                summary,
            ),
            Transition::Started => {
                (ActivationEvent::Started { at: at.clone(), guarded: true }, "started", String::new())
            }
            Transition::Resumed { delta } => {
                (ActivationEvent::Resumed { at: at.clone(), delta_summary: delta }, "resumed", String::new())
            }
            Transition::Suspended { by } => (
                ActivationEvent::Suspended {
                    at: at.clone(),
                    by_activation: by.clone(),
                    step_count: activation.steps.load(std::sync::atomic::Ordering::SeqCst),
                    at_decision_seq: activation.at_decision_seq,
                },
                "suspended",
                by,
            ),
            Transition::Finished { summary } => {
                let spent = &activation.spent;
                let event = ActivationEvent::Finished {
                    at: at.clone(),
                    summary: summary.clone(),
                    tokens: activation.tokens,
                    cost: activation.cost,
                    model: spent.model.clone(),
                    duration_ms: spent.run_ms,
                    input_tokens: spent.input,
                    cache_read_tokens: spent.cache_read,
                    cache_write_tokens: spent.cache_write,
                    output_tokens: spent.output,
                };
                (event, "finished", summary)
            }
            Transition::Unspent { why } => (ActivationEvent::finished_unspent(why.clone()), "finished", why),
            Transition::JoinedInto { into } => {
                (ActivationEvent::finished_unspent(format!("joined activation {into}")), "joined", into)
            }
        };
        // Reserve the index entry before accepting the payload. A crash between these writes
        // leaves an unaccepted reservation. Terminal evidence goes to the story first.
        if matches!(event, ActivationEvent::Created { .. }) {
            let path = self.paths.activation_log(&activation.id);
            let clean = self.clean(&event).ok_or_else(|| io::Error::other("cannot serialize accepted trigger"))?;
            // Serialize retries by activation id. Only the caller that stored the trigger wakes the runner.
            let fresh = crate::jsonl::Folded::<crate::jsonl::Records<ActivationEvent>>::shared(&path).append_with(
                |story| {
                    if let Some(first) = story.as_slice().first() {
                        // An identical delivery may be acknowledged again. A different reply to the
                        // same decision must learn its work was refused, even after a crash.
                        if matches!(&activation.trigger, Trigger::UserSignal { reply_to: Some(_), .. })
                            && !matches!(first, ActivationEvent::Created { trace_id: Some(trace), .. }
                                if trace == &activation.trace_id)
                        {
                            return (Vec::new(), Err(decision_answered()));
                        }
                        return (Vec::new(), Ok(false));
                    }
                    match self.index(activation, at, state, summary) {
                        Ok(()) => (vec![clean], Ok(true)),
                        Err(error) => (Vec::new(), Err(error)),
                    }
                },
            )??;
            if fresh {
                crate::board_link::committed(
                    &path,
                    crate::board_link::CommittedLog::Activation,
                    vec![activation.id.clone()],
                );
            }
            Ok(fresh)
        } else {
            self.event(&activation.id, &event)?;
            self.index(activation, at, state, summary)?;
            Ok(true)
        }
    }

    /// Also completes an index write interrupted after its authoritative story event.
    pub(super) fn index(&self, activation: &Activation, at: String, state: &str, summary: String) -> io::Result<()> {
        let line = ActivationLine {
            id: activation.id.clone(),
            at,
            state: state.into(),
            priority: Some(activation.priority),
            kind: activation.trigger.kind().into(),
            topic: activation.topic.clone(),
            summary,
            trace_id: Some(activation.trace_id.clone()),
            reviewed_tasks: if state == "created" {
                activation.trigger.settled_tasks().into_iter().map(|s| s.ledger_id().to_owned()).collect()
            } else {
                Vec::new()
            },
        };
        let clean = self.clean(&line).ok_or_else(|| io::Error::other("cannot serialize activation index"))?;
        let index = self.paths.activations_index();
        crate::jsonl::append(&index, &clean)?;
        crate::board_link::committed(&index, crate::board_link::CommittedLog::Activations, vec![line.id]);
        Ok(())
    }

    /// Write what the Principal is doing, whole, so a reader never sees half of it.
    pub(super) fn status(&self, status: &PrincipalStatus) {
        let shown = SavedStatus { pid: std::process::id(), at: now(), status: status.clone() };
        let Some(record) = self.clean(&shown) else { return };
        let path = self.paths.principal_status();
        if nypi_vault::process_status::write_process_record(&path, shown.pid, record).is_ok() {
            crate::board_link::committed(&path, crate::board_link::CommittedLog::PrincipalStatus, Vec::new());
        }
    }
}

/// `principal/status.json`: the Principal's status as its process last wrote it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedStatus {
    pub pid: u32,
    pub at: String,
    pub status: PrincipalStatus,
}

impl nypi_vault::process_status::ProcessRecord for SavedStatus {
    fn pid(&self) -> u32 {
        self.pid
    }
}

/// What the Principal was doing as its process last said, or None when that process is gone
/// (its activations went with it) or never wrote.
pub fn saved_status(paths: &Paths) -> Option<SavedStatus> {
    try_saved_status(paths).ok().flatten()
}

/// Read the Principal's verified status when an unreadable snapshot cannot be taken as idle.
pub fn try_saved_status(paths: &Paths) -> std::io::Result<Option<SavedStatus>> {
    nypi_vault::process_status::ProcessStatus::at(paths.principal_status()).try_running()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the OS process that published a status can keep it active after a restart.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn principal_status_checks_its_writers_start_before_showing_work() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().into() };
        let logs = Logs { paths: paths.clone(), scrubber: crate::shared::live_scrubber(home.path()) };
        logs.status(&PrincipalStatus::default());
        assert!(saved_status(&paths).is_some());
        let file = paths.principal_status();
        let mut wire: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert!(wire["processStart"].as_str().is_some_and(|stamp| !stamp.is_empty()));
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        wire["processStart"] = serde_json::json!("another start");
        std::fs::write(&file, wire.to_string()).unwrap();
        assert!(saved_status(&paths).is_none());
        // Older files only carry a pid and retain the shared legacy process-name check.
        wire.as_object_mut().unwrap().remove("processStart");
        std::fs::write(&file, wire.to_string()).unwrap();
        assert!(saved_status(&paths).is_some());
    }

    /// Decision D156: each step of an activation's life is written to its story and the index
    /// together, by `Logs::moved` alone, with the state the index has always named it by.
    #[test]
    fn every_step_goes_to_the_story_and_the_index_together() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let logs = Logs { paths: paths.clone(), scrubber: crate::shared::live_scrubber(home.path()) };
        let trigger = Trigger::Idle { why: "quiet".into(), digest: String::new() };
        let activation = Activation::of(super::super::runner::Wake { id: "a-9".into(), trigger, cause: None });
        let steps = [
            Transition::Created { summary: String::new() },
            Transition::Started,
            Transition::Suspended { by: "a-10".into() },
            Transition::Resumed { delta: "- (nothing was decided)".into() },
            Transition::Finished { summary: "done".into() },
        ];
        for step in steps {
            logs.moved(&activation, step).unwrap();
        }
        logs.moved(&activation, Transition::JoinedInto { into: "a-11".into() }).unwrap();
        let lines = activation_lines(&paths);
        let states: Vec<&str> = lines.iter().map(|line| line.state.as_str()).collect();
        assert_eq!(states, ["created", "started", "suspended", "resumed", "finished", "joined"]);
        assert!(
            lines.iter().all(|line| line.id == "a-9" && line.trace_id.as_deref() == Some(activation.trace_id.as_str()))
        );
        assert_eq!((lines[2].summary.as_str(), lines[5].summary.as_str()), ("a-10", "a-11"));
        let story: Vec<ActivationEvent> =
            crate::jsonl::records::<ActivationEvent>(&paths.activation_log("a-9")).unwrap().to_vec();
        assert_eq!(story.len(), lines.len(), "one event for each line");
        assert!(matches!(&story[5], ActivationEvent::Finished { summary, .. } if summary == "joined activation a-11"));
    }

    /// A secret JSON text would escape (a newline, a quote, a backslash, a tab) is taken out of
    /// every record the Principal writes, and each still reads (it was turned into `null`).
    #[test]
    fn records_holding_an_escaped_secret_are_scrubbed_and_still_read() {
        use nypi_vault::secrets::{Handle, SecretStore};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let pem = "-----BEGIN KEY-----\nQx7\"Zr8\\Wv5\tKp3\n-----END KEY-----";
        SecretStore::open(home.path()).unwrap().set(&Handle::parse("cred://tls/key").unwrap(), pem).unwrap();
        let logs = Logs { paths: paths.clone(), scrubber: crate::shared::live_scrubber(home.path()) };
        let said = format!("the key is {pem}");
        logs.event("a-1", &ActivationEvent::finished_unspent(said.clone())).unwrap();
        let trigger = Trigger::Idle { why: "manual".into(), digest: String::new() };
        let mut activation = Activation::of(Wake { id: "a-1".into(), trigger, cause: None });
        activation.topic = said.clone();
        logs.index(&activation, now(), "finished", said.clone()).unwrap();
        let view = ActivationView {
            id: "a-1".into(),
            priority: Priority::P1,
            kind: "user".into(),
            topic: said.clone(),
            steps: 1,
            created: now(),
        };
        logs.status(&PrincipalStatus { active: Some(view), ..Default::default() });
        DecisionJournal::new(&paths).append(Decision { summary: said.clone(), ..Default::default() }).unwrap();

        let shown = "the key is [REDACTED:cred://tls/key]";
        let files =
            [paths.activation_log("a-1"), paths.activations_index(), paths.principal_status(), paths.decisions()];
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            assert!(!text.contains("Qx7") && !text.contains("Kp3"), "{}: {text}", file.display());
        }
        let event: ActivationEvent =
            serde_json::from_str(&std::fs::read_to_string(&files[0]).unwrap()).expect("the event still reads");
        assert!(matches!(event, ActivationEvent::Finished { summary, .. } if summary == shown));
        assert_eq!(activation_lines(&paths)[0].topic, shown);
        let status: SavedStatus = serde_json::from_str(&std::fs::read_to_string(&files[2]).unwrap()).unwrap();
        assert_eq!(status.status.active.unwrap().topic, shown);
        assert_eq!(DecisionJournal::new(&paths).load()[0].summary, shown);
    }

    /// Lines written before decision D107 read with the spending fields at zero, and the new
    /// fields go out and come back as they were.
    #[test]
    fn journal_lines_from_before_the_spending_fields_still_read() {
        let old: Decision = serde_json::from_str(
            r#"{"seq":3,"activationId":"a-1","at":"2026-11-01T00:00:00Z","priority":"P0","tokens":120,"cost":0.01}"#,
        )
        .unwrap();
        assert_eq!((old.seq, old.tokens, old.input_tokens, old.duration_ms, old.model.as_str()), (3, 120, 0, 0, ""));
        let turn: ActivationEvent = serde_json::from_str(
            r#"{"event":"assistantTurn","at":"t","thinking":"","text":"ok","toolCalls":[],"stopReason":"stop"}"#,
        )
        .unwrap();
        assert!(matches!(turn, ActivationEvent::AssistantTurn { input_tokens: 0, cost, .. } if cost == 0.0));
        let finished: ActivationEvent =
            serde_json::from_str(r#"{"event":"finished","at":"t","summary":"s","tokens":9,"cost":0.5}"#).unwrap();
        assert!(matches!(finished, ActivationEvent::Finished { tokens: 9, cache_read_tokens: 0, .. }));

        let new = Decision {
            model: "faux/faux-1".into(),
            duration_ms: 1200,
            input_tokens: 10,
            cache_read_tokens: 900,
            cache_write_tokens: 40,
            output_tokens: 30,
            ..old
        };
        let line = serde_json::to_string(&new).unwrap();
        assert!(line.contains(r#""cacheReadTokens":900"#), "{line}");
        assert_eq!(serde_json::from_str::<Decision>(&line).unwrap(), new);
        let event = ActivationEvent::AssistantTurn {
            external: false,
            at: "t".into(),
            thinking: String::new(),
            text: "ok".into(),
            tool_calls: Vec::new(),
            stop_reason: "stop".into(),
            model: "faux/faux-1".into(),
            duration_ms: 800,
            input_tokens: 5,
            cache_read_tokens: 95,
            cache_write_tokens: 0,
            output_tokens: 12,
            cost: 0.002,
        };
        let line = serde_json::to_string(&event).unwrap();
        assert_eq!(serde_json::from_str::<ActivationEvent>(&line).unwrap(), event);
    }

    /// Decision D150: the task a `start_task` call began is on its line of the story by id.
    /// A story kept before then named it only in the reply's words; those lines read the same
    /// (the id filled in as the line is read), and a line written now is read by its `task`
    /// whatever its words say.
    #[test]
    fn a_story_names_the_task_a_call_started_and_an_older_story_reads_the_same() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let result = |tool: &str, output: &str, is_error: bool, task: Option<&str>| {
            let mut line = serde_json::json!({ "event": "toolResult", "at": "2026-12-10T09:00:00Z", "tool": tool,
                "callId": "c1", "arguments": {}, "output": output, "durationMs": 5, "isError": is_error });
            if let Some(task) = task {
                line["task"] = serde_json::json!(task);
            }
            line
        };
        let lines = [
            // Kept before: the words alone.
            result("start_task", "Started task t-old (pulse p-1). You review it when it settles.", false, None),
            result("start_task", "Started task t-dot.", false, None),
            // Written now: the id beside the words, and the words are not read.
            result("start_task", "Started task t-words (pulse p-2).", false, Some("t-typed")),
            // Never a task: a call that failed, another tool's reply, words that name none.
            result("start_task", "Started task t-failed (pulse p-3).", true, None),
            result("task_status", "Started task t-other (pulse p-4).", false, None),
            result("start_task", "The pool is full.", false, None),
        ];
        crate::jsonl::append_all(&paths.activation_log("a-1"), &lines).unwrap();
        let began: Vec<Option<String>> = read_activation(&paths, "a-1")
            .unwrap()
            .into_iter()
            .map(|event| match event {
                ActivationEvent::ToolResult { task, .. } => task,
                other => panic!("a tool result reads as one: {other:?}"),
            })
            .collect();
        assert_eq!(began, [Some("t-old".to_string()), Some("t-dot".into()), Some("t-typed".into()), None, None, None]);

        // What is written now carries the id, and a result that began no task carries no field.
        let written = |task: Option<&str>| {
            serde_json::to_value(ActivationEvent::ToolResult {
                at: "t".into(),
                tool: "start_task".into(),
                call_id: "c1".into(),
                arguments: Value::Null,
                output: "Started task t-9 (pulse p-9).".into(),
                duration_ms: 1,
                is_error: false,
                task: task.map(str::to_string),
            })
            .unwrap()
        };
        assert_eq!(written(Some("t-9"))["task"], "t-9");
        assert!(written(None).get("task").is_none());
    }
}
