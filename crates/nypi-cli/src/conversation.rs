//! What an interface knows of the conversation (decision D128), worked out once from the hub's
//! typed records for the line-based terminal (`client.rs`) and the full-screen UI (`tui/`) alike:
//! what this interface asked and what works, the conversation's own run and the pool's tasks (an
//! `ExchangeTracker`, decisions D136, D152), the questions and join requests waiting here, whose
//! words a record carries (one's own are on screen already), and what a typed line asks of the
//! hub. Each interface draws what it likes of a record; what the record means is decided here, so
//! the two cannot drift apart.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use nypi_hub::records::HubRecord;
use nypi_hub_proto::{ApprovalAsked, ExchangeTracker, FromHub, Hello, JoinAsked, LaneSummary};
use serde_json::{Value, json};

use crate::client::{message, new_id};

/// At most this many of one's own messages wait for their echo.
const MINE_LIMIT: usize = 32;

/// What a record changed that an interface may want to say.
#[derive(Debug, Default, PartialEq)]
pub struct Observed {
    /// Somebody else's words (another interface's, a chat's), to show as theirs.
    pub said: Option<String>,
    /// A question waiting here was answered elsewhere: approved, or not.
    pub elsewhere: Option<bool>,
    /// How long the run that just settled took, as seen from here.
    pub took: Option<Duration>,
    /// A join request waiting here was answered or went: who asked.
    pub join_gone: Option<String>,
}

/// How a typed line answers a question that waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answering {
    /// Only a bare yes or no answers it; anything else is a message (the line-based terminal).
    Bare,
    /// Any line that is not a command answers it: yes approves, anything else denies, and what
    /// was typed is the reason (the full-screen UI's editor).
    Any,
}

/// What a typed line asks of the hub.
#[derive(Debug, PartialEq)]
pub enum Typed {
    Leave,
    Command(Value),
    Local(String),
}

/// The conversation as one interface follows it.
#[derive(Debug)]
pub struct Conversation {
    /// When the conversation's own run began, while it is under way.
    started: Option<Instant>,
    /// What was asked here and is not over, and what works: the own run, and the pool's tasks.
    exchanges: ExchangeTracker<()>,
    /// Questions waiting, oldest first.
    asked: VecDeque<ApprovalAsked>,
    /// What this interface said and has not seen come back: the command's id, and the words as
    /// the hub takes them (trimmed).
    mine: VecDeque<(String, String)>,
    /// Join requests waiting, oldest first (decision D93).
    joins: VecDeque<JoinAsked>,
}

impl Conversation {
    /// The conversation as the greeting found it.
    pub fn new(hello: &Hello) -> Conversation {
        let mut exchanges = ExchangeTracker::new();
        exchanges.greeted(hello);
        Conversation {
            started: exchanges.own_run().then(Instant::now),
            exchanges,
            asked: VecDeque::new(),
            mine: VecDeque::new(),
            joins: VecDeque::new(),
        }
    }

    /// The conversation's own run is under way (a task its last process left, taken up again):
    /// it is drawn as it goes, and `/followup` is for after it.
    pub fn own_run(&self) -> bool {
        self.exchanges.own_run()
    }

    /// Something sent from here has not been answered.
    pub fn replying(&self) -> bool {
        self.exchanges.replying()
    }

    /// What was asked here is not over, whether or not it was answered yet.
    pub fn following(&self) -> bool {
        self.exchanges.following()
    }

    /// The pool's tasks at work, whoever started them.
    pub fn lanes(&self) -> impl Iterator<Item = LaneSummary> + '_ {
        self.exchanges.lanes()
    }

    /// The prompt may be shown: what is typed next is not in the way of a reply, or of a run
    /// drawn as it goes. A task of the pool is neither, and may work for hours.
    pub fn ready(&self) -> bool {
        !self.own_run() && !self.replying()
    }

    /// Nothing runs and nothing is still to be said: there is nothing to stop.
    pub fn idle(&self) -> bool {
        self.ready() && !self.following() && !self.exchanges.lanes_work() && !self.exchanges.reviewing()
    }

    /// The ids of the questions waiting, oldest first.
    pub fn waiting(&self) -> Vec<String> {
        self.asked.iter().map(|asked| asked.id.clone()).collect()
    }

    /// The join requests waiting, oldest first.
    pub fn joins(&self) -> impl Iterator<Item = &JoinAsked> {
        self.joins.iter()
    }

    /// The oldest question waiting, and how many wait.
    pub fn oldest(&self) -> Option<(&ApprovalAsked, usize)> {
        self.asked.front().map(|asked| (asked, self.asked.len()))
    }

    /// A message sent under the command's `id`: not shown again when it comes back, and let go
    /// when the hub refuses it. The hub trims what it takes, so the words are kept trimmed, or
    /// they would never match their echo. A command's text never comes back as somebody's words.
    fn sent_as(&mut self, id: &str, text: &str) {
        self.exchanges.sent(id, ());
        let text = text.trim();
        if text.is_empty() || text.starts_with(['/', '!']) {
            return;
        }
        self.mine.push_back((id.to_string(), text.to_string()));
        // An echo that never comes (a hub that dropped it) must not keep the queue growing.
        while self.mine.len() > MINE_LIMIT {
            self.mine.pop_front();
        }
    }

    /// A command this interface sends: an answer takes its question off here at once.
    pub fn sending(&mut self, command: &Value) {
        match command["type"].as_str() {
            Some("approval_response") => {
                let id = command["id"].as_str().unwrap_or_default().to_string();
                self.answered(&id);
            }
            Some("prompt") => {
                let id = command["id"].as_str().unwrap_or_default();
                self.sent_as(id, command["message"].as_str().unwrap_or_default());
            }
            _ => {}
        }
    }

    /// A question answered here. True when it was waiting.
    pub fn answered(&mut self, id: &str) -> bool {
        let before = self.asked.len();
        self.asked.retain(|asked| asked.id != id);
        self.asked.len() < before
    }

    /// Take one record of the thread.
    pub fn observe(&mut self, record: &HubRecord) -> Observed {
        let mut observed = Observed::default();
        self.exchanges.observe(record);
        // A task beside the conversation's own run: its records move nothing of the main one's.
        if record.lane.is_some() {
            return observed;
        }
        match &record.body {
            // One's own words are on screen already. Words of one's own sent before these and
            // never echoed (refused, or lost) are let go with them, so one that never comes back
            // cannot hold up every later echo.
            FromHub::UserSaid { text } => match self.mine.iter().position(|(_, mine)| mine == text.trim()) {
                Some(index) => drop(self.mine.drain(..=index)),
                None => observed.said = Some(text.clone()),
            },
            FromHub::TaskStarted { .. } => self.started = Some(Instant::now()),
            // A prompt the hub refused never comes back as somebody's words.
            FromHub::Response(response) if !response.success && response.command == "prompt" => {
                if let Some(id) = response.id.as_ref().and_then(Value::as_str) {
                    self.mine.retain(|(sent, _)| sent != id);
                }
            }
            FromHub::JoinRequest(asked) if !self.joins.iter().any(|known| known.id == asked.id) => {
                self.joins.push_back(asked.clone());
            }
            FromHub::JoinResolved { id } => {
                if let Some(index) = self.joins.iter().position(|known| known.id == *id) {
                    observed.join_gone = self.joins.remove(index).map(|asked| asked.name);
                }
            }
            FromHub::ApprovalRequest(asked) if !self.asked.iter().any(|known| known.id == asked.id) => {
                self.asked.push_back(asked.clone());
            }
            // Still waiting here: somebody else answered it (another terminal, Telegram).
            FromHub::ApprovalResolved { id, approved } if self.answered(id) => observed.elsewhere = Some(*approved),
            // The questions still waiting stay: a task beside this run may have asked them, and
            // each goes by its own `approval_resolved`.
            FromHub::AgentSettled(_) => observed.took = self.started.take().map(|at| at.elapsed()),
            _ => {}
        }
        observed
    }

    /// Turn a typed line into what it asks of the hub.
    pub fn typed(&self, line: &str, answering: Answering) -> Typed {
        // `/admit` or `/refuse` with no code answers the oldest join request waiting here.
        let mut words = line.split_whitespace();
        let verb = words.next().unwrap_or_default();
        let coded = line.split_whitespace().any(|word| word.chars().all(|c| c.is_ascii_digit()));
        if matches!(verb, "/admit" | "/refuse")
            && !coded
            && let Some(oldest) = self.joins().next()
        {
            let rest: Vec<&str> = words.collect();
            let line = [verb, oldest.code.as_str()].into_iter().chain(rest).collect::<Vec<_>>().join(" ");
            return typed(&line, &self.waiting(), self.own_run(), answering);
        }
        typed(line, &self.waiting(), self.own_run(), answering)
    }
}

/// Turn a typed line into a command. `waiting` holds the ids of unanswered approvals, oldest
/// first; `own_run` says the conversation's own run is under way.
pub fn typed(line: &str, waiting: &[String], own_run: bool, answering: Answering) -> Typed {
    let (word, rest) = line.split_once(char::is_whitespace).map_or((line, ""), |(word, rest)| (word, rest.trim()));
    let lower = line.trim().to_lowercase();
    // While a question waits, a bare yes or no is its answer and not a message; in the editor,
    // so is any line that is not a command.
    if let Some(oldest) = waiting.first() {
        let answer = |approved: bool, reason: Option<String>| {
            Typed::Command(json!({ "type": "approval_response", "id": oldest, "approved": approved, "reason": reason }))
        };
        match (lower.as_str(), answering) {
            ("y" | "yes", _) => return answer(true, None),
            ("n" | "no", _) => return answer(false, None),
            (_, Answering::Any) if !line.trim().starts_with(['/', '!']) => {
                let reason = line.trim();
                return answer(false, (!reason.is_empty()).then(|| reason.to_string()));
            }
            _ => {}
        }
    }
    match word {
        "/detach" | "/quit" | "/exit" => Typed::Leave,
        "/abort" | "/stop" => Typed::Command(json!({ "id": new_id(), "type": "abort" })),
        // For after the conversation's own run; otherwise it is simply the next message.
        "/followup" if !rest.is_empty() => match own_run {
            true => Typed::Command(json!({ "id": new_id(), "type": "follow_up", "message": rest })),
            false => Typed::Command(message(&new_id(), rest)),
        },
        "/approve" | "/yes" | "/y" | "/deny" | "/no" | "/n" => {
            let approved = matches!(word, "/approve" | "/yes" | "/y");
            // The approval named first, else the oldest one waiting.
            let (named, reason) = match rest.split_once(char::is_whitespace) {
                Some((first, more)) if waiting.iter().any(|id| id == first) => (Some(first), more.trim()),
                None if waiting.iter().any(|id| id == rest) => (Some(rest), ""),
                _ => (None, rest),
            };
            match named.map(str::to_string).or_else(|| waiting.first().cloned()) {
                Some(id) => {
                    let reason = (!reason.is_empty()).then(|| reason.to_string());
                    Typed::Command(
                        json!({ "type": "approval_response", "id": id, "approved": approved, "reason": reason }),
                    )
                }
                None => Typed::Local("No approval is waiting.".into()),
            }
        }
        // A join request's answer acts at once in the hub, whatever runs (decision D93), and what
        // works is said at once too.
        // Anything else is said to the hub: chat answers a message whatever runs, and a command
        // waits there for what runs to end by itself.
        _ => Typed::Command(message(&new_id(), line)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(line: Value) -> HubRecord {
        serde_json::from_value(line).unwrap()
    }

    fn conversation() -> Conversation {
        Conversation::new(&Hello::default())
    }

    fn say(conversation: &mut Conversation, id: &str, text: &str) {
        conversation.sending(&message(id, text));
    }

    /// The hub took the message `id`, whose work carries `trace`.
    fn taken(conversation: &mut Conversation, id: &str, trace: &str) {
        conversation.observe(&record(json!({ "type": "response", "id": id, "command": "prompt", "success": true,
                                             "data": { "disposition": "started" }, "trace_id": trace })));
    }

    #[test]
    fn typed_lines_become_messages_answers_or_stay_local() {
        let waiting = vec!["approval-1".to_string(), "approval-2".to_string()];
        let bare = Answering::Bare;
        assert_eq!(typed("/detach", &[], false, bare), Typed::Leave);
        let Typed::Command(said) = typed("book the room for ten", &[], true, bare) else { panic!() };
        assert_eq!(said, message(said["id"].as_str().unwrap(), "book the room for ten"), "chat's, whatever runs");
        let Typed::Command(stop) = typed("/abort", &waiting, true, Answering::Any) else { panic!() };
        assert_eq!(stop["type"], "abort", "a command is a command even while a question waits");

        let Typed::Command(yes) = typed("/approve", &waiting, true, bare) else { panic!() };
        assert_eq!((yes["id"].clone(), yes["approved"].clone()), (json!("approval-1"), json!(true)), "the oldest one");
        let Typed::Command(no) = typed("/deny approval-2 use a branch", &waiting, true, Answering::Any) else {
            panic!()
        };
        assert_eq!(
            (no["id"].clone(), no["approved"].clone(), no["reason"].clone()),
            (json!("approval-2"), json!(false), json!("use a branch")),
            "a named question answered from the editor"
        );
        assert_eq!(typed("/approve", &[], true, bare), Typed::Local("No approval is waiting.".into()));

        // While a question waits, a bare yes or no answers it; in the editor any words do.
        let Typed::Command(yes) = typed("y", &waiting, true, bare) else { panic!() };
        assert_eq!((yes["type"].clone(), yes["approved"].clone()), (json!("approval_response"), json!(true)));
        let Typed::Command(more) = typed("yes please do", &waiting, true, bare) else { panic!() };
        assert_eq!(more["type"], "prompt", "more than a bare yes is a message");
        let Typed::Command(why) = typed("use a branch", &waiting, true, Answering::Any) else { panic!() };
        assert_eq!((why["approved"].clone(), why["reason"].clone()), (json!(false), json!("use a branch")));
        let Typed::Command(word) = typed("y", &[], false, bare) else { panic!() };
        assert_eq!(word["message"], "y");

        // `/followup` is for after the conversation's own run; with none it is the next message.
        let Typed::Command(after) = typed("/followup then run the tests", &[], true, bare) else { panic!() };
        assert_eq!(
            (after["type"].clone(), after["message"].clone()),
            (json!("follow_up"), json!("then run the tests"))
        );
        let Typed::Command(next) = typed("/followup then run the tests", &[], false, bare) else { panic!() };
        assert_eq!((next["type"].clone(), next["message"].clone()), (json!("prompt"), json!("then run the tests")));
        // A command is the hub's to take, whatever runs: it waits there by itself.
        for line in ["/model", "!ls"] {
            let Typed::Command(command) = typed(line, &[], true, bare) else { panic!("{line}") };
            assert_eq!((command["type"].clone(), command["message"].clone()), (json!("prompt"), json!(line)));
        }
        // A join answer is the hub's at once, whatever runs.
        let Typed::Command(admit) = typed("/admit 123456", &[], true, bare) else { panic!() };
        assert_eq!(admit["message"], "/admit 123456");
        assert!(
            matches!(typed("/refuse 123456", &waiting, true, Answering::Any), Typed::Command(c) if c["type"] == "prompt")
        );
    }

    /// One's own words are not shown twice, a review keeps the result coming, and a question
    /// answered elsewhere is said to be.
    #[test]
    fn the_conversation_follows_its_records_once() {
        let mut conversation = conversation();
        say(&mut conversation, "c-1", "count the files");
        assert!(conversation.replying());
        taken(&mut conversation, "c-1", "a");
        assert_eq!(conversation.observe(&record(json!({ "type": "user_said", "text": "count the files" }))).said, None);
        let other = conversation.observe(&record(json!({ "type": "user_said", "text": "from the phone" })));
        assert_eq!(other.said.as_deref(), Some("from the phone"));
        conversation
            .observe(&record(json!({ "type": "chat_settled", "reply": "On it.", "working": true, "trace_id": "a" })));
        let started = json!({ "type": "task_started", "task": "count", "lane": "t-1", "trace_id": "a" });
        conversation.observe(&record(started));
        conversation.observe(&record(json!({ "type": "activation_finished", "activationId": "x", "trace_id": "a" })));
        assert!(conversation.ready() && !conversation.idle(), "the prompt is back while a task of the pool works");
        assert_eq!(conversation.lanes().map(|lane| lane.id).collect::<Vec<_>>(), ["t-1"]);

        conversation.observe(&record(json!({ "type": "approval_request", "id": "a1", "tool": "bash" })));
        let answered =
            conversation.observe(&record(json!({ "type": "approval_resolved", "id": "a1", "approved": true })));
        assert_eq!(answered.elsewhere, Some(true));
        conversation.observe(&record(json!({ "type": "approval_request", "id": "a2", "tool": "bash" })));
        conversation.sending(&json!({ "type": "approval_response", "id": "a2", "approved": false }));
        assert_eq!(
            conversation
                .observe(&record(json!({ "type": "approval_resolved", "id": "a2", "approved": false })))
                .elsewhere,
            None
        );

        let settled = json!({ "type": "agent_settled", "review": "pending", "key": "t-1", "task": "t-1",
                              "lane": "t-1", "trace_id": "a" });
        conversation.observe(&record(settled));
        assert!(conversation.lanes().next().is_none());
        assert!(!conversation.idle(), "the Principal reviews it: the result is still to come");
        let verdict = json!({ "type": "task_reviewed", "key": "t-1", "task": "t-1", "accepted": true, "said": true,
                              "words": true, "trace_id": "a" });
        conversation.observe(&record(verdict));
        assert!(conversation.following(), "chat has still to tell of it");
        let told = json!({ "type": "chat_settled", "reply": "42.", "working": false, "stimulus": true,
                           "words": false, "trace_id": "a" });
        conversation.observe(&record(told));
        assert!(conversation.idle());

        // A task of the pool moves nothing of the conversation's own run.
        conversation.observe(&record(json!({ "type": "agent_start", "module": "worker", "lane": "t-9" })));
        assert!(!conversation.own_run());
    }

    /// The conversation's own run (a task its last process left, taken up again) is known from
    /// its start to its end: the prompt waits for it, `/followup` is for after it, and how long it
    /// took is told with its end.
    #[test]
    fn the_conversations_own_run_holds_the_prompt_until_it_ends() {
        let mut conversation = conversation();
        assert!(conversation.ready() && conversation.idle());
        conversation.observe(&record(json!({ "type": "task_started", "task": "count the files" })));
        assert!(conversation.own_run() && !conversation.ready() && !conversation.idle());
        let Typed::Command(after) = conversation.typed("/followup then the folders", Answering::Bare) else { panic!() };
        assert_eq!(after["type"], "follow_up");
        let ended = conversation.observe(&record(json!({ "type": "agent_settled", "task": "t-0" })));
        assert!(ended.took.is_some() && !conversation.own_run() && conversation.idle());
        let Typed::Command(next) = conversation.typed("/followup then the folders", Answering::Bare) else { panic!() };
        assert_eq!(next["type"], "prompt");
    }

    /// Words the hub trimmed still match their echo, and one that never comes back (refused, or
    /// lost) holds up no later echo (decision D132).
    #[test]
    fn an_echo_that_never_comes_back_stalls_nothing() {
        let mut conversation = conversation();
        say(&mut conversation, "c-0", "  padded words \n");
        assert_eq!(conversation.observe(&record(json!({ "type": "user_said", "text": "padded words" }))).said, None);

        conversation.sending(&json!({ "id": "c-1", "type": "prompt", "message": "refused one" }));
        conversation.sending(&json!({ "id": "c-2", "type": "prompt", "message": "taken one" }));
        conversation.observe(&record(
            json!({ "type": "response", "id": "c-1", "command": "prompt", "success": false, "error": "no" }),
        ));
        assert_eq!(conversation.observe(&record(json!({ "type": "user_said", "text": "taken one" }))).said, None);

        // One lost without a word: the next echo of one's own lets it go too.
        say(&mut conversation, "c-3", "lost");
        say(&mut conversation, "c-4", "arrives");
        assert_eq!(conversation.observe(&record(json!({ "type": "user_said", "text": "arrives" }))).said, None);
        let later = conversation.observe(&record(json!({ "type": "user_said", "text": "lost" })));
        assert_eq!(later.said.as_deref(), Some("lost"), "somebody else saying it later is shown");
        assert!(conversation.mine.is_empty());

        for n in 0..100 {
            say(&mut conversation, &format!("n-{n}"), "never echoed");
        }
        assert_eq!(conversation.mine.len(), MINE_LIMIT, "bounded");
    }

    /// A first reply whose lookup follows keeps chat answering; the lookup's reply ends it.
    #[test]
    fn chat_is_still_replying_while_its_lookup_runs() {
        let mut conversation = conversation();
        say(&mut conversation, "c-1", "is anything running?");
        taken(&mut conversation, "c-1", "a");
        let first = json!({ "type": "chat_settled", "reply": "Let me look.", "working": true, "lookup": true,
                            "trace_id": "a" });
        conversation.observe(&record(first));
        assert!(conversation.replying() && !conversation.idle());
        conversation.observe(&record(
            json!({ "type": "chat_settled", "reply": "Nothing.", "working": false, "trace_id": "a" }),
        ));
        assert!(!conversation.replying() && conversation.idle());

        // A prompt the hub refused leaves chat with nothing to answer.
        conversation.sending(&json!({ "id": "c-9", "type": "prompt", "message": "hi" }));
        assert!(conversation.replying());
        conversation.observe(&record(
            json!({ "type": "response", "id": "c-9", "command": "prompt", "success": false, "error": "busy" }),
        ));
        assert!(!conversation.replying());
    }

    /// A join request waits here until it is answered, wherever that happens.
    #[test]
    fn join_requests_wait_until_resolved() {
        let mut conversation = conversation();
        let asked = json!({ "type": "join_request", "id": "j-1", "kind": "machine", "name": "mini", "code": "123456" });
        conversation.observe(&record(asked.clone()));
        conversation.observe(&record(asked));
        assert_eq!(conversation.joins().map(|join| join.id.as_str()).collect::<Vec<_>>(), ["j-1"], "once");
        let gone = conversation.observe(&record(json!({ "type": "join_resolved", "id": "j-1" })));
        assert_eq!(gone.join_gone.as_deref(), Some("mini"));
        assert_eq!(conversation.joins().count(), 0);
        let unknown = conversation.observe(&record(json!({ "type": "join_resolved", "id": "j-2" })));
        assert_eq!(unknown.join_gone, None);

        // With one waiting, `/admit` alone answers it.
        conversation
            .observe(&record(json!({ "type": "join_request", "id": "j-3", "name": "phone", "code": "654321" })));
        let Typed::Command(admit) = conversation.typed("/admit exec-only", Answering::Bare) else { panic!() };
        assert_eq!(admit["message"], "/admit 654321 exec-only");
        let Typed::Command(named) = conversation.typed("/refuse 111111", Answering::Bare) else { panic!() };
        assert_eq!(named["message"], "/refuse 111111", "a code given is kept");
    }

    /// What others started neither withholds the prompt nor ends what was asked here, yet there is
    /// something to stop; and a conversation joined while its own run is under way knows that run.
    #[test]
    fn what_others_started_is_seen_and_kept_apart() {
        let lanes = vec![LaneSummary { id: "t-0".into(), task: "nightly".into(), trace_id: Some("s".into()) }];
        let hello = Hello { busy: true, lanes, ..Default::default() };
        let mut conversation = Conversation::new(&hello);
        assert!(conversation.ready() && !conversation.idle());
        assert!(!conversation.own_run(), "a task of the pool works: a message goes to chat, and /followup is one");
        say(&mut conversation, "c-1", "hello");
        taken(&mut conversation, "c-1", "a");
        let ended = json!({ "type": "agent_settled", "lane": "t-0", "task": "t-0", "trace_id": "s" });
        conversation.observe(&record(ended));
        assert!(conversation.replying(), "another's task ended, not the reply due here");
        conversation
            .observe(&record(json!({ "type": "chat_settled", "reply": "Hi.", "working": false, "trace_id": "a" })));
        assert!(conversation.idle());

        let joined = Conversation::new(&Hello { busy: true, ..Default::default() });
        assert_eq!((joined.own_run(), joined.ready()), (true, false));
    }
}
