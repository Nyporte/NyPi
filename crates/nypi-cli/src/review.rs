//! `nypi review` and `nypi goals review`: the Global Duty Review by hand (decisions D145, D149;
//! nypi-core/src/global_review.rs). `nypi review` shows the switch, the two clocks, the day's
//! count (a count only: no day's limit holds a review back, decision D146), and what recent
//! reviews cost and came to. `nypi review run` asks for a review now, and `nypi goals review` for
//! one that takes the goals first; `nypi dmn`, the name the command had before, still reaches
//! both. A review is the Principal's alone: the hub's Principal is asked (`asked`) for the same
//! activation its clocks start, it records it, and what it has to say comes through chat. Where
//! there is no Principal to ask (no hub running), no review runs, and `no_principal` says why and
//! what would give one.

use chrono::Utc;
use nypi_core::config::{Paths, Settings};
use nypi_core::global_review::cadence;
use nypi_core::prompt_book::PromptBook;
use nypi_core::pulse::PulseSource;
use nypi_core::review_log::{Outcome, PassLog};
use nypi_hub_proto::Origin;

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
    fn origin(self) -> Origin {
        match self {
            Review::Whole => Origin::Review,
            Review::GoalsFirst => Origin::GoalsReview,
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
    let day = log.day(now).map_err(|error| anyhow::anyhow!("Could not read the review journal: {error}"))?;
    let (passes, tokens) = (day.count, day.tokens);
    let reviews = if passes == 1 { "review" } else { "reviews" };
    let spent = if tokens == 1 { "token" } else { "tokens" };
    nypi_hub::outln!("Today: {passes} {reviews}, {tokens} {spent}.");
    for pass in day.passes.iter().rev().take(5) {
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
/// hub runs here): no review runs then (`no_principal`). A hub that has a review under way
/// already refuses a second, which is the error handed back.
pub async fn asked(paths: &Paths, review: Review) -> anyhow::Result<Option<i32>> {
    let taken = crate::client::ask_review(paths, &review.words(paths), &review.source(), review.origin()).await?;
    if taken {
        println!("The review was handed to the hub's Principal; what it has to tell you comes through chat.");
    }
    Ok(taken.then_some(0))
}

/// Why nobody took a review asked for by hand, and what would. A Global Duty Review is the
/// Principal's alone (decision D149): it runs in the hub, and nowhere else, so there is nothing to
/// fall back to and what is missing is named.
pub fn no_principal() -> String {
    format!(
        "A Global Duty Review runs on the Principal, which is the hub's, and no hub is running here. Start it with \
         `nypi hub up`: it reviews by itself ({}), and `nypi review run` asks for one now.",
        cadence()
    )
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
    /// runs on the Principal, and what is missing for one. No model of chat's own is among it
    /// (decision D152).
    #[test]
    fn a_review_with_no_principal_says_what_it_needs() {
        let said = no_principal();
        assert!(said.contains("no hub is running here") && said.contains("`nypi hub up`"), "{said}");
        assert!(said.contains("every 10 minutes while no task runs") && said.contains("`nypi review run`"));
        assert!(said.starts_with("A Global Duty Review runs on the Principal"), "{said}");
        assert!(!said.contains("dmn") && !said.contains("daemon") && !said.contains("chat"), "{said}");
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
        // On, with only the work's model set: the Principal reviews on it (decision D152), so
        // nothing is said to be missing, and nothing offers to run a review another way.
        assert!(!said.contains("chat") && !said.contains("runs one now") && !said.contains("dmn"), "{said}");

        // A day of many reviews and tokens reads as what it is, with nothing said to have stopped.
        for _ in 0..150 {
            log.append(&Pass { tokens: 40_000, ..pass.clone() }).unwrap();
        }
        let (code, busy) =
            nypi_hub::output::capture(async { status_at(&paths, &Settings::default(), now).unwrap() }).await;
        assert_eq!(code, 0);
        assert!(busy.contains("Today: 151 reviews, 6000000 tokens."), "{busy}");
        // A storage fault after a healthy read must not print that earlier count as current.
        let journal = paths.dmn_passes();
        let saved = journal.with_extension("saved");
        std::fs::rename(&journal, &saved).unwrap();
        std::fs::create_dir(&journal).unwrap();
        let (result, output) = nypi_hub::output::capture(async { status_at(&paths, &Settings::default(), now) }).await;
        assert!(result.is_err() && !output.contains("Today:"), "{result:?} {output}");
        std::fs::remove_dir(&journal).unwrap();
        std::fs::rename(&saved, &journal).unwrap();
        let (result, recovered) =
            nypi_hub::output::capture(async { status_at(&paths, &Settings::default(), now) }).await;
        assert_eq!(result.unwrap(), 0);
        assert!(recovered.contains("Today: 151 reviews, 6000000 tokens."), "{recovered}");
        for gone in ["at most", "rest of today", "limit", "capped"] {
            assert!(!said.contains(gone) && !busy.contains(gone), "{gone:?} in:\n{said}\n{busy}");
        }
    }
}
