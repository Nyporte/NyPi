// What NyPi.app reads and writes of the board's wire types (crates/nypi-board-proto, decision
// D123): the CSRF value `/api/hello` answers, the actions a notification's buttons send and what
// the board answers them (decision D158), the events of the live stream and the parts of them the
// app follows, the inbox items it counts and posts banners for, and the conversation's turns. The
// board's JSON is read and written here and nowhere else in the app (scripts/check-macos-contract.sh
// holds it); Foundation only, so that the same script compiles it with a check against the golden
// contract fixture (crates/nypi-board-proto/contract/golden.json) that the Rust types and the page
// are held to.
import Foundation

/// A JSON object from the board's bytes; nil for anything else.
private func object(_ data: Data) -> [String: Any]? {
    (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
}

/// The CSRF value an action must carry, as `/api/hello` answers it (`{"csrf": "…"}`).
func helloCsrf(_ data: Data) -> String? {
    object(data)?["csrf"] as? String
}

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

    /// The request's body.
    var body: Data? { try? JSONSerialization.data(withJSONObject: json) }
}

/// What the board answered an action (`nypi_board_proto::ActionResult`, decision D158): whether
/// it was done, the outcome's code (`Outcome`'s `code` tag, which `Words.answer` words), the
/// board's own words for why, and the name and trust an `admitted` or `turnedAway` outcome names.
/// An outcome the app does not know still reads, by its code.
struct ActionAnswer {
    let ok: Bool
    let code: String
    let detail: String
    let name: String
    let execOnly: Bool

    init?(_ result: [String: Any]) {
        guard let ok = result["ok"] as? Bool, let outcome = result["outcome"] as? [String: Any],
              let code = outcome["code"] as? String else { return nil }
        self.ok = ok
        self.code = code
        detail = result["detail"] as? String ?? ""
        name = outcome["name"] as? String ?? ""
        execOnly = outcome["execOnly"] as? Bool ?? false
    }

    init?(data: Data) {
        guard let result = object(data) else { return nil }
        self.init(result)
    }
}

/// One event of the live stream: the JSON object of its `data:` lines, joined; nil when it is not one.
func liveEventObject(_ text: String) -> [String: Any]? {
    object(Data(text.utf8))
}

/// The live stream's events the app follows, by the name the stream gives them (the `event` tag of
/// their JSON). `now` and `chat` hold what they carry under their own name
/// (`{"event": "now", "now": {…}}`); `chatTurns` holds a list under `turns`.
enum LiveEventName {
    static let now = "now"
    /// The whole conversation: as the stream opens, and again after it fell behind.
    static let chat = "chat"
    /// The turns added or changed since the stream last said (decision D127), each whole.
    static let chatTurns = "chatTurns"
}

/// What a `now` or `chat` event of the live stream carries.
func liveBody(_ name: String, _ json: [String: Any]) -> [String: Any]? {
    guard name == LiveEventName.now || name == LiveEventName.chat else { return nil }
    return json[name] as? [String: Any]
}

/// The devices of the home screen (`Now.devices`) that are connected now.
func devicesLinked(_ now: [String: Any]) -> Int {
    let devices = now["devices"] as? [[String: Any]] ?? []
    // The hub itself is online even with no other device linked to it.
    return devices.filter { ($0["connected"] as? Bool ?? false) && $0["role"] as? String != "hub" }.count
}

/// One item of the home screen's inbox (`nypi_board_proto::InboxItem`), read as far as the app
/// needs it. An item missing a field the app reads is not read at all.
struct InboxEntry {
    enum Need {
        case approval(id: String, tool: String, summary: String, reason: String, task: String?)
        case join(id: String, code: String, name: String, asker: String, from: String)
        /// Something Lucia asked in the conversation that nobody answered yet (decision D146),
        /// named by the turn that asked it. The app counts it and posts no banner of its own:
        /// that turn is one of Lucia's own replies, which has its banner already
        /// (`ChatTurnEntry.proactive`).
        case decision(turn: String)
        /// A kind the app posts no banner for (`alert`), or one it does not know yet.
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
        case "decision":
            guard let turn = item["turnId"] as? String else { return nil }
            need = .decision(turn: turn)
        default:
            need = .other(kind: kind)
        }
        // The board names every item (decision D123); the app never works a key out itself.
        guard let key = item["key"] as? String, !key.isEmpty else { return nil }
        self.key = key
    }
}

/// The inbox of the home screen, the items the app can read.
func inboxEntries(_ now: [String: Any]) -> [InboxEntry] {
    (now["inbox"] as? [[String: Any]] ?? []).compactMap(InboxEntry.init)
}

/// One turn of the conversation (`nypi_board_proto::ChatTurn`), as far as the app reads it.
struct ChatTurnEntry {
    let at: Date?
    let id: String
    let reply: String
    /// Lucia spoke on her own: a stimulus from the Principal, not an answer to the user.
    let proactive: Bool
    /// A stimulus the conversation had already covered: nothing was shown.
    let skipped: Bool
    /// Lucia asks the user to decide: her stimulus offers choices or asks a question, the test the
    /// board makes for the inbox's decisions (`open_decisions` in nypi-board's records.rs).
    let decision: Bool

    init?(_ turn: [String: Any]) {
        guard let id = turn["turnId"] as? String, let reply = turn["replyText"] as? String,
              let origin = turn["origin"] as? String, let skipped = turn["skipped"] as? Bool else { return nil }
        self.id = id
        self.at = (turn["at"] as? String).flatMap(parseDate)
        self.reply = reply
        proactive = origin == "principalStimulus"
        self.skipped = skipped
        let stimulus = turn["stimulus"] as? [String: Any]
        let choices = stimulus?["choices"] as? [Any] ?? []
        let asked = (stimulus?["askUser"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        decision = proactive && (!choices.isEmpty || !asked.isEmpty)
    }
}

/// The conversation's turns (`ChatView.turns`), the ones the app can read.
func chatTurns(_ view: [String: Any]) -> [ChatTurnEntry] {
    (view["turns"] as? [[String: Any]] ?? []).compactMap(ChatTurnEntry.init)
}

/// The turns a `chatTurns` event carries (`LiveEvent::ChatTurns`), the ones the app can read. The
/// event and a `ChatView` both hold them under `turns`.
func changedTurns(_ event: [String: Any]) -> [ChatTurnEntry] {
    chatTurns(event)
}

func parseDate(_ text: String) -> Date? {
    let formatter = ISO8601DateFormatter()
    formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
    if let date = formatter.date(from: text) { return date }
    formatter.formatOptions = [.withInternetDateTime]
    // chrono writes up to nine digits of a second, which the formatter does not read: cut them.
    if let dot = text.firstIndex(of: "."), let zone = text[dot...].firstIndex(where: { $0 == "+" || $0 == "-" || $0 == "Z" }) {
        return formatter.date(from: String(text[..<dot]) + String(text[zone...]))
    }
    return formatter.date(from: text)
}

/// A bounded receipt window and time watermark keep old unanswered turns quiet on reconnect.
struct TurnReceipts: Equatable {
    private var initialized: Bool
    private var recent: [String]
    private var newest: Date

    init(saved: [String: Any]?) {
        initialized = saved != nil
        recent = saved?["ids"] as? [String] ?? []
        newest = saved?["newest"] as? Date ?? .distantPast
    }

    var saved: [String: Any] { ["ids": recent, "newest": newest] }

    mutating func observe(_ turns: [ChatTurnEntry]) -> [ChatTurnEntry] {
        let prior = newest
        var known = Set(recent)
        var fresh = [ChatTurnEntry]()
        for turn in turns where turn.proactive && !turn.skipped && !turn.reply.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            if let at = turn.at, at < prior { continue }
            guard known.insert(turn.id).inserted else { continue }
            if let at = turn.at { newest = max(newest, at) }
            recent.append(turn.id)
            if initialized { fresh.append(turn) }
        }
        recent = Array(recent.suffix(512))
        initialized = true
        return fresh
    }
}
