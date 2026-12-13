//! The approval reviewer (decision D109): a model that answers an approval request before the
//! user is asked. It sits between the guard, which refuses what never runs, and the user, who
//! decides the rest. What it judges plainly safe and plainly part of the task runs with a record
//! in the audit log; everything else (a risky action, an unclear one, and any failure of the
//! reviewer itself: an error, a timeout, a reply that is not the JSON asked for) goes to the
//! user with its reason attached. It never refuses on its own, so it can only save the user a
//! question, never take one from them.
//!
//! Its prompts are in the prompt book (`guardian-system`, `guardian-policy`, `guardian-review`),
//! and its model and thinking level are read from the settings at every request (decision
//! D106), so a change applies to the next request. What it is shown goes through the secret
//! scrubber first.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nypi_ai::{Model, ModelRegistry, StreamFn, ThinkingLevel};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::config::Paths;
use crate::live_settings::{LiveSettings, Resolution, SlotId};

/// `approval.guardian`. `model` and `thinking` follow the settings files as they change; the
/// rest are safety settings, read from the user's settings once (decision D109).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GuardianSettings {
    pub enabled: bool,
    /// The model it runs on; without one, the Planning model, else the Work model.
    pub model: Option<String>,
    pub thinking: Option<String>,
    /// The highest risk it may let run unasked: `low` or `medium`.
    pub max_auto_approve_risk: Risk,
    /// How long it may take before the request goes to the user.
    pub timeout_seconds: u64,
}

impl Default for GuardianSettings {
    fn default() -> Self {
        GuardianSettings {
            enabled: true,
            model: None,
            thinking: None,
            max_auto_approve_risk: Risk::Low,
            timeout_seconds: 20,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    #[default]
    Low,
    Medium,
    High,
    Critical,
}

impl Risk {
    fn parse(text: &str) -> Option<Risk> {
        match text.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Risk::Low),
            "medium" => Some(Risk::Medium),
            "high" => Some(Risk::High),
            "critical" => Some(Risk::Critical),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Risk::Low => "low",
            Risk::Medium => "medium",
            Risk::High => "high",
            Risk::Critical => "critical",
        }
    }
}

/// Who asks: one of NyPi's own workers, or an ACP agent (agy by default) working a task.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ApprovalOrigin {
    Nypi,
    /// A local ACP session acting for a particular Principal activation.
    Principal {
        /// The remaining route at the start of this activation explicitly admitted native.
        #[serde(skip)]
        native_admitted: bool,
        agent: String,
        activation: String,
        session: String,
    },
    /// An ACP agent, and the device it runs on when that is not the hub's (decision D110).
    Acp {
        /// The remaining route at the start of this worker session explicitly admitted native.
        #[serde(skip)]
        native_admitted: bool,
        agent: String,
        task_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        device: Option<String>,
    },
}

impl ApprovalOrigin {
    /// A paid reviewer needs native after this harness in both the admitted and current route.
    /// NyPi's own work already runs on the configured provider.
    fn permits_reviewer(&self, settings: &crate::config::Settings) -> bool {
        use crate::config::WorkerRunner;
        match self {
            Self::Nypi => true,
            Self::Principal { native_admitted: true, agent, .. } => {
                let order = settings.principal.order(&settings.tasks);
                let runner = WorkerRunner::Acp(agent.clone());
                order
                    .iter()
                    .position(|item| item == &runner)
                    .is_some_and(|at| order[at + 1..].contains(&WorkerRunner::Native))
            }
            Self::Acp { native_admitted: true, agent, .. } => settings
                .tasks
                .order(&WorkerRunner::Acp(agent.clone()))
                .is_ok_and(|order| order.contains(&WorkerRunner::Native)),
            _ => false,
        }
    }

    /// The tag shown with the question, wherever it is asked: `[nypi]`, `[agy]`, `[agy@vps]`.
    pub fn tag(&self) -> String {
        match self {
            ApprovalOrigin::Nypi => "[nypi]".into(),
            ApprovalOrigin::Principal { agent, .. } => format!("[Principal/{agent}]"),
            ApprovalOrigin::Acp { agent, device: Some(device), .. } => format!("[{agent}@{device}]"),
            ApprovalOrigin::Acp { agent, .. } => format!("[{agent}]"),
        }
    }
}

/// An approval request from outside NyPi's own tool loop: an ACP agent's
/// `session/request_permission` (decision D109). The same reviewer and the same question to the
/// user follow as for NyPi's own calls.
#[derive(Clone, Debug)]
pub struct ExternalApprovalRequest {
    pub origin: ApprovalOrigin,
    pub call_id: String,
    /// The tool as the asking agent names it.
    pub tool: String,
    /// The ACP kind of the action (`execute`, `edit`, `delete`, `move`, `read`, `search`, `fetch`).
    pub kind: Option<String>,
    pub summary: String,
    pub arguments: serde_json::Value,
    pub locations: Vec<String>,
    /// Why it is asked: the asking agent's own rule, as NyPi words it.
    pub policy_reason: String,
    pub cwd: PathBuf,
    /// Where the action is carried out when that is not the runtime's own folder: another
    /// device (decision D110), judged against that device's home and folder, or another folder
    /// here, judged against that folder.
    pub target: Option<crate::place::CallTarget>,
}

/// What the reviewer was shown of one request.
#[derive(Clone, Debug)]
pub struct ReviewInput<'a> {
    pub origin: &'a ApprovalOrigin,
    pub tool: &'a str,
    pub kind: &'a str,
    pub cwd: &'a str,
    pub summary: &'a str,
    pub arguments: &'a serde_json::Value,
    pub locations: &'a [String],
    pub policy_reason: &'a str,
    pub task_context: &'a str,
    pub recent_steps: &'a [String],
}

/// How a review came out.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Runs without asking the user.
    Allowed { risk: Risk, reason: String },
    /// Goes to the user, with this reason.
    Escalated { risk: Option<Risk>, reason: String },
}

/// A review and what it cost.
#[derive(Clone, Debug)]
pub struct Reviewed {
    pub verdict: Verdict,
    pub model: String,
    pub duration_ms: u64,
}

/// What the reviewer must answer.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    decision: String,
    risk: String,
    reason: String,
}

/// The reviewer's reply judged strictly (decision D109): only a JSON object with a known
/// decision and risk and a reason counts, and only `allow` at or under `max` lets the call run.
/// An outer Markdown code fence is the one thing tolerated around it.
pub fn judge(reply: &str, max: Risk) -> Verdict {
    let text = unfence(reply.trim());
    let Ok(parsed) = serde_json::from_str::<Reply>(text) else {
        return Verdict::Escalated {
            risk: None,
            reason: "the approval reviewer did not answer in the form asked".into(),
        };
    };
    let reason = parsed.reason.trim().to_string();
    let Some(risk) = Risk::parse(&parsed.risk) else {
        return Verdict::Escalated { risk: None, reason: "the approval reviewer named no known risk".into() };
    };
    // Never above medium, whatever the settings say: high and critical are the user's to judge.
    let max = max.min(Risk::Medium);
    match parsed.decision.trim().to_ascii_lowercase().as_str() {
        "allow" if risk <= max && !reason.is_empty() => Verdict::Allowed { risk, reason },
        "allow" if reason.is_empty() => {
            Verdict::Escalated { risk: Some(risk), reason: "the approval reviewer gave no reason".into() }
        }
        "allow" | "escalate" => Verdict::Escalated {
            risk: Some(risk),
            reason: if reason.is_empty() {
                format!("the approval reviewer judged it {} risk", risk.as_str())
            } else {
                reason
            },
        },
        _ => Verdict::Escalated { risk: Some(risk), reason: "the approval reviewer gave no known decision".into() },
    }
}

fn unfence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else { return text };
    let Some(body) = rest.strip_suffix("```") else { return text };
    // The fence's language word (`json`), if any, ends at the first line break.
    match body.split_once('\n') {
        Some((first, after)) if !first.trim_start().starts_with('{') => after.trim(),
        _ => body.trim(),
    }
}

/// The reviewer of one runtime: what it needs to make its call, read again at every request.
pub struct Guardian {
    settings: GuardianSettings,
    registry: ModelRegistry,
    stream_fn: StreamFn,
    paths: Paths,
    live: Arc<LiveSettings>,
    /// The model it runs on when no setting names one down its chain (`SlotId::Guardian`): the
    /// runtime's own, which no setting chose, and its key.
    fallback: Model,
    fallback_key: Option<String>,
    retry: nypi_ai::retry::RetryPolicy,
    scrubber: Arc<nypi_vault::secrets::LiveScrubber>,
}

/// Where a reviewer's model comes from, for `Guardian::new`.
pub struct GuardianSetup {
    pub settings: GuardianSettings,
    pub registry: ModelRegistry,
    pub stream_fn: StreamFn,
    pub paths: Paths,
    pub live: Arc<LiveSettings>,
    pub fallback: Model,
    pub fallback_key: Option<String>,
    pub retry: nypi_ai::retry::RetryPolicy,
}

impl Guardian {
    pub fn new(setup: GuardianSetup) -> Guardian {
        let scrubber = crate::shared::live_scrubber(&setup.paths.home);
        Guardian {
            settings: setup.settings,
            registry: setup.registry,
            stream_fn: setup.stream_fn,
            paths: setup.paths,
            live: setup.live,
            fallback: setup.fallback,
            fallback_key: setup.fallback_key,
            retry: setup.retry,
            scrubber,
        }
    }

    pub fn enabled(&self) -> bool {
        self.settings.enabled
    }

    pub fn settings(&self) -> &GuardianSettings {
        &self.settings
    }

    /// Review one request. None when the reviewer is not consulted: it is turned off, or the
    /// runtime runs on a scripted test model and no model is named for the reviewer (its reply
    /// would take a scripted turn meant for the work).
    pub async fn review(&self, input: &ReviewInput<'_>) -> Option<Reviewed> {
        self.review_with_meter(input, None).await
    }

    /// An Inspector-initiated review records each completed provider attempt through its own trail.
    pub(crate) async fn review_with_meter(
        &self,
        input: &ReviewInput<'_>,
        meter: Option<crate::inspector::ServiceMeter<'_>>,
    ) -> Option<Reviewed> {
        if !self.settings.enabled {
            return None;
        }
        // Reviewing a harness's native or Fabric action would itself call the paid API.
        // Without that plane's permission the Inspector passes the question to the user.
        let settings = self.live.settings();
        if !input.origin.permits_reviewer(&settings) {
            return None;
        }
        let started = Instant::now();
        // Its own model, else the Planning model, else the Work model, as the settings say now
        // (decision D126); the runtime's own model when no setting names one.
        let (model, key, thinking) = match self.live.resolve(SlotId::Guardian, &self.registry) {
            Resolution::Model { by, model, thinking } => {
                // A scripted test model with no reviewer named: its reply would take a turn
                // scripted for the work.
                if by != SlotId::Guardian && model.api == nypi_ai::Api::Faux {
                    return None;
                }
                let key = nypi_ai::auth::resolve_model_key(&model, &self.paths.auth());
                (*model, key, thinking)
            }
            Resolution::Unknown { reference, .. } => {
                return Some(Reviewed {
                    verdict: Verdict::Escalated {
                        risk: None,
                        reason: format!("the approval reviewer's model {reference} is not one NyPi knows"),
                    },
                    model: reference,
                    duration_ms: 0,
                });
            }
            Resolution::Unnamed if self.fallback.api == nypi_ai::Api::Faux => return None,
            Resolution::Unnamed => (self.fallback.clone(), self.fallback_key.clone(), None),
        };
        let thinking = thinking.unwrap_or(ThinkingLevel::Off);
        let book = crate::prompt_book::PromptBook::new(&self.paths);
        let system = format!("{}\n\n{}", book.get("guardian-system").trim_end(), book.get("guardian-policy").trim());
        let prompt = self.render(&book, input);
        let limit = Duration::from_secs(self.settings.timeout_seconds.max(1));
        let cancel = CancellationToken::new();
        // An earlier provider failure did not authorize another submission after revocation.
        let permitted = || input.origin.permits_reviewer(&self.live.settings());
        let request = crate::oneshot::ModelCall::with_meter(&self.stream_fn, meter).while_permitted(&permitted);
        let call =
            crate::oneshot::complete(&model, request, key, &system, prompt, thinking, &self.retry, cancel.clone());
        let verdict = match tokio::time::timeout(limit, call).await {
            Ok(Ok(reply)) => judge(&reply, self.settings.max_auto_approve_risk),
            Ok(Err(error)) => Verdict::Escalated {
                risk: None,
                reason: format!(
                    "the approval reviewer could not answer ({})",
                    self.scrubber.scrub(&format!("{error:#}"))
                ),
            },
            Err(_) => {
                cancel.cancel();
                Verdict::Escalated {
                    risk: None,
                    reason: format!("the approval reviewer did not answer within {} s", limit.as_secs()),
                }
            }
        };
        Some(Reviewed { verdict, model: model.reference(), duration_ms: started.elapsed().as_millis() as u64 })
    }

    fn render(&self, book: &crate::prompt_book::PromptBook, input: &ReviewInput<'_>) -> String {
        let scrub = |text: &str| self.scrubber.scrub(text);
        let arguments = serde_json::to_string_pretty(input.arguments).unwrap_or_default();
        let arguments: String = arguments.chars().take(6000).collect();
        let locations = if input.locations.is_empty() { "(none)".to_string() } else { input.locations.join(", ") };
        let steps = if input.recent_steps.is_empty() {
            "(none yet)".to_string()
        } else {
            input.recent_steps.iter().map(|step| format!("- {step}")).collect::<Vec<_>>().join("\n")
        };
        let task = if input.task_context.trim().is_empty() { "(not given)" } else { input.task_context };
        let origin = match input.origin {
            ApprovalOrigin::Nypi => "one of NyPi's own workers".to_string(),
            ApprovalOrigin::Principal { agent, activation, session, .. } => {
                format!("the Principal on {agent}, activation {activation}, session {session}")
            }
            ApprovalOrigin::Acp { agent, task_id, device: None, .. } => {
                format!("the coding agent {agent}, working task {task_id}")
            }
            ApprovalOrigin::Acp { agent, task_id, device: Some(device), .. } => {
                format!("the coding agent {agent} on the device {device}, working task {task_id}")
            }
        };
        book.render(
            "guardian-review",
            &[
                ("origin", &origin),
                ("tool", &scrub(input.tool)),
                ("kind", &scrub(if input.kind.is_empty() { "unknown" } else { input.kind })),
                ("cwd", &scrub(input.cwd)),
                ("summary", &scrub(input.summary)),
                ("locations", &scrub(&locations)),
                ("policy_reason", &scrub(input.policy_reason)),
                ("arguments", &scrub(&arguments)),
                ("task_context", &scrub(task)),
                ("recent_steps", &scrub(&steps)),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_clean_low_allow_with_a_reason_runs_unasked() {
        let allow = r#"{"decision":"allow","risk":"low","reason":"Runs the project's tests."}"#;
        assert_eq!(
            judge(allow, Risk::Low),
            Verdict::Allowed { risk: Risk::Low, reason: "Runs the project's tests.".into() }
        );
        let fenced = format!("```json\n{allow}\n```");
        assert!(matches!(judge(&fenced, Risk::Low), Verdict::Allowed { .. }), "an outer fence is tolerated");

        let medium = r#"{"decision":"allow","risk":"medium","reason":"Installs a dependency."}"#;
        assert!(matches!(judge(medium, Risk::Low), Verdict::Escalated { risk: Some(Risk::Medium), .. }));
        assert!(matches!(judge(medium, Risk::Medium), Verdict::Allowed { .. }));
        let high = r#"{"decision":"allow","risk":"high","reason":"Force-pushes main."}"#;
        assert!(
            matches!(judge(high, Risk::Critical), Verdict::Escalated { .. }),
            "no setting lets high risk run unasked"
        );

        for broken in [
            "",
            "allow",
            "Sure! {\"decision\":\"allow\",\"risk\":\"low\",\"reason\":\"x\"}",
            r#"{"decision":"allow","risk":"low"}"#,
            r#"{"decision":"allow","risk":"low","reason":"   "}"#,
            r#"{"decision":"allow","risk":"tiny","reason":"x"}"#,
            r#"{"decision":"approve","risk":"low","reason":"x"}"#,
            r#"{"decision":"allow","risk":"low","reason":"x","override":true}"#,
        ] {
            assert!(matches!(judge(broken, Risk::Medium), Verdict::Escalated { .. }), "fails closed on {broken:?}");
        }
        let escalate = r#"{"decision":"escalate","risk":"high","reason":"Deletes files outside the task."}"#;
        assert_eq!(
            judge(escalate, Risk::Medium),
            Verdict::Escalated { risk: Some(Risk::High), reason: "Deletes files outside the task.".into() }
        );
    }
}
