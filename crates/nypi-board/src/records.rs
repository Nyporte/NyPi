//! What the board reads from NyPi's stores (decision D56): the task ledger, the audit log, the
//! conversation's turns, and the hub's register, turned into the page's types. Read-only;
//! nothing here writes.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use nypi_board_proto::{
    ActivityKind, ActivityRow, ActivityWhat, DeviceCard, InboxItem, TaskNode, TaskRef, TaskStanding, VaultNote,
    read_tag,
};
#[cfg(test)]
use nypi_core::chat::TurnRecord;
use nypi_core::ledger::{Standing, TaskId, TaskRecord, TaskState};
use nypi_core::read_model::audit::AlertNote;
use nypi_core::read_model::story::compact;
use nypi_core::schedule::parse_time;
use nypi_core::status::note_text;
use nypi_vault::vault::NoteFile;
use serde_json::Value;

use super::hub::Approval;

fn pulse_kind(record: &Value) -> &str {
    if record["source"] != "pulse" {
        return "";
    }
    record["payload"]["payload"]["kind"].as_str().unwrap_or_default()
}

/// What the inbox is read from. No task is: what a task asks is the Principal's to decide, or to
/// ask the user as a decision in the conversation, and a task's own note is never put before the
/// user raw (decisions D146, D152). What the watchdog finds of a task is among the alerts.
pub struct Waiting<'a> {
    pub approvals: &'a [Approval],
    pub alerts: &'a [AlertNote],
    /// Chat's turns, oldest first (`chat/turns.jsonl`).
    pub decisions: &'a [InboxItem],
}

/// What waits on the user (decision D146): approvals first; then what Lucia asked in the
/// conversation and nobody answered; then alerts. Nothing `acknowledged` is in it.
pub fn inbox(waiting: &Waiting<'_>, acknowledged: &HashSet<String>) -> Vec<InboxItem> {
    let mut items: Vec<InboxItem> = waiting
        .approvals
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
    items.extend(waiting.decisions.iter().filter(|item| !acknowledged.contains(&item.key())).cloned());
    // The same alert raised again shows once, at its newest.
    let mut seen = HashSet::new();
    for alert in waiting.alerts.iter().rev() {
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

/// The chat log owns the decision fold. The board projects the outstanding turns to
/// the same inbox consumed by the page and the menu bar.
pub fn open_decisions(log: &nypi_core::chat::ChatLog) -> Vec<InboxItem> {
    log.visible(0, |_| true)
        .into_iter()
        .filter_map(|turn| {
            let stimulus = turn.stimulus.as_ref()?;
            let question = stimulus.ask_user.as_deref().map(str::trim).filter(|asked| !asked.is_empty());
            (!stimulus.choices.is_empty() || question.is_some()).then(|| InboxItem::Decision {
                turn_id: turn.turn_id.clone(),
                headline: stimulus.headline.clone(),
                question: question.map(str::to_string),
                choices: stimulus.choices.iter().map(|choice| choice.label.clone()).collect(),
                since: turn.at.clone(),
            })
        })
        .collect()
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

/// Tasks ended longer ago than this are not in the tree.
pub(super) const GRAPH_RECENT_MINUTES: i64 = 60;
const GRAPH_SHOWN: usize = 40;

/// The tree of what is being worked on: every open task and what ended within the hour, each
/// task under the task it works for, newest first. `running` names the process on a task. A task
/// that stalled, or whose process died, is open and stays in it until it ends, however long ago
/// it last wrote: this is where the user sees it (decision D152; the watchdog's alert says when
/// it happened).
pub fn graph(
    tasks: &BTreeMap<TaskId, TaskRecord>,
    now: DateTime<Utc>,
    pending: &std::collections::HashSet<String>,
    alive: impl Fn(u32) -> bool,
    running: impl Fn(&str) -> Option<String>,
) -> Vec<TaskNode> {
    let recent = |task: &TaskRecord| {
        parse_time(&task.heartbeat_at).is_some_and(|at| (now - at).num_minutes() < GRAPH_RECENT_MINUTES)
    };
    // Select settled history before building the tree. A hidden parent never hides an open child.
    let mut ended: Vec<_> = tasks
        .values()
        .filter(|task| task.state.is_terminal() && !pending.contains(&task.id.0) && recent(task))
        .collect();
    ended.sort_by(|a, b| b.heartbeat_at.cmp(&a.heartbeat_at).then(a.id.cmp(&b.id)));
    let history: std::collections::HashSet<_> = ended.into_iter().take(GRAPH_SHOWN).map(|task| &task.id).collect();
    let shown =
        |task: &TaskRecord| !task.state.is_terminal() || pending.contains(&task.id.0) || history.contains(&task.id);
    let node = |task: &TaskRecord, depth: u32| TaskNode {
        id: task.id.0.clone(),
        blocked_since: (task.state == nypi_core::ledger::TaskState::BlockedOnUser).then(|| task.heartbeat_at.clone()),
        goal: task.title(),
        state: standing(task.standing(&alive)),
        depth,
        place: super::planes::task_place(task),
        // Only a waiting task names any: a later state clears them (`ledger::apply`).
        waits: task.wake.clone(),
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
        tree.push(node(task, depth));
        if let Some(under) = children.get(&task.id) {
            let mut under = under.clone();
            under.sort_by(|a, b| a.created.cmp(&b.created));
            open.extend(under.into_iter().rev().map(|child| (child, depth + 1)));
        }
    }
    tree
}

/// Shape a local or remote node report exactly once.
fn device_card(
    name: &str,
    report: &nypi_node::proto::Report,
    connected: bool,
    since: String,
    heartbeat: Option<String>,
) -> DeviceCard {
    DeviceCard {
        role: nypi_board_proto::DeviceRole::Node,
        policy: report.policy.map(|p| nypi_board_proto::FleetPolicy {
            approval: match p.approval {
                nypi_node::proto::DeviceApproval::Off => nypi_board_proto::FleetApproval::Off,
                nypi_node::proto::DeviceApproval::Risky => nypi_board_proto::FleetApproval::Risky,
                nypi_node::proto::DeviceApproval::All => nypi_board_proto::FleetApproval::All,
            },
            sandbox: p.sandbox,
        }),
        health: report.health.as_ref().map(|h| nypi_board_proto::FleetHealth {
            load_one: h.load_one,
            memory_bytes: h.memory_bytes,
            available_memory: h.available_memory,
            free_disk: h.free_disk,
        }),
        heartbeat,
        hub_pid: None,
        relayed: None,
        name: name.to_owned(),
        kind: Some(match report.identity.kind {
            nypi_node::proto::DeviceKind::Computer => nypi_board_proto::MachineKind::Computer,
            nypi_node::proto::DeviceKind::Android => nypi_board_proto::MachineKind::Android,
            nypi_node::proto::DeviceKind::Iphone => nypi_board_proto::MachineKind::Iphone,
        }),
        system: report.identity.system.clone(),
        version: report.identity.version.clone(),
        // What the register last wrote is only true while the hub that wrote it runs.
        connected,
        since,
        tools: report.tools.iter().map(|tool| tool.name.clone()).collect(),
        paired: Vec::new(),
        running: report.running.len() as u32,
        harnesses: report
            .harnesses
            .iter()
            .map(|harness| nypi_board_proto::HarnessBadge {
                name: harness.name.clone(),
                available: harness.available,
                sessions: None,
                profile: harness.profile.as_ref().map(|p| nypi_board_proto::ProfileFacts {
                    installed: p.installed,
                    enabled: p.enabled,
                    model: p.model.clone(),
                    thinking: p.thinking.clone(),
                    checked_at: p.checked_at.clone(),
                    signed_in: p.signed_in,
                    unavailable: p.unavailable.map(unavailable),
                    passed: p.passed,
                }),
            })
            .collect(),
    }
}

/// Reconcile account evidence separately from a diagnostic that may never have reached the service.
fn observed_accounts(
    paths: &nypi_core::config::Paths,
    device: Option<&str>,
    peer_key: Option<&str>,
    report: &mut nypi_node::proto::Report,
) {
    for harness in &mut report.harnesses {
        let Some(profile) = &mut harness.profile else { continue };
        let Some(check) = nypi_core::acp_worker::HarnessCheck::for_peer(&paths.home, device, peer_key, &harness.name)
        else {
            continue;
        };
        if check.at_or_after(profile.account_time()).is_some() {
            profile.signed_in = check.signed_in;
            profile.unavailable = check.unavailable;
            profile.account_checked_at = Some(check.at.clone());
        }
        // An equally dated device diagnostic can cover additional checks beyond the account.
        if profile.checked_at.as_deref() != Some(check.at.as_str())
            && check.at_or_after(profile.checked_at.as_deref()).is_some()
        {
            profile.checked_at = Some(check.at);
            profile.passed = Some(check.passed);
        }
    }
}

/// Combine the authenticated links, hub heartbeat and node register for the board.
pub fn fleet(paths: &nypi_core::config::Paths, now: DateTime<Utc>) -> Vec<DeviceCard> {
    let alive = nypi_hub::daemon::alive(paths, now);
    let beat = nypi_hub::daemon::heartbeat(paths);
    let mut peers = nypi_mesh::pairing::Peers::open(paths).list();
    let mut register = nypi_hub::nodes::read_register(paths);
    // The hub keeps its own personal peer for handover. It may still have its former node name.
    if let Some(id) = beat.as_ref().and_then(|b| b.instance_id.as_ref()).filter(|id| !id.is_empty()) {
        peers.retain(|_, peer| {
            if peer.instance_id == *id && peer.kind == nypi_mesh::pairing::PeerKind::Machine {
                register.remove(&peer.name);
                false
            } else {
                true
            }
        });
    }
    for (name, known) in &mut register {
        observed_accounts(paths, Some(name), known.peer_key.as_deref(), &mut known.report);
    }
    let mut cards = devices(&register, &peers, alive);
    if alive {
        for link in nypi_hub::daemon::links_up(paths) {
            if link.purpose == nypi_mesh::pairing::Purpose::Node
                && let Some(card) = cards.iter_mut().find(|c| c.name == link.name)
            {
                card.relayed = Some(link.path == nypi_hub::daemon::Via::Relayed);
            }
        }
    }
    if let Some(beat) = beat
        && let Some(mut report) = beat.local
    {
        observed_accounts(paths, None, None, &mut report);
        let mut local = device_card(&report.identity.name, &report, alive, beat.started, Some(beat.beat));
        local.role = nypi_board_proto::DeviceRole::Hub;
        local.hub_pid = Some(beat.pid);
        cards.insert(0, local);
    }
    for card in &mut cards {
        let device = card.hub_pid.is_none().then_some(card.name.as_str());
        for harness in &mut card.harnesses {
            harness.sessions = Some(nypi_core::acp_worker::OpenSession::count(&paths.home, device, &harness.name));
        }
    }
    cards
}

/// The hub's devices, from its register and its record of who is paired as what.
pub fn devices(
    register: &BTreeMap<String, nypi_hub::nodes::Known>,
    peers: &BTreeMap<String, nypi_mesh::pairing::Peer>,
    hub_running: bool,
) -> Vec<DeviceCard> {
    let mut cards: Vec<DeviceCard> = register
        .iter()
        .map(|(name, known)| {
            device_card(
                name,
                &known.report,
                known.connected && hub_running,
                known.since.clone(),
                known.heartbeat.clone(),
            )
        })
        .collect();
    for peer in peers.values() {
        // What it was admitted as (decision D93): personal, exec-only, or a browser.
        let role = match peer.kind {
            nypi_mesh::pairing::PeerKind::Browser => nypi_board_proto::DeviceAdmission::Browser,
            nypi_mesh::pairing::PeerKind::Machine => match peer.trust {
                nypi_mesh::pairing::Trust::Personal => nypi_board_proto::DeviceAdmission::Personal,
                nypi_mesh::pairing::Trust::ExecOnly => nypi_board_proto::DeviceAdmission::ExecOnly,
            },
        };
        match cards.iter_mut().find(|card| card.name == peer.name) {
            Some(card) => card.paired.push(role),
            // Admitted, and never connected as a node: a browser, or a node not started yet.
            None => cards.push(DeviceCard {
                role: if peer.kind == nypi_mesh::pairing::PeerKind::Browser {
                    nypi_board_proto::DeviceRole::Interface
                } else {
                    nypi_board_proto::DeviceRole::Node
                },
                name: peer.name.clone(),
                system: peer.system.clone(),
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
    /// Rows of tasks that stand so; `Some(None)` when the address names no standing there is,
    /// which no row has.
    pub state: Option<Option<TaskStanding>>,
    /// Rows of one kind; `Some(None)` likewise, for a kind there is not.
    pub kind: Option<Option<ActivityKind>>,
}

impl ActivityFilter {
    pub fn from_query(query: &str) -> Self {
        let mut filter = ActivityFilter::default();
        for (key, value) in super::web::pairs(query) {
            let value = Some(value).filter(|v| !v.is_empty());
            match key.as_str() {
                "q" => filter.text = value.map(|v| v.to_lowercase()),
                "origin" => filter.origin = value,
                "state" => filter.state = value.map(|tag| nypi_board_proto::known_tag(&tag)),
                "kind" => filter.kind = value.map(|tag| nypi_board_proto::known_tag(&tag)),
                _ => {}
            }
        }
        filter
    }

    fn admits(&self, row: &ActivityRow) -> bool {
        let text = self.text.as_ref().is_none_or(|t| {
            named(&row.what).is_some_and(|name| name.to_lowercase().contains(t))
                || row.detail.to_lowercase().contains(t)
        });
        let origin = self.origin.as_ref().is_none_or(|o| row.origin.contains(o.as_str()));
        let state = self.state.is_none_or(|state| state.is_some() && row.state == state);
        let kind = self.kind.is_none_or(|kind| kind == Some(row.kind));
        text && origin && state && kind
    }
}

/// The name or words a row's fact carries, which `?q=` finds it by; the page's words around them
/// are the page's.
fn named(what: &ActivityWhat) -> Option<&str> {
    match what {
        ActivityWhat::Task { goal } => Some(goal),
        ActivityWhat::ApprovalAsked { tool } => Some(tool),
        ActivityWhat::Fired { schedule } => Some(schedule),
        ActivityWhat::Alert { .. }
        | ActivityWhat::ApprovalAnswered { .. }
        | ActivityWhat::StoppedOnBoard
        | ActivityWhat::SteeredOnBoard
        | ActivityWhat::AnsweredOnBoard { .. }
        | ActivityWhat::Reflected => None,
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
            kind: ActivityKind::Task,
            what: ActivityWhat::Task { goal: task.title() },
            detail: note_text(&task.note).to_string(),
            task: Some(TaskRef { id: task.id.0.clone(), goal: task.title() }),
            state: Some(standing(task.standing(&alive))),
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
        let row = |kind: ActivityKind, what: ActivityWhat, detail: String, origin: &str| ActivityRow {
            at: at.clone(),
            kind,
            what,
            detail,
            task: task.clone(),
            state: None,
            agent: String::new(),
            origin: origin.into(),
        };
        let payload = &record["payload"];
        if let Some((level, message, _)) = alert(record) {
            let what = ActivityWhat::Alert { level: read_tag(&level) };
            rows.push(row(ActivityKind::Alert, what, message.to_string(), ""));
            continue;
        }
        match record["source"].as_str().unwrap_or_default() {
            "approval" if payload["request"].is_object() => {
                let request = &payload["request"];
                let what = ActivityWhat::ApprovalAsked { tool: request["tool"].as_str().unwrap_or_default().into() };
                let detail = format!(
                    "{} — {}",
                    request["summary"].as_str().unwrap_or_default(),
                    request["reason"].as_str().unwrap_or_default()
                );
                rows.push(row(ActivityKind::Approval, what, detail, ""));
            }
            "approval" if payload["decision"].is_object() => {
                let decision = &payload["decision"];
                let what = ActivityWhat::ApprovalAnswered { approved: decision["approved"] == true };
                rows.push(row(ActivityKind::Approval, what, decision["note"].as_str().unwrap_or_default().into(), ""));
            }
            "board" => {
                let what = if payload["stop"] == true {
                    ActivityWhat::StoppedOnBoard
                } else if payload["steer"].is_string() {
                    ActivityWhat::SteeredOnBoard
                } else {
                    ActivityWhat::AnsweredOnBoard { approved: payload["approved"] == true }
                };
                let detail = payload["steer"].as_str().or(payload["reason"].as_str()).unwrap_or_default();
                rows.push(row(ActivityKind::Board, what, detail.into(), "board"));
            }
            "reflection" if payload["reflection"].is_object() => {
                rows.push(row(ActivityKind::Reflection, ActivityWhat::Reflected, compact(&payload["reflection"]), ""));
            }
            "pulse" if pulse_kind(record) == "triggered" => {
                let inner = &payload["payload"];
                let what = ActivityWhat::Fired { schedule: inner["schedule"].as_str().unwrap_or_default().into() };
                rows.push(row(
                    ActivityKind::Trigger,
                    what,
                    inner["text"].as_str().unwrap_or_default().into(),
                    "schedule",
                ));
            }
            _ => {}
        }
    }
    rows.retain(|r| filter.admits(r));
    rows.sort_by(|a, b| b.at.cmp(&a.at));
    rows.truncate(limit);
    rows
}

/// How a task stands (`TaskRecord::standing`), as every view of the board says it on the wire.
pub(super) fn standing(standing: Standing) -> TaskStanding {
    match standing {
        Standing::Running | Standing::Recorded(TaskState::Running) => TaskStanding::Running,
        Standing::Interrupted => TaskStanding::Interrupted,
        Standing::Recorded(TaskState::Planned) => TaskStanding::Planned,
        Standing::Recorded(TaskState::BlockedOnUser) => TaskStanding::Blocked,
        Standing::Recorded(TaskState::Waiting) => TaskStanding::Waiting,
        Standing::Recorded(TaskState::Stalled) => TaskStanding::Stalled,
        Standing::Recorded(TaskState::Done) => TaskStanding::Done,
        Standing::Recorded(TaskState::Failed) => TaskStanding::Failed,
        Standing::Recorded(TaskState::Cancelled) => TaskStanding::Cancelled,
    }
}

/// Translate a device's typed account observation to the board wire.
pub(crate) fn unavailable(reason: nypi_node::proto::HarnessUnavailable) -> nypi_board_proto::HarnessUnavailable {
    use nypi_node::proto::HarnessUnavailable::*;
    match reason {
        Quota => nypi_board_proto::HarnessUnavailable::Quota,
        RateLimited => nypi_board_proto::HarnessUnavailable::RateLimited,
        SignedOut => nypi_board_proto::HarnessUnavailable::SignedOut,
    }
}

#[cfg(test)]
mod tests {
    use super::super::fixture::task;
    use super::*;

    /// Exercise the same append fold used by the service when the turn log grows.
    fn decisions_of(turns: &[TurnRecord]) -> Vec<InboxItem> {
        let mut log = nypi_core::chat::ChatLog::default();
        for turn in turns {
            log.push(turn.clone());
        }
        open_decisions(&log)
    }

    /// A task is named by what it asks, not by a coding agent's standing first sentence.
    #[test]
    fn a_task_title_skips_the_agents_preamble_and_the_topic_label() {
        use nypi_core::ledger::short_title as headline;
        let agent = "You are carrying out a task for the user on behalf of NyPi, the user's own agent. NyPi handed this \
                     task to you.\n\nTopic: Fix the importer\n\nThe rows repeat.";
        assert_eq!(headline(agent), "Fix the importer");
        assert_eq!(headline("Count the files.\n\nDone when: listed"), "Count the files");
    }

    fn alert_note(seq: u32, message: &str) -> AlertNote {
        let (level, message, since) = ("warning".into(), message.into(), "x".into());
        AlertNote { at: 0, key: format!("s1:{seq}"), level, message, since }
    }

    /// A turn of chat's as its log keeps it.
    fn turn(value: Value) -> TurnRecord {
        serde_json::from_value(value).unwrap()
    }

    fn user_turn(id: &str, at: &str, text: &str) -> TurnRecord {
        turn(
            serde_json::json!({ "turnId": id, "at": at, "origin": "userSay", "userText": text, "replyText": "On it." }),
        )
    }

    /// A turn in which the Principal had chat tell or ask the user something.
    fn stimulus_turn(id: &str, at: &str, stimulus: Value) -> TurnRecord {
        turn(serde_json::json!({ "turnId": id, "at": at, "origin": "principalStimulus", "stimulus": stimulus,
            "replyText": "The fix is ready. Merge it, or keep it for later?" }))
    }

    fn merge_or_keep() -> Value {
        serde_json::json!({ "kind": "question", "headline": "The importer fix is ready",
            "askUser": "Merge it now?",
            "choices": [
                { "label": "Merge", "reply": "Merge nypi/fix-importer into main.", "recommended": true },
                { "label": "Not now", "reply": "Keep nypi/fix-importer for now." },
            ] })
    }

    /// The same alert raised again is one item, at its newest, and what was acknowledged is out.
    #[test]
    fn the_inbox_holds_what_waits_and_forgets_what_was_acknowledged() {
        let day = [alert_note(1, "disk"), alert_note(2, "disk"), alert_note(3, "network")];
        let waiting = Waiting { approvals: &[], alerts: &day, decisions: &[] };
        let keys: Vec<String> = inbox(&waiting, &HashSet::new()).iter().map(|i| i.key()).collect();
        assert_eq!(keys, ["alert:s1:3", "alert:s1:2"]);
        let acknowledged = HashSet::from(["alert:s1:2".to_string()]);
        let keys: Vec<String> = inbox(&waiting, &acknowledged).iter().map(|i| i.key()).collect();
        assert_eq!(keys, ["alert:s1:3"]);
    }

    /// Decisions D146, D152: what the user is asked is the decision the Principal put in the
    /// conversation, once, beside the approvals and the alerts. No task is an item, whatever its
    /// ledger says: the inbox is not read from the ledger at all.
    #[test]
    fn what_waits_is_the_approvals_the_decision_asked_in_chat_and_the_alerts() {
        let day = [alert_note(1, "disk")];
        let approvals = [Approval {
            id: "ap-1".into(),
            process: "p1".into(),
            agent: "lucia".into(),
            tool: "bash".into(),
            summary: "rm -rf build/".into(),
            reason: "deletes files".into(),
            task: None,
            since: "2026-12-10T09:00:00Z".into(),
        }];
        let turns = [
            user_turn("c-1", "2026-12-10T08:00:00Z", "Fix the importer"),
            stimulus_turn("c-2", "2026-12-10T09:30:00Z", merge_or_keep()),
        ];
        let waiting = Waiting { approvals: &approvals, alerts: &day, decisions: &decisions_of(&turns) };
        let items = inbox(&waiting, &HashSet::new());
        let keys: Vec<String> = items.iter().map(|i| i.key()).collect();
        assert_eq!(keys, ["approval:ap-1", "decision:c-2", "alert:s1:1"]);
        assert_eq!(
            items[1],
            InboxItem::Decision {
                turn_id: "c-2".into(),
                headline: "The importer fix is ready".into(),
                question: Some("Merge it now?".into()),
                choices: vec!["Merge".into(), "Not now".into()],
                since: "2026-12-10T09:30:00Z".into(),
            }
        );
    }

    /// Decision D152: a task that stalled, one whose process died, and one that waits on the user
    /// are in the tree of work until they end, however long ago they last wrote, each as it
    /// stands; what ended is in it for the hour.
    #[test]
    fn the_tree_holds_every_open_task_until_it_ends() {
        let now = DateTime::parse_from_rfc3339("2026-11-05T10:20:00+00:00").unwrap().with_timezone(&Utc);
        let long_ago = |mut task: TaskRecord| {
            task.heartbeat_at = "2026-11-01T08:00:00+00:00".into();
            task
        };
        let mut interrupted = long_ago(task("t-interrupted", TaskState::Running, None, "s1"));
        interrupted.pid = 999_999;
        let all = [
            long_ago(task("t-stalled", TaskState::Stalled, None, "s1")),
            interrupted,
            long_ago(task("t-blocked", TaskState::BlockedOnUser, None, "s1")),
            long_ago(task("t-waiting", TaskState::Waiting, None, "s1")),
            long_ago(task("t-done-long-ago", TaskState::Done, None, "s1")),
            long_ago(task("t-failed-long-ago", TaskState::Failed, None, "s1")),
            task("t-done-just-now", TaskState::Done, None, "s1"),
        ];
        let tasks: BTreeMap<TaskId, TaskRecord> = all.into_iter().map(|task| (task.id.clone(), task)).collect();
        let tree = graph(&tasks, now, &Default::default(), |_| false, |_| None);
        let mut shown: Vec<(&str, TaskStanding)> = tree.iter().map(|node| (node.id.as_str(), node.state)).collect();
        shown.sort_by_key(|(id, _)| *id);
        assert_eq!(
            shown,
            [
                ("t-blocked", TaskStanding::Blocked),
                ("t-done-just-now", TaskStanding::Done),
                ("t-interrupted", TaskStanding::Interrupted),
                ("t-stalled", TaskStanding::Stalled),
                ("t-waiting", TaskStanding::Waiting),
            ]
        );
    }

    /// Settled bursts cannot displace waiting, blocked or parked tasks.
    #[test]
    fn a_burst_only_evicts_settled_history() {
        let now = DateTime::parse_from_rfc3339("2026-11-05T10:20:00+00:00").unwrap().with_timezone(&Utc);
        let mut tasks: BTreeMap<_, _> =
            (0..50).map(|n| task(&format!("t-{n}"), TaskState::Done, None, "s")).map(|r| (r.id.clone(), r)).collect();
        for (id, state) in
            [("waiting", TaskState::Waiting), ("blocked", TaskState::BlockedOnUser), ("parked", TaskState::Done)]
        {
            let mut r = task(id, state, None, "s");
            r.heartbeat_at = "2026-10-01T00:00:00Z".into();
            tasks.insert(r.id.clone(), r);
        }
        let tree = graph(&tasks, now, &HashSet::from(["parked".into()]), |_| false, |_| None);
        assert_eq!(tree.len(), GRAPH_SHOWN + 3);
        assert!(["blocked", "waiting", "parked"].iter().all(|id| tree.iter().any(|r| r.id == *id)));
    }

    /// Historical user turns have no target metadata. Preserve D146 when reading those
    /// records, including files-only messages and explicit per-turn acknowledgements.
    #[test]
    fn legacy_user_turns_retain_their_original_decision_semantics() {
        let asked = |id: &str, at: &str| stimulus_turn(id, at, merge_or_keep());
        let keys = |turns: &[TurnRecord]| -> Vec<String> { decisions_of(turns).iter().map(|i| i.key()).collect() };
        let first = [user_turn("c-1", "2026-12-10T08:00:00Z", "Fix it"), asked("c-2", "2026-12-10T09:00:00Z")];
        assert_eq!(keys(&first), ["decision:c-2"]);

        // Another update of Lucia's after it does not answer it, and a second question waits too,
        // oldest first.
        let update = stimulus_turn(
            "c-3",
            "2026-12-10T09:10:00Z",
            serde_json::json!({ "kind": "update", "headline": "Tests are green" }),
        );
        let words_only = stimulus_turn(
            "c-4",
            "2026-12-10T09:20:00Z",
            serde_json::json!({ "kind": "question", "headline": "A name is needed", "askUser": "What should it be called?" }),
        );
        let mut turns: Vec<TurnRecord> = first.to_vec();
        turns.extend([update, words_only]);
        assert_eq!(keys(&turns), ["decision:c-2", "decision:c-4"]);
        let Some(InboxItem::Decision { question, choices, headline, .. }) = decisions_of(&turns).pop() else {
            panic!("the question in words is a decision")
        };
        assert_eq!((question.as_deref(), choices.len()), (Some("What should it be called?"), 0));
        assert_eq!(headline, "A name is needed");

        // Dismissed: out of the inbox, and the other one stays.
        let waiting = |turns: &'_ [TurnRecord]| -> Vec<String> {
            let waiting = Waiting { approvals: &[], alerts: &[], decisions: &decisions_of(turns) };
            let acknowledged = HashSet::from(["decision:c-2".to_string()]);
            inbox(&waiting, &acknowledged).iter().map(|i| i.key()).collect()
        };
        assert_eq!(waiting(&turns), ["decision:c-4"]);

        // A lookup of chat's own is not the user speaking; the user's next words answer every
        // decision before them, whether they are a choice's words or their own.
        let lookup = turn(serde_json::json!({ "turnId": "c-5", "at": "2026-12-10T09:25:00Z", "origin": "chatLookup",
            "parentTurnId": "c-1", "replyText": "Found it." }));
        turns.push(lookup);
        assert_eq!(keys(&turns), ["decision:c-2", "decision:c-4"]);
        turns.push(user_turn("c-6", "2026-12-10T09:30:00Z", "Let me think about it."));
        assert!(keys(&turns).is_empty(), "the conversation moved on");
        assert!(waiting(&turns).is_empty());
        // A later question waits anew, and files alone are the user saying something.
        turns.push(asked("c-7", "2026-12-10T10:00:00Z"));
        assert_eq!(keys(&turns), ["decision:c-7"]);
        turns.push(turn(serde_json::json!({ "turnId": "c-8", "at": "2026-12-10T10:05:00Z", "origin": "userSay",
            "userAttachments": [{ "path": "attachments/shot.png", "name": "shot.png", "mimeType": "image/png",
                "bytes": 10 }],
            "replyText": "Got it." })));
        assert!(keys(&turns).is_empty());
        // A user turn with neither words nor files (a blank line) answers nothing.
        let blank = [asked("c-9", "2026-12-10T11:00:00Z"), user_turn("c-10", "2026-12-10T11:01:00Z", "  ")];
        assert_eq!(keys(&blank), ["decision:c-9"]);

        // Never one: a turn chat skipped or whose reply never came (the user was shown nothing),
        // one that only tells, and one whose question is blank.
        let mut skipped = asked("c-11", "2026-12-10T12:00:00Z");
        skipped.skipped = true;
        let mut unsaid = asked("c-12", "2026-12-10T12:01:00Z");
        unsaid.reply_text = String::new();
        let told =
            stimulus_turn("c-13", "2026-12-10T12:02:00Z", serde_json::json!({ "kind": "result", "headline": "Done" }));
        let blank_ask = stimulus_turn(
            "c-14",
            "2026-12-10T12:03:00Z",
            serde_json::json!({ "kind": "question", "headline": "h", "askUser": "  " }),
        );
        assert!(keys(&[skipped, unsaid, told, blank_ask]).is_empty());
    }

    #[test]
    fn the_hub_at_a_look_is_a_tree_of_tasks_and_its_devices() {
        let now = Utc::now();
        let at = |minutes: i64| (now - chrono::Duration::minutes(minutes)).to_rfc3339();
        let mut parent = task("t-parent", TaskState::Waiting, None, "s1");
        parent.heartbeat_at = at(5);
        parent.wake = vec!["s-1".into(), "s-2".into()];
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
        let tree = graph(&tasks, now, &Default::default(), |_| true, |id| (id == "t-child").then(|| "p2".to_string()));
        let shape: Vec<(&str, u32)> = tree.iter().map(|node| (node.id.as_str(), node.depth)).collect();
        // Newest first, a task under the one it works for; what ended long ago is gone, and a
        // task whose parent is gone stands on its own.
        assert_eq!(shape, [("t-orphan", 0), ("t-parent", 0), ("t-child", 1), ("t-done", 0)]);
        assert_eq!(tree[1].waits, ["s-1", "s-2"], "the schedules it waits on, by id");
        assert!(tree[0].waits.is_empty() && tree[2].waits.is_empty(), "only a waiting task names any");
        assert_eq!(tree[1].workspace.as_deref(), Some("10-workspaces/261119-deploy"));
        assert_eq!(
            ((&tree[2].place.folder[..], tree[2].place.device.as_deref()), tree[2].process.as_deref()),
            (("/srv/app", Some("mini")), Some("p2"))
        );

        let report = nypi_node::proto::Report {
            health: None,
            policy: None,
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
                    profile: None,
                    name: "agy".into(),
                    protocol: "acp".into(),
                    available: true,
                    mcp_transport: None,
                },
                nypi_node::proto::HarnessDeclaration {
                    profile: None,
                    name: "codex".into(),
                    protocol: "acp".into(),
                    available: false,
                    mcp_transport: None,
                },
            ],
        };
        let register = BTreeMap::from([(
            "mini".to_string(),
            nypi_hub::nodes::Known { peer_key: None, report, heartbeat: None, connected: true, since: at(3) },
        )]);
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
        assert_eq!(cards[0].kind, Some(nypi_board_proto::MachineKind::Computer));
        assert_eq!(cards[0].paired, [nypi_board_proto::DeviceAdmission::Personal]);
        assert_eq!(
            (cards[1].name.as_str(), cards[1].paired.as_slice()),
            ("phone", &[nypi_board_proto::DeviceAdmission::Browser][..])
        );
        // The coding agents it hosts, and which can start (decision D111).
        let badges: Vec<(&str, bool)> = cards[0].harnesses.iter().map(|h| (h.name.as_str(), h.available)).collect();
        assert_eq!(badges, [("agy", true), ("codex", false)]);
        let wire = serde_json::to_value(&cards[0]).unwrap();
        assert_eq!(wire["harnesses"][0], serde_json::json!({ "name": "agy", "available": true }));
        assert!(cards[1].harnesses.is_empty());
        assert!(!devices(&register, &peers, false)[0].connected, "a register nobody keeps is not believed");
    }
}
