//! What the board reads from NyPi's stores (decision D56): the task ledger, the audit log, and
//! the schedules, turned into the page's types. Read-only; nothing here writes.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use nypi_board_proto::{ActivityRow, DeviceCard, InboxItem, TaskNode, TaskRef, Today, Upcoming, VaultNote};
use nypi_core::ledger::{Standing, TaskId, TaskRecord, TaskState};
use nypi_core::read_model::audit::{AlertNote, AuditScan, Note};
use nypi_core::read_model::story::{capitalized, compact};
use nypi_core::schedule::{Schedule, parse_time};
use serde_json::Value;

use nypi_vault::vault::{INBOX, NoteFile, Vault, WORKSPACES};

use super::hub::Approval;

fn pulse_kind(record: &Value) -> &str {
    if record["source"] != "pulse" {
        return "";
    }
    record["payload"]["payload"]["kind"].as_str().unwrap_or_default()
}

/// The day so far as the read model's scan of the audit log has it (decision D127): what the
/// workers did and how it went, from the same records every view reads. What any plane spent is
/// not counted here: `today_across` takes it from the read model's economics.
pub fn today(day: &AuditScan) -> Today {
    let mut today = Today::default();
    today.errors += day.calls.iter().filter(|call| call.error).count() as u32;
    for pulse in &day.pulse_notes {
        match pulse.kind.as_str() {
            "runSettled" => match pulse.settled.as_deref().unwrap_or_default() {
                "done" => today.done += 1,
                "blocked" => today.blocked += 1,
                "failed" => today.failed += 1,
                _ => today.continuing += 1,
            },
            "toolFinished" => {
                today.tool_calls += 1;
                if pulse.is_error {
                    today.tool_failures += 1;
                    today.errors += 1;
                }
            }
            _ => {}
        }
    }
    for note in day.harness.iter().filter(|note| note.plane == "worker") {
        match &note.note {
            Note::Retry { attempt: 1, .. } => today.retries += 1,
            Note::RetryEnd { success: true, .. } => today.retries_recovered += 1,
            _ => {}
        }
    }
    today
}

/// The day so far across the three planes (decision D107): the read model's scan of the last 24
/// hours (`day`) for what the workers did, chat's failed reads, and what every plane spent in
/// those hours and the seven days before, as the read model counts it (decision D121), so the
/// strip and `inspect_system` say the same.
pub fn today_across(
    reads: &nypi_core::read_model::ReadCache,
    paths: &nypi_core::config::Paths,
    day: &AuditScan,
    now: DateTime<Utc>,
) -> Today {
    use nypi_core::read_model::{Economics, Plane};
    let mut today = today(day);
    let since = now - chrono::Duration::hours(24);
    let at = |text: &str| DateTime::parse_from_rfc3339(text).ok().map(|at| at.with_timezone(&Utc));
    for turn in nypi_core::chat::turns(paths).iter() {
        if at(&turn.at).is_some_and(|at| at >= since) {
            today.errors += turn.tool_calls.iter().filter(|call| call.is_error).count() as u32;
        }
    }
    let spent = Economics::over(reads, paths, since.timestamp_millis(), now.timestamp_millis() + 1);
    let total = spent.total.usage;
    today.tokens_in = total.input_tokens;
    today.cache_read_tokens = total.cache_read_tokens;
    today.cache_write_tokens = total.cache_write_tokens;
    today.tokens_out = total.output_tokens;
    today.chat_cost = spent.plane(Plane::Chat).usage.cost;
    today.principal_cost = spent.plane(Plane::Principal).usage.cost;
    today.worker_cost = spent.plane(Plane::Worker).usage.cost;
    today.cost = total.cost;
    today.cache_hit_pct = total.cache_hit_pct();
    let now_ms = now.timestamp_millis();
    let week = Economics::over(reads, paths, now_ms - 8 * 86_400_000, now_ms - 86_400_000);
    today.cost_week_average = week.total.usage.cost / 7.0;
    today
}

/// What waits on the owner: approvals first, then blocked and stuck tasks, then alerts.
pub fn inbox(
    approvals: &[Approval],
    tasks: &BTreeMap<TaskId, TaskRecord>,
    alerts: &[AlertNote],
    acknowledged: &HashSet<String>,
    alive: impl Fn(u32) -> bool,
) -> Vec<InboxItem> {
    let mut items: Vec<InboxItem> = approvals
        .iter()
        .map(|a| InboxItem::Approval {
            id: a.id.clone(),
            process: a.process.clone(),
            agent: a.agent.clone(),
            tool: a.tool.clone(),
            summary: a.summary.clone(),
            reason: a.reason.clone(),
            task: a.task.clone(),
            since: a.since.clone(),
        })
        .collect();
    let mut tasks: Vec<&TaskRecord> = tasks.values().collect();
    tasks.sort_by(|a, b| b.heartbeat_at.cmp(&a.heartbeat_at));
    for task in tasks {
        let task_ref = TaskRef { id: task.id.0.clone(), goal: task.title() };
        let item = match task.standing(&alive) {
            Standing::Recorded(TaskState::BlockedOnUser) => Some(InboxItem::Blocked {
                task: task_ref,
                question: task.note.clone(),
                since: task.heartbeat_at.clone(),
            }),
            Standing::Recorded(TaskState::Stalled) => Some(InboxItem::Stuck {
                task: task_ref,
                state: "stalled".into(),
                note: task.note.clone(),
                since: task.heartbeat_at.clone(),
            }),
            Standing::Interrupted => Some(InboxItem::Stuck {
                task: task_ref,
                state: "interrupted".into(),
                note: "Its process ended before the task did.".into(),
                since: task.heartbeat_at.clone(),
            }),
            _ => None,
        };
        if let Some(item) = item.filter(|i| !acknowledged.contains(&i.key())) {
            items.push(item);
        }
    }
    // The same alert raised again shows once, at its newest.
    let mut seen = HashSet::new();
    for alert in alerts.iter().rev() {
        if alert.level == "notice" || !seen.insert(alert.message.as_str()) {
            continue;
        }
        let item = InboxItem::Alert {
            record: alert.key.clone(),
            level: alert.level.clone(),
            message: alert.message.clone(),
            since: alert.since.clone(),
        };
        if !acknowledged.contains(&item.key()) {
            items.push(item);
        }
    }
    items
}

/// An alert record's level, message, and time, whichever way it was recorded.
fn alert(record: &Value) -> Option<(String, &str, &str)> {
    let alert = match record["source"].as_str()? {
        "alert" => &record["payload"],
        "pulse" if pulse_kind(record) == "alert" => &record["payload"]["payload"]["alert"],
        _ => return None,
    };
    let level = alert["level"].as_str()?.to_lowercase();
    let at = alert["at"].as_str().or(record["ts"].as_str()).unwrap_or_default();
    Some((level, alert["message"].as_str()?, at))
}

/// The next firings, soonest first. Conditions have no time; they are listed after.
pub fn upcoming(schedules: &[Schedule], now: DateTime<Utc>, limit: usize) -> Vec<Upcoming> {
    let mut timed = Vec::new();
    let mut waiting = Vec::new();
    for schedule in schedules {
        let next = schedule.next_fire(now);
        let label = format!("{} — {}", schedule.trigger.describe(), schedule.action.text());
        match next {
            Some(at) => timed.push((at, label)),
            None => waiting.push(Upcoming { at: String::new(), label }),
        }
    }
    timed.sort();
    let mut list: Vec<Upcoming> =
        timed.into_iter().map(|(at, label)| Upcoming { at: at.to_rfc3339(), label }).collect();
    list.extend(waiting);
    list.truncate(limit);
    list
}

/// Tasks ended longer ago than this are not in the tree.
const GRAPH_RECENT_MINUTES: i64 = 60;
const GRAPH_SHOWN: usize = 40;

/// The tree of what is being worked on: every open task and what ended within the hour, each
/// task under the task it works for, newest first. `running` names the process on a task.
pub fn graph(
    tasks: &BTreeMap<TaskId, TaskRecord>,
    now: DateTime<Utc>,
    alive: impl Fn(u32) -> bool,
    running: impl Fn(&str) -> Option<String>,
) -> Vec<TaskNode> {
    let recent = |task: &TaskRecord| {
        parse_time(&task.heartbeat_at).is_some_and(|at| (now - at).num_minutes() < GRAPH_RECENT_MINUTES)
    };
    let shown = |task: &TaskRecord| match task.standing(&alive) {
        Standing::Running | Standing::Recorded(TaskState::Waiting | TaskState::BlockedOnUser) => true,
        _ => recent(task),
    };
    let folder = |path: &std::path::Path| {
        path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
    };
    let node = |task: &TaskRecord, depth: u32| TaskNode {
        id: task.id.0.clone(),
        goal: task.title(),
        state: task.standing(&alive).label().to_string(),
        depth,
        place: match &task.remote {
            Some(remote) => format!("{} on {}", folder(std::path::Path::new(&remote.folder)), remote.device),
            None => folder(&task.cwd),
        },
        waits: task.waits.as_ref().map(|waits| match waits {
            nypi_core::ledger::WaitPredicate::AllOf { tokens } => format!("all of {}", tokens.len()),
            nypi_core::ledger::WaitPredicate::Schedule { id } => format!("schedule {id}"),
            nypi_core::ledger::WaitPredicate::Approval { .. } => "an approval".to_string(),
        }),
        workspace: task.workspace.clone(),
        process: running(&task.id.0),
        goal_id: task.goal_id.clone(),
        activation: task.spawned_by_activation.clone(),
    };
    let mut children: BTreeMap<&TaskId, Vec<&TaskRecord>> = BTreeMap::new();
    for task in tasks.values().filter(|task| shown(task)) {
        if let Some(parent) = &task.parent {
            children.entry(parent).or_default().push(task);
        }
    }
    // A task whose parent is not shown (it ended long ago) stands on its own.
    let mut roots: Vec<&TaskRecord> = tasks
        .values()
        .filter(|task| {
            shown(task) && task.parent.as_ref().is_none_or(|parent| tasks.get(parent).is_none_or(|p| !shown(p)))
        })
        .collect();
    roots.sort_by(|a, b| b.heartbeat_at.cmp(&a.heartbeat_at));
    let mut tree = Vec::new();
    let mut open: Vec<(&TaskRecord, u32)> = roots.into_iter().rev().map(|task| (task, 0)).collect();
    while let Some((task, depth)) = open.pop() {
        if tree.len() == GRAPH_SHOWN {
            break;
        }
        tree.push(node(task, depth));
        if let Some(under) = children.get(&task.id) {
            let mut under = under.clone();
            under.sort_by(|a, b| a.created.cmp(&b.created));
            open.extend(under.into_iter().rev().map(|child| (child, depth + 1)));
        }
    }
    tree
}

/// The hub's devices, from its register and its record of who is paired as what.
pub fn devices(
    register: &BTreeMap<String, nypi_hub::nodes::Known>,
    peers: &BTreeMap<String, nypi_mesh::pairing::Peer>,
    hub_running: bool,
) -> Vec<DeviceCard> {
    let mut cards: Vec<DeviceCard> = register
        .iter()
        .map(|(name, known)| DeviceCard {
            name: name.clone(),
            kind: format!("{:?}", known.report.identity.kind).to_lowercase(),
            system: known.report.identity.system.clone(),
            version: known.report.identity.version.clone(),
            // What the register last wrote is only true while the hub that wrote it runs.
            connected: known.connected && hub_running,
            since: known.since.clone(),
            tools: known.report.tools.iter().map(|tool| tool.name.clone()).collect(),
            paired: Vec::new(),
            running: known.report.running.len() as u32,
            harnesses: known
                .report
                .harnesses
                .iter()
                .map(|harness| nypi_board_proto::HarnessBadge {
                    name: harness.name.clone(),
                    available: harness.available,
                })
                .collect(),
        })
        .collect();
    for peer in peers.values() {
        // What it was admitted as (decision D93): personal, exec-only, or a browser.
        let role = match peer.kind {
            nypi_mesh::pairing::PeerKind::Browser => "browser".to_string(),
            nypi_mesh::pairing::PeerKind::Machine => peer.trust.label().to_string(),
        };
        match cards.iter_mut().find(|card| card.name == peer.name) {
            Some(card) => card.paired.push(role),
            // Admitted, and never connected as a node: a browser, or a node not started yet.
            None => cards.push(DeviceCard {
                name: peer.name.clone(),
                since: peer.paired_at.clone(),
                paired: vec![role],
                ..Default::default()
            }),
        }
    }
    for card in &mut cards {
        card.paired.sort();
        card.paired.dedup();
    }
    cards
}

/// The notes of the vault's inbox and of its task workspaces that changed last; none where there
/// is no vault yet.
pub fn vault_activity(vault: &std::path::Path, limit: usize) -> Vec<VaultNote> {
    let Ok(vault) = Vault::open_existing(vault) else { return Vec::new() };
    let mut found: Vec<NoteFile> =
        [INBOX, WORKSPACES].into_iter().flat_map(|folder| vault.note_files(folder)).collect();
    found.sort_by_key(|note| std::cmp::Reverse(note.modified));
    found.into_iter().take(limit).map(vault_note).collect()
}

/// A note of the vault's as a listing shows it.
pub fn vault_note(note: NoteFile) -> VaultNote {
    let modified = note.modified.map(|at| DateTime::<Utc>::from(at).to_rfc3339()).unwrap_or_default();
    VaultNote { path: note.path, modified }
}

/// Filters for the activity list.
#[derive(Default)]
pub struct ActivityFilter {
    pub text: Option<String>,
    pub origin: Option<String>,
    pub state: Option<String>,
    pub kind: Option<String>,
}

impl ActivityFilter {
    pub fn from_query(query: &str) -> Self {
        let mut filter = ActivityFilter::default();
        for (key, value) in super::web::pairs(query) {
            let value = Some(value).filter(|v| !v.is_empty());
            match key.as_str() {
                "q" => filter.text = value.map(|v| v.to_lowercase()),
                "origin" => filter.origin = value,
                "state" => filter.state = value,
                "kind" => filter.kind = value,
                _ => {}
            }
        }
        filter
    }

    fn admits(&self, row: &ActivityRow) -> bool {
        let text = self
            .text
            .as_ref()
            .is_none_or(|t| row.title.to_lowercase().contains(t) || row.detail.to_lowercase().contains(t));
        let origin = self.origin.as_ref().is_none_or(|o| row.origin.contains(o.as_str()));
        let state = self.state.as_ref().is_none_or(|s| row.state.as_deref() == Some(s.as_str()));
        let kind = self.kind.as_ref().is_none_or(|k| row.kind == *k);
        text && origin && state && kind
    }
}

/// Tasks and notable events since `oldest`, newest first.
pub fn activity(
    tasks: &BTreeMap<TaskId, TaskRecord>,
    records: &[&Value],
    oldest: &str,
    filter: &ActivityFilter,
    alive: impl Fn(u32) -> bool,
    limit: usize,
) -> Vec<ActivityRow> {
    let mut rows = Vec::new();
    for task in tasks.values().filter(|t| t.heartbeat_at.as_str() >= oldest) {
        rows.push(ActivityRow {
            at: task.heartbeat_at.clone(),
            kind: "task".into(),
            title: task.goal.clone(),
            detail: task.note.clone(),
            task: Some(TaskRef { id: task.id.0.clone(), goal: task.title() }),
            state: Some(task_state(task, &alive)),
            agent: task.owner.clone(),
            origin: task.origin.clone(),
        });
    }
    // Any of its runs', of whatever round; a record that names its task needs none.
    let by_pulse: HashMap<&str, &TaskRecord> =
        tasks.values().flat_map(|t| t.pulses.iter().map(move |pulse| (pulse.0.as_str(), t))).collect();
    for record in records {
        let at = record["ts"].as_str().unwrap_or_default().to_string();
        let named = record["taskId"].as_str().and_then(|id| tasks.get(&TaskId(id.to_string())));
        let task = named
            .or_else(|| record["cause"].as_str().and_then(|cause| by_pulse.get(cause).copied()))
            .map(|t| TaskRef { id: t.id.0.clone(), goal: t.title() });
        let row = |kind: &str, title: String, detail: String, origin: &str| ActivityRow {
            at: at.clone(),
            kind: kind.into(),
            title,
            detail,
            task: task.clone(),
            state: None,
            agent: String::new(),
            origin: origin.into(),
        };
        let payload = &record["payload"];
        if let Some((level, message, _)) = alert(record) {
            rows.push(row("alert", format!("{} alert", capitalized(&level)), message.to_string(), ""));
            continue;
        }
        match record["source"].as_str().unwrap_or_default() {
            "approval" if payload["request"].is_object() => {
                let request = &payload["request"];
                let title = format!("Asked to approve {}", request["tool"].as_str().unwrap_or_default());
                let detail = format!(
                    "{} — {}",
                    request["summary"].as_str().unwrap_or_default(),
                    request["reason"].as_str().unwrap_or_default()
                );
                rows.push(row("approval", title, detail, ""));
            }
            "approval" if payload["decision"].is_object() => {
                let decision = &payload["decision"];
                let title = if decision["approved"] == true { "Approved" } else { "Denied" };
                rows.push(row("approval", title.into(), decision["note"].as_str().unwrap_or_default().into(), ""));
            }
            "board" => {
                let title = if payload["stop"] == true {
                    "You stopped a run from the board".to_string()
                } else if payload["steer"].is_string() {
                    "You sent a message from the board".to_string()
                } else {
                    let approved = payload["approved"] == true;
                    format!("You {} from the board", if approved { "approved" } else { "denied" })
                };
                let detail = payload["steer"].as_str().or(payload["reason"].as_str()).unwrap_or_default();
                rows.push(row("board", title, detail.into(), "board"));
            }
            "reflection" if payload["reflection"].is_object() => {
                rows.push(row("reflection", "Reflected on a task".into(), compact(&payload["reflection"]), ""));
            }
            "pulse" if pulse_kind(record) == "triggered" => {
                let inner = &payload["payload"];
                let title = format!("Schedule {} fired", inner["schedule"].as_str().unwrap_or_default());
                rows.push(row("trigger", title, inner["text"].as_str().unwrap_or_default().into(), "schedule"));
            }
            _ => {}
        }
    }
    rows.retain(|r| filter.admits(r));
    rows.sort_by(|a, b| b.at.cmp(&a.at));
    rows.truncate(limit);
    rows
}

/// How a task stands now, as every view of the board says it (`TaskRecord::standing`).
fn task_state(task: &TaskRecord, alive: impl Fn(u32) -> bool) -> String {
    task.standing(alive).label().into()
}

#[cfg(test)]
mod tests {
    use super::super::fixture::task;
    use super::*;

    /// A task is named by what it asks, not by a coding agent's standing first sentence.
    #[test]
    fn a_task_title_skips_the_agents_preamble_and_the_topic_label() {
        use nypi_core::ledger::short_title as headline;
        let agent = "You are carrying out a task for the user on behalf of NyPi, the user's own agent. NyPi handed this \
                     task to you.\n\nTopic: Fix the importer\n\nThe rows repeat.";
        assert_eq!(headline(agent), "Fix the importer");
        assert_eq!(headline("Count the files.\n\nDone when: listed"), "Count the files");
    }

    #[test]
    fn the_inbox_holds_what_waits_and_forgets_what_was_acknowledged() {
        let mut tasks = BTreeMap::new();
        tasks.insert(TaskId("t1".into()), task("t1", TaskState::BlockedOnUser, None, "s1"));
        let mut running = task("t2", TaskState::Running, None, "s1");
        running.pid = 999_999;
        tasks.insert(TaskId("t2".into()), running);
        let alert = |seq: u32, message: &str| AlertNote {
            key: format!("s1:{seq}"),
            level: "warning".into(),
            message: message.into(),
            since: "x".into(),
        };
        let day = [alert(1, "disk"), alert(2, "disk"), alert(3, "network")];
        let items = inbox(&[], &tasks, &day, &HashSet::new(), |_| false);
        let keys: Vec<String> = items.iter().map(|i| i.key()).collect();
        let (t1, t2) = (&tasks[&TaskId("t1".into())].heartbeat_at, &tasks[&TaskId("t2".into())].heartbeat_at);
        assert_eq!(
            keys,
            [format!("blocked:t1@{t1}"), format!("stuck:t2@{t2}"), "alert:s1:3".into(), "alert:s1:2".into()]
        );
        let acknowledged = HashSet::from(["alert:s1:2".to_string(), format!("stuck:t2@{t2}")]);
        assert_eq!(inbox(&[], &tasks, &day, &acknowledged, |_| false).len(), 2);
    }

    #[test]
    fn the_hub_at_a_look_is_a_tree_of_tasks_its_devices_and_the_vaults_last_notes() {
        let now = Utc::now();
        let at = |minutes: i64| (now - chrono::Duration::minutes(minutes)).to_rfc3339();
        let mut parent = task("t-parent", TaskState::Waiting, None, "s1");
        parent.heartbeat_at = at(5);
        parent.waits = Some(nypi_core::ledger::WaitPredicate::AllOf {
            tokens: vec![
                nypi_core::ledger::WaitToken::Delegation("d-1".into()),
                nypi_core::ledger::WaitToken::Delegation("d-2".into()),
            ],
        });
        parent.workspace = Some("10-workspaces/261119-deploy".into());
        let mut child = task("t-child", TaskState::Running, Some("t-parent"), "s2");
        child.heartbeat_at = at(1);
        child.remote = Some(nypi_core::place::DeviceFolder { device: "mini".into(), folder: "/srv/app".into() });
        let mut done = task("t-done", TaskState::Done, None, "s1");
        done.heartbeat_at = at(10);
        let mut old = task("t-old", TaskState::Done, None, "s1");
        old.heartbeat_at = at(600);
        let mut orphan = task("t-orphan", TaskState::Running, Some("t-old"), "s3");
        orphan.heartbeat_at = at(2);
        let tasks: BTreeMap<TaskId, TaskRecord> =
            [parent, child, done, old, orphan].into_iter().map(|task| (task.id.clone(), task)).collect();
        let tree = graph(&tasks, now, |_| true, |id| (id == "t-child").then(|| "p2".to_string()));
        let shape: Vec<(&str, u32)> = tree.iter().map(|node| (node.id.as_str(), node.depth)).collect();
        // Newest first, a task under the one it works for; what ended long ago is gone, and a
        // task whose parent is gone stands on its own.
        assert_eq!(shape, [("t-orphan", 0), ("t-parent", 0), ("t-child", 1), ("t-done", 0)]);
        assert_eq!(tree[1].waits.as_deref(), Some("all of 2"));
        assert_eq!(tree[1].workspace.as_deref(), Some("10-workspaces/261119-deploy"));
        assert_eq!((tree[2].place.as_str(), tree[2].process.as_deref()), ("app on mini", Some("p2")));

        let report = nypi_node::proto::Report {
            relay: false,
            identity: nypi_node::proto::Identity {
                name: "mini".into(),
                kind: nypi_node::proto::DeviceKind::Computer,
                system: "linux".into(),
                version: "0.1.0".into(),
                home: None,
            },
            tools: vec![],
            running: vec!["c-1".into()],
            harnesses: vec![
                nypi_node::proto::HarnessDeclaration {
                    name: "agy".into(),
                    protocol: "acp".into(),
                    available: true,
                    mcp_transport: None,
                },
                nypi_node::proto::HarnessDeclaration {
                    name: "codex".into(),
                    protocol: "acp".into(),
                    available: false,
                    mcp_transport: None,
                },
            ],
        };
        let register =
            BTreeMap::from([("mini".to_string(), nypi_hub::nodes::Known { report, connected: true, since: at(3) })]);
        use nypi_mesh::pairing::{Peer, PeerKind, Trust};
        let peer =
            |name: &str, trust, kind| Peer { name: name.into(), trust, kind, paired_at: at(60), ..Default::default() };
        let peers = BTreeMap::from([
            ("aa".to_string(), peer("mini", Trust::Personal, PeerKind::Machine)),
            ("bb".to_string(), peer("phone", Trust::Personal, PeerKind::Browser)),
        ]);
        let cards = devices(&register, &peers, true);
        assert_eq!(cards.len(), 2);
        assert_eq!((cards[0].name.as_str(), cards[0].connected, cards[0].running), ("mini", true, 1));
        assert_eq!((cards[0].kind.as_str(), cards[0].paired.as_slice()), ("computer", &["personal".to_string()][..]));
        assert_eq!((cards[1].name.as_str(), cards[1].paired.as_slice()), ("phone", &["browser".to_string()][..]));
        // The coding agents it hosts, and which can start (decision D111).
        let badges: Vec<(&str, bool)> = cards[0].harnesses.iter().map(|h| (h.name.as_str(), h.available)).collect();
        assert_eq!(badges, [("agy", true), ("codex", false)]);
        let wire = serde_json::to_value(&cards[0]).unwrap();
        assert_eq!(wire["harnesses"][0], serde_json::json!({ "name": "agy", "available": true }));
        assert!(cards[1].harnesses.is_empty());
        assert!(!devices(&register, &peers, false)[0].connected, "a register nobody keeps is not believed");

        let vault = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(vault.path().join("00-inbox")).unwrap();
        std::fs::create_dir_all(vault.path().join("10-workspaces/261119-deploy")).unwrap();
        std::fs::create_dir_all(vault.path().join("20-playbooks")).unwrap();
        std::fs::write(vault.path().join("00-inbox/note.md"), "x").unwrap();
        std::fs::write(vault.path().join("10-workspaces/261119-deploy/findings.md"), "x").unwrap();
        std::fs::write(vault.path().join("20-playbooks/deploy.md"), "x").unwrap();
        let mut notes: Vec<String> = vault_activity(vault.path(), 6).into_iter().map(|note| note.path).collect();
        notes.sort();
        assert_eq!(notes, ["00-inbox/note.md", "10-workspaces/261119-deploy/findings.md"]);
    }
}
