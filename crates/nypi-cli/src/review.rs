//! `nypi review` and `nypi goals review`: the Global Duty Review by hand (decisions D145, D149;
//! nypi-core/src/global_review.rs). `nypi review` shows the switch, the two clocks, the day's
//! count (a count only: no day's limit holds a review back, decision D146), and what recent
//! reviews cost and came to. `nypi review run` asks for a review now, and `nypi goals review` for
//! one that takes the goals first; `nypi dmn`, the name the command had before, still reaches
//! both. A review is the Principal's alone: the hub's Principal is asked (`asked`) for the same
//! activation its clocks start, it records it, and what it has to say comes through chat. Where
//! there is no Principal to ask (no chat model, no hub running, `--standalone`), no review runs,
//! and `no_principal` says why and what would give one.

use chrono::Utc;
use nypi_core::config::{Paths, Settings};
use nypi_core::global_review::cadence;
use nypi_core::prompt_book::PromptBook;
use nypi_core::pulse::PulseSource;
use nypi_core::review_log::{Outcome, PassLog};

/// Which review was asked for by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Review {
    /// `nypi review run`: the review as the clocks start it.
    Whole,
    /// `nypi goals review`: the same, with the goals taken first.
    GoalsFirst,
}

impl Review {
    /// Where it came from, as the hub's protocol names it and every ledger and trace kept since
    /// the command was `nypi dmn` holds it.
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

    /// What it adds to the review's own instructions, after their opening line: nothing, or the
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
        // The review is the Principal's, and there is none without a chat model in front.
        nypi_hub::outln!(
            "No chat model is set (chat.model): a review runs on the Principal, which needs one, so none starts \
             until it is set."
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
/// hub, or no chat in front of its conversation): no review runs then (`no_principal`). A hub
/// that has a review under way already refuses a second, which is the error handed back.
pub async fn asked(paths: &Paths, review: Review) -> anyhow::Result<Option<i32>> {
    let source = serde_json::to_value(review.source())?;
    let taken = crate::client::ask_review(paths, &review.words(paths), &source, review.origin()).await?;
    if taken {
        println!("The review was handed to the hub's Principal; what it has to tell you comes through chat.");
    }
    Ok(taken.then_some(0))
}

/// Why nobody took a review asked for by hand, and what would. A Global Duty Review is the
/// Principal's alone (decision D149): it runs where a chat model is set and the hub is up, and
/// nowhere else, so there is nothing to fall back to and the first thing missing is named.
pub fn no_principal(chat_model: bool, standalone: bool, hub_running: bool) -> String {
    let runs_on = "A Global Duty Review runs on the Principal";
    if !chat_model {
        format!(
            "{runs_on}, and there is no Principal without a chat model. Set one (chat.model, in the board's \
             Settings or in ~/.nypi/settings.json), start the hub again, and ask once more."
        )
    } else if standalone {
        format!("{runs_on}, which is the hub's: --standalone has none to ask. Ask without it.")
    } else if !hub_running {
        format!(
            "{runs_on}, which is the hub's, and no hub is running here. Start it with `nypi hub up`: it reviews by \
             itself ({}), and `nypi review run` asks for one now.",
            cadence()
        )
    } else {
        format!(
            "{runs_on}, and the hub here was started with no chat model in front of its conversation. Start the hub \
             again so the chat model in the settings applies, and ask once more."
        )
    }
}

#[cfg(test)]
mod tests {
    use nypi_core::review_log::{Pass, Why};

    use super::*;

    /// With no hub running there is no Principal to ask, and nothing is waited for.
    #[tokio::test]
    async fn nobody_is_asked_when_no_hub_runs() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        for review in [Review::Whole, Review::GoalsFirst] {
            assert_eq!(asked(&paths, review).await.unwrap(), None);
        }
        assert!(!paths.dmn_passes().exists() && !paths.ledger().exists(), "and nothing ran here instead");
    }

    /// Where no Principal is, a review asked for by hand says so (decision D149): that a review
    /// runs on the Principal, and the first thing that is missing for one, the chat model before
    /// anything else.
    #[test]
    fn a_review_with_no_principal_says_what_it_needs() {
        for (standalone, hub_running) in [(false, false), (false, true), (true, false), (true, true)] {
            let said = no_principal(false, standalone, hub_running);
            assert!(said.starts_with("A Global Duty Review runs on the Principal"), "{said}");
            assert!(said.contains("no Principal without a chat model") && said.contains("chat.model"), "{said}");
        }
        let standalone = no_principal(true, true, true);
        assert!(standalone.contains("--standalone has none to ask"), "{standalone}");
        let no_hub = no_principal(true, false, false);
        assert!(no_hub.contains("no hub is running here") && no_hub.contains("`nypi hub up`"), "{no_hub}");
        assert!(no_hub.contains("every 10 minutes while no task runs") && no_hub.contains("`nypi review run`"));
        let no_chat_in_front = no_principal(true, false, true);
        assert!(no_chat_in_front.contains("started with no chat model in front"), "{no_chat_in_front}");
        for said in [standalone, no_hub, no_chat_in_front] {
            assert!(said.starts_with("A Global Duty Review runs on the Principal"), "{said}");
            assert!(!said.contains("dmn") && !said.contains("daemon"), "{said}");
        }
    }

    /// `nypi review` reads the one switch and the one day's count, and starts nothing. The count
    /// is what the day holds and is set against no limit (decision D146), however high it goes.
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
        // On, with no chat model: no review starts, and nothing offers to run one another way.
        assert!(said.contains("a review runs on the Principal, which needs one"), "{said}");
        assert!(!said.contains("runs one now") && !said.contains("dmn"), "{said}");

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
