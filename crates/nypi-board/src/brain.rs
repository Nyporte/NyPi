//! What Lucia keeps, read-only, for the board's Brain view (decision D107): Memory, the
//! Portrait, the Self prompt and Reflections, Global Duty Reviews, Assets, the Outbox, Specialists, and
//! the schedules. Each is read through its own store's reader, from the file the harness keeps
//! it in. Secrets appear only as `cred://` handles: the secret store is never opened here, and a
//! memory marked sensitive keeps its text off the board. Every answer is scrubbed again as the
//! board sends it.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Utc};
use nypi_board_proto::{
    AssetItem, AssetsView, BrainSummary, CommandWhen, EvidenceQuote, MemoryItem, MemoryList, OutboxItem, OutboxStatus,
    PortraitTrait, PortraitView, Provenance, ReflectionItem, ReviewOutcome, ReviewPass, ReviewView, ReviewWhy,
    ScheduleAction, ScheduleItem, ScheduleTrigger, SchedulesView, SelfView, SpecialistItem, SpecialistKind, Weekday,
};
use nypi_core::config::{Paths, Settings};
use nypi_core::read_model::{ReadCache, activations};
use nypi_core::review_log::{Outcome, PassLog, Why};
use nypi_core::schedule::{self, ScheduleStore};
use nypi_vault::vault::Vault;

use super::failure::ReadError;
use super::traces::{Roots, ms_of};

/// Memories `/api/brain/memories` sends at most.
const MEMORIES_SHOWN: usize = 1000;
/// Reflections, reviews, and notices listed at most, newest first.
const REFLECTIONS_SHOWN: usize = 50;
const PASSES_SHOWN: usize = 100;
const NOTICES_SHOWN: usize = 200;
/// How far an activation may be from the firing it belongs to, or from a review's pass that
/// does not name its activation (one written before decision D145).
const PASS_SLACK_MS: i64 = 5 * 60_000;

/// What `/api/brain/memories` was asked for.
#[derive(Clone, Debug, Default)]
pub struct MemoryQuery {
    pub q: Option<String>,
    /// `recent`, `importance`, or `recalls`.
    pub sort: String,
    pub limit: usize,
}

impl MemoryQuery {
    pub fn from_query(query: &str) -> MemoryQuery {
        let get = |key: &str| {
            super::web::pairs(query).into_iter().find(|(k, _)| k == key).map(|(_, v)| v).filter(|v| !v.is_empty())
        };
        MemoryQuery {
            q: get("q"),
            sort: get("sort").unwrap_or_else(|| "recent".into()),
            limit: get("limit").and_then(|n| n.parse().ok()).unwrap_or(200),
        }
    }
}

fn modified(path: &Path) -> Option<String> {
    let at = std::fs::metadata(path).and_then(|meta| meta.modified()).ok()?;
    Some(DateTime::<Utc>::from(at).to_rfc3339())
}

/// A value's tag as it is written (`P0 User`, `native`), for a line of the board's own English.
pub(super) fn label<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value).ok().and_then(|value| value.as_str().map(str::to_string)).unwrap_or_default()
}

fn reflection_files(paths: &Paths) -> Vec<std::path::PathBuf> {
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(nypi_core::reflection::reflections_dir(paths))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
                .collect()
        })
        .unwrap_or_default();
    // Names begin with the date, so the newest sort last.
    files.sort();
    files.reverse();
    files
}

fn specialists(paths: &Paths) -> Vec<nypi_core::specialist::Specialist> {
    // The global ones: a project's count only in a folder the user trusts, and the board has none.
    nypi_core::specialist::load_all(paths, &paths.home).0
}

/// `/api/brain/summary`: how much of each kind Lucia keeps, for the Brain view's tabs.
pub fn summary(paths: &Paths, settings: &Settings, now: DateTime<Utc>) -> Result<BrainSummary, ReadError> {
    let notes = Vault::open_existing(&paths.vault()).map(|vault| vault.note_files("")).unwrap_or_default();
    Ok(BrainSummary {
        agent: settings.agent_name.clone(),
        vault_notes: notes.len() as u32,
        memories: nypi_vault::episodic::MemoryStore::new(paths.memory()).snapshot()?.len() as u32,
        portrait_traits: nypi_core::portrait::Portrait::new(paths.portrait()).try_load()?.len() as u32,
        reflections: reflection_files(paths).len() as u32,
        reviews_today: PassLog::new(paths.dmn_passes()).try_today(now)?.0 as u32,
        assets: nypi_vault::assets::AssetRegistry::new(paths.assets()).try_list()?.len() as u32,
    })
}

/// `/api/brain/memories`: a memory marked sensitive shows that it is there, never its text,
/// and is found by its tags only.
pub fn memories(paths: &Paths, ask: &MemoryQuery) -> Result<MemoryList, ReadError> {
    let mut found: Vec<nypi_vault::episodic::Memory> = nypi_vault::episodic::MemoryStore::new(paths.memory()).load()?;
    if let Some(q) = ask.q.as_ref().map(|q| q.to_lowercase()) {
        found.retain(|memory| {
            let tags = memory.tags.iter().any(|tag| tag.to_lowercase().contains(&q));
            tags || (!memory.is_sensitive() && memory.text.to_lowercase().contains(&q))
        });
    }
    match ask.sort.as_str() {
        "importance" => found.sort_by(|a, b| b.importance.total_cmp(&a.importance).then(b.created.cmp(&a.created))),
        "recalls" => found.sort_by(|a, b| b.recall_count.cmp(&a.recall_count).then(b.created.cmp(&a.created))),
        _ => found.sort_by(|a, b| b.created.cmp(&a.created)),
    }
    let total = found.len() as u32;
    found.truncate(ask.limit.clamp(1, MEMORIES_SHOWN));
    let memories = found
        .into_iter()
        .map(|memory| {
            let sensitive = memory.is_sensitive();
            let provenance = &memory.provenance;
            let source = Provenance {
                by: provenance.by.clone(),
                task: provenance.task.clone(),
                session: provenance.session.clone(),
            };
            MemoryItem {
                id: memory.id,
                text: if sensitive { String::new() } else { memory.text },
                sensitive,
                kind: label(&memory.kind),
                tags: memory.tags,
                importance: memory.importance,
                created: memory.created,
                last_recalled: memory.last_recalled,
                recalls: memory.recall_count,
                source,
            }
        })
        .collect();
    Ok(MemoryList { memories, total })
}

/// `/api/brain/portrait`: each trait with the user's own words it rests on.
pub fn portrait(paths: &Paths) -> Result<PortraitView, ReadError> {
    let traits = nypi_core::portrait::Portrait::new(paths.portrait()).try_load()?;
    let updated = traits.iter().map(|t| t.updated.clone()).max();
    let traits = traits
        .into_iter()
        .map(|t| PortraitTrait {
            id: t.id,
            category: t.category.label().to_string(),
            text: t.text,
            shown: t.shown as u32,
            created: t.created,
            updated: t.updated,
            evidence: t.evidence.into_iter().map(|e| EvidenceQuote { at: e.at, quote: e.quote }).collect(),
        })
        .collect();
    Ok(PortraitView { traits, updated })
}

/// A reflection as `reflection.rs` writes it: a title line, then sections of bullets.
fn reflection(path: &Path) -> Option<ReflectionItem> {
    let text = std::fs::read_to_string(path).ok()?;
    let title = text.lines().find(|line| !line.trim().is_empty()).unwrap_or_default();
    let title = title.trim_start_matches('#').trim().to_string();
    // `YYYY-MM-DD-<task>.md`.
    let name = path.file_stem()?.to_string_lossy().into_owned();
    let task = name.get(11..).filter(|task| !task.is_empty()).map(str::to_string);
    let mut proposals = Vec::new();
    let mut in_section = false;
    for line in text.lines() {
        if line.starts_with("## ") {
            in_section = true;
            continue;
        }
        if in_section && let Some(item) = line.trim_start().strip_prefix("- ") {
            proposals.push(item.trim().replace("**", ""));
        }
    }
    Some(ReflectionItem { at: modified(path).unwrap_or_default(), title, task, text, proposals })
}

/// `/api/brain/self`: the agent's Self prompt, and the newest Reflections.
pub fn self_view(paths: &Paths, settings: &Settings) -> Result<SelfView, ReadError> {
    let path = paths.self_prompt(&settings.agent_name);
    // None written yet is empty; one that is there and cannot be read is not shown as none.
    let text = match std::fs::read(&path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(ReadError::io("The Self prompt", &error)),
    };
    Ok(SelfView {
        agent: settings.agent_name.clone(),
        bytes: text.len() as u64,
        text,
        modified: modified(&path),
        reflections: reflection_files(paths)
            .iter()
            .take(REFLECTIONS_SHOWN)
            .filter_map(|path| reflection(path))
            .collect(),
    })
}

/// Why a review ran, on the wire: the pass log's reason, each to its own tag.
pub(super) fn why(why: Why) -> ReviewWhy {
    match why {
        Why::Quiet => ReviewWhy::Quiet,
        Why::Periodic => ReviewWhy::Periodic,
        Why::Manual => ReviewWhy::Manual,
        Why::Idle => ReviewWhy::Idle,
        Why::Interval => ReviewWhy::Interval,
        Why::GoalReview => ReviewWhy::GoalReview,
        Why::Autopilot => ReviewWhy::Autopilot,
    }
}

/// What came of a review, on the wire.
pub(crate) fn outcome(outcome: Outcome) -> ReviewOutcome {
    match outcome {
        Outcome::Nothing => ReviewOutcome::Nothing,
        Outcome::Note => ReviewOutcome::Note,
        Outcome::Failed => ReviewOutcome::Failed,
    }
}

/// `/api/brain/review`: the Global Duty Review (decisions D145, D149) as its pass log tells it:
/// the switch, today's reviews of every kind (a count: no limit stands beside it, decision D146),
/// and the passes with the traces they are in. A pass names the Principal's activation it was; one
/// older than that is found by the task it started or the review activation that began near it.
pub fn review(
    reads: &ReadCache,
    paths: &Paths,
    settings: &Settings,
    now: DateTime<Utc>,
) -> Result<ReviewView, ReadError> {
    let mut passes = nypi_vault::jsonl::records::<nypi_core::review_log::Pass>(&paths.dmn_passes())?.as_ref().clone();
    let midnight = now.with_timezone(&chrono::Local).date_naive();
    let is_today = |at: &str| {
        DateTime::parse_from_rfc3339(at).is_ok_and(|at| at.with_timezone(&chrono::Local).date_naive() == midnight)
    };
    // Every kind counts: an older engine's pass was a review of the day too.
    let used_today = passes.iter().filter(|pass| is_today(&pass.at)).count() as u32;
    let cost_today = passes.iter().filter(|pass| is_today(&pass.at)).map(|pass| pass.cost).sum();
    passes.reverse();
    passes.truncate(PASSES_SHOWN);
    let roots = Roots::open(reads, paths)?;
    let lines = nypi_vault::jsonl::records::<nypi_core::principal::ActivationLine>(&paths.activations_index())?;
    let idle: Vec<(i64, &str)> = lines
        .iter()
        .filter(|line| line.kind == "idle" && line.state == "created")
        .filter_map(|line| ms_of(&line.at).map(|at| (at, line.id.as_str())))
        .collect();
    let passes = passes
        .into_iter()
        .map(|pass| {
            let at = ms_of(&pass.at).unwrap_or_default();
            let named = pass.activation.as_deref().and_then(|id| roots.of_activation(id));
            let trace_id = named.or_else(|| pass.task.as_deref().and_then(|task| roots.of_task(task))).or_else(|| {
                idle.iter()
                    .filter(|(created, _)| (created - at).abs() <= PASS_SLACK_MS)
                    .min_by_key(|(created, _)| (created - at).abs())
                    .and_then(|(_, id)| roots.of_activation(id))
            });
            ReviewPass {
                why: why(pass.why),
                outcome: outcome(pass.outcome),
                at: pass.at,
                tokens: pass.tokens,
                cost: pass.cost,
                task: pass.task,
                note: pass.note,
                trace_id,
            }
        })
        .collect();
    Ok(ReviewView { enabled: settings.global_review.enabled, used_today, cost_today, passes })
}

/// `/api/brain/assets`: the registry (secrets by handle only), the outbox, the specialists.
pub fn assets(paths: &Paths) -> Result<AssetsView, ReadError> {
    let assets = nypi_vault::assets::AssetRegistry::new(paths.assets())
        .try_list()?
        .into_iter()
        .map(|record| AssetItem {
            id: record.id,
            kind: record.kind.label().to_string(),
            steward: label(&record.steward),
            name: record.name,
            identifier: record.identifier,
            // The registry keeps handles only; anything else is not shown.
            secret_refs: record.secret_refs.into_iter().filter(|handle| handle.starts_with("cred://")).collect(),
            renews_at: record.renews_at,
            notes: record.notes,
            updated_at: record.updated_at,
        })
        .collect();
    let mut notices = nypi_core::outbox::Outbox::new(paths.outbox()).try_load()?;
    notices.reverse();
    notices.truncate(NOTICES_SHOWN);
    let outbox = notices
        .into_iter()
        .map(|notice| {
            let status = if !notice.delivered.is_empty() {
                OutboxStatus::Sent
            } else if notice.seen_by.is_some() {
                OutboxStatus::Seen
            } else if notice.attempts > 0 {
                OutboxStatus::Failed
            } else {
                OutboxStatus::Pending
            };
            OutboxItem {
                id: notice.id,
                at: notice.at,
                level: label(&notice.level).to_lowercase(),
                source: notice.source,
                text: notice.text,
                task: notice.task.map(|task| task.0),
                status,
                delivered: notice.delivered,
                failed: notice.failed,
                attempts: notice.attempts,
                last_attempt: notice.last_attempt,
            }
        })
        .collect();
    let specialists = specialists(paths)
        .into_iter()
        .map(|specialist| SpecialistItem {
            name: specialist.name,
            kind: match specialist.profile.kind {
                nypi_core::specialist::SpecialistKind::Native => SpecialistKind::Native,
                nypi_core::specialist::SpecialistKind::External => SpecialistKind::External,
            },
            description: specialist.profile.description,
            domain: specialist.profile.domain,
            model: specialist.profile.model,
            tools: specialist.profile.tools.unwrap_or_default(),
        })
        .collect();
    Ok(AssetsView { assets, outbox, specialists })
}

/// A schedule's trigger in its parts (decision D148): the page says them in words, so the board
/// makes no sentence of them.
fn trigger(trigger: &schedule::Trigger) -> ScheduleTrigger {
    match trigger {
        // The instant it names, as every time on the wire is; as it was written if it reads as none.
        schedule::Trigger::At { at } => ScheduleTrigger::At {
            at: schedule::parse_time(at).map_or_else(|| at.clone(), |instant| instant.to_rfc3339()),
        },
        schedule::Trigger::Every { minutes } => ScheduleTrigger::Every { minutes: *minutes },
        // The days as the scheduler reads them (`schedule::next_daily`): a name it cannot read counts
        // for nothing, there as here, and no day named is every day.
        schedule::Trigger::Daily { time, weekdays } => ScheduleTrigger::Daily {
            time: time.clone(),
            weekdays: weekdays.iter().filter_map(|day| schedule::weekday(day)).map(weekday).collect(),
        },
        schedule::Trigger::FileChanged { path } => ScheduleTrigger::FileChanged { path: path.clone() },
        schedule::Trigger::Command { command, every_minutes, when } => ScheduleTrigger::Command {
            command: command.clone(),
            every_minutes: *every_minutes,
            when: match when {
                schedule::CommandWhen::Succeeds => CommandWhen::Succeeds,
                schedule::CommandWhen::Changes => CommandWhen::Changes,
            },
        },
    }
}

fn weekday(day: chrono::Weekday) -> Weekday {
    match day {
        chrono::Weekday::Mon => Weekday::Mon,
        chrono::Weekday::Tue => Weekday::Tue,
        chrono::Weekday::Wed => Weekday::Wed,
        chrono::Weekday::Thu => Weekday::Thu,
        chrono::Weekday::Fri => Weekday::Fri,
        chrono::Weekday::Sat => Weekday::Sat,
        chrono::Weekday::Sun => Weekday::Sun,
    }
}

/// `/api/schedules`: every schedule, the active ones first, with the activation each last
/// started and its trace.
pub fn schedules(reads: &ReadCache, paths: &Paths, now: DateTime<Utc>) -> Result<SchedulesView, ReadError> {
    let mut all = ScheduleStore::new(paths.schedules()).try_load_all()?;
    all.sort_by_key(|schedule| schedule.finished);
    // The newest activation each schedule's prompt started, from the activations' own triggers;
    // only schedules that fired have one.
    let mut waiting: HashSet<&str> =
        all.iter().filter(|schedule| schedule.last_fired.is_some()).map(|schedule| schedule.id.as_str()).collect();
    let mut started: HashMap<String, String> = HashMap::new();
    let lines = nypi_vault::jsonl::records::<nypi_core::principal::ActivationLine>(&paths.activations_index())?;
    // Back to the oldest of their last firings, not to when the oldest schedule was made: a firing
    // that only notified has no activation to find, however far back it is looked for.
    let fired = all.iter().filter_map(|schedule| ms_of(schedule.last_fired.as_deref()?)).min();
    let floor = fired.unwrap_or(now.timestamp_millis()) - PASS_SLACK_MS;
    for line in lines.iter().rev().take_while(|line| ms_of(&line.at).is_none_or(|at| at >= floor)) {
        if waiting.is_empty() {
            break;
        }
        if line.kind == "schedulePrompt"
            && line.state == "created"
            && let Some(act) = activations::try_act(reads, paths, &line.id)?
            && let Some(schedule) = act.schedule()
            && waiting.remove(schedule)
        {
            started.insert(schedule.to_string(), line.id.clone());
        }
    }
    let roots = Roots::open(reads, paths)?;
    let schedules = all
        .into_iter()
        .map(|schedule| {
            let next = schedule.next_fire(now).map(|at| at.to_rfc3339());
            let last_activation = started.get(&schedule.id).cloned();
            let last_trace =
                last_activation.as_deref().and_then(|id| roots.of_activation(id)).or(last_activation.clone());
            let action = match &schedule.action {
                schedule::Action::Notify { .. } => ScheduleAction::Notify,
                schedule::Action::Prompt { .. } => ScheduleAction::Prompt,
            };
            let folder = |path: &Path| {
                path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
            };
            ScheduleItem {
                trigger: trigger(&schedule.trigger),
                action,
                repeat: !schedule.is_one_shot(),
                text: schedule.action.text().to_string(),
                place: match &schedule.remote {
                    Some(remote) => format!("{} on {}", folder(Path::new(&remote.folder)), remote.device),
                    None => folder(&schedule.cwd),
                },
                id: schedule.id,
                by: schedule.by,
                finished: schedule.finished,
                created: schedule.created,
                last_fired: schedule.last_fired,
                next_fire: next,
                fired: schedule.fired as u32,
                goal_id: schedule.goal,
                last_activation,
                last_trace,
            }
        })
        .collect();
    Ok(SchedulesView { schedules })
}

#[cfg(test)]
mod tests {
    use super::super::fixture::{Home, TaskSpec, created, finished};
    use super::*;
    use nypi_core::principal::Priority;
    use nypi_core::schedule::Trigger;
    use nypi_vault::episodic::{MemoryEvent, MemoryStore, Provenance};

    fn memory(home: &Home, id: &str, ago: i64, text: &str, importance: f64, sensitive: bool) -> MemoryEvent {
        MemoryEvent::Added {
            id: id.into(),
            at: home.ago(ago),
            text: text.into(),
            tags: vec!["shop".into()],
            kind: Default::default(),
            importance,
            provenance: Provenance { session: None, task: Some("t-1".into()), by: "lucia".into() },
            emotion: None,
            sensitive,
            embedding: None,
        }
    }

    #[test]
    fn memories_sort_search_and_keep_sensitive_text_off_the_board() {
        let home = Home::new();
        let store = MemoryStore::new(home.paths.memory());
        store.append(&memory(&home, "m-1", 300, "The shop opens in May", 0.9, false)).unwrap();
        store.append(&memory(&home, "m-2", 200, "Prefers tea", 0.2, false)).unwrap();
        store.append(&memory(&home, "m-3", 100, "A hospital visit in May", 0.5, true)).unwrap();
        for _ in 0..3 {
            store.append(&MemoryEvent::Recalled { id: "m-2".into(), at: home.ago(50) }).unwrap();
        }
        let ids = |ask: &str| {
            let list = memories(&home.paths, &MemoryQuery::from_query(ask)).unwrap();
            (list.memories.iter().map(|memory| memory.id.clone()).collect::<Vec<_>>(), list.total)
        };
        assert_eq!(ids("").0, ["m-3", "m-2", "m-1"]);
        assert_eq!(ids("sort=importance").0, ["m-1", "m-3", "m-2"]);
        assert_eq!(ids("sort=recalls").0[0], "m-2");
        // The sensitive one is found by its tags, never by its words.
        assert_eq!(ids("q=may").0, ["m-1"]);
        assert_eq!(ids("q=shop").1, 3);
        assert_eq!(ids("limit=1"), (vec!["m-3".to_string()], 3));
        let list = memories(&home.paths, &MemoryQuery::from_query("")).unwrap();
        let sensitive = &list.memories[0];
        assert!(sensitive.sensitive && sensitive.text.is_empty());
        assert_eq!(list.memories[1].recalls, 3);
        assert_eq!(list.memories[2].kind, "fact");
        let source = &list.memories[2].source;
        assert_eq!(
            (source.by.as_str(), source.task.as_deref(), source.session.as_deref()),
            ("lucia", Some("t-1"), None)
        );
    }

    #[test]
    fn the_portrait_self_and_reflections_read_as_written() {
        let home = Home::new();
        let portrait = nypi_core::portrait::Portrait::new(home.paths.portrait());
        let evidence = nypi_core::portrait::Evidence {
            quote: "keep it short".into(),
            pulse: "p-1".into(),
            session: "s1".into(),
            at: home.ago(100),
        };
        portrait
            .append(&nypi_core::portrait::PortraitEvent::Added {
                id: "tr-1".into(),
                at: home.ago(100),
                category: nypi_core::portrait::Category::Style,
                text: "Likes short answers".into(),
                evidence: vec![evidence],
            })
            .unwrap();
        let view = super::portrait(&home.paths).unwrap();
        assert_eq!(view.traits.len(), 1);
        let shown = &view.traits[0];
        assert_eq!(
            (shown.category.as_str(), shown.shown, shown.evidence[0].quote.as_str()),
            ("style", 1, "keep it short")
        );
        assert_eq!(view.updated.as_deref(), Some(home.ago(100).as_str()));

        let settings = Settings { agent_name: "Lucia".into(), ..Default::default() };
        let path = home.paths.self_prompt("Lucia");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "I keep answers short.\n").unwrap();
        let dir = nypi_core::reflection::reflections_dir(&home.paths);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("2026-11-20-t-1.md"),
            "# Reflection on task t-1 (Lucia)\n\nGoal: tests\n\n## Lessons (added to the self-prompt)\n- Run the tests first\n\n## Skill proposals (not applied; edit the skill if you agree)\n- **cargo**: use --workspace\n",
        )
        .unwrap();
        let view = self_view(&home.paths, &settings).unwrap();
        assert_eq!((view.agent.as_str(), view.bytes), ("Lucia", 22));
        assert!(view.text.contains("short") && view.modified.is_some());
        let reflection = &view.reflections[0];
        assert_eq!(reflection.title, "Reflection on task t-1 (Lucia)");
        assert_eq!(reflection.task.as_deref(), Some("t-1"));
        assert_eq!(reflection.proposals, ["Run the tests first", "cargo: use --workspace"]);
        let summary = summary(&home.paths, &settings, home.now).unwrap();
        assert_eq!((summary.portrait_traits, summary.reflections), (1, 1));
    }

    #[test]
    fn assets_show_handles_and_the_outbox_its_state() {
        let home = Home::new();
        let registry = nypi_vault::assets::AssetRegistry::new(home.paths.assets());
        registry
            .upsert(nypi_vault::assets::AssetChange {
                kind: Some(nypi_vault::assets::AssetKind::Domain),
                name: Some("Shop site".into()),
                identifier: Some("nypi.example.com".into()),
                secret_refs: Some(vec!["cred://dns/api".into()]),
                ..Default::default()
            })
            .unwrap();
        let outbox = nypi_core::outbox::Outbox::new(home.paths.outbox());
        let level = nypi_core::inspector::AlertLevel::Warning;
        let sent = outbox.queue(level, "watchdog", "Disk is full", None).unwrap();
        outbox.record_attempt(&sent, vec!["telegram".into()], vec![]).unwrap();
        let failed = outbox.queue(level, "run", "A task stalled", None).unwrap();
        outbox.record_attempt(&failed, vec![], vec!["telegram: offline".into()]).unwrap();
        outbox.queue(level, "dmn", "Idle note", None).unwrap();
        let specialist = home.paths.home.join("specialists/reviewer");
        std::fs::create_dir_all(&specialist).unwrap();
        std::fs::write(
            specialist.join("profile.json"),
            r#"{"description":"Reviews code","domain":"code","tools":["read"]}"#,
        )
        .unwrap();

        let view = assets(&home.paths).unwrap();
        let asset = &view.assets[0];
        assert_eq!((asset.kind.as_str(), asset.steward.as_str()), ("domain", "user"));
        assert_eq!(asset.secret_refs, ["cred://dns/api"]);
        let states: Vec<OutboxStatus> = view.outbox.iter().map(|notice| notice.status).collect();
        assert_eq!(states, [OutboxStatus::Pending, OutboxStatus::Failed, OutboxStatus::Sent], "newest first");
        assert_eq!(
            (view.outbox[2].level.as_str(), view.outbox[2].delivered.as_slice()),
            ("warning", &["telegram".to_string()][..])
        );
        assert_eq!(view.specialists.len(), 1);
        assert_eq!(
            (view.specialists[0].kind, view.specialists[0].tools.as_slice()),
            (SpecialistKind::Native, &["read".to_string()][..])
        );
        assert_eq!(summary(&home.paths, &Settings::default(), home.now).unwrap().assets, 1);
    }

    /// Decision D145: every pass of the day is counted, whichever engine wrote it, and each is
    /// linked to its trace: by the activation it names, else the task it started, else the review
    /// activation that began near it.
    #[test]
    fn reviews_are_counted_for_the_day_and_link_their_trace() {
        use nypi_core::review_log::{Pass, PassKind};
        let home = Home::new();
        let log = PassLog::new(home.paths.dmn_passes());
        let pass = |ago: i64, kind: PassKind, why: Why| Pass {
            at: home.ago(ago),
            kind,
            tokens: 1000,
            cost: 0.01,
            note: Some("Tidied the inbox".into()),
            ..Pass::now(why, Outcome::Note)
        };
        // An idle pass of before, which started a task; a timed goal review of before, found by
        // the activation that began near it; and a review of now, long after its activation was
        // queued, which names it.
        log.append(&Pass { task: Some("t-dmn".into()), ..pass(600, PassKind::Dmn, Why::Idle) }).unwrap();
        log.append(&pass(60, PassKind::GoalReview, Why::GoalReview)).unwrap();
        log.append(&Pass { activation: Some("a-late".into()), ..pass(30, PassKind::GlobalReview, Why::Periodic) })
            .unwrap();
        home.task(TaskSpec {
            id: "t-dmn",
            goal: "Tidy",
            created: 600,
            ended: Some(500),
            state: "done",
            pulse: "p-d",
            session: "sd",
            origin: "dmn",
            ..Default::default()
        });
        let trigger = |why: &str| nypi_core::principal::Trigger::Idle { why: why.into(), digest: String::new() };
        home.activation(
            "a-idle",
            &[
                created(&home, 61, Priority::P2, "Goal review", trigger("goalReview")),
                finished(&home, 55, "Nothing", 0.0),
            ],
        );
        home.activation(
            "a-late",
            &[
                created(&home, 3000, Priority::P2, "Global Duty Review (hourly)", trigger("periodic")),
                finished(&home, 31, "Nothing", 0.0),
            ],
        );
        let mut settings = Settings::default();
        let view = review(&ReadCache::new(), &home.paths, &settings, home.now).unwrap();
        assert!(view.enabled, "on unless the user turned it off");
        // Decision D146: the day's reviews are counted and set against no limit, so the wire
        // carries none.
        let wire = serde_json::to_value(&view).unwrap();
        assert!(wire.get("budgetPerDay").is_none() && wire.get("usedToday").is_some(), "{wire}");
        // Those of the local day count, whatever hour the test runs at (the minutes after
        // midnight included, when the earlier ones are yesterday's).
        let day = |at: DateTime<Utc>| at.with_timezone(&chrono::Local).date_naive();
        let of_today =
            [600, 60, 30].into_iter().filter(|ago| day(home.now - chrono::Duration::seconds(*ago)) == day(home.now));
        let of_today = of_today.count();
        assert_eq!(view.used_today as usize, of_today, "{view:?}");
        assert!((view.cost_today - 0.01 * of_today as f64).abs() < 1e-9, "{view:?}");
        assert_eq!(view.passes.len(), 3);
        let shown: Vec<(ReviewWhy, ReviewOutcome, Option<&str>)> =
            view.passes.iter().map(|pass| (pass.why, pass.outcome, pass.trace_id.as_deref())).collect();
        assert_eq!(
            shown,
            [
                (ReviewWhy::Periodic, ReviewOutcome::Note, Some("a-late")),
                (ReviewWhy::GoalReview, ReviewOutcome::Note, Some("a-idle")),
                (ReviewWhy::Idle, ReviewOutcome::Note, Some("t-dmn")),
            ]
        );
        // The reason and the outcome go out as the pass log's own tags (decision D148): the page
        // has the words for each.
        assert_eq!(
            (&wire["passes"][1]["why"], &wire["passes"][1]["outcome"]),
            (&serde_json::json!("goalReview"), &serde_json::json!("note"))
        );
        let tags = |why: Why| (serde_json::to_value(why).unwrap(), serde_json::to_value(super::why(why)).unwrap());
        for reason in
            [Why::Quiet, Why::Periodic, Why::Manual, Why::Idle, Why::Interval, Why::GoalReview, Why::Autopilot]
        {
            let (kept, sent) = tags(reason);
            assert_eq!(kept, sent, "a reason is sent by the tag the log keeps it under");
        }
        for came in [Outcome::Nothing, Outcome::Note, Outcome::Failed] {
            assert_eq!(serde_json::to_value(came).unwrap(), serde_json::to_value(outcome(came)).unwrap());
        }
        let brief = serde_json::to_value(summary(&home.paths, &settings, home.now).unwrap()).unwrap();
        assert_eq!(brief["reviewsToday"], view.used_today);
        settings.global_review.enabled = false;
        assert!(!review(&ReadCache::new(), &home.paths, &settings, home.now).unwrap().enabled);
    }

    #[test]
    fn schedules_say_when_they_fire_next_and_what_they_last_started() {
        let home = Home::new();
        let store = ScheduleStore::new(home.paths.schedules());
        let cwd = std::path::Path::new("/work/shop");
        let every = store
            .add(
                Trigger::Every { minutes: 30 },
                nypi_core::schedule::Action::Prompt { text: "Check orders".into() },
                "lucia",
                cwd,
                true,
            )
            .unwrap();
        let file = store
            .add(
                Trigger::FileChanged { path: "/work/shop/orders.csv".into() },
                nypi_core::schedule::Action::Notify { text: "Orders changed".into() },
                "user",
                cwd,
                false,
            )
            .unwrap();
        let trigger = nypi_core::principal::Trigger::SchedulePrompt {
            occurrence: None,
            schedule: every.clone(),
            text: "Check orders".into(),
            goal: None,
            focus: None,
        };
        home.activation(
            "a-sched",
            &[created(&home, 30, Priority::P1, "Check orders", trigger), finished(&home, 20, "Checked", 0.0)],
        );
        // An older firing's activation is not its last one, and one that only notified started none.
        for (id, ago) in [(&every, 31), (&file, 4000)] {
            let fired = nypi_core::schedule::ScheduleEvent::Fired {
                id: id.clone(),
                at: home.ago(ago),
                observed: None,
                occurrence: None,
            };
            store.append(&fired).unwrap();
        }
        let view = schedules(&ReadCache::new(), &home.paths, home.now).unwrap();
        let by_id = |id: &str| view.schedules.iter().find(|schedule| schedule.id == id).unwrap();
        let timed = by_id(&every);
        assert_eq!((&timed.trigger, timed.action), (&ScheduleTrigger::Every { minutes: 30 }, ScheduleAction::Prompt));
        assert_eq!(timed.place, "shop");
        let next = DateTime::parse_from_rfc3339(timed.next_fire.as_deref().unwrap()).unwrap();
        let fired = DateTime::parse_from_rfc3339(timed.last_fired.as_deref().unwrap()).unwrap();
        assert_eq!((next - fired).num_minutes(), 30);
        assert_eq!(timed.last_activation.as_deref(), Some("a-sched"));
        assert_eq!(timed.last_trace.as_deref(), Some("a-sched"));
        let condition = by_id(&file);
        assert_eq!(
            (&condition.trigger, condition.action, condition.next_fire.as_ref(), condition.last_activation.as_ref()),
            (
                &ScheduleTrigger::FileChanged { path: "/work/shop/orders.csv".into() },
                ScheduleAction::Notify,
                None,
                None
            )
        );
        assert_eq!((timed.finished, condition.finished), (false, true), "a one-shot that fired is over");
        // Whether it fires again is the schedule's own rule, not the flag it was added with: a timer
        // added without it still repeats, and a time named once never does.
        let notify = || nypi_core::schedule::Action::Notify { text: "Stand up".into() };
        let daily = store.add(Trigger::Daily { time: "09:00".into(), weekdays: vec![] }, notify(), "user", cwd, false);
        let once = store.add(Trigger::At { at: "2099-01-01T09:00:00Z".into() }, notify(), "user", cwd, true);
        let view = schedules(&ReadCache::new(), &home.paths, home.now).unwrap();
        let repeats = |id: &str| view.schedules.iter().find(|schedule| schedule.id == id).unwrap().repeat;
        assert_eq!(
            (repeats(&every), repeats(&file), repeats(&daily.unwrap()), repeats(&once.unwrap())),
            (true, false, true, false)
        );
    }

    /// Decision D148: a trigger goes out in its parts, for the page to say in words: the instant a
    /// one-shot names, the days the scheduler reads, and a command as it is, with no sentence
    /// around it.
    #[test]
    fn a_trigger_goes_out_in_its_parts() {
        use chrono::TimeZone;
        use nypi_core::schedule::CommandWhen as When;
        let instant = |written: &str| match trigger(&Trigger::At { at: written.into() }) {
            ScheduleTrigger::At { at } => DateTime::parse_from_rfc3339(&at).map(|at| at.with_timezone(&Utc)).ok(),
            other => panic!("a one-shot stays one: {other:?}"),
        };
        assert_eq!(instant("2026-12-24T08:30:00+08:00"), Some(Utc.with_ymd_and_hms(2026, 12, 24, 0, 30, 0).unwrap()));
        assert!(instant("2026-12-24 08:30").is_some(), "a local time goes out as its instant");
        assert_eq!(
            trigger(&Trigger::At { at: "next spring".into() }),
            ScheduleTrigger::At { at: "next spring".into() },
            "what reads as no time is kept as written"
        );
        assert_eq!(
            trigger(&Trigger::Daily {
                time: "09:00".into(),
                weekdays: vec!["Mon".into(), "friday".into(), "??".into()]
            }),
            ScheduleTrigger::Daily { time: "09:00".into(), weekdays: vec![Weekday::Mon, Weekday::Fri] }
        );
        assert_eq!(
            trigger(&Trigger::Daily { time: "07:15".into(), weekdays: Vec::new() }),
            ScheduleTrigger::Daily { time: "07:15".into(), weekdays: Vec::new() }
        );
        let command = "test -f `date +%F`.done".to_string();
        assert_eq!(
            trigger(&Trigger::Command { command: command.clone(), every_minutes: 5, when: When::Succeeds }),
            ScheduleTrigger::Command { command: command.clone(), every_minutes: 5, when: CommandWhen::Succeeds }
        );
        assert_eq!(
            trigger(&Trigger::Command { command: command.clone(), every_minutes: 15, when: When::Changes }),
            ScheduleTrigger::Command { command, every_minutes: 15, when: CommandWhen::Changes }
        );
    }
}
