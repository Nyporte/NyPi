//! Timers and condition triggers (docs/architecture.md §4.1, requirement R3, decision D36): things
//! that should happen later or when something changes, set by the user or the agent. A trigger is
//! a time (`at`, `every`, `daily`) or a condition (a file changed, a command succeeded or its
//! output changed); its action notifies the user or runs a prompt as a task. Schedules live in
//! `~/.nypi/schedules/schedules.jsonl`, an append-only log only the harness writes; front ends
//! check it (nypi-hub/src/scheduler.rs) and publish `timer` and `condition` pulses when one fires.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Datelike, Local, NaiveTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::memory::now;
use crate::place::DeviceFolder;

/// A command condition is given this long per check.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// Conditions are not checked more often than this.
const MIN_CHECK_MINUTES: u64 = 1;
/// The longest interval a schedule may name: ten years.
const MAX_MINUTES: u64 = 10 * 366 * 24 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandWhen {
    /// The command exits 0 (it did not before).
    Succeeds,
    /// Its output differs from the last check.
    Changes,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Trigger {
    /// Once, at this time (RFC 3339, or local `YYYY-MM-DD HH:MM`).
    At {
        at: String,
    },
    Every {
        minutes: u64,
    },
    /// Every day at `HH:MM` local time, or only on `weekdays` (mon, tue, ...).
    Daily {
        time: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        weekdays: Vec<String>,
    },
    FileChanged {
        path: String,
    },
    Command {
        command: String,
        #[serde(default = "default_check_minutes")]
        every_minutes: u64,
        when: CommandWhen,
    },
}

fn default_check_minutes() -> u64 {
    5
}

impl Trigger {
    pub fn is_condition(&self) -> bool {
        matches!(self, Trigger::FileChanged { .. } | Trigger::Command { .. })
    }

    pub fn describe(&self) -> String {
        match self {
            Trigger::At { at } => format!("at {at}"),
            Trigger::Every { minutes } => format!("every {minutes} min"),
            Trigger::Daily { time, weekdays } if weekdays.is_empty() => format!("daily at {time}"),
            Trigger::Daily { time, weekdays } => format!("{} at {time}", weekdays.join(",")),
            Trigger::FileChanged { path } => format!("when {path} changes"),
            Trigger::Command { command, every_minutes, when } => {
                let when = match when {
                    CommandWhen::Succeeds => "succeeds",
                    CommandWhen::Changes => "output changes",
                };
                format!("when `{command}` {when} (checked every {every_minutes} min)")
            }
        }
    }

    /// Why this trigger cannot work, checked when it is added.
    pub fn problem(&self) -> Option<String> {
        match self {
            Trigger::At { at } => parse_time(at).is_none().then(|| format!("cannot read the time {at:?}")),
            Trigger::Every { minutes } => (*minutes == 0 || *minutes > MAX_MINUTES)
                .then(|| format!("every needs minutes between 1 and {MAX_MINUTES} (ten years)")),
            Trigger::Daily { time, weekdays } => {
                if NaiveTime::parse_from_str(time, "%H:%M").is_err() {
                    return Some(format!("daily needs HH:MM, not {time:?}"));
                }
                weekdays
                    .iter()
                    .find(|d| weekday(d).is_none())
                    .map(|d| format!("unknown weekday {d:?} (mon, tue, wed, thu, fri, sat, sun)"))
            }
            Trigger::FileChanged { path } => path.trim().is_empty().then(|| "fileChanged needs a path".into()),
            Trigger::Command { command, every_minutes, .. } => {
                if command.trim().is_empty() {
                    return Some("command needs a command".into());
                }
                (*every_minutes > MAX_MINUTES).then(|| format!("everyMinutes may be at most {MAX_MINUTES} (ten years)"))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Action {
    /// Tell the user, through the front end and the notification channels.
    Notify { text: String },
    /// Run this as a task for the agent, in its own process.
    Prompt { text: String },
}

impl Action {
    pub fn text(&self) -> &str {
        match self {
            Action::Notify { text } | Action::Prompt { text } => text,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ScheduleEvent {
    Added {
        id: String,
        at: String,
        trigger: Trigger,
        action: Action,
        /// Who set it: "user" or the agent's name.
        by: String,
        /// Where a prompt or a command runs.
        cwd: PathBuf,
        /// The folder on another device a prompt runs at; `cwd` is then where the hub keeps
        /// that conversation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote: Option<DeviceFolder>,
        /// Conditions fire once unless this is set.
        #[serde(default)]
        repeat: bool,
    },
    /// A condition's observed state changed without firing (its first check).
    Observed {
        id: String,
        at: String,
        observed: String,
    },
    Fired {
        id: String,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observed: Option<String>,
        /// Older firings had no recoverable identity and cannot safely be replayed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occurrence: Option<u64>,
    },
    /// The outbox or the Principal accepted this occurrence. A queued Principal activation
    /// remains recoverable until the runner takes it up.
    Accepted {
        id: String,
        occurrence: u64,
    },
    Started {
        id: String,
        occurrence: u64,
    },
    Cancelled {
        id: String,
        at: String,
        by: String,
    },
    /// The goal the schedule serves and the Principal's activation that set it (decision D85).
    Campaign {
        id: String,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activation: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    pub id: String,
    pub trigger: Trigger,
    pub action: Action,
    pub by: String,
    pub cwd: PathBuf,
    /// The folder on another device a prompt runs at, when it is not on this computer.
    pub remote: Option<DeviceFolder>,
    pub repeat: bool,
    pub created: String,
    pub last_fired: Option<String>,
    pub fired: usize,
    pub observed: Option<String>,
    /// A one-shot that fired, or cancelled.
    pub finished: bool,
    /// The goal (`g-…`) it serves, when it serves one (decision D85).
    pub goal: Option<String>,
    /// The Principal's activation (`a-…`) that set it.
    pub spawned_by_activation: Option<String>,
    /// Still owed to a receiver, including work accepted into the Principal's durable queue.
    #[serde(skip)]
    pub outstanding: BTreeMap<u64, Handoff>,
    /// Kept across later occurrences and cancellation, so even a late settlement sees its handoff.
    #[serde(skip)]
    pub accepted: bool,
}

/// Outstanding occurrences of a schedule. Only the receiver changes Triggered to Accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handoff {
    Triggered,
    Accepted,
}

/// What a prompt can still do for the task which scheduled it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Continuation {
    Pending,
    Accepted,
}

impl Schedule {
    pub fn continuation(&self) -> Option<Continuation> {
        if !matches!(self.action, Action::Prompt { .. }) {
            return None;
        }
        if self.accepted {
            return Some(Continuation::Accepted);
        }
        (!self.finished || !self.outstanding.is_empty()).then_some(Continuation::Pending)
    }

    pub fn is_one_shot(&self) -> bool {
        matches!(self.trigger, Trigger::At { .. }) || (self.trigger.is_condition() && !self.repeat)
    }

    /// When it fires next as the scheduler sees it (decision D127, the one reading the board and
    /// the scheduler share): one that is due fires on the scheduler's next round, so never before
    /// `now`. None for a condition (`FileChanged`, `Command`), which has no time, and for one that
    /// is over.
    pub fn next_fire(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if self.finished {
            return None;
        }
        self.due_at(now).map(|at| at.max(now))
    }

    /// When its time came or comes, counted from its last firing (or from when it was set),
    /// however long ago that is: what `ScheduleStore::due` fires by and `next_fire` shows, so a
    /// view never puts an overdue schedule on another day. None for a condition.
    fn due_at(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let since = parse_time(self.last_fired.as_deref().unwrap_or(&self.created)).unwrap_or(now);
        match &self.trigger {
            Trigger::At { at } => parse_time(at),
            Trigger::Every { minutes } => after(since, *minutes),
            Trigger::Daily { time, weekdays } => next_daily(since, time, weekdays),
            Trigger::FileChanged { .. } | Trigger::Command { .. } => None,
        }
    }
}

/// A schedule that is due now.
#[derive(Clone, Debug)]
pub struct Firing {
    pub schedule: Schedule,
    pub observed: Option<String>,
    /// The round that found it due; recorded as the firing time.
    pub at: DateTime<Utc>,
}

/// Every schedule as the log's events leave it, in the order they were added.
#[derive(Default)]
struct All {
    list: Vec<Schedule>,
    /// Where each id is in `list`.
    place: std::collections::HashMap<String, usize>,
}

impl All {
    /// Active schedule listings use the same filter for a current read and for background context.
    fn active(&self) -> Vec<Schedule> {
        self.list.iter().filter(|schedule| !schedule.finished).cloned().collect()
    }

    fn get(&self, id: &str) -> Option<&Schedule> {
        self.place.get(id).map(|index| &self.list[*index])
    }
}

impl crate::jsonl::LogFold for All {
    fn apply(&mut self, line: &str, _: u64) {
        take_in(self, line);
    }
}

/// Take one line of the log into the fold. Unreadable lines are skipped.
fn take_in(all: &mut All, line: &str) {
    let Ok(event) = serde_json::from_str::<ScheduleEvent>(line) else { return };
    let known = |all: &mut All, id: &str| all.place.get(id).copied();
    match event {
        ScheduleEvent::Added { id, at, trigger, action, by, cwd, remote, repeat } => {
            let schedule = Schedule {
                id: id.clone(),
                trigger,
                action,
                by,
                cwd,
                remote,
                repeat,
                created: at,
                last_fired: None,
                fired: 0,
                observed: None,
                finished: false,
                goal: None,
                spawned_by_activation: None,
                outstanding: BTreeMap::new(),
                accepted: false,
            };
            match known(all, &id) {
                Some(index) => all.list[index] = schedule,
                None => {
                    all.place.insert(id, all.list.len());
                    all.list.push(schedule);
                }
            }
        }
        ScheduleEvent::Observed { id, observed, .. } => {
            if let Some(index) = known(all, &id) {
                all.list[index].observed = Some(observed);
            }
        }
        ScheduleEvent::Fired { id, at, observed, occurrence } => {
            if let Some(index) = known(all, &id) {
                let s = &mut all.list[index];
                s.last_fired = Some(at);
                s.fired += 1;
                if let Some(number) = occurrence {
                    s.outstanding.insert(number, Handoff::Triggered);
                }
                if observed.is_some() {
                    s.observed = observed;
                }
                s.finished |= s.is_one_shot();
            }
        }
        ScheduleEvent::Accepted { id, occurrence } => {
            if let Some(index) = known(all, &id) {
                let schedule = &mut all.list[index];
                if let Some(state) = schedule.outstanding.get_mut(&occurrence) {
                    schedule.accepted = true;
                    match schedule.action {
                        Action::Notify { .. } => {
                            schedule.outstanding.remove(&occurrence);
                        }
                        Action::Prompt { .. } => *state = Handoff::Accepted,
                    }
                }
            }
        }
        ScheduleEvent::Started { id, occurrence } => {
            if let Some(index) = known(all, &id) {
                all.list[index].outstanding.remove(&occurrence);
            }
        }
        ScheduleEvent::Cancelled { id, .. } => {
            if let Some(index) = known(all, &id) {
                all.list[index].finished = true;
            }
        }
        ScheduleEvent::Campaign { id, goal, activation, .. } => {
            if let Some(index) = known(all, &id) {
                let schedule = &mut all.list[index];
                schedule.goal = goal.or(schedule.goal.take());
                schedule.spawned_by_activation = activation.or(schedule.spawned_by_activation.take());
            }
        }
    }
}

pub struct ScheduleStore {
    path: PathBuf,
    schedules: crate::jsonl::Folded<All>,
    /// Command conditions run under this: the agent wrote them, and they run unattended.
    sandbox: crate::sandbox::Sandbox,
    /// The hub's devices, when this store is the hub's: a command condition set at a folder on
    /// a device is checked there, by that device's node (decision D80).
    devices: Option<std::sync::Arc<dyn crate::place::DeviceLookup>>,
}

impl ScheduleStore {
    pub fn new(path: PathBuf) -> Self {
        let schedules = crate::jsonl::Folded::shared(&path);
        ScheduleStore { path, schedules, sandbox: Default::default(), devices: None }
    }

    /// Check command conditions set at another device on that device.
    pub fn with_devices(mut self, devices: Option<std::sync::Arc<dyn crate::place::DeviceLookup>>) -> Self {
        self.devices = devices;
        self
    }

    pub fn sandboxed(mut self, sandbox: crate::sandbox::Sandbox) -> Self {
        self.sandbox = sandbox;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&self, event: &ScheduleEvent) -> std::io::Result<()> {
        crate::jsonl::append(&self.path, event)
    }

    /// Look at every schedule ever added, finished ones included, oldest first, without copying
    /// them. Only what was appended to the log since the last look is read.
    fn read<R>(&self, look: impl FnOnce(&[Schedule]) -> R) -> R {
        self.schedules.last_good(|all| look(&all.list))
    }

    /// Every schedule ever added, finished ones included, oldest first.
    pub fn try_load_all(&self) -> std::io::Result<Vec<Schedule>> {
        self.schedules.read(|all| all.list.clone())
    }

    /// All schedules for background operations that can use the last complete fold.
    pub fn load_all(&self) -> Vec<Schedule> {
        self.read(<[Schedule]>::to_vec)
    }

    /// Schedules still waiting to fire, for background context that can use the last good read.
    pub fn active(&self) -> Vec<Schedule> {
        self.schedules.last_good(All::active)
    }

    /// An explicit request to list schedules must distinguish an empty list from a read failure.
    pub fn try_active(&self) -> std::io::Result<Vec<Schedule>> {
        self.schedules.read(All::active)
    }

    pub fn get(&self, id: &str) -> Option<Schedule> {
        self.schedules.last_good(|all| all.get(id).cloned())
    }

    /// The schedules from this round's successful add calls which can bring its worker back.
    pub(crate) fn continuations(&self, ids: &[String]) -> Vec<String> {
        self.schedules.last_good(|all| {
            ids.iter().filter(|id| all.get(id).and_then(Schedule::continuation).is_some()).cloned().collect()
        })
    }

    /// Even a finished one-shot may still have work awaiting the hub.
    pub fn outstanding(&self) -> Vec<Schedule> {
        self.read(|all| all.iter().filter(|s| !s.outstanding.is_empty()).cloned().collect())
    }

    pub fn add(&self, trigger: Trigger, action: Action, by: &str, cwd: &Path, repeat: bool) -> anyhow::Result<String> {
        self.add_at(trigger, action, by, cwd, None, repeat)
    }

    /// `add`, for a conversation whose place is `remote`, a folder on another device. A command
    /// condition is checked on that device where this store reaches it (the hub's); a watched
    /// file would be looked for on this computer, so that one is not taken.
    pub fn add_at(
        &self,
        trigger: Trigger,
        action: Action,
        by: &str,
        cwd: &Path,
        remote: Option<&DeviceFolder>,
        repeat: bool,
    ) -> anyhow::Result<String> {
        if let Some(remote) = remote
            && trigger.is_condition()
            && !(matches!(trigger, Trigger::Command { .. }) && self.devices.is_some())
        {
            anyhow::bail!(
                "this condition would be checked on the hub's computer, not on {}; use a command condition (it is \
                 run on {}), or a time, and check when it fires",
                remote.device,
                remote.device
            );
        }
        if let Some(problem) = trigger.problem() {
            anyhow::bail!("{problem}");
        }
        if action.text().trim().is_empty() {
            anyhow::bail!("the action needs text");
        }
        let id = format!("s-{}", &uuid::Uuid::now_v7().simple().to_string()[20..]);
        self.append(&ScheduleEvent::Added {
            id: id.clone(),
            at: now(),
            trigger,
            action,
            by: by.to_string(),
            cwd: cwd.to_path_buf(),
            remote: remote.cloned(),
            repeat,
        })?;
        Ok(id)
    }

    /// Record the goal `id` serves and the activation that set it.
    pub fn attribute(&self, id: &str, goal: Option<String>, activation: Option<String>) -> anyhow::Result<()> {
        if goal.is_none() && activation.is_none() {
            return Ok(());
        }
        anyhow::ensure!(self.get(id).is_some(), "no schedule {id}");
        self.append(&ScheduleEvent::Campaign { id: id.to_string(), at: now(), goal, activation })?;
        Ok(())
    }

    /// Check every active schedule once: times against `now`, conditions by looking (a file's
    /// fingerprint, a command's exit and output). Records first observations and returns what
    /// fires; the caller records each firing once it has acted on it. `checked` holds when each
    /// condition was last looked at, so commands run at their own interval.
    pub async fn due(&self, now: DateTime<Utc>, checked: &mut BTreeMap<String, DateTime<Utc>>) -> Vec<Firing> {
        let mut firings = Vec::new();
        for schedule in self.active() {
            match &schedule.trigger {
                Trigger::At { .. } | Trigger::Every { .. } | Trigger::Daily { .. } => {
                    if schedule.due_at(now).is_some_and(|due| now >= due) {
                        firings.push(Firing { schedule, observed: None, at: now });
                    }
                }
                Trigger::FileChanged { .. } | Trigger::Command { .. } => {
                    let every = match &schedule.trigger {
                        Trigger::Command { every_minutes, .. } => (*every_minutes).max(MIN_CHECK_MINUTES),
                        _ => MIN_CHECK_MINUTES,
                    };
                    // An interval no date can hold never comes due: skipped, not a crash.
                    let next = checked.get(&schedule.id).map(|at| after(*at, every));
                    if next.is_some_and(|next| next.is_none_or(|next| now < next)) {
                        continue;
                    }
                    checked.insert(schedule.id.clone(), now);
                    // A device that is away is not looked at: what it would say is not known,
                    // and a guess must neither fire the schedule nor become its last observation.
                    let Some(observed) = observe(&schedule, &self.sandbox, self.devices.as_deref()).await else {
                        continue;
                    };
                    let fires = match (&schedule.trigger, &schedule.observed) {
                        (Trigger::Command { when: CommandWhen::Succeeds, .. }, before) => {
                            observed.starts_with("ok") && before.as_deref().is_none_or(|b| !b.starts_with("ok"))
                        }
                        (_, None) => false,
                        (_, Some(before)) => *before != observed,
                    };
                    if fires {
                        firings.push(Firing { schedule, observed: Some(observed), at: now });
                    } else if schedule.observed.as_deref() != Some(observed.as_str()) {
                        let _ = self.append(&ScheduleEvent::Observed {
                            id: schedule.id.clone(),
                            at: now.to_rfc3339(),
                            observed,
                        });
                    }
                }
            }
        }
        firings
    }

    /// Persist the observation and its identity together. A cancellation or another firing
    /// that won the race with the due scan invalidates the snapshot.
    pub fn record_fired(&self, firing: &Firing) -> std::io::Result<Option<u64>> {
        self.schedules.append_with(|all| {
            let id = &firing.schedule.id;
            let Some(s) = all.get(id).filter(|s| !s.finished && s.fired == firing.schedule.fired) else {
                return (vec![], None);
            };
            let occurrence = s.fired as u64 + 1;
            let event = ScheduleEvent::Fired {
                id: id.clone(),
                at: firing.at.to_rfc3339(),
                observed: firing.observed.clone(),
                occurrence: Some(occurrence),
            };
            (vec![event], Some(occurrence))
        })
    }

    /// Admit once. Reoffering a queued prompt restores that same activation after a restart.
    /// None means the occurrence has already left the queue or never existed.
    pub fn accept(&self, id: &str, number: u64) -> std::io::Result<Option<Handoff>> {
        self.schedules.append_with(|all| {
            let before = all.get(id).and_then(|s| s.outstanding.get(&number)).copied();
            let event = (before == Some(Handoff::Triggered))
                .then(|| ScheduleEvent::Accepted { id: id.to_owned(), occurrence: number });
            (event.into_iter().collect(), before)
        })
    }

    /// Only the Principal taking the activation off its queue may consume the durable entry.
    pub(crate) fn start(&self, id: &str, number: u64) -> std::io::Result<bool> {
        self.schedules.append_with(|all| {
            let ready = all.get(id).and_then(|s| s.outstanding.get(&number)) == Some(&Handoff::Accepted);
            let event = ready.then(|| ScheduleEvent::Started { id: id.to_owned(), occurrence: number });
            (event.into_iter().collect(), ready)
        })
    }
}

/// `start` plus `minutes`, or None when no date can hold it. The numbers come from the model and
/// from a file on disk, so a schedule the checks at `add` never saw must still not panic the
/// scheduler every round.
fn after(start: DateTime<Utc>, minutes: u64) -> Option<DateTime<Utc>> {
    let minutes = chrono::Duration::try_minutes(i64::try_from(minutes).ok()?)?;
    start.checked_add_signed(minutes)
}

/// Run a command condition on the device it was set at, through that device's node: under that
/// device's own guard and sandbox, like any call. None while the device cannot be reached.
async fn observe_on_device(
    devices: &dyn crate::place::DeviceLookup,
    remote: &DeviceFolder,
    command: &str,
) -> Option<String> {
    use nypi_node::proto::{Block, Call, FromNode};
    let node = devices.node(&remote.device).ok()?;
    let id = format!("c-{}", uuid::Uuid::now_v7().simple());
    let call = Call {
        quiet: false,
        id: id.clone(),
        task: None,
        tool: "bash".into(),
        arguments: serde_json::json!({ "command": command }),
        folder: remote.folder.clone(),
    };
    let (events, mut heard) = tokio::sync::mpsc::unbounded_channel();
    if tokio::time::timeout(COMMAND_TIMEOUT, node.call(call, events)).await.is_err() {
        node.cancel(&id);
        return Some("timeout".into());
    }
    let mut last = None;
    while let Ok(event) = heard.try_recv() {
        if event.ends_call() {
            last = Some(event);
        }
    }
    Some(match last? {
        FromNode::Finished { result, .. } => {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            for block in &result.content {
                if let Block::Text { text } = block {
                    text.hash(&mut hasher);
                }
            }
            let state = if result.is_error { "failed" } else { "ok" };
            format!("{state}:{:016x}", hasher.finish())
        }
        // The device's own rules said no: an observation of its own, which is never "ok".
        FromNode::Refused { reason, .. } => format!("refused:{reason}"),
        _ => return None,
    })
}

/// A condition's current state, as a short fingerprint: the file's size and modification time,
/// or the command's outcome and a hash of its output.
async fn observe(
    schedule: &Schedule,
    sandbox: &crate::sandbox::Sandbox,
    devices: Option<&dyn crate::place::DeviceLookup>,
) -> Option<String> {
    if let (Some(remote), Trigger::Command { command, .. }) = (&schedule.remote, &schedule.trigger) {
        // Never on this computer: the command was written for that device's files.
        return observe_on_device(devices?, remote, command).await;
    }
    Some(match &schedule.trigger {
        Trigger::FileChanged { path } => {
            let path = crate::config::expand_home(path);
            let path = if path.is_absolute() { path } else { schedule.cwd.join(path) };
            match std::fs::metadata(&path) {
                Ok(meta) => {
                    let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
                    format!("{}:{}", meta.len(), modified.map_or(0, |d| d.as_nanos()))
                }
                Err(_) => "missing".into(),
            }
        }
        Trigger::Command { command, .. } => {
            let mut cmd = tokio::process::Command::from(sandbox.command("bash"));
            cmd.arg("-c").arg(command).current_dir(&schedule.cwd).stdin(std::process::Stdio::null()).kill_on_drop(true);
            match tokio::time::timeout(COMMAND_TIMEOUT, cmd.output()).await {
                Ok(Ok(output)) => {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    output.stdout.hash(&mut hasher);
                    let state = if output.status.success() { "ok" } else { "failed" };
                    format!("{state}:{:016x}", hasher.finish())
                }
                Ok(Err(error)) => format!("error:{error}"),
                Err(_) => "timeout".into(),
            }
        }
        _ => String::new(),
    })
}

/// How far past a local time that never was the first one that is may lie: a clock change skips an
/// hour, and a place that moves across the date line a whole day.
const LONGEST_GAP_MINUTES: i64 = 26 * 60;

/// The instant a wall clock in `tz` reads `local`: the first of two when the clock is set back,
/// and when it is set forward past `local` (02:30 on the night that has no 02:30), the first
/// instant after the gap, so what was set for then is late by less than the gap and never dropped.
fn instant_of<Tz: TimeZone>(tz: &Tz, local: chrono::NaiveDateTime) -> Option<DateTime<Utc>> {
    (0..=LONGEST_GAP_MINUTES).find_map(|minutes| {
        let local = local.checked_add_signed(chrono::Duration::minutes(minutes))?;
        tz.from_local_datetime(&local).earliest().map(|at| at.with_timezone(&Utc))
    })
}

/// RFC 3339, or a local `YYYY-MM-DD HH:MM` as people write it.
pub fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    parse_time_in(&Local, text)
}

fn parse_time_in<Tz: TimeZone>(tz: &Tz, text: &str) -> Option<DateTime<Utc>> {
    if let Ok(t) = DateTime::parse_from_rfc3339(text.trim()) {
        return Some(t.with_timezone(&Utc));
    }
    let naive = chrono::NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M").ok()?;
    instant_of(tz, naive)
}

/// The day a schedule's weekday names (`mon`, `Monday`): its first three letters, in any case.
pub fn weekday(text: &str) -> Option<chrono::Weekday> {
    text.trim().get(..3)?.to_lowercase().parse::<chrono::Weekday>().ok()
}

/// The first `HH:MM` (local) on an allowed weekday strictly after `after`. Missed occurrences
/// while nothing ran collapse into one: the next is counted from the last firing.
pub fn next_daily(after: DateTime<Utc>, time: &str, weekdays: &[String]) -> Option<DateTime<Utc>> {
    next_daily_in(&Local, after, time, weekdays)
}

fn next_daily_in<Tz: TimeZone>(
    tz: &Tz,
    after: DateTime<Utc>,
    time: &str,
    weekdays: &[String],
) -> Option<DateTime<Utc>> {
    let time = NaiveTime::parse_from_str(time, "%H:%M").ok()?;
    let allowed: Vec<chrono::Weekday> = weekdays.iter().filter_map(|d| weekday(d)).collect();
    let local = after.with_timezone(tz);
    for offset in 0..=8 {
        let day = local.date_naive() + chrono::Duration::days(offset);
        if !allowed.is_empty() && !allowed.contains(&day.weekday()) {
            continue;
        }
        let Some(candidate) = instant_of(tz, day.and_time(time)) else { continue };
        if candidate > after {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, ScheduleStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ScheduleStore::new(dir.path().join("schedules.jsonl"));
        (dir, store)
    }

    /// A pre-D160 firing is history with no delivery receipt. Its count still determines the
    /// next occurrence of a repeating timer; replaying an old one-shot could execute it twice.
    #[tokio::test]
    async fn old_schedule_lines_keep_their_clock_but_never_invent_a_receipt() {
        let (_dir, store) = store();
        let old = r#"{"event":"added","id":"once","at":"2000-01-01T00:00:00Z","trigger":{"kind":"at","at":"2000-01-01T00:00:00Z"},"action":{"kind":"prompt","text":"check"},"by":"user","cwd":"/work"}
{"event":"fired","id":"once","at":"2000-01-01T01:00:00Z"}
{"event":"added","id":"again","at":"2000-01-01T00:00:00Z","trigger":{"kind":"every","minutes":60},"action":{"kind":"prompt","text":"check"},"by":"user","cwd":"/work"}
{"event":"fired","id":"again","at":"2000-01-01T01:00:00Z"}
"#;
        std::fs::write(store.path(), old).unwrap();
        assert!(store.outstanding().is_empty());
        let once = store.get("once").unwrap();
        assert!(once.finished && once.fired == 1);
        assert_eq!(once.continuation(), None);
        assert_eq!(store.get("again").unwrap().continuation(), Some(Continuation::Pending));
        let mut time = parse_time("2000-01-01T02:00:00Z").unwrap();
        // Both occurrences are owed even when a third tick precedes acceptance of the first.
        for number in [2, 3] {
            let due = store.due(time, &mut BTreeMap::new()).await;
            assert_eq!(due.len(), 1);
            assert_eq!(store.record_fired(&due[0]).unwrap(), Some(number));
            assert_eq!(store.record_fired(&due[0]).unwrap(), None);
            time += chrono::Duration::hours(1);
        }
        for number in [3, 2] {
            assert_eq!(store.accept("again", number).unwrap(), Some(Handoff::Triggered));
            assert_eq!(store.accept("again", number).unwrap(), Some(Handoff::Accepted));
            assert!(store.start("again", number).unwrap());
            assert!(!store.start("again", number).unwrap());
            assert_eq!(store.accept("again", number).unwrap(), None);
        }
        assert!(store.outstanding().is_empty());
        assert_eq!(store.get("again").unwrap().continuation(), Some(Continuation::Accepted));
    }

    #[tokio::test]
    async fn times_fire_when_due_and_one_shots_finish() {
        let (dir, store) = store();
        let notify = |t: &str| Action::Notify { text: t.into() };
        let soon = (Utc::now() + chrono::Duration::minutes(30)).to_rfc3339();
        let at = store.add(Trigger::At { at: soon }, notify("dentist"), "user", dir.path(), false).unwrap();
        let every = store.add(Trigger::Every { minutes: 60 }, notify("stretch"), "Lucia", dir.path(), false).unwrap();
        assert!(store.add(Trigger::Every { minutes: 0 }, notify("x"), "user", dir.path(), false).is_err());
        assert!(
            store
                .add(Trigger::Daily { time: "25:00".into(), weekdays: vec![] }, notify("x"), "user", dir.path(), false)
                .is_err()
        );

        let mut checked = BTreeMap::new();
        assert!(store.due(Utc::now(), &mut checked).await.is_empty(), "nothing is due yet");
        let later = Utc::now() + chrono::Duration::minutes(61);
        let firings = store.due(later, &mut checked).await;
        let ids: Vec<&str> = firings.iter().map(|f| f.schedule.id.as_str()).collect();
        assert_eq!(ids, [at.as_str(), every.as_str()]);
        for firing in &firings {
            store.record_fired(firing).unwrap();
        }
        assert!(store.get(&at).unwrap().finished, "a one-shot is done once it fired");
        assert_eq!(store.active().len(), 1);
        assert!(store.due(later, &mut checked).await.is_empty(), "a repeating timer waits a full interval again");
    }

    /// Decision D127: when a schedule fires next is read one way, by the board and the scheduler
    /// alike: never before now, from its last firing, and nothing for a condition or one done.
    #[test]
    fn next_fire_is_read_one_way_for_every_view() {
        let (dir, store) = store();
        let notify = |t: &str| Action::Notify { text: t.into() };
        let every = store.add(Trigger::Every { minutes: 60 }, notify("stretch"), "user", dir.path(), false).unwrap();
        let file = store.add(Trigger::FileChanged { path: "x".into() }, notify("x"), "user", dir.path(), true).unwrap();
        let now = Utc::now();
        let every = store.get(&every).unwrap();
        let next = every.next_fire(now).unwrap();
        assert!(next > now + chrono::Duration::minutes(59) && next <= now + chrono::Duration::minutes(60));
        assert_eq!(
            every.next_fire(now + chrono::Duration::hours(3)),
            Some(now + chrono::Duration::hours(3)),
            "due now"
        );
        assert_eq!(store.get(&file).unwrap().next_fire(now), None, "a condition has no time");
        let done = Schedule { finished: true, ..every };
        assert_eq!(done.next_fire(now), None);
    }

    /// Five hours behind UTC, four from 2027-03-14 02:00 on: the clock goes from 02:00 to 03:00,
    /// and no other change is ever made. A zone of the test's own, so none of the process's is set.
    #[derive(Clone, Debug)]
    struct SpringForward;

    impl SpringForward {
        fn offset(summer: bool) -> chrono::FixedOffset {
            chrono::FixedOffset::west_opt(if summer { 4 } else { 5 } * 3600).unwrap()
        }

        /// The local time the gap begins at.
        fn gap() -> chrono::NaiveDateTime {
            chrono::NaiveDate::from_ymd_opt(2027, 3, 14).unwrap().and_hms_opt(2, 0, 0).unwrap()
        }
    }

    impl TimeZone for SpringForward {
        type Offset = chrono::FixedOffset;

        fn from_offset(_: &chrono::FixedOffset) -> Self {
            SpringForward
        }

        fn offset_from_local_date(&self, date: &chrono::NaiveDate) -> chrono::MappedLocalTime<chrono::FixedOffset> {
            self.offset_from_local_datetime(&date.and_time(NaiveTime::MIN))
        }

        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> chrono::MappedLocalTime<chrono::FixedOffset> {
            match *local - Self::gap() {
                before if before < chrono::Duration::zero() => chrono::MappedLocalTime::Single(Self::offset(false)),
                within if within < chrono::Duration::hours(1) => chrono::MappedLocalTime::None,
                _ => chrono::MappedLocalTime::Single(Self::offset(true)),
            }
        }

        fn offset_from_utc_date(&self, date: &chrono::NaiveDate) -> chrono::FixedOffset {
            self.offset_from_utc_datetime(&date.and_time(NaiveTime::MIN))
        }

        fn offset_from_utc_datetime(&self, utc: &chrono::NaiveDateTime) -> chrono::FixedOffset {
            Self::offset(*utc >= Self::gap() + chrono::Duration::hours(5))
        }
    }

    /// Decision D136: a time the clock skips is the first instant after the gap, so a schedule set
    /// for it fires that day instead of being passed over (a weekly one, for a week).
    #[test]
    fn a_time_the_clock_skips_is_the_first_one_after_the_gap() {
        let utc = |text: &str| DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc);
        let after_the_gap = utc("2027-03-14T07:00:00Z");
        assert_eq!(parse_time_in(&SpringForward, "2027-03-14 02:00"), Some(after_the_gap));
        assert_eq!(parse_time_in(&SpringForward, "2027-03-14 02:30"), Some(after_the_gap));
        assert_eq!(parse_time_in(&SpringForward, "2027-03-14 01:59"), Some(utc("2027-03-14T06:59:00Z")));
        assert_eq!(parse_time_in(&SpringForward, "2027-03-14 03:00"), Some(after_the_gap));

        let next = |after: &str, weekdays: &[String]| next_daily_in(&SpringForward, utc(after), "02:30", weekdays);
        assert_eq!(next("2027-03-13T12:00:00Z", &[]), Some(after_the_gap));
        // 2027-03-14 is a Sunday: the one day in the week it is set for.
        assert_eq!(next("2027-03-13T12:00:00Z", &["sun".into()]), Some(after_the_gap));
        // Fired once the gap was over, it is not due again that day.
        assert_eq!(next("2027-03-14T07:00:00Z", &[]), Some(utc("2027-03-15T06:30:00Z")));
        assert_eq!(next("2027-03-14T07:00:20Z", &["sun".into()]), Some(utc("2027-03-21T06:30:00Z")));
    }

    /// Decision D136: what the board says of an overdue schedule is what the scheduler does with it.
    #[tokio::test]
    async fn an_overdue_schedule_fires_next_when_the_scheduler_fires_it() {
        let (dir, store) = store();
        let now = Utc::now();
        // Set two days ago for a time of day that came an hour ago: overdue by far more than a minute.
        let time = (now - chrono::Duration::hours(1)).with_timezone(&Local).format("%H:%M").to_string();
        let added = |id: &str, trigger: Trigger| ScheduleEvent::Added {
            id: id.into(),
            at: (now - chrono::Duration::days(2)).to_rfc3339(),
            trigger,
            action: Action::Notify { text: id.into() },
            by: "user".into(),
            cwd: dir.path().into(),
            remote: None,
            repeat: false,
        };
        store.append(&added("s-daily", Trigger::Daily { time, weekdays: vec![] })).unwrap();
        store.append(&added("s-every", Trigger::Every { minutes: 90 })).unwrap();
        store.append(&added("s-never", Trigger::Every { minutes: u64::MAX })).unwrap();
        assert_eq!(store.get("s-daily").unwrap().next_fire(now), Some(now));
        assert_eq!(store.get("s-every").unwrap().next_fire(now), Some(now));
        assert_eq!(store.get("s-never").unwrap().next_fire(now), None, "no date can hold it");

        let firings = store.due(now, &mut BTreeMap::new()).await;
        assert_eq!(firings.iter().map(|f| f.schedule.id.as_str()).collect::<Vec<_>>(), ["s-daily", "s-every"]);
        for firing in &firings {
            store.record_fired(firing).unwrap();
        }
        assert!(store.get("s-daily").unwrap().next_fire(now).unwrap() > now + chrono::Duration::hours(20));
        assert!(store.due(now, &mut BTreeMap::new()).await.is_empty());
    }

    #[test]
    fn daily_skips_to_the_next_allowed_day() {
        let monday_noon = Local.with_ymd_and_hms(2026, 11, 2, 12, 0, 0).unwrap().with_timezone(&Utc);
        let next = next_daily(monday_noon, "09:30", &[]).unwrap().with_timezone(&Local);
        assert_eq!((next.day(), next.format("%H:%M").to_string()), (3, "09:30".into()), "tomorrow, since 09:30 passed");
        let next = next_daily(monday_noon, "09:30", &["fri".into()]).unwrap().with_timezone(&Local);
        assert_eq!(next.weekday(), chrono::Weekday::Fri);
        assert_eq!(
            parse_time("2026-11-02 08:15").map(|t| t.with_timezone(&Local).format("%H:%M").to_string()),
            Some("08:15".into())
        );
    }

    #[tokio::test]
    async fn conditions_fire_on_change_after_a_first_look() {
        let (dir, store) = store();
        let file = dir.path().join("build.log");
        std::fs::write(&file, "running").unwrap();
        let watch = store
            .add(
                Trigger::FileChanged { path: file.display().to_string() },
                Action::Notify { text: "log changed".into() },
                "user",
                dir.path(),
                false,
            )
            .unwrap();
        let flag = dir.path().join("done");
        let command = format!("test -f {}", flag.display());
        let build = store
            .add(
                Trigger::Command { command, every_minutes: 1, when: CommandWhen::Succeeds },
                Action::Prompt { text: "report the build".into() },
                "Lucia",
                dir.path(),
                false,
            )
            .unwrap();

        let mut t = Utc::now();
        let mut checked = BTreeMap::new();
        assert!(store.due(t, &mut checked).await.is_empty(), "the first look only records the state");
        assert!(store.get(&watch).unwrap().observed.is_some());
        std::fs::write(&file, "running... finished").unwrap();
        std::fs::write(&flag, "").unwrap();
        t += chrono::Duration::seconds(30);
        assert!(store.due(t, &mut checked).await.is_empty(), "not looked at again within the interval");
        t += chrono::Duration::minutes(1);
        let firings = store.due(t, &mut checked).await;
        let mut ids: Vec<&str> = firings.iter().map(|f| f.schedule.id.as_str()).collect();
        ids.sort();
        let mut expected = [watch.as_str(), build.as_str()];
        expected.sort();
        assert_eq!(ids, expected);
        for firing in &firings {
            store.record_fired(firing).unwrap();
        }
        assert!(store.active().is_empty(), "conditions fire once unless they repeat");
    }
    #[tokio::test]
    async fn an_interval_no_date_can_hold_never_comes_due_and_never_panics() {
        let dir = tempfile::tempdir().unwrap();
        let store = ScheduleStore::new(dir.path().join("schedules.jsonl"));
        let notify = |text: &str| Action::Notify { text: text.into() };
        assert!(store.add(Trigger::Every { minutes: u64::MAX }, notify("x"), "Lucia", dir.path(), false).is_err());
        // At another device a condition would be checked here, on the wrong machine; a time is fine.
        let laptop = DeviceFolder { device: "laptop".into(), folder: "/srv/site".into() };
        let changed = Trigger::FileChanged { path: "build.log".into() };
        let refused = store.add_at(changed, notify("x"), "Lucia", dir.path(), Some(&laptop), false).unwrap_err();
        assert!(refused.to_string().contains("not on laptop"), "{refused}");
        let at_laptop = store
            .add_at(Trigger::Every { minutes: 60 }, notify("x"), "Lucia", dir.path(), Some(&laptop), false)
            .unwrap();
        assert_eq!(store.get(&at_laptop).unwrap().remote, Some(laptop));
        // One written before the check existed (or by hand) must not stop the scheduler.
        let old = ScheduleEvent::Added {
            id: "s-old".into(),
            at: Utc::now().to_rfc3339(),
            trigger: Trigger::Every { minutes: u64::MAX },
            action: notify("never"),
            by: "Lucia".into(),
            cwd: dir.path().to_path_buf(),
            remote: None,
            repeat: false,
        };
        store.append(&old).unwrap();
        let soon = store.add(Trigger::Every { minutes: 1 }, notify("soon"), "user", dir.path(), false).unwrap();
        let due = store.due(Utc::now() + chrono::Duration::minutes(2), &mut BTreeMap::new()).await;
        assert_eq!(due.iter().map(|f| f.schedule.id.as_str()).collect::<Vec<_>>(), [soon.as_str()]);
        assert_eq!(after(Utc::now(), u64::MAX), None);
    }
}
