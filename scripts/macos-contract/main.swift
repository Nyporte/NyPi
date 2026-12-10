// Checks what NyPi.app reads and writes of the board's wire types (apps/macos/BoardWire.swift)
// against the golden contract fixture (crates/nypi-board-proto/contract/golden.json) that the Rust
// types and the page are held to (decision D123). Built and run by scripts/check-macos-contract.sh;
// it lives outside apps/macos so the app's own build never compiles it.
import Foundation

var failures: [String] = []
func check(_ ok: Bool, _ what: @autoclosure () -> String) {
    if !ok { failures.append(what()) }
}

guard CommandLine.arguments.count == 2,
      let data = FileManager.default.contents(atPath: CommandLine.arguments[1]),
      let golden = (try? JSONSerialization.jsonObject(with: data)) as? [String: [Any]] else {
    FileHandle.standardError.write(Data("usage: check-macos-contract <golden.json>\n".utf8))
    exit(2)
}

func examples(_ name: String) -> [[String: Any]] {
    golden[name] as? [[String: Any]] ?? []
}

// Actions: each one the app sends is, as JSON, one of the fixture's.
func sent(_ example: [String: Any]) -> BoardAction? {
    switch example["action"] as? String {
    case "approve":
        return (example["id"] as? String).map { .approve(id: $0) }
    case "deny":
        // The app sends no reason; the fixture's deny without one is what it must match.
        return example["reason"] is NSNull ? (example["id"] as? String).map { .deny(id: $0) } : nil
    case "admit":
        guard let code = example["code"] as? String, let execOnly = example["execOnly"] as? Bool else { return nil }
        return .admit(code: code, execOnly: execOnly)
    case "refuse":
        return (example["code"] as? String).map { .refuse(code: $0) }
    default:
        return nil
    }
}

var actionsMatched = Set<String>()
for example in examples("Action") {
    guard let action = sent(example), let name = example["action"] as? String else { continue }
    actionsMatched.insert(name)
    check(NSDictionary(dictionary: action.json).isEqual(to: example),
          "BoardAction .\(name) sends \(action.json), but the board's Action reads \(example)")
}
for name in ["approve", "deny", "admit", "refuse"] {
    check(actionsMatched.contains(name), "no fixture Action matches what BoardAction sends for \(name)")
}

// The live stream: the events the app follows carry their body under their own name.
let events = examples("LiveEvent")
var nows = examples("Now")
var chats: [[String: Any]] = []
for name in [LiveEventName.now, LiveEventName.chat] {
    check(events.contains { $0["event"] as? String == name }, "the fixture has no \(name) event")
}
for event in events {
    guard let name = event["event"] as? String else {
        failures.append("a LiveEvent without its event name: \(event)")
        continue
    }
    guard name == LiveEventName.now || name == LiveEventName.chat else { continue }
    guard let body = liveBody(name, event) else {
        failures.append("the app finds nothing in the \(name) event \(event)")
        continue
    }
    if name == LiveEventName.now { nows.append(body) } else { chats.append(body) }
}

// The inbox: every item read, by the board's key only (decision D123): an item without one is not read.
for now in nows {
    let items = now["inbox"] as? [[String: Any]] ?? []
    check(inboxEntries(now).count == items.count, "the app reads \(inboxEntries(now).count) of \(items.count) inbox items")
    for item in items {
        let kind = item["kind"] as? String ?? "?"
        guard let entry = InboxEntry(item) else {
            failures.append("the app cannot read the inbox \(kind) \(item)")
            continue
        }
        check(entry.key == item["key"] as? String, "inbox \(kind): the app keys it \(entry.key), the board \(item["key"] ?? "nothing")")
        switch (kind, entry.need) {
        case ("approval", .approval), ("join", .join), ("blocked", .blocked): break
        case ("decision", .decision(let turn)):
            // The turn that asked it, as the board names it: where a click on the item leads.
            check(turn == item["turnId"] as? String, "inbox decision: the app reads turn \(turn), the board \(item["turnId"] ?? "nothing")")
        case ("approval", _), ("join", _), ("blocked", _), ("decision", _):
            failures.append("inbox \(kind) is not read as one: \(item)")
        default: break
        }
        var bare = item
        bare.removeValue(forKey: "key")
        check(InboxEntry(bare) == nil, "inbox \(kind) without its key is read anyway: the app must take the board's key only")
    }
    let devices = now["devices"] as? [[String: Any]] ?? []
    check(devices.allSatisfy { $0["connected"] is Bool }, "a device without `connected`: \(devices)")
    check(devicesLinked(now) == devices.filter { $0["connected"] as? Bool == true }.count, "devicesLinked miscounts \(devices)")
}

// Every kind the app tells apart is in a home screen of the fixture, so none goes unchecked.
for kind in ["approval", "join", "blocked", "decision"] {
    let held = nows.contains { now in (now["inbox"] as? [[String: Any]] ?? []).contains { $0["kind"] as? String == kind } }
    check(held, "no home screen of the fixture holds an inbox \(kind)")
}

// The conversation: every turn read.
for turn in examples("ChatTurn") {
    check(ChatTurnEntry(turn) != nil, "the app cannot read the turn \(turn)")
}
for event in events where event["event"] as? String == LiveEventName.chatTurns {
    let turns = event["turns"] as? [Any] ?? []
    check(!turns.isEmpty && changedTurns(event).count == turns.count, "the app reads \(changedTurns(event).count) of \(turns.count) turns of a chatTurns event")
}
check(events.contains { $0["event"] as? String == LiveEventName.chatTurns }, "the fixture has no chatTurns event")
for chat in chats {
    let turns = chat["turns"] as? [Any] ?? []
    check(chatTurns(chat).count == turns.count, "the app reads \(chatTurns(chat).count) of \(turns.count) turns of a chat event")
}

if failures.isEmpty {
    print("NyPi.app reads and writes the board's wire types as the golden fixture has them.")
} else {
    FileHandle.standardError.write(Data(("NyPi.app disagrees with the board's contract (decision D123):\n"
        + failures.map { "  - \($0)" }.joined(separator: "\n") + "\n").utf8))
    exit(1)
}
