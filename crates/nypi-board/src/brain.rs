//! What Lucia keeps, read-only, for the board's Brain view (decision D107): Memory, the
//! Portrait, the Self prompt and Reflections, idle passes, Assets, the Outbox, Specialists, and
//! the schedules. Each is read through its own store's reader, from the file the harness keeps
//! it in. Secrets appear only as `cred://` handles: the secret store is never opened here, and a
//! memory marked sensitive keeps its text off the board. Every answer is scrubbed again as the
//! board sends it.

use std::path::Path;

use chrono::{DateTime, Utc};
use nypi_board_proto::{
    AssetItem, AssetsView, BrainSummary, DmnPass, DmnView, EvidenceQuote, MemoryItem, MemoryList, OutboxItem,
    PortraitTrait, PortraitView, ReflectionItem, ScheduleItem, SchedulesView, SelfView, SpecialistItem,
};
use nypi_core::config::{Paths, Settings};
use nypi_core::schedule::{ScheduleStore, Trigger, next_daily, parse_time};

use super::traces::{Roots, ms_of};

/// Memories `/api/brain/memories` sends at most.
const MEMORIES_SHOWN: usize = 1000;
/// Reflections, idle passes, and notices listed at most, newest first.
const REFLECTIONS_SHOWN: usize = 50;
const PASSES_SHOWN: usize = 100;
const NOTICES_SHOWN: usize = 200;
/// How deep the vault is walked for its count.
const VAULT_DEPTH: usize = 6;
/// How far an idle activation may be from the pass it belongs to.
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

fn label<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value).ok().and_then(|value| value.as_str().map(str::to_string)).unwrap_or_default()
}

fn vault_notes(dir: &Path, depth: usize, count: &mut u32, latest: &mut Option<std::time::SystemTime>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        match entry.metadata() {
            Ok(meta) if meta.is_dir() && depth < VAULT_DEPTH => vault_notes(&path, depth + 1, count, latest),
            Ok(meta) if meta.is_file() && path.extension().is_some_and(|ext| ext == "md") => {
                *count += 1;
                if let Ok(at) = meta.modified() {
                    *latest = Some(latest.map_or(at, |known| known.max(at)));
                }
            }
            _ => {}
        }
    }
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
    nypi_core::specialist::load_all(paths, &paths.home.join("specialists")).0
}

/// `/api/brain/summary`.
pub fn summary(paths: &Paths, settings: &Settings, now: DateTime<Utc>) -> BrainSummary {
    let (mut vault_count, mut vault_latest) = (0, None);
    vault_notes(&paths.vault(), 0, &mut vault_count, &mut vault_latest);
    let memories = nypi_vault::episodic::MemoryStore::new(paths.memory()).load();
    let traits = nypi_core::portrait::Portrait::new(paths.portrait()).load();
    let self_path = paths.self_prompt(&settings.agent_name);
    let reflections = reflection_files(paths);
    let notices = nypi_core::outbox::Outbox::new(paths.outbox()).load();
    BrainSummary {
        agent: settings.agent_name.clone(),
        vault_notes: vault_count,
        vault_updated: vault_latest.map(|at| DateTime::<Utc>::from(at).to_rfc3339()),
        memories: memories.len() as u32,
        memory_updated: modified(&paths.memory()),
        portrait_traits: traits.len() as u32,
        portrait_updated: traits.iter().map(|t| t.updated.clone()).max().or_else(|| modified(&paths.portrait())),
        self_bytes: std::fs::metadata(&self_path).map_or(0, |meta| meta.len()),
        self_updated: modified(&self_path),
        reflections: reflections.len() as u32,
        reflections_updated: reflections.iter().filter_map(|path| modified(path)).max(),
        dmn_today: nypi_core::dmn::PassLog::new(paths.dmn_passes()).today(now).0 as u32,
        dmn_budget: Some(settings.dmn.max_passes_per_day as u32),
        assets: nypi_vault::assets::AssetRegistry::new(paths.assets()).list().len() as u32,
        outbox_pending: notices.iter().filter(|notice| notice.is_open()).count() as u32,
        outbox_sent: notices.iter().filter(|notice| !notice.is_open()).count() as u32,
        specialists: specialists(paths).len() as u32,
        schedules: ScheduleStore::new(paths.schedules()).active().len() as u32,
    }
}

/// `/api/brain/memories`: a memory marked sensitive shows that it is there, never its text,
/// and is found by its tags only.
pub fn memories(paths: &Paths, ask: &MemoryQuery) -> MemoryList {
    let mut found: Vec<nypi_vault::episodic::Memory> = nypi_vault::episodic::MemoryStore::new(paths.memory()).load();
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
            let mut source = Vec::new();
            if !provenance.by.is_empty() {
                source.push(format!("by {}", provenance.by));
            }
            if let Some(task) = &provenance.task {
                source.push(format!("task {task}"));
            }
            if let Some(session) = &provenance.session {
                source.push(format!("session {session}"));
            }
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
                source: source.join(", "),
            }
        })
        .collect();
    MemoryList { memories, total }
}

/// `/api/brain/portrait`: each trait with the user's own words it rests on.
pub fn portrait(paths: &Paths) -> PortraitView {
    let traits = nypi_core::portrait::Portrait::new(paths.portrait()).load();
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
    PortraitView { traits, updated }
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
pub fn self_view(paths: &Paths, settings: &Settings) -> SelfView {
    let path = paths.self_prompt(&settings.agent_name);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    SelfView {
        agent: settings.agent_name.clone(),
        bytes: text.len() as u64,
        text,
        modified: modified(&path),
        reflections: reflection_files(paths)
            .iter()
            .take(REFLECTIONS_SHOWN)
            .filter_map(|path| reflection(path))
            .collect(),
    }
}

/// `/api/brain/dmn`: idle time's budget, and its passes with the traces they are in: the task a
/// pass started, or the idle activation that began near it.
pub fn dmn(paths: &Paths, settings: &Settings, now: DateTime<Utc>) -> DmnView {
    let log = nypi_core::dmn::PassLog::new(paths.dmn_passes());
    let mut passes = log.load();
    let midnight = now.with_timezone(&chrono::Local).date_naive();
    let is_today = |at: &str| {
        DateTime::parse_from_rfc3339(at).is_ok_and(|at| at.with_timezone(&chrono::Local).date_naive() == midnight)
    };
    let used_today = passes.iter().filter(|pass| is_today(&pass.at)).count() as u32;
    let cost_today = passes.iter().filter(|pass| is_today(&pass.at)).map(|pass| pass.cost).sum();
    passes.reverse();
    passes.truncate(PASSES_SHOWN);
    let oldest = passes.iter().filter_map(|pass| ms_of(&pass.at)).min().unwrap_or(now.timestamp_millis());
    let roots = Roots::open(paths, oldest);
    let idle: Vec<(i64, String)> = nypi_core::principal::activation_lines(paths)
        .into_iter()
        .filter(|line| line.kind == "idle" && line.state == "created")
        .filter_map(|line| ms_of(&line.at).map(|at| (at, line.id)))
        .collect();
    let passes = passes
        .into_iter()
        .map(|pass| {
            let at = ms_of(&pass.at).unwrap_or_default();
            let trace_id = pass.task.as_deref().and_then(|task| roots.of_task(task)).or_else(|| {
                idle.iter()
                    .filter(|(created, _)| (created - at).abs() <= PASS_SLACK_MS)
                    .min_by_key(|(created, _)| (created - at).abs())
                    .and_then(|(_, id)| roots.of_activation(id))
            });
            DmnPass {
                why: label(&pass.why),
                outcome: label(&pass.outcome),
                at: pass.at,
                tokens: pass.tokens,
                cost: pass.cost,
                task: pass.task,
                note: pass.note,
                trace_id,
            }
        })
        .collect();
    DmnView {
        enabled: settings.dmn.enabled,
        budget_per_day: Some(settings.dmn.max_passes_per_day as u32),
        used_today,
        cost_today,
        passes,
    }
}

/// `/api/brain/assets`: the registry (secrets by handle only), the outbox, the specialists.
pub fn assets(paths: &Paths) -> AssetsView {
    let assets = nypi_vault::assets::AssetRegistry::new(paths.assets())
        .list()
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
    let mut notices = nypi_core::outbox::Outbox::new(paths.outbox()).load();
    notices.reverse();
    notices.truncate(NOTICES_SHOWN);
    let outbox = notices
        .into_iter()
        .map(|notice| {
            let status = if !notice.delivered.is_empty() {
                "sent"
            } else if notice.seen_by.is_some() {
                "seen"
            } else if notice.attempts > 0 {
                "failed"
            } else {
                "pending"
            };
            OutboxItem {
                id: notice.id,
                at: notice.at,
                level: label(&notice.level).to_lowercase(),
                source: notice.source,
                text: notice.text,
                task: notice.task.map(|task| task.0),
                status: status.into(),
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
            kind: label(&specialist.profile.kind),
            description: specialist.profile.description,
            domain: specialist.profile.domain,
            model: specialist.profile.model,
            tools: specialist.profile.tools.unwrap_or_default(),
        })
        .collect();
    AssetsView { assets, outbox, specialists }
}

/// When a schedule fires next, as the scheduler would see it; None for a condition, which has
/// no time, and for one that is over.
fn next_fire(schedule: &nypi_core::schedule::Schedule, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if schedule.finished {
        return None;
    }
    let since = parse_time(schedule.last_fired.as_deref().unwrap_or(&schedule.created)).unwrap_or(now);
    let next = match &schedule.trigger {
        Trigger::At { at } => parse_time(at),
        Trigger::Every { minutes } => Some(since + chrono::Duration::minutes(*minutes as i64)),
        Trigger::Daily { time, weekdays } => next_daily(since.max(now - chrono::Duration::minutes(1)), time, weekdays),
        Trigger::FileChanged { .. } | Trigger::Command { .. } => None,
    };
    // One that is due fires on the scheduler's next round.
    next.map(|at| at.max(now))
}

/// `/api/schedules`: every schedule, the active ones first, with the activation each last
/// started and its trace.
pub fn schedules(paths: &Paths, now: DateTime<Utc>) -> SchedulesView {
    let mut all = ScheduleStore::new(paths.schedules()).load_all();
    all.sort_by_key(|schedule| schedule.finished);
    // The newest activation each schedule's prompt started, from the activations' own triggers.
    let mut started: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let lines = nypi_core::principal::activation_index(paths);
    for line in lines.iter().rev().filter(|line| line.kind == "schedulePrompt" && line.state == "created") {
        let events = nypi_core::principal::read_activation(paths, &line.id);
        let Some(nypi_core::principal::ActivationEvent::Created { trigger, .. }) = events.first() else { continue };
        if let nypi_core::principal::Trigger::SchedulePrompt { schedule, .. } = trigger.as_ref() {
            started.entry(schedule.clone()).or_insert_with(|| line.id.clone());
        }
        if started.len() >= all.len() {
            break;
        }
    }
    let oldest = all.iter().filter_map(|schedule| ms_of(&schedule.created)).min().unwrap_or(now.timestamp_millis());
    let roots = Roots::open(paths, oldest);
    let schedules = all
        .into_iter()
        .map(|schedule| {
            let next = next_fire(&schedule, now).map(|at| at.to_rfc3339());
            let last_activation = started.get(&schedule.id).cloned();
            let last_trace =
                last_activation.as_deref().and_then(|id| roots.of_activation(id)).or(last_activation.clone());
            let action = match &schedule.action {
                nypi_core::schedule::Action::Notify { .. } => "notify",
                nypi_core::schedule::Action::Prompt { .. } => "prompt",
            };
            let folder = |path: &Path| {
                path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
            };
            ScheduleItem {
                trigger_kind: serde_json::to_value(&schedule.trigger)
                    .ok()
                    .and_then(|value| value["kind"].as_str().map(str::to_string))
                    .unwrap_or_default(),
                trigger: schedule.trigger.describe(),
                action: action.into(),
                text: schedule.action.text().to_string(),
                place: match &schedule.remote {
                    Some(remote) => format!("{} on {}", folder(Path::new(&remote.folder)), remote.device),
                    None => folder(&schedule.cwd),
                },
                id: schedule.id,
                by: schedule.by,
                repeat: schedule.repeat,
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
    SchedulesView { schedules }
}

#[cfg(test)]
mod tests {
    use super::super::traces::fixture::{Home, TaskSpec, created, finished};
    use super::*;
    use nypi_core::principal::Priority;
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
            let list = memories(&home.paths, &MemoryQuery::from_query(ask));
            (list.memories.iter().map(|memory| memory.id.clone()).collect::<Vec<_>>(), list.total)
        };
        assert_eq!(ids("").0, ["m-3", "m-2", "m-1"]);
        assert_eq!(ids("sort=importance").0, ["m-1", "m-3", "m-2"]);
        assert_eq!(ids("sort=recalls").0[0], "m-2");
        // The sensitive one is found by its tags, never by its words.
        assert_eq!(ids("q=may").0, ["m-1"]);
        assert_eq!(ids("q=shop").1, 3);
        assert_eq!(ids("limit=1"), (vec!["m-3".to_string()], 3));
        let list = memories(&home.paths, &MemoryQuery::from_query(""));
        let sensitive = &list.memories[0];
        assert!(sensitive.sensitive && sensitive.text.is_empty());
        assert_eq!(list.memories[1].recalls, 3);
        assert_eq!((list.memories[2].kind.as_str(), list.memories[2].source.as_str()), ("fact", "by lucia, task t-1"));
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
        let view = super::portrait(&home.paths);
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
        let view = self_view(&home.paths, &settings);
        assert_eq!((view.agent.as_str(), view.bytes), ("Lucia", 22));
        assert!(view.text.contains("short") && view.modified.is_some());
        let reflection = &view.reflections[0];
        assert_eq!(reflection.title, "Reflection on task t-1 (Lucia)");
        assert_eq!(reflection.task.as_deref(), Some("t-1"));
        assert_eq!(reflection.proposals, ["Run the tests first", "cargo: use --workspace"]);
        let summary = summary(&home.paths, &settings, home.now);
        assert_eq!((summary.portrait_traits, summary.reflections, summary.self_bytes), (1, 1, 22));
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

        let view = assets(&home.paths);
        let asset = &view.assets[0];
        assert_eq!((asset.kind.as_str(), asset.steward.as_str()), ("domain", "user"));
        assert_eq!(asset.secret_refs, ["cred://dns/api"]);
        let states: Vec<&str> = view.outbox.iter().map(|notice| notice.status.as_str()).collect();
        assert_eq!(states, ["pending", "failed", "sent"], "newest first");
        assert_eq!(
            (view.outbox[2].level.as_str(), view.outbox[2].delivered.as_slice()),
            ("warning", &["telegram".to_string()][..])
        );
        assert_eq!(view.specialists.len(), 1);
        assert_eq!(
            (view.specialists[0].kind.as_str(), view.specialists[0].tools.as_slice()),
            ("native", &["read".to_string()][..])
        );
        let settings = Settings::default();
        let summary = summary(&home.paths, &settings, home.now);
        assert_eq!((summary.assets, summary.outbox_pending, summary.outbox_sent, summary.specialists), (1, 2, 1, 1));
    }

    #[test]
    fn idle_passes_count_against_the_budget_and_link_their_trace() {
        let home = Home::new();
        let log = nypi_core::dmn::PassLog::new(home.paths.dmn_passes());
        let pass = |ago: i64, task: Option<&str>| nypi_core::dmn::Pass {
            at: home.ago(ago),
            why: nypi_core::dmn::Why::Idle,
            outcome: nypi_core::dmn::Outcome::Note,
            tokens: 1000,
            cost: 0.01,
            task: task.map(str::to_string),
            note: Some("Tidied the inbox".into()),
        };
        log.append(&pass(600, Some("t-dmn"))).unwrap();
        log.append(&pass(60, None)).unwrap();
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
        home.activation(
            "a-idle",
            &[
                created(
                    &home,
                    61,
                    Priority::P2,
                    "Idle pass",
                    nypi_core::principal::Trigger::Idle { why: "idle".into(), digest: String::new() },
                ),
                finished(&home, 55, "Nothing", 0.0),
            ],
        );
        let mut settings = Settings::default();
        settings.dmn.enabled = true;
        settings.dmn.max_passes_per_day = 4;
        let view = dmn(&home.paths, &settings, home.now);
        assert!(view.enabled);
        assert_eq!(view.budget_per_day, Some(4));
        // Both passes are today unless the test runs in the first minutes after midnight.
        assert!(view.used_today >= 1 && view.cost_today >= 0.01);
        assert_eq!(view.passes.len(), 2);
        assert_eq!((view.passes[0].why.as_str(), view.passes[0].outcome.as_str()), ("idle", "note"));
        assert_eq!(view.passes[0].trace_id.as_deref(), Some("a-idle"), "the idle activation near it");
        assert_eq!(view.passes[1].trace_id.as_deref(), Some("t-dmn"), "the task it started");
        assert_eq!(summary(&home.paths, &settings, home.now).dmn_budget, Some(4));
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
            schedule: every.clone(),
            text: "Check orders".into(),
            goal: None,
            focus: None,
        };
        home.activation(
            "a-sched",
            &[created(&home, 30, Priority::P1, "Check orders", trigger), finished(&home, 20, "Checked", 0.0)],
        );
        let view = schedules(&home.paths, home.now);
        let by_id = |id: &str| view.schedules.iter().find(|schedule| schedule.id == id).unwrap();
        let timed = by_id(&every);
        assert_eq!(
            (timed.trigger_kind.as_str(), timed.trigger.as_str(), timed.action.as_str()),
            ("every", "every 30 min", "prompt")
        );
        assert_eq!(timed.place, "shop");
        let next = DateTime::parse_from_rfc3339(timed.next_fire.as_deref().unwrap()).unwrap();
        let created = DateTime::parse_from_rfc3339(&timed.created).unwrap();
        assert_eq!((next - created).num_minutes(), 30);
        assert_eq!(timed.last_activation.as_deref(), Some("a-sched"));
        assert_eq!(timed.last_trace.as_deref(), Some("a-sched"));
        let condition = by_id(&file);
        assert_eq!(
            (condition.trigger_kind.as_str(), condition.next_fire.as_ref(), condition.last_activation.as_ref()),
            ("fileChanged", None, None)
        );
        assert_eq!(summary(&home.paths, &Settings::default(), home.now).schedules, 2);
    }
}
