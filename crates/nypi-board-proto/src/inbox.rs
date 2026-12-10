//! What waits on the user (the home screen's inbox), and the one key each item is known by
//! (decision D123). On the wire every item carries that key as `key`, so the page and NyPi.app
//! read it instead of working it out again; what is acknowledged is named by it. The inbox is
//! the one count of what waits (decision D146): the page's badges and NyPi.app's menu-bar item
//! all read its length, and each item is drawn once, in the conversation.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{TaskRef, TaskStanding};

/// Something that waits on the user.
#[cfg_attr(test, derive(ts_rs::TS), ts(as = "wire::Keyed"))]
#[derive(Clone, Debug, PartialEq)]
pub enum InboxItem {
    /// A tool call waits for a yes or no.
    Approval {
        id: String,
        process: String,
        agent: String,
        tool: String,
        summary: String,
        reason: String,
        task: Option<TaskRef>,
        since: String,
    },
    /// Lucia asked the user something in the conversation and nobody has answered (decision
    /// D146): chat's turn `turn_id`, in which the Principal asked for a decision, with answers
    /// to pick from (`choices`, their labels in order) or a question in words (`question`). It
    /// is that turn and no copy of it: the page marks the turn's own bubble, and the item goes
    /// once the user says anything after the turn, or dismisses it. Only where chat is in front,
    /// and only while the conversation as the page is sent it still holds the turn.
    Decision { turn_id: String, headline: String, question: Option<String>, choices: Vec<String>, since: String },
    /// A task ended asking the user something. Only where no chat is in front (decision D146):
    /// with one, a task's question is the Principal's to decide or to ask as a `Decision`.
    Blocked { task: TaskRef, question: String, since: String },
    /// A task stopped making progress (`stalled`), or its process died before it finished
    /// (`interrupted`). Only where no chat is in front, like `Blocked`.
    Stuck { task: TaskRef, state: TaskStanding, note: String, since: String },
    /// An alert the user has not acknowledged; `record` names the record that raised it.
    Alert { record: String, level: String, message: String, since: String },
    /// A machine or browser asks to join the hub (decision D93): admit it if its code is the one
    /// on its screen. `asker` is `machine` or `browser`.
    Join { id: String, asker: String, name: String, system: String, from: String, code: String, expires: String },
}

impl InboxItem {
    /// What identifies the item across refreshes, and what `Action::Acknowledge` names.
    pub fn key(&self) -> String {
        match self {
            InboxItem::Approval { id, .. } => format!("approval:{id}"),
            InboxItem::Decision { turn_id, .. } => format!("decision:{turn_id}"),
            // With when it began: a task that is answered and blocks again asks anew, even after
            // the user dismissed its last question.
            InboxItem::Blocked { task, since, .. } => format!("blocked:{}@{since}", task.id),
            InboxItem::Stuck { task, since, .. } => format!("stuck:{}@{since}", task.id),
            InboxItem::Alert { record, .. } => format!("alert:{record}"),
            InboxItem::Join { id, .. } => format!("join:{id}"),
        }
    }
}

impl Serialize for InboxItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Keyed<'a> {
            key: String,
            #[serde(flatten, serialize_with = "shape")]
            item: &'a InboxItem,
        }
        fn shape<S: Serializer>(item: &&InboxItem, serializer: S) -> Result<S::Ok, S::Error> {
            wire::Shape::serialize(item, serializer)
        }
        Keyed { key: self.key(), item: self }.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for InboxItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // `key` is worked out from the item, so what is sent is not read back; it may be absent,
        // as it was before decision D123.
        #[derive(Deserialize)]
        struct Keyed {
            #[serde(default)]
            key: Option<String>,
            #[serde(flatten, deserialize_with = "wire::Shape::deserialize")]
            item: InboxItem,
        }
        let Keyed { key, mut item } = Keyed::deserialize(deserializer)?;
        // An alert from before decision D123 had no `record`: its own key was `key`.
        if let (InboxItem::Alert { record, .. }, Some(key)) = (&mut item, key)
            && record.is_empty()
        {
            *record = key.strip_prefix("alert:").unwrap_or(&key).to_string();
        }
        Ok(item)
    }
}

mod wire {
    use serde::{Deserialize, Serialize};

    use super::InboxItem;
    use crate::{TaskRef, TaskStanding};

    /// An item's fields as the wire has them, without its key: serde's `remote` keeps these
    /// variants and fields checked against `InboxItem`'s at compile time.
    #[cfg_attr(test, derive(ts_rs::TS))]
    #[derive(Serialize, Deserialize)]
    #[serde(remote = "InboxItem", tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
    pub(super) enum Shape {
        Approval {
            id: String,
            process: String,
            agent: String,
            tool: String,
            summary: String,
            reason: String,
            task: Option<TaskRef>,
            since: String,
        },
        Decision {
            turn_id: String,
            headline: String,
            question: Option<String>,
            #[serde(default)]
            choices: Vec<String>,
            since: String,
        },
        Blocked {
            task: TaskRef,
            question: String,
            since: String,
        },
        Stuck {
            task: TaskRef,
            state: TaskStanding,
            note: String,
            since: String,
        },
        Alert {
            #[serde(default)]
            record: String,
            level: String,
            message: String,
            since: String,
        },
        Join {
            id: String,
            asker: String,
            name: String,
            system: String,
            from: String,
            code: String,
            expires: String,
        },
    }

    /// What the page reads for an item: its key beside its fields.
    #[cfg(test)]
    #[derive(ts_rs::TS)]
    pub(super) struct Keyed {
        #[allow(dead_code)]
        key: String,
        #[allow(dead_code)]
        #[ts(flatten)]
        item: Shape,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_item_carries_its_key_and_reads_without_one() {
        let task = TaskRef { id: "t1".into(), goal: "g".into() };
        let blocked = InboxItem::Blocked { task, question: "which?".into(), since: "2026-11-30T09:00:00Z".into() };
        let wire = serde_json::to_value(&blocked).unwrap();
        assert_eq!(wire["key"], "blocked:t1@2026-11-30T09:00:00Z");
        assert_eq!(wire["kind"], "blocked");
        assert_eq!(serde_json::from_value::<InboxItem>(wire.clone()).unwrap(), blocked);
        // As a board before D123 sent it: no key.
        let mut bare = wire;
        bare.as_object_mut().unwrap().remove("key");
        assert_eq!(serde_json::from_value::<InboxItem>(bare).unwrap(), blocked);
        // A key that disagrees is not believed: the item's own fields name it.
        let lying = serde_json::json!({ "key": "join:x", "kind": "join", "id": "j1", "asker": "machine", "name": "n",
            "system": "s", "from": "f", "code": "123456", "expires": "e" });
        assert_eq!(serde_json::from_value::<InboxItem>(lying).unwrap().key(), "join:j1");
    }

    /// Decision D146: a decision is named by the turn that asked it, so acknowledging it and
    /// finding its bubble need nothing else.
    #[test]
    fn a_decision_is_keyed_by_its_turn() {
        let decision = InboxItem::Decision {
            turn_id: "c-7f3a".into(),
            headline: "The importer fix is ready".into(),
            question: Some("Merge it?".into()),
            choices: vec!["Merge".into(), "Not now".into()],
            since: "2026-12-10T09:00:00Z".into(),
        };
        let wire = serde_json::to_value(&decision).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({ "key": "decision:c-7f3a", "kind": "decision", "turnId": "c-7f3a",
                "headline": "The importer fix is ready", "question": "Merge it?", "choices": ["Merge", "Not now"],
                "since": "2026-12-10T09:00:00Z" })
        );
        assert_eq!(serde_json::from_value::<InboxItem>(wire).unwrap(), decision);
        // A question in words alone: no choices, and none need be sent.
        let asked = serde_json::json!({ "kind": "decision", "turnId": "c-1", "headline": "h", "question": "Which?",
            "since": "t" });
        let asked = serde_json::from_value::<InboxItem>(asked).unwrap();
        assert_eq!(asked.key(), "decision:c-1");
        assert!(matches!(asked, InboxItem::Decision { ref choices, .. } if choices.is_empty()));
    }

    #[test]
    fn an_alert_from_before_its_record_was_named_keeps_its_key() {
        let old =
            serde_json::json!({ "kind": "alert", "key": "s1:3", "level": "warning", "message": "disk", "since": "t" });
        let alert = serde_json::from_value::<InboxItem>(old).unwrap();
        assert_eq!(alert.key(), "alert:s1:3");
        let wire = serde_json::to_value(&alert).unwrap();
        assert_eq!((wire["key"].as_str(), wire["record"].as_str()), (Some("alert:s1:3"), Some("s1:3")));
        assert_eq!(serde_json::from_value::<InboxItem>(wire).unwrap(), alert);
    }
}
