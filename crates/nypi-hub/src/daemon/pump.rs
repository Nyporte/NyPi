//! What every way of talking to Lucia needs, done once per thread (decision D67, part 2): the
//! records a thread emits go to every attached interface (`Hub`, `Port`), and the pump follows
//! them to tell the owner what nobody was there to see: a run's result, a run gone quiet, an
//! approval nobody answers (`Teller`, through the outbox and the notification channels). The
//! records are typed (decision D128): the pump matches on them, and each is serialized once, for
//! the interfaces that read lines.

use nypi_hub_proto::ExchangeTracker;

use super::*;
use crate::records::{ApprovalAsked, FromHub, HubRecord, LaneSummary, Outgoing, Settled, settled_report};

/// Records a slow client may fall behind by before it is told it missed some.
pub(crate) const BACKLOG: usize = 4096;

/// What a channel's command ids start with, by its own choice: the hub knows a channel's
/// commands by the port they came through, not by their ids.
pub const CHANNEL_ID: &str = "ch:";

/// What the pump has followed of a thread's runs, kept without loss beside the record stream
/// (whose `broadcast` drops what a slow reader lags behind by). A job (jobs.rs) waits on this to
/// know its runs have ended: each count is bumped only after `follow` has finished with the
/// record, so the notice a settled run owes is in the outbox before the job closes its thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    /// `AgentSettled` records followed to their end.
    pub(crate) settled: usize,
    /// A command was refused: no run follows it.
    pub(crate) refused: bool,
    /// The pump has stopped (its input closed, or it was aborted or panicked): nothing more
    /// will be followed, so nobody may wait for more.
    pub(crate) ended: bool,
}

/// Marks the tally ended however the pump stops, an abort (the thread dropped) included.
struct PumpEnded(Arc<Hub>);

impl Drop for PumpEnded {
    fn drop(&mut self) {
        self.0.tally.send_modify(|tally| tally.ended = true);
    }
}

/// Live instances under one channel name. A paired instance can also deliver approval questions.
#[derive(Default)]
struct ChannelInstances {
    running: usize,
    approving: usize,
}

/// A channel holds this registration for its run, including while its I/O future is suspended.
#[must_use = "hold the registration until the channel stops"]
pub struct RunningChannel {
    hub: Arc<Hub>,
    name: String,
    approving: bool,
    /// Only this running receiver keeps its question deliveries live.
    alive: Arc<()>,
}

impl RunningChannel {
    /// An answering outlet accepted this particular question. A different question still needs its own notice.
    pub(crate) fn presented(&self, id: &str) {
        let mut waiting = self.hub.approvals.lock().unwrap();
        if let Some(question) = waiting.get_mut(id) {
            let receiver = Arc::downgrade(&self.alive);
            question.presented_by.retain(|seen| seen.strong_count() > 0);
            if !question.presented_by.iter().any(|seen| seen.ptr_eq(&receiver)) {
                question.presented_by.push(receiver);
            }
        }
    }

    /// A Telegram chat paired while this instance was already polling.
    pub fn accepts_approvals(&mut self) {
        if !self.approving {
            self.hub.channels.lock().unwrap().get_mut(&self.name).unwrap().approving += 1;
            self.approving = true;
        }
    }
}

impl Drop for RunningChannel {
    fn drop(&mut self) {
        // Another instance with the same name can still be polling during a replacement.
        let mut channels = self.hub.channels.lock().unwrap();
        let entry = channels.get_mut(&self.name).unwrap();
        entry.running -= 1;
        entry.approving -= usize::from(self.approving);
        if entry.running == 0 {
            channels.remove(&self.name);
        }
    }
}

/// What every connection to one thread shares.
pub(super) struct Hub {
    /// Every record the thread emits, typed, to every client; each serialized at most once.
    pub(super) lines: broadcast::Sender<Arc<Outgoing>>,
    /// What the pump has followed, without loss (`Tally`).
    pub(super) tally: tokio::sync::watch::Sender<Tally>,
    pub(super) clients: AtomicUsize,
    pub(super) busy: AtomicBool,
    /// The pool's tasks working beside the conversation's own run (decision D78), as the pump
    /// follows them: an interface that attaches is told of them (decision D136).
    pub(super) lanes: Mutex<Vec<LaneSummary>>,
    /// Approval requests nobody has answered, replayed to a client that attaches later.
    pub(super) approvals: Mutex<BTreeMap<String, Waiting>>,
    /// What a client is told when it attaches.
    pub(super) about: Hello,
    /// Model choices are read at connection time while tasks continue to run.
    models: nypi_core::runtime::ThreadModels,
    pub(super) inspector: Arc<Inspector>,
    /// The message channels running inside the daemon.
    channels: Mutex<BTreeMap<String, ChannelInstances>>,
    /// The ids of commands a channel sent: what they start or steer, the channel relays to the
    /// owner itself, and the pump does not tell them a second time.
    pub(super) relayed: crate::shell::ChannelRequests,
    /// Attached interfaces that can answer an approval (a terminal can; `nypi -p` cannot).
    pub(super) answering: AtomicUsize,
    /// One job's thread (jobs.rs): no interface attaches to it, so nobody can answer its questions.
    pub(super) job: bool,
    /// Someone has the board's live stream open, as the process's board link last heard
    /// (decision D104); set for the hub's conversation only.
    pub(super) board_viewed: std::sync::OnceLock<Arc<AtomicBool>>,
}

/// An approval request nobody has answered yet.
pub(super) struct Waiting {
    pub(super) asked: ApprovalAsked,
    pub(super) since: Instant,
    /// A receipt suppresses fallback only while its answering channel is still running.
    pub(super) presented_by: Vec<std::sync::Weak<()>>,
    /// When to offer an unanswered reminder. None after an outlet accepts or the outbox takes over.
    pub(super) next_reminder: Option<Instant>,
}

impl Hub {
    pub(super) fn new(about: Hello, runtime: &mut nypi_core::runtime::Runtime, job: bool) -> Arc<Self> {
        Arc::new(Hub {
            lines: broadcast::channel(BACKLOG).0,
            tally: tokio::sync::watch::Sender::new(Tally::default()),
            clients: AtomicUsize::new(0),
            busy: AtomicBool::new(false),
            lanes: Mutex::default(),
            approvals: Mutex::new(BTreeMap::new()),
            about,
            models: runtime.observe_thread_models(!job),
            inspector: runtime.inspector(),
            channels: Mutex::default(),
            relayed: Default::default(),
            answering: AtomicUsize::new(0),
            job,
            board_viewed: std::sync::OnceLock::new(),
        })
    }

    /// Send a record to every client. No client is no error: the record is in the session and
    /// the audit log.
    pub(super) fn broadcast(&self, record: impl Into<Outgoing>) {
        let _ = self.lines.send(Arc::new(record.into()));
    }

    pub(super) fn attached(&self) -> usize {
        self.clients.load(Ordering::SeqCst)
    }

    /// Whether the user can read the conversation's replies as they come: an interface is
    /// attached, or the board's live stream is open (decision D104). A message said on the board
    /// leaves at once, and its reply is read on the board's chat screen.
    pub(super) fn attended(&self) -> bool {
        self.attached() > 0 || self.board_viewed.get().is_some_and(|viewed| viewed.load(Ordering::Relaxed))
    }

    /// Whether anything works: the conversation's own run, or a task of the pool's.
    pub(super) fn works(&self) -> bool {
        self.busy.load(Ordering::SeqCst) || !self.lanes.lock().unwrap().is_empty()
    }

    /// Current questions in arrival order, for an attaching terminal or a recovering channel.
    pub(super) fn waiting_approvals(&self) -> Vec<ApprovalAsked> {
        let pending = self.approvals.lock().unwrap();
        let mut questions: Vec<_> = pending.values().collect();
        questions.sort_by_key(|question| question.since);
        questions.into_iter().map(|question| question.asked.clone()).collect()
    }

    /// The greeting and heartbeat show the same currently running channel names.
    pub(super) fn channel_names(&self) -> Vec<String> {
        self.channels.lock().unwrap().keys().cloned().collect()
    }

    /// A stopped channel cannot suppress notification of a waiting approval.
    fn has_channel_approver(&self) -> bool {
        self.channels.lock().unwrap().values().any(|channel| channel.approving > 0)
    }

    pub(super) fn hello(&self) -> Hello {
        let lanes = self.lanes.lock().unwrap().clone();
        let (model, thinking, has_key) = self.models.work();
        Hello {
            model: Some(model),
            thinking: Some(thinking.as_str().into()),
            has_key,
            chat: self.models.chat(),
            busy: self.busy.load(Ordering::SeqCst) || !lanes.is_empty(),
            lanes,
            clients: self.attached(),
            channels: self.channel_names(),
            ..self.about.clone()
        }
    }

    /// The id of a command a channel sent, which it relays itself, when `response` answers one;
    /// forgotten once answered.
    fn relayed_by_a_channel<'a>(&self, response: &'a crate::records::Response) -> Option<&'a str> {
        let id = response.id.as_ref().and_then(Value::as_str)?;
        self.relayed.lock().unwrap().remove(id).then_some(id)
    }
}

/// What a message channel inside the daemon works through: the same command stream and record
/// stream as an interface on the socket, and a way to tell the hub what the channel does for
/// the owner, so nobody is told the same thing twice.
#[derive(Clone)]
pub struct Port {
    pub(super) hub: Arc<Hub>,
    /// Weak, so that closing a thread closes its input whoever still holds a port.
    pub(super) commands: mpsc::WeakUnboundedSender<crate::shell::Input>,
}

impl Port {
    /// Send a command to the runtime. False when the daemon is stopping. A command with an id
    /// is the channel's: what it starts or steers, the channel relays to the owner itself.
    pub fn send(&self, request: Request) -> bool {
        self.queue(request, None)
    }

    /// Wait for the shell to handle this prompt before a channel confirms it upstream.
    /// An unread command, including one discarded when the thread stops, is not a receipt.
    pub(crate) async fn submit(&self, request: Request) -> bool {
        let (handled, receipt) = oneshot::channel();
        self.queue(request, Some(handled)) && receipt.await.is_ok()
    }

    fn queue(&self, request: Request, handled: Option<oneshot::Sender<()>>) -> bool {
        let Some(commands) = self.commands.upgrade() else { return false };
        commands.send(crate::shell::Input::channel(request, self.hub.relayed.clone(), handled)).is_ok()
    }

    pub fn records(&self) -> broadcast::Receiver<Arc<Outgoing>> {
        self.hub.lines.subscribe()
    }

    /// How the thread stands, as an interface that attaches is told.
    pub fn hello(&self) -> Hello {
        self.hub.hello()
    }

    /// Snapshot after subscribing to the stream so a channel can replay what was already waiting.
    pub(crate) fn waiting_approvals(&self) -> Vec<ApprovalAsked> {
        self.hub.waiting_approvals()
    }

    pub fn approval_waiting(&self, id: &str) -> bool {
        self.hub.approvals.lock().unwrap().contains_key(id)
    }

    /// Register a running receiver and its ability to pass questions to the user.
    pub fn joined(&self, name: &str, approving: bool) -> RunningChannel {
        let mut channels = self.hub.channels.lock().unwrap();
        let entry = channels.entry(name.to_string()).or_default();
        entry.running += 1;
        entry.approving += usize::from(approving);
        drop(channels);
        log(&format!("channel {name} is up"));
        RunningChannel { hub: self.hub.clone(), name: name.to_owned(), approving, alive: Arc::new(()) }
    }

    pub fn inspector(&self) -> &Arc<Inspector> {
        &self.hub.inspector
    }
}

/// How a thread tells its owner what no attached interface would show them.
pub(super) struct Teller {
    pub(super) paths: Paths,
    /// The notification channels, and the channels the hub runs (decision D128).
    pub(super) notifier: Notifier,
    pub(super) notify: nypi_core::config::NotifySettings,
    /// The thread's own input: a question denied for want of anyone to answer is answered here.
    pub(super) commands: mpsc::WeakUnboundedSender<crate::shell::Input>,
}

impl Teller {
    #[cfg(test)]
    pub(super) fn new(paths: Paths, notifier: Notifier) -> Self {
        let commands = mpsc::unbounded_channel().0.downgrade();
        Teller { paths, notifier, notify: Default::default(), commands }
    }

    /// Outbox first, then the channels: for what nobody is there to see.
    pub(super) async fn tell(&self, level: AlertLevel, text: &str, task: Option<&TaskId>) {
        let notice = Notice { source: "hub", level, text, task, shown_in: None };
        notify::post(&self.paths, Some(&self.notifier), notice).await;
    }

    /// The channels only: for what an attached interface shows, to an owner who may have looked away.
    pub(super) async fn nudge(&self, text: &str) {
        self.notifier.send(text).await;
    }

    /// Answer a question in the thread, as an interface would.
    fn answer(&self, id: &str, approved: bool, reason: Option<String>) {
        let answer = Command::ApprovalResponse { id: id.to_string(), approved, reason };
        if let Some(commands) = self.commands.upgrade() {
            let _ = commands.send(Request::new(None, answer).into());
        }
    }
}

pub(super) const NOBODY_ANSWERS: &str =
    "approval is required, but no one can answer: this is a job of the hub's, which no interface attaches to";

/// A run under way, as the pump follows it.
pub(super) struct Run {
    pub(super) started: Instant,
    pub(super) progress: Progress,
}

/// What a channel asked for, followed to its end (`ExchangeTracker`, decision D136): the channel
/// relays each record of it to the user, so none of them is told a second time, and what another
/// interface, a schedule, or the Principal began meanwhile is never taken for the channel's.
pub(super) type Relays = ExchangeTracker<()>;

/// Whether a record is the worker moving: the protocol's own records and chat's turns are not.
pub(super) fn is_progress(record: &HubRecord) -> bool {
    !record.is_chat()
        && !matches!(
            record.body,
            FromHub::Response(_)
                | FromHub::Alert(_)
                | FromHub::MemoryHint(_)
                | FromHub::UserSaid { .. }
                | FromHub::ApprovalRequest(_)
                | FromHub::ApprovalResolved { .. }
                | FromHub::Reflection { .. }
                | FromHub::ChatSettled(_)
                | FromHub::ChatCancelled
                | FromHub::ChatFailed(_)
        )
}

/// Pass every record from the runtime to the clients, keep track of what is under way, and tell
/// the user what they would otherwise not see. `gate`, when there is one, holds the records
/// back until the first interface has attached.
pub(super) async fn pump(
    hub: Arc<Hub>,
    mut records: mpsc::UnboundedReceiver<Outgoing>,
    teller: Teller,
    gate: Option<oneshot::Receiver<()>>,
) {
    let _ended = PumpEnded(hub.clone());
    if let Some(gate) = gate {
        let _ = gate.await;
    }
    let mut run: Option<Run> = None;
    let mut relays = Relays::new();
    let mut ticks = tokio::time::interval(STALL_CHECK_INTERVAL);
    loop {
        let out = tokio::select! {
            out = records.recv() => match out {
                Some(out) => out,
                None => break,
            },
            _ = ticks.tick() => {
                watch(&hub, &teller, run.as_mut()).await;
                continue;
            }
        };
        follow(&hub, &teller, &mut run, &mut relays, &out.record).await;
        // Counted only once `follow` is done with it: a waiter that sees the count may tear the
        // thread (and this pump) down, and the record's notice is already told.
        match &out.record.body {
            FromHub::AgentSettled(_) => hub.tally.send_modify(|tally| tally.settled += 1),
            FromHub::Response(response) if !response.success => hub.tally.send_modify(|tally| tally.refused = true),
            _ => {}
        }
        hub.broadcast(out);
    }
}

/// Keep track of one record: what runs, what is relayed, what nobody is there to see.
async fn follow(hub: &Arc<Hub>, teller: &Teller, run: &mut Option<Run>, relays: &mut Relays, record: &HubRecord) {
    // A task working beside the conversation's own (`lane`) is counted, so the thread is not
    // taken for idle, but the main run's clock and stall watch are not its to move: its own
    // runtime stops it if it makes no progress.
    let beside = record.lane.is_some();
    if let FromHub::Response(response) = &record.body
        && let Some(id) = hub.relayed_by_a_channel(response)
    {
        relays.sent(id, ());
    }
    // A channel asked for it, and shows it to the user itself.
    let relayed = !relays.observe(record).of.is_empty();
    if matches!(
        record.body,
        FromHub::TaskStarted { .. }
            | FromHub::AgentSettled(_)
            | FromHub::TaskReviewed(_)
            | FromHub::ActivationFinished(_)
    ) {
        *hub.lanes.lock().unwrap() = relays.lanes().collect();
    }
    if let (Some(run), true, false) = (run.as_mut(), is_progress(record), beside) {
        run.progress.observe_record(record);
    }
    match &record.body {
        // The principal reviews this settlement before the owner hears of it: its own words
        // (a `chat_settled`), or the report it lets stand (`task_report`), are what is told.
        FromHub::AgentSettled(settled) if settled.under_review() => {
            if !beside {
                hub.busy.store(false, Ordering::SeqCst);
                *run = None;
            }
            log("run settled: under review");
        }
        // A pool task's end that nobody reviews (`chat.review` off) is told as a reviewed task's
        // `task_report` is, unless the channel that asked for it shows it.
        FromHub::AgentSettled(settled) if beside => {
            tell_result(hub, teller, settled, relayed).await;
        }
        FromHub::TaskReport(settled) => tell_result(hub, teller, settled, relayed).await,
        // A run of the worker began; chat's own turns are not work under way.
        FromHub::Event(crate::records::RunEvent::Agent(nypi_agent::AgentEvent::AgentStart))
            if !record.is_chat() && !beside =>
        {
            hub.busy.store(true, Ordering::SeqCst);
            run.get_or_insert_with(|| Run { started: Instant::now(), progress: Progress::default() });
            log("run started");
        }
        // What the Principal had chat tell the owner (decision D84) is for them whatever else
        // runs: with nobody there to read it, it is a notice, unless it came of what a channel
        // asked, which streamed it already.
        FromHub::ChatSettled(settled) if settled.stimulus => {
            let text = settled.reply.trim();
            if !hub.attended() && !relayed && !text.is_empty() {
                teller.tell(AlertLevel::Notice, text, None).await;
            }
        }
        // Chat answered: this exchange is over, or it handed work on. With nobody there to read
        // an answer that ends it, the answer goes to the owner as a notice.
        FromHub::ChatSettled(_) | FromHub::ChatFailed(_) => {
            let (working, level, text) = match &record.body {
                FromHub::ChatFailed(failed) => (
                    failed.working,
                    AlertLevel::Error,
                    format!("Failed: the chat model did not answer ({})", failed.error),
                ),
                FromHub::ChatSettled(settled) => {
                    (settled.working, AlertLevel::Notice, settled.reply.trim().to_string())
                }
                _ => unreachable!(),
            };
            if !working && !hub.attended() && !relayed && !text.is_empty() {
                teller.tell(level, &text, None).await;
            }
        }
        FromHub::ApprovalRequest(asked) => approval_asked(hub, teller, asked).await,
        FromHub::ApprovalResolved { id, .. } => {
            hub.approvals.lock().unwrap().remove(id);
        }
        // A run's end leaves the questions waiting: a task beside it may have asked one. Each
        // goes with its own `approval_resolved`, which the shell sends however its wait ends.
        FromHub::AgentSettled(settled) => {
            hub.busy.store(false, Ordering::SeqCst);
            let (level, text) = settled_report(settled);
            log(&format!("run settled: {}", text.split(':').next().unwrap_or_default()));
            let took = run.take().map(|run| run.started.elapsed()).unwrap_or_default();
            if !hub.attended() && !relayed {
                let task = settled.task.as_ref().map(|id| TaskId(id.clone()));
                teller.tell(level, &text, task.as_ref()).await;
            } else if !relayed && took >= Duration::from_secs(teller.notify.after_seconds) {
                // Somebody is attached, but after a run this long they have probably looked away.
                teller.nudge(&format!("{text}\n(run took {})", format_duration(took))).await;
            }
        }
        _ => {}
    }
}

/// A task's result nobody puts in words: a notice of it, unless it was shown to an interface or is
/// the channel's that asked for it (`relayed`).
async fn tell_result(hub: &Hub, teller: &Teller, settled: &Settled, relayed: bool) {
    if hub.attended() || relayed {
        return;
    }
    let (level, text) = settled_report(settled);
    let task = settled.task.as_ref().map(|id| TaskId(id.clone()));
    teller.tell(level, &text, task.as_ref()).await;
}

/// A question put to the user: shown by an interface that can answer, put to the owner by a
/// channel, or denied at once in a job's thread, where nobody can ever answer.
async fn approval_asked(hub: &Arc<Hub>, teller: &Teller, asked: &ApprovalAsked) {
    log(&format!("approval needed for {}", asked.tool));
    // An interface that can answer shows it; a channel with the owner on it asks them. The
    // board showing it (`listened`) can answer too, so it is not denied for want of one.
    let nobody = hub.answering.load(Ordering::SeqCst) == 0 && !hub.has_channel_approver() && !asked.listened;
    if nobody && hub.job {
        teller.answer(&asked.id, false, Some(NOBODY_ANSWERS.to_string()));
        return;
    }
    let since = Instant::now();
    // An unattended question immediately goes to the durable outbox below.
    let next_reminder =
        if nobody { None } else { since.checked_add(Duration::from_secs(teller.notify.approval_seconds)) };
    let waiting = Waiting { asked: asked.clone(), since, next_reminder, presented_by: Vec::new() };
    hub.approvals.lock().unwrap().insert(asked.id.clone(), waiting);
    if nobody {
        let text = format!(
            "Lucia needs your approval to run {}: {}. Answer with: nypi attach",
            if asked.tool.is_empty() { "a tool" } else { &asked.tool },
            asked.summary
        );
        teller.tell(AlertLevel::Warning, &text, None).await;
    }
}

/// What time alone brings: a run gone quiet, and an approval nobody has answered.
pub(super) async fn watch(hub: &Arc<Hub>, teller: &Teller, run: Option<&mut Run>) {
    if let Some(run) = run
        && let Some(text) = run.progress.stall(Duration::from_secs(teller.notify.stall_seconds))
    {
        hub.broadcast(crate::shell::records::alert_record(&Alert::new(AlertLevel::Warning, text.clone())));
        match hub.attached() {
            0 => teller.tell(AlertLevel::Warning, &text, None).await,
            _ => teller.nudge(&text).await,
        }
    }
    // One due question per tick. A refused attempt moves behind the other due questions.
    let now = Instant::now();
    let due = hub
        .approvals
        .lock()
        .unwrap()
        .values()
        .filter_map(|waiting| {
            let at = waiting.next_reminder?;
            (at <= now && !waiting.presented_by.iter().any(|seen| seen.strong_count() > 0)).then_some((at, waiting))
        })
        .min_by_key(|(at, waiting)| (*at, waiting.since))
        .map(|(_, waiting)| waiting.asked.clone());
    let Some(asked) = due else { return };
    let text = format!(
        "Blocked: waiting for your approval in the terminal.\n{}: {}",
        if asked.tool.is_empty() { "a tool" } else { &asked.tool },
        asked.summary
    );
    let sent = teller.notifier.send_all(&text).await;
    // A closed or timed-out question cannot be reinserted by a late provider response.
    if let Some(waiting) = hub.approvals.lock().unwrap().get_mut(&asked.id) {
        waiting.next_reminder = sent.delivered.is_empty().then(|| Instant::now() + STALL_CHECK_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use nypi_ai::providers::faux::FauxProvider;
    use nypi_core::outbox::Outbox;

    use super::*;

    /// Decision D104: with the board's live stream open, a reply is read there and is not a
    /// notice; once nobody watches and nothing is attached, it is a notice again.
    #[tokio::test]
    async fn a_reply_read_on_the_board_is_no_notice() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let mut runtime = super::super::tests::runtime(home.path(), work.path(), &FauxProvider::new(vec![]));
        let hub = Hub::new(Hello::default(), &mut runtime, false);
        assert!(!hub.attended(), "nobody attached, and no board");
        let viewed = Arc::new(AtomicBool::new(true));
        hub.board_viewed.set(viewed.clone()).unwrap();
        assert!(hub.attended());
        let (out, records) = mpsc::unbounded_channel();
        let teller = Teller::new(paths.clone(), Notifier::of_outlets(&paths, crate::notify::Outlets::default()));
        let pumping = tokio::spawn(pump(hub.clone(), records, teller, None));
        let mut watching = hub.lines.subscribe();
        let mut feed = async |record: Value| {
            out.send(Outgoing::new(serde_json::from_value::<HubRecord>(record).unwrap())).unwrap();
            watching.recv().await.unwrap();
        };
        feed(json!({ "type": "chat_settled", "reply": "Sent from the board, read there.", "working": false })).await;
        feed(json!({ "type": "chat_settled", "reply": "The report is filed.", "working": true, "stimulus": true }))
            .await;
        feed(json!({ "type": "task_report", "task": "t-1", "status": { "kind": "done", "text": "Report on board." } }))
            .await;
        feed(json!({ "type": "agent_settled", "task": "t-2", "status": { "kind": "done", "text": "Settled on board." } }))
            .await;
        assert!(Outbox::new(paths.outbox()).load().is_empty(), "the user is reading the board");

        viewed.store(false, Ordering::Relaxed);
        assert!(!hub.attended());
        feed(json!({ "type": "chat_settled", "reply": "Nobody was there for this one.", "working": false })).await;
        let told: Vec<String> = Outbox::new(paths.outbox()).load().into_iter().map(|notice| notice.text).collect();
        assert_eq!(told, ["Nobody was there for this one."]);

        hub.clients.fetch_add(1, Ordering::SeqCst);
        assert!(hub.attended(), "an attached interface is attended, board or not");
        pumping.abort();
    }

    /// A pump of a conversation's thread, nobody attached, and a way to feed it records.
    async fn chat_pump(
        paths: &Paths,
        work: &std::path::Path,
    ) -> (Arc<Hub>, mpsc::UnboundedSender<Outgoing>, broadcast::Receiver<Arc<Outgoing>>, tokio::task::JoinHandle<()>)
    {
        let mut runtime = super::super::tests::runtime(&paths.home, work, &FauxProvider::new(vec![]));
        let hub = Hub::new(Hello::default(), &mut runtime, false);
        let (out, records) = mpsc::unbounded_channel();
        let teller = Teller::new(paths.clone(), Notifier::of_outlets(paths, crate::notify::Outlets::default()));
        let pumping = tokio::spawn(pump(hub.clone(), records, teller, None));
        let watching = hub.lines.subscribe();
        (hub, out, watching, pumping)
    }

    fn told(paths: &Paths) -> Vec<String> {
        Outbox::new(paths.outbox()).load().into_iter().map(|notice| notice.text).collect()
    }

    /// The hub took the channel's message `id`, whose work carries `trace`.
    fn taken(id: &str, trace: &str) -> Value {
        json!({ "type": "response", "command": "prompt", "id": id, "success": true,
                "data": { "disposition": "started" }, "trace_id": trace })
    }

    /// Decision D132: a channel that follows the conversation streams what chat says next, the
    /// lookup's second reply (decision D114) and what the Principal had chat tell the user among
    /// it, so neither is told again as a notice (Telegram heard each twice); what chat is told to
    /// say of work nobody on the channel asked for is a notice.
    #[tokio::test]
    async fn what_a_following_channel_streams_is_not_told_again() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let (hub, out, mut watching, pumping) = chat_pump(&paths, work.path()).await;
        let mut feed = async |record: Value| {
            out.send(super::super::tests::typed(record)).unwrap();
            watching.recv().await.unwrap();
        };
        hub.relayed.lock().unwrap().insert("tg-1".into());
        feed(taken("tg-1", "c-1")).await;
        feed(json!({ "type": "chat_settled", "reply": "Let me look.", "pulse": "p-1", "working": true,
                     "lookup": true, "trace_id": "c-1" }))
        .await;
        feed(json!({ "type": "chat_settled", "reply": "It ran at noon.", "pulse": "p-1", "working": false,
                     "trace_id": "c-1" }))
        .await;
        assert!(told(&paths).is_empty(), "the lookup's reply streamed to the channel: {:?}", told(&paths));

        hub.relayed.lock().unwrap().insert("tg-2".into());
        feed(taken("tg-2", "c-2")).await;
        feed(json!({ "type": "chat_settled", "reply": "Passing that on.", "working": true, "trace_id": "c-2" })).await;
        feed(json!({ "type": "chat_settled", "reply": "The report is filed.", "working": false, "stimulus": true,
                     "trace_id": "c-2" }))
        .await;
        assert!(told(&paths).is_empty(), "the stimulus streamed to the channel: {:?}", told(&paths));
        assert!(hub.relayed.lock().unwrap().is_empty(), "each mark goes once its response came");

        feed(json!({ "type": "chat_settled", "reply": "A note for later.", "working": false, "stimulus": true,
                     "trace_id": "a-7" }))
        .await;
        assert_eq!(told(&paths), ["A note for later."], "nobody follows that trace: a notice");
        pumping.abort();
    }

    /// Decision D133: what the Principal asked and chat did not say (already told, or aborted)
    /// settles with no words: the channel's following ends, and nobody is told anything.
    #[tokio::test]
    async fn a_stimulus_settled_without_words_ends_the_following_and_tells_nobody() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let (hub, out, mut watching, pumping) = chat_pump(&paths, work.path()).await;
        let mut feed = async |record: Value| {
            out.send(super::super::tests::typed(record)).unwrap();
            watching.recv().await.unwrap();
        };
        hub.relayed.lock().unwrap().insert("tg-1".into());
        feed(taken("tg-1", "c-1")).await;
        feed(json!({ "type": "chat_settled", "reply": "Passing that on.", "working": true, "trace_id": "c-1" })).await;
        feed(json!({ "type": "activation_finished", "activationId": "a", "stimulatedChat": true, "words": true,
                     "trace_id": "c-1" }))
        .await;
        feed(json!({ "type": "chat_settled", "reply": "", "working": false, "stimulus": true, "trace_id": "c-1" }))
            .await;
        assert!(told(&paths).is_empty(), "{:?}", told(&paths));
        feed(json!({ "type": "chat_settled", "reply": "For later.", "working": false, "stimulus": true,
                     "trace_id": "c-1" }))
        .await;
        assert_eq!(told(&paths), ["For later."], "the channel follows nothing more, so it is a notice");
        pumping.abort();
    }

    /// Decision D136: a message from a terminal that left and one from a channel, answered side by
    /// side, are each their own, whichever is answered first; and a scheduled task's end is told,
    /// while the channel's own task's is the channel's to show.
    #[tokio::test]
    async fn exchanges_side_by_side_are_told_by_their_own_trace() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let (hub, out, mut watching, pumping) = chat_pump(&paths, work.path()).await;
        let mut feed = async |record: Value| {
            out.send(super::super::tests::typed(record)).unwrap();
            watching.recv().await.unwrap();
        };
        hub.relayed.lock().unwrap().insert("tg".into());
        for (id, trace) in [("tg", "c-1"), ("cli", "c-2")] {
            feed(json!({ "type": "response", "command": "prompt", "id": id, "success": true,
                         "data": { "disposition": "started" }, "trace_id": trace }))
            .await;
        }
        feed(json!({ "type": "chat_settled", "reply": "For the terminal.", "working": false, "trace_id": "c-2" }))
            .await;
        feed(json!({ "type": "chat_settled", "reply": "Passing that on.", "working": true, "trace_id": "c-1" })).await;
        for (lane, trace) in [("t-1", "c-1"), ("t-9", "a-9")] {
            feed(json!({ "type": "task_started", "task": lane, "lane": lane, "trace_id": trace })).await;
        }
        feed(json!({ "type": "activation_finished", "activationId": "a", "trace_id": "c-1" })).await;
        let hello = hub.hello();
        assert!(hello.busy && hub.works() && !hub.busy.load(Ordering::SeqCst), "the pool works, the run does not");
        assert_eq!(hello.lanes.iter().map(|lane| lane.id.as_str()).collect::<Vec<_>>(), ["t-1", "t-9"]);
        for (lane, trace) in [("t-9", "a-9"), ("t-1", "c-1")] {
            feed(json!({ "type": "agent_settled", "lane": lane, "trace_id": trace,
                         "status": { "kind": "done", "text": lane } }))
            .await;
        }
        assert_eq!(told(&paths), ["For the terminal.", "Done: t-9"]);
        assert!(!hub.works() && hub.hello().lanes.is_empty());
        pumping.abort();
    }
}
