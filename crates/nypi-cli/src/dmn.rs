//! `nypi dmn` and `nypi goals review`: the Global Duty Review by hand (decision D145,
//! nypi-core/src/global_review.rs). `nypi dmn` shows the switch, the two clocks, the day's count
//! (a count only: no day's limit holds a review back, decision D146), and what recent reviews
//! cost and came to. `nypi dmn run` asks for a review now, and `nypi goals
//! review` for one that takes the goals first. Where the hub runs with chat in front, the review
//! is the Principal's (`asked`): the same activation its clocks start, recorded by it, and what it
//! has to say comes through chat. Where no Principal is, it runs here as a task (`run`), recorded
//! with what it cost, and its note, if it has one, goes to the notification channels.

use chrono::Utc;
use nypi_ai::Message;
use nypi_core::config::{Paths, Settings};
use nypi_core::dmn::{Outcome, Pass, PassLog, Why, read_answer};
use nypi_core::global_review::cadence;
use nypi_core::inspector::AlertLevel;
use nypi_core::prompt_book::PromptBook;
use nypi_core::pulse::PulseSource;
use nypi_core::runtime::{Job, RunOutcome, Runtime};

use crate::notify::{Notice, Notifier};

/// Which review was asked for by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Review {
    /// `nypi dmn run`: the review as the clocks start it.
    Whole,
    /// `nypi goals review`: the same, with the goals taken first.
    GoalsFirst,
}

impl Review {
    /// Where it came from, as the hub's protocol and the ledger name it.
    fn origin(self) -> &'static str {
        match self {
            Review::Whole => "dmn",
            Review::GoalsFirst => "goals",
        }
    }

    fn source(self) -> PulseSource {
        match self {
            Review::Whole => PulseSource::Dmn,
            Review::GoalsFirst => PulseSource::module("goals"),
        }
    }

    /// What it adds to the review's own instructions, which follows the digest: nothing, or the
    /// user's version of `goal-review` (decision D106).
    fn words(self, paths: &Paths) -> String {
        match self {
            Review::Whole => String::new(),
            Review::GoalsFirst => PromptBook::new(paths).get("goal-review"),
        }
    }
}

pub fn status(paths: &Paths, settings: &Settings) -> anyhow::Result<i32> {
    status_at(paths, settings, Utc::now())
}

/// The status as of `now`: the day it counts is `now`'s.
fn status_at(paths: &Paths, settings: &Settings, now: chrono::DateTime<Utc>) -> anyhow::Result<i32> {
    let on = settings.global_review.enabled;
    nypi_hub::outln!("Global Duty Review: {} ({}).", if on { "on" } else { "off" }, cadence());
    let log = PassLog::new(paths.dmn_passes());
    let (passes, tokens) = log.today(now);
    let reviews = if passes == 1 { "review" } else { "reviews" };
    let spent = if tokens == 1 { "token" } else { "tokens" };
    nypi_hub::outln!("Today: {passes} {reviews}, {tokens} {spent}.");
    for pass in log.load().iter().rev().take(5) {
        let note =
            pass.note.as_deref().map(|n| format!(": {}", n.lines().next().unwrap_or_default())).unwrap_or_default();
        nypi_hub::outln!(
            "  {} {} → {}, {} tokens, ${:.4}{note}",
            pass.at.get(..16).unwrap_or_default(),
            pass.why.word(),
            came_to(pass.outcome),
            pass.tokens,
            pass.cost
        );
    }
    if !on {
        nypi_hub::outln!(
            "Turn it on in the board's Settings, or with {{ \"globalReview\": {{ \"enabled\": true }} }} in \
             ~/.nypi/settings.json."
        );
    } else if settings.chat.model.is_none() {
        // The clocks are the Principal's, and there is none without a chat model in front.
        nypi_hub::outln!(
            "No chat model is set (chat.model), so no review starts by itself; `nypi dmn run` runs one now."
        );
    }
    Ok(0)
}

/// What a review came to, in a word.
fn came_to(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Nothing => "nothing to do",
        Outcome::Note => "acted",
        Outcome::Failed => "failed",
    }
}

/// Ask the Principal of the hub running here for the review. None when there is none to ask (no
/// hub, or no chat in front of its conversation): the review then runs in this process. A hub
/// that has a review under way already refuses a second, which is the error handed back.
pub async fn asked(paths: &Paths, review: Review) -> anyhow::Result<Option<i32>> {
    let source = serde_json::to_value(review.source())?;
    let taken = crate::client::ask_review(paths, &review.words(paths), &source, review.origin()).await?;
    if taken {
        println!("The review was handed to the hub's Principal; what it has to tell you comes through chat.");
    }
    Ok(taken.then_some(0))
}

/// One review now, in this process, where no Principal is: a task on the worker's instructions
/// (`idle.md`), printed as it goes.
pub async fn run(mut runtime: Runtime, review: Review, json: bool) -> anyhow::Result<i32> {
    runtime.set_channel(review.origin());
    if let Some(warning) = use_own_model(&mut runtime) {
        nypi_hub::errln!("{warning}");
    }
    let paths = runtime.paths.clone();
    let notifier = Notifier::from_runtime(&runtime);
    let agent = runtime.settings.agent_name.clone();
    // print_run reports long runs; a review reports only its note.
    runtime.settings.notify.after_seconds = u64::MAX;
    let now = Utc::now();
    // The vault's upkeep is part of a review (decision D81): what needs no judgement is done now,
    // and the rest is in the review's prompt.
    let vault = nypi_core::dmn::consolidate(&paths, runtime.settings.vault.archive_after_days, now);
    let mut text = nypi_core::dmn::build_prompt_with(&paths, now, &vault);
    let words = review.words(&paths);
    if !words.trim().is_empty() {
        text.push_str(&format!("\n\n{}", words.trim()));
    }
    let job = Job::Sourced { text, source: review.source(), cause: None };
    let (code, outcome) = crate::run_once::print_run(&mut runtime, job, json).await?;
    record(&paths, &agent, notifier.as_ref(), &outcome).await?;
    Ok(code)
}

/// Run the review on `globalReview.model`, when one is set. A warning when it cannot be.
fn use_own_model(runtime: &mut Runtime) -> Option<String> {
    let model = runtime.settings.global_review.model.clone()?;
    let error = runtime.set_model(&model).err()?;
    Some(format!("warning: globalReview.model: {error:#}; using {}", runtime.model().reference()))
}

/// Keep the review in the pass log with what it cost, and say what it has to say: its note, or
/// that it failed (nobody watches a review, so a failed one is said too).
async fn record(paths: &Paths, agent: &str, notifier: Option<&Notifier>, ran: &RunOutcome) -> anyhow::Result<()> {
    let (mut tokens, mut cost) = (0, 0.0);
    for message in &ran.new_messages {
        if let Message::Assistant(reply) = message {
            tokens += reply.usage.input + reply.usage.output + reply.usage.cache_read;
            cost += reply.usage.cost.total;
        }
    }
    let note = if ran.error.is_some() { None } else { read_answer(&ran.answer) };
    let outcome = match (&ran.error, &note) {
        (Some(_), _) => Outcome::Failed,
        (None, Some(_)) => Outcome::Note,
        (None, None) => Outcome::Nothing,
    };
    let pass = Pass {
        tokens,
        cost,
        task: ran.task.as_ref().map(|task| task.0.clone()),
        note: note.clone(),
        ..Pass::now(Why::Manual, outcome)
    };
    PassLog::new(paths.dmn_passes()).append(&pass)?;
    let said = match (&ran.error, note) {
        (Some(error), _) => Some((AlertLevel::Error, format!("Failed: {agent}'s review could not run: {error}"))),
        (None, Some(note)) => Some((AlertLevel::Notice, format!("{agent} (reviewing): {note}"))),
        (None, None) => None,
    };
    if let Some((level, text)) = said {
        let notice = Notice { source: "dmn", level, text: &text, task: ran.task.as_ref(), shown_in: None };
        crate::notify::post(paths, notifier, notice).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
    use nypi_core::dmn::PassKind;
    use nypi_core::ledger::{Ledger, TaskState};
    use nypi_core::outbox::Outbox;
    use nypi_core::runtime::{RuntimeOptions, SessionMode};

    use super::*;

    fn runtime(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider) -> Runtime {
        Runtime::new(RuntimeOptions {
            cwd: work.to_path_buf(),
            paths: Some(Paths { home: home.to_path_buf() }),
            model: Some("faux/faux-1".into()),
            extra_model: Some(faux_model()),
            stream_fn: Some(faux.stream_fn()),
            session: SessionMode::Ephemeral,
            ..Default::default()
        })
        .unwrap()
    }

    /// What the model was asked in its `request`-th call: the review's prompt among its messages.
    fn asked_with(faux: &FauxProvider, request: usize) -> String {
        let messages = faux.requests()[request].messages.clone();
        messages
            .iter()
            .find_map(|message| match message {
                Message::User(user) => Some(nypi_ai::text_of(&user.content)),
                _ => None,
            })
            .filter(|text| text.contains("Global Duty Review"))
            .unwrap_or_else(|| panic!("no review among {messages:?}"))
    }

    /// Where no Principal is, both commands run the one review as a task (decision D145): on the
    /// worker's instructions with the state after them, recorded as a pass of the unified kind
    /// with what it cost, and only a review with something to say says it. `nypi goals review`
    /// is the same review with its words after the state.
    #[tokio::test]
    async fn a_review_by_hand_runs_here_is_recorded_and_says_only_its_note() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        std::fs::write(paths.settings(), r#"{ "notify": { "channels": [] } }"#).unwrap();
        let faux = FauxProvider::new(vec![
            FauxResponse::text(
                "The tax form is due on Friday and nothing is started.\n\nDone: looked over the duties.",
            ),
            FauxResponse::text("NOTHING\n\nDone: every duty is in order."),
        ]);

        let code = run(runtime(home.path(), work.path(), &faux), Review::Whole, false).await.unwrap();
        assert_eq!(code, 0);
        let code = run(runtime(home.path(), work.path(), &faux), Review::GoalsFirst, false).await.unwrap();
        assert_eq!(code, 0);

        let whole = asked_with(&faux, 0);
        assert!(whole.starts_with("This is a Global Duty Review."), "{whole}");
        assert!(whole.contains("Open goals:") && !whole.contains("wants the goals taken first"), "{whole}");
        let goals_first = asked_with(&faux, 1);
        assert!(goals_first.starts_with("This is a Global Duty Review."), "{goals_first}");
        assert!(goals_first.trim_end().ends_with("Then go on with the rest of your duties."), "{goals_first}");

        let passes = PassLog::new(paths.dmn_passes()).load();
        let kept: Vec<_> = passes.iter().map(|pass| (pass.kind, pass.why, pass.outcome, pass.task.is_some())).collect();
        assert_eq!(
            kept,
            [
                (PassKind::GlobalReview, Why::Manual, Outcome::Note, true),
                (PassKind::GlobalReview, Why::Manual, Outcome::Nothing, true)
            ]
        );
        // The review with something to say says it, once; the one that found nothing is silent.
        let told: Vec<String> = Outbox::new(paths.outbox()).load().into_iter().map(|notice| notice.text).collect();
        assert_eq!(told, ["Lucia (reviewing): The tax form is due on Friday and nothing is started."]);
        let tasks = Ledger::new(paths.ledger()).load();
        let mut origins: Vec<&str> = tasks.values().map(|task| task.origin.as_str()).collect();
        origins.sort_unstable();
        assert_eq!(origins, ["dmn", "goals"]);
        assert!(tasks.values().all(|task| task.state == TaskState::Done), "{tasks:?}");
    }

    /// With no hub running there is no Principal to ask, and nothing is waited for.
    #[tokio::test]
    async fn nobody_is_asked_when_no_hub_runs() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        for review in [Review::Whole, Review::GoalsFirst] {
            assert_eq!(asked(&paths, review).await.unwrap(), None);
        }
    }

    /// `nypi dmn` reads the one switch and the one day's count, and starts nothing. The count is
    /// what the day holds and is set against no limit (decision D146), however high it goes.
    #[tokio::test]
    async fn the_status_is_of_the_one_review_and_counts_the_day_against_no_limit() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        // One instant for the pass and the status, so the day is the same whenever the test runs.
        let now = Utc::now();
        let pass = Pass { at: now.to_rfc3339(), ..Pass::now(Why::Quiet, Outcome::Nothing) };
        let log = PassLog::new(paths.dmn_passes());
        log.append(&pass).unwrap();
        let ((), said) = nypi_hub::output::capture(async {
            status_at(&paths, &Settings::default(), now).unwrap();
            let mut off = Settings::default();
            off.global_review.enabled = false;
            status_at(&paths, &off, now).unwrap();
        })
        .await;
        assert!(
            said.contains(
                "Global Duty Review: on (every 10 minutes while no task runs, and every hour while tasks run)."
            ),
            "{said}"
        );
        assert!(said.contains("Today: 1 review, 0 tokens."), "{said}");
        assert!(said.contains("quiet → nothing to do"), "{said}");
        assert!(said.contains("Global Duty Review: off") && said.contains("\"globalReview\""), "{said}");

        // A day of many reviews and tokens reads as what it is, with nothing said to have stopped.
        for _ in 0..150 {
            log.append(&Pass { tokens: 40_000, ..pass.clone() }).unwrap();
        }
        let (code, busy) =
            nypi_hub::output::capture(async { status_at(&paths, &Settings::default(), now).unwrap() }).await;
        assert_eq!(code, 0);
        assert!(busy.contains("Today: 151 reviews, 6000000 tokens."), "{busy}");
        for gone in ["at most", "rest of today", "limit", "capped"] {
            assert!(!said.contains(gone) && !busy.contains(gone), "{gone:?} in:\n{said}\n{busy}");
        }
    }
}
