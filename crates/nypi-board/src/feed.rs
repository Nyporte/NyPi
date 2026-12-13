//! The traces that changed, for the live streams that follow them (`traces=1`, decision D122).
//! A page reads the list of traces once (`/api/traces`) and is told afterwards only which of them
//! changed, each whole, instead of reading the whole list again whenever any plane moved. The
//! board reads for every page at once, and only what moved (decision D127): when a plane says it
//! wrote a record (`Change::Committed`), the traces its ids (the turn, the activation, the tasks)
//! are in, and when chat's turn for the user begins, moves, or ends, the trace in flight. The whole
//! window is read only when a page first follows, when the feed fell behind, and when its look
//! finds the planes' logs changed (what was written with no word to this board). It compares what
//! it read with what it read before and sends the difference, as one frame every page that
//! follows shares (`frame::Shared`), scrubbed once for all of them with the secrets as they are
//! when it is sent. It hears only the hub's control channel: what flights write never makes it fall
//! behind. Nothing is read while no page follows.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use nypi_board_proto::{LiveEvent, TraceSummary};
use nypi_core::config::Paths;
use tokio::sync::{Notify, broadcast};

use super::frame::Shared;
use super::hub::Change;
use super::{Board, Stamp};

/// How long changes gather before the traces are read: a model call writes its activation's step,
/// the ledger, and a decision within moments of each other.
const SETTLE: Duration = Duration::from_millis(250);
/// The window the feed reads, the Traces page's own: a trace's summary reads the same in the
/// feed and in the list the page began with.
const HOURS: u32 = 168;

/// Traces that changed, and those gone though not old.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TraceUpdate {
    pub traces: Vec<TraceSummary>,
    pub removed: Vec<String>,
}

pub struct TraceFeed {
    /// Each a `LiveEvent::Traces`, shared by every page that follows.
    updates: broadcast::Sender<Arc<Shared>>,
    followers: AtomicUsize,
    /// A first page began to follow: read now, since nothing was read while none did.
    woken: Notify,
    /// Times the traces were read.
    reads: AtomicU64,
    /// Times the whole window was read, for the tests that count them.
    #[cfg(test)]
    whole_reads: AtomicU64,
}

impl TraceFeed {
    pub fn new() -> TraceFeed {
        TraceFeed {
            updates: broadcast::channel(64).0,
            followers: AtomicUsize::new(0),
            woken: Notify::new(),
            reads: AtomicU64::new(0),
            #[cfg(test)]
            whole_reads: AtomicU64::new(0),
        }
    }

    /// Follow the traces that change, until the guard is dropped.
    pub fn follow(&self) -> (broadcast::Receiver<Arc<Shared>>, Following<'_>) {
        let updates = self.updates.subscribe();
        if self.followers.fetch_add(1, Ordering::SeqCst) == 0 {
            self.woken.notify_one();
        }
        (updates, Following { feed: self })
    }

    fn followed(&self) -> bool {
        self.followers.load(Ordering::SeqCst) > 0
    }

    /// Times the traces were read so far.
    #[cfg(test)]
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }

    /// Times the whole window was read so far.
    #[cfg(test)]
    pub fn whole_reads(&self) -> u64 {
        self.whole_reads.load(Ordering::SeqCst)
    }
}

/// A page following the traces: counted while it lives.
pub struct Following<'a> {
    feed: &'a TraceFeed,
}

impl Drop for Following<'_> {
    fn drop(&mut self) {
        self.feed.followers.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a change says may have moved: the traces of these ids, the turn in flight, or nothing.
fn moved(feed: &TraceFeed, change: &Change, ids: &mut HashSet<String>) -> bool {
    if !feed.followed() {
        return false;
    }
    match change {
        Change::Committed { ids: named, .. } => {
            ids.extend(named.iter().cloned());
            !named.is_empty()
        }
        // Chat's turn for the user is a trace of its own while in flight (`traces::live_traces`).
        Change::ChatMoved => true,
        Change::Now | Change::Stored | Change::Story { .. } => false,
    }
}

/// What the traces are read from, as stamps: the planes' logs, and the newest audit file, which
/// every model call and tool call of any plane grows.
fn stamps(paths: &Paths) -> Vec<Stamp> {
    let mut files = vec![
        paths.chat_turns(),
        paths.activations_index(),
        paths.principal_status(),
        paths.decisions(),
        paths.ledger(),
    ];
    files.extend(nypi_core::audit_log::audit_files(&paths.audit(), 1).unwrap_or_default());
    super::stamps(&files)
}

/// What changed between the traces read before (`known`) and now (`fresh`), and `fresh` kept as
/// known. A trace no longer read is `removed` only when it ended after `cutoff`: one that only
/// grew old is still what the page shows for its turn.
fn diff(known: &mut HashMap<String, TraceSummary>, fresh: Vec<TraceSummary>, cutoff: i64) -> TraceUpdate {
    let mut update = TraceUpdate::default();
    let mut next = HashMap::with_capacity(fresh.len());
    for summary in fresh {
        if known.get(&summary.id) != Some(&summary) {
            update.traces.push(summary.clone());
        }
        next.insert(summary.id.clone(), summary);
    }
    for (id, summary) in known.iter() {
        let end = super::traces::ms_of(&summary.started_at).unwrap_or(0) + summary.duration_ms as i64;
        if !next.contains_key(id) && end >= cutoff {
            update.removed.push(id.clone());
        }
    }
    update.removed.sort();
    *known = next;
    update
}

/// Keep the feed for as long as the board runs.
pub async fn follow(board: Arc<Board>) {
    let mut changes = board.hub.subscribe();
    let mut look = tokio::time::interval(board.look);
    // None until the first read: that one only sets what is known.
    let mut known: Option<HashMap<String, TraceSummary>> = None;
    let mut seen: Vec<Stamp> = Vec::new();
    // What to read: everything, or only the traces of these ids and the turn in flight.
    let mut whole = true;
    let mut ids: HashSet<String> = HashSet::new();
    let mut flying = false;
    // The traces only a flight made (chat's turn for the user) at the last read: one that went
    // without its turn being written (a turn cut off before its record) is gone from the page too.
    let mut shown_live: HashSet<String> = HashSet::new();
    loop {
        tokio::select! {
            change = changes.recv() => match change {
                Ok(change) if board.feed.followed() => flying |= moved(&board.feed,&change, &mut ids),
                Ok(_) => whole = true,
                Err(broadcast::error::RecvError::Lagged(_)) => whole = true,
                Err(broadcast::error::RecvError::Closed) => return,
            },
            _ = look.tick() => {
                if board.feed.followed() {
                    let paths = board.paths.clone();
                    let now = tokio::task::spawn_blocking(move || stamps(&paths)).await.unwrap_or_default();
                    whole |= now != seen;
                }
            }
            _ = board.feed.woken.notified() => whole = true,
        }
        let due = whole || flying || !ids.is_empty();
        if !board.feed.followed() {
            // A single baseline replaces every hint missed while idle, even after days offline.
            known = None;
            shown_live = HashSet::new();
            ids = HashSet::new();
            whole = true;
            flying = false;
            continue;
        }
        if !due {
            continue;
        }
        tokio::time::sleep(SETTLE).await;
        // What came while it settled is in this read: the turn in flight is always read again.
        loop {
            match changes.try_recv() {
                Ok(change) => {
                    moved(&board.feed, &change, &mut ids);
                }
                // Hints went by unread: only the whole window says what they named.
                Err(broadcast::error::TryRecvError::Lagged(_)) => whole = true,
                Err(_) => break,
            }
        }
        if !board.feed.followed() {
            continue;
        }
        let live = super::web::flights(&board);
        let live_now = super::traces::live_trace_ids(&live);
        // A trace in flight that is no longer: read by its id, which is its turn's once written.
        let vanished: HashSet<String> = shown_live.difference(&live_now).cloned().collect();
        shown_live = live_now;
        let reader = board.clone();
        let ask = match whole || known.is_none() {
            true => None,
            false => Some(std::mem::take(&mut ids).into_iter().chain(vanished.iter().cloned()).collect()),
        };
        let read_whole = ask.is_none();
        (whole, flying) = (false, false);
        ids.clear();
        let read = tokio::task::spawn_blocking(move || {
            let (paths, reads) = (&reader.paths, &reader.reads);
            let seen = stamps(paths);
            let fresh = match ask {
                None => {
                    let ask = super::traces::TraceQuery { hours: HOURS, limit: usize::MAX, ..Default::default() };
                    super::traces::list(reads, paths, &ask, &live)?.traces
                }
                Some(ids) => super::traces::summaries_of(reads, paths, HOURS, &ids, &live)?,
            };
            Ok::<_, std::io::Error>((seen, fresh))
        })
        .await;
        let Ok(Ok((stamped, fresh))) = read else {
            whole = true;
            continue;
        };
        board.feed.reads.fetch_add(1, Ordering::SeqCst);
        if read_whole {
            #[cfg(test)]
            board.feed.whole_reads.fetch_add(1, Ordering::SeqCst);
            seen = stamped;
        }
        let cutoff = chrono::Utc::now().timestamp_millis() - i64::from(HOURS) * 3_600_000;
        let update = match known.as_mut() {
            // Publish the baseline as well: the initial HTTP list may predate this subscription.
            None => {
                let mut first = HashMap::new();
                let update = diff(&mut first, fresh, cutoff);
                known = Some(first);
                update
            }
            Some(known) if read_whole => diff(known, fresh, cutoff),
            Some(known) => changed(known, fresh, &vanished),
        };
        if !update.traces.is_empty() || !update.removed.is_empty() {
            let TraceUpdate { traces, removed } = update;
            let _ = board.feed.updates.send(Shared::new(LiveEvent::Traces { traces, removed, resync: false }));
        }
    }
}

/// What changed among the traces read again (`fresh`, a few) against those known, which keep the
/// rest as they were. `vanished` are traces only a flight made that is gone: one of them the read
/// did not find as a record is removed, or the page would show it running for good.
fn changed(
    known: &mut HashMap<String, TraceSummary>,
    fresh: Vec<TraceSummary>,
    vanished: &HashSet<String>,
) -> TraceUpdate {
    let mut update = TraceUpdate::default();
    let read: HashSet<String> = fresh.iter().map(|summary| summary.id.clone()).collect();
    for summary in fresh {
        if known.get(&summary.id) != Some(&summary) {
            known.insert(summary.id.clone(), summary.clone());
            update.traces.push(summary);
        }
    }
    for id in vanished {
        if !read.contains(id) && known.remove(id).is_some() {
            update.removed.push(id.clone());
        }
    }
    update.removed.sort();
    update
}

#[cfg(test)]
mod tests {
    use nypi_board_proto::TraceStatus;

    use super::*;

    /// Disconnected subscribers incur no allocation proportional to daemon uptime.
    #[test]
    fn idle_hints_do_not_collect_ids() {
        let feed = TraceFeed::new();
        let mut ids = HashSet::new();
        for n in 0..10_000 {
            let change =
                Change::Committed { log: nypi_core::board_link::CommittedLog::Activation, ids: vec![format!("a-{n}")] };
            assert!(!moved(&feed, &change, &mut ids));
        }
        assert_eq!(ids.capacity(), 0);
    }

    fn trace(id: &str, started: &str, duration_ms: u64, status: TraceStatus) -> TraceSummary {
        TraceSummary { id: id.into(), started_at: started.into(), duration_ms, status, ..Default::default() }
    }

    /// Decision D127: a read of the traces a hint named changes only those; the rest are kept as
    /// they were, and none is taken for removed.
    #[test]
    fn a_read_of_a_few_traces_changes_only_those() {
        let mut known = HashMap::new();
        let one = trace("c-1", "2026-11-30T11:00:00Z", 5_000, TraceStatus::Running);
        let two = trace("c-2", "2026-11-30T11:05:00Z", 5_000, TraceStatus::Ok);
        diff(&mut known, vec![one.clone(), two.clone()], 0);
        let done = trace("c-1", "2026-11-30T11:00:00Z", 9_000, TraceStatus::Ok);
        let update = changed(&mut known, vec![done.clone(), two.clone()], &HashSet::new());
        assert_eq!(update, TraceUpdate { traces: vec![done], removed: Vec::new() });
        assert_eq!(known.len(), 2, "the trace not read again is kept");
        assert_eq!(changed(&mut known, vec![two], &HashSet::new()), TraceUpdate::default());
    }

    /// Decision D132: chat's turn for the user that ended without writing its record (cut off
    /// before it) leaves the feed's partial read as removed, not as a trace running for good; one
    /// whose record was written under its trace id is sent changed instead.
    #[test]
    fn a_turn_in_flight_that_went_without_a_record_is_removed() {
        let mut known = HashMap::new();
        let flying = trace("tr-9", "2026-11-30T11:00:00Z", 2_000, TraceStatus::Running);
        let other = trace("c-2", "2026-11-30T11:05:00Z", 5_000, TraceStatus::Ok);
        diff(&mut known, vec![flying.clone(), other.clone()], 0);
        let gone: HashSet<String> = ["tr-9".to_string()].into();
        let update = changed(&mut known, Vec::new(), &gone);
        assert_eq!(update, TraceUpdate { traces: Vec::new(), removed: vec!["tr-9".into()] });
        assert!(!known.contains_key("tr-9") && known.contains_key("c-2"));

        diff(&mut known, vec![flying, other], 0);
        let settled = trace("tr-9", "2026-11-30T11:00:00Z", 4_000, TraceStatus::Ok);
        let update = changed(&mut known, vec![settled.clone()], &gone);
        assert_eq!(update, TraceUpdate { traces: vec![settled], removed: Vec::new() });
    }

    #[test]
    fn only_what_changed_is_sent_and_only_what_ended_recently_is_removed() {
        let cutoff = super::super::traces::ms_of("2026-11-30T10:00:00Z").unwrap();
        let mut known = HashMap::new();
        let old = trace("tr-old", "2026-11-30T09:00:00Z", 60_000, TraceStatus::Ok);
        let live = trace("live-c1", "2026-11-30T11:00:00Z", 5_000, TraceStatus::Running);
        let first = diff(&mut known, vec![old.clone(), live.clone()], cutoff);
        assert_eq!(first.traces.len(), 2, "a first read against nothing is all new");

        let same = diff(&mut known, vec![old.clone(), live.clone()], cutoff);
        assert_eq!(same, TraceUpdate::default(), "nothing changed, nothing sent");

        // The turn in flight became its record; the old trace left the window.
        let done = trace("tr-1", "2026-11-30T11:00:00Z", 9_000, TraceStatus::Ok);
        let next = diff(&mut known, vec![done.clone()], cutoff);
        assert_eq!(next.traces, vec![done]);
        assert_eq!(next.removed, vec!["live-c1".to_string()], "the old one only grew old");
    }
}
