//! What a Global Duty Review leaves, and the vault's upkeep done as one starts (decisions D145,
//! D149): the passes kept in `~/.nypi/dmn/passes.jsonl` (the path, and every kind and reason a
//! line of it ever held, stay as they were when the file belonged to the default mode network,
//! D37), which only the harness writes, and `consolidate`, which puts settled workspaces away and
//! lists what is left to file. When a review is due is `global_review.rs`'s; what one opens with
//! is the briefing pack's (`briefing.rs`).

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Paths;
use crate::ledger::Ledger;

/// Which engine a pass was of. Since decision D145 there is one, and every pass counts among the
/// day's reviews; the older names stay so that every line of `dmn/passes.jsonl` still reads (a
/// line from before D142 has no `kind` and is a `Dmn` pass).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PassKind {
    /// An idle pass of the default mode network (before D145), and what a line without a kind is.
    #[default]
    Dmn,
    /// A timed goal review (D142 to D145).
    #[serde(alias = "goal_review", alias = "goalreview")]
    GoalReview,
    /// An Autopilot pass (D142 to D145).
    Autopilot,
    /// A Global Duty Review (decision D145): what is written now.
    #[serde(alias = "global_review", alias = "globalreview")]
    GlobalReview,
}

/// Why a pass ran. The first three are written now (decision D145); the others are read from
/// lines older than it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Why {
    /// Work had been quiet for ten minutes.
    Quiet,
    /// An hour had passed since the last review, whatever was working.
    Periodic,
    /// The user asked for one (`nypi review run`, `nypi goals review`).
    Manual,
    Idle,
    Interval,
    #[serde(rename = "goalReview", alias = "goal_review", alias = "goalreview")]
    GoalReview,
    Autopilot,
}

impl Why {
    /// The word a pass is recorded and a `Trigger::Idle` is named with.
    pub fn word(self) -> &'static str {
        match self {
            Why::Quiet => "quiet",
            Why::Periodic => "periodic",
            Why::Manual => "manual",
            Why::Idle => "idle",
            Why::Interval => "interval",
            Why::GoalReview => "goalReview",
            Why::Autopilot => "autopilot",
        }
    }

    /// The reason a `Trigger::Idle` named with `word`; a word nobody writes now is a review
    /// somebody asked for.
    pub fn of_word(word: &str) -> Why {
        match word {
            "quiet" => Why::Quiet,
            "periodic" => Why::Periodic,
            _ => Why::Manual,
        }
    }

    /// What the review is told of why it runs, in its opening line.
    pub fn told(self) -> &'static str {
        match self {
            Why::Quiet => "work has been quiet for ten minutes",
            Why::Periodic => "an hour has passed since the last review",
            _ => "asked for by hand",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// It looked and did nothing.
    Nothing,
    /// It acted: started or steered a task, changed a store, or had chat tell the user.
    Note,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pass {
    pub at: String,
    /// Which engine it was of; `dmn` for a line without one, so every older file still reads.
    #[serde(default)]
    pub kind: PassKind,
    pub why: Why,
    pub outcome: Outcome,
    pub tokens: u64,
    pub cost: f64,
    #[serde(default)]
    pub task: Option<String>,
    /// The note sent to the user, if any.
    #[serde(default)]
    pub note: Option<String>,
    /// The Principal's activation the review was (decision D135: a record says what it is of);
    /// None in lines older than decision D145, and in those of a review run by hand where no
    /// Principal was (before decision D149).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation: Option<String>,
}

impl Pass {
    /// A Global Duty Review that ended now.
    pub fn now(why: Why, outcome: Outcome) -> Pass {
        Pass {
            at: Utc::now().to_rfc3339(),
            kind: PassKind::GlobalReview,
            why,
            outcome,
            tokens: 0,
            cost: 0.0,
            task: None,
            note: None,
            activation: None,
        }
    }
}

/// Keep daily totals and chronological positions as the canonical pass log advances.
#[derive(Default)]
struct Passes {
    records: std::sync::Arc<Vec<Pass>>,
    days: std::collections::BTreeMap<chrono::NaiveDate, (usize, u64, f64)>,
}
impl crate::jsonl::LogFold for Passes {
    fn apply(&mut self, line: &str, _: u64) {
        if let Ok(pass) = serde_json::from_str::<Pass>(line) {
            if let Some(at) = parse(&pass.at) {
                let total = self.days.entry(at.with_timezone(&chrono::Local).date_naive()).or_default();
                total.0 += 1;
                total.1 = total.1.saturating_add(pass.tokens);
                total.2 += pass.cost;
            }
            std::sync::Arc::make_mut(&mut self.records).push(pass);
        }
    }
}

pub struct PassLog {
    path: PathBuf,
}

impl PassLog {
    pub fn new(path: PathBuf) -> Self {
        PassLog { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&self, pass: &Pass) -> std::io::Result<()> {
        crate::jsonl::append(&self.path, pass)
    }

    /// Every pass, oldest first, as a snapshot shared with other readers: only what was
    /// appended since this process last read the log is parsed (jsonl.rs).
    pub fn passes(&self) -> std::sync::Arc<Vec<Pass>> {
        crate::jsonl::Folded::shared(&self.path).last_good(|s: &Passes| s.records.clone())
    }

    pub fn load(&self) -> Vec<Pass> {
        self.passes().as_ref().clone()
    }

    /// Passes and tokens since local midnight, of every kind. A count to show, never a limit:
    /// nothing holds a review back for what the day already holds (decision D146).
    pub fn today(&self, now: DateTime<Utc>) -> (usize, u64) {
        crate::jsonl::Folded::shared(&self.path).last_good(|s: &Passes| {
            let (n, tokens, _) =
                s.days.get(&now.with_timezone(&chrono::Local).date_naive()).copied().unwrap_or_default();
            (n, tokens)
        })
    }

    /// The current day's totals and a bounded recent tail, from the same log position.
    pub fn recent_day(&self, now: DateTime<Utc>, limit: usize) -> std::io::Result<(usize, f64, Vec<Pass>)> {
        crate::jsonl::Folded::shared(&self.path).read(|s: &Passes| {
            let (count, _, cost) =
                s.days.get(&now.with_timezone(&chrono::Local).date_naive()).copied().unwrap_or_default();
            (count, cost, s.records.iter().rev().take(limit).cloned().collect())
        })
    }
}

fn parse(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text).ok().map(|t| t.with_timezone(&Utc))
}

/// What the vault needs from a review (decision D81): what the harness put away itself, and
/// what is there for Lucia to file, distil, or write up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Consolidation {
    /// Workspaces of settled tasks moved to the archive now: from, to.
    pub archived: Vec<(String, String)>,
    /// Notes in the inbox nobody filed yet, oldest first.
    pub inbox: Vec<String>,
    /// Lessons recent reflections drew, newest first: the stuff playbooks are made of.
    pub lessons: Vec<String>,
}

/// Lessons shown to a review; more wait for the next one.
const LESSONS_SHOWN: usize = 12;

/// The vault's upkeep as a review starts (decision D149: never for one that was asked for and let
/// go). The part that needs no judgement is done here: a task's workspace is moved to
/// `90-archive/YYYY-MM/` once the task has been settled for `archive_after_days`. A workspace no
/// task of the ledger names is left alone, as is one whose task is open or waits on the user. The
/// rest is listed for the review to work on. Nothing outside the vault is written, and a vault
/// that does not exist yet is not made for this.
pub fn consolidate(paths: &Paths, archive_after_days: u64, now: DateTime<Utc>) -> Consolidation {
    let mut found = Consolidation::default();
    if !paths.vault().is_dir() {
        return found;
    }
    let Ok(vault) = nypi_vault::vault::Vault::open(&paths.vault()) else { return found };
    let ledger = Ledger::new(paths.ledger());
    let workspaces = vault.list(nypi_vault::vault::WORKSPACES).unwrap_or_default();
    for workspace in workspaces.into_iter().filter(|entry| entry.is_dir) {
        let Ok(of_it) = ledger.workspace_tasks(&workspace.path) else { continue };
        if of_it.is_empty() {
            continue;
        }
        // Every round of the task is over, and the last of them long enough ago.
        let mut newest: Option<DateTime<Utc>> = None;
        let mut settled = true;
        for task in of_it {
            settled &= task.state.is_terminal();
            newest = newest.max(parse(&task.heartbeat_at));
        }
        let old = newest.is_some_and(|at| (now - at).num_days() >= archive_after_days as i64);
        if settled
            && old
            && let Ok(to) = vault.archive(&workspace.path, &newest.unwrap_or(now).format("%Y-%m").to_string())
        {
            found.archived.push((workspace.path, to));
        }
    }
    found.inbox = vault
        .list(nypi_vault::vault::INBOX)
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.path)
        .collect();
    found.inbox.sort();

    // Reflections are files named for their day, newest last.
    let mut reflections: Vec<PathBuf> = std::fs::read_dir(crate::reflection::reflections_dir(paths))
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    reflections.sort();
    for file in reflections.iter().rev() {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        let lessons = text
            .split("\n## ")
            .filter(|section| section.starts_with("Lessons"))
            .flat_map(|section| section.lines().filter_map(|line| line.strip_prefix("- ")))
            .map(|lesson| lesson.trim().to_string());
        found.lessons.extend(lessons);
        if found.lessons.len() >= LESSONS_SHOWN {
            found.lessons.truncate(LESSONS_SHOWN);
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three in the afternoon today, here: an hour either way is the same local day.
    fn afternoon() -> DateTime<Utc> {
        chrono::Local::now()
            .date_naive()
            .and_hms_opt(15, 0, 0)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .earliest()
            .unwrap()
            .with_timezone(&Utc)
    }

    /// Every line `dmn/passes.jsonl` ever held still reads (decision D145): one from before D142
    /// without a kind, D142's three kinds with their reasons, and what is written now. Each keeps
    /// its tokens and cost, and all of them count among the day's reviews.
    #[test]
    fn every_older_pass_still_reads_and_counts_once() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let now = afternoon();
        let at = (now - chrono::Duration::hours(1)).to_rfc3339();
        let lines = [
            serde_json::json!({ "at": at, "why": "idle", "outcome": "nothing", "tokens": 1200, "cost": 0.01 }),
            serde_json::json!({ "at": at, "kind": "dmn", "why": "interval", "outcome": "note", "tokens": 300,
                "cost": 0.02, "note": "Filed two notes." }),
            serde_json::json!({ "at": at, "kind": "goalReview", "why": "goalReview", "outcome": "note",
                "tokens": 5000, "cost": 0.03, "task": "t-7" }),
            serde_json::json!({ "at": at, "kind": "goal_review", "why": "goal_review", "outcome": "failed",
                "tokens": 0, "cost": 0.0 }),
            serde_json::json!({ "at": at, "kind": "autopilot", "why": "autopilot", "outcome": "nothing",
                "tokens": 900, "cost": 0.04 }),
            serde_json::json!({ "at": at, "kind": "globalReview", "why": "quiet", "outcome": "note", "tokens": 40,
                "cost": 0.05 }),
            serde_json::json!({ "at": at, "kind": "globalReview", "why": "periodic", "outcome": "nothing",
                "tokens": 60, "cost": 0.06, "activation": "a-9" }),
            // Yesterday's: read, and not counted today.
            serde_json::json!({ "at": (now - chrono::Duration::hours(30)).to_rfc3339(), "kind": "autopilot",
                "why": "manual", "outcome": "note", "tokens": 7, "cost": 1.0 }),
        ];
        std::fs::create_dir_all(paths.dmn_passes().parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(paths.dmn_passes(), text).unwrap();

        let log = PassLog::new(paths.dmn_passes());
        let passes = log.load();
        let kinds: Vec<PassKind> = passes.iter().map(|pass| pass.kind).collect();
        assert_eq!(
            kinds,
            [
                PassKind::Dmn,
                PassKind::Dmn,
                PassKind::GoalReview,
                PassKind::GoalReview,
                PassKind::Autopilot,
                PassKind::GlobalReview,
                PassKind::GlobalReview,
                PassKind::Autopilot
            ]
        );
        let whys: Vec<Why> = passes.iter().map(|pass| pass.why).collect();
        assert_eq!(
            whys,
            [
                Why::Idle,
                Why::Interval,
                Why::GoalReview,
                Why::GoalReview,
                Why::Autopilot,
                Why::Quiet,
                Why::Periodic,
                Why::Manual
            ]
        );
        assert_eq!(passes.iter().map(|pass| pass.tokens).sum::<u64>(), 7507);
        assert!((passes.iter().map(|pass| pass.cost).sum::<f64>() - 1.21).abs() < 1e-9);
        assert_eq!((passes[1].note.as_deref(), passes[2].task.as_deref()), (Some("Filed two notes."), Some("t-7")));
        assert_eq!((passes[5].activation.as_deref(), passes[6].activation.as_deref()), (None, Some("a-9")));
        assert_eq!(log.today(now), (7, 7500), "every kind of today, and none of yesterday");

        // What is written now reads back as it was, beside the old lines.
        log.append(&Pass { at: now.to_rfc3339(), tokens: 11, ..Pass::now(Why::Manual, Outcome::Failed) }).unwrap();
        let last = log.load().pop().unwrap();
        assert_eq!((last.kind, last.why, last.outcome), (PassKind::GlobalReview, Why::Manual, Outcome::Failed));
        assert_eq!(log.today(now), (8, 7511));
        let written = std::fs::read_to_string(paths.dmn_passes()).unwrap();
        assert!(written.lines().last().unwrap().contains(r#""kind":"globalReview","why":"manual""#), "{written}");
    }

    #[test]
    fn a_reason_is_named_by_one_word_and_read_back_from_it() {
        for why in [Why::Quiet, Why::Periodic, Why::Manual] {
            assert_eq!(Why::of_word(why.word()), why);
            assert_eq!(serde_json::to_value(why).unwrap(), serde_json::json!(why.word()));
        }
        // What an older hand-over called it is a review somebody asked for.
        assert_eq!(Why::of_word("goal review"), Why::Manual);
        assert_eq!(Why::Quiet.told(), "work has been quiet for ten minutes");
    }

    #[test]
    fn a_review_puts_settled_workspaces_away_and_lists_what_needs_filing() {
        use crate::ledger::{LedgerEvent, TaskId, TaskState};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let now = afternoon();
        assert_eq!(consolidate(&paths, 7, now), Consolidation::default(), "no vault: nothing is made for this");
        assert!(!paths.vault().exists());

        let vault = nypi_vault::vault::Vault::open(&paths.vault()).unwrap();
        let write = |path: &str| vault.write(path, "x", nypi_vault::vault::WriteMode::Replace).unwrap();
        for workspace in ["old-done", "old-open", "fresh-done", "nobodys"] {
            write(&format!("10-workspaces/{workspace}/findings.md"));
        }
        write("00-inbox/261119-0900-shared-article.md");
        write("00-inbox/261118-1200-note.md");
        let ledger = Ledger::new(paths.ledger());
        let task = |id: &str, workspace: &str, days_ago: i64, state: TaskState| {
            let at = (now - chrono::Duration::days(days_ago)).to_rfc3339();
            let id = TaskId(id.into());
            let created = LedgerEvent::Created {
                task: id.clone(),
                at: at.clone(),
                goal: "g".into(),
                prompt: "p".into(),
                owner: "lucia".into(),
                origin: "cli".into(),
                parent: None,
                session_id: "s".into(),
                session_path: None,
                cwd: "/".into(),
                remote: None,
                pid: 1,
                pulse: None,
            };
            ledger.append(&created).unwrap();
            let linked = LedgerEvent::Workspace {
                task: id.clone(),
                at: at.clone(),
                workspace: format!("10-workspaces/{workspace}"),
            };
            ledger.append(&linked).unwrap();
            ledger.append(&LedgerEvent::State { task: id, at, state, note: String::new() }).unwrap();
        };
        task("t-1", "old-done", 9, TaskState::Done);
        // A second round of the same task, later: the workspace is as old as its last round.
        task("t-2", "old-done", 8, TaskState::Done);
        task("t-3", "old-open", 30, TaskState::BlockedOnUser);
        task("t-4", "fresh-done", 2, TaskState::Done);
        let reflections = crate::reflection::reflections_dir(&paths);
        std::fs::create_dir_all(&reflections).unwrap();
        let reflection = "# Reflection\n\n## Lessons (added)\n- Run the reproduction before the fix.\n\n## Skill proposals\n- **x**: y\n";
        std::fs::write(reflections.join("2026-11-18-t-1.md"), reflection).unwrap();

        let found = consolidate(&paths, 7, now);
        let month = (now - chrono::Duration::days(8)).format("%Y-%m").to_string();
        assert_eq!(found.archived, [("10-workspaces/old-done".to_string(), format!("90-archive/{month}/old-done"))]);
        assert!(paths.vault().join(format!("90-archive/{month}/old-done/findings.md")).is_file());
        // An open task's workspace, a recent one, and one no task names all stay.
        for kept in ["old-open", "fresh-done", "nobodys"] {
            assert!(paths.vault().join("10-workspaces").join(kept).is_dir(), "{kept}");
        }
        assert_eq!(found.inbox, ["00-inbox/261118-1200-note.md", "00-inbox/261119-0900-shared-article.md"]);
        assert_eq!(found.lessons, ["Run the reproduction before the fix."]);

        // Again: nothing is archived twice, and what is left to file is still listed.
        let again = consolidate(&paths, 7, now);
        assert!(again.archived.is_empty());
        assert_eq!((again.inbox, again.lessons), (found.inbox, found.lessons));
    }
}
