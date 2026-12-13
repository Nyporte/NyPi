//! The briefing pack (decision D88): what the Principal is handed before an activation's first
//! model call, looked up by what woke it, by words, without waiting. The owner's request gets
//! the matching campaign's plan whole, the matching chunks of entity notes with the notes one
//! link away, what is remembered, and the assets it names by handle; a task's review gets the
//! plan of the goal its task served, the task's findings, and the last chat turns; a Global Duty
//! Review gets its own material, each thing once (decision D149): the tasks not at work, the
//! commitments in memory, the vault's inbox and upkeep, and the reviews before it.

use std::sync::Arc;

use nypi_core::briefing::{Sources, pack};
use nypi_core::config::Paths;
use nypi_core::principal::{Settled, Trigger};
use nypi_core::task_pool::TaskBrief;
use nypi_vault::vault::WriteMode;

fn home() -> (tempfile::TempDir, Paths, Arc<nypi_vault::store::VaultStore>) {
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().to_path_buf() };
    let vault = nypi_vault::store::VaultStore::open(&paths.vault(), None).unwrap();
    std::fs::write(
        paths.goals(),
        "## Short term\n- [ ] Launch the Atlas shop · due: 2026-12-01 · vault: 10-projects/atlas-shop <!-- g-a71a50 -->\n",
    )
    .unwrap();
    vault
        .write(
            "10-projects/atlas-shop/plan.md",
            "# Atlas shop\n\n## Workstreams & Milestones\n- [~] the checkout page\n- [!] the domain (the owner pays)\n",
            WriteMode::Replace,
        )
        .unwrap();
    vault
        .write(
            "30-entities/atlas.md",
            "# Atlas\n\n## Renewal\nThe Atlas contract renews on 2027-03-01; see [[stripe]].\n\n## History\nSigned in 2024.\n",
            WriteMode::Replace,
        )
        .unwrap();
    vault.write("30-entities/stripe.md", "# Stripe\n\nPayments for [[atlas]].\n", WriteMode::Replace).unwrap();
    (home, paths, vault)
}

#[test]
fn the_owners_request_is_briefed_with_its_plan_notes_memories_and_assets() {
    let (_home, paths, vault) = home();
    let store = Arc::new(nypi_vault::episodic::MemoryStore::new(paths.memory()));
    store
        .add(nypi_vault::episodic::NewMemory {
            text: "The owner wants the Atlas checkout in euros".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .add(nypi_vault::episodic::NewMemory {
            text: "Atlas: a painful dispute".into(),
            sensitive: true,
            ..Default::default()
        })
        .unwrap();
    let valve =
        nypi_core::valve::MemoryValve::new(store, None, Default::default(), nypi_core::valve::ValveSettings::default());
    nypi_vault::assets::AssetRegistry::new(paths.assets())
        .upsert(nypi_vault::assets::AssetChange {
            kind: Some(nypi_vault::assets::AssetKind::Account),
            name: Some("Atlas billing".into()),
            identifier: Some("billing@atlas.example".into()),
            secret_refs: Some(vec!["cred://atlas/billing".into()]),
            ..Default::default()
        })
        .unwrap();
    let sources = Sources { paths: &paths, vault: Some(&vault), valve: Some(&valve) };
    // The pack is looked up by the user's own words (decision D114), not by the line-long topic.
    let trigger = Trigger::user_signal(
        "When does the Atlas contract renew, and is the shop's checkout ready?",
        "normal",
        "Owner: when does atlas renew?".into(),
        String::new(),
        None,
    );
    let Trigger::UserSignal { topic, .. } = &trigger else { unreachable!() };
    assert!(topic.chars().count() <= 81, "{topic}");
    let briefed = pack(&sources, &trigger, &[], None, chrono::Utc::now());
    let kinds: Vec<&str> = briefed.items.iter().map(|item| item.kind.as_str()).collect();
    assert_eq!(kinds, ["plan", "entity", "entity", "memory", "asset"], "{briefed:#?}");
    let plan = &briefed.items[0];
    assert_eq!(plan.path.as_deref(), Some("10-projects/atlas-shop/plan.md"));
    assert!(plan.text.contains("- [!] the domain (the owner pays)"), "the plan whole");
    let atlas = briefed.items.iter().find(|item| item.path.as_deref() == Some("30-entities/atlas.md")).unwrap();
    assert!(atlas.text.contains("renews on 2027-03-01") && !atlas.text.contains("Signed in 2024"), "the chunk only");
    assert_eq!(atlas.links, ["30-entities/stripe.md"], "the note one link away");
    let memory = &briefed.items[3].text;
    assert!(memory.contains("checkout in euros") && !memory.contains("dispute"), "nothing sensitive: {memory}");
    assert!(briefed.items[4].text.contains("cred://atlas/billing"));
    // Made from what is on disk and in memory, by words: no model, no network, no wait.
    assert!(briefed.took_ms < 200, "{} ms", briefed.took_ms);
    let shown = briefed.render().unwrap();
    assert!(
        shown.starts_with("<briefing_pack>\nLooked up for this activation in") && shown.ends_with("</briefing_pack>")
    );
    assert!(shown.contains("Linked: [[30-entities/stripe.md]]"), "{shown}");
}

#[test]
fn a_tasks_review_is_briefed_with_its_plan_its_findings_and_the_conversation() {
    let (_home, paths, vault) = home();
    std::fs::create_dir_all(paths.chat_turns().parent().unwrap()).unwrap();
    std::fs::write(
        paths.chat_turns(),
        format!(
            "{}\n",
            serde_json::json!({ "turnId": "c-1", "at": "2026-11-19T09:00:00Z", "origin": "userSay",
                                "userText": "is the checkout done?", "replyText": "A task is on it." })
        ),
    )
    .unwrap();
    let sources = Sources { paths: &paths, vault: Some(&vault), valve: None };
    let settled = Settled {
        task: "t-1".into(),
        ledger_task: None,
        round: 0,
        workspace: Some("10-workspaces/261119-checkout".into()),
        brief: TaskBrief { goal: Some("g-a71a50".into()), topic: "Build the checkout".into(), ..Default::default() },
        status_kind: nypi_core::status::StatusKind::Done,
        status: "Done: built".into(),
        answer: "Built it.".into(),
        evidence: String::new(),
        review_attempts: 0,
    };
    let dossier = nypi_core::evidence::Dossier {
        findings: Some("- Verified: the cart totals match [t2]".into()),
        ..Default::default()
    };
    let briefed = pack(&sources, &Trigger::TaskSettled(Box::new(settled)), &[dossier], None, chrono::Utc::now());
    let kinds: Vec<&str> = briefed.items.iter().map(|item| item.kind.as_str()).collect();
    assert_eq!(kinds, ["plan", "findings", "conversation"], "{briefed:#?}");
    assert!(briefed.items[2].text.contains("User: is the checkout done?\nYou: A task is on it."));
}

/// A Global Duty Review's pack (decisions D145, D149) is the one place its own material is put
/// together, as items of a kind each: the tasks not at work now, the commitments in memory, the
/// vault's inbox and its upkeep, and the reviews before it. It says nothing the radar above it
/// already holds (no goal, no schedule, no task at work), nothing sensitive, and each thing
/// once. There is no budget to show: no day's limit holds a review back (decision D146).
#[test]
fn a_global_duty_review_is_briefed_with_its_own_material_each_thing_once() {
    use nypi_core::ledger::{Ledger, LedgerEvent, TaskId, TaskState};
    use nypi_core::memory::{MemoryKind, MemoryStore, NewMemory};
    use nypi_core::review_log::{Outcome, Pass, PassLog, Why, consolidate};
    let (_home, paths, vault) = home();
    let sources = Sources { paths: &paths, vault: Some(&vault), valve: None };
    let review = Trigger::Idle { why: "quiet".into(), digest: String::new() };
    let now = chrono::Utc::now();
    let kinds = |briefed: &nypi_core::briefing::BriefingPack| -> Vec<String> {
        briefed.items.iter().map(|item| item.kind.clone()).collect()
    };

    // A home where nothing happened yet: the first review is told only that it is the first.
    let nothing_yet = consolidate(&paths, 7, now);
    let briefed = pack(&sources, &review, &[], Some(&nothing_yet), now);
    assert_eq!(kinds(&briefed), ["reviews"], "{briefed:#?}");
    let said = &briefed.items[0].text;
    assert!(said.starts_with("It is ") && said.ends_with(" now. None yet: this is the first."), "{said}");

    vault.write("00-inbox/2611-invoice.md", "An invoice.", WriteMode::Replace).unwrap();
    let memories = MemoryStore::new(paths.memory());
    let remember = |kind: MemoryKind, text: &str, sensitive: bool| {
        memories.add(NewMemory { text: text.into(), kind, sensitive, ..Default::default() }).unwrap()
    };
    let promised = remember(MemoryKind::Commitment, "Promised the user the checkout by Friday.", false);
    remember(MemoryKind::Commitment, "Promised to call the clinic about the results.", true);
    remember(MemoryKind::Fact, "The shop sells maps.", false);
    let decided = remember(MemoryKind::Decision, "The checkout takes euros only.", false);
    let ledger = Ledger::new(paths.ledger());
    let task = |id: &str, pid: u32, state: TaskState, note: &str| {
        let (id, at) = (TaskId(id.into()), now.to_rfc3339());
        let created = LedgerEvent::Created {
            task: id.clone(),
            at: at.clone(),
            goal: format!("Work of {}", id.0),
            prompt: "p".into(),
            owner: "lucia".into(),
            origin: "principal".into(),
            parent: None,
            session_id: "s".into(),
            session_path: None,
            cwd: "/".into(),
            remote: None,
            pid,
            pulse: None,
        };
        ledger.append(&created).unwrap();
        ledger.append(&LedgerEvent::State { task: id, at, state, note: note.into() }).unwrap();
    };
    task("t-done", 0, TaskState::Done, "Done: built the cart.");
    task("t-blocked", 0, TaskState::BlockedOnUser, "Blocked: needs the user's card.");
    // At work in this very process: the radar's execution board has it, so the pack does not.
    task("t-atwork", std::process::id(), TaskState::Running, "");
    let reflections = nypi_core::reflection::reflections_dir(&paths);
    std::fs::create_dir_all(&reflections).unwrap();
    std::fs::write(
        reflections.join("2026-11-18-t-done.md"),
        "# Reflection\n\n## Lessons (added)\n- Test the cart first.\n",
    )
    .unwrap();

    // A pack only reads: without the upkeep whoever starts the review does, it says nothing of
    // the vault, and makes and moves nothing.
    let briefed = pack(&sources, &review, &[], None, now);
    assert_eq!(kinds(&briefed), ["tasks", "memory", "reviews"], "{briefed:#?}");

    let found = consolidate(&paths, 7, now);
    let briefed = pack(&sources, &review, &[], Some(&found), now);
    assert_eq!(kinds(&briefed), ["tasks", "memory", "inbox", "upkeep", "reviews"], "{briefed:#?}");
    let [tasks, memory, inbox, upkeep, reviews] = &briefed.items[..] else { unreachable!() };
    let lines: Vec<&str> = tasks.text.lines().collect();
    assert_eq!(lines.len(), 2, "{}", tasks.text);
    assert!(tasks.text.contains("- t-done done ") && tasks.text.contains("[principal]: Work of t-done (Done: built"));
    assert!(tasks.text.contains("- t-blocked blocked ") && !tasks.text.contains("t-atwork"), "{}", tasks.text);
    assert_eq!(
        memory.text,
        format!(
            "- {decided} [decision, {day}] The checkout takes euros only.\n\
             - {promised} [commitment, {day}] Promised the user the checkout by Friday.",
            day = now.format("%Y-%m-%d")
        ),
        "newest first, nothing sensitive, no plain fact"
    );
    assert_eq!((inbox.text.as_str(), inbox.path.as_deref()), ("- 00-inbox/2611-invoice.md", Some("00-inbox")));
    assert!(upkeep.text.starts_with("Your vault is yours to keep in order"), "{}", upkeep.text);
    assert!(upkeep.text.ends_with("Lessons from recent reflections (newest first):\n- Test the cart first."));
    assert!(!upkeep.text.contains("2611-invoice"), "the inbox is listed once: {}", upkeep.text);
    assert!(reviews.text.ends_with(" now. None yet: this is the first."), "{}", reviews.text);
    // Nothing of the radar's: the goal of this home and its plan are in no item.
    let shown = briefed.render().unwrap();
    for radars in ["g-a71a50", "Atlas shop", "the checkout page", "Schedules", "t-atwork"] {
        assert!(!shown.contains(radars), "{radars} is the radar's: {shown}");
    }
    assert_eq!(shown.matches("2611-invoice.md").count(), 1, "{shown}");
    assert!(shown.contains("### upkeep · keeping the vault in order\nYour vault is yours"), "{shown}");

    // What the reviews before it came to, and the last thing one had the user told.
    // Anchor at local noon so subtracting 30 minutes never crosses midnight.
    let review_now = now
        .with_timezone(&chrono::Local)
        .date_naive()
        .and_hms_opt(12, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .earliest()
        .unwrap()
        .with_timezone(&chrono::Utc);
    let log = PassLog::new(paths.dmn_passes());
    let earlier = (review_now - chrono::Duration::minutes(30)).to_rfc3339();
    let told = Pass {
        at: earlier,
        note: Some("The cart is built:\napply it or drop it.".into()),
        ..Pass::now(Why::Quiet, Outcome::Note)
    };
    log.append(&told).unwrap();
    log.append(&Pass { at: review_now.to_rfc3339(), ..Pass::now(Why::Periodic, Outcome::Nothing) }).unwrap();
    let briefed = pack(&sources, &review, &[], Some(&found), review_now);
    let said = &briefed.items.last().unwrap().text;
    let (first, second) = said.split_once('\n').expect("two lines");
    assert!(
        first.contains(" now. 2 so far today. The last one (") && first.ends_with(") found nothing to do."),
        "{said}"
    );
    assert!(second.starts_with("The last thing a review had the user told ("), "{said}");
    assert!(second.ends_with("), so you do not say it again: The cart is built: apply it or drop it."), "{said}");
}
