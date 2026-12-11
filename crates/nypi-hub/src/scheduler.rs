//! Runs timers and condition triggers (nypi-core/src/schedule.rs) and the `nypi schedule`
//! command. The scheduler is a module of the hub, and only the hub runs it (decision D153): it
//! checks the schedules every 30 s, and one that came due while no hub ran fires once the hub is
//! back. A firing is recorded before it is acted on, so a crash can lose a firing but never repeat
//! one. A notice goes to the interfaces and the notification channels. A prompt is handed to the
//! hub as an order (jobs.rs), for its conversation, where it is the Principal's to decide and chat
//! says what comes of it (decisions D85, D152). The scheduler starts no review of Lucia's own:
//! when a Global Duty Review is due is the Principal's to know (decision D145,
//! nypi-core/src/global_review.rs).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use nypi_core::config::{KeptSettings, Paths};
use nypi_core::inspector::{Alert, AlertLevel, Inspector};
use nypi_core::prompt_book::PromptBook;
use nypi_core::pulse::{PulseBus, PulsePayload, PulseSource};
use nypi_core::schedule::{Action, CommandWhen, Firing, ScheduleEvent, ScheduleStore, Trigger};

use crate::jobs::{Jobs, Order};
use crate::notify::{self, Notice, Notifier};

pub const CHECK_EVERY: Duration = Duration::from_secs(30);

/// What a round came to: what to tell the user, and what the hub is to carry out.
#[derive(Debug, Default)]
pub struct Round {
    pub reports: Vec<(AlertLevel, String)>,
    pub orders: Vec<Order>,
}

/// Check the schedules in the background for as long as the hub runs. What fires is told to the
/// interfaces and goes through the outbox to the channels; what is to be done goes to `jobs`. A
/// command condition set at a folder on another device is checked there (decision D80).
pub fn spawn(
    paths: Paths,
    inspector: Arc<Inspector>,
    notifier: Option<Notifier>,
    bus: PulseBus,
    jobs: Jobs,
    devices: Option<Arc<dyn nypi_core::place::DeviceLookup>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut checked = BTreeMap::new();
        // Held for as long as the hub runs: a settings file that stops reading keeps the last
        // good read, the sandbox's included (decision D156).
        let kept = KeptSettings::home(&paths);
        let mut interval = tokio::time::interval(CHECK_EVERY);
        loop {
            interval.tick().await;
            let round = run_once(&paths, &kept, &mut checked, Some(&bus), devices.clone());
            let round = tokio::time::timeout(crate::watchdog::ROUND_LIMIT, round).await.unwrap_or_default();
            for (level, message) in round.reports {
                inspector.alert(Alert::new(level, message.clone()));
                let notice = Notice { source: "scheduler", level, text: &message, task: None, shown_in: None };
                notify::post(&paths, notifier.as_ref(), notice).await;
            }
            for order in round.orders {
                jobs.take(order);
            }
        }
    })
}

/// One round: fire what is due.
async fn run_once(
    paths: &Paths,
    kept: &KeptSettings,
    checked: &mut BTreeMap<String, chrono::DateTime<Utc>>,
    bus: Option<&PulseBus>,
    devices: Option<Arc<dyn nypi_core::place::DeviceLookup>>,
) -> Round {
    // A command condition was written by the agent and runs here unattended: under the tool
    // sandbox, built from the user's own settings (never a project's).
    let settings = kept.now(|why| crate::daemon::log(&format!("warning: {why}")));
    let protected = nypi_core::protected::Protected::new(paths, &settings.env_files);
    let (sandbox, _) = nypi_core::sandbox::Sandbox::detect(&settings.sandbox, &protected);
    let store = ScheduleStore::new(paths.schedules()).sandboxed(sandbox).with_devices(devices);
    let mut reports = Vec::new();
    let mut orders = Vec::new();
    for firing in store.due(Utc::now(), checked).await {
        if let Err(error) = store.record_fired(&firing) {
            reports.push((AlertLevel::Error, format!("Could not record schedule {}: {error}", firing.schedule.id)));
            continue;
        }
        // Said on the hub's bus: the run it leads to, in whichever thread, names it as its cause.
        let fired = bus.map(|bus| {
            bus.publish(
                source(&firing),
                None,
                PulsePayload::Triggered {
                    schedule: firing.schedule.id.clone(),
                    text: firing.schedule.action.text().to_string(),
                },
            )
        });
        match &firing.schedule.action {
            Action::Notify { text } => reports.push((AlertLevel::Notice, format!("⏰ {text}"))),
            // The conversation takes it: what comes of it is chat's to say, so nothing is posted
            // beside it.
            Action::Prompt { .. } => {
                let (cwd, prompt) = prompt_of(paths, &firing.schedule);
                let schedule = firing.schedule.id.clone();
                let remote = firing.schedule.remote.clone();
                let source = source(&firing);
                orders.push(Order::Prompt { schedule, cwd, remote, text: prompt, source, cause: fired });
            }
        }
    }
    Round { reports, orders }
}

pub fn source(firing: &Firing) -> PulseSource {
    if firing.schedule.trigger.is_condition() {
        PulseSource::Condition { condition: firing.schedule.id.clone() }
    } else {
        PulseSource::Timer { schedule: firing.schedule.id.clone() }
    }
}

/// The prompt a fired schedule runs, saying where it came from (`scheduled-task`, the user's own
/// version when they saved one), and the folder it runs in.
fn prompt_of(paths: &Paths, schedule: &nypi_core::schedule::Schedule) -> (std::path::PathBuf, String) {
    let set = schedule.created.get(..16).unwrap_or_default().replace('T', " ");
    let prompt = PromptBook::new(paths).render(
        "scheduled-task",
        &[
            ("trigger", schedule.trigger.describe().as_str()),
            ("by", &schedule.by),
            ("set", &set),
            ("text", schedule.action.text()),
        ],
    );
    (schedule.cwd.clone(), prompt)
}

pub fn list(paths: &Paths, all: bool) -> anyhow::Result<i32> {
    let store = ScheduleStore::new(paths.schedules());
    let schedules = if all { store.load_all() } else { store.active() };
    if schedules.is_empty() {
        crate::outln!(
            "Nothing is scheduled. Ask Lucia (\"remind me at 9 to ...\"), or: nypi schedule add --at \"2026-11-02 09:00\" --notify \"...\""
        );
        return Ok(0);
    }
    for s in schedules {
        let fired = s
            .last_fired
            .as_deref()
            .map(|t| format!(", fired {}×, last {}", s.fired, t.get(..16).unwrap_or_default()))
            .unwrap_or_default();
        let finished = if s.finished { " [finished]" } else { "" };
        crate::outln!("{}{finished}{fired}", nypi_core::tools::schedule::line(&s));
    }
    Ok(0)
}

pub struct AddArgs {
    pub at: Option<String>,
    pub every: Option<u64>,
    pub daily: Option<String>,
    pub weekdays: Vec<String>,
    pub when_file: Option<String>,
    pub when_command: Option<String>,
    pub changes: bool,
    pub notify: Option<String>,
    pub prompt: Option<String>,
    pub repeat: bool,
}

pub fn add(paths: &Paths, cwd: &std::path::Path, args: AddArgs) -> anyhow::Result<i32> {
    let triggers = [
        args.at.map(|at| Trigger::At { at }),
        args.every.map(|minutes| Trigger::Every { minutes }),
        args.daily.map(|time| Trigger::Daily { time, weekdays: args.weekdays.clone() }),
        args.when_file.map(|path| Trigger::FileChanged { path }),
        args.when_command.map(|command| Trigger::Command {
            command,
            every_minutes: 5,
            when: if args.changes { CommandWhen::Changes } else { CommandWhen::Succeeds },
        }),
    ];
    let mut triggers: Vec<Trigger> = triggers.into_iter().flatten().collect();
    if triggers.len() != 1 {
        anyhow::bail!("give exactly one of --at, --every, --daily, --when-file, --when-command");
    }
    let action = match (args.notify, args.prompt) {
        (Some(text), None) => Action::Notify { text },
        (None, Some(text)) => Action::Prompt { text },
        _ => anyhow::bail!("give exactly one of --notify or --prompt"),
    };
    let trigger = triggers.remove(0);
    let id = ScheduleStore::new(paths.schedules()).add(trigger.clone(), action, "user", cwd, args.repeat)?;
    crate::outln!("Scheduled {id}: {}. The hub checks every 30 s.", trigger.describe());
    Ok(0)
}

pub fn cancel(paths: &Paths, id: &str) -> anyhow::Result<i32> {
    let store = ScheduleStore::new(paths.schedules());
    match store.get(id) {
        Some(s) if !s.finished => {
            store.append(&ScheduleEvent::Cancelled {
                id: id.into(),
                at: nypi_core::memory::now(),
                by: "user".into(),
            })?;
            crate::outln!("Cancelled {id}.");
            Ok(0)
        }
        Some(_) => {
            crate::errln!("{id} already finished.");
            Ok(1)
        }
        None => {
            crate::errln!("No schedule {id}.");
            Ok(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_due_notice_fires_once() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let store = ScheduleStore::new(paths.schedules());
        let past = (Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
        let id = store
            .add(
                Trigger::At { at: past },
                Action::Notify { text: "Call the dentist".into() },
                "user",
                home.path(),
                false,
            )
            .unwrap();
        let bus = PulseBus::new();
        let mut triggered = bus.subscribe("test", &[nypi_core::pulse::PulseKind::Triggered]);

        let mut checked = BTreeMap::new();
        let round = run_once(&paths, &KeptSettings::home(&paths), &mut checked, Some(&bus), None).await;
        assert_eq!(round.reports, [(AlertLevel::Notice, "⏰ Call the dentist".to_string())]);
        assert!(round.orders.is_empty(), "a notice is nothing to carry out");
        let pulse = triggered.try_recv().unwrap();
        assert_eq!(pulse.source, PulseSource::Timer { schedule: id.clone() });
        assert!(
            run_once(&paths, &KeptSettings::home(&paths), &mut checked, Some(&bus), None).await.reports.is_empty(),
            "recorded, so never twice"
        );
        assert!(store.get(&id).unwrap().finished);
    }

    #[tokio::test]
    async fn a_due_prompt_is_handed_over_as_an_order_and_no_process_is_started() {
        let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        let store = ScheduleStore::new(paths.schedules());
        let past = (Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
        let action = Action::Prompt { text: "run the backup".into() };
        let id = store.add(Trigger::At { at: past }, action, "user", work.path(), false).unwrap();

        let round = run_once(&paths, &KeptSettings::home(&paths), &mut BTreeMap::new(), None, None).await;
        assert!(round.reports.is_empty(), "the conversation says what comes of it: {:?}", round.reports);
        let [Order::Prompt { schedule, cwd, text, source, cause: None, .. }] = round.orders.as_slice() else {
            panic!("one prompt to carry out: {:?}", round.orders)
        };
        assert_eq!((schedule, cwd.as_path()), (&id, work.path()));
        assert!(text.starts_with("This task was scheduled") && text.ends_with("run the backup"), "{text}");
        assert_eq!(*source, PulseSource::Timer { schedule: id.clone() });
        assert!(!home.path().join("run").join("schedules").exists(), "no log of a helper process");
    }

    /// Decisions D136, D152, D153: a fired prompt is the Principal's in the hub's conversation,
    /// so no notice says it started (D85); a schedule's own notice is still told.
    #[tokio::test]
    async fn no_notice_says_a_prompt_started() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let store = ScheduleStore::new(paths.schedules());
        let set = |action: Action| {
            let past = (Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
            store.add(Trigger::At { at: past }, action, "user", home.path(), false).unwrap();
        };
        set(Action::Prompt { text: "run the backup".into() });
        set(Action::Notify { text: "Call the dentist".into() });
        let round = run_once(&paths, &KeptSettings::home(&paths), &mut BTreeMap::new(), None, None).await;
        assert_eq!(round.reports, [(AlertLevel::Notice, "⏰ Call the dentist".to_string())]);
        assert!(matches!(round.orders.as_slice(), [Order::Prompt { .. }]), "still carried out: {:?}", round.orders);
    }

    /// Decision D136: the words around a fired prompt are the user's to change, from the next
    /// firing on.
    #[tokio::test]
    async fn a_fired_prompt_is_worded_by_the_users_own_version() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let own = "Fired: {{trigger}}; {{by}}; {{set}}.\n\n{{text}}";
        PromptBook::new(&paths).save("scheduled-task", own).unwrap();
        let past = (Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
        let action = Action::Prompt { text: "run the backup, {{by}}".into() };
        let store = ScheduleStore::new(paths.schedules());
        store.add(Trigger::At { at: past }, action, "Lucia", home.path(), false).unwrap();
        let round = run_once(&paths, &KeptSettings::home(&paths), &mut BTreeMap::new(), None, None).await;
        let [Order::Prompt { text, .. }] = round.orders.as_slice() else { panic!("{:?}", round.orders) };
        assert!(text.starts_with("Fired: ") && text.contains("; Lucia; "), "{text}");
        assert!(text.ends_with("\n\nrun the backup, {{by}}"), "the schedule's own text is put in as it is: {text}");
    }

    /// A command condition set at a folder on another device is run by that device's node, in
    /// that folder, and is left alone while the device is away.
    #[tokio::test]
    async fn a_command_condition_set_at_a_device_is_checked_on_that_device() {
        use nypi_core::place::{DeviceFolder, DeviceInfo, DeviceLookup};
        use nypi_core::schedule::{Action, CommandWhen, Trigger};
        struct One(Arc<dyn nypi_node::NodeLink>, std::sync::atomic::AtomicBool);
        impl DeviceLookup for One {
            fn devices(&self) -> Vec<DeviceInfo> {
                Vec::new()
            }
            fn node(&self, device: &str) -> Result<Arc<dyn nypi_node::NodeLink>, String> {
                match device == "mini" && !self.1.load(std::sync::atomic::Ordering::SeqCst) {
                    true => Ok(self.0.clone()),
                    false => Err(format!("{device} is not connected")),
                }
            }
        }
        let (home, mini_home, site) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let paths = Paths { home: home.path().to_path_buf() };
        std::fs::write(mini_home.path().join("settings.json"), r#"{ "sandbox": "off" }"#).unwrap();
        let mini =
            nypi_core::device::this_computer(&Paths { home: mini_home.path().to_path_buf() }, Some("mini")).unwrap();
        let devices = Arc::new(One(Arc::new(mini), std::sync::atomic::AtomicBool::new(false)));
        let lookup = || Some(devices.clone() as Arc<dyn DeviceLookup>);
        let remote = DeviceFolder { device: "mini".into(), folder: site.path().display().to_string() };
        let trigger =
            Trigger::Command { command: "test -f ready.flag".into(), every_minutes: 1, when: CommandWhen::Succeeds };
        let action = Action::Notify { text: "the build on mini is ready".into() };

        // A store that reaches no device does not take it: it would be checked in the wrong place.
        let plain = ScheduleStore::new(paths.schedules());
        let refused = plain.add_at(trigger.clone(), action.clone(), "Lucia", home.path(), Some(&remote), false);
        assert!(refused.unwrap_err().to_string().contains("checked on the hub's computer"));
        let store = ScheduleStore::new(paths.schedules()).with_devices(lookup());
        let id = store.add_at(trigger, action, "Lucia", home.path(), Some(&remote), false).unwrap();
        let watched = Trigger::FileChanged { path: "ready.flag".into() };
        let notify = Action::Notify { text: "x".into() };
        assert!(store.add_at(watched, notify, "Lucia", home.path(), Some(&remote), false).is_err());

        let mut checked = BTreeMap::new();
        // Not there yet, as mini's own folder says (the file exists on this side under no name).
        let round = run_once(&paths, &KeptSettings::home(&paths), &mut checked, None, lookup()).await;
        assert!(round.reports.is_empty(), "{:?}", round.reports);
        assert!(store.get(&id).unwrap().observed.unwrap().starts_with("failed"));

        // While mini is away nothing is observed, and what was last seen stays.
        devices.1.store(true, std::sync::atomic::Ordering::SeqCst);
        std::fs::write(site.path().join("ready.flag"), "").unwrap();
        checked.clear();
        assert!(run_once(&paths, &KeptSettings::home(&paths), &mut checked, None, lookup()).await.reports.is_empty());
        assert!(store.get(&id).unwrap().observed.unwrap().starts_with("failed"));

        // Back, and the file is there on mini: the schedule fires.
        devices.1.store(false, std::sync::atomic::Ordering::SeqCst);
        checked.clear();
        let round = run_once(&paths, &KeptSettings::home(&paths), &mut checked, None, lookup()).await;
        assert!(
            round.reports.iter().any(|(_, text)| text.contains("the build on mini is ready")),
            "{:?}; last observed {:?}",
            round.reports,
            store.get(&id).map(|schedule| (schedule.observed, schedule.fired))
        );
    }

    /// Decision D145: the scheduler starts no review of Lucia's own, whatever the settings say,
    /// the older engines' included. When one is due is the Principal's to know.
    #[tokio::test]
    async fn no_round_starts_a_review() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().to_path_buf() };
        let files = [
            r#"{}"#,
            r#"{ "globalReview": { "enabled": true } }"#,
            r#"{ "dmn": { "enabled": true, "idleMinutes": 1 }, "goals": { "reviewEveryHours": 1 } }"#,
        ];
        for file in files {
            std::fs::write(paths.settings(), file).unwrap();
            let round = run_once(&paths, &KeptSettings::home(&paths), &mut BTreeMap::new(), None, None).await;
            assert!(round.orders.is_empty() && round.reports.is_empty(), "{file}: {round:?}");
        }
        assert!(!paths.dmn_passes().exists(), "and nothing was recorded as a pass");
    }
}
