//! Work that nobody asked for in a conversation: a fired schedule's prompt, and a task a dead
//! process left unfinished (decision D67, part 3). The hub's scheduler and watchdog find such work
//! and hand it over as an `Order`; `Jobs` carries it out in the hub's process. No second `nypi` is
//! started for it, and no other process carries it out (decision D153).
//!
//! A fired prompt goes to the hub's conversation, the Principal's to decide, and works where the
//! schedule was set. An interrupted task is taken up by the conversation when it is the
//! conversation's; any other runs as a job: a thread of its own on a runtime of its own, closed
//! when its run has settled. A job is not a conversation, so nobody attaches to it; its result
//! reaches the owner as a notice, as every run nobody watches does.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use nypi_core::config::{KeptSettings, Paths};
use nypi_core::inspector::AlertLevel;
use nypi_core::ledger::TaskRecord;
use nypi_core::place::{DeviceFolder, Remote};
use nypi_core::pulse::{PulseBus, PulseId, PulseSource};
use nypi_core::runtime::{HandingOver, Runtime, RuntimeOptions, SessionMode};
use nypi_hub_proto::{Command, Origin, Prompt, Request};
use tokio::sync::Notify;

use crate::daemon::{PrimaryStream, Role, Thread};
use crate::notify::{self, Notice, Notifier, Outlets};

/// Something to carry out that no conversation asked for.
#[derive(Debug)]
pub enum Order {
    /// A fired schedule's prompt, for the folder it was set in (on another device: `remote`).
    Prompt {
        schedule: String,
        occurrence: u64,
        cwd: PathBuf,
        remote: Option<DeviceFolder>,
        text: String,
        source: PulseSource,
        cause: Option<PulseId>,
    },
    /// A task a dead process left unfinished.
    Resume(Box<TaskRecord>),
}

impl Order {
    fn what(&self) -> String {
        match self {
            Order::Prompt { schedule, .. } => format!("scheduled task {schedule}"),
            Order::Resume(task) => format!("resuming task {}", task.id),
        }
    }
}

/// Makes the runtime of a job: at a folder, on a session, on its own handle of the hub's bus, with
/// the hub's flag for a move; with a place on another device, the folder is where the hub keeps
/// that conversation.
pub type MakeRuntime = Arc<
    dyn Fn(PathBuf, SessionMode, PulseBus, Option<Remote>, HandingOver) -> BoxFuture<'static, anyhow::Result<Runtime>>
        + Send
        + Sync,
>;

/// Runtimes as a job gets them outside tests: the folder's own settings, its MCP servers connected.
pub fn real_runtimes() -> MakeRuntime {
    Arc::new(|cwd, session, pulses, place, handing_over| {
        Box::pin(async move {
            let handing_over = Some(handing_over);
            let options =
                RuntimeOptions { cwd, session, pulses: Some(pulses), place, handing_over, ..Default::default() };
            let mut runtime = Runtime::new(options)?;
            for error in runtime.connect_mcp().await {
                crate::daemon::log(&format!("warning: {error}"));
            }
            // Startup alerts are not this job's news; it needs the ones raised from here on.
            if let Some(mut alerts) = runtime.take_alerts() {
                while alerts.try_recv().is_ok() {}
                runtime.restore_alerts(alerts);
            }
            Ok(runtime)
        })
    })
}

/// Carries out orders in this process. Cheap to clone; every clone is the same runner.
#[derive(Clone)]
pub struct Jobs(Arc<Inner>);

struct Inner {
    paths: Paths,
    /// The hub's conversation.
    primary: Arc<PrimaryStream>,
    make: MakeRuntime,
    /// The hub's bus: every job is a thread on it.
    bus: PulseBus,
    /// Session files a job is working in, so two orders never open one session twice.
    sessions: Mutex<HashSet<PathBuf>>,
    running: AtomicUsize,
    settled: Notify,
    /// The job threads working now, so a hub handed over stops them where they are.
    live: Mutex<Vec<std::sync::Weak<Thread>>>,
    /// The hub was handed over (decision D95): no job starts any more.
    halted: AtomicBool,
    /// The channels of the hub the jobs are part of, which their notices are offered first.
    outlets: Outlets,
    /// The user's settings, for a notice of a job that could not start: read when it is sent,
    /// the last good read when the file no longer reads (decision D156), so the user's channels
    /// are not dropped just when a failure is to be told.
    settings: KeptSettings,
    /// The hub's flag for a move, shared with every job's runtime.
    handing_over: HandingOver,
}

impl Jobs {
    pub(crate) fn new(paths: Paths, primary: Arc<PrimaryStream>, make: MakeRuntime) -> Jobs {
        let bus = primary.bus();
        let settings = KeptSettings::home(&paths);
        settings.now(|why| crate::daemon::log(&format!("warning: {why}")));
        Jobs(Arc::new(Inner {
            paths,
            primary,
            make,
            bus: bus.root(),
            sessions: Mutex::new(HashSet::new()),
            running: AtomicUsize::new(0),
            settled: Notify::new(),
            live: Mutex::new(Vec::new()),
            halted: AtomicBool::new(false),
            outlets: Outlets::default(),
            settings,
            handing_over: HandingOver::default(),
        }))
    }

    /// Its notices go to the hub's channels first. Only before it is first cloned.
    pub(crate) fn with_outlets(mut self, outlets: &Outlets) -> Jobs {
        if let Some(inner) = Arc::get_mut(&mut self.0) {
            inner.outlets = outlets.clone();
        }
        self
    }

    /// Its runtimes see the hub's move under way. Only before it is first cloned.
    pub(crate) fn with_handover(mut self, flag: HandingOver) -> Jobs {
        if let Some(inner) = Arc::get_mut(&mut self.0) {
            inner.handing_over = flag;
        }
        self
    }

    /// Stop every job where it is, as a restart would, and start none from now on (decision D95):
    /// the hub that takes over resumes what they were doing.
    pub(crate) fn halt(&self) {
        self.0.halted.store(true, Ordering::SeqCst);
        for thread in self.0.live.lock().unwrap().drain(..).filter_map(|held| held.upgrade()) {
            thread.halt();
        }
    }

    /// Make a job's runtime, as a thread of its own on the hub's bus.
    async fn runtime(&self, origin: &str, cwd: PathBuf, session: SessionMode) -> anyhow::Result<Runtime> {
        let pulses = self.0.bus.scoped(&format!("{origin}:{}", cwd.display()));
        (self.0.make)(cwd, session, pulses, None, self.0.handing_over.clone()).await
    }

    /// A job's runtime at a folder on another device, while the device's node is connected.
    async fn runtime_at(
        &self,
        origin: &str,
        cwd: PathBuf,
        remote: &DeviceFolder,
        session: SessionMode,
    ) -> anyhow::Result<Runtime> {
        let place = self.0.primary.remote_place(remote);
        let Some(place) = place else {
            anyhow::bail!("{} is not connected to this hub", remote.device);
        };
        let pulses = self.0.bus.scoped(&format!("{origin}:{}:{}", remote.device, remote.folder));
        (self.0.make)(cwd, session, pulses, Some(place), self.0.handing_over.clone()).await
    }

    /// Carry out `order` in the background. One that cannot even start is told to the owner
    /// (principle B6): nobody is watching it.
    pub fn take(&self, order: Order) {
        if self.0.halted.load(Ordering::SeqCst) {
            return crate::daemon::log(&format!("job not started, the hub is handed over: {}", order.what()));
        }
        let jobs = self.clone();
        // Counted out by a guard, so a job that panics or is dropped never leaves `running` up.
        let counted = Running::count(&jobs.0);
        tokio::spawn(async move {
            let _counted = counted;
            let what = order.what();
            crate::daemon::log(&format!("job: {what}"));
            if let Err(error) = jobs.carry_out(order).await {
                let text = format!("Failed: {what} could not run: {error:#}.");
                crate::daemon::log(&text);
                let paths = &jobs.0.paths;
                let settings = jobs.0.settings.now(|why| crate::daemon::log(&format!("warning: {why}")));
                let notifier = Notifier::build(&settings, paths, &paths.home, true).with_outlets(&jobs.0.outlets);
                let notice =
                    Notice { source: "jobs", level: AlertLevel::Error, text: &text, task: None, shown_in: None };
                notify::post(paths, Some(&notifier), notice).await;
            }
        });
    }

    /// Orders taken and not carried out yet.
    #[cfg(test)]
    fn running(&self) -> usize {
        self.0.running.load(Ordering::SeqCst)
    }

    /// Wait until every order taken has been carried out.
    #[cfg(test)]
    async fn wait(&self) {
        loop {
            let settled = self.0.settled.notified();
            if self.running() == 0 {
                return;
            }
            settled.await;
        }
    }

    async fn carry_out(&self, order: Order) -> anyhow::Result<()> {
        let inner = &self.0;
        match order {
            Order::Prompt { occurrence, cwd, remote, text, source, cause, .. } => {
                // The hub's conversation takes it, after whatever runs, and works where the
                // schedule was set: in that folder, or at that device's folder.
                let focus = inner.primary.focus_at(Some(&cwd), remote.as_ref());
                let prompt = Prompt {
                    occurrence: Some(occurrence),
                    source: Some(serde_json::to_value(source)?),
                    origin: Some(Origin::Timer),
                    cause: cause.map(|cause| cause.0),
                    focus: Some(focus),
                    ..Prompt::said(text)
                };
                let request = Request::new(None, Command::Prompt(prompt));
                anyhow::ensure!(inner.primary.thread().send(request), "the conversation is closed");
                Ok(())
            }
            Order::Resume(task) => {
                let Some(session) = task.session_path.clone() else {
                    anyhow::bail!("it ran without a saved session");
                };
                // The conversation takes up its own as it opens.
                let remote = task.remote.as_ref();
                if inner.primary.thread().session() == Some(task.session_id.as_str()) {
                    return Ok(());
                }
                // One job per session: it takes up every task that session left. The claim is
                // a guard, so the session is free again however the job ends: settled, failed,
                // panicked, or dropped mid-run (a later resume of it is never shut out).
                let Some(_claim) = SessionClaim::take(&self.0, &session) else {
                    return Ok(());
                };
                async {
                    let opened = SessionMode::Open(session.clone());
                    // A task at another device is taken up there, never with this computer's tools.
                    let runtime = match remote {
                        Some(remote) => self.runtime_at("resume", task.cwd.clone(), remote, opened).await?,
                        None => self.runtime("resume", task.cwd.clone(), opened).await?,
                    };
                    self.job(runtime, Role::Job { origin: "resume" }).await;
                    anyhow::Ok(())
                }
                .await
            }
        }
    }

    /// Run `runtime` as a job thread: wait for the runs the thread began by itself (the tasks its
    /// session left unfinished) to end, as the thread's typed records say (decision D128), and
    /// close it.
    async fn job(&self, runtime: Runtime, role: Role) {
        let thread = match Thread::start(runtime, role, &self.0.outlets) {
            Ok(thread) => Arc::new(thread),
            Err(error) => return crate::daemon::log(&format!("a job could not start: {error}")),
        };
        {
            let mut live = self.0.live.lock().unwrap();
            live.retain(|held| held.strong_count() > 0);
            live.push(Arc::downgrade(&thread));
        }
        // Watched before the records are let go, so the job is seen from its first record. The
        // tally is lossless (a flood of streamed records cannot hide a settlement, as it could on
        // the lagging record stream) and counts a settlement only after the pump has told its
        // notice, so closing the thread below never swallows it. A pump that stops, or a
        // refused command, ends the wait too: no more runs will settle.
        let mut tally = thread.tally();
        thread.release();
        let left = thread.resuming;
        let _ = tally.wait_for(|tally| tally.settled >= left || tally.refused || tally.ended).await;
        thread.close().await;
    }
}

/// One order counted in `Inner::running` until this is dropped, however its job ends.
struct Running(Arc<Inner>);

impl Running {
    fn count(inner: &Arc<Inner>) -> Running {
        inner.running.fetch_add(1, Ordering::SeqCst);
        Running(inner.clone())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
        self.0.settled.notify_waiters();
    }
}

/// A session a job holds in `Inner::sessions`, given back when this is dropped: on a panic or a
/// cancelled job future too.
struct SessionClaim<'a> {
    inner: &'a Inner,
    session: PathBuf,
}

impl<'a> SessionClaim<'a> {
    /// None when another job holds the session.
    fn take(inner: &'a Inner, session: &std::path::Path) -> Option<SessionClaim<'a>> {
        let taken = sessions(inner).insert(session.to_path_buf());
        taken.then(|| SessionClaim { inner, session: session.to_path_buf() })
    }
}

impl Drop for SessionClaim<'_> {
    fn drop(&mut self) {
        sessions(self.inner).remove(&self.session);
    }
}

/// The sessions jobs hold. A panic while the lock was held leaves the set as it was (each change
/// is one insert or remove), so a poisoned lock is still read: a release must never be skipped.
fn sessions(inner: &Inner) -> std::sync::MutexGuard<'_, HashSet<PathBuf>> {
    inner.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
    use nypi_core::ledger::{Ledger, TaskState};
    use nypi_core::outbox::Outbox;

    use super::*;

    /// Job runtimes on a scripted model, with sessions kept in `home`.
    fn faux_runtimes(home: &std::path::Path, faux: &FauxProvider) -> MakeRuntime {
        let (home, faux) = (home.to_path_buf(), faux.clone());
        Arc::new(move |cwd, session, pulses, place, handing_over| {
            let (home, faux) = (home.clone(), faux.clone());
            Box::pin(async move {
                Runtime::new(RuntimeOptions {
                    cwd,
                    pulses: Some(pulses),
                    place,
                    handing_over: Some(handing_over),
                    paths: Some(Paths { home }),
                    model: Some("faux/faux-1".into()),
                    extra_model: Some(faux_model()),
                    stream_fn: Some(faux.stream_fn()),
                    session,
                    ..Default::default()
                })
            })
        })
    }

    /// A hub's conversation that is never spoken to, for jobs that do not reach it.
    fn quiet_primary(home: &std::path::Path) -> Arc<PrimaryStream> {
        let work = home.join("hub");
        std::fs::create_dir_all(&work).unwrap();
        crate::daemon::tests::primary(crate::daemon::tests::runtime(home, &work, &FauxProvider::new(Vec::new())))
    }

    #[tokio::test]
    async fn a_job_that_cannot_start_is_told_to_the_owner() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        std::fs::write(home.path().join("settings.json"), r#"{ "notify": { "channels": [] } }"#).unwrap();
        let broken: MakeRuntime = Arc::new(|_, _, _, _, _| Box::pin(async { anyhow::bail!("no model is set up") }));
        let jobs = Jobs::new(paths.clone(), quiet_primary(home.path()), broken);
        let session = home.path().join("left.jsonl");
        std::fs::write(&session, "").unwrap();
        let ledger = Ledger::new(paths.ledger());
        let task = nypi_core::ledger::TaskId("t-left".into());
        ledger
            .append(&nypi_core::ledger::LedgerEvent::Created {
                task: task.clone(),
                at: chrono::Utc::now().to_rfc3339(),
                goal: "build the report".into(),
                prompt: "build the report".into(),
                owner: "lucia".into(),
                origin: "cli".into(),
                parent: None,
                session_id: "another".into(),
                session_path: Some(session),
                cwd: home.path().to_path_buf(),
                remote: None,
                pid: dead_pid(),
                pulse: None,
            })
            .unwrap();
        jobs.take(Order::Resume(Box::new(ledger.get(&task).unwrap())));
        tokio::time::timeout(std::time::Duration::from_secs(20), jobs.wait()).await.expect("it ended");
        let told = Outbox::new(paths.outbox()).load();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].text, "Failed: resuming task t-left could not run: no model is set up.");
        assert_eq!(jobs.running(), 0);
    }

    /// Decision D156: a settings file that stops reading drops none of the user's channels just
    /// when a failure is to be told. The notice goes where the last good read said, and the file
    /// is left as it is.
    #[tokio::test]
    async fn a_failure_is_told_on_the_channels_of_the_last_settings_that_read() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let received = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (mut request, mut buffer) = (Vec::new(), [0u8; 4096]);
            while !String::from_utf8_lossy(&request).contains("could not run") {
                let read = stream.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            String::from_utf8_lossy(&request).to_string()
        });
        let good = serde_json::json!({
            "notify": { "telegram": false, "channels": [{ "type": "webhook", "url": url, "format": "json" }] }
        });
        std::fs::write(paths.settings(), good.to_string()).unwrap();
        let broken: MakeRuntime = Arc::new(|_, _, _, _, _| Box::pin(async { anyhow::bail!("no model is set up") }));
        let jobs = Jobs::new(paths.clone(), quiet_primary(home.path()), broken);
        // A stray comma after the hub started.
        let stray = format!("{},", good);
        std::fs::write(paths.settings(), &stray).unwrap();
        let ledger = Ledger::new(paths.ledger());
        let task = nypi_core::ledger::TaskId("t-told".into());
        ledger
            .append(&nypi_core::ledger::LedgerEvent::Created {
                task: task.clone(),
                at: chrono::Utc::now().to_rfc3339(),
                goal: "build the report".into(),
                prompt: "build the report".into(),
                owner: "lucia".into(),
                origin: "cli".into(),
                parent: None,
                session_id: "another".into(),
                session_path: None,
                cwd: home.path().to_path_buf(),
                remote: None,
                pid: dead_pid(),
                pulse: None,
            })
            .unwrap();
        jobs.take(Order::Resume(Box::new(ledger.get(&task).unwrap())));
        tokio::time::timeout(std::time::Duration::from_secs(20), jobs.wait()).await.expect("it ended");
        let request = tokio::time::timeout(std::time::Duration::from_secs(20), received).await.unwrap().unwrap();
        assert!(request.contains("resuming task t-told could not run"), "{request}");
        assert_eq!(std::fs::read_to_string(paths.settings()).unwrap(), stray, "left as it was");
    }

    /// A dead process's id: a child that has exited and been reaped.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[tokio::test]
    async fn a_fired_prompt_joins_the_conversation_and_works_in_its_folder() {
        let home = tempfile::tempdir().unwrap();
        let site = home.path().join("site");
        std::fs::create_dir_all(&site).unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        // A fired prompt is the Principal's to decide (decision D85): here it has a worker check.
        let faux = crate::daemon::tests::planes(
            Vec::new(),
            crate::daemon::tests::starting(&["Check the links."]),
            vec![FauxResponse::text("Checked.\n\nDone: the links are fine.")],
        );
        let nodes = crate::nodes::Nodes::open(&paths);
        let threads =
            crate::daemon::tests::primary(crate::daemon::tests::routed(home.path(), home.path(), &faux, &nodes));
        // No job runtime is made: the hub's conversation is where it runs.
        let none: MakeRuntime =
            Arc::new(|_, _, _, _, _| Box::pin(async { anyhow::bail!("a job runtime was asked for") }));
        let jobs = Jobs::new(paths.clone(), threads.clone(), none);
        let mut hub = threads.bus().subscribe("test", &[]);
        let store = nypi_core::schedule::ScheduleStore::new(paths.schedules());
        let schedule = store
            .add(
                nypi_core::schedule::Trigger::At { at: "2000-01-01 09:00".into() },
                nypi_core::schedule::Action::Prompt { text: "check the links".into() },
                "user",
                &site,
                false,
            )
            .unwrap();
        let firing = store.due(chrono::Utc::now(), &mut Default::default()).await.pop().unwrap();
        let occurrence = store.record_fired(&firing).unwrap().unwrap();
        let fired = threads.bus().publish(
            PulseSource::Timer { schedule: schedule.clone() },
            None,
            nypi_core::pulse::PulsePayload::Triggered { schedule: schedule.clone(), text: "check the links".into() },
        );
        jobs.take(Order::Prompt {
            occurrence,
            schedule: schedule.clone(),
            cwd: site.clone(),
            remote: None,
            text: "check the links".into(),
            source: PulseSource::Timer { schedule: schedule.clone() },
            cause: Some(fired.clone()),
        });
        jobs.wait().await;
        // Handing it over is the job; the Principal has it done, and the owner is told.
        let ledger = Ledger::new(paths.ledger());
        for _ in 0..200 {
            if ledger.load().values().any(|task| task.state == TaskState::Done) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let tasks = ledger.load();
        let task = tasks.values().next().expect("the run is in the ledger");
        assert_eq!(task.state, TaskState::Done);
        assert!(task.spawned_by_activation.is_some(), "the Principal's activation started it: {task:?}");
        assert_eq!(task.cwd, nypi_core::protected::real_path(&site));
        for _ in 0..100 {
            if !Outbox::new(paths.outbox()).load().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(Outbox::new(paths.outbox()).load()[0].text, "Done: the links are fine.");

        // The task's first pulse is the Principal handing it out, and names the timer's firing,
        // which belongs to no thread, as its cause: one chain across the hub.
        let heard: Vec<_> = std::iter::from_fn(|| hub.try_recv()).collect();
        let started = heard
            .iter()
            .find(|pulse| matches!(pulse.payload, nypi_core::pulse::PulsePayload::Delegated { .. }))
            .expect("the task began with the Principal's hand-over");
        assert!(started.thread.is_some());
        assert_eq!(started.causation.as_ref(), Some(&fired));
        assert!(heard.iter().any(|pulse| pulse.id == fired && pulse.thread.is_none()));
        assert!(heard.iter().any(|pulse| matches!(pulse.payload, nypi_core::pulse::PulsePayload::RunSettled { .. })));
    }

    /// A session with one finished run (the first scripted response), and then a task its
    /// process died in the middle of.
    async fn left_unfinished(
        home: &std::path::Path,
        work: &std::path::Path,
        make: &MakeRuntime,
    ) -> (Ledger, TaskRecord) {
        use nypi_core::ledger::{LedgerEvent, new_task_id};
        let paths = Paths { home: home.to_path_buf() };
        let (session_id, session_path) = {
            let mut first = make(work.to_path_buf(), SessionMode::New, PulseBus::new(), None, HandingOver::default())
                .await
                .unwrap();
            let (events, _keep) = tokio::sync::mpsc::unbounded_channel();
            let job = nypi_core::runtime::Job::Prompt("start the report".into());
            first.run_job(&job, Default::default(), &events).await.unwrap();
            (first.session_id(), first.session_path())
        };
        let ledger = Ledger::new(paths.ledger());
        let task = new_task_id();
        let at = chrono::Utc::now().to_rfc3339();
        ledger
            .append(&LedgerEvent::Created {
                task: task.clone(),
                at: at.clone(),
                goal: "build the report".into(),
                prompt: "build the report".into(),
                owner: "lucia".into(),
                origin: "cli".into(),
                parent: None,
                session_id,
                session_path: Some(session_path),
                cwd: work.to_path_buf(),
                remote: None,
                pid: dead_pid(),
                pulse: None,
            })
            .unwrap();
        ledger
            .append(&LedgerEvent::State { task: task.clone(), at, state: TaskState::Running, note: String::new() })
            .unwrap();
        let interrupted = ledger.get(&task).unwrap();
        assert!(interrupted.is_interrupted());
        (ledger, interrupted)
    }

    /// Job runtimes from `make`, counting how many were asked for.
    fn counting(make: MakeRuntime, made: Arc<AtomicUsize>) -> MakeRuntime {
        Arc::new(move |cwd, session, pulses, place, handing_over| {
            made.fetch_add(1, Ordering::SeqCst);
            make(cwd, session, pulses, place, handing_over)
        })
    }

    #[tokio::test]
    async fn an_interrupted_task_is_taken_up_again_in_its_own_session_once() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let faux = FauxProvider::new(vec![
            FauxResponse::text("Started on it.\n\nDone: first part."),
            FauxResponse::text("Finished the report.\n\nDone: the report is built."),
        ]);
        let make = faux_runtimes(home.path(), &faux);
        let (ledger, interrupted) = left_unfinished(home.path(), work.path(), &make).await;
        let task = interrupted.id.clone();

        // The watchdog may hand the same session over twice before the first job has it open.
        let jobs = Jobs::new(paths.clone(), quiet_primary(home.path()), make);
        jobs.take(Order::Resume(Box::new(interrupted.clone())));
        jobs.take(Order::Resume(Box::new(interrupted)));
        tokio::time::timeout(std::time::Duration::from_secs(20), jobs.wait()).await.expect("the job settled");

        let resumed = ledger.get(&task).unwrap();
        assert_eq!(resumed.state, TaskState::Done, "{resumed:?}");
        assert_eq!(faux.requests().len(), 2, "the task ran once more, not twice");
        let told = Outbox::new(paths.outbox()).load();
        assert!(told.iter().any(|notice| notice.text == "Done: the report is built."), "{told:?}");
    }

    /// More streamed records than the record stream keeps (`BACKLOG`) come before the run's
    /// settlement: a reader of the record stream that does not keep up is told it lagged (the
    /// stream really did lose records), yet the job still sees its run end (the pump's tally
    /// loses nothing), closes, gives its session back, and the settlement's notice is in the
    /// outbox by then, because the pump counts a settlement only after telling it.
    #[tokio::test]
    async fn a_flood_of_streamed_records_cannot_hide_a_jobs_end() {
        use nypi_ai::providers::faux::FauxStep;
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        // Held until the record stream below is watched, so every record of the flood is sent
        // after it subscribed.
        let gate = Arc::new(Notify::new());
        let mut flood = vec![FauxStep::Hold(gate.clone())];
        flood.extend((0..crate::daemon::BACKLOG + 2000).map(|_| FauxStep::Text("·".into())));
        flood.push(FauxStep::Text("\n\nDone: the flood is through.".into()));
        let faux = FauxProvider::new(vec![
            FauxResponse::text("Started on it.\n\nDone: first part."),
            FauxResponse { steps: flood, stop_reason: nypi_ai::types::StopReason::Stop, error: None },
        ]);
        let make = faux_runtimes(home.path(), &faux);
        let (ledger, interrupted) = left_unfinished(home.path(), work.path(), &make).await;
        let jobs = Jobs::new(paths.clone(), quiet_primary(home.path()), make);
        jobs.take(Order::Resume(Box::new(interrupted.clone())));

        // The job's thread is up and its run holds the model's answer: its record stream is
        // watched by a reader that reads nothing until the job is over.
        let mut records = None;
        for _ in 0..800 {
            let thread = jobs.0.live.lock().unwrap().iter().find_map(std::sync::Weak::upgrade);
            if let Some(thread) = thread.filter(|_| faux.requests().len() >= 2) {
                records = Some(thread.records());
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let mut records = records.expect("the job is under way");
        assert!(sessions(&jobs.0).contains(interrupted.session_path.as_ref().unwrap()));
        gate.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(60), jobs.wait()).await.expect("the job closed");

        assert!(
            matches!(records.try_recv(), Err(tokio::sync::broadcast::error::TryRecvError::Lagged(lost)) if lost > 0),
            "the record stream lost records to the flood"
        );
        assert!(sessions(&jobs.0).is_empty(), "the session was given back");
        assert_eq!(ledger.get(&interrupted.id).unwrap().state, TaskState::Done);
        let told = Outbox::new(paths.outbox()).load();
        assert!(told.iter().any(|notice| notice.text == "Done: the flood is through."), "{told:?}");
    }

    /// A job dropped mid-run (its future cancelled, as a hub shutting down does) gives its
    /// session back: the next resume of that session opens a runtime of its own instead of being
    /// taken for a duplicate.
    #[tokio::test]
    async fn a_job_dropped_mid_run_gives_its_session_back() {
        use nypi_ai::providers::faux::FauxStep;
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let gate = Arc::new(Notify::new());
        let faux = FauxProvider::new(vec![
            FauxResponse::text("Started on it.\n\nDone: first part."),
            FauxResponse {
                steps: vec![FauxStep::Hold(gate)],
                stop_reason: nypi_ai::types::StopReason::Stop,
                error: None,
            },
        ]);
        faux.push(FauxResponse::text("Done: taken up again."));
        let made = Arc::new(AtomicUsize::new(0));
        let make = counting(faux_runtimes(home.path(), &faux), made.clone());
        let (_ledger, interrupted) = left_unfinished(home.path(), work.path(), &make).await;
        made.store(0, Ordering::SeqCst);
        let session = interrupted.session_path.clone().unwrap();
        let jobs = Jobs::new(paths.clone(), quiet_primary(home.path()), make);

        let order = Order::Resume(Box::new(interrupted.clone()));
        let first = tokio::spawn({
            let jobs = jobs.clone();
            async move { jobs.carry_out(order).await }
        });
        // Mid-run: the resumed run has asked the model, which holds its answer.
        for _ in 0..400 {
            if faux.requests().len() >= 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(faux.requests().len(), 2, "the job is under way");
        assert!(sessions(&jobs.0).contains(&session));
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        assert!(sessions(&jobs.0).is_empty(), "the dropped job gave its session back");

        let again = jobs.carry_out(Order::Resume(Box::new(interrupted)));
        tokio::time::timeout(std::time::Duration::from_secs(20), again).await.expect("not shut out").unwrap();
        assert_eq!(made.load(Ordering::SeqCst), 2, "the second resume opened the session again");
        assert!(sessions(&jobs.0).is_empty());
    }

    /// A job that panics is counted out and gives its session back, so the hub's accounting
    /// stays true and the session can be taken up again.
    #[tokio::test]
    async fn a_job_that_panics_gives_its_session_and_count_back() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let panicking: MakeRuntime =
            Arc::new(|_, _, _, _, _| Box::pin(async { panic!("a job's runtime could not be made") }));
        let jobs = Jobs::new(paths.clone(), quiet_primary(home.path()), panicking);
        let session = home.path().join("left.jsonl");
        std::fs::write(&session, "").unwrap();
        let ledger = Ledger::new(paths.ledger());
        let task = nypi_core::ledger::TaskId("t-panics".into());
        ledger
            .append(&nypi_core::ledger::LedgerEvent::Created {
                task: task.clone(),
                at: chrono::Utc::now().to_rfc3339(),
                goal: "build the report".into(),
                prompt: "build the report".into(),
                owner: "lucia".into(),
                origin: "cli".into(),
                parent: None,
                session_id: "another".into(),
                session_path: Some(session),
                cwd: home.path().to_path_buf(),
                remote: None,
                pid: dead_pid(),
                pulse: None,
            })
            .unwrap();
        jobs.take(Order::Resume(Box::new(ledger.get(&task).unwrap())));
        tokio::time::timeout(std::time::Duration::from_secs(20), jobs.wait()).await.expect("counted out");
        assert_eq!(jobs.running(), 0);
        assert!(sessions(&jobs.0).is_empty(), "the panicked job gave its session back");
    }
}
