//! Delegation with the faux provider: the agent hands a task to a specialist, the delegation is
//! a child task, the call waits for its report, and the report comes back with a review
//! instruction (decision D129: one call, one report; no background, no race).

#[path = "fixtures/native.rs"]
mod native;

use nypi_ai::providers::faux::{FauxProvider, FauxResponse, faux_model};
use nypi_ai::{Message, text_of};
use nypi_core::config::Paths;
use nypi_core::ledger::{Ledger, TaskState};
use nypi_core::runtime::{Runtime, RuntimeOptions, SessionMode};
use nypi_core::specialist;
use serde_json::json;
use tokio::sync::mpsc;

fn runtime(home: &std::path::Path, work: &std::path::Path, faux: &FauxProvider) -> Runtime {
    native::enable(home, &["tasks"]);
    Runtime::new(RuntimeOptions {
        cwd: work.to_path_buf(),
        paths: Some(Paths { home: home.to_path_buf() }),
        model: Some("faux/faux-1".into()),
        extra_model: Some(faux_model()),
        stream_fn: Some(faux.stream_fn()),
        session: SessionMode::Ephemeral,
        ..Default::default()
    })
    .unwrap()
}

fn tool_result(messages: &[Message]) -> (String, bool) {
    messages
        .iter()
        .find_map(|m| match m {
            Message::ToolResult(r) => Some((text_of(&r.content), r.is_error)),
            _ => None,
        })
        .expect("a tool result")
}

#[tokio::test]
async fn a_native_specialist_runs_as_a_child_task_and_reports_back() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let dir = specialist::create(&paths, "analyst").unwrap();
    std::fs::write(
        dir.join("profile.json"),
        r#"{"kind":"native","description":"Analyses data carefully.","domain":"data","model":"faux/faux-1","tools":["read"]}"#,
    )
    .unwrap();
    std::fs::write(dir.join("instructions.md"), "Show your numbers.").unwrap();
    std::fs::write(work.path().join("data.txt"), "2 3").unwrap();
    // Requests run in order: the agent delegates, the specialist reads and answers citing what it
    // read, the agent reviews and cites the specialist's source and the delegation itself.
    let faux = FauxProvider::new(vec![
        FauxResponse::tool_call(
            "d1",
            "delegate",
            json!({ "specialist": "analyst", "task": "Sum the numbers in data.txt." }),
        ),
        FauxResponse::tool_call("r1", "read", json!({ "path": "data.txt" })),
        FauxResponse::text("The file holds 2 and 3 [t1], so the sum is 5.\n\nDone: summed the numbers."),
        FauxResponse::text(
            "The sum is 5 [t1], from data.txt [analyst:t1]; I made up [t7].\n\nDone: reviewed the analyst's sum.",
        ),
    ]);
    let mut runtime = runtime(home.path(), work.path(), &faux);
    assert!(
        runtime
            .agent
            .config
            .system_prompt
            .contains("<specialists>\n- analyst (native, data): Analyses data carefully.")
    );
    let prompt = &runtime.agent.config.system_prompt;
    assert!(prompt.contains("not to your own general tools (conduct rule 1)"), "{prompt}");
    let gap = prompt.lines().find(|line| line.trim_start().contains("   "));
    assert!(gap.is_none(), "no run of spaces inside a prompt line: {gap:?}");
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = runtime.prompt("What is 2 + 3? Ask the analyst.", &tx).await.unwrap();

    let (report, is_error) = tool_result(&outcome.new_messages);
    assert!(!is_error);
    assert!(report.starts_with("[t1] Specialist analyst finished task t-"), "{report}");
    assert!(report.contains("holds 2 and 3 [analyst:t1]"), "the specialist's references are renamed: {report}");
    assert!(
        report.contains("Sources cited by analyst (cite them as written):\n- [analyst:t1] read data.txt"),
        "{report}"
    );
    let kinds: Vec<&str> = outcome
        .citations
        .cited
        .iter()
        .map(|c| match c {
            nypi_core::citations::Citation::Tool { .. } => "tool",
            nypi_core::citations::Citation::Delegated { .. } => "delegated",
            nypi_core::citations::Citation::Unknown { .. } => "unknown",
        })
        .collect();
    assert_eq!(kinds, ["tool", "delegated", "unknown"]);
    assert!(outcome.citations.footer().unwrap().contains("[t7] matches no tool result"));
    assert!(report.contains("Done: summed the numbers.") && report.contains("Review this before you report it"));

    let requests = faux.requests();
    assert_eq!(requests.len(), 4);
    let nested = &requests[1];
    assert!(
        nested.system_prompt.contains("## Specialist: analyst") && nested.system_prompt.contains("Show your numbers.")
    );
    assert!(nested.tools.iter().all(|t| t.name != "delegate"), "specialists cannot delegate");
    assert!(nested.tools.iter().any(|t| t.name == "read"));
    assert!(requests[0].system_prompt.contains("Cite the results your claims rest on"));

    let ledger = Ledger::new(paths.ledger());
    let parent = outcome.task.unwrap();
    let child = ledger.load().into_values().find(|t| t.owner == "analyst").unwrap();
    assert_eq!((child.parent.as_ref(), child.state), (Some(&parent), TaskState::Done));
    let specialist = specialist::find(&paths, work.path(), "analyst").unwrap();
    assert!(specialist.experience().contains("Done: summed the numbers."));
}

/// A specialist that fails gives the call an error result; an older external profile is not on
/// the roster, and the call names who is.
#[tokio::test]
async fn a_failed_report_is_an_error_and_an_external_profile_is_not_on_the_roster() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    let dir = specialist::create(&paths, "builder").unwrap();
    std::fs::write(dir.join("profile.json"), r#"{"kind":"native","description":"Builds.","model":"faux/faux-1"}"#)
        .unwrap();
    let old = specialist::create(&paths, "cli").unwrap();
    std::fs::write(old.join("profile.json"), r#"{"kind":"external","command":["codex","exec","-"]}"#).unwrap();
    let faux = FauxProvider::new(vec![
        FauxResponse::tool_call("d1", "delegate", json!({ "specialist": "builder", "task": "Build it." })),
        FauxResponse::text("The compiler is missing.\n\nFailed: the build is broken."),
        FauxResponse::text("The builder could not build it.\n\nFailed: the build is broken; I will look at why."),
    ]);
    let mut runtime = runtime(home.path(), work.path(), &faux);
    assert!(!runtime.agent.config.system_prompt.contains("- cli ("), "an external profile is not offered");
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = runtime.prompt("Build the project with the builder.", &tx).await.unwrap();
    let (report, is_error) = tool_result(&outcome.new_messages);
    assert!(is_error, "a failed delegation is an error result");
    assert!(report.contains("Failed: the build is broken."), "{report}");
    assert!(!report.contains("Full log"), "no CLI log any more");

    let unknown = FauxProvider::new(vec![
        FauxResponse::tool_call("d1", "delegate", json!({ "specialist": "cli", "task": "x" })),
        FauxResponse::text("Done: noted."),
    ]);
    let mut runtime = self::runtime(home.path(), work.path(), &unknown);
    let outcome = runtime.prompt("Delegate.", &tx).await.unwrap();
    // The schema lists the specialists, so validation names the valid choices.
    let (text, is_error) = tool_result(&outcome.new_messages);
    assert!(is_error && text.contains("builder"), "{text}");
    let definition = unknown.requests()[0].tools.iter().find(|tool| tool.name == "delegate").cloned().unwrap();
    assert!(
        definition.parameters["properties"].get("race").is_none()
            && definition.parameters["properties"].get("wait").is_none()
    );
    assert!(definition.description.starts_with("Hand a task to a specialist and wait for its report."));
}

#[tokio::test]
async fn without_specialists_there_is_no_delegate_tool() {
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let runtime = runtime(home.path(), work.path(), &FauxProvider::new(vec![]));
    assert!(runtime.agent.config.tools.iter().all(|t| t.definition().name != "delegate"));
    assert!(!runtime.agent.config.system_prompt.contains("<specialists>"));
}

/// The Principal may start a task on a specialist (decision D129): the task's runtime is the
/// specialist's, with its instructions and tools, the task is the specialist's in the ledger,
/// and only an accepted round adds to the specialist's experience.
#[tokio::test]
async fn a_task_of_the_pool_may_be_a_specialists() {
    use nypi_core::pulse::PulseSource;
    use nypi_core::task_pool::{TaskBrief, TaskPool};
    use nypi_core::worker::WorkerEvent;
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().to_path_buf() };
    std::fs::write(
        home.path().join("settings.json"),
        r#"{ "sandbox": "off", "tasks": { "runnerOrder": ["native"] } }"#,
    )
    .unwrap();
    let dir = specialist::create(&paths, "analyst").unwrap();
    std::fs::write(dir.join("profile.json"), r#"{"kind":"native","description":"Analyses data.","tools":["read"]}"#)
        .unwrap();
    std::fs::write(dir.join("instructions.md"), "Show your numbers.").unwrap();
    let faux = FauxProvider::new(vec![
        FauxResponse::text("The sum is 5.\n\nDone: summed the numbers."),
        FauxResponse::text("Done: verified the revised total."),
    ]);
    let (worker, mut events) = nypi_core::worker::spawn(runtime(home.path(), work.path(), &faux));
    let pool = TaskPool::new(worker, 2, None);
    let brief =
        TaskBrief { instruction: "Sum 2 and 3.".into(), specialist: Some("analyst".into()), ..Default::default() };
    let begun = pool.start(brief, PulseSource::module("test"), None).await.unwrap();
    let outcome = loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(20), events.recv()).await.unwrap().unwrap();
        if let WorkerEvent::Settled { task: Some(task), outcome, .. } = event {
            assert_eq!(task, begun.task);
            break outcome.unwrap();
        }
    };
    assert_eq!(outcome.task.as_ref(), Some(&begun.task), "one id, in the pool and the ledger");
    let request = &faux.requests()[0];
    assert!(
        request.system_prompt.contains("## Specialist: analyst")
            && request.system_prompt.contains("Show your numbers.")
    );
    assert!(
        request.tools.iter().any(|tool| tool.name == "read") && !request.tools.iter().any(|tool| tool.name == "bash")
    );
    let task = Ledger::new(paths.ledger()).get(&begun.task).unwrap();
    assert_eq!(task.owner, "analyst");
    let review = pool.settled(&begun.task, &Ok(outcome)).unwrap();
    assert_eq!(review.task, begun.task);
    let profile = specialist::find(&paths, work.path(), "analyst").unwrap();
    assert!(profile.experience().is_empty(), "settlement is awaiting review");
    let (next, _) =
        pool.continue_task(&begun.task.0, "Verify the total", 2, PulseSource::module("test"), None).await.unwrap();
    let outcome = loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(20), events.recv()).await.unwrap().unwrap();
        if let WorkerEvent::Settled { outcome, .. } = event {
            break outcome;
        }
    };
    let revised = pool.settled(&begun.task, &outcome).unwrap();
    assert_eq!(revised.round, next);
    pool.accept_round(&begun.task.0, review.round);
    assert!(profile.experience().is_empty(), "the rejected round cannot teach or release its successor");
    pool.accept_round(&begun.task.0, next);
    let lessons = profile.experience();
    assert!(lessons.contains("verified the revised total") && !lessons.contains("summed the numbers"), "{lessons}");

    // An external profile cannot carry a task: the brief is refused with the way forward.
    let old = specialist::create(&paths, "cli").unwrap();
    std::fs::write(old.join("profile.json"), r#"{"kind":"external","command":["codex"]}"#).unwrap();
    let brief = TaskBrief { instruction: "x".into(), specialist: Some("cli".into()), ..Default::default() };
    let refused = pool.start(brief, PulseSource::module("test"), None).await.unwrap_err();
    assert!(refused.contains("tasks.acpAgents"), "{refused}");
}

/// A named specialist and the delegate tool consult the same live native policy as a regular task.
#[tokio::test]
async fn harness_only_policy_refuses_native_specialists_and_delegation() {
    use nypi_core::pulse::PulseSource;
    use nypi_core::task_pool::{TaskBrief, TaskPool};
    let (home, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let paths = Paths { home: home.path().into() };
    specialist::create(&paths, "analyst").unwrap();
    let faux = FauxProvider::new(vec![
        FauxResponse::tool_call("delegate", "delegate", json!({"specialist":"analyst","task":"Review the report."})),
        FauxResponse::text("Failed: the specialist cannot run."),
    ]);
    let mut parent = runtime(home.path(), work.path(), &faux);
    nypi_core::config::Settings::save_global(&paths, &["tasks", "runnerOrder"], json!(["agy", "codex"])).unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = parent.prompt("Ask the analyst to review.", &tx).await.unwrap();
    let (message, failed) = tool_result(&outcome.new_messages);
    assert!(failed && message.contains("native"), "{message}");
    let (worker, _events) = nypi_core::worker::spawn(parent);
    let pool = TaskPool::new(worker, 2, None);
    let brief =
        TaskBrief { instruction: "Review the report".into(), specialist: Some("analyst".into()), ..Default::default() };
    assert!(pool.start(brief, PulseSource::module("test"), None).await.is_err());
    assert!(Ledger::new(paths.ledger()).load().values().all(|task| task.owner != "analyst"));
    assert_eq!(faux.requests().len(), 2);
}
