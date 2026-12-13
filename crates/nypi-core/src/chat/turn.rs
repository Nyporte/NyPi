//! How chat runs a turn (decisions D82, D101, D104, D114): the first reply to the user's
//! message, at once, with no tools; the read-only lookup a reply promised, on an agent of its
//! own, whose answer alone joins chat's history; and a stimulus of the Principal's, told in
//! chat's words and held while it may still be `SKIP`. Each turn streams through the marker
//! filter, retries a transient failure, hands a request up when its marker says so, keeps chat's
//! history, and is written down in the turn log.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use nypi_agent::{Agent, AgentConfig, AgentEvent, EventSink, ExecutionMode};
use nypi_ai::{ContentBlock, Message, StopReason};
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::history::*;
use super::log::{SignalFired, TurnRecord, UserInput, new_turn_id};
use super::marker::{HandoffAction, MarkerFilter, strip_reply};
use super::render::*;
use super::state::{Said, Stop};
use super::{CHAT_MODULE, Module, ModuleEvent};
use crate::principal::{Stimulus, Trigger};
use crate::pulse::{Delivery, PulseId, PulsePayload, PulseSource};
use crate::retry::{Next, RetryNotice, RetryState};

/// A lookup the first reply promised (decision D114): run right after it, unless the user
/// says something first.
pub(super) struct LookupRequest {
    /// The turn whose reply it follows.
    pub(super) parent_turn_id: String,
    pub(super) user_text: String,
    /// What the user attached to it (decision D141): the lookup is shown them too.
    pub(super) attachments: Vec<crate::attachments::UserAttachment>,
    /// What chat already told the user.
    pub(super) opening: String,
    pub(super) focus: Option<crate::place::Focus>,
    pub(super) pulse: PulseId,
}

/// What the user said that a turn answers: their words, what they attached, and the message the
/// model is given, the attachments put on it (decision D141).
pub(super) struct Spoken<'a> {
    pub(super) text: &'a str,
    pub(super) attachments: Vec<crate::attachments::UserAttachment>,
    pub(super) message: Message,
}

/// How telling the user a stimulus ended.
pub(super) enum Conveyed {
    /// The listener received the reply. Clear its durable queue entry once its turn is on disk.
    Told { recorded: bool },
    /// Nothing was said: the conversation told them already, or the user aborted it. The pulse
    /// of the turn.
    Quiet(PulseId),
    /// The user spoke first, or moved to another session: it is phrased again after that.
    Again,
    /// The conversation closed first: it waits on disk for the next start.
    Left,
}

/// How a turn's events reach the user.
#[derive(Clone)]
pub(super) struct Shown {
    /// What the turn is about, for the board's flight (decision D127): its kind, the turn's id
    /// (minted before it began, so its record carries the same), the activation, and the trace.
    kind: crate::flight::FlightOrigin,
    turn_id: String,
    activation: Option<String>,
    trace: Option<String>,
    /// None: as they happen, since the user asked. Some: held while the reply could still be
    /// `SKIP`, then as they happen; the flag says whether they began to go out (decision D101).
    gate: Option<Arc<AtomicBool>>,
    /// When the first character of the reply went out (decision D114).
    first_text: Arc<Mutex<Option<Instant>>>,
}

impl Shown {
    /// A turn with an id of its own, shown as it happens.
    fn new(kind: crate::flight::FlightOrigin) -> Shown {
        Shown { kind, turn_id: new_turn_id(), activation: None, trace: None, gate: None, first_text: Arc::default() }
    }

    /// The same turn as part of `activation`'s work and of the trace `trace`.
    fn of(mut self, activation: Option<String>, trace: Option<String>) -> Shown {
        self.activation = activation;
        self.trace = trace;
        self
    }

    /// The board's flight for this turn, with the pulse that caused it as its id.
    fn flight(&self, cause: &PulseId, model: &str) -> crate::flight::FlightMeta {
        let mut meta = crate::flight::FlightMeta::new(crate::flight::Plane::Chat, cause.0.clone());
        meta.origin_kind = self.kind;
        meta.model = model.to_string();
        meta.turn_id = Some(self.turn_id.clone());
        meta.activation_id = self.activation.clone();
        meta.trace_id = self.trace.clone();
        meta
    }

    fn open(&self) -> bool {
        self.gate.as_ref().is_none_or(|gate| gate.load(Ordering::SeqCst))
    }

    /// Whether any of the reply went out.
    fn showed_text(&self) -> bool {
        self.first_text.lock().unwrap().is_some()
    }

    /// From `began` to the first character shown, or to now when none was.
    fn ttft_ms(&self, began: Instant) -> u64 {
        let at = self.first_text.lock().unwrap().unwrap_or_else(Instant::now);
        u64::try_from(at.saturating_duration_since(began).as_millis()).unwrap_or(u64::MAX)
    }
}

/// Whether a reply that begins with `text` may still be `SKIP`: nothing yet but spaces and
/// punctuation, or a short beginning of the word, in any case.
fn may_be_skip(text: &str) -> bool {
    let text = text.trim_start_matches(|c: char| !c.is_alphanumeric());
    let word = text.trim_end_matches(|c: char| !c.is_alphanumeric());
    text.chars().count() <= 6
        && word.chars().all(|c| c.is_ascii_alphabetic())
        && "SKIP".starts_with(&word.to_ascii_uppercase())
}

async fn run_agent(
    agent: &mut Agent,
    prompts: Option<Vec<Message>>,
    scope: &nypi_agent::RunScope,
    tx: &EventSink,
) -> Vec<Message> {
    match prompts {
        Some(prompts) => agent.prompt(prompts, scope, tx).await,
        None => agent.continue_run(scope, tx).await,
    }
}

impl Module {
    /// Run a chat turn, retrying a reply that failed with a transient error as worker runs do
    /// (decision D43). Its events and retry notices go out as they happen once `shown` lets
    /// them (decision D101). Every event is returned, for the turn log and to show a turn the
    /// gate held whole after all. `scope` was begun by whoever prepared the turn (`Live`) and
    /// covers its retries too: an abort stops the wait between them. A turn stopped before it
    /// came to its first request makes none (decision D134); what it was to answer joins the
    /// transcript as it would have, and the caller reads from `Live` why it was stopped.
    async fn run_turn(
        &self,
        agent: &mut Agent,
        prompts: Vec<Message>,
        scope: nypi_agent::RunScope,
        cause: &PulseId,
        shown: &Shown,
    ) -> (Vec<Message>, Vec<AgentEvent>) {
        if scope.cancel.is_cancelled() {
            agent.messages.extend(prompts);
            return (Vec::new(), Vec::new());
        }
        let retry = RetryState::default();
        let mut seen = Vec::new();
        let mut added = self.run_once(agent, Some(prompts), &scope, cause, shown, &mut seen).await;
        let mut batch = 0;
        loop {
            let live = shown.open();
            let notify = |notice| {
                if live {
                    self.retry_notice(notice, cause, shown);
                }
            };
            let Next::Retry { delay_ms } = retry.after_run(&self.retry, &added[batch..], notify) else { break };
            if !nypi_ai::retry::back_off(delay_ms, &scope.cancel).await {
                if let Some(notice) = retry.cancelled().filter(|_| shown.open()) {
                    self.retry_notice(notice, cause, shown);
                }
                break;
            }
            crate::retry::drop_failed_reply(agent);
            batch = added.len();
            added.extend(self.run_once(agent, None, &scope, cause, shown, &mut seen).await);
        }
        (added, seen)
    }

    /// One agent run: from `prompts`, or continued from the transcript when there are none.
    /// Its events go out as `shown` says; a gated turn's are held until its reply is clearly
    /// not `SKIP`, then the held ones go out together and the rest as they come (decision D101).
    async fn run_once(
        &self,
        agent: &mut Agent,
        prompts: Option<Vec<Message>>,
        scope: &nypi_agent::RunScope,
        cause: &PulseId,
        shown: &Shown,
        seen: &mut Vec<AgentEvent>,
    ) -> Vec<Message> {
        let (tx, mut rx) = mpsc::unbounded_channel::<AgentEvent>();
        let (out, inspector, cause) = (self.out.clone(), self.inspector.clone(), cause.clone());
        let (shown, live) = (shown.clone(), self.live.clone());
        let mut plane =
            crate::board_link::PlaneReporter::new(self.board.as_deref(), shown.flight(&cause, &agent.config.model.id));
        let forwarder = tokio::spawn(async move {
            let mut kept = Vec::new();
            let mut held = Vec::new();
            let mut text = String::new();
            // Markers are taken off as the reply streams (decision D114): nothing of them is
            // kept, logged, shown, or sent to the board.
            let mut markers = MarkerFilter::default();
            let first_text = shown.first_text.clone();
            let mut emit = |event: AgentEvent| {
                if let AgentEvent::MessageUpdate { event: nypi_ai::StreamEvent::TextDelta { delta, .. } } = &event
                    && !delta.is_empty()
                {
                    first_text.lock().unwrap().get_or_insert_with(Instant::now);
                }
                inspector.record_module_event(CHAT_MODULE, &event, Some(&cause));
                plane.observe(&event);
                let _ = out.send(ModuleEvent::Chat { event, trace_id: shown.trace.clone() });
            };
            while let Some(raw) = rx.recv().await {
                for event in markers.filter(raw) {
                    kept.push(event.clone());
                    if let Some(gate) = shown.gate.as_ref().filter(|gate| !gate.load(Ordering::SeqCst)) {
                        if let AgentEvent::MessageUpdate { event: nypi_ai::StreamEvent::TextDelta { delta, .. } } =
                            &event
                        {
                            text.push_str(delta);
                        }
                        held.push(event);
                        if may_be_skip(&text) || live.superseded() {
                            continue;
                        }
                        gate.store(true, Ordering::SeqCst);
                        held.drain(..).for_each(&mut emit);
                        continue;
                    }
                    emit(event);
                }
            }
            // Nothing of a turn still held went out, so there is nothing to end.
            if shown.open() {
                let aborted = kept.iter().rev().any(|event| {
                    matches!(event, AgentEvent::TurnEnd { message, .. } if message.stop_reason == StopReason::Aborted)
                });
                match live.superseded() || aborted {
                    true => plane.cancel(),
                    false => plane.finish(),
                }
            }
            kept
        });
        let added = run_agent(agent, prompts, scope, &tx).await;
        drop(tx);
        seen.extend(forwarder.await.unwrap_or_default());
        added
    }

    fn retry_notice(&self, notice: RetryNotice, cause: &PulseId, shown: &Shown) {
        self.inspector.record(CHAT_MODULE, json!({ "retry": &notice, "cause": cause }));
        let _ = self.out.send(ModuleEvent::Retry { notice, trace_id: shown.trace.clone() });
    }

    /// Before a turn: the system prompt as it reads now, and the model and thinking level the
    /// settings say now (decision D106): `chat.model`, and the work model once that is taken out
    /// (decision D152).
    fn prepare(&mut self, agent: &mut Agent) {
        if let Some(warning) = self.chat_live.follow(&mut agent.config, &self.paths.auth()) {
            self.inspector.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, warning));
        }
        if let Some(view) = &self.thread_models {
            view.observe_chat(agent.config.model.reference());
        }
        agent.config.system_prompt = self.system_prompt();
    }

    /// The system prompt: who chat is, `<self>`, and the portrait, and nothing that changes
    /// from turn to turn, so the provider's cache of the conversation holds (decisions D104,
    /// D113). What does change goes with each turn's message (`runtime_status`).
    fn system_prompt(&self) -> String {
        self.stable_prompt("chat")
    }

    /// `name`'s charter with `<self>` and the portrait, warning when a version of the user's had
    /// to be set aside.
    fn stable_prompt(&self, name: &str) -> String {
        let (prompt, warning) = stable_prompt(&self.base_prompt, name, self.portrait_file.as_ref());
        if let Some(warning) = warning {
            self.inspector.alert(crate::inspector::Alert::new(crate::inspector::AlertLevel::Warning, warning));
        }
        prompt
    }

    /// What changes from turn to turn, attached to the turn's message (decision D113): the date,
    /// where the user is, the devices, the tasks, and what the Principal is doing.
    fn runtime_status(&self) -> String {
        let focus = self.live.focus();
        let here = self.place.here_name().unwrap_or_else(|| "this computer".into());
        let devices = crate::place::devices_section(&here, &self.place.devices());
        let approvals: Vec<String> = self
            .pool
            .waiting_approvals()
            .into_iter()
            .filter_map(|(task, event)| match event {
                crate::inspector::ApprovalEvent::Waiting { tool, summary, .. } => {
                    let task = task.map(|task| format!(" (task {task})")).unwrap_or_default();
                    Some(format!("- {tool}: {}{task}", clip(&summary, 160)))
                }
                crate::inspector::ApprovalEvent::Closed { .. } => None,
            })
            .take(STATUS_APPROVALS)
            .collect();
        let hour_ago = chrono::Utc::now() - chrono::Duration::hours(1);
        let alerts: Vec<String> = self
            .inspector
            .recent_alerts(20)
            .into_iter()
            .filter(|alert| alert.level != crate::inspector::AlertLevel::Notice)
            .filter(|alert| {
                chrono::DateTime::parse_from_rfc3339(&alert.at)
                    .is_ok_and(|at| at.with_timezone(&chrono::Utc) > hour_ago)
            })
            .take(STATUS_ALERTS)
            .map(|alert| {
                let level = if alert.level == crate::inspector::AlertLevel::Error { "error" } else { "warning" };
                format!("- {level}: {}", clip(&self.scrubber.scrub(&alert.message), 200))
            })
            .collect();
        render_runtime_status(&RuntimeStatus {
            today: chrono::Local::now().format("%Y-%m-%d %A").to_string(),
            focus: focus.map(|focus| focus.to_string()),
            devices,
            tasks: self.pool.describe(None),
            principal: self.principal.status().describe(),
            approvals: (!approvals.is_empty()).then(|| approvals.join("\n")),
            alerts: (!alerts.is_empty()).then(|| alerts.join("\n")),
        })
    }

    /// The agent a lookup runs on (decision D114): chat's own, with every read side by side, its
    /// own charter, and `chat.lookupModel` / `chat.lookupThinking` as the settings say now (chat's
    /// model and level without them). Its transcript is its own: only its reply joins chat's.
    pub(super) fn lookup_agent(&self, chat: &Agent) -> Agent {
        let mut config = AgentConfig {
            tools: self.lookup_tools.clone(),
            tool_execution: ExecutionMode::Parallel,
            system_prompt: self.stable_prompt("chat-lookup"),
            // No gate: chat's reads never wait on an approval (`allowed_unasked` judges each).
            // The Inspector still follows every read that ran and scrubs its result, so nothing
            // of a secret reaches the lookup's model, the board's flight, or what goes up to the
            // Principal (decision D131).
            gates: Vec::new(),
            observers: vec![self.inspector.clone() as Arc<dyn nypi_agent::ToolObserver>],
            turn_hooks: None,
            session_id: None,
            ..chat.config.clone()
        };
        // Its own model, else the conversation's (`SlotId::Lookup` falls back to `Chat`, which
        // chat follows itself before every turn), as the settings say now; the level only when
        // its own setting names one.
        use crate::live_settings::{Resolution, SlotId};
        match self.live_settings.resolve(SlotId::Lookup, &self.models) {
            Resolution::Model { by: SlotId::Lookup, model, thinking } => {
                if model.reference() != config.model.reference() {
                    config.api_key = nypi_ai::auth::resolve_model_key(&model, &self.paths.auth());
                    config.thinking = model.clamp_thinking(config.thinking);
                    config.model = *model;
                }
                if let Some(level) = thinking {
                    config.thinking = level;
                }
            }
            Resolution::Model { model, thinking, .. } => {
                if let Some(level) = thinking {
                    config.thinking = model.clamp_thinking(level);
                }
            }
            unknown @ Resolution::Unknown { .. } => self.inspector.alert(crate::inspector::Alert::new(
                crate::inspector::AlertLevel::Warning,
                format!("{}; staying on {}", unknown.problem().unwrap_or_default(), config.model.reference()),
            )),
            Resolution::Unnamed => {}
        }
        Agent::new(config, Vec::new())
    }

    /// A turn the user sees, for `text`, said when they had aborted `aborts` times, in the trace
    /// `trace`. Messages that arrive meanwhile join it; what arrived too late for it is returned,
    /// to be the next turn.
    pub(super) async fn turn(&mut self, agent: &mut Agent, said: Said) -> Vec<Said> {
        let Said { text, focus, reply_to, attachments, aborts, trace, .. } = said;
        self.live.set_input(focus.clone(), reply_to.clone());
        // What the user attached is put before the model with their words (decision D141).
        // Include the question even when its original turn has left the model's history.
        // The log and the signal still carry the user's own words and the target ID separately.
        let quoted = reply_to.as_deref().and_then(|id| {
            let turns = super::turns(&self.paths);
            turns
                .iter()
                .rev()
                .find(|t| t.turn_id == id && t.origin == "principalStimulus")
                .map(|t| super::history::decision_reply(id, &t.reply_text, &text))
        });
        let message = self.attaching.message(quoted.as_deref().unwrap_or(&text), &attachments, focus.as_ref());
        let mut conversation = agent.messages.clone();
        conversation.push(message.clone());
        let cancel = self.live.begin_answer(conversation, aborts, &trace);
        let said = Spoken { text: &text, attachments, message };
        self.answer(agent, said, &trace, nypi_agent::RunScope { cancel, focus: None }).await;
        // What joined after the answer's last request is taken here, once nothing joins any more.
        self.live.end_answer();
        self.live.left_over(agent.handle().steering.take_all())
    }

    /// The first reply to the user's message (decision D114): at once, with no tools and
    /// memories by words only. Its marker says what follows: nothing, a lookup, or the
    /// Principal. `scope` is the answer's from its preparation on.
    async fn answer(&mut self, agent: &mut Agent, said: Spoken<'_>, trace: &str, scope: nypi_agent::RunScope) {
        let began = Instant::now();
        let Spoken { text, attachments, mut message } = said;
        // What the user said, in words: their text, else the names of what they attached.
        let words = crate::attachments::words_or_summary(text, &attachments);
        let pulse = self.bus.publish(
            PulseSource::user(&self.channel),
            None,
            PulsePayload::UserMessage { delivery: Delivery::Prompt, text: words.clone() },
        );
        let mut prompts: Vec<Message> = Vec::new();
        let mut recalled = Vec::new();
        if let Some(valve) = &self.valve
            && let Some(decision) = valve.consider_now(&words, &agent.messages)
        {
            recalled = decision.surfaced.iter().map(|memory| format!("{}: {}", memory.id, memory.text)).collect();
            crate::valve::attach(&mut message, &decision);
            self.bus.publish(
                PulseSource::module("memory"),
                Some(pulse.clone()),
                PulsePayload::MemoryValve { decision },
            );
        }
        self.prepare(agent);
        attach_status(&mut message, self.runtime_status());
        prompts.push(message);

        // The user's turn begins a causal trace under its own id (decision D121): whatever it
        // hands up, and whatever that starts, carries it. Minted as they spoke (`Live::say`,
        // decision D136), so whoever sent the message, the board's flight, and the turn's record
        // name the same turn (decision D127).
        let shown = Shown {
            turn_id: trace.to_string(),
            trace: Some(trace.to_string()),
            ..Shown::new(crate::flight::FlightOrigin::UserSay)
        };
        let (mut added, seen) = self.run_turn(agent, prompts, scope, &pulse, &shown).await;
        // An image is seen in its own turn only: its bytes go from the history now, the line
        // naming it stays (decision D141).
        crate::attachments::strip_images(&mut agent.messages);
        let ttft_ms = shown.ttft_ms(began);
        if self.live.answer_aborted() || ended_aborted(&added) {
            let asked = (text, attachments.as_slice());
            return self.answer_stopped(agent, asked, &pulse, &shown, (&added, &seen), recalled, ttft_ms);
        }
        let action = strip_reply(&mut added);
        strip_reply(&mut agent.messages);
        // A reply that failed is never kept or sent again (decision D104): in its place, a plain
        // note of where the message went, so the history reads as it happened.
        let failed_turn = drop_failed_turn(&mut agent.messages);
        let last = added.iter().rev().find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        });
        self.live.settle_answer();
        let focus = self.live.focus();
        let turn_id = shown.turn_id.clone();
        if let Some(failed) = last.filter(|a| a.stop_reason == StopReason::Error) {
            // The chat model being down must not cost the user their request (principle B6):
            // it goes up to the Principal as it was said.
            let error = failed.error_message.clone().unwrap_or_else(|| "unknown error".into());
            let conversation = conversation_slice(&self.live.conversation()).unwrap_or_default();
            let trigger = Trigger::user_signal(text, "normal", conversation, String::new(), focus.clone())
                .with_attachments(attachments.clone())
                .with_trace(&turn_id);
            let handoff = self.signal(trigger, &pulse);
            let input = self.decision_input(unaccepted(&handoff));
            let (signals, error) = match handoff {
                Ok(signal) => (vec![signal], error),
                Err(why) => (vec![], format!("{error}. Principal handoff failed: {why}")),
            };
            let delegated = !signals.is_empty();
            if failed_turn {
                let text = if delegated {
                    "(My reply failed; the message went to the Principal as it was said, which takes it from here.)"
                } else {
                    "(My reply failed and the Principal could not take the message.)"
                };
                agent.messages.push(assistant_note(agent, text));
            }
            strip_tool_turns(&mut agent.messages);
            trim_history(&mut agent.messages, self.history);
            self.keep(&agent.messages);
            self.log_turn(
                TurnRecord {
                    trace_id: Some(turn_id.clone()),
                    turn_id: turn_id.clone(),
                    origin: "userSay".into(),
                    focus,
                    user_text: Some(text.to_string()),
                    user_attachments: attachments.to_vec(),
                    recalled_memories: recalled,
                    signals_fired: signals,
                    input,
                    reply_text: format!("(the chat model failed: {error})"),
                    ttft_ms,
                    ..Default::default()
                },
                &added,
                &seen,
            );
            let _ = self.out.send(ModuleEvent::ChatFailed { error, delegated, trace_id: Some(turn_id) });
            return;
        }
        if let Some(portrait) = &self.portrait {
            portrait.after_turn();
        }
        let reply = last.map(|a| a.text()).unwrap_or_default();
        strip_tool_turns(&mut agent.messages);
        trim_history(&mut agent.messages, self.history);
        let urgency = match action {
            HandoffAction::Principal { interrupt: true } => Some("interrupt"),
            HandoffAction::Principal { interrupt: false } => Some("normal"),
            _ => None,
        };
        let fired = if let Some(urgency) = urgency {
            let conversation = conversation_slice(&agent.messages).unwrap_or_default();
            let trigger = Trigger::user_signal(text, urgency, conversation, gathered(&seen), focus.clone())
                .with_attachments(attachments.clone());
            self.signal(trigger.with_trace(&turn_id), &pulse).map(Some)
        } else {
            Ok(None)
        };
        // A reply that was nothing but its marker still leaves a line in the history, so every
        // provider reads one reply for each message.
        if reply.trim().is_empty() && action != HandoffAction::None {
            let placeholder = match action {
                HandoffAction::Lookup => "(Looking it up.)",
                _ if fired.is_ok() => "(Handed to the Principal.)",
                _ => "(The Principal could not take the message.)",
            };
            set_last_reply(&mut agent.messages, placeholder);
        }
        // Keep `[[PRINCIPAL]]` / `[[INTERRUPT]]` in Stage 1's own transcript so past handoffs
        // stay positive examples for the model (decision D114). `MarkerFilter` already kept them
        // off the stream, `turns.jsonl`, and `PulsePayload::Reply`, and `conversation_slice`
        // strips them before the Principal or a lookup reads the transcript.
        if fired.is_ok()
            && let Some(marker) = action.principal_marker()
        {
            append_marker(&mut agent.messages, marker);
        }
        self.keep(&agent.messages);
        self.bus.publish(
            PulseSource::module(CHAT_MODULE),
            Some(pulse.clone()),
            PulsePayload::Reply { text: reply.clone() },
        );
        let lookup = action == HandoffAction::Lookup;
        let input = self.decision_input(lookup || unaccepted(&fired));
        if lookup {
            self.live.promise_lookup();
            self.pending_lookup = Some(LookupRequest {
                parent_turn_id: turn_id.clone(),
                user_text: text.to_string(),
                attachments: attachments.clone(),
                opening: reply.clone(),
                focus: focus.clone(),
                pulse: pulse.clone(),
            });
        }
        let fired = match fired {
            Ok(signal) => {
                self.replied(reply.clone(), pulse.clone(), (signal.is_some(), lookup), turn_id.clone());
                signal.into_iter().collect()
            }
            Err(error) => {
                let _ = self.out.send(ModuleEvent::ChatFailed {
                    error: format!("Principal handoff failed: {error}"),
                    delegated: false,
                    trace_id: Some(turn_id.clone()),
                });
                Vec::new()
            }
        };
        self.log_turn(
            TurnRecord {
                trace_id: Some(turn_id.clone()),
                turn_id,
                origin: "userSay".into(),
                input,
                focus,
                user_text: Some(text.to_string()),
                user_attachments: attachments.to_vec(),
                recalled_memories: recalled,
                signals_fired: fired,
                reply_text: reply,
                ttft_ms,
                ..Default::default()
            },
            &added,
            &seen,
        );
    }

    /// The user aborted the first reply (decision D131): what it had begun is not kept in chat's
    /// history (a plain note stands in its place, so every provider still reads one reply for
    /// each message), interfaces take back what they showed of it, and the turn ends with no
    /// reply, lookup, or request handed up.
    #[allow(clippy::too_many_arguments)]
    fn answer_stopped(
        &mut self,
        agent: &mut Agent,
        (text, attachments): (&str, &[crate::attachments::UserAttachment]),
        pulse: &PulseId,
        shown: &Shown,
        (added, seen): (&[Message], &[AgentEvent]),
        recalled: Vec<String>,
        ttft_ms: u64,
    ) {
        drop_unfinished_turn(&mut agent.messages);
        if matches!(agent.messages.last(), Some(Message::User(_))) {
            let note = assistant_note(agent, "(The user stopped this reply before it was finished.)");
            agent.messages.push(note);
        }
        strip_tool_turns(&mut agent.messages);
        trim_history(&mut agent.messages, self.history);
        self.keep(&agent.messages);
        if shown.showed_text() {
            let _ = self.out.send(ModuleEvent::ChatCancelled);
        }
        self.settle(pulse.clone(), shown.turn_id.clone());
        self.log_turn(
            TurnRecord {
                trace_id: Some(shown.turn_id.clone()),
                turn_id: shown.turn_id.clone(),
                origin: "userSay".into(),
                focus: self.live.focus(),
                user_text: Some(text.to_string()),
                user_attachments: attachments.to_vec(),
                recalled_memories: recalled,
                input: self.decision_input(true),
                reply_text: "(stopped by the user)".into(),
                ttft_ms,
                ..Default::default()
            },
            added,
            seen,
        );
    }

    /// Only an addressed answer can leave a decision pending while a lookup or delivery is unfinished.
    fn decision_input(&self, pending: bool) -> Option<UserInput> {
        self.live.reply_to().map(|id| UserInput { reply_to: Some(id), pending })
    }

    /// Hand the user's request to the Principal as a new activation of its own.
    fn signal(&self, trigger: Trigger, pulse: &PulseId) -> std::io::Result<SignalFired> {
        let target = self.live.reply_to();
        let activation = if let Some(id) = target.as_deref() {
            // Older hubs used random activation ids. Honor a recorded success from either format.
            if let Some((trace, receipt)) = super::turn_log(&self.paths).read(|log| log.decision_receipt(id))? {
                return if trigger.trace_id() == Some(trace.as_str()) {
                    Ok(receipt)
                } else {
                    Err(crate::principal::decision_answered())
                };
            }
            crate::principal::decision_activation_id(id)
        } else {
            crate::principal::new_activation_id()
        };
        let trigger = trigger.with_reply_to(target);
        let topic = trigger.topic();
        let urgency = match &trigger {
            Trigger::UserSignal { urgency, .. } => urgency.clone(),
            _ => "normal".into(),
        };
        self.principal.wake_caused(activation.clone(), trigger, Some(pulse.clone()))?;
        Ok(SignalFired { topic, urgency, activation_id: activation })
    }

    /// The lookup the first reply promised (decision D114): an agent of its own with every
    /// read side by side, told what chat already said, whose reply goes out as a second one and
    /// joins chat's history after the first. Its own steps never do. Ending with
    /// `[[PRINCIPAL]]`, it hands the request up with what it read.
    pub(super) async fn investigate(
        &mut self,
        chat: &mut Agent,
        lookup: &mut Agent,
        request: LookupRequest,
        cancel: CancellationToken,
    ) {
        let began = Instant::now();
        let conversation = conversation_slice(&chat.messages).unwrap_or_default();
        let status = self.runtime_status();
        let opening = self.base_prompt.book.render(
            "chat-lookup-opening",
            &[("conversation", conversation.as_str()), ("status", &status), ("opening", request.opening.trim())],
        );
        let shown = Shown::new(crate::flight::FlightOrigin::ChatLookup)
            // A lookup is of the trace its turn began.
            .of(None, Some(request.parent_turn_id.clone()));
        let scope = nypi_agent::RunScope { cancel, focus: request.focus.clone() };
        // The lookup is shown what the user attached as well (decision D141).
        let mut opening = Message::user_text(opening);
        self.attaching.onto(&mut opening, &request.attachments, request.focus.as_ref());
        let (mut added, seen) = self.run_turn(lookup, vec![opening], scope, &request.pulse, &shown).await;
        let stopped = self.live.finish();
        let ended = matches!(stopped, Some(Stop::Abort | Stop::Closed | Stop::Reset));
        if stopped == Some(Stop::Message) {
            // What had begun to show is not the answer: interfaces take it away (decision D101).
            if shown.showed_text() {
                let _ = self.out.send(ModuleEvent::ChatCancelled);
            }
            return;
        }
        let ttft_ms = shown.ttft_ms(began);
        // A lookup asks for no second one.
        let action = match strip_reply(&mut added) {
            HandoffAction::Lookup => HandoffAction::None,
            other => other,
        };
        let last = added.iter().rev().find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        });
        if ended || last.is_some_and(|a| a.stop_reason == StopReason::Aborted) {
            if shown.showed_text() {
                let _ = self.out.send(ModuleEvent::ChatCancelled);
            }
            self.settle(request.pulse.clone(), request.parent_turn_id.clone());
            return;
        }
        let record = |reply_text: String, signals_fired: Vec<SignalFired>, input: Option<UserInput>| TurnRecord {
            input,
            turn_id: shown.turn_id.clone(),
            origin: "chatLookup".into(),
            parent_turn_id: Some(request.parent_turn_id.clone()),
            // A lookup is of the trace its turn began.
            trace_id: Some(request.parent_turn_id.clone()),
            focus: request.focus.clone(),
            signals_fired,
            reply_text,
            ttft_ms,
            ..Default::default()
        };
        if let Some(failed) = last.filter(|a| a.stop_reason == StopReason::Error) {
            // The user was promised an answer (principle B6): the request goes up as it was said,
            // with what the lookup read before it failed.
            let error = failed.error_message.clone().unwrap_or_else(|| "unknown error".into());
            let conversation = conversation_slice(&chat.messages).unwrap_or_default();
            let trigger = Trigger::user_signal(
                &request.user_text,
                "normal",
                conversation,
                gathered(&seen),
                request.focus.clone(),
            )
            .with_attachments(request.attachments.clone());
            let fired = self.signal(trigger.with_trace(&request.parent_turn_id), &request.pulse);
            let input = self.decision_input(unaccepted(&fired));
            let (signals, error) = match fired {
                Ok(signal) => (vec![signal], error),
                Err(why) => (vec![], format!("{error}. Principal handoff failed: {why}")),
            };
            let delegated = !signals.is_empty();
            self.log_turn(record(format!("(the lookup failed: {error})"), signals, input), &added, &seen);
            let trace_id = Some(request.parent_turn_id.clone());
            let _ = self.out.send(ModuleEvent::ChatFailed { error, delegated, trace_id });
            return;
        }
        let reply = last.map(|a| a.text()).unwrap_or_default();
        let mut changed = false;
        // Joined to chat's history before the handoff, so the conversation the Principal is
        // handed has what the lookup found. Its reply pulse follows the handoff, as Stage 1's
        // does, so what the bus says of this turn is in the order it happened.
        if !reply.trim().is_empty() {
            append_to_last_reply(&mut chat.messages, reply.trim());
            changed = true;
        }
        let urgency = match action {
            HandoffAction::Principal { interrupt: true } => Some("interrupt"),
            HandoffAction::Principal { interrupt: false } => Some("normal"),
            _ => None,
        };
        let fired = if let Some(urgency) = urgency {
            let conversation = conversation_slice(&chat.messages).unwrap_or_default();
            let trigger =
                Trigger::user_signal(&request.user_text, urgency, conversation, gathered(&seen), request.focus.clone())
                    .with_attachments(request.attachments.clone());
            self.signal(trigger.with_trace(&request.parent_turn_id), &request.pulse).map(Some)
        } else {
            Ok(None)
        };
        let input = self.decision_input(unaccepted(&fired));
        // A lookup that said nothing but its marker still leaves a line of what came of it, as
        // Stage 1 does: chat's next turns read that the message did not go up.
        if reply.trim().is_empty() && urgency.is_some() && fired.is_err() {
            append_to_last_reply(&mut chat.messages, "(The Principal could not take the message.)");
            changed = true;
        }
        // The conversation teaches later turns only the handoffs the Principal accepted.
        if fired.is_ok()
            && let Some(marker) = action.principal_marker()
        {
            append_marker(&mut chat.messages, marker);
            changed = true;
        }
        if changed {
            self.keep(&chat.messages);
        }
        self.bus.publish(
            PulseSource::module(CHAT_MODULE),
            Some(request.pulse.clone()),
            PulsePayload::Reply { text: reply.clone() },
        );
        let fired = match fired {
            Ok(signal) => {
                self.replied(
                    reply.clone(),
                    request.pulse.clone(),
                    (signal.is_some(), false),
                    request.parent_turn_id.clone(),
                );
                signal.into_iter().collect()
            }
            Err(error) => {
                let _ = self.out.send(ModuleEvent::ChatFailed {
                    error: format!("Principal handoff failed: {error}"),
                    delegated: false,
                    trace_id: Some(request.parent_turn_id.clone()),
                });
                Vec::new()
            }
        };
        self.log_turn(record(reply, fired, input), &added, &seen);
    }

    /// Tell the user what the Principal asked (decision D84), in chat's own words. The reply
    /// streams as it is written once it is clearly not `SKIP` (decision D101); a `SKIP` shows
    /// nothing. A phrasing that fails, and a `SKIP` of what the user has to hear
    /// (`must_be_told`), is told in the Principal's words instead, as a reply like any other
    /// (decision D133), so it reaches whoever follows the conversation, or the outbox, once.
    pub(super) async fn convey(
        &mut self,
        agent: &mut Agent,
        waiting: &super::stimuli::Waiting,
        cancel: CancellationToken,
    ) -> Conveyed {
        let stimulus = &waiting.stimulus;
        // The queue entry survives restart, including a crash after the turn was recorded.
        let turn_id = format!("c-{}", waiting.id);
        let cause = self.bus.publish(
            PulseSource::module(crate::principal::PRINCIPAL_MODULE),
            None,
            PulsePayload::Delegated { delivery: Delivery::Prompt, text: stimulus.headline.clone() },
        );
        let readable = match super::turn_log(&self.paths).read(|log| log.recorded_stimulus(&turn_id)) {
            Ok(Some(super::log::RecordedStimulus::Quiet)) => return Conveyed::Quiet(cause),
            Ok(Some(super::log::RecordedStimulus::Tell(text))) => {
                let reply = self.scrubber.scrub(&text);
                let events = as_events(&assistant_note(agent, &reply));
                return self.tell_stimulus(stimulus, cause, reply, events, true);
            }
            Err(error) => {
                // Keep the pending entry. The user can still hear the Principal without a new model request.
                self.inspector.alert(crate::inspector::Alert::new(
                    crate::inspector::AlertLevel::Warning,
                    format!("Could not read the Chat turn log: {error}"),
                ));
                false
            }
            Ok(None) => true,
        };
        self.prepare(agent);
        let before = agent.messages.clone();
        let mut note = stimulus_message(&self.base_prompt.book, &self.base_prompt.agent_name, stimulus);
        attach_status(&mut note, self.runtime_status());
        let shown =
            Shown { turn_id, gate: Some(Arc::default()), ..Shown::new(crate::flight::FlightOrigin::PrincipalStimulus) }
                .of(Some(stimulus.activation.clone()), stimulus.trace_id.clone());
        let scope = nypi_agent::RunScope { cancel, focus: None };
        let (mut added, seen) = if readable {
            self.run_turn(agent, vec![note.clone()], scope, &cause, &shown).await
        } else {
            // A plain delivery uses the usual history, stream, and settlement paths.
            (Vec::new(), Vec::new())
        };
        // A marker means nothing here: what the Principal sent is the Principal's already.
        strip_reply(&mut added);
        strip_reply(&mut agent.messages);
        let stopped = self.live.stopped();
        // What had begun to show is not the reply: interfaces take it away (decision D101).
        let take_back = || {
            if shown.open() {
                let _ = self.out.send(ModuleEvent::ChatCancelled);
            }
        };
        if matches!(stopped, Some(Stop::Message | Stop::Reset | Stop::Closed)) {
            agent.messages = before;
            take_back();
            return if stopped == Some(Stop::Closed) { Conveyed::Left } else { Conveyed::Again };
        }
        let record = |reply_text: String, skipped: bool| TurnRecord {
            turn_id: shown.turn_id.clone(),
            origin: "principalStimulus".into(),
            trace_id: stimulus.trace_id.clone(),
            stimulus: Some(stimulus.clone()),
            reply_text,
            skipped,
            ..Default::default()
        };
        // The user aborted it (decision D131): nothing of it is kept or told, and it is not
        // phrased again; the Principal's record of what it asked stays in the turn log.
        if stopped == Some(Stop::Abort) || ended_aborted(&added) {
            agent.messages = before;
            take_back();
            self.log_turn(record("(stopped by the user)".into(), true), &added, &seen);
            return Conveyed::Quiet(cause);
        }
        let last = added.iter().rev().find_map(|message| match message {
            Message::Assistant(reply) => Some(reply),
            _ => None,
        });
        let failed = last.filter(|reply| reply.stop_reason == StopReason::Error);
        let error = failed.map(|reply| reply.error_message.clone().unwrap_or_else(|| "unknown error".into()));
        let reply = last.filter(|_| failed.is_none()).map(|reply| reply.text()).unwrap_or_default();
        let skip = reply.trim().trim_matches(|c: char| !c.is_alphanumeric()).eq_ignore_ascii_case("SKIP");
        let plainly = reply.trim().is_empty() || (skip && must_be_told(stimulus));
        // A phrasing that failed leaves nothing behind (decision D104): what the user is told
        // in its place is what chat remembers saying, so it knows what they answer to.
        let (reply, events) = if plainly {
            agent.messages = before;
            take_back();
            if let Some(error) = error {
                self.inspector.alert(crate::inspector::Alert::new(
                    crate::inspector::AlertLevel::Warning,
                    format!("The chat model failed ({error}); what it had to tell you is in the Principal's words"),
                ));
            }
            let text = self.scrubber.scrub(&stimulus_text(stimulus));
            let told = assistant_note(agent, &text);
            agent.messages.extend([note, told.clone()]);
            (text, as_events(&told))
        } else if skip || shown.open() {
            (reply, Vec::new())
        } else {
            // A short reply the gate held to the end (it might have been `SKIP`) goes out now.
            (reply, seen.clone())
        };
        strip_tool_turns(&mut agent.messages);
        trim_history(&mut agent.messages, self.history);
        self.keep(&agent.messages);
        let skipped = skip && !plainly;
        let recorded = readable && self.log_turn(record(reply.clone(), skipped), &added, &seen);
        if skipped {
            return Conveyed::Quiet(cause);
        }
        self.tell_stimulus(stimulus, cause, reply, events, recorded)
    }

    /// A recovered final reply follows the same live route as the original delivery.
    fn tell_stimulus(
        &self,
        stimulus: &Stimulus,
        cause: PulseId,
        reply: String,
        events: Vec<AgentEvent>,
        recorded: bool,
    ) -> Conveyed {
        for event in events {
            self.inspector.record_module_event(CHAT_MODULE, &event, Some(&cause));
            let _ = self.out.send(ModuleEvent::Chat { event, trace_id: stimulus.trace_id.clone() });
        }
        let pulse = self.bus.publish(
            PulseSource::module(CHAT_MODULE),
            Some(cause),
            PulsePayload::Reply { text: reply.clone() },
        );
        let trace_id = stimulus.trace_id.clone();
        let sent = self.live.told(stimulus.trace_id.as_deref(), |words| {
            let said = ModuleEvent::Replied {
                text: reply,
                pulse,
                signalled: false,
                lookup: false,
                stimulus: true,
                words,
                trace_id,
            };
            self.out.send(said).is_ok()
        });
        // Nobody takes what chat says any more: it was not told, and waits for the next start.
        if sent { Conveyed::Told { recorded } } else { Conveyed::Left }
    }

    /// The reply `text` to the user's own turn of `trace` is out: whether it handed something up,
    /// and whether a lookup follows.
    fn replied(&self, text: String, pulse: PulseId, (signalled, lookup): (bool, bool), trace: String) {
        self.live.with_words(Some(&trace), |words| {
            let trace_id = Some(trace.clone());
            let stimulus = false;
            let replied = ModuleEvent::Replied { text, pulse, signalled, lookup, stimulus, words, trace_id };
            let _ = self.out.send(replied);
        });
    }

    /// The user's turn of `trace` ended with nothing said, and nothing more is to come of it: it
    /// is settled all the same, so what follows it (`nypi send`, Telegram) does not wait for a
    /// reply that never comes (decision D133).
    pub(super) fn settle(&self, pulse: PulseId, trace: String) {
        self.replied(String::new(), pulse, (false, false), trace);
    }

    /// Append a turn's record to `chat/turns.jsonl`, its steps read from `seen`, scrubbed.
    fn log_turn(&self, mut record: TurnRecord, added: &[Message], seen: &[AgentEvent]) -> bool {
        if record.origin == "userSay" {
            // Even an ordinary new user turn is distinguished from older, untargeted records.
            record.input.get_or_insert_with(UserInput::default);
        }
        if record.turn_id.is_empty() {
            record.turn_id = new_turn_id();
        }
        record.at = chrono::Utc::now().to_rfc3339();
        record.take_steps(added, seen);
        if let Err(error) = super::log::append(&self.paths, &self.scrubber, &record) {
            self.inspector.alert(crate::inspector::Alert::new(
                crate::inspector::AlertLevel::Warning,
                format!("Could not record the Chat turn: {error}"),
            ));
            return false;
        }
        true
    }
}

/// An I/O or transport failure leaves the submitted answer unaccepted. A competing
/// answer already acknowledged by the Principal settles the question across restarts.
fn unaccepted<T>(result: &std::io::Result<T>) -> bool {
    result.as_ref().is_err_and(|err| !err.get_ref().is_some_and(|e| e.is::<crate::principal::DecisionAnswered>()))
}

/// Whether a turn's run ended stopped: its last reply was aborted.
fn ended_aborted(added: &[Message]) -> bool {
    added
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::Assistant(reply) => Some(reply.stop_reason == StopReason::Aborted),
            _ => None,
        })
        .unwrap_or(false)
}

/// A plain reply of chat's own, standing where a reply that failed or was stopped would be.
fn assistant_note(agent: &Agent, text: &str) -> Message {
    let model = &agent.config.model;
    let mut note = nypi_ai::AssistantMessage::empty(model.api.as_str(), &model.provider, &model.id);
    note.content = vec![ContentBlock::text(text)];
    note.stop_reason = StopReason::Stop;
    note.timestamp = nypi_ai::now_ms();
    Message::Assistant(note)
}

/// The events of a reply made whole rather than streamed, as a run of the model's would send them.
fn as_events(message: &Message) -> Vec<AgentEvent> {
    let Message::Assistant(reply) = message else { return Vec::new() };
    let delta = nypi_ai::StreamEvent::TextDelta { index: 0, delta: reply.text() };
    vec![
        AgentEvent::AgentStart,
        AgentEvent::TurnStart,
        AgentEvent::MessageStart { message: message.clone() },
        AgentEvent::MessageUpdate { event: delta },
        AgentEvent::MessageEnd { message: message.clone() },
        AgentEvent::TurnEnd { message: reply.clone(), tool_results: Vec::new() },
        AgentEvent::AgentEnd { new_messages: vec![message.clone()] },
    ]
}

/// Approvals and alerts the status shows, at most.
const STATUS_APPROVALS: usize = 5;
const STATUS_ALERTS: usize = 3;

impl Module {
    /// Write chat's history for the session it is of; a failure is recorded, not raised. That
    /// session is chat's own, changed only with the history (`ChatInput::Reset`): the worker's may
    /// already be the next one while chat still says the last of this one (decision D134).
    fn keep(&self, messages: &[Message]) {
        if let Err(error) = write_history(&self.history_dir, &self.session, messages, &self.scrubber) {
            self.inspector.record(CHAT_MODULE, json!({ "historyNotKept": error.to_string() }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stimulus's reply is held only while it could still be `SKIP` (decision D101).
    #[test]
    fn a_reply_is_held_only_while_it_may_be_skip() {
        for held in ["", "  ", "\n", "S", "sk", "SKI", "SKIP", "SKIP.", " (skip)"] {
            assert!(may_be_skip(held), "{held:?}");
        }
        for shown in ["T", "The", "Sure", "Skipping the", "SKIP but", "skip it now", "Hi", "SKIPPED"] {
            assert!(!may_be_skip(shown), "{shown:?}");
        }
    }
}
