//! End-to-end integration tests for Plan B (decision D142): Autopilot continuous progression,
//! zero-token skip without active goals, consecutive pass & daily token caps, circuit breaker on
//! consecutive `NOTHING`/error outcomes with recovery, P0/P1 preemption, hot-disable cancellation,
//! GoalReview/DMN budget isolation, and default idle prompt bias checks.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_ai::{Context, Message, text_of};
use nypi_core::chat::{self, ChatOptions, ModuleEvent};
use nypi_core::config::{Paths, Settings};
use nypi_core::dmn::{Outcome, Pass, PassKind, PassLog, Why};
use nypi_core::goals::{Change, GoalsFile, Term};
use nypi_core::principal::Trigger;
use nypi_core::prompt_book::PromptBook;
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use serde_json::json;

fn runtime_as_set(home: &std::path::Path, work: &std::path::Path, worker: &FauxProvider) -> Runtime {
    let mut runtime = Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(worker.stream_fn()),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap();
    runtime.set_channel("test");
    runtime
}

fn options(chat: &FauxProvider, principal: &FauxProvider) -> ChatOptions {
    ChatOptions {
        model: Some("faux/faux-1".into()),
        stream_fn: Some(chat.stream_fn()),
        principal_stream_fn: Some(principal.stream_fn()),
        reads: None,
    }
}

fn add_active_goal(paths: &Paths, text: &str) {
    let store = GoalsFile::new(paths.goals());
    let change = Change { next: Some("ship milestone".into()), ..Default::default() };
    store.add(Term::Short, text, &change, "test").unwrap();
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(10), "{what} never happened");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn after_a_tool(ctx: &Context) -> bool {
    matches!(ctx.messages.last(), Some(Message::ToolResult(_)))
}

fn first_user_text(ctx: &Context) -> String {
    ctx.messages
        .iter()
        .find_map(|m| match m {
            Message::User(u) => Some(text_of(&u.content)),
            _ => None,
        })
        .unwrap_or_default()
}

fn read_audit(paths: &Paths) -> String {
    let Ok(entries) = std::fs::read_dir(paths.audit()) else { return String::new() };
    let mut combined = String::new();
    for entry in entries.flatten() {
        if let Ok(text) = std::fs::read_to_string(entry.path()) {
            combined.push_str(&text);
        }
    }
    combined
}

/// With no active goals, Autopilot skips cleanly with zero LLM calls even when enabled with
/// `cooldownSecs: 0`. Once a goal is added, Autopilot launches a P2 idle activation.
#[tokio::test]
async fn autopilot_skips_with_zero_tokens_when_no_active_goals_then_fires_when_goal_added() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(
        paths.settings(),
        json!({
            "sandbox": "off",
            "autopilot": {
                "enabled": true,
                "cooldownSecs": 0,
                "maxConsecutivePasses": 2,
                "maxConsecutiveNoops": 1,
                "maxTokensPerDay": 500_000
            }
        })
        .to_string(),
    )
    .unwrap();

    let worker = FauxProvider::new(vec![]);
    let chat_model = FauxProvider::new(vec![]);
    let principal = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let (_chat, _events) =
        chat::start(runtime_as_set(home.path(), work.path(), &worker), options(&chat_model, &principal)).unwrap();

    // No goals exist: wait across several poll ticks and confirm zero Principal model calls.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(principal.requests().len(), 0, "zero-goal skip must spend zero tokens");

    // Add an active goal and notify settings/state wakeup; Autopilot should fire its first pass
    // and then trip its no-op breaker (`maxConsecutiveNoops: 1`).
    add_active_goal(&paths, "Finish Autopilot verification");
    nypi_core::shared::notify_settings_changed(&paths.home);

    until("autopilot launches after active goal appears", || {
        let passes = PassLog::new(paths.dmn_passes()).load();
        passes.iter().any(|p| p.kind == PassKind::Autopilot)
    })
    .await;

    let passes = PassLog::new(paths.dmn_passes()).load();
    assert_eq!(passes.len(), 1);
    assert_eq!(passes[0].kind, PassKind::Autopilot);
    assert_eq!(passes[0].why, Why::Autopilot);
    assert_eq!(passes[0].outcome, Outcome::Nothing);

    // Breaker stays tripped: no second call occurs.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(principal.requests().len(), 1, "circuit breaker must stop further no-op passes");

    let audit = read_audit(&paths);
    assert!(audit.contains("no_active_goals"), "expected zero-goal skip audit: {audit}");
    assert!(audit.contains("circuit_breaker_noops"), "expected breaker audit: {audit}");
}

/// Consecutive `NOTHING` / error responses trip the circuit breaker, and a P0 user signal
/// resets the breaker and counters so Autopilot resumes cleanly after the user activation ends.
#[tokio::test]
async fn autopilot_circuit_breaker_trips_on_errors_and_resets_on_p0_user_signal() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    add_active_goal(&paths, "Ship continuous execution");
    std::fs::write(
        paths.settings(),
        json!({
            "sandbox": "off",
            "autopilot": {
                "enabled": true,
                "cooldownSecs": 0,
                "maxConsecutivePasses": 8,
                "maxConsecutiveNoops": 2,
                "maxTokensPerDay": 500_000
            }
        })
        .to_string(),
    )
    .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    let principal = FauxProvider::answering(move |ctx| {
        let opened = first_user_text(ctx);
        if opened.contains("[User request") {
            return Some(FauxResponse::text("Handled the user request."));
        }
        let n = calls_ref.fetch_add(1, Ordering::SeqCst);
        match n {
            0 => Some(FauxResponse::text("NOTHING")),
            1 => Some(FauxResponse::error("transient principal error")),
            _ => Some(FauxResponse::text("NOTHING")),
        }
    });
    let worker = FauxProvider::new(vec![]);
    let chat_model = FauxProvider::new(vec![]);
    let (chat, _events) =
        chat::start(runtime_as_set(home.path(), work.path(), &worker), options(&chat_model, &principal)).unwrap();

    // First two Autopilot passes (1 NOTHING + 1 error) should trip `maxConsecutiveNoops: 2`.
    until("two autopilot passes recorded before breaker trips", || {
        PassLog::new(paths.dmn_passes()).load().iter().filter(|p| p.kind == PassKind::Autopilot).count() >= 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let count_while_tripped =
        PassLog::new(paths.dmn_passes()).load().iter().filter(|p| p.kind == PassKind::Autopilot).count();
    assert_eq!(count_while_tripped, 2, "breaker should hold steady at 2 passes");

    // A P0 user signal resets the circuit breaker and pass/noop counters.
    chat.principal().wake(Trigger::user_signal("Check in", "normal", "User: check in".into(), String::new(), None));

    // After P0 finishes, Autopilot resumes and runs 2 more no-op passes before tripping again.
    until("autopilot resumes after P0 reset", || {
        PassLog::new(paths.dmn_passes()).load().iter().filter(|p| p.kind == PassKind::Autopilot).count() >= 4
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let total = PassLog::new(paths.dmn_passes()).load().iter().filter(|p| p.kind == PassKind::Autopilot).count();
    assert_eq!(total, 4, "breaker should trip again after 2 post-reset no-ops");
}

/// After a P0/P1 activation completes, Autopilot chains progress up to `maxConsecutivePasses`
/// and stops; pre-existing daily Autopilot token spend at or above `maxTokensPerDay` blocks
/// Autopilot immediately without spending LLM tokens.
#[tokio::test]
async fn autopilot_chains_after_p0_respects_consecutive_pass_cap_and_daily_token_cap() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    add_active_goal(&paths, "Deliver Plan B");
    std::fs::write(
        paths.settings(),
        json!({
            "sandbox": "off",
            "autopilot": {
                "enabled": true,
                "cooldownSecs": 0,
                "maxConsecutivePasses": 2,
                "maxConsecutiveNoops": 4,
                "maxTokensPerDay": 500_000
            }
        })
        .to_string(),
    )
    .unwrap();

    // Each Autopilot pass makes real progress via `goals` tool update (so no-op streak stays 0)
    // and tests that `maxConsecutivePasses: 2` still caps the chain.
    let principal = FauxProvider::answering(|ctx| {
        if after_a_tool(ctx) {
            return Some(FauxResponse::text("Updated goal progress."));
        }
        Some(FauxResponse::tool_call(
            "m1",
            "memory",
            json!({
                "action": "remember",
                "kind": "fact",
                "text": "Autopilot checkpoint recorded.",
                "importance": 0.4,
                "tags": ["autopilot"]
            }),
        ))
    });
    let worker = FauxProvider::new(vec![]);
    let chat_model = FauxProvider::new(vec![]);
    let (_chat, _events) =
        chat::start(runtime_as_set(home.path(), work.path(), &worker), options(&chat_model, &principal)).unwrap();

    until("two progressing autopilot passes recorded", || {
        PassLog::new(paths.dmn_passes()).load().iter().filter(|p| p.kind == PassKind::Autopilot).count() >= 2
    })
    .await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let passes = PassLog::new(paths.dmn_passes()).load();
    assert_eq!(passes.len(), 2, "must stop after maxConsecutivePasses=2: {passes:?}");
    assert!(passes.iter().all(|p| p.kind == PassKind::Autopilot && p.outcome == Outcome::Note));

    // Now test daily token budget cap: seed an Autopilot pass consuming the entire daily budget
    // in a fresh home and verify zero LLM calls are made.
    let (home2, work2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths2 = Paths { home: home2.path().to_path_buf() };
    add_active_goal(&paths2, "Budgeted goal");
    std::fs::write(
        paths2.settings(),
        json!({
            "sandbox": "off",
            "autopilot": {
                "enabled": true,
                "cooldownSecs": 0,
                "maxConsecutivePasses": 8,
                "maxConsecutiveNoops": 2,
                "maxTokensPerDay": 10_000
            }
        })
        .to_string(),
    )
    .unwrap();
    PassLog::new(paths2.dmn_passes())
        .append(&Pass {
            at: chrono::Utc::now().to_rfc3339(),
            kind: PassKind::Autopilot,
            why: Why::Autopilot,
            outcome: Outcome::Note,
            tokens: 10_000,
            cost: 0.01,
            task: None,
            note: None,
        })
        .unwrap();

    let principal2 = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let (_chat2, _events2) =
        chat::start(runtime_as_set(home2.path(), work2.path(), &worker), options(&chat_model, &principal2)).unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(principal2.requests().len(), 0, "daily token cap must block Autopilot before LLM call");
}

/// Hot-disabling `autopilot.enabled` via `Settings::update_global_section` cancels an armed
/// cooldown immediately so no Autopilot activation launches when the cooldown would have expired.
#[tokio::test]
async fn autopilot_hot_disable_cancels_pending_cooldown_immediately() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    add_active_goal(&paths, "Hot-disable test goal");
    std::fs::write(
        paths.settings(),
        json!({
            "sandbox": "off",
            "autopilot": {
                "enabled": true,
                "cooldownSecs": 1,
                "maxConsecutivePasses": 4,
                "maxConsecutiveNoops": 2,
                "maxTokensPerDay": 500_000
            }
        })
        .to_string(),
    )
    .unwrap();

    let worker = FauxProvider::new(vec![]);
    let chat_model = FauxProvider::new(vec![]);
    let principal = FauxProvider::answering(|_| Some(FauxResponse::text("NOTHING")));
    let (_chat, _events) =
        chat::start(runtime_as_set(home.path(), work.path(), &worker), options(&chat_model, &principal)).unwrap();

    // Give Runner time to arm the 1-second cooldown, then hot-disable Autopilot before it fires.
    tokio::time::sleep(Duration::from_millis(120)).await;
    Settings::update_global_section(&paths, "autopilot", |map| {
        map.insert("enabled".into(), json!(false));
    })
    .unwrap();

    // Wait past the original 1-second cooldown and verify zero Autopilot activations fired.
    tokio::time::sleep(Duration::from_millis(1_150)).await;
    assert_eq!(principal.requests().len(), 0, "hot-disable must cancel pending cooldown without firing");
    let audit = read_audit(&paths);
    assert!(audit.contains("cooldown_cancelled"), "expected cooldown_cancelled audit entry: {audit}");
}

/// P0 user signal arriving during an armed Autopilot cooldown immediately preempts and cancels
/// the cooldown, runs the user activation first, and emits a `preempted` audit event.
#[tokio::test]
async fn autopilot_cooldown_is_preempted_by_p0_user_signal() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    add_active_goal(&paths, "Preemption test goal");
    std::fs::write(
        paths.settings(),
        json!({
            "sandbox": "off",
            "autopilot": {
                "enabled": true,
                "cooldownSecs": 2,
                "maxConsecutivePasses": 4,
                "maxConsecutiveNoops": 2,
                "maxTokensPerDay": 500_000
            }
        })
        .to_string(),
    )
    .unwrap();

    let worker = FauxProvider::new(vec![]);
    let chat_model = FauxProvider::new(vec![]);
    let principal = FauxProvider::answering(|_| Some(FauxResponse::text("Handled user immediately.")));
    let (chat, mut events) =
        chat::start(runtime_as_set(home.path(), work.path(), &worker), options(&chat_model, &principal)).unwrap();

    // Wait for cooldown to arm, then send P0 user signal.
    tokio::time::sleep(Duration::from_millis(120)).await;
    chat.principal().wake(Trigger::user_signal(
        "Urgent question",
        "normal",
        "User: urgent question".into(),
        String::new(),
        None,
    ));

    // P0 should settle quickly without waiting for the 2s Autopilot cooldown.
    let started = Instant::now();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(1), events.recv())
            .await
            .expect("P0 finished before 2s cooldown")
            .expect("channel open");
        if matches!(ev, ModuleEvent::ActivationFinished { .. }) {
            break;
        }
    }
    assert!(started.elapsed() < Duration::from_secs(1), "P0 was not held behind Autopilot cooldown");

    let audit = read_audit(&paths);
    assert!(audit.contains("\"event\":\"preempted\""), "expected preempted audit entry: {audit}");
}

/// Default prompts remove the old `NOTHING` passivity bias while keeping paused-goal gating,
/// safety redlines, anti-noise rules, and the exact `NOTHING` boundary contract.
#[test]
fn idle_prompts_remove_passivity_bias_and_preserve_guardrails() {
    let home = tempfile::tempdir().unwrap();
    let book = PromptBook::at(home.path());

    for name in ["idle", "principal-idle"] {
        let text = book.get(name);
        assert!(
            !text.to_lowercase().contains("most of the time nothing deserves attention"),
            "{name}.md still carries old NOTHING bias: {text}"
        );
        assert!(text.contains("NOTHING"), "{name}.md must still define exact NOTHING boundary");
        assert!(
            text.to_lowercase().contains("paused") || text.to_lowercase().contains("on hold"),
            "{name}.md must respect paused/on-hold goals"
        );
    }

    let principal_idle = book.get("principal-idle");
    assert!(
        principal_idle.contains("stimulate_chat"),
        "principal-idle.md must specify anti-noise rules around stimulate_chat"
    );
    assert!(
        principal_idle.contains("00-inbox/"),
        "principal-idle.md must mention 00-inbox/ filing / knowledge distillation"
    );

    let principal = book.get("principal");
    assert!(
        !principal.to_lowercase().contains("most passes do nothing"),
        "principal.md must not bias idle passes toward doing nothing"
    );
}
