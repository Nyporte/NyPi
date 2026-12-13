//! The approval gate after the guard (decision D109): the approval reviewer answers what is
//! plainly safe and part of the task; anything else, and any failure of the reviewer, is the
//! user's question, asked once under one id wherever it is shown (the approver, the board's
//! listener, a channel), answered by the first of them, and closed everywhere however the wait
//! ends (decision D70). While a review or a question is open the run counts as waiting, not stuck.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use nypi_agent::AgentEvent;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::Trail;
use super::alerts::{Alert, AlertLevel};
use super::policy::Ask;
use crate::guardian::{ApprovalOrigin, Guardian, ReviewInput, Verdict};

/// A tool call waiting for the user's decision. Answer with `approve` or `deny`; dropping it denies.
#[derive(Debug)]
pub struct ApprovalRequest {
    /// Names the request wherever it is shown, so any of them can answer it (decision D56).
    pub id: String,
    pub tool: String,
    /// The command, path, or arguments, shortened for display.
    pub summary: String,
    /// Why the policy wants approval.
    pub reason: String,
    /// A listener (the board) shows the request too and can answer it, so it may wait for an
    /// answer even where nobody attached can give one.
    pub listened: bool,
    respond: Responder,
}

/// What the approver hears: a call that waits, and the end of a wait, however it ended (the
/// approver's own answer, the board's, a timeout). Every interface showing the question learns
/// from `Closed` that it is gone, so an answer given on the board dismisses it everywhere.
#[derive(Debug)]
pub enum Approval {
    Asked(ApprovalRequest),
    Closed { id: String, approved: bool },
}

/// The answer to one request, shared by everyone who may give it; the first answer counts.
type Responder = Arc<Mutex<Option<oneshot::Sender<Decision>>>>;

struct Pending {
    tool: String,
    summary: String,
    reason: String,
    responder: Responder,
}

fn respond(responder: &Responder, decision: Decision) -> bool {
    match responder.lock().unwrap().take() {
        Some(sender) => sender.send(decision).is_ok(),
        None => false,
    }
}

/// Approval requests as they come and go, for a listener such as the board (decision D56).
#[derive(Clone, Debug)]
pub enum ApprovalEvent {
    Waiting { id: String, tool: String, summary: String, reason: String },
    Closed { id: String },
}

/// Compact hexadecimal ids that identify an Inspector question at every interface.
const ID_LENGTH: usize = 12;
/// A copied reference has a distinct namespace from Telegram's historical per-run numbers.
const REFERENCE_PREFIX: &str = "id-";

impl ApprovalRequest {
    /// The stable, copyable reference displayed for this Inspector question.
    pub fn reference(id: &str) -> String {
        format!("#{REFERENCE_PREFIX}{id}")
    }

    /// Read the candidate following a reference marker. The caller can reject a malformed target.
    pub fn reference_target(word: &str) -> Option<&str> {
        word.strip_prefix('#').unwrap_or(word).strip_prefix(REFERENCE_PREFIX)
    }

    /// Recognize an Inspector id after its question closes, including in a typed denial with a reason.
    pub fn is_id(word: &str) -> bool {
        word.len() == ID_LENGTH && word.bytes().all(|byte| byte.is_ascii_hexdigit())
    }

    pub fn approve(self) {
        respond(&self.respond, Decision::Approve);
    }

    /// False once the request was answered elsewhere, or the Inspector stopped waiting.
    pub fn is_waiting(&self) -> bool {
        self.respond.lock().unwrap().as_ref().is_some_and(|sender| !sender.is_closed())
    }

    /// Deny, optionally with the user's explanation, which the agent is shown.
    pub fn deny(self, reason: Option<String>) {
        respond(&self.respond, Decision::Deny(reason));
    }

    /// One-paragraph description for prompts in any front end.
    pub fn describe(&self) -> String {
        format!("{}: {}\nWhy approval is needed: {}", self.tool, self.summary, self.reason)
    }
}

#[derive(Debug)]
pub(super) enum Decision {
    Approve,
    Deny(Option<String>),
}

/// The answer to an approval request from outside NyPi's own tool loop (decision D109).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalDecision {
    Approve,
    /// Refused, with what the asking agent is told.
    Deny(String),
}

/// Tool calls remembered for the approval reviewer's view of what led to a request.
const RECENT_STEPS: usize = 8;

/// The questions of one Inspector: who is asked, what waits, and what the reviewer is shown.
pub(super) struct ApprovalGate {
    timeout: Duration,
    approver: Mutex<Option<mpsc::UnboundedSender<Approval>>>,
    /// Requests waiting for an answer, by id, so a listener can answer them too.
    pending: Mutex<HashMap<String, Pending>>,
    listener: Mutex<Option<mpsc::UnboundedSender<ApprovalEvent>>>,
    /// Answers what is plainly safe before the user is asked (decision D109).
    guardian: RwLock<Option<Arc<Guardian>>>,
    /// The task of the run under way, as the reviewer is shown it.
    task_context: Mutex<String>,
    /// The run's last tool calls, oldest first, as the reviewer is shown them.
    recent: Mutex<VecDeque<String>>,
    /// Reviews under way: a run waiting on the reviewer is not stuck either.
    reviewing: AtomicUsize,
}

/// One request on its way through the reviewer to the user.
pub(super) struct Review<'a> {
    pub(super) origin: &'a ApprovalOrigin,
    pub(super) call_id: &'a str,
    pub(super) tool: &'a str,
    pub(super) kind: &'a str,
    pub(super) summary: String,
    pub(super) arguments: &'a Value,
    pub(super) locations: &'a [String],
    /// Why NyPi's rules (or the asking agent's) ask, and who may answer.
    pub(super) ask: Ask,
    pub(super) cwd: &'a Path,
}

/// Closes a question when its wait ends, however it ends.
struct Closing<'a> {
    gate: &'a ApprovalGate,
    id: String,
    sent: bool,
    approved: bool,
}

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        let gate = self.gate;
        gate.pending.lock().unwrap().remove(&self.id);
        gate.notify(ApprovalEvent::Closed { id: self.id.clone() });
        if self.sent
            && let Some(approver) = gate.approver.lock().unwrap().as_ref()
        {
            let _ = approver.send(Approval::Closed { id: self.id.clone(), approved: self.approved });
        }
    }
}

/// Counts a review under way for `is_asking`, until dropped.
struct Reviewing<'a>(&'a AtomicUsize);

impl Drop for Reviewing<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ApprovalGate {
    pub(super) fn new(timeout: Duration) -> ApprovalGate {
        ApprovalGate {
            timeout,
            approver: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            listener: Mutex::new(None),
            guardian: RwLock::new(None),
            task_context: Mutex::new(String::new()),
            recent: Mutex::new(VecDeque::new()),
            reviewing: AtomicUsize::new(0),
        }
    }

    pub(super) fn set_guardian(&self, guardian: Arc<Guardian>) {
        *self.guardian.write().unwrap() = Some(guardian);
    }

    pub(super) fn task_context(&self) -> String {
        self.task_context.lock().unwrap().clone()
    }

    pub(super) fn set_task_context(&self, task: &str) {
        *self.task_context.lock().unwrap() = task.trim().to_string();
        self.recent.lock().unwrap().clear();
    }

    pub(super) fn set_approver(&self, approver: mpsc::UnboundedSender<Approval>) {
        *self.approver.lock().unwrap() = Some(approver);
    }

    pub(super) fn approver(&self) -> Option<mpsc::UnboundedSender<Approval>> {
        self.approver.lock().unwrap().clone()
    }

    pub(super) fn set_listener(&self, listener: Option<mpsc::UnboundedSender<ApprovalEvent>>) {
        *self.listener.lock().unwrap() = listener;
    }

    pub(super) fn answer(&self, id: &str, approved: bool, reason: Option<String>) -> bool {
        let Some(responder) = self.pending.lock().unwrap().get(id).map(|p| p.responder.clone()) else { return false };
        respond(&responder, if approved { Decision::Approve } else { Decision::Deny(reason) })
    }

    pub(super) fn is_asking(&self) -> bool {
        !self.pending.lock().unwrap().is_empty() || self.reviewing.load(Ordering::SeqCst) > 0
    }

    pub(super) fn waiting(&self) -> Vec<ApprovalEvent> {
        self.pending
            .lock()
            .unwrap()
            .iter()
            .map(|(id, p)| ApprovalEvent::Waiting {
                id: id.clone(),
                tool: p.tool.clone(),
                summary: p.summary.clone(),
                reason: p.reason.clone(),
            })
            .collect()
    }

    fn notify(&self, event: ApprovalEvent) -> bool {
        let mut listener = self.listener.lock().unwrap();
        let sent = listener.as_ref().is_some_and(|l| l.send(event).is_ok());
        if !sent {
            *listener = None;
        }
        sent
    }

    /// Remember a tool call for the reviewer's view of the run.
    pub(super) fn remember_step(&self, event: &AgentEvent) {
        let line = match event {
            AgentEvent::ToolExecutionStart { tool_name, arguments, .. } => {
                let summary: String = call_summary(tool_name, arguments).chars().take(160).collect();
                format!("{tool_name} {summary}")
            }
            AgentEvent::ToolExecutionEnd { tool_name, output, .. } => {
                format!("{tool_name} {}", if output.is_error { "failed" } else { "ended" })
            }
            _ => return,
        };
        let mut recent = self.recent.lock().unwrap();
        recent.push_back(line);
        while recent.len() > RECENT_STEPS {
            recent.pop_front();
        }
    }

    async fn ask(&self, trail: &Trail, tool: &str, summary: String, reason: String) -> Decision {
        let (sender, answer) = oneshot::channel();
        let id = uuid::Uuid::new_v4().simple().to_string()[..ID_LENGTH].to_string();
        let responder: Responder = Arc::new(Mutex::new(Some(sender)));
        let pending = Pending {
            tool: tool.to_string(),
            summary: summary.clone(),
            reason: reason.clone(),
            responder: responder.clone(),
        };
        self.pending.lock().unwrap().insert(id.clone(), pending);
        let listened = self.notify(ApprovalEvent::Waiting {
            id: id.clone(),
            tool: tool.to_string(),
            summary: summary.clone(),
            reason: reason.clone(),
        });
        let request =
            ApprovalRequest { id: id.clone(), tool: tool.to_string(), summary, reason, listened, respond: responder };
        let sent = match self.approver.lock().unwrap().as_ref() {
            Some(approver) => approver.send(Approval::Asked(request)).is_ok(),
            None => false,
        };
        // Whatever ends the wait (an answer, the timeout, or the asking run being stopped, which
        // drops this future), every interface showing the question is told it is gone.
        let mut closing = Closing { gate: self, id, sent, approved: false };
        let decision = self.wait(trail, tool, sent || listened, answer).await;
        closing.approved = matches!(decision, Decision::Approve);
        drop(closing);
        decision
    }

    async fn wait(&self, trail: &Trail, tool: &str, asked: bool, answer: oneshot::Receiver<Decision>) -> Decision {
        if !asked {
            trail.alert(Alert::new(
                AlertLevel::Warning,
                format!("{tool} needed approval, but no one can answer here; denied"),
            ));
            return Decision::Deny(Some(
                "approval is required, but no one can answer in this mode (for example --print); run interactively \
                 or through Telegram, or change approval.mode in settings"
                    .into(),
            ));
        }
        match tokio::time::timeout(self.timeout, answer).await {
            Ok(Ok(decision)) => decision,
            Ok(Err(_)) => Decision::Deny(None),
            Err(_) => {
                let why = format!("no answer within {} s", self.timeout.as_secs());
                trail.record(
                    "approval",
                    json!({ "timedOut": true, "approved": false, "tool": tool, "afterSeconds": self.timeout.as_secs() }),
                );
                trail.alert(Alert::new(AlertLevel::Warning, format!("Approval for {tool} timed out; denied")));
                Decision::Deny(Some(why))
            }
        }
    }

    /// The two stages after the guard (decision D109): the reviewer answers what is plainly safe
    /// and part of the task; anything else, and any failure of the reviewer, is the user's
    /// question, with the reviewer's reason and the timeout said with it. What only the user
    /// answers goes straight to them (decision D134).
    pub(super) async fn review_and_ask(&self, trail: &Trail, review: Review<'_>) -> Decision {
        let reviewable = matches!(review.ask, Ask::Reviewer(_));
        let guardian = self.guardian.read().unwrap().clone().filter(|_| reviewable);
        let mut note = None;
        if let Some(guardian) = guardian.filter(|guardian| guardian.enabled()) {
            self.reviewing.fetch_add(1, Ordering::SeqCst);
            let counted = Reviewing(&self.reviewing);
            let task = self.task_context.lock().unwrap().clone();
            let steps: Vec<String> = self.recent.lock().unwrap().iter().cloned().collect();
            let cwd = review.cwd.display().to_string();
            let input = ReviewInput {
                origin: review.origin,
                tool: review.tool,
                kind: review.kind,
                cwd: &cwd,
                summary: &review.summary,
                arguments: review.arguments,
                locations: review.locations,
                policy_reason: review.ask.reason(),
                task_context: &task,
                recent_steps: &steps,
            };
            // The shared gate may be handling a Principal request while a worker is active.
            let task = match review.origin {
                ApprovalOrigin::Acp { task_id, .. } => Some(task_id.as_str()),
                ApprovalOrigin::Principal { .. } | ApprovalOrigin::Nypi => None,
            };
            let origin = trail.audit.service_origin().for_task(task);
            let meter = super::ServiceMeter { trail, service: crate::oneshot::ModelService::Guardian, origin };
            let reviewed = guardian.review_with_meter(&input, Some(meter)).await;
            drop(counted);
            if let Some(reviewed) = reviewed {
                let (allowed, risk, reason) = match &reviewed.verdict {
                    Verdict::Allowed { risk, reason } => (true, Some(*risk), reason.clone()),
                    Verdict::Escalated { risk, reason } => (false, *risk, reason.clone()),
                };
                trail.record(
                    "approval",
                    json!({
                        "stage": "guardian",
                        "origin": review.origin,
                        "callId": review.call_id,
                        "tool": review.tool,
                        "summary": review.summary,
                        "decision": if allowed { "allow" } else { "escalate" },
                        "risk": risk.map(|risk| risk.as_str()),
                        "reason": reason,
                        "model": reviewed.model,
                        "durationMs": reviewed.duration_ms,
                        "autoApproved": allowed,
                    }),
                );
                if allowed {
                    return Decision::Approve;
                }
                let risk = risk.map(|risk| format!(", {} risk", risk.as_str())).unwrap_or_default();
                note = Some(format!(" The approval reviewer sent it to you{risk}: {reason}."));
            }
        }
        let question = format!(
            "{} {}.{} Denied if not answered within {} s.",
            review.origin.tag(),
            review.ask.reason().trim_end_matches('.'),
            note.unwrap_or_default(),
            self.timeout.as_secs()
        );
        self.ask(trail, review.tool, review.summary, question).await
    }
}

/// Short, human-readable form of a call for approval prompts.
pub fn call_summary(tool: &str, arguments: &Value) -> String {
    let text = match tool {
        "bash" => arguments["command"].as_str().unwrap_or_default().to_string(),
        "write" | "read" | "ls" => arguments["path"].as_str().unwrap_or_default().to_string(),
        "edit" => format!(
            "{} ({} edit(s))",
            arguments["path"].as_str().unwrap_or_default(),
            arguments["edits"].as_array().map_or(1, Vec::len)
        ),
        "grep" => format!(
            "/{}/ {}",
            arguments["pattern"].as_str().unwrap_or_default(),
            arguments["path"].as_str().unwrap_or_default()
        ),
        "find" => format!(
            "{} {}",
            arguments["pattern"].as_str().unwrap_or_default(),
            arguments["path"].as_str().unwrap_or_default()
        ),
        "http_request" => format!(
            "{} {}{}",
            arguments["method"].as_str().unwrap_or("GET"),
            arguments["url"].as_str().unwrap_or_default(),
            arguments["auth"]["cred"]
                .as_str()
                .or(arguments["auth"]["passwordCred"].as_str())
                .map(|cred| format!(" with {cred}"))
                .unwrap_or_default()
        ),
        _ => arguments.to_string(),
    };
    let mut short: String = text.chars().take(400).collect();
    if short.len() < text.len() {
        short.push_str("...");
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trail(home: &Path) -> (Trail, mpsc::UnboundedReceiver<Alert>) {
        let (alerts, raised) = mpsc::unbounded_channel();
        (Trail::new(home.join("audit"), "s", alerts, crate::shared::live_scrubber(home)), raised)
    }

    fn review<'a>(origin: &'a ApprovalOrigin, arguments: &'a Value, cwd: &'a Path) -> Review<'a> {
        Review {
            origin,
            call_id: "c1",
            tool: "bash",
            kind: "",
            summary: "git push".into(),
            arguments,
            locations: &[],
            ask: Ask::Reviewer("pushing to a remote repository".into()),
            cwd,
        }
    }

    /// With nobody to ask, a question is denied at once and the user is told.
    #[tokio::test]
    async fn with_nobody_to_ask_a_question_is_denied_at_once() {
        let home = tempfile::tempdir().unwrap();
        let (trail, mut raised) = trail(home.path());
        let gate = ApprovalGate::new(Duration::from_secs(5));
        let (origin, arguments) = (ApprovalOrigin::Nypi, json!({ "command": "git push" }));
        let decision = gate.review_and_ask(&trail, review(&origin, &arguments, home.path())).await;
        assert!(matches!(decision, Decision::Deny(Some(why)) if why.contains("no one can answer")));
        assert!(raised.try_recv().unwrap().message.contains("no one can answer"));
        assert!(!gate.is_asking());
    }

    /// The first answer counts, from the approver or a listener, and a question nobody answers
    /// in time is denied and closed everywhere.
    #[tokio::test]
    async fn a_question_is_answered_once_and_closed_everywhere() {
        let home = tempfile::tempdir().unwrap();
        let (trail, _raised) = trail(home.path());
        let gate = Arc::new(ApprovalGate::new(Duration::from_millis(300)));
        let (approver, mut asked) = mpsc::unbounded_channel();
        gate.set_approver(approver);
        let (listener, mut shown) = mpsc::unbounded_channel();
        gate.set_listener(Some(listener));
        let (origin, arguments) = (ApprovalOrigin::Nypi, json!({ "command": "git push" }));

        let answering = {
            let gate = gate.clone();
            tokio::spawn(async move {
                let Some(ApprovalEvent::Waiting { id, .. }) = shown.recv().await else { panic!("not shown") };
                assert!(gate.is_asking());
                assert_eq!(gate.waiting().len(), 1);
                assert!(gate.answer(&id, true, None), "the listener answers first");
                assert!(!gate.answer(&id, false, None), "a second answer counts for nothing");
                (id, shown)
            })
        };
        let decision = gate.review_and_ask(&trail, review(&origin, &arguments, home.path())).await;
        assert!(matches!(decision, Decision::Approve));
        let (id, mut shown) = answering.await.unwrap();
        let Some(Approval::Asked(request)) = asked.recv().await else { panic!("the approver was asked") };
        assert!(request.listened && request.id == id && !request.is_waiting());
        assert!(matches!(asked.recv().await, Some(Approval::Closed { id: closed, approved: true }) if closed == id));
        assert!(matches!(shown.recv().await, Some(ApprovalEvent::Closed { id: closed }) if closed == id));
        assert!(!gate.is_asking());

        // Nobody answers: denied when the time runs out, and the record says so.
        let decision = gate.review_and_ask(&trail, review(&origin, &arguments, home.path())).await;
        assert!(matches!(decision, Decision::Deny(Some(why)) if why.contains("no answer within")));
        assert!(matches!(asked.recv().await, Some(Approval::Asked(_))));
        assert!(matches!(asked.recv().await, Some(Approval::Closed { approved: false, .. })));
        assert!(gate.waiting().is_empty());
    }

    #[test]
    fn the_reviewer_sees_the_last_steps_of_the_task_it_was_given() {
        let gate = ApprovalGate::new(Duration::from_secs(1));
        for n in 0..12 {
            gate.remember_step(&AgentEvent::ToolExecutionStart {
                call_id: format!("c{n}"),
                tool_name: "bash".into(),
                arguments: json!({ "command": format!("step {n}") }),
            });
        }
        let steps: Vec<String> = gate.recent.lock().unwrap().iter().cloned().collect();
        assert_eq!(steps.len(), RECENT_STEPS);
        assert_eq!(steps.last().unwrap(), "bash step 11");
        gate.set_task_context("  count the files  ");
        assert_eq!(*gate.task_context.lock().unwrap(), "count the files");
        assert!(gate.recent.lock().unwrap().is_empty(), "a new task starts with no steps");
    }

    #[test]
    fn a_call_is_summed_up_short() {
        assert_eq!(call_summary("bash", &json!({ "command": "ls" })), "ls");
        assert_eq!(
            call_summary(
                "http_request",
                &json!({ "url": "https://api.example.com", "auth": { "cred": "cred://api/main" } })
            ),
            "GET https://api.example.com with cred://api/main"
        );
        let long = call_summary("bash", &json!({ "command": "x".repeat(500) }));
        assert!(long.ends_with("...") && long.chars().count() == 403);
    }
}
