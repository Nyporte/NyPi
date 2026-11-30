// What NyPi.app reads and writes of the board's wire types (crates/nypi-board-proto, decision
// D123): the actions a notification's buttons send, the parts of the live stream the app follows,
// the inbox items it posts banners for, and the conversation's turns. Foundation only, so that
// scripts/check-macos-contract.sh compiles it with a check against the golden contract fixture
// (crates/nypi-board-proto/contract/golden.json) that the Rust types and the page are held to.
import Foundation

/// What the user answers from a notification. The JSON is exactly what the board's `Action` reads
/// (`#[serde(tag = "action", rename_all = "camelCase", rename_all_fields = "camelCase")]`).
enum BoardAction {
    case approve(id: String)
    case deny(id: String)
    case admit(code: String, execOnly: Bool)
    case refuse(code: String)

    var json: [String: Any] {
        switch self {
        case .approve(let id): return ["action": "approve", "id": id]
        case .deny(let id): return ["action": "deny", "id": id, "reason": NSNull()]
        case .admit(let code, let execOnly): return ["action": "admit", "code": code, "execOnly": execOnly]
        case .refuse(let code): return ["action": "refuse", "code": code]
        }
    }
}

/// The live stream's events the app follows. Each event's JSON holds what it carries under the
/// event's own name (`{"event": "now", "now": {…}}`), and the stream names the event the same way.
enum LiveEventName {
    static let now = "now"
    static let chat = "chat"
}

/// What an event of the live stream carries, when it is one the app follows.
func liveBody(_ name: String, _ json: [String: Any]) -> [String: Any]? {
    guard name == LiveEventName.now || name == LiveEventName.chat else { return nil }
    return json[name] as? [String: Any]
}

/// The devices of the home screen (`Now.devices`) that are connected now.
func devicesLinked(_ now: [String: Any]) -> Int {
    let devices = now["devices"] as? [[String: Any]] ?? []
    return devices.filter { $0["connected"] as? Bool ?? false }.count
}

/// One item of the home screen's inbox (`nypi_board_proto::InboxItem`), read as far as the app
/// needs it. An item missing a field the app reads is not read at all.
struct InboxEntry {
    enum Need {
        case approval(id: String, tool: String, summary: String, reason: String, task: String?)
        case join(id: String, code: String, name: String, asker: String, from: String)
        case blocked(task: String, goal: String, question: String)
        /// A kind the app posts no banner for (`stuck`, `alert`), or one it does not know yet.
        case other(kind: String)
    }

    /// The board's own name for the item (`InboxItem::key`): what the app keeps its banners by.
    let key: String
    let need: Need

    init?(_ item: [String: Any]) {
        guard let kind = item["kind"] as? String else { return nil }
        switch kind {
        case "approval":
            guard let id = item["id"] as? String, let tool = item["tool"] as? String,
                  let summary = item["summary"] as? String, let reason = item["reason"] as? String else { return nil }
            need = .approval(id: id, tool: tool, summary: summary, reason: reason,
                             task: (item["task"] as? [String: Any])?["id"] as? String)
        case "join":
            guard let id = item["id"] as? String, let code = item["code"] as? String, let name = item["name"] as? String,
                  let asker = item["asker"] as? String, let from = item["from"] as? String else { return nil }
            need = .join(id: id, code: code, name: name, asker: asker, from: from)
        case "blocked":
            guard let task = item["task"] as? [String: Any], let id = task["id"] as? String,
                  let goal = task["goal"] as? String, let question = item["question"] as? String else { return nil }
            need = .blocked(task: id, goal: goal, question: question)
        default:
            need = .other(kind: kind)
        }
        // An alert from before decision D123 had its own `key` and no `record`.
        let sent = kind == "alert" && item["record"] == nil ? nil : item["key"] as? String
        guard let key = sent ?? InboxEntry.derivedKey(item, kind: kind) else { return nil }
        self.key = key
    }

    /// The key `InboxItem::key` gives, for an item from a board that did not send it.
    static func derivedKey(_ item: [String: Any], kind: String) -> String? {
        switch kind {
        case "approval", "join":
            return (item["id"] as? String).map { "\(kind):\($0)" }
        case "blocked", "stuck":
            guard let task = (item["task"] as? [String: Any])?["id"] as? String, let since = item["since"] as? String else { return nil }
            return "\(kind):\(task)@\(since)"
        case "alert":
            return ((item["record"] as? String) ?? (item["key"] as? String)).map { "alert:\($0)" }
        default:
            return nil
        }
    }
}

/// The inbox of the home screen, the items the app can read.
func inboxEntries(_ now: [String: Any]) -> [InboxEntry] {
    (now["inbox"] as? [[String: Any]] ?? []).compactMap(InboxEntry.init)
}

/// One turn of the conversation (`nypi_board_proto::ChatTurn`), as far as the app reads it.
struct ChatTurnEntry {
    let id: String
    let reply: String
    /// Lucia spoke on her own: a stimulus from the Principal, not an answer to the user.
    let proactive: Bool
    /// A stimulus the conversation had already covered: nothing was shown.
    let skipped: Bool

    init?(_ turn: [String: Any]) {
        guard let id = turn["turnId"] as? String, let reply = turn["replyText"] as? String,
              let origin = turn["origin"] as? String, let skipped = turn["skipped"] as? Bool else { return nil }
        self.id = id
        self.reply = reply
        proactive = origin == "principalStimulus"
        self.skipped = skipped
    }
}

/// The conversation's turns (`ChatView.turns`), the ones the app can read.
func chatTurns(_ view: [String: Any]) -> [ChatTurnEntry] {
    (view["turns"] as? [[String: Any]] ?? []).compactMap(ChatTurnEntry.init)
}
