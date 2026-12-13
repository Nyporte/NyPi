//! The Principal takes a snapshot of its executor order for each activation. Independent
//! harness outages cool down independently. Suspended sessions retain their activation's order.

use std::collections::{HashMap, HashSet};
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
    /// Consecutive failures are counted independently for each harness.
    outages: HashMap<String, Outage>,
}

struct Outage {
    count: u32,
    at: Instant,
    why: String,
}

impl Standing {
    /// Exponential cooldown is per executor. The final route is always eligible.
    fn pause_left(&self, agent: &str, base: Duration, now: Instant) -> Option<Duration> {
        let outage = self.outages.get(agent)?;
        let doubled = base.saturating_mul(1 << outage.count.saturating_sub(1).min(16));
        let delay = doubled.min(LONGEST_PAUSE.max(base));
        delay.checked_sub(now.saturating_duration_since(outage.at)).filter(|left| !left.is_zero())
    }

    /// Record a failure and return the consecutive count used in the audit entry.
    fn failed(&mut self, agent: &str, why: String, now: Instant) -> u32 {
        let count = self.outages.get(agent).map_or(1, |old| old.count.saturating_add(1));
        self.outages.insert(agent.into(), Outage { count, at: now, why });
        count
    }

    /// Report the last active model with the most recent unresolved outage.
    pub(super) fn runs_on(&self) -> Option<String> {
        if self.on.is_empty() {
            return None;
        }
        Some(match self.outages.iter().max_by_key(|(_, outage)| outage.at) {
            Some((agent, outage)) => format!(
                "{} ({agent} failed {} time(s) in a row: {})",
                self.on,
                outage.count,
                one_line(&outage.why, 160)
            ),
            None => self.on.clone(),
        })
    }

    /// A success ends only this harness's outage.
    fn worked(&mut self, agent: &str) -> bool {
        self.outages.remove(agent).is_some()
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
    let Some(outage) = standing.outages.get(&agent) else {
        return format!("{agent}, no failure since its last success ({on})");
    };
    let left = standing.pause_left(&agent, base, Instant::now()).filter(|_| principal.order(&settings.tasks).len() > 1);
    let next = match left {
        Some(left) => format!(
            "in cooldown: the next configured executor takes activations over, and {agent} is tried again in {} s",
            left.as_secs().max(1)
        ),
        None => format!("{agent} is tried again at the next activation"),
    };
    format!("{agent} failed {} time(s) in a row ({}); {next} ({on})", outage.count, outage.why)
}

/// What an activation runs on.
pub(super) enum Engine {
    Native,
    Acp(Box<Acp>),
}

pub(super) struct Acp {
    pub(super) plan: Plan,
    /// At least one later executor can take over an eligible failure.
    pub(super) fallback: bool,
}

impl Runner {
    /// Snapshot every candidate at admission. A suspended activation keeps the remaining list,
    /// including its current session, even if the settings page has since changed.
    pub(super) fn engines(&mut self, activation: &Activation, agent: &Agent) -> std::collections::VecDeque<Engine> {
        use crate::config::WorkerRunner;
        let Some(live) = &self.parts.live else { return Default::default() };
        let settings = live.settings().settings();
        let principal = &settings.principal;
        let order = principal.order(&settings.tasks);
        let source = self.parts.acp.as_ref();
        let thinking =
            live.settings().thinking_of(crate::live_settings::SlotId::Principal).unwrap_or(ThinkingLevel::High);
        let base = Duration::from_secs(principal.fallback_cooldown_seconds);
        let mut engines = std::collections::VecDeque::new();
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
        for (index, runner) in order.iter().enumerate() {
            let WorkerRunner::Acp(name) = runner else {
                engines.push_back(Engine::Native);
                continue;
            };
            let fallback = index + 1 < order.len();
            let observation = live.settings().outages.observation(None, name);
            if source.is_none() || observation.as_ref().is_some_and(|o| o.cooling(principal.fallback_cooldown_seconds))
            {
                continue;
            }
            if fallback {
                let mut standing = self.standing.lock().unwrap();
                // A newer successful self-check can also retire this process's older backoff.
                if let Some(served) = observation.as_ref().and_then(|o| o.served_at())
                    && standing.outages.get(name).is_some_and(|outage| outage.at < served)
                {
                    standing.worked(name);
                }
                if standing.pause_left(name, base, Instant::now()).is_some() {
                    continue;
                }
            }
            // A warm program can outlive a user edit. Check eligibility before reusing it,
            // just as a cold launch checks its profile on the hub device.
            let Some(profile) = settings.tasks.acp_agent(name).filter(|profile| profile.enabled) else { continue };
            let plan = Plan {
                native_admitted: order[index + 1..].contains(&WorkerRunner::Native),
                cwd: cwd.clone(),
                inspector: self.parts.inspector.clone(),
                logs: self.logs.clone(),
                activation: activation.id.clone(),
                agent: name.clone(),
                startup: Duration::from_secs(profile.startup_timeout_seconds.max(1)),
                transport: if source.is_some_and(|source| source.given) {
                    nypi_node::proto::FabricTransport::Http
                } else {
                    profile.mcp_transport
                },
                wants: crate::acp_worker::SessionWants::for_principal(name, &settings, thinking),
                tools: agent.config.tools.iter().map(|tool| tool.definition()).collect(),
            };
            engines.push_back(Engine::Acp(Box::new(Acp { plan, fallback })));
        }
        if matches!(engines.front(), Some(Engine::Native))
            && let Some(warm) = &mut self.warm
        {
            warm.let_go();
        }
        engines
    }

    /// A fallback starts a new executor. Preserve this activation's admitted order and skip
    /// candidates that the user removed while an earlier executor was running or opening.
    pub(super) fn advance_executor(&self, engines: &mut std::collections::VecDeque<Engine>) {
        use crate::config::WorkerRunner;
        engines.pop_front();
        let Some(live) = &self.parts.live else { return };
        let settings = live.settings().settings();
        let allowed = settings.principal.order(&settings.tasks);
        while let Some(next) = engines.front() {
            let eligible = match next {
                Engine::Native => allowed.contains(&WorkerRunner::Native),
                Engine::Acp(acp) => {
                    let name = &acp.plan.agent;
                    allowed.contains(&WorkerRunner::Acp(name.clone()))
                        && settings.tasks.acp_agent(name).is_some_and(|profile| profile.enabled)
                }
            };
            if eligible {
                break;
            }
            engines.pop_front();
        }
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
    pub(super) fn account_state(
        &self,
        agent: &str,
        why: Option<nypi_node::proto::HarnessUnavailable>,
        next: Option<&Engine>,
    ) {
        if let Some(live) = &self.parts.live {
            live.settings().outages.observe(
                None,
                agent,
                why,
                next.map(|engine| match engine {
                    Engine::Native => "native",
                    Engine::Acp(acp) => acp.plan.agent.as_str(),
                }),
                &self.parts.inspector,
            );
        }
    }

    pub(super) fn agent_worked(&mut self, agent: &str) {
        if self.standing.lock().unwrap().worked(agent) {
            self.note(json!({ "acpRecovered": { "agent": agent } }));
            if !self.parts.live.as_ref().is_some_and(|live| live.settings().outages.reported(None, agent)) {
                self.say(AlertLevel::Notice, format!("The Principal runs on {agent} again."));
            }
        }
    }

    /// Record this activation's failure. New activations observe the cooldown; sessions that
    /// were suspended in the same live process keep their own turn histories.
    pub(super) fn agent_failed(&mut self, acp: &Acp, activation: &Activation, why: &str) {
        let agent = &acp.plan.agent;
        let why = one_line(&self.logs.scrubber.scrub(why), WHY_CHARS);
        // Session failures leave the other activations on their own sessions. Open checks transport liveness.
        let (mut failures, mut first) = (0, false);
        if acp.fallback {
            let mut standing = self.standing.lock().unwrap();
            failures = standing.failed(agent, why.clone(), Instant::now());
            first = failures == 1;
        }
        self.note(json!({ "acpFailed": {
            "agent": agent, "activation": activation.id, "traceId": activation.trace_id, "error": why,
            "fallback": acp.fallback, "failures": failures,
        }}));
        if first && !self.parts.live.as_ref().is_some_and(|live| live.settings().outages.reported(None, agent)) {
            self.say(
                AlertLevel::Warning,
                format!("The Principal will try the next configured executor: {agent} failed ({why})."),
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
        assert_eq!(standing.failed("agy", "quota".into(), now), 1, "the first of an outage");
        assert_eq!(standing.pause_left("agy", BASE, now), Some(BASE));
        assert!(standing.pause_left("agy", BASE, now + BASE).is_none(), "tried again once it is over");
        assert!(standing.pause_left("other", BASE, now).is_none(), "another agent has not failed");
        assert_eq!(standing.failed("other", "signed out".into(), now), 1);
        assert_eq!(standing.failed("agy", "quota".into(), now), 2);
        assert_eq!(standing.pause_left("agy", BASE, now), Some(2 * BASE));
        for _ in 0..80 {
            standing.failed("agy", "quota".into(), now);
        }
        assert_eq!(standing.pause_left("agy", BASE, now), Some(LONGEST_PAUSE), "bounded");
        assert_eq!(standing.pause_left("agy", 2 * LONGEST_PAUSE, now), Some(2 * LONGEST_PAUSE), "the user's own");
        assert!(standing.pause_left("agy", Duration::ZERO, now).is_none(), "0 tries it every time");
        // Every u64 accepted by settings has an answer without overflowing an absolute Instant.
        let longest = Duration::from_secs(u64::MAX);
        assert_eq!(standing.pause_left("agy", longest, now), Some(longest));
        assert!(standing.worked("agy"));
        assert!(!standing.worked("agy") && standing.pause_left("agy", BASE, now).is_none());
        assert_eq!(standing.failed("agy", "quota".into(), now), 1);
        assert_eq!(standing.pause_left("agy", BASE, now), Some(BASE), "from the start again");
    }
}
