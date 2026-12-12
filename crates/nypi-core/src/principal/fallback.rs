//! What each activation runs on: the ACP agent the settings name (`principal.runner`), or NyPi's
//! own loop, and what happens when the agent fails. The choice is read from the settings at the
//! start of every activation. An agent that failed is left alone for a while (`Standing`), so an
//! outage costs one activation its wait and not every one; the first activation after that tries
//! it again. An activation the agent dropped goes on in NyPi's own loop: from the start before prompt dispatch,
//! otherwise from the transcript, so nothing is done twice. One that has moved
//! there stays there.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nypi_agent::{Agent, AgentHandle};
use nypi_ai::{Message, StopReason, ThinkingLevel};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::acp::{AcpSession, Plan, WarmAgent};
use super::runner::{Activation, Runner, Wake};
use super::{PRINCIPAL_MODULE, one_line};
use crate::acp::AcpConnector;
use crate::config::Settings;
use crate::inspector::{Alert, AlertLevel};

/// The longest an agent is left alone, unless the settings ask for longer at once.
const LONGEST_PAUSE: Duration = Duration::from_secs(60 * 60);
/// Why an agent failed, as it is shown.
const WHY_CHARS: usize = 300;

/// How the Principal reaches its ACP agent.
#[derive(Clone)]
pub struct AcpSource {
    pub connector: AcpConnector,
    /// The connection was given (the tests): a scripted model's Principal runs on it too. It never
    /// starts a real agent.
    pub given: bool,
}

/// How the agent has been doing, for the choice and for whoever looks.
#[derive(Default)]
pub(super) struct Standing {
    /// What the last activation ran on (`agy/<model>`, or NyPi's own `provider/id`).
    pub(super) on: String,
    agent: String,
    /// Failures in a row.
    failures: u32,
    failed: Option<(Instant, String)>,
}

impl Standing {
    /// How much longer `agent` is left alone, with a first pause of `base`.
    fn pause_left(&self, agent: &str, base: Duration, now: Instant) -> Option<Duration> {
        let (at, _) = self.failed.as_ref().filter(|_| self.agent == agent)?;
        let doubled = base.saturating_mul(1 << self.failures.saturating_sub(1).min(16));
        let until = *at + doubled.min(LONGEST_PAUSE.max(base));
        until.checked_duration_since(now).filter(|left| !left.is_zero())
    }

    /// `agent` failed. True when it was doing well before.
    fn failed(&mut self, agent: &str, why: String, now: Instant) -> bool {
        if self.agent != agent {
            (self.agent, self.failures) = (agent.to_string(), 0);
        }
        self.failures = self.failures.saturating_add(1);
        self.failed = Some((now, why));
        self.failures == 1
    }

    /// What the last activation ran on, with the agent's failures in a row when it has some
    /// (decision D144): `agy/<model>`, or `provider/model (agy failed 2 time(s) in a row: …)`
    /// when NyPi's own loop took over. None before the first activation.
    pub(super) fn runs_on(&self) -> Option<String> {
        if self.on.is_empty() {
            return None;
        }
        Some(match &self.failed {
            Some((_, why)) if self.failures > 0 => format!(
                "{} ({} failed {} time(s) in a row: {})",
                self.on,
                self.agent,
                self.failures,
                one_line(why, 160)
            ),
            _ => self.on.clone(),
        })
    }

    /// `agent` did its work. True when it had failed before.
    fn worked(&mut self, agent: &str) -> bool {
        let recovered = self.agent == agent && self.failures > 0;
        if recovered {
            (self.failures, self.failed) = (0, None);
        }
        recovered
    }
}

/// What the Principal runs on and how its agent is doing, in lines for `inspect_system`.
pub(super) fn describe(standing: &Mutex<Standing>, settings: &Settings) -> String {
    let principal = &settings.principal;
    let standing = standing.lock().unwrap();
    let on = if standing.on.is_empty() { "no activation yet".to_string() } else { format!("last on {}", standing.on) };
    let Some(agent) = principal.runner_for(&settings.tasks) else {
        return format!("NyPi's own loop ({on})");
    };
    let base = Duration::from_secs(principal.fallback_cooldown_seconds);
    let failed = standing.failed.as_ref().filter(|_| standing.agent == agent).map(|(_, why)| why);
    let Some(why) = failed else { return format!("{agent}, no failure since its last success ({on})") };
    let left = standing.pause_left(&agent, base, Instant::now()).filter(|_| principal.fallback_to_native);
    let next = match left {
        Some(left) => format!(
            "in cooldown: NyPi's own loop takes activations over, and {agent} is tried again in {} s",
            left.as_secs().max(1)
        ),
        None => format!("{agent} is tried again at the next activation"),
    };
    format!("{agent} failed {} time(s) in a row ({why}); {next} ({on})", standing.failures)
}

/// What an activation runs on.
pub(super) enum Engine {
    Native,
    Acp(Box<Acp>),
}

pub(super) struct Acp {
    pub(super) plan: Plan,
    /// NyPi's own loop takes over when the agent fails.
    pub(super) fallback: bool,
}

impl Runner {
    /// What `activation` runs on, as the settings say now. `agent` holds its transcript. An
    /// activation that goes to NyPi's own loop stays there, and lets its session go.
    pub(super) fn engine(&mut self, activation: &mut Activation, agent: &mut Agent) -> Engine {
        let settings = self.parts.live.as_ref().map(|live| live.settings().settings());
        let engine = settings.and_then(|settings| self.acp_engine(activation, agent, &settings));
        match engine {
            Some(acp) => Engine::Acp(Box::new(acp)),
            None => {
                self.go_native(activation, agent);
                Engine::Native
            }
        }
    }

    /// From here on `activation` is NyPi's own loop's: its transcript is made one that reads there.
    pub(super) fn go_native(&self, activation: &mut Activation, agent: &mut Agent) {
        activation.native = true;
        activation.acp = None;
        super::acp::readable_by_native(&mut agent.messages);
    }

    fn acp_engine(&mut self, activation: &Activation, agent: &Agent, settings: &Settings) -> Option<Acp> {
        let principal = &settings.principal;
        let named = principal.runner_for(&settings.tasks);
        let source = self.parts.acp.as_ref()?;
        let Some(name) = named else {
            // Turned off: the program does not stay behind.
            if let Some(warm) = self.warm.as_mut() {
                warm.let_go();
            }
            return None;
        };
        // A scripted test model never starts a real agent.
        if activation.native || (!source.given && agent.config.model.api == nypi_ai::Api::Faux) {
            return None;
        }
        match &activation.acp {
            Some(session) if session.agent() != name => return None,
            // Only a request nothing was done about yet can be given to a new session.
            None if !agent.messages.iter().all(|message| matches!(message, Message::User(_))) => return None,
            _ => {}
        }
        let base = Duration::from_secs(principal.fallback_cooldown_seconds);
        let fallback = principal.fallback_to_native;
        if activation.acp.is_none()
            && fallback
            && self.standing.lock().unwrap().pause_left(&name, base, Instant::now()).is_some()
        {
            return None;
        }
        let profile = settings.tasks.acp_agent(&name).cloned().unwrap_or_default();
        let thinking = self
            .parts
            .live
            .as_ref()
            .and_then(|live| live.settings().thinking_of(crate::live_settings::SlotId::Principal));
        // ACP runs on the hub machine. A remote folder can have the same spelling here.
        let cwd = activation
            .trigger
            .focus()
            .filter(|focus| self.parts.place.focus_is_local(focus))
            .map(|focus| std::path::PathBuf::from(focus.folder))
            .filter(|path| {
                path.is_absolute()
                    && path.is_dir()
                    && self.parts.inspector.refused_unasked_at(None, "edit", &json!({"path":path}), &[]).is_none()
            })
            .unwrap_or_else(|| self.parts.cwd.clone());
        let plan = Plan {
            cwd,
            inspector: self.parts.inspector.clone(),
            logs: self.logs.clone(),
            activation: activation.id.clone(),
            agent: name,
            startup: Duration::from_secs(profile.startup_timeout_seconds.max(1)),
            // A connection given in memory has no profile to say otherwise.
            transport: if source.given { nypi_node::proto::FabricTransport::Http } else { profile.mcp_transport },
            model: principal.acp_model.clone(),
            thinking: thinking.unwrap_or(ThinkingLevel::High),
            tools: agent.config.tools.iter().map(|tool| tool.definition()).collect(),
        };
        Some(Acp { plan, fallback })
    }

    /// Open `activation`'s session, taking wakes meanwhile. None when the user's signal suspended
    /// the activation instead.
    pub(super) async fn open_session(
        &mut self,
        plan: &Plan,
        activation: &Activation,
        waking: &mut mpsc::UnboundedReceiver<Wake>,
        open: &mut bool,
        suspended_by: &mut Option<String>,
        handle: &AgentHandle,
    ) -> Option<Result<AcpSession, String>> {
        let began = Instant::now();
        let Some(warm) = self.warm.as_mut() else { return Some(Err("no way to reach an agent".into())) };
        let mut opening = warm.open(plan.clone());
        let opened = loop {
            tokio::select! {
                biased;
                wake = waking.recv(), if *open => match wake {
                    Some(wake) => {
                        self.on_wake(activation, wake, suspended_by, handle);
                        if suspended_by.is_some() {
                            return None;
                        }
                    }
                    None => *open = false,
                },
                opened = &mut opening => break opened.unwrap_or_else(|_| Err("opening its session was given up".into())),
            }
        };
        if let Ok(session) = &opened {
            self.note(json!({ "acpSession": {
                "agent": plan.agent, "model": session.reference(), "activation": activation.id,
                "traceId": activation.trace_id, "openedMs": u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
                "retried": session.retried,
            }}));
            for unmet in &session.unmet {
                if self.unmet_said.insert(unmet.clone()) {
                    self.say(AlertLevel::Warning, unmet.clone());
                }
            }
        }
        Some(opened)
    }

    /// What a session is sent for `prompts`: the first time with the charter and how its tools are
    /// reached, and with what the activation was told before the session was opened.
    pub(super) fn wire(&self, session: &AcpSession, agent: &Agent, prompts: &[Message]) -> String {
        let said = |messages: &[Message]| {
            let texts = messages.iter().filter_map(|message| match message {
                Message::User(user) => Some(nypi_ai::text_of(&user.content)),
                _ => None,
            });
            texts.collect::<Vec<_>>().join("\n\n")
        };
        if !session.fresh {
            return said(prompts);
        }
        let request = [said(&agent.messages), said(prompts)];
        let request = request.iter().map(String::as_str).filter(|text| !text.is_empty()).collect::<Vec<_>>();
        crate::prompt_book::PromptBook::new(&self.parts.paths).render(
            "principal-acp-opening",
            &[
                ("charter", agent.config.system_prompt.as_str()),
                ("server", session.server()),
                ("request", &request.join("\n\n")),
            ],
        )
    }

    /// The agent did what it was asked: an outage is over.
    pub(super) fn agent_worked(&mut self, agent: &str) {
        if self.standing.lock().unwrap().worked(agent) {
            self.note(json!({ "acpRecovered": { "agent": agent } }));
            self.say(AlertLevel::Notice, format!("The Principal runs on {agent} again."));
        }
    }

    /// Record this activation's failure. New activations observe the cooldown; sessions that
    /// were suspended in the same live process keep their own turn histories.
    pub(super) fn agent_failed(&mut self, acp: &Acp, activation: &Activation, native: &str, why: &str) {
        let agent = &acp.plan.agent;
        let why = one_line(&self.logs.scrubber.scrub(why), WHY_CHARS);
        // Session failures leave the other activations on their own sessions. Open checks transport liveness.
        let (mut failures, mut first) = (0, false);
        if acp.fallback {
            let mut standing = self.standing.lock().unwrap();
            first = standing.failed(agent, why.clone(), Instant::now());
            failures = standing.failures;
        }
        self.note(json!({ "acpFailed": {
            "agent": agent, "activation": activation.id, "traceId": activation.trace_id, "error": why,
            "fallback": acp.fallback, "failures": failures,
        }}));
        if first {
            self.say(
                AlertLevel::Warning,
                format!("The Principal goes on with NyPi's own model ({native}) for now: {agent} failed ({why})."),
            );
        }
    }

    fn note(&self, mut record: Value) {
        self.logs.scrubber.scrub_value(&mut record);
        self.parts.inspector.record(PRINCIPAL_MODULE, record);
    }

    fn say(&self, level: AlertLevel, text: String) {
        self.parts.inspector.alert(Alert::new(level, self.logs.scrubber.scrub(&text)));
    }
}

/// The agent's connection held between activations, when there is one to reach it by.
pub(super) fn warm(source: Option<&AcpSource>, scrubber: &Arc<nypi_vault::secrets::LiveScrubber>) -> Option<WarmAgent> {
    source.map(|source| WarmAgent::new(source.connector.clone(), scrubber.clone()))
}

/// What was said of the settings an agent does not meet, once each.
pub(super) type Said = HashSet<String>;

/// Take off the end of a transcript the replies that did not finish, and those that say nothing:
/// what the activation is summed up by is what it did.
pub(super) fn drop_unfinished(messages: &mut Vec<Message>) {
    while let Some(Message::Assistant(reply)) = messages.last()
        && (matches!(reply.stop_reason, StopReason::Aborted | StopReason::Error)
            || (reply.tool_calls().is_empty() && reply.text().trim().is_empty()))
    {
        messages.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Duration = Duration::from_secs(300);

    /// What the Principal runs on is named as its status is read (decision D144), with its
    /// agent's failures when NyPi's own loop took over.
    #[test]
    fn the_status_names_what_the_last_activation_ran_on_and_the_agents_failures() {
        let mut standing = Standing::default();
        assert_eq!(standing.runs_on(), None, "no activation yet");
        standing.on = "agy/gemini-4-neon-xhigh".into();
        assert_eq!(standing.runs_on().as_deref(), Some("agy/gemini-4-neon-xhigh"));
        standing.failed("agy", "the agent did not start".into(), Instant::now());
        standing.on = "openai/gpt-x".into();
        assert_eq!(
            standing.runs_on().as_deref(),
            Some("openai/gpt-x (agy failed 1 time(s) in a row: the agent did not start)")
        );
        standing.worked("agy");
        standing.on = "agy/gemini-4-neon-xhigh".into();
        assert_eq!(standing.runs_on().as_deref(), Some("agy/gemini-4-neon-xhigh"));
        let status = super::super::PrincipalStatus { runs_on: standing.runs_on(), ..Default::default() };
        assert_eq!(status.describe(), "Idle.\nLast ran on: agy/gemini-4-neon-xhigh");
        let saved = serde_json::to_value(super::super::PrincipalStatus::default()).unwrap();
        assert!(saved.get("runsOn").is_none(), "the saved status keeps no carrier: {saved}");
    }

    #[test]
    fn an_agent_that_failed_is_left_alone_longer_each_time_and_reset_once_it_works() {
        let mut standing = Standing::default();
        let now = Instant::now();
        assert!(standing.pause_left("agy", BASE, now).is_none());
        assert!(standing.failed("agy", "quota".into(), now), "the first of an outage");
        assert_eq!(standing.pause_left("agy", BASE, now), Some(BASE));
        assert!(standing.pause_left("agy", BASE, now + BASE).is_none(), "tried again once it is over");
        assert!(standing.pause_left("other", BASE, now).is_none(), "another agent has not failed");
        assert!(!standing.failed("agy", "quota".into(), now));
        assert_eq!(standing.pause_left("agy", BASE, now), Some(2 * BASE));
        for _ in 0..80 {
            standing.failed("agy", "quota".into(), now);
        }
        assert_eq!(standing.pause_left("agy", BASE, now), Some(LONGEST_PAUSE), "bounded");
        assert_eq!(standing.pause_left("agy", 2 * LONGEST_PAUSE, now), Some(2 * LONGEST_PAUSE), "the user's own");
        assert!(standing.pause_left("agy", Duration::ZERO, now).is_none(), "0 tries it every time");
        assert!(standing.worked("agy"));
        assert!(!standing.worked("agy") && standing.pause_left("agy", BASE, now).is_none());
        assert!(standing.failed("agy", "quota".into(), now));
        assert_eq!(standing.pause_left("agy", BASE, now), Some(BASE), "from the start again");
    }
}
