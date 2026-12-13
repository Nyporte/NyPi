//! The notice outbox (principles A3 and B6, decision D57): everything NyPi has to tell the user
//! when nobody is watching is written here before it is sent, in an append-only JSONL file. A
//! notice stays open until a channel accepts it or a front end shows it, so a failed send, a
//! missing channel, or a process that exits early cannot lose it: the supervisor sends it again,
//! and the next front end the user opens shows what they missed. Only the harness writes the
//! outbox; the Inspector guard keeps the agent's tools away from it. Notices the user heard of long
//! ago are taken out once they make up most of a large file (`compact`, decision D136).

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Paths;
use crate::inspector::AlertLevel;
use crate::ledger::TaskId;
use crate::schedule::{Action, ScheduleStore};

/// Sends tried before a notice is left for the next front end to show.
pub const MAX_ATTEMPTS: u32 = 8;
/// The first retry waits this long; each later one twice as long, up to `RETRY_CAP_SECONDS`.
const RETRY_BASE_SECONDS: i64 = 60;
const RETRY_CAP_SECONDS: i64 = 3600;
/// A notice older than this is no longer pushed; it is still shown when a front end opens.
const RETRY_DAYS: i64 = 3;
/// Failure texts are kept this long; they may quote a server's reply.
const FAILURE_CHARS: usize = 200;
/// An outbox smaller than this is never rewritten.
const COMPACT_ABOVE_BYTES: u64 = 1024 * 1024;
/// A notice the user heard of is kept this long after the last thing that happened to it, for
/// `nypi notices --all` and the board's Outbox to show.
const KEEP_DAYS: i64 = 180;

/// The channel ID in durable deliveries, including records written before fallback-only routing.
pub const WECHAT: &str = "wechat";

/// One WeChat delivery: ClawBot accepts first, or one configured fallback accepts in its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PushReceipt {
    Pending,
    Accepted,
    Removed,
}

/// One outbox line. A notice's state is the fold of its events in file order.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum OutboxEvent {
    Queued {
        notice: String,
        at: String,
        level: AlertLevel,
        /// Which part of NyPi raised it: `watchdog`, `scheduler`, `run`, `dmn`, `supervisor`.
        source: String,
        text: String,
        task: Option<TaskId>,
    },
    /// One round of sending: the channels that accepted it and the ones that failed.
    Attempt {
        notice: String,
        at: String,
        delivered: Vec<String>,
        failed: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wechat_push: Option<PushReceipt>,
    },
    /// A front end showed it to the user.
    Seen { notice: String, at: String, by: String },
}

impl OutboxEvent {
    /// Each event refers to the id assigned when the notice was queued.
    fn notice_id(&self) -> &str {
        match self {
            Self::Queued { notice, .. } | Self::Attempt { notice, .. } | Self::Seen { notice, .. } => notice,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Notice {
    pub id: String,
    pub at: String,
    pub level: AlertLevel,
    pub source: String,
    pub text: String,
    pub task: Option<TaskId>,
    /// The primary or fallback receipt, independent of an unrelated delivery such as desktop.
    pub wechat_push: Option<PushReceipt>,
    /// Channels that accepted it.
    pub delivered: Vec<String>,
    /// What went wrong in the latest round of sending.
    pub failed: Vec<String>,
    pub attempts: u32,
    pub last_attempt: Option<String>,
    /// The front end that showed it, if one did.
    pub seen_by: Option<String>,
}

impl Notice {
    /// A notice is open while unheard or while its configured WeChat delivery is owed.
    pub fn is_open(&self) -> bool {
        self.wechat_push == Some(PushReceipt::Pending) || (self.delivered.is_empty() && self.seen_by.is_none())
    }

    /// Open, and time to send it again.
    pub fn retry_due(&self, now: DateTime<Utc>) -> bool {
        let usual_limit = self.attempts >= MAX_ATTEMPTS || age_seconds(&self.at, now) > RETRY_DAYS * 86_400;
        if !self.is_open() || (usual_limit && self.wechat_push != Some(PushReceipt::Pending)) {
            return false;
        }
        match &self.last_attempt {
            None => true,
            Some(at) => {
                let wait = (RETRY_BASE_SECONDS << (self.attempts.saturating_sub(1)).min(10)).min(RETRY_CAP_SECONDS);
                age_seconds(at, now) >= wait
            }
        }
    }

    /// How the user came to know, in a few words.
    pub fn state(&self) -> String {
        if self.wechat_push == Some(PushReceipt::Pending) {
            return "WeChat push awaiting acceptance".into();
        }
        match (&self.seen_by, self.delivered.is_empty()) {
            (_, false) => format!("sent ({})", self.delivered.join(", ")),
            (Some(by), true) => format!("shown in {by}"),
            (None, true) if self.attempts == 0 => "not sent yet".into(),
            (None, true) => format!("NOT DELIVERED after {} attempt(s)", self.attempts),
        }
    }
}

fn age_seconds(at: &str, now: DateTime<Utc>) -> i64 {
    DateTime::parse_from_rfc3339(at).map(|t| (now - t.with_timezone(&Utc)).num_seconds()).unwrap_or(0)
}

pub struct Outbox {
    path: PathBuf,
    /// Every notice as the log's events leave it, kept in step with the file (jsonl.rs).
    notices: crate::jsonl::Folded<Notices>,
}

/// Every notice, oldest first, as the outbox's events leave them.
#[derive(Default)]
struct Notices {
    list: Vec<Notice>,
    /// Attempts and seen events refer to the most recently queued occurrence of an id.
    latest: HashMap<String, usize>,
    /// When the last thing happened to each, in step with `list`.
    touched: Vec<String>,
}

impl crate::jsonl::LogFold for Notices {
    fn apply(&mut self, line: &str, _: u64) {
        take_in(self, line);
    }
}

impl Notices {
    /// Historical id collisions resolve to the last queued notice, just like the event fold.
    fn get(&self, id: &str) -> Option<&Notice> {
        self.latest.get(id).map(|&index| &self.list[index])
    }

    /// The ids `compact` may take out: heard of, and nothing happened to them for `KEEP_DAYS`. An
    /// id two notices happen to share goes only when both may.
    fn long_heard(&self, now: DateTime<Utc>) -> HashSet<String> {
        let goes = |notice: &Notice, touched: &str| !notice.is_open() && age_seconds(touched, now) > KEEP_DAYS * 86_400;
        let (go, stay): (Vec<_>, Vec<_>) =
            self.list.iter().zip(&self.touched).partition(|(notice, touched)| goes(notice, touched));
        let mut ids: HashSet<String> = go.into_iter().map(|(notice, _)| notice.id.clone()).collect();
        for (notice, _) in stay {
            ids.remove(&notice.id);
        }
        ids
    }
}

/// An outbox just rewritten (`Outbox::compact`). Another process appends by opening the file by its
/// name, with no lock shared with this one, so one that had it open at the rename writes its line
/// into the file that was replaced. That file is kept open here, and what arrives in it is put into
/// the new one: by `catch_up`, and once more when this is dropped. Keep it for a moment first.
pub struct Compacted {
    path: PathBuf,
    replaced: std::fs::File,
    /// What of the replaced file the new one accounts for.
    taken_to: u64,
    /// How many notices were taken out.
    pub dropped: usize,
    /// No other process rewrites the outbox until this one is done with it.
    _round: nypi_vault::round_lock::RoundLock,
}

impl Compacted {
    /// Put what was appended to the replaced file since into the outbox. Returns how many lines.
    pub fn catch_up(&mut self) -> std::io::Result<usize> {
        let mut late = Vec::new();
        self.replaced.seek(SeekFrom::Start(self.taken_to))?;
        self.replaced.read_to_end(&mut late)?;
        // A line still being written waits for the next look.
        let whole = late.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
        let events: Vec<serde_json::Value> =
            late[..whole].split(|byte| *byte == b'\n').filter_map(|line| serde_json::from_slice(line).ok()).collect();
        crate::jsonl::append_all(&self.path, &events)?;
        self.taken_to += whole as u64;
        Ok(events.len())
    }
}

impl Drop for Compacted {
    fn drop(&mut self) {
        let _ = self.catch_up();
    }
}

/// The outbox and its compactor use the same receiver identity for a firing.
fn scheduled_notice_id(schedule: &str, occurrence: u64) -> String {
    format!("n-{schedule}-{occurrence}")
}

impl Outbox {
    pub fn new(path: PathBuf) -> Self {
        let notices = crate::jsonl::Folded::shared(&path);
        Outbox { path, notices }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn append(&self, event: &OutboxEvent) -> std::io::Result<()> {
        crate::jsonl::append(&self.path, event)
    }

    /// Record a notice before anything tries to send it. Returns its id.
    pub fn queue(&self, level: AlertLevel, source: &str, text: &str, task: Option<&TaskId>) -> std::io::Result<String> {
        let id = uuid::Uuid::now_v7().simple().to_string();
        let id = format!("n-{}", &id[id.len() - 12..]);
        self.append(&OutboxEvent::Queued {
            notice: id.clone(),
            at: crate::ledger::now(),
            level,
            source: source.to_string(),
            text: text.to_string(),
            task: task.cloned(),
        })?;
        Ok(id)
    }

    /// Admit a scheduler occurrence by its stable id. A restart between the outbox write and
    /// the schedule acknowledgement finds the same notice, including any delivery attempts.
    pub fn queue_scheduled(&self, schedule: &str, occurrence: u64, text: &str) -> std::io::Result<Option<String>> {
        let id = scheduled_notice_id(schedule, occurrence);
        self.notices.append_with(|notices| {
            if let Some(existing) = notices.list.iter().find(|n| n.id == id) {
                return (Vec::new(), existing.retry_due(Utc::now()).then_some(id));
            }
            let event = OutboxEvent::Queued {
                notice: id.clone(),
                at: crate::ledger::now(),
                level: AlertLevel::Notice,
                source: "scheduler".into(),
                text: text.to_owned(),
                task: None,
            };
            (vec![event], Some(id))
        })
    }

    /// Record one round of sending. A round with no channel at all is not an attempt.
    pub fn record_attempt(
        &self,
        notice: &str,
        delivered: Vec<String>,
        failed: Vec<String>,
        wechat_push: Option<PushReceipt>,
    ) -> std::io::Result<()> {
        if delivered.is_empty() && failed.is_empty() && wechat_push.is_none() {
            return Ok(());
        }
        let failed = failed.into_iter().map(|f| f.chars().take(FAILURE_CHARS).collect()).collect();
        self.append(&OutboxEvent::Attempt {
            notice: notice.to_string(),
            at: crate::ledger::now(),
            delivered,
            failed,
            wechat_push,
        })
    }

    pub fn mark_seen(&self, notice: &str, by: &str) -> std::io::Result<()> {
        self.mark_displayed(std::iter::once(notice), by)
    }

    /// Confirm a displayed group against one current journal. Every id must belong to it.
    pub fn mark_displayed<'a>(&self, ids: impl IntoIterator<Item = &'a str>, by: &str) -> std::io::Result<()> {
        let mut ids = ids.into_iter().peekable();
        if ids.peek().is_none() {
            return Ok(());
        }
        let at = crate::ledger::now();
        self.notices.append_with(|notices| {
            let mut unique = HashSet::new();
            let mut entries = Vec::new();
            for id in ids {
                let Some(notice) = notices.get(id) else {
                    // The journal may have been replaced between displaying and acknowledging.
                    return (
                        Vec::new(),
                        Err(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "displayed notice missing from the outbox",
                        )),
                    );
                };
                if notice.seen_by.is_none() && unique.insert(id) {
                    entries.push(OutboxEvent::Seen { notice: id.to_owned(), at: at.clone(), by: by.to_owned() });
                }
            }
            (entries, Ok(()))
        })?
    }

    /// Look at every notice, oldest first, without copying them. Only what was appended to the
    /// log since the last look is read. Unreadable lines (a crash mid-write) are skipped.
    fn read<R>(&self, look: impl FnOnce(&[Notice]) -> R) -> R {
        self.notices.last_good(|notices| look(&notices.list))
    }

    /// The last readable state of one notice.
    pub fn notice(&self, id: &str) -> Option<Notice> {
        self.notices.last_good(|notices| notices.get(id).cloned())
    }

    /// Dispatch needs a fresh receipt. A stale copy could predate another sender's acceptance.
    pub fn due_notice(&self, id: &str, now: DateTime<Utc>) -> std::io::Result<Option<Notice>> {
        self.notices.read(|notices| notices.get(id).filter(|notice| notice.retry_due(now)).cloned())
    }

    /// Every notice, oldest first.
    pub fn load(&self) -> Vec<Notice> {
        self.read(<[Notice]>::to_vec)
    }

    /// All notices for a read that must report a storage failure.
    pub fn try_load(&self) -> std::io::Result<Vec<Notice>> {
        self.notices.read(|notices| notices.list.clone())
    }

    /// Notices the user has not heard, oldest first.
    pub fn open(&self) -> Vec<Notice> {
        self.read(|notices| notices.iter().filter(|notice| notice.is_open()).cloned().collect())
    }

    /// Take out the notices the user heard of long ago, when the file is large and they are at least
    /// half of it, so what a rewrite costs is paid for by as many notices added since the last one.
    /// What is kept stays line for line: every open notice, however old, every recent one, and
    /// lines this version cannot read. The new file is written whole and renamed under the log's
    /// write lock, so a crash leaves one or the other; the home's round lock keeps other processes from rewriting
    /// it at once. A schedule still owed its acknowledgement keeps its outbox receipt. None when there was nothing to do, or another process is at it.
    pub fn compact(&self, now: DateTime<Utc>, paths: &Paths) -> std::io::Result<Option<Compacted>> {
        self.compact_above(COMPACT_ABOVE_BYTES, now, paths)
    }

    fn compact_above(&self, bytes: u64, now: DateTime<Utc>, paths: &Paths) -> std::io::Result<Option<Compacted>> {
        // One look at its size is all a small outbox costs.
        if std::fs::metadata(&self.path).map_or(0, |meta| meta.len()) <= bytes {
            return Ok(None);
        }
        // A long shutdown can outlast notice retention between the two receivers' writes.
        // Only consider the schedule log once there are receipts old enough to compact.
        let worth_it = |count: usize, total: usize| count > 0 && count * 2 >= total;
        if !self.notices.read(|notices| worth_it(notices.long_heard(now).len(), notices.list.len()))? {
            return Ok(None);
        }
        let Some(round) = nypi_vault::round_lock::RoundLock::try_take(&paths.home.join("run/outbox.lock")) else {
            return Ok(None);
        };
        // A failed schedule read cannot establish that an old receipt is safe to erase.
        let mut protected = HashSet::new();
        for schedule in ScheduleStore::new(paths.schedules()).try_load_all()? {
            if matches!(schedule.action, Action::Notify { .. }) {
                protected.extend(schedule.outstanding.keys().map(|n| scheduled_notice_id(&schedule.id, *n)));
            }
        }
        let rewritten = nypi_vault::atomic::update(&self.path, true, |before| {
            // Opened before it is replaced: its late lines are read from this handle.
            let replaced = std::fs::File::open(&self.path)?;
            let before = before.unwrap_or_default();
            let whole = before.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
            let lines = || before[..whole].split_inclusive(|byte| *byte == b'\n');
            // Judged again from what is in the file now: another process may have rewritten it.
            let mut notices = Notices::default();
            lines().for_each(|line| take_in(&mut notices, &String::from_utf8_lossy(line)));
            let mut goes = notices.long_heard(now);
            goes.retain(|id| !protected.contains(id));
            if !worth_it(goes.len(), notices.list.len()) {
                return Ok((None, None));
            }
            let kept = lines().filter(|line| {
                serde_json::from_slice::<OutboxEvent>(line).map_or(true, |event| !goes.contains(event.notice_id()))
            });
            Ok((Some(kept.flatten().copied().collect()), Some((replaced, whole as u64, goes.len()))))
        })?;
        let Some((replaced, taken_to, dropped)) = rewritten else { return Ok(None) };
        let mut compacted = Compacted { path: self.path.clone(), replaced, taken_to, dropped, _round: round };
        compacted.catch_up()?;
        Ok(Some(compacted))
    }
}

/// Take one line of the log into the fold.
fn take_in(notices: &mut Notices, line: &str) {
    let Ok(event) = serde_json::from_str::<OutboxEvent>(line) else { return };
    let index = notices.latest.get(event.notice_id()).copied();
    match event {
        OutboxEvent::Queued { notice, at, level, source, text, task } => {
            notices.latest.insert(notice.clone(), notices.list.len());
            notices.touched.push(at.clone());
            notices.list.push(Notice {
                id: notice,
                at,
                level,
                source,
                text,
                task,
                wechat_push: None,
                delivered: Vec::new(),
                failed: Vec::new(),
                attempts: 0,
                last_attempt: None,
                seen_by: None,
            })
        }
        OutboxEvent::Attempt { at, delivered, failed, wechat_push, .. } => {
            if let Some(index) = index {
                notices.touched[index] = at.clone();
                let found = &mut notices.list[index];
                // A late failed concurrent attempt cannot undo an acceptance already on disk.
                if delivered.iter().any(|name| name == WECHAT) {
                    // Older entries could mark an accepted ClawBot delivery as still owing a webhook.
                    found.wechat_push = Some(PushReceipt::Accepted);
                } else if found.wechat_push != Some(PushReceipt::Accepted) && wechat_push.is_some() {
                    found.wechat_push = wechat_push;
                }
                found.attempts = found.attempts.saturating_add(1);
                found.last_attempt = Some(at);
                for channel in delivered {
                    if !found.delivered.contains(&channel) {
                        found.delivered.push(channel);
                    }
                }
                found.failed = failed;
            }
        }
        OutboxEvent::Seen { by, at, .. } => {
            if let Some(index) = index {
                notices.touched[index] = at;
                notices.list[index].seen_by.get_or_insert(by);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outbox() -> (tempfile::TempDir, Outbox) {
        let dir = tempfile::tempdir().unwrap();
        let outbox = Outbox::new(dir.path().join("outbox").join("notices.jsonl"));
        (dir, outbox)
    }

    /// A different receipt and a restart do not cancel the independent WeChat webhook obligation.
    /// A receipt from the earlier independent webhook policy must not duplicate a primary send
    /// when this version restarts and folds the log.
    #[test]
    fn a_prior_clawbot_acceptance_closes_an_old_pending_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("outbox.jsonl");
        let outbox = Outbox::new(path.clone());
        let id = outbox.queue(AlertLevel::Notice, "wechat", "ready", None).unwrap();
        outbox.record_attempt(&id, vec![WECHAT.into()], vec![], Some(PushReceipt::Pending)).unwrap();
        let recovered = Outbox::new(path);
        assert_eq!(recovered.notice(&id).unwrap().wechat_push, Some(PushReceipt::Accepted));
        assert!(recovered.open().is_empty());
    }

    #[test]
    fn wechat_push_stays_owed_until_a_provider_accepts_or_the_user_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("outbox.jsonl");
        let outbox = Outbox::new(path.clone());
        let id = outbox.queue(AlertLevel::Warning, "test", "notice", None).unwrap();
        outbox
            .record_attempt(&id, vec!["desktop".into()], vec!["webhook failed".into()], Some(PushReceipt::Pending))
            .unwrap();
        outbox.mark_seen(&id, "terminal").unwrap();
        drop(outbox);
        let outbox = Outbox::new(path);
        assert!(outbox.open()[0].retry_due(Utc::now() + chrono::Duration::days(5)));
        outbox.record_attempt(&id, vec!["WeCom".into()], vec![], Some(PushReceipt::Accepted)).unwrap();
        outbox.record_attempt(&id, vec![], vec!["late failure".into()], Some(PushReceipt::Pending)).unwrap();
        assert!(outbox.open().is_empty());
        let removed = outbox.queue(AlertLevel::Notice, "test", "also seen", None).unwrap();
        outbox.record_attempt(&removed, vec!["telegram".into()], vec![], Some(PushReceipt::Pending)).unwrap();
        outbox.record_attempt(&removed, vec![], vec![], Some(PushReceipt::Removed)).unwrap();
        assert!(outbox.open().is_empty());
    }

    #[test]
    fn a_notice_is_open_until_a_channel_takes_it_or_a_front_end_shows_it() {
        let (_dir, outbox) = outbox();
        let task = TaskId("t-1".into());
        let failed = outbox.queue(AlertLevel::Error, "watchdog", "Failed: task t-1 died", Some(&task)).unwrap();
        let sent = outbox.queue(AlertLevel::Notice, "scheduler", "⏰ stretch", None).unwrap();
        let shown = outbox.queue(AlertLevel::Warning, "run", "Blocked: need a token", None).unwrap();
        assert_eq!(outbox.open().len(), 3, "queued is not delivered");

        outbox.record_attempt(&failed, vec![], vec!["webhook to example.com (Slack): HTTP 500".into()], None).unwrap();
        outbox
            .record_attempt(&sent, vec!["desktop notification".into()], vec!["webhook: timed out".into()], None)
            .unwrap();
        outbox.mark_seen(&shown, "terminal").unwrap();

        let open = outbox.open();
        assert_eq!(open.len(), 1, "one channel taking it is enough; so is a front end showing it");
        assert_eq!((open[0].id.as_str(), open[0].attempts), (failed.as_str(), 1));
        assert_eq!(open[0].task, Some(task));
        assert!(open[0].state().contains("NOT DELIVERED"), "{}", open[0].state());
        let all = outbox.load();
        assert_eq!(all[1].state(), "sent (desktop notification)");
        assert_eq!(all[2].state(), "shown in terminal");
    }

    #[test]
    fn having_no_channel_is_not_an_attempt_and_retries_back_off_then_stop() {
        let (_dir, outbox) = outbox();
        let id = outbox.queue(AlertLevel::Warning, "watchdog", "stalled", None).unwrap();
        outbox.record_attempt(&id, vec![], vec![], None).unwrap();
        let now = Utc::now();
        let notice = outbox.open().remove(0);
        assert_eq!(notice.attempts, 0);
        assert!(notice.retry_due(now), "never tried: due at once");

        outbox.record_attempt(&id, vec![], vec!["webhook: HTTP 503".into()], None).unwrap();
        let notice = outbox.open().remove(0);
        assert!(!notice.retry_due(now + chrono::Duration::seconds(30)), "the first retry waits a minute");
        assert!(notice.retry_due(now + chrono::Duration::seconds(61)));

        for _ in 1..MAX_ATTEMPTS {
            outbox.record_attempt(&id, vec![], vec!["webhook: HTTP 503".into()], None).unwrap();
        }
        let notice = outbox.open().remove(0);
        assert!(!notice.retry_due(now + chrono::Duration::days(1)), "sending stops after the limit");
        assert!(notice.is_open(), "but it stays open for the next front end to show");
    }

    /// Receipts for another journal cannot partially acknowledge a group, and two terminals
    /// confirming the same notice leave its original receipt intact.
    #[test]
    fn displayed_receipts_require_every_offered_id_and_commit_only_once() {
        let (_home, outbox) = outbox();
        let id = outbox.queue(AlertLevel::Notice, "fixture", "Reminder", None).unwrap();
        assert!(outbox.mark_displayed([id.as_str(), "missing"], "terminal").is_err());
        assert!(outbox.notice(&id).unwrap().seen_by.is_none());
        outbox.mark_displayed([id.as_str(), id.as_str()], "first").unwrap();
        let lines = std::fs::read_to_string(outbox.path()).unwrap();
        assert_eq!(lines.lines().count(), 2);
        outbox.mark_seen(&id, "second").unwrap();
        assert_eq!(std::fs::read_to_string(outbox.path()).unwrap(), lines);
        assert_eq!(outbox.notice(&id).unwrap().seen_by.as_deref(), Some("first"));
    }

    /// A queued line, and one that says a channel took it, as of `days` ago.
    fn lines(id: &str, days: i64, heard: bool) -> String {
        let at = (Utc::now() - chrono::Duration::days(days)).to_rfc3339();
        let notice = id.to_string();
        let queued = OutboxEvent::Queued {
            notice: notice.clone(),
            at: at.clone(),
            level: AlertLevel::Notice,
            source: "run".into(),
            text: format!("报告 {id}"),
            task: None,
        };
        let sent =
            OutboxEvent::Attempt { notice, at, delivered: vec!["desktop".into()], failed: vec![], wechat_push: None };
        let mut text = serde_json::to_string(&queued).unwrap() + "\n";
        if heard {
            text += &(serde_json::to_string(&sent).unwrap() + "\n");
        }
        text
    }

    fn ids(outbox: &Outbox) -> Vec<String> {
        outbox.load().into_iter().map(|notice| notice.id).collect()
    }

    /// Decision D136: what the user heard of long ago goes; an open notice, a recent one, one shown
    /// to them only lately, and a line of another version stay as they were.
    #[test]
    fn compaction_takes_out_only_what_was_heard_of_long_ago() {
        let (dir, outbox) = outbox();
        let paths = Paths { home: dir.path().into() };
        let old: String = (0..6).map(|n| lines(&format!("n-old{n}"), 200 + n, true)).collect();
        let kept = lines("n-open", 400, false) + "{\"event\":\"later\",\"x\":1}\n" + &lines("n-new", 3, true);
        std::fs::create_dir_all(outbox.path().parent().unwrap()).unwrap();
        std::fs::write(outbox.path(), format!("{old}{kept}{}", lines("n-late", 300, false))).unwrap();
        outbox.mark_seen("n-late", "terminal").unwrap();
        let late_seen = outbox.load().pop().unwrap();

        assert!(outbox.compact(Utc::now(), &paths).unwrap().is_none(), "a small outbox is left alone");
        assert!(outbox.compact_above(0, Utc::now() - chrono::Duration::days(100), &paths).unwrap().is_none());
        assert_eq!(ids(&outbox).len(), 9);

        let compacted = outbox.compact_above(0, Utc::now(), &paths).unwrap().expect("most of it is old");
        assert_eq!(compacted.dropped, 6);
        assert!(outbox.compact_above(0, Utc::now(), &paths).unwrap().is_none(), "nothing more to take out");
        drop(compacted);
        assert_eq!(ids(&outbox), ["n-open", "n-new", "n-late"]);
        assert_eq!(outbox.open()[0].id, "n-open");
        assert_eq!(outbox.load()[2].seen_by, late_seen.seen_by);
        assert!(std::fs::read_to_string(outbox.path()).unwrap().starts_with(&kept), "kept line for line");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(outbox.path()).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(outbox.path().parent().unwrap()).unwrap().count(), 1, "no draft is left");
        // Ids stay distinct, and the outbox goes on as before.
        let added = outbox.queue(AlertLevel::Notice, "run", "after", None).unwrap();
        assert_eq!(ids(&outbox), ["n-open", "n-new", "n-late", added.as_str()]);
    }

    /// A hub that was away past retention can still recognise the receipt written just before
    /// it stopped. Only after acknowledgement may the heard notice be compacted.
    #[tokio::test]
    async fn compaction_keeps_an_unacknowledged_schedule_receipt() {
        use crate::schedule::Trigger;
        let (dir, outbox) = outbox();
        let paths = Paths { home: dir.path().into() };
        let store = ScheduleStore::new(paths.schedules());
        let schedule = store
            .add(
                Trigger::At { at: "2000-01-01T00:00:00Z".into() },
                Action::Notify { text: "Reminder".into() },
                "user",
                dir.path(),
                false,
            )
            .unwrap();
        let due = store.due(Utc::now(), &mut Default::default()).await.pop().unwrap();
        let number = store.record_fired(&due).unwrap().unwrap();
        let notice = outbox.queue_scheduled(&schedule, number, "Reminder").unwrap().unwrap();
        outbox.mark_seen(&notice, "terminal").unwrap();
        let later = Utc::now() + chrono::Duration::days(KEEP_DAYS + 1);
        assert!(outbox.compact_above(0, later, &paths).unwrap().is_none());
        store.accept(&schedule, number).unwrap();
        assert!(outbox.compact_above(0, later, &paths).unwrap().is_some());
        assert!(outbox.load().is_empty());
    }

    /// Compaction can discard a receipt only after it can read outstanding schedule firings.
    #[test]
    fn unreadable_schedule_state_preserves_old_receipts_for_retry() {
        let (dir, outbox) = outbox();
        let paths = Paths { home: dir.path().into() };
        let journal = lines("n-schedule-1", 300, true);
        std::fs::create_dir_all(outbox.path().parent().unwrap()).unwrap();
        std::fs::write(outbox.path(), &journal).unwrap();
        // A non-file reproduces a storage failure even when tests can read mode-000 files.
        std::fs::create_dir_all(paths.schedules()).unwrap();
        assert!(outbox.compact_above(0, Utc::now(), &paths).is_err());
        assert_eq!(std::fs::read_to_string(outbox.path()).unwrap(), journal);
        std::fs::remove_dir(paths.schedules()).unwrap();
        assert!(outbox.compact_above(0, Utc::now(), &paths).unwrap().is_some());
    }

    /// Another process that had the file open when it was replaced loses nothing.
    #[test]
    fn a_line_written_to_the_replaced_file_reaches_the_new_one() {
        use std::io::Write;
        let (dir, outbox) = outbox();
        let paths = Paths { home: dir.path().into() };
        std::fs::create_dir_all(outbox.path().parent().unwrap()).unwrap();
        std::fs::write(outbox.path(), lines("n-old", 300, true)).unwrap();
        let mut theirs = std::fs::OpenOptions::new().append(true).open(outbox.path()).unwrap();

        let mut compacted = outbox.compact_above(0, Utc::now(), &paths).unwrap().unwrap();
        assert!(ids(&outbox).is_empty());
        theirs.write_all(lines("n-first", 0, false).as_bytes()).unwrap();
        assert_eq!(compacted.catch_up().unwrap(), 1);
        assert_eq!(compacted.catch_up().unwrap(), 0, "each line once");
        let half = lines("n-second", 0, false);
        theirs.write_all(&half.as_bytes()[..20]).unwrap();
        assert_eq!(compacted.catch_up().unwrap(), 0, "half a line waits");
        theirs.write_all(&half.as_bytes()[20..]).unwrap();
        drop(compacted);
        assert_eq!(ids(&outbox), ["n-first", "n-second"]);
        assert_eq!(outbox.open().len(), 2);
    }

    /// Notices queued from other threads while the outbox is rewritten are all there after it.
    #[test]
    fn notices_queued_while_it_is_rewritten_are_kept() {
        let (dir, outbox) = outbox();
        let paths = Paths { home: dir.path().into() };
        std::fs::create_dir_all(outbox.path().parent().unwrap()).unwrap();
        let old: String = (0..200).map(|n| lines(&format!("n-old{n}"), 300, true)).collect();
        std::fs::write(outbox.path(), old).unwrap();
        let path = outbox.path().to_path_buf();
        let queued = std::thread::spawn(move || {
            let outbox = Outbox::new(path);
            (0..40).map(|_| outbox.queue(AlertLevel::Notice, "run", "x", None).unwrap()).collect::<Vec<_>>()
        });
        let compacted = outbox.compact_above(0, Utc::now(), &paths).unwrap();
        let queued = queued.join().unwrap();
        assert_eq!(compacted.expect("most of it is old").dropped, 200);
        assert_eq!(ids(&outbox), queued);
    }

    #[test]
    fn a_torn_line_costs_only_itself() {
        let (_dir, outbox) = outbox();
        let first = outbox.queue(AlertLevel::Notice, "run", "完成：报告已生成", None).unwrap();
        // A crash mid-write, cut inside a multibyte character.
        let mut bytes = std::fs::read(outbox.path()).unwrap();
        bytes.extend_from_slice(b"{\"event\":\"queued\",\"notice\":\"n-x\",\"text\":\"\xe6\x8a");
        std::fs::write(outbox.path(), bytes).unwrap();
        let second = outbox.queue(AlertLevel::Notice, "run", "after the crash", None).unwrap();
        let ids: Vec<String> = outbox.load().into_iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![first, second]);
    }
}
