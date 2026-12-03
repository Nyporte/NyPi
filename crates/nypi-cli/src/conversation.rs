//! What an interface knows of the conversation (decision D128), worked out once from the hub's
//! typed records for the line-based terminal (`client.rs`) and the full-screen UI (`tui/`) alike:
//! what this interface asked and what works in the pool (an `ExchangeTracker`, decision D136), the
//! conversation's own run, the questions and join requests waiting here, whose words a record carries (one's own are on screen already, a prompt nobody typed is
//! announced by a note), and what a typed line asks of the hub. Each interface draws what it
//! likes of a record; what the record means is decided here, so the two cannot drift apart.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use nypi_agent::AgentEvent;
use nypi_hub::records::{HubRecord, RunEvent, said};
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

/// What the thread is doing, as a typed line is read against it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busy {
    Idle,
    /// A run is under way: a command waits for it to end, plain text steers it.
    Working,
    /// The worker runs behind the chat module: a command waits for the task by itself in the
    /// thread, and a message goes to chat, but `/followup` is still for after the task.
    BehindChat,
}

impl Busy {
    pub fn of(working: bool, chat: bool) -> Busy {
        match (working, chat) {
            (false, _) => Busy::Idle,
            (true, false) => Busy::Working,
            (true, true) => Busy::BehindChat,
        }
    }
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
    chat: bool,
    /// The conversation's own run is under way (not a task of the pool).
    busy: bool,
    started: Option<Instant>,
    /// What was asked here and is not over, and the pool's tasks.
    exchanges: ExchangeTracker<()>,
    /// Questions waiting, oldest first.
    asked: VecDeque<ApprovalAsked>,
    /// What this interface said and has not seen come back: the command's id, and the words as
    /// the hub takes them (trimmed).
    mine: VecDeque<(String, String)>,
    /// Join requests waiting, oldest first (decision D93).
    joins: VecDeque<JoinAsked>,
    /// Prompts that are nobody's words, announced by a note.
    sourced: Vec<String>,
    /// The last thing somebody said: the name of a task that starts without one.
    last_said: String,
}

impl Conversation {
    /// The conversation as the greeting found it.
    pub fn new(hello: &Hello) -> Conversation {
        let mut exchanges = ExchangeTracker::new(false);
        exchanges.greeted(hello);
        let busy = hello.own_run();
        Conversation {
            chat: hello.chat.is_some(),
            busy,
            started: busy.then(Instant::now),
            exchanges,
            asked: VecDeque::new(),
            mine: VecDeque::new(),
            joins: VecDeque::new(),
            sourced: Vec::new(),
            last_said: String::new(),
        }
    }

    pub fn chat(&self) -> bool {
        self.chat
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
        !self.busy && !self.replying()
    }

    /// Nothing runs and nothing is still to be said: there is nothing to stop.
    pub fn idle(&self) -> bool {
        self.ready() && !self.following() && !self.exchanges.lanes_work() && !self.exchanges.reviewing()
    }

    pub fn busy(&self) -> Busy {
        Busy::of(self.busy, self.chat)
    }

    pub fn last_said(&self) -> &str {
        &self.last_said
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
        if let Some(text) = said(record) {
            // One's own words are on screen already; a prompt nobody typed was announced. Words
            // of one's own sent before these and never echoed (refused, or lost) are let go
            // with them, so one that never comes back cannot hold up every later echo.
            let trimmed = text.trim();
            if let Some(index) = self.sourced.iter().position(|known| known.trim() == trimmed) {
                self.sourced.remove(index);
            } else if let Some(index) = self.mine.iter().position(|(_, mine)| mine == trimmed) {
                self.mine.drain(..=index);
            } else {
                observed.said = Some(text.clone());
            }
            self.last_said = text;
        }
        match &record.body {
            FromHub::Event(RunEvent::Agent(AgentEvent::AgentStart)) if !record.is_chat() => {
                self.busy = true;
                self.started.get_or_insert_with(Instant::now);
            }
            FromHub::TaskStarted { .. } => {
                self.busy = true;
                self.started = Some(Instant::now());
            }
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
            FromHub::AgentSettled(_) => {
                self.busy = false;
                observed.took = self.started.take().map(|at| at.elapsed());
            }
            FromHub::SourcedPrompt(sourced) => self.sourced.push(sourced.text.clone()),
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
            return typed(&line, &self.waiting(), self.busy(), answering);
        }
        typed(line, &self.waiting(), self.busy(), answering)
    }
}

/// Turn a typed line into a command. `waiting` holds the ids of unanswered approvals, oldest
/// first.
pub fn typed(line: &str, waiting: &[String], busy: Busy, answering: Answering) -> Typed {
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
        // For after the run; while idle it is simply the next message.
        "/followup" if !rest.is_empty() => match busy {
            Busy::Working | Busy::BehindChat => {
                Typed::Command(json!({ "id": new_id(), "type": "follow_up", "message": rest }))
            }
            Busy::Idle => Typed::Command(message(&new_id(), rest)),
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
        "/admit" | "/refuse" | "/task" => Typed::Command(message(&new_id(), line)),
        _ if word.starts_with(['/', '!']) && busy == Busy::Working => {
            Typed::Local("Commands wait until the run ends; /abort stops it, plain text steers it.".into())
        }
        _ => Typed::Command(message(&new_id(), line)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(line: Value) -> HubRecord {
        serde_json::from_value(line).unwrap()
    }

    fn conversation(chat: bool) -> Conversation {
        Conversation::new(&Hello { chat: chat.then(|| "fast".to_string()), ..Default::default() })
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
        assert_eq!(typed("/detach", &[], Busy::Idle, bare), Typed::Leave);
        let Typed::Command(said) = typed("book the room for ten", &[], Busy::Working, bare) else { panic!() };
        assert_eq!((said["type"].clone(), said["message"].clone()), (json!("prompt"), json!("book the room for ten")));
        assert_eq!(said["streamingBehavior"], "steer", "a message to a working Lucia steers her");
        let Typed::Command(stop) = typed("/abort", &waiting, Busy::Working, Answering::Any) else { panic!() };
        assert_eq!(stop["type"], "abort", "a command is a command even while a question waits");

        let Typed::Command(yes) = typed("/approve", &waiting, Busy::Working, bare) else { panic!() };
        assert_eq!((yes["id"].clone(), yes["approved"].clone()), (json!("approval-1"), json!(true)), "the oldest one");
        let Typed::Command(no) = typed("/deny approval-2 use a branch", &waiting, Busy::Working, Answering::Any) else {
            panic!()
        };
        assert_eq!(
            (no["id"].clone(), no["approved"].clone(), no["reason"].clone()),
            (json!("approval-2"), json!(false), json!("use a branch")),
            "a named question answered from the editor"
        );
        assert_eq!(typed("/approve", &[], Busy::Working, bare), Typed::Local("No approval is waiting.".into()));

        // While a question waits, a bare yes or no answers it; in the editor any words do.
        let Typed::Command(yes) = typed("y", &waiting, Busy::Working, bare) else { panic!() };
        assert_eq!((yes["type"].clone(), yes["approved"].clone()), (json!("approval_response"), json!(true)));
        let Typed::Command(steer) = typed("yes please do", &waiting, Busy::Working, bare) else { panic!() };
        assert_eq!(steer["type"], "prompt", "more than a bare yes is a message");
        let Typed::Command(why) = typed("use a branch", &waiting, Busy::Working, Answering::Any) else { panic!() };
        assert_eq!((why["approved"].clone(), why["reason"].clone()), (json!(false), json!("use a branch")));
        let Typed::Command(word) = typed("y", &[], Busy::Idle, bare) else { panic!() };
        assert_eq!(word["message"], "y");

        let Typed::Command(after) = typed("/followup then run the tests", &[], Busy::Working, bare) else { panic!() };
        assert_eq!(
            (after["type"].clone(), after["message"].clone()),
            (json!("follow_up"), json!("then run the tests"))
        );
        assert!(matches!(typed("/model", &[], Busy::BehindChat, bare), Typed::Command(_)), "it waits in the thread");
        assert!(matches!(typed("!ls", &[], Busy::Working, bare), Typed::Local(_)), "not steered into the model");
        // A join answer is the hub's at once, whatever runs.
        let Typed::Command(admit) = typed("/admit 123456", &[], Busy::Working, bare) else { panic!() };
        assert_eq!(admit["message"], "/admit 123456");
        assert!(
            matches!(typed("/refuse 123456", &waiting, Busy::Working, Answering::Any), Typed::Command(c) if c["type"] == "prompt")
        );
    }

    /// One's own words are not shown twice, a review keeps the result coming, and a question
    /// answered elsewhere is said to be.
    #[test]
    fn the_conversation_follows_its_records_once() {
        let mut conversation = conversation(true);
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
        assert_eq!(conversation.busy(), Busy::Idle);
        conversation.observe(&record(json!({ "type": "sourced_prompt", "origin": "timer", "text": "check" })));
        let echoed = record(json!({ "type": "message_end", "message": nypi_ai::Message::user_text("check") }));
        assert_eq!(conversation.observe(&echoed).said, None, "announced, not shown again");
    }

    /// Words the hub trimmed still match their echo, and one that never comes back (refused, or
    /// lost) holds up no later echo (decision D132).
    #[test]
    fn an_echo_that_never_comes_back_stalls_nothing() {
        let mut conversation = conversation(false);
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
        let mut conversation = conversation(true);
        say(&mut conversation, "c-1", "is anything running?");
        // A hub of before decision D136 names no trace: what comes is taken in order.
        conversation.observe(&record(json!({ "type": "response", "id": "c-1", "command": "prompt", "success": true,
                                             "data": { "disposition": "started" } })));
        let first = json!({ "type": "chat_settled", "reply": "Let me look.", "working": true, "lookup": true });
        conversation.observe(&record(first));
        assert!(conversation.replying() && !conversation.idle());
        conversation.observe(&record(json!({ "type": "chat_settled", "reply": "Nothing.", "working": false })));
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
        let mut conversation = conversation(true);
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
    /// something to stop; and a conversation joined while the worker alone runs knows that run.
    #[test]
    fn what_others_started_is_seen_and_kept_apart() {
        let lanes = vec![LaneSummary { id: "t-0".into(), task: "nightly".into(), trace_id: Some("s".into()) }];
        let hello = Hello { chat: Some("fast".into()), busy: true, lanes, ..Default::default() };
        let mut conversation = Conversation::new(&hello);
        assert!(conversation.ready() && !conversation.idle());
        assert_eq!(conversation.busy(), Busy::Idle, "a message goes to chat, and /followup is one");
        say(&mut conversation, "c-1", "hello");
        taken(&mut conversation, "c-1", "a");
        let ended = json!({ "type": "agent_settled", "lane": "t-0", "task": "t-0", "trace_id": "s" });
        conversation.observe(&record(ended));
        assert!(conversation.replying(), "another's task ended, not the reply due here");
        conversation
            .observe(&record(json!({ "type": "chat_settled", "reply": "Hi.", "working": false, "trace_id": "a" })));
        assert!(conversation.idle());

        let alone = Conversation::new(&Hello { busy: true, ..Default::default() });
        assert_eq!((alone.busy(), alone.ready()), (Busy::Working, false));
    }
}
