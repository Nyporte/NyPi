//! What every way of talking to Lucia needs, done once per thread (decision D67, part 2): the
//! records a thread emits go to every attached interface (`Hub`, `Port`), and the pump follows
//! them to tell the owner what nobody was there to see: a run's result, a run gone quiet, an
//! approval nobody answers (`Teller`, through the outbox and the notification channels). The
//! records are typed (decision D128): the pump matches on them, and each is serialized once, for
//! the interfaces that read lines.

use std::collections::HashSet;

use super::*;
use crate::records::{ApprovalAsked, FromHub, HubRecord, Outgoing, Settled, settled_report};

/// Records a slow client may fall behind by before it is told it missed some.
pub(super) const BACKLOG: usize = 4096;

/// What a channel's command ids start with, by its own choice: the hub knows a channel's
/// commands by the port they came through, not by their ids.
pub const CHANNEL_ID: &str = "ch:";

fn dec_saturating(counter: &AtomicUsize) {
    let mut n = counter.load(Ordering::SeqCst);
    while let Some(next) = n.checked_sub(1) {
        match counter.compare_exchange_weak(n, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(actual) => n = actual,
        }
    }
}

/// What every connection to one thread shares.
pub(super) struct Hub {
    /// Every record the thread emits, typed, to every client; each serialized at most once.
    pub(super) lines: broadcast::Sender<Arc<Outgoing>>,
    pub(super) clients: AtomicUsize,
    pub(super) busy: AtomicBool,
    /// Tasks working beside the conversation's own run (the task pool, decision D78).
    pub(super) beside: AtomicUsize,
    /// Approval requests nobody has answered, replayed to a client that attaches later.
    pub(super) approvals: Mutex<BTreeMap<String, Waiting>>,
    /// What a client is told when it attaches.
    pub(super) about: Hello,
    pub(super) inspector: Arc<Inspector>,
    /// The message channels running inside the daemon.
    pub(super) channels: Mutex<Vec<String>>,
    /// The ids of commands a channel sent: what they start or steer, the channel relays to the
    /// owner itself, and the pump does not tell them a second time.
    pub(super) relayed: Mutex<HashSet<String>>,
    /// Channels that put approval questions to the owner right now (a paired chat is there).
    pub(super) approvers: AtomicUsize,
    /// Attached interfaces that can answer an approval (a terminal can; `nypi -p` cannot).
    pub(super) answering: AtomicUsize,
    /// Nobody can attach to this thread later: it lives inside a terminal's own process, or it
    /// is one job.
    pub(super) local: bool,
    /// The thread's owner reports its results itself (an idle pass says only its note).
    pub(super) quiet: bool,
    /// Someone has the board's live stream open, as the process's board link last heard
    /// (decision D104); set for the hub's conversation only.
    pub(super) board_viewed: std::sync::OnceLock<Arc<AtomicBool>>,
}

/// An approval request nobody has answered yet.
pub(super) struct Waiting {
    pub(super) asked: ApprovalAsked,
    pub(super) since: Instant,
    /// The owner was told beyond the interfaces attached: a notice, or the question in Telegram.
    pub(super) escalated: bool,
    /// The question as it stands with another process's Telegram channel. Dropping it withdraws it.
    pub(super) asking: Option<AbortOnDrop>,
}

/// A task that is stopped when this is dropped, unless it was let go first.
pub(super) struct AbortOnDrop(Option<tokio::task::AbortHandle>);

impl AbortOnDrop {
    pub(super) fn new(task: tokio::task::JoinHandle<()>) -> AbortOnDrop {
        AbortOnDrop(Some(task.abort_handle()))
    }

    /// Let the task go on: the task itself took its entry away and is finishing.
    pub(super) fn let_go(mut self) {
        self.0 = None;
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl Hub {
    pub(super) fn new(about: Hello, inspector: Arc<Inspector>, local: bool, quiet: bool) -> Arc<Self> {
        Arc::new(Hub {
            lines: broadcast::channel(BACKLOG).0,
            clients: AtomicUsize::new(0),
            busy: AtomicBool::new(false),
            beside: AtomicUsize::new(0),
            approvals: Mutex::new(BTreeMap::new()),
            about,
            inspector,
            channels: Mutex::new(Vec::new()),
            relayed: Mutex::new(HashSet::new()),
            approvers: AtomicUsize::new(0),
            answering: AtomicUsize::new(0),
            local,
            quiet,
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

    pub(super) fn hello(&self) -> Hello {
        Hello {
            busy: self.busy.load(Ordering::SeqCst),
            clients: self.attached(),
            channels: self.channels.lock().unwrap().clone(),
            ..self.about.clone()
        }
    }

    /// A command on its way to the runtime: an answered approval is no longer waiting.
    pub(super) fn note_command(&self, command: &Value) {
        if command["type"] == "approval_response"
            && let Some(id) = command["id"].as_str()
        {
            self.approvals.lock().unwrap().remove(id);
        }
    }

    /// Whether a response answers a command a channel sent, which it relays itself; forgotten
    /// once answered.
    fn relayed_by_a_channel(&self, response: &crate::records::Response) -> bool {
        let id = response.id.as_ref().and_then(Value::as_str);
        id.is_some_and(|id| self.relayed.lock().unwrap().remove(id))
    }
}

/// What a message channel inside the daemon works through: the same command stream and record
/// stream as an interface on the socket, and a way to tell the hub what the channel does for
/// the owner, so nobody is told the same thing twice.
#[derive(Clone)]
pub struct Port {
    pub(super) hub: Arc<Hub>,
    /// Weak, so that closing a thread closes its input whoever still holds a port.
    pub(super) commands: mpsc::WeakUnboundedSender<String>,
}

impl Port {
    /// Send a command to the runtime. False when the daemon is stopping. A command with an id
    /// is the channel's: what it starts or steers, the channel relays to the owner itself.
    pub fn send(&self, command: Value) -> bool {
        self.hub.note_command(&command);
        if let Some(id) = command["id"].as_str() {
            self.hub.relayed.lock().unwrap().insert(id.to_string());
        }
        self.commands.upgrade().is_some_and(|commands| commands.send(command.to_string()).is_ok())
    }

    pub fn records(&self) -> broadcast::Receiver<Arc<Outgoing>> {
        self.hub.lines.subscribe()
    }

    pub fn busy(&self) -> bool {
        self.hub.busy.load(Ordering::SeqCst)
    }

    /// Whether this thread's Lucia has her chat module in front of the worker.
    pub fn chat(&self) -> bool {
        self.hub.about.chat.is_some()
    }

    pub fn approval_waiting(&self, id: &str) -> bool {
        self.hub.approvals.lock().unwrap().contains_key(id)
    }

    /// The channel is up, under this name.
    pub fn joined(&self, name: &str) {
        self.hub.channels.lock().unwrap().push(name.to_string());
        log(&format!("channel {name} is up"));
    }

    /// Whether this channel puts approval questions to the user now. Call once per change.
    pub fn asks_approvals(&self, yes: bool) {
        if yes {
            self.hub.approvers.fetch_add(1, Ordering::SeqCst);
        } else {
            dec_saturating(&self.hub.approvers);
        }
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
    /// The folder's name, for a question put to Telegram.
    pub(super) place: String,
    /// The thread's own input: an answer that came back from Telegram goes in here.
    pub(super) commands: mpsc::WeakUnboundedSender<String>,
}

impl Teller {
    #[cfg(test)]
    pub(super) fn new(paths: Paths, notifier: Notifier) -> Self {
        let commands = mpsc::unbounded_channel().0.downgrade();
        Teller { paths, notifier, notify: Default::default(), place: String::new(), commands }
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
        answer_in(&self.commands, id, approved, reason);
    }

    /// Put an approval question to the Telegram channel of another process (the daemon's, when
    /// this hub is a terminal's own), and pass the answer on as if an interface had given it.
    pub(super) fn ask_elsewhere(&self, hub: &Arc<Hub>, asked: &ApprovalAsked) -> AbortOnDrop {
        let request = BridgeRequest::Approval {
            origin: format!("terminal · {}", self.place),
            tool: asked.tool.clone(),
            summary: asked.summary.clone(),
            reason: asked.reason.clone(),
        };
        let id = asked.id.clone();
        let (socket, hub, commands) = (self.paths.bridge_socket(), hub.clone(), self.commands.clone());
        AbortOnDrop::new(tokio::spawn(async move {
            let decision = bridge::ask(&socket, &request).await;
            // Taken out first, and let go rather than dropped: dropping it would stop this task.
            let Some(waiting) = hub.approvals.lock().unwrap().remove(&id) else { return };
            if let Some(asking) = waiting.asking {
                asking.let_go();
            }
            let (approved, reason, note) = match decision {
                Some(decision) if decision.approved => (true, None, "Approved from Telegram."),
                Some(decision) => (false, decision.reason, "Denied from Telegram."),
                None => (false, Some(NOBODY_ANSWERS.to_string()), "Telegram went away before answering; denied."),
            };
            answer_in(&commands, &id, approved, reason);
            hub.broadcast(crate::shell::records::alert_record(&Alert::new(AlertLevel::Notice, note)));
        }))
    }
}

/// Answer a question in a thread's input, as an interface would.
fn answer_in(commands: &mpsc::WeakUnboundedSender<String>, id: &str, approved: bool, reason: Option<String>) {
    let answer = json!({ "type": "approval_response", "id": id, "approved": approved, "reason": reason });
    if let Some(commands) = commands.upgrade() {
        let _ = commands.send(answer.to_string());
    }
}

pub(super) const NOBODY_ANSWERS: &str = "approval is required, but no one can answer: nobody is at this run and Telegram is not \
                              connected";

/// A run under way, as the pump follows it.
pub(super) struct Run {
    pub(super) started: Instant,
    pub(super) progress: Progress,
    /// A channel started or steered it, and relays its end to the owner.
    pub(super) relayed: bool,
}

/// Which exchanges under way a channel is relaying to the owner, so their ends are not told a
/// second time. A channel's command is answered (`started`, `queued`) before what it leads to
/// begins: a run of the worker alone starts next, a chat exchange is answered in turn, and a
/// steer joins the run under way. Each end takes away only its own exchange's mark, so what
/// another interface or a schedule started is never taken for the channel's.
#[derive(Default)]
pub(super) struct Relays {
    /// The next run of the worker is the channel's.
    next_run: bool,
    /// Chat exchanges a channel started that have not settled, oldest first.
    chat: usize,
    /// A relayed chat exchange handed work to the worker: its run is the channel's too.
    handed: bool,
    /// The channel follows the conversation, as Telegram's channel does from its message's
    /// answer until chat says something with nothing more to come or a report reaches it: what
    /// chat says meanwhile streams to the channel (a D114 lookup's second reply, what the
    /// Principal had chat tell the user), and the report that ends it is the channel's to show.
    following: bool,
}

impl Relays {
    /// What ends the channel's following, as the channel itself ends it: whether it followed.
    fn settled(&mut self) -> bool {
        std::mem::take(&mut self.following)
    }
}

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
    if let Some(gate) = gate {
        let _ = gate.await;
    }
    let mut run: Option<Run> = None;
    let mut relays = Relays::default();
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
        hub.broadcast(out);
    }
}

/// Keep track of one record: what runs, what is relayed, what nobody is there to see.
async fn follow(hub: &Arc<Hub>, teller: &Teller, run: &mut Option<Run>, relays: &mut Relays, record: &HubRecord) {
    // A task working beside the conversation's own (`lane`) is counted, so the thread is not
    // taken for idle, but the main run's clock and stall watch are not its to move: its own
    // runtime stops it if it makes no progress.
    let beside = record.lane.is_some();
    if let (Some(run), true, false) = (run.as_mut(), is_progress(record), beside) {
        run.progress.observe_record(record);
    }
    match &record.body {
        FromHub::TaskStarted { .. } if beside => {
            hub.beside.fetch_add(1, Ordering::SeqCst);
        }
        FromHub::TaskStarted { .. } => {
            relays.next_run |= std::mem::take(&mut relays.handed);
        }
        // The principal reviews this settlement before the owner hears of it: its own words
        // (a `chat_settled`), or the report it lets stand (`task_report`), are what is told.
        FromHub::AgentSettled(settled) if settled.under_review() => {
            if beside {
                dec_saturating(&hub.beside);
            } else {
                hub.busy.store(false, Ordering::SeqCst);
                *run = None;
            }
            log("run settled: under review");
        }
        // A pool task's end that nobody reviews (`chat.review` off) ends the channel's
        // following, as a reviewed task's `task_report` does; a report still reaches the user as
        // before, since the channel shows only what the record holds of an answer.
        FromHub::AgentSettled(settled) if beside => {
            dec_saturating(&hub.beside);
            relays.settled();
            if !hub.quiet && !hub.attended() {
                tell_settled(teller, settled).await;
            }
        }
        FromHub::TaskReport(settled) => {
            relays.settled();
            if !hub.quiet && !hub.attended() {
                tell_settled(teller, settled).await;
            }
        }
        // A run of the worker began; chat's own turns are not work under way.
        FromHub::Event(crate::records::RunEvent::Agent(nypi_agent::AgentEvent::AgentStart))
            if !record.is_chat() && !beside =>
        {
            hub.busy.store(true, Ordering::SeqCst);
            let relayed = std::mem::take(&mut relays.next_run);
            run.get_or_insert_with(|| Run { started: Instant::now(), progress: Progress::default(), relayed });
            log("run started");
        }
        // What the Principal had chat tell the owner (decision D84) is for them whatever else
        // runs: with nobody there to read it, it is a notice, unless a channel that follows the
        // conversation streamed it already.
        FromHub::ChatSettled(settled) if settled.stimulus => {
            let relayed = match settled.working {
                true => relays.following,
                false => relays.settled(),
            };
            let text = settled.reply.trim();
            if !hub.quiet && !hub.attended() && !relayed && !text.is_empty() {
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
            // A reply the channel follows is its own, the second reply of a lookup its first
            // promised among them (decision D114): that one comes after the exchange's own mark
            // went with the first.
            let relayed = relays.chat > 0 || relays.following;
            relays.chat = relays.chat.saturating_sub(1);
            if working {
                relays.handed |= relayed;
            } else {
                relays.following = false;
                if !hub.attended() && !relayed && !text.is_empty() {
                    teller.tell(level, &text, None).await;
                }
            }
        }
        // A reply set aside (decision D101) is not the end of its exchange: every one the user
        // stopped is settled next (an empty `chat_settled`), which takes its mark, and one a new
        // message set aside is answered with that message. Counting the cancel too would take
        // the next exchange's mark, and its answer would reach the user twice.
        FromHub::ChatCancelled => {}
        // A channel's message started or steered the run: the channel relays it from here.
        FromHub::Response(response) if response.success && hub.relayed_by_a_channel(response) => {
            // The channel follows from its message's answer on, unless it was handled at once.
            relays.following |= response.command == "prompt"
                && !matches!(response.disposition(), Some(crate::records::Disposition::Handled));
            match response.disposition() {
                Some(crate::records::Disposition::Started) if hub.about.chat.is_some() => relays.chat += 1,
                Some(crate::records::Disposition::Started) => relays.next_run = true,
                Some(crate::records::Disposition::Queued) => match run.as_mut() {
                    Some(run) => run.relayed = true,
                    None => relays.next_run = true,
                },
                _ => {}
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
            relays.settled();
            let (level, text) = settled_report(settled);
            log(&format!("run settled: {}", text.split(':').next().unwrap_or_default()));
            let ended = run.take();
            let relayed = ended.as_ref().is_some_and(|run| run.relayed);
            let took = ended.map(|run| run.started.elapsed()).unwrap_or_default();
            if hub.quiet {
                // Whoever started this job reads the record and says what there is to say.
            } else if !hub.attended() && !relayed {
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

async fn tell_settled(teller: &Teller, settled: &Settled) {
    let (level, text) = settled_report(settled);
    let task = settled.task.as_ref().map(|id| TaskId(id.clone()));
    teller.tell(level, &text, task.as_ref()).await;
}

/// A question put to the user: shown by an interface that can answer, put to the owner by a
/// channel, asked of another process's Telegram, or denied at once when nobody can ever answer.
async fn approval_asked(hub: &Arc<Hub>, teller: &Teller, asked: &ApprovalAsked) {
    log(&format!("approval needed for {}", asked.tool));
    // An interface that can answer shows it; a channel with the owner on it asks them. The
    // board showing it (`listened`) can answer too, so it is not denied for want of one.
    let nobody =
        hub.answering.load(Ordering::SeqCst) == 0 && hub.approvers.load(Ordering::SeqCst) == 0 && !asked.listened;
    let waiting = Waiting { asked: asked.clone(), since: Instant::now(), escalated: nobody, asking: None };
    hub.approvals.lock().unwrap().insert(asked.id.clone(), waiting);
    if nobody && hub.local {
        // Nobody can attach to a terminal's own hub: Telegram is asked, or it is denied.
        if bridge::available(&teller.paths.bridge_socket()).await {
            let asking = teller.ask_elsewhere(hub, asked);
            if let Some(waiting) = hub.approvals.lock().unwrap().get_mut(&asked.id) {
                waiting.asking = Some(asking);
            }
        } else {
            hub.approvals.lock().unwrap().remove(&asked.id);
            teller.answer(&asked.id, false, Some(NOBODY_ANSWERS.to_string()));
        }
    } else if nobody {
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
    // The oldest question that has waited long enough goes beyond the interfaces showing it,
    // unless a channel has put it to the owner already.
    if hub.approvers.load(Ordering::SeqCst) > 0 {
        return;
    }
    let limit = Duration::from_secs(teller.notify.approval_seconds);
    let due = {
        let mut approvals = hub.approvals.lock().unwrap();
        let oldest = approvals.values_mut().filter(|w| !w.escalated).min_by_key(|w| w.since);
        oldest.filter(|w| w.since.elapsed() >= limit).map(|waiting| {
            waiting.escalated = true;
            waiting.asked.clone()
        })
    };
    let Some(asked) = due else { return };
    if hub.local && bridge::available(&teller.paths.bridge_socket()).await {
        let asking = teller.ask_elsewhere(hub, &asked);
        if let Some(waiting) = hub.approvals.lock().unwrap().get_mut(&asked.id) {
            waiting.asking = Some(asking);
        }
        hub.broadcast(crate::shell::records::alert_record(&Alert::new(
            AlertLevel::Notice,
            "Also asked in Telegram; answer here or there.",
        )));
    } else {
        teller
            .nudge(&format!(
                "Blocked: waiting for your approval in the terminal.\n{}: {}",
                if asked.tool.is_empty() { "a tool" } else { &asked.tool },
                asked.summary
            ))
            .await;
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
        let runtime = super::super::tests::runtime(home.path(), work.path(), &FauxProvider::new(vec![]));
        let hub = Hub::new(Hello::default(), runtime.inspector(), false, false);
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

    /// A channel's exchange is relayed by the channel; a run a schedule started meanwhile is not
    /// the channel's, and its end still reaches the user (one flag for every run took it before).
    #[tokio::test]
    async fn what_a_channel_relays_is_its_own_exchange_only() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let runtime = super::super::tests::runtime(home.path(), work.path(), &FauxProvider::new(vec![]));
        let chat = Hello { chat: Some("faux/faux-1".into()), ..Hello::default() };
        let hub = Hub::new(chat, runtime.inspector(), false, false);
        let (out, records) = mpsc::unbounded_channel();
        let teller = Teller::new(paths.clone(), Notifier::of_outlets(&paths, crate::notify::Outlets::default()));
        let pumping = tokio::spawn(pump(hub.clone(), records, teller, None));
        let mut watching = hub.lines.subscribe();
        let mut feed = async |record: Value| {
            out.send(super::super::tests::typed(record)).unwrap();
            watching.recv().await.unwrap();
        };
        // Telegram's message: its port marks the command as the channel's.
        hub.relayed.lock().unwrap().insert("tg-1".into());
        feed(json!({ "type": "response", "command": "prompt", "id": "tg-1", "success": true,
                     "data": { "disposition": "started" } }))
        .await;
        // A schedule's run settles while chat is still answering the channel.
        feed(json!({ "type": "agent_start", "module": "worker" })).await;
        feed(json!({ "type": "agent_settled", "status": { "kind": "done", "text": "the backup ran" } })).await;
        feed(json!({ "type": "chat_settled", "reply": "Relayed by Telegram.", "working": false })).await;
        let told: Vec<String> = Outbox::new(paths.outbox()).load().into_iter().map(|notice| notice.text).collect();
        assert_eq!(told, ["Done: the backup ran"]);
        // A chat exchange the channel started that hands work on: the work is the channel's too.
        hub.relayed.lock().unwrap().insert("tg-2".into());
        feed(json!({ "type": "response", "command": "prompt", "id": "tg-2", "success": true,
                     "data": { "disposition": "started" } }))
        .await;
        feed(json!({ "type": "chat_settled", "reply": "On it.", "working": true })).await;
        feed(json!({ "type": "task_started", "task": "push it" })).await;
        feed(json!({ "type": "agent_start", "module": "worker" })).await;
        feed(json!({ "type": "agent_settled", "status": { "kind": "done", "text": "pushed" } })).await;
        assert_eq!(Outbox::new(paths.outbox()).load().len(), 1, "the channel told its own result");
        assert!(hub.relayed.lock().unwrap().is_empty(), "each mark goes once its response came");
        pumping.abort();
    }

    /// A pump of a thread with chat in front, nobody attached, and a way to feed it records.
    async fn chat_pump(
        paths: &Paths,
        work: &std::path::Path,
    ) -> (Arc<Hub>, mpsc::UnboundedSender<Outgoing>, broadcast::Receiver<Arc<Outgoing>>, tokio::task::JoinHandle<()>)
    {
        let runtime = super::super::tests::runtime(&paths.home, work, &FauxProvider::new(vec![]));
        let chat = Hello { chat: Some("faux/faux-1".into()), ..Hello::default() };
        let hub = Hub::new(chat, runtime.inspector(), false, false);
        let (out, records) = mpsc::unbounded_channel();
        let teller = Teller::new(paths.clone(), Notifier::of_outlets(paths, crate::notify::Outlets::default()));
        let pumping = tokio::spawn(pump(hub.clone(), records, teller, None));
        let watching = hub.lines.subscribe();
        (hub, out, watching, pumping)
    }

    fn told(paths: &Paths) -> Vec<String> {
        Outbox::new(paths.outbox()).load().into_iter().map(|notice| notice.text).collect()
    }

    /// Decision D132: a channel that follows the conversation streams what chat says next, the
    /// lookup's second reply (decision D114) and what the Principal had chat tell the user among
    /// it, so neither is told again as a notice (Telegram heard each twice); once chat has said
    /// something with nothing more to come, a stimulus nobody follows is a notice again.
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
        feed(json!({ "type": "response", "command": "prompt", "id": "tg-1", "success": true,
                     "data": { "disposition": "started" } }))
        .await;
        feed(json!({ "type": "chat_settled", "reply": "Let me look.", "pulse": "p-1", "working": true })).await;
        feed(json!({ "type": "chat_settled", "reply": "It ran at noon.", "pulse": "p-1", "working": false })).await;
        assert!(told(&paths).is_empty(), "the lookup's reply streamed to the channel: {:?}", told(&paths));

        hub.relayed.lock().unwrap().insert("tg-2".into());
        feed(json!({ "type": "response", "command": "prompt", "id": "tg-2", "success": true,
                     "data": { "disposition": "started" } }))
        .await;
        feed(json!({ "type": "chat_settled", "reply": "Passing that on.", "working": true })).await;
        feed(json!({ "type": "chat_settled", "reply": "The report is filed.", "working": false, "stimulus": true }))
            .await;
        assert!(told(&paths).is_empty(), "the stimulus streamed to the channel: {:?}", told(&paths));

        feed(json!({ "type": "chat_settled", "reply": "A note for later.", "working": false, "stimulus": true })).await;
        assert_eq!(told(&paths), ["A note for later."], "nobody follows: a notice");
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
        feed(json!({ "type": "response", "command": "prompt", "id": "tg-1", "success": true,
                     "data": { "disposition": "started" } }))
        .await;
        feed(json!({ "type": "chat_settled", "reply": "Passing that on.", "working": true })).await;
        feed(json!({ "type": "chat_settled", "reply": "", "working": false, "stimulus": true })).await;
        assert!(told(&paths).is_empty(), "{:?}", told(&paths));
        feed(json!({ "type": "chat_settled", "reply": "For later.", "working": false, "stimulus": true })).await;
        assert_eq!(told(&paths), ["For later."], "the channel follows nothing more, so it is a notice");
        pumping.abort();
    }

    /// Decision D132: a reply the user stopped is settled next, empty, and that settle takes its
    /// exchange's mark; the cancel takes none, or the next exchange's answer would be told twice.
    #[tokio::test]
    async fn a_reply_set_aside_takes_its_exchange_mark_once() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let (hub, out, mut watching, pumping) = chat_pump(&paths, work.path()).await;
        let mut feed = async |record: Value| {
            out.send(super::super::tests::typed(record)).unwrap();
            watching.recv().await.unwrap();
        };
        for id in ["tg-1", "tg-2"] {
            hub.relayed.lock().unwrap().insert(id.into());
            feed(json!({ "type": "response", "command": "prompt", "id": id, "success": true,
                         "data": { "disposition": "started" } }))
            .await;
        }
        feed(json!({ "type": "chat_cancelled" })).await;
        feed(json!({ "type": "chat_settled", "reply": "", "working": false })).await;
        feed(json!({ "type": "chat_settled", "reply": "The second answer.", "working": false })).await;
        assert!(told(&paths).is_empty(), "both exchanges were the channel's: {:?}", told(&paths));
        feed(json!({ "type": "chat_settled", "reply": "Said from elsewhere.", "working": false })).await;
        assert_eq!(told(&paths), ["Said from elsewhere."]);
        pumping.abort();
    }
}
