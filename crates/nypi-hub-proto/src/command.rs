//! Every command an interface sends the hub (decision D155): Pi's RPC command records the hub
//! carries out itself, NyPi's own beside them (an approval's answer, a draft, an admin command),
//! and Pi's runtime commands, carried as they came for the runtime to read. What records are to
//! the hub's way out (`from_hub.rs`, decision D128), `Command` is to its way in: the hub's
//! senders in process build it typed and hand it over as it is, and a line from a socket or
//! stdin is read into it once, where it arrives (`Request::read`).
//!
//! One command is one JSON object per line, tagged by `type`, with Pi's field names, and an `id`
//! the response repeats; the shapes are those Pi and every older interface send. A field the hub
//! does not know is let go. A line of one of the hub's own types whose fields do not read is
//! refused, under its id and type, never taken for something else.

use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::{AmbientFocus, Response};

/// One line an interface sends: the command and the id its response repeats (any JSON value,
/// as Pi's are; none for a command nobody waits on).
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: Option<Value>,
    pub command: Command,
}

/// What a line asks of the hub.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// Words for Lucia: the user's own, or, with a `source`, a prompt that is not.
    Prompt(Prompt),
    /// Into the run under way, at its next turn.
    Steer {
        #[serde(default)]
        message: String,
    },
    /// For when the run under way would otherwise end.
    FollowUp {
        #[serde(default)]
        message: String,
    },
    ClearQueue,
    Abort,
    /// End a retry's wait.
    AbortRetry,
    /// Stop the user's own shell command.
    AbortBash,
    /// The user's own shell command, shown to the model unless excluded.
    Bash {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        #[serde(rename = "excludeFromContext", default, skip_serializing_if = "is_false")]
        exclude_from_context: bool,
        /// Where its sender is: the command runs there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focus: Option<AmbientFocus>,
    },
    /// The answer to an approval, under the Inspector's id (which is also the line's `id`).
    ApprovalResponse {
        #[serde(default)]
        id: String,
        #[serde(default)]
        approved: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The draft being typed, for recall (decision D34).
    Typing {
        #[serde(default)]
        text: String,
    },
    GetState,
    /// Start interactive QR binding on the local user socket.
    WechatLogin,
    /// Offer an out-of-band notice to the daemon's one bound account. Local user socket only.
    WechatNotice {
        #[serde(default)]
        text: String,
    },
    /// One of the hub's own commands (decision D96), on a connection of its own: `argv` are the
    /// words after `nypi`, `input` what it reads in place of a terminal, and `cwd` the folder it
    /// was typed in, which only the hub's own machine names (decision D153).
    Admin {
        #[serde(default)]
        argv: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<Hidden>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
    },
    /// The receiver successfully displayed the preceding admin result on this connection.
    NoticesDisplayed,
    /// Start showing this terminal the notices that nobody has delivered yet.
    ReadMissedNotices,
    /// The receiving terminal displayed this particular notice on this connection.
    NoticeDisplayed {
        notice: String,
    },
    /// One of Pi's runtime commands (models, the session tree, compaction, statistics), or one
    /// this version does not know: the line as it came, which the hub reads. Neither read nor
    /// written by the derived code: `Request::read` puts every line of another type here, and a
    /// `Request` is written as that line again.
    #[serde(skip)]
    Runtime(Value),
}

/// The types of the hub's own commands: a line of any other type is `Command::Runtime`.
const OWN: [&str; 17] = [
    "prompt",
    "steer",
    "follow_up",
    "clear_queue",
    "abort",
    "abort_retry",
    "abort_bash",
    "bash",
    "approval_response",
    "typing",
    "get_state",
    "admin",
    "wechat_login",
    "wechat_notice",
    "notices_displayed",
    "read_missed_notices",
    "notice_displayed",
];

impl Command {
    /// Its `type`, the name its response repeats.
    pub fn kind(&self) -> &str {
        match self {
            Command::Prompt(_) => "prompt",
            Command::Steer { .. } => "steer",
            Command::FollowUp { .. } => "follow_up",
            Command::ClearQueue => "clear_queue",
            Command::Abort => "abort",
            Command::AbortRetry => "abort_retry",
            Command::AbortBash => "abort_bash",
            Command::Bash { .. } => "bash",
            Command::ApprovalResponse { .. } => "approval_response",
            Command::Typing { .. } => "typing",
            Command::GetState => "get_state",
            Command::WechatLogin => "wechat_login",
            Command::WechatNotice { .. } => "wechat_notice",
            Command::Admin { .. } => "admin",
            Command::NoticesDisplayed => "notices_displayed",
            Command::ReadMissedNotices => "read_missed_notices",
            Command::NoticeDisplayed { .. } => "notice_displayed",
            Command::Runtime(line) => line.get("type").and_then(Value::as_str).unwrap_or_default(),
        }
    }

    /// Asked from `focus` when it asks for work (a prompt, a shell command) and does not say
    /// where from: the focus of the connection it came on.
    pub fn from_focus(mut self, at: &AmbientFocus) -> Command {
        if let Command::Prompt(Prompt { focus, .. }) | Command::Bash { focus, .. } = &mut self
            && focus.is_none()
        {
            *focus = Some(at.clone());
        }
        self
    }
}

impl Request {
    pub fn new(id: Option<String>, command: Command) -> Request {
        Request { id: id.map(Value::String), command }
    }

    /// Read one line an interface sent: the request, or the response that refuses it (a line
    /// that is no JSON object, or one of the hub's own types whose fields do not read).
    pub fn read(line: &str) -> Result<Request, Response> {
        match serde_json::from_str::<Value>(line) {
            Ok(value) => Request::from_value(value),
            Err(error) => Err(Response::failed(None, "parse", format!("Failed to parse command: {error}"))),
        }
    }

    /// `read`, for a line already parsed (the daemon looks for its own lines first).
    pub fn from_value(value: Value) -> Result<Request, Response> {
        let Value::Object(fields) = &value else {
            return Err(Response::failed(None, "parse", "Failed to parse command: expected a JSON object"));
        };
        let id = fields.get("id").cloned();
        let kind = fields.get("type").and_then(Value::as_str).unwrap_or_default().to_string();
        if !OWN.contains(&kind.as_str()) {
            return Ok(Request { id, command: Command::Runtime(value) });
        }
        match serde_json::from_value(value) {
            Ok(command) => Ok(Request { id, command }),
            Err(error) => Err(Response::failed(id, &kind, format!("Failed to parse command: {error}"))),
        }
    }
}

/// Written as the line it is: the command's fields, and `id` beside them unless the command has
/// one of its own (an approval's answer, whose `id` is the approval's).
impl Serialize for Request {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut line = match &self.command {
            Command::Runtime(line) => line.clone(),
            own => serde_json::to_value(own).map_err(serde::ser::Error::custom)?,
        };
        if let (Some(id), Value::Object(fields)) = (&self.id, &mut line) {
            fields.entry("id").or_insert_with(|| id.clone());
        }
        line.serialize(serializer)
    }
}

/// Words for Lucia (Pi's `prompt`, with NyPi's fields beside Pi's).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prompt {
    /// The hub scheduler's persisted occurrence. Only its in-process order can carry this.
    #[serde(skip)]
    pub occurrence: Option<u64>,
    #[serde(default)]
    pub message: String,
    /// The specific chat decision the user is answering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// How it joins a run under way, when one is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming_behavior: Option<StreamingBehavior>,
    /// Where its sender is: what it asks for is done there (decision D79).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<AmbientFocus>,
    /// What the user attached (decision D141), by vault path, never their bytes.
    #[serde(default, deserialize_with = "or_none", skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    /// The pulse source of a prompt that is not the user's words (a fired schedule, material
    /// handed in, a review asked for), as the hub's bus names it; the user's own words have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Value>,
    /// Where such a prompt came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// The pulse that led to it: the timer firing in the hub, for the causal chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// The vault note material handed in was saved as (the inbound webhook's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Prompt {
    /// The user's words.
    pub fn said(message: impl Into<String>) -> Prompt {
        Prompt { message: message.into(), ..Prompt::default() }
    }
}

/// How a prompt sent while a run is under way joins it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StreamingBehavior {
    /// Into the next turn.
    Steer,
    /// When the run would otherwise end.
    FollowUp,
}

/// Where a prompt that is not the user's words came from: the word the ledger and the traces
/// keep for it. One this version does not know is kept as it was said.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Origin {
    /// A schedule fired (`timer`).
    Timer,
    /// Material came in through the inbound webhook (`inbox`).
    Inbox,
    /// A Global Duty Review asked for by hand, `nypi review run` (`dmn`, the word every ledger
    /// and trace since D37 keeps).
    Review,
    /// A Global Duty Review asked for by hand with the goals first, `nypi goals review` (`goals`).
    GoalsReview,
    Other(String),
}

impl Origin {
    pub fn as_str(&self) -> &str {
        match self {
            Origin::Timer => "timer",
            Origin::Inbox => "inbox",
            Origin::Review => "dmn",
            Origin::GoalsReview => "goals",
            Origin::Other(word) => word,
        }
    }
}

impl std::fmt::Display for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<String> for Origin {
    fn from(word: String) -> Origin {
        match word.as_str() {
            "timer" => Origin::Timer,
            "inbox" => Origin::Inbox,
            "dmn" => Origin::Review,
            "goals" => Origin::GoalsReview,
            _ => Origin::Other(word),
        }
    }
}

impl From<Origin> for String {
    fn from(origin: Origin) -> String {
        match origin {
            Origin::Other(word) => word,
            known => known.as_str().to_string(),
        }
    }
}

/// One file the user attached, as a prompt names it (decision D141): where it is in the vault,
/// never its bytes. The hub checks each against the vault again, whoever sent it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Attachment {
    /// `attachments/<name>`.
    pub path: String,
    pub name: String,
    pub mime_type: String,
    pub bytes: u64,
}

/// What an admin command reads in place of a terminal (the value of `secrets set`): never
/// shown, not even by `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Hidden(pub String);

impl std::fmt::Debug for Hidden {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hidden(..)")
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A list that may be `null`, read as none (as the hub always read it).
fn or_none<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn read(line: Value) -> Request {
        Request::from_value(line.clone()).unwrap_or_else(|refused| panic!("{line} refused: {refused:?}"))
    }

    /// Every command as Pi and the hub's interfaces have always sent it: read, and written back
    /// the same (with what is left out when it says nothing, as the hub's own senders do).
    #[test]
    fn every_command_keeps_its_wire_shape() {
        let focus = json!({ "device": "mini", "cwd": "/srv/app" });
        let lines = [
            json!({ "id": "c-1", "type": "prompt", "message": "hi" }),
            json!({ "id": 7, "type": "prompt", "message": "and this", "streamingBehavior": "followUp", "focus": focus }),
            json!({ "id": "c-2", "type": "prompt", "message": "", "attachments": [
                { "path": "attachments/shot.png", "name": "shot.png", "mimeType": "image/png", "bytes": 12 }
            ] }),
            json!({ "type": "prompt", "message": "Check the build", "source": { "type": "timer", "schedule": "s-1" },
                    "origin": "timer", "cause": "p-9", "focus": { "cwd": "/srv" } }),
            json!({ "type": "prompt", "message": "File it", "source": { "type": "module", "name": "webhook" },
                    "origin": "inbox", "note": "00-inbox/a.md" }),
            json!({ "id": "c-3", "type": "prompt", "message": "", "source": { "type": "dmn" }, "origin": "dmn" }),
            json!({ "id": "c-4", "type": "prompt", "message": "Goals first", "source": { "type": "dmn" },
                    "origin": "goals" }),
            json!({ "type": "prompt", "message": "x", "source": { "type": "dmn" }, "origin": "later" }),
            json!({ "id": "s", "type": "steer", "message": "left instead" }),
            json!({ "type": "follow_up", "message": "then the tests" }),
            json!({ "id": "q", "type": "clear_queue" }),
            json!({ "id": "a", "type": "abort" }),
            json!({ "id": "r", "type": "abort_retry" }),
            json!({ "id": "b", "type": "abort_bash" }),
            json!({ "id": "b", "type": "bash", "command": "ls", "excludeFromContext": true, "focus": focus }),
            json!({ "type": "bash" }),
            json!({ "type": "approval_response", "id": "a1b2", "approved": true }),
            json!({ "type": "approval_response", "id": "a1b2", "approved": false, "reason": "use a branch" }),
            json!({ "type": "typing", "text": "a draft" }),
            json!({ "id": 1, "type": "get_state" }),
            json!({ "type": "wechat_login" }),
            json!({ "type": "notices_displayed" }),
            json!({ "type": "read_missed_notices" }),
            json!({ "type": "notice_displayed", "notice": "n-one" }),
            json!({ "type": "wechat_notice", "text":"ready" }),
            json!({ "type": "admin", "argv": ["tasks", "list"] }),
            json!({ "type": "admin", "argv": ["secrets", "set", "k"], "input": "s3cret", "cwd": "/code" }),
            // Pi's runtime commands, as they came.
            json!({ "id": "m", "type": "set_model", "provider": "faux", "modelId": "faux-1" }),
            json!({ "type": "set_follow_up_mode", "mode": "sideways" }),
            json!({ "type": "fork" }),
            json!({ "type": "nonsense", "anything": [1, 2] }),
            json!({ "no": "type" }),
        ];
        let mut seen = std::collections::BTreeSet::new();
        for line in lines {
            let request = read(line.clone());
            assert_eq!(serde_json::to_value(&request).unwrap(), line, "written back as it was read");
            let own = OWN.contains(&request.command.kind());
            if own {
                seen.insert(request.command.kind().to_owned());
            }
            assert_eq!(own, !matches!(request.command, Command::Runtime(_)), "{line}");
            assert_eq!(request.command.kind(), line["type"].as_str().unwrap_or_default());
        }
        // Every owned command is exercised with its real wire fields, including required receipt ids.
        assert_eq!(seen, OWN.iter().map(|kind| (*kind).to_owned()).collect());
    }

    #[test]
    fn a_command_reads_as_what_it_asks() {
        let prompt = read(json!({ "id": 7, "type": "prompt", "message": "hi", "streamingBehavior": "steer",
                                  "images": [], "later": true }));
        assert_eq!(prompt.id, Some(json!(7)));
        let Command::Prompt(said) = prompt.command else { panic!("a prompt") };
        assert_eq!(said.streaming_behavior, Some(StreamingBehavior::Steer));
        assert_eq!(said, Prompt { streaming_behavior: Some(StreamingBehavior::Steer), ..Prompt::said("hi") });
        // The target survives a hub wire round trip independently of the ambient folder.
        let wire = json!({ "type": "prompt", "message": "later", "replyTo": "c-b",
            "focus": { "cwd": "/tmp/notes on lab" } });
        let request = read(wire);
        let Command::Prompt(prompt) = &request.command else { panic!("a prompt") };
        assert_eq!(prompt.reply_to.as_deref(), Some("c-b"));
        assert!(prompt.focus.as_ref().unwrap().device.is_none());
        assert_eq!(serde_json::to_value(request).unwrap()["replyTo"], "c-b");
        // `null` is none, as the hub always read it.
        let attached = read(json!({ "type": "prompt", "message": "x", "attachments": null, "reason": null }));
        assert!(matches!(attached.command, Command::Prompt(Prompt { ref attachments, .. }) if attachments.is_empty()));
        let answer = read(json!({ "type": "approval_response", "id": "a1", "approved": true, "reason": null }));
        assert_eq!(answer.id, Some(json!("a1")), "an answer's id is the approval's");
        assert_eq!(answer.command, Command::ApprovalResponse { id: "a1".into(), approved: true, reason: None });
        let origins = ["timer", "inbox", "dmn", "goals", "later"].map(|word| Origin::from(word.to_string()));
        assert_eq!(
            origins,
            [Origin::Timer, Origin::Inbox, Origin::Review, Origin::GoalsReview, Origin::Other("later".into())]
        );
        assert_eq!(origins.map(|origin| origin.to_string()), ["timer", "inbox", "dmn", "goals", "later"]);
        // A secret read in place of a terminal is never shown.
        let admin = read(json!({ "type": "admin", "argv": ["secrets", "set", "k"], "input": "s3cret" }));
        assert!(!format!("{admin:?}").contains("s3cret"));
    }

    /// A line that is not a command is refused under what it says of itself, never taken for
    /// another command.
    #[test]
    fn what_does_not_read_is_refused_as_what_it_is() {
        let refused = Request::read("not json").unwrap_err();
        assert_eq!((refused.id.as_ref(), refused.command.as_str(), refused.success), (None, "parse", false));
        assert!(refused.error.unwrap().starts_with("Failed to parse command: "));
        let refused = Request::read("[1]").unwrap_err();
        assert_eq!(refused.error.as_deref(), Some("Failed to parse command: expected a JSON object"));
        let broken = json!({ "id": "c-1", "type": "prompt", "message": "x", "attachments": "attachments/shot.png" });
        let refused = Request::from_value(broken).unwrap_err();
        assert_eq!((refused.id, refused.command.as_str()), (Some(json!("c-1")), "prompt"));
        let why = refused.error.unwrap();
        assert!(why.starts_with("Failed to parse command: invalid type: string"), "what is wrong is said: {why}");
        let odd = json!({ "id": 2, "type": "prompt", "message": "x", "streamingBehavior": "sideways" });
        assert_eq!(Request::from_value(odd).unwrap_err().command, "prompt");
    }

    #[test]
    fn work_is_asked_from_where_its_sender_is() {
        let here = AmbientFocus { device: Some("mini".into()), cwd: "/srv/app".into() };
        let there = AmbientFocus { device: None, cwd: "/x".into() };
        let prompt = Command::Prompt(Prompt::said("hi")).from_focus(&here);
        assert!(matches!(&prompt, Command::Prompt(Prompt { focus: Some(focus), .. }) if *focus == here));
        assert_eq!(prompt.clone().from_focus(&there), prompt, "what it says is kept");
        let bash = Command::Bash { command: Some("ls".into()), exclude_from_context: false, focus: None };
        assert!(matches!(bash.from_focus(&here), Command::Bash { focus: Some(_), .. }));
        assert_eq!(Command::GetState.from_focus(&here), Command::GetState, "only what asks for work");
        let steer = Command::Steer { message: "x".into() };
        assert_eq!(steer.clone().from_focus(&here), steer);
        // The id goes beside the command's own fields, and an answer's own id stays.
        let sent = Request::new(Some("c-9".into()), Command::Abort);
        assert_eq!(serde_json::to_value(&sent).unwrap(), json!({ "id": "c-9", "type": "abort" }));
        let answer = Command::ApprovalResponse { id: "a1".into(), approved: false, reason: Some("no".into()) };
        assert_eq!(
            serde_json::to_value(Request::new(None, answer)).unwrap(),
            json!({ "type": "approval_response", "id": "a1", "approved": false, "reason": "no" })
        );
    }
}
