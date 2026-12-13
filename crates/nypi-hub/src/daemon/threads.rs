//! A thread of the hub: one runtime put to work, with its record stream and its command
//! stream. The hub's conversation is one (primary.rs): three planes, chat in front, the
//! Principal, and the workers (decision D152). A job nobody is talking to is another (jobs.rs):
//! no conversation, the worker alone.

use super::*;

/// How long a thread that is closed may take to finish (its reflections get half a minute).
pub(super) const CLOSE_WAIT: Duration = Duration::from_secs(45);

/// What a thread is for.
#[derive(Clone, Copy)]
pub(crate) enum Role {
    /// The hub's conversation, which interfaces attach to.
    Conversation,
    /// One job nobody is talking to (jobs.rs), named for where it came from.
    Job { origin: &'static str },
}

/// One conversation of the hub: a runtime at a folder, its record stream, and its command
/// stream. Dropping it stops its runtime at once; `close` lets it finish.
pub(crate) struct Thread {
    pub(super) hub: Arc<Hub>,
    /// The only strong sender of the thread's input: taking it away closes the input.
    pub(super) commands: Mutex<Option<mpsc::UnboundedSender<crate::shell::Input>>>,
    /// When an interface last attached or sent something.
    pub(super) used: Mutex<Instant>,
    /// The protocol loop; it hands back what its last reflections had to say.
    pub(super) serving: Mutex<Option<tokio::task::JoinHandle<Vec<String>>>>,
    pub(super) pumping: tokio::task::AbortHandle,
    /// Lets the records flow, where they were held for the first interface.
    pub(super) release: Mutex<Option<oneshot::Sender<()>>>,
    /// Runs this thread began by itself: the tasks its session's last process left unfinished.
    pub(crate) resuming: usize,
    /// A conversation's task pool, once its planes are up (decision D221): what the hub's
    /// commands stop a cancelled task's run through. Never set on a job.
    pub(crate) pool: crate::shell::three_planes::LivePool,
}

impl Thread {
    /// Put `runtime` to work as a thread: resume what its last process left, then take commands.
    /// The records of a job, which nobody can attach to later, wait for `release`, so whoever
    /// started it sees them from the first.
    /// `outlets` are the channels of the hub it is part of, which its notices are offered first.
    /// A conversation's planes open here, before the thread is handed out: an error when the
    /// Principal's accepted work cannot be restored (a job, the worker alone, always starts).
    pub(crate) fn start(mut runtime: Runtime, role: Role, outlets: &Outlets) -> std::io::Result<Thread> {
        let (job, channel) = match role {
            Role::Conversation => (false, "hub"),
            Role::Job { origin } => (true, origin),
        };
        // Every conversation has chat in front (decision D152), on the model named for it or the
        // one the work runs on (`chat::start`). A job is not a conversation: the worker alone.
        let conversation = !job;
        let notifier = Notifier::of_hub(&runtime, outlets);
        let notifies = notifier.channels();
        let about = Hello {
            pid: Some(std::process::id()),
            agent: Some(runtime.settings.agent_name.clone()),
            // The folder the conversation works in, and the device it is on when that is not this one.
            cwd: Some(match runtime.device() {
                Some(_) => runtime.place().folder().to_string(),
                None => runtime.cwd.display().to_string(),
            }),
            device: runtime.device().map(str::to_string),
            session: Some(runtime.session_id()),
            session_file: Some(runtime.session_path().display().to_string()),
            notifies: (!notifies.is_empty()).then_some(notifies),
            ..Hello::default()
        };
        let hub = Hub::new(about, &mut runtime, job);
        // The board's chat screen shows the conversation, not a job.
        if conversation && let Some(link) = runtime.board_link() {
            let _ = hub.board_viewed.set(link.viewers());
        }
        let (commands, inbox) = mpsc::unbounded_channel::<crate::shell::Input>();
        let teller = Teller {
            paths: runtime.paths.clone(),
            notifier,
            notify: runtime.settings.notify.clone(),
            commands: commands.downgrade(),
        };
        // Work this thread's last process left unfinished goes first (principle B6).
        let interrupted = runtime.interrupted_tasks();
        for task in &interrupted {
            log(&format!("resuming interrupted task {} (attempt {})", task.id, task.attempt() + 1));
        }
        let (out, records) = mpsc::unbounded_channel::<Outgoing>();
        let (release, gate) = oneshot::channel();
        let pumping = tokio::spawn(pump(hub.clone(), records, teller, job.then_some(gate))).abort_handle();
        // A conversation's worker takes up only the newest task its last process left; a job
        // takes up every one its session left.
        let resuming = if conversation { interrupted.len().min(1) } else { interrupted.len() };
        let pool = crate::shell::three_planes::LivePool::default();
        // The sender is kept in the thread, so the runtime never sees its input close when an
        // interface leaves.
        let serving = match conversation {
            true => {
                let options = nypi_core::chat::ChatOptions::default();
                let opened =
                    crate::shell::three_planes::open(runtime, out, channel, interrupted, options, pool.clone())
                        .inspect_err(|_| pumping.abort())?;
                tokio::spawn(crate::shell::three_planes::run(opened, inbox))
            }
            false => tokio::spawn(async move {
                let first: Vec<Job> = interrupted.into_iter().map(|task| Job::Resume(task.id)).collect();
                crate::shell::worker_only::serve(runtime, inbox, out, channel, first).await
            }),
        };
        Ok(Thread {
            hub,
            commands: Mutex::new(Some(commands)),
            used: Mutex::new(Instant::now()),
            serving: Mutex::new(Some(serving)),
            pumping,
            release: Mutex::new(Some(release)),
            resuming,
            pool,
        })
    }

    /// Every record of the thread from now on.
    pub(crate) fn records(&self) -> broadcast::Receiver<Arc<Outgoing>> {
        self.hub.lines.subscribe()
    }

    /// What the pump has followed of this thread's runs, without loss (`Tally`).
    pub(crate) fn tally(&self) -> tokio::sync::watch::Receiver<Tally> {
        self.hub.tally.subscribe()
    }

    /// Let the records flow, where they were held back.
    pub(crate) fn release(&self) {
        if let Some(release) = self.release.lock().unwrap().take() {
            let _ = release.send(());
        }
    }

    /// The conversation this thread holds (its session's id).
    pub(crate) fn session(&self) -> Option<&str> {
        self.hub.about.session.as_deref()
    }

    pub(super) fn touch(&self) {
        *self.used.lock().unwrap() = Instant::now();
    }

    pub(super) fn busy(&self) -> bool {
        self.hub.works()
    }

    /// Give the runtime a command, typed as it is (decision D155). False when the thread is closed.
    pub(crate) fn send(&self, request: Request) -> bool {
        self.commands.lock().unwrap().as_ref().is_some_and(|commands| commands.send(request.into()).is_ok())
    }

    pub(crate) fn port(&self) -> Port {
        let commands = self.commands.lock().unwrap().as_ref().map(mpsc::UnboundedSender::downgrade);
        Port { hub: self.hub.clone(), commands: commands.unwrap_or_else(|| mpsc::unbounded_channel().0.downgrade()) }
    }

    /// Stop at once (decision D95): the run under way is cut off where it is, as by a restart,
    /// and the hub that starts from this state takes it up again.
    pub(crate) fn halt(&self) {
        self.commands.lock().unwrap().take();
        if let Some(serving) = self.serving.lock().unwrap().take() {
            serving.abort();
        }
        self.pumping.abort();
    }

    /// Close the thread's input and let it finish: a run under way is stopped, and reflections
    /// on the last tasks save what they learned. Returns what those reflections had to say.
    pub(crate) async fn close(&self) -> Vec<String> {
        self.commands.lock().unwrap().take();
        let serving = self.serving.lock().unwrap().take();
        match serving {
            Some(serving) => {
                tokio::time::timeout(CLOSE_WAIT, serving).await.ok().and_then(Result::ok).unwrap_or_default()
            }
            None => Vec::new(),
        }
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        self.pumping.abort();
        if let Some(serving) = self.serving.lock().unwrap().take() {
            serving.abort();
        }
    }
}
