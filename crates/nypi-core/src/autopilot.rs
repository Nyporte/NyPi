//! Continuous autonomous progression (Autopilot, decision D142): when enabled, once the
//! Principal's queue drains and no worker task is in flight, Autopilot waits a short cooldown
//! (`cooldownSecs`) and dispatches a low-priority (`P2`) activation to advance the next unblocked
//! goal milestone instead of waiting for DMN's long idle threshold.
//!
//! Safety and cost guardrails are enforced in code, not prompts:
//! - Off by default (`enabled: false`) so new installations and offline tests see zero regression.
//! - Zero-token skip when `goals.md` has no unfinished open goal.
//! - Strict P0/P1 preemption: any user signal or event immediately cancels a pending cooldown and
//!   resets counters (tasks spawned by Autopilot itself clear no-op streaks without bypassing the
//!   consecutive-pass cap).
//! - Circuit breaker on consecutive no-ops/errors (`maxConsecutiveNoops`), consecutive pass cap
//!   (`maxConsecutivePasses`), and a persisted local-day token cap (`maxTokensPerDay` in
//!   `dmn/passes.jsonl` under `PassKind::Autopilot`).
//! - Immediate hot-reload cancellation when `autopilot.enabled` turns off or settings/goals change.

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::config::Paths;
use crate::dmn::{PassKind, PassLog};
use crate::goals::GoalsFile;
use crate::principal::Trigger;

/// Maximum number of Autopilot activation IDs remembered for distinguishing Autopilot-spawned
/// task settlements from user/external task settlements.
const TRACKED_ACTIVATIONS: usize = 64;

/// Settings for continuous autonomous progression (`autopilot` in `~/.nypi/settings.json`).
/// User-only (`USER_ONLY_SETTINGS`): a project's `.nypi/settings.json` may never enable it,
/// raise its daily budget or pass limits, or shorten its cooldown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutopilotSettings {
    /// Master switch; off by default so existing installations and tests never run unasked loops.
    pub enabled: bool,
    /// Short cooldown in seconds after the Principal queue drains before firing the next P2 pass.
    pub cooldown_secs: u64,
    /// Maximum consecutive autonomous passes without intervening user/external events.
    pub max_consecutive_passes: u32,
    /// Consecutive no-op (`NOTHING` / no progress) or errored passes before tripping the breaker.
    pub max_consecutive_noops: u32,
    /// Hard daily token budget (local day) across all Autopilot passes.
    pub max_tokens_per_day: u64,
}

impl Default for AutopilotSettings {
    fn default() -> Self {
        AutopilotSettings {
            enabled: false,
            cooldown_secs: 60,
            max_consecutive_passes: 8,
            max_consecutive_noops: 2,
            max_tokens_per_day: 500_000,
        }
    }
}

/// Lightweight file fingerprint used to detect edits to `goals.md` that recover a tripped breaker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileFingerprint {
    modified: SystemTime,
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

/// Snapshot the metadata of `path`; `None` when the file does not exist or cannot be stated.
pub fn file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Some(FileFingerprint {
        modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        len: meta.len(),
        #[cfg(unix)]
        dev: meta.dev(),
        #[cfg(unix)]
        ino: meta.ino(),
    })
}

/// Returns `true` if `goals.md` contains at least one open (`!done`) goal.
/// Checked before creating an Autopilot activation so zero tokens are spent when no goal is open.
pub fn has_active_goals(paths: &Paths) -> bool {
    GoalsFile::new(paths.goals()).goals().into_iter().any(|goal| !goal.done)
}

/// Why Autopilot did not schedule or fire a pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutopilotStop {
    Disabled,
    NoActiveGoals,
    Busy,
    DailyTokenBudget { used: u64, limit: u64 },
    MaxConsecutivePasses { passes: u32, limit: u32 },
    CircuitBreakerNoops { noops: u32, limit: u32 },
}

impl AutopilotStop {
    /// Machine-readable reason tag for audit logs.
    pub fn code(&self) -> &'static str {
        match self {
            AutopilotStop::Disabled => "disabled",
            AutopilotStop::NoActiveGoals => "no_active_goals",
            AutopilotStop::Busy => "busy",
            AutopilotStop::DailyTokenBudget { .. } => "daily_token_budget",
            AutopilotStop::MaxConsecutivePasses { .. } => "max_consecutive_passes",
            AutopilotStop::CircuitBreakerNoops { .. } => "circuit_breaker_noops",
        }
    }

    /// Human-readable summary for audit records and diagnostics.
    pub fn summary(&self) -> String {
        match self {
            AutopilotStop::Disabled => "autopilot is disabled".into(),
            AutopilotStop::NoActiveGoals => "skipped: no active unfinished goals".into(),
            AutopilotStop::Busy => "waiting: tasks or approvals are in flight".into(),
            AutopilotStop::DailyTokenBudget { used, limit } => {
                format!("stopped: daily token budget reached ({used}/{limit} tokens)")
            }
            AutopilotStop::MaxConsecutivePasses { passes, limit } => {
                format!("stopped: consecutive pass limit reached ({passes}/{limit})")
            }
            AutopilotStop::CircuitBreakerNoops { noops, limit } => {
                format!("circuit breaker tripped: {noops}/{limit} consecutive no-op or failed passes")
            }
        }
    }

    /// Whether transitioning into this stop state is worth recording in the audit log.
    pub fn noteworthy(&self) -> bool {
        !matches!(self, AutopilotStop::Disabled | AutopilotStop::Busy)
    }
}

/// Outcome of a single `AutopilotController::evaluate` check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Cooldown is armed and still ticking until this deadline.
    WaitUntil(Instant),
    /// Cooldown elapsed and all guardrails passed: launch a P2 autopilot activation now.
    Ready,
    /// Do not arm or launch right now.
    Stop(AutopilotStop),
}

/// Full result of `AutopilotController::evaluate`, including side-channel state transitions
/// that callers can log once for observability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evaluation {
    pub decision: Decision,
    /// True if a previously armed cooldown was cancelled during this evaluation (e.g. hot disable).
    pub cancelled_cooldown: bool,
    /// True if a tripped circuit breaker or pass cap just reset due to a goals or settings change.
    pub recovered: bool,
    /// Present only on the first transition into a noteworthy `Stop` state, avoiding log spam.
    pub new_stop: Option<AutopilotStop>,
}

#[derive(Clone, Debug)]
struct Cooldown {
    armed_at: Instant,
    duration: Duration,
}

#[derive(Clone, Debug)]
struct Tripped {
    /// `goals.md` state when the breaker tripped; any file edit clears the breaker.
    goals_stamp: Option<FileFingerprint>,
    /// Settings when the breaker tripped; any config adjustment clears the breaker.
    settings: AutopilotSettings,
}

/// Pure state machine governing Autopilot cooldowns, preemption resets, and circuit breakers.
/// Owned exclusively by the Principal's `Runner` (no shared mutable global state).
#[derive(Default)]
pub struct AutopilotController {
    consecutive_passes: u32,
    consecutive_noops: u32,
    tripped: Option<Tripped>,
    cooldown: Option<Cooldown>,
    /// Bounded FIFO of Autopilot activation IDs so `TaskSettled` can tell whether a finished
    /// task was spawned by Autopilot or by user/scheduled work.
    autopilot_activations: VecDeque<String>,
    last_stop: Option<AutopilotStop>,
}

impl AutopilotController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current consecutive autonomous pass count (exposed for diagnostics and tests).
    pub fn consecutive_passes(&self) -> u32 {
        self.consecutive_passes
    }

    /// Current consecutive no-op/failure count (exposed for diagnostics and tests).
    pub fn consecutive_noops(&self) -> u32 {
        self.consecutive_noops
    }

    /// Whether a cooldown timer is currently armed.
    pub fn is_cooling_down(&self) -> bool {
        self.cooldown.is_some()
    }

    /// Whether `activation_id` was launched by Autopilot.
    pub fn is_autopilot_activation(&self, activation_id: &str) -> bool {
        self.autopilot_activations.iter().any(|id| id == activation_id)
    }

    /// Cancel any armed cooldown immediately without altering pass/noop counters.
    /// Returns `true` if a cooldown was actually pending.
    pub fn cancel_cooldown(&mut self) -> bool {
        self.cooldown.take().is_some()
    }

    /// Handle an incoming wake from outside Autopilot (P0 user signal, P1 task settlement,
    /// schedule prompt, inbound webhook, or P2 DMN/GoalReview).
    ///
    /// Side effects:
    /// - Any P0 or P1 immediately cancels a pending Autopilot cooldown.
    /// - P0 (`UserSignal`), `SchedulePrompt`, `Inbound`, and `TaskSettled` for tasks NOT spawned
    ///   by Autopilot reset both `consecutive_passes` and `consecutive_noops` and clear any breaker.
    /// - `TaskSettled` for tasks spawned by Autopilot itself clears `consecutive_noops` (and a
    ///   no-op breaker) because real work finished, while preserving `consecutive_passes` so
    ///   `maxConsecutivePasses` still bounds continuous chains without new user input.
    ///
    /// Returns `true` if an armed cooldown was cancelled.
    pub fn on_external_wake(&mut self, trigger: &Trigger) -> bool {
        let cancelled = self.cooldown.take().is_some();
        match trigger {
            Trigger::UserSignal { .. } | Trigger::SchedulePrompt { .. } | Trigger::Inbound { .. } => {
                self.reset_all();
            }
            Trigger::TaskSettled(_) | Trigger::TaskSettledBatch { .. } => {
                let tasks = trigger.settled_tasks();
                let all_from_autopilot = !tasks.is_empty()
                    && tasks.iter().all(|settled| {
                        settled
                            .brief
                            .spawned_by_activation
                            .as_deref()
                            .is_some_and(|id| self.is_autopilot_activation(id))
                    });
                if all_from_autopilot {
                    // Real worker progress completed: reset no-op streak, keep pass counter so
                    // autonomous task chains still stop at `max_consecutive_passes`.
                    self.consecutive_noops = 0;
                    if matches!(self.last_stop, Some(AutopilotStop::CircuitBreakerNoops { .. })) {
                        self.tripped = None;
                        self.last_stop = None;
                    }
                } else {
                    self.reset_all();
                }
            }
            Trigger::Idle { .. } => {
                // Another P2 idle pass (DMN or GoalReview) ran: cancel any competing cooldown.
            }
        }
        cancelled
    }

    /// Record that an Autopilot activation (`activation_id`) is now launching.
    pub fn record_started(&mut self, activation_id: &str) {
        self.cooldown = None;
        self.last_stop = None;
        if self.autopilot_activations.len() >= TRACKED_ACTIVATIONS {
            self.autopilot_activations.pop_front();
        }
        self.autopilot_activations.push_back(activation_id.to_string());
    }

    /// Update pass/noop counters when an Autopilot activation finishes.
    ///
    /// - `made_progress`: true when the activation acted on tasks, mutated a store, or notified
    ///   the user via `stimulate_chat` (and did not fail).
    /// - `failed`: true when the activation ended with a model/ACP error.
    ///
    /// Returns `Some(stop)` if this completion tripped the no-op circuit breaker or reached
    /// `max_consecutive_passes`.
    pub fn record_finished(
        &mut self,
        paths: &Paths,
        settings: &AutopilotSettings,
        made_progress: bool,
        failed: bool,
    ) -> Option<AutopilotStop> {
        self.consecutive_passes = self.consecutive_passes.saturating_add(1);
        if failed || !made_progress {
            self.consecutive_noops = self.consecutive_noops.saturating_add(1);
        } else {
            self.consecutive_noops = 0;
        }

        // Stage 1: Check circuit breaker for consecutive no-ops or errors first (higher urgency).
        let noop_limit = settings.max_consecutive_noops.max(1);
        if self.consecutive_noops >= noop_limit {
            let stop = AutopilotStop::CircuitBreakerNoops { noops: self.consecutive_noops, limit: noop_limit };
            self.trip(paths, settings, stop.clone());
            return Some(stop);
        }

        // Stage 2: Check consecutive pass cap without new user/external input.
        if self.consecutive_passes >= settings.max_consecutive_passes {
            let stop = AutopilotStop::MaxConsecutivePasses {
                passes: self.consecutive_passes,
                limit: settings.max_consecutive_passes,
            };
            self.trip(paths, settings, stop.clone());
            return Some(stop);
        }

        None
    }

    /// Evaluate whether Autopilot should stay stopped, wait on a cooldown, or launch now.
    ///
    /// Parameters:
    /// - `paths`: NyPi home paths (checked for `goals.md` and `dmn/passes.jsonl`).
    /// - `settings`: latest hot-reloaded `AutopilotSettings` from `LiveSettings`.
    /// - `pool_busy`: true when any worker task is running/unreviewed or an approval waits.
    /// - `now_instant`: monotonic clock for cooldown comparison.
    /// - `now_utc`: wall clock for local-day token budget accounting.
    pub fn evaluate(
        &mut self,
        paths: &Paths,
        settings: &AutopilotSettings,
        pool_busy: bool,
        now_instant: Instant,
        now_utc: DateTime<Utc>,
    ) -> Evaluation {
        // Stage 1: Master switch check — hot disabling immediately cancels any pending cooldown.
        if !settings.enabled {
            let cancelled_cooldown = self.cooldown.take().is_some();
            self.last_stop = Some(AutopilotStop::Disabled);
            return Evaluation {
                decision: Decision::Stop(AutopilotStop::Disabled),
                cancelled_cooldown,
                recovered: false,
                new_stop: None,
            };
        }

        // Stage 2: Check whether a tripped breaker or pass cap recovers due to goals/config edits.
        let mut recovered = false;
        if let Some(tripped) = &self.tripped {
            let goals_changed = file_fingerprint(&paths.goals()) != tripped.goals_stamp;
            let settings_changed = settings != &tripped.settings;
            if goals_changed || settings_changed {
                self.reset_all();
                recovered = true;
            }
        }

        // Stage 3: Defer while any worker task or approval is active.
        if pool_busy {
            let cancelled_cooldown = self.cooldown.take().is_some();
            return Evaluation {
                decision: Decision::Stop(AutopilotStop::Busy),
                cancelled_cooldown,
                recovered,
                new_stop: None,
            };
        }

        // Stage 4: Zero-token skip when there are no open unfinished goals.
        if !has_active_goals(paths) {
            return self.stop_with(AutopilotStop::NoActiveGoals, recovered);
        }

        // Stage 5: Enforce circuit breaker, consecutive pass cap, and daily token cap.
        let noop_limit = settings.max_consecutive_noops.max(1);
        if self.consecutive_noops >= noop_limit {
            let stop = AutopilotStop::CircuitBreakerNoops { noops: self.consecutive_noops, limit: noop_limit };
            self.ensure_tripped(paths, settings);
            return self.stop_with(stop, recovered);
        }
        if self.consecutive_passes >= settings.max_consecutive_passes {
            let stop = AutopilotStop::MaxConsecutivePasses {
                passes: self.consecutive_passes,
                limit: settings.max_consecutive_passes,
            };
            self.ensure_tripped(paths, settings);
            return self.stop_with(stop, recovered);
        }
        let (_, tokens_today) = PassLog::new(paths.dmn_passes()).today_of(PassKind::Autopilot, now_utc);
        if tokens_today >= settings.max_tokens_per_day {
            let stop = AutopilotStop::DailyTokenBudget { used: tokens_today, limit: settings.max_tokens_per_day };
            return self.stop_with(stop, recovered);
        }

        // Stage 6: Arm or advance the cooldown timer, honoring live changes to `cooldown_secs`.
        self.last_stop = None;
        let desired = Duration::from_secs(settings.cooldown_secs);
        match &mut self.cooldown {
            Some(cd) => {
                cd.duration = desired;
                let deadline = cd.armed_at + cd.duration;
                if now_instant >= deadline {
                    Evaluation { decision: Decision::Ready, cancelled_cooldown: false, recovered, new_stop: None }
                } else {
                    Evaluation {
                        decision: Decision::WaitUntil(deadline),
                        cancelled_cooldown: false,
                        recovered,
                        new_stop: None,
                    }
                }
            }
            None => {
                // Even for `cooldown_secs == 0`, return WaitUntil(now) once so the Principal's
                // biased select gives any concurrently queued P0/P1 wake strict precedence.
                let deadline = now_instant + desired;
                self.cooldown = Some(Cooldown { armed_at: now_instant, duration: desired });
                Evaluation {
                    decision: Decision::WaitUntil(deadline),
                    cancelled_cooldown: false,
                    recovered,
                    new_stop: None,
                }
            }
        }
    }

    fn reset_all(&mut self) {
        self.consecutive_passes = 0;
        self.consecutive_noops = 0;
        self.tripped = None;
        self.last_stop = None;
    }

    fn trip(&mut self, paths: &Paths, settings: &AutopilotSettings, stop: AutopilotStop) {
        self.cooldown = None;
        self.tripped = Some(Tripped { goals_stamp: file_fingerprint(&paths.goals()), settings: settings.clone() });
        self.last_stop = Some(stop);
    }

    fn ensure_tripped(&mut self, paths: &Paths, settings: &AutopilotSettings) {
        if self.tripped.is_none() {
            self.tripped = Some(Tripped { goals_stamp: file_fingerprint(&paths.goals()), settings: settings.clone() });
        }
    }

    fn stop_with(&mut self, stop: AutopilotStop, recovered: bool) -> Evaluation {
        let cancelled_cooldown = self.cooldown.take().is_some();
        let new_stop =
            if stop.noteworthy() && self.last_stop.as_ref() != Some(&stop) { Some(stop.clone()) } else { None };
        self.last_stop = Some(stop.clone());
        Evaluation { decision: Decision::Stop(stop), cancelled_cooldown, recovered, new_stop }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dmn::{Outcome, Pass, Why};
    use crate::principal::Settled;
    use crate::task_pool::TaskBrief;

    fn home_with_goal(open: bool) -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let line = if open {
            "## Short term\n- [ ] Ship autopilot <!-- g-111111 -->\n"
        } else {
            "## Short term\n- [x] Done goal <!-- g-111111 -->\n"
        };
        std::fs::write(paths.goals(), line).unwrap();
        (dir, paths)
    }

    #[test]
    fn skips_with_zero_tokens_when_disabled_or_no_active_goals() {
        let (_dir, paths) = home_with_goal(false);
        let mut ctrl = AutopilotController::new();
        let now_i = Instant::now();
        let now_u = Utc::now();

        let off = AutopilotSettings::default();
        assert!(!off.enabled);
        let eval = ctrl.evaluate(&paths, &off, false, now_i, now_u);
        assert_eq!(eval.decision, Decision::Stop(AutopilotStop::Disabled));

        let on = AutopilotSettings { enabled: true, cooldown_secs: 10, ..Default::default() };
        let eval = ctrl.evaluate(&paths, &on, false, now_i, now_u);
        assert_eq!(eval.decision, Decision::Stop(AutopilotStop::NoActiveGoals));
        assert_eq!(eval.new_stop, Some(AutopilotStop::NoActiveGoals));
        // Repeated check does not spam duplicate stop events.
        assert_eq!(ctrl.evaluate(&paths, &on, false, now_i, now_u).new_stop, None);
    }

    #[test]
    fn arms_cooldown_fires_on_expiry_and_cancels_on_hot_disable() {
        let (_dir, paths) = home_with_goal(true);
        let mut ctrl = AutopilotController::new();
        let on = AutopilotSettings { enabled: true, cooldown_secs: 30, ..Default::default() };
        let t0 = Instant::now();
        let now_u = Utc::now();

        let armed = ctrl.evaluate(&paths, &on, false, t0, now_u);
        assert_eq!(armed.decision, Decision::WaitUntil(t0 + Duration::from_secs(30)));
        assert!(ctrl.is_cooling_down());

        // Still cooling down at +10s.
        let mid = ctrl.evaluate(&paths, &on, false, t0 + Duration::from_secs(10), now_u);
        assert_eq!(mid.decision, Decision::WaitUntil(t0 + Duration::from_secs(30)));

        // Hot-shortening cooldown to 5s makes it ready immediately at +10s.
        let shorter = AutopilotSettings { cooldown_secs: 5, ..on.clone() };
        let ready = ctrl.evaluate(&paths, &shorter, false, t0 + Duration::from_secs(10), now_u);
        assert_eq!(ready.decision, Decision::Ready);

        // Hot-disabling cancels an armed cooldown immediately.
        let off = AutopilotSettings { enabled: false, ..on };
        let cancelled = ctrl.evaluate(&paths, &off, false, t0 + Duration::from_secs(10), now_u);
        assert_eq!(cancelled.decision, Decision::Stop(AutopilotStop::Disabled));
        assert!(cancelled.cancelled_cooldown);
        assert!(!ctrl.is_cooling_down());
    }

    #[test]
    fn circuit_breaker_pass_cap_budget_and_recovery_work() {
        let (_dir, paths) = home_with_goal(true);
        let mut ctrl = AutopilotController::new();
        let cfg = AutopilotSettings {
            enabled: true,
            cooldown_secs: 5,
            max_consecutive_passes: 3,
            max_consecutive_noops: 2,
            max_tokens_per_day: 1_000,
        };
        let t0 = Instant::now();
        let now_u = Utc::now();

        // Two consecutive no-ops trip the circuit breaker.
        ctrl.record_started("a-1");
        assert!(ctrl.record_finished(&paths, &cfg, false, false).is_none());
        ctrl.record_started("a-2");
        let tripped = ctrl.record_finished(&paths, &cfg, false, false);
        assert_eq!(tripped, Some(AutopilotStop::CircuitBreakerNoops { noops: 2, limit: 2 }));
        assert!(matches!(
            ctrl.evaluate(&paths, &cfg, false, t0, now_u).decision,
            Decision::Stop(AutopilotStop::CircuitBreakerNoops { .. })
        ));

        // Editing goals.md recovers the tripped circuit breaker and resets counters.
        std::fs::write(paths.goals(), "## Short term\n- [ ] Ship autopilot v2 <!-- g-111111 -->\n").unwrap();
        let recovered = ctrl.evaluate(&paths, &cfg, false, t0, now_u);
        assert!(recovered.recovered);
        assert!(matches!(recovered.decision, Decision::WaitUntil(_)));
        assert_eq!((ctrl.consecutive_passes(), ctrl.consecutive_noops()), (0, 0));

        // Autopilot-spawned task settlement resets noops but preserves consecutive pass count.
        ctrl.record_started("a-auto");
        ctrl.record_finished(&paths, &cfg, true, false);
        let auto_settled = Trigger::TaskSettled(Box::new(Settled {
            task: "t-1".into(),
            ledger_task: None,
            round: 0,
            workspace: None,
            brief: TaskBrief { spawned_by_activation: Some("a-auto".into()), ..Default::default() },
            status: "Done".into(),
            answer: "ok".into(),
            evidence: String::new(),
            review_attempts: 0,
        }));
        ctrl.on_external_wake(&auto_settled);
        assert_eq!(ctrl.consecutive_passes(), 1);

        // User P0 resets both pass and noop counters and cancels pending cooldown.
        ctrl.evaluate(&paths, &cfg, false, t0, now_u);
        assert!(ctrl.is_cooling_down());
        let user_wake = Trigger::user_signal("hi", "normal", "User: hi".into(), String::new(), None);
        assert!(ctrl.on_external_wake(&user_wake));
        assert!(!ctrl.is_cooling_down());
        assert_eq!((ctrl.consecutive_passes(), ctrl.consecutive_noops()), (0, 0));

        // Daily token budget uses only PassKind::Autopilot records.
        let log = PassLog::new(paths.dmn_passes());
        log.append(&Pass {
            at: now_u.to_rfc3339(),
            kind: PassKind::Dmn,
            why: Why::Idle,
            outcome: Outcome::Note,
            tokens: 5_000,
            cost: 0.0,
            task: None,
            note: None,
        })
        .unwrap();
        assert!(matches!(ctrl.evaluate(&paths, &cfg, false, t0, now_u).decision, Decision::WaitUntil(_)));
        log.append(&Pass {
            at: now_u.to_rfc3339(),
            kind: PassKind::Autopilot,
            why: Why::Autopilot,
            outcome: Outcome::Note,
            tokens: 1_000,
            cost: 0.0,
            task: None,
            note: None,
        })
        .unwrap();
        assert_eq!(
            ctrl.evaluate(&paths, &cfg, false, t0, now_u).decision,
            Decision::Stop(AutopilotStop::DailyTokenBudget { used: 1_000, limit: 1_000 })
        );
    }
}
