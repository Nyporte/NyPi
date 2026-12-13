// Checks what NyPi.app reads and writes of the board's wire types (apps/macos/BoardWire.swift)
// against the golden contract fixture (crates/nypi-board-proto/contract/golden.json) that the Rust
// types and the page are held to (decision D123). Built and run by scripts/check-macos-contract.sh;
// it lives outside apps/macos so the app's own build never compiles it.
import Foundation
import UserNotifications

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
    let body = action.body.flatMap { try? JSONSerialization.jsonObject(with: $0) } as? [String: Any]
    check(body.map { NSDictionary(dictionary: $0).isEqual(to: example) } ?? false,
          "BoardAction .\(name)'s body is not the JSON it names")
}
for name in ["approve", "deny", "admit", "refuse"] {
    check(actionsMatched.contains(name), "no fixture Action matches what BoardAction sends for \(name)")
}

// What the board answers an action (decision D158): every example reads, with its ok, its
// outcome's code, its detail, and the name and trust an admission names.
let results = examples("ActionResult")
check(!results.isEmpty, "the fixture has no ActionResult")
for result in results {
    guard let answer = ActionAnswer(result) else {
        failures.append("the app cannot read the action result \(result)")
        continue
    }
    let outcome = result["outcome"] as? [String: Any] ?? [:]
    check(answer.ok == result["ok"] as? Bool, "ActionResult: the app reads ok \(answer.ok) of \(result)")
    check(answer.code == outcome["code"] as? String, "ActionResult: the app reads code \(answer.code) of \(result)")
    check(answer.detail == result["detail"] as? String ?? "", "ActionResult: the app reads detail \(answer.detail) of \(result)")
    check(answer.name == outcome["name"] as? String ?? "", "ActionResult: the app reads name \(answer.name) of \(result)")
    check(answer.execOnly == outcome["execOnly"] as? Bool ?? false, "ActionResult: the app reads execOnly of \(result)")
    // The same bytes as they arrive.
    if let data = try? JSONSerialization.data(withJSONObject: result) {
        check(ActionAnswer(data: data)?.code == answer.code, "ActionResult: the app cannot read \(result) from its bytes")
    }
}
// Every outcome reads as an answer by its code, an unknown one too; those the app's own actions
// can get (and words) are in the fixture.
let outcomes = examples("Outcome")
var codes = Set<String>()
for outcome in outcomes + [["code": "someLaterOutcome"]] {
    guard let code = outcome["code"] as? String else {
        failures.append("an Outcome without its code: \(outcome)")
        continue
    }
    codes.insert(code)
    let answer = ActionAnswer(["ok": false, "outcome": outcome, "detail": ""])
    check(answer?.code == code, "the app cannot read the outcome \(outcome)")
}
for code in ["approved", "denied", "gone", "admitted", "turnedAway", "joinFailed", "staleCsrf", "failed",
             "notOwnPage", "tooLong", "notAnAction"] {
    check(codes.contains(code), "the fixture has no Outcome \(code), which an answer from a banner can get")
}
for outcome in outcomes where outcome["code"] as? String == "admitted" {
    check(outcome["name"] is String && outcome["execOnly"] is Bool, "Outcome admitted lacks the name or trust the app reads: \(outcome)")
}
for outcome in outcomes where outcome["code"] as? String == "turnedAway" {
    check(outcome["name"] is String, "Outcome turnedAway lacks the name the app reads: \(outcome)")
}
// What `/api/hello` answers, and a live event's data.
check(helloCsrf(Data(#"{"csrf":"c-1"}"#.utf8)) == "c-1", "the app does not read the CSRF value of /api/hello")
check(liveEventObject(#"{"event":"now","now":{}}"#)?["event"] as? String == "now", "the app does not read a live event's data")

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
        case ("approval", .approval), ("join", .join): break
        case ("decision", .decision(let turn)):
            // The turn that asked it, as the board names it: where a click on the item leads.
            check(turn == item["turnId"] as? String, "inbox decision: the app reads turn \(turn), the board \(item["turnId"] ?? "nothing")")
        case ("approval", _), ("join", _), ("decision", _):
            failures.append("inbox \(kind) is not read as one: \(item)")
        default: break
        }
        var bare = item
        bare.removeValue(forKey: "key")
        check(InboxEntry(bare) == nil, "inbox \(kind) without its key is read anyway: the app must take the board's key only")
    }
    let devices = now["devices"] as? [[String: Any]] ?? []
    check(devices.allSatisfy { $0["connected"] is Bool }, "a device without `connected`: \(devices)")
    check(devicesLinked(now) == devices.filter { $0["connected"] as? Bool == true && $0["role"] as? String != "hub" }.count, "devicesLinked miscounts \(devices)")
}

// Every kind the app tells apart is in a home screen of the fixture, so none goes unchecked.
for kind in ["approval", "join", "decision"] {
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

// Use Rust's libproc query as an independent oracle for the app's sysctl representation.
func checkProcessRecords() throws {
    let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    let home = NyPiHome(root: root)
    defer { try? FileManager.default.removeItem(at: root) }
    home.writeAppStatus(version: "test")
    let app = try JSONSerialization.jsonObject(with: Data(contentsOf: home.appStatus)) as? [String: Any]
    var info = proc_bsdinfo()
    let size = Int32(MemoryLayout.size(ofValue: info))
    check(proc_pidinfo(getpid(), PROC_PIDTBSDINFO, 0, &info, size) == size, "Rust process lookup")
    let start = String(format: "%llu.%06llu", info.pbi_start_tvsec, info.pbi_start_tvusec)
    check(app?["processStart"] as? String == start, "app.json processStart")
    try Data("test-token".utf8).write(to: home.run.appendingPathComponent("board.token"))
    for (stamp, expected) in [(start, true), ("0.000000", false), (nil, true)] {
        var record: [String: Any] = ["pid": Int(getpid()), "port": 1234,
                                     "lastRound": ISO8601DateFormatter().string(from: Date())]
        record["processStart"] = stamp
        let data = try JSONSerialization.data(withJSONObject: record)
        for name in ["board.json", "supervisor.json"] {
            try data.write(to: home.run.appendingPathComponent(name))
        }
        check((home.board != nil) == expected && home.supervisorAlive == expected, "board/supervisor process identity")
    }
}
try checkProcessRecords()

/// A scan and a system refusal cannot publish a successful receipt, including for older hubs.
func checkDesktopReceipts() throws {
    let manager = FileManager.default
    let root = manager.temporaryDirectory.appendingPathComponent(UUID().uuidString)
    defer { try? manager.removeItem(at: root) }
    let home = NyPiHome(root: root)
    try manager.createDirectory(at: home.appNotices, withIntermediateDirectories: true)
    let modern = home.appNotices.appendingPathComponent("a.request")
    let legacy = home.appNotices.appendingPathComponent("b.json")
    let receipt = modern.deletingPathExtension().appendingPathExtension("accepted")
    let data = Data(#"{"text":"Desktop reminder"}"#.utf8)
    try data.write(to: modern)
    try data.write(to: legacy)
    let notices = home.pendingNotices()
    check(notices.map(\.name) == ["a", "b"] && home.pendingNotices().count == 2, "scanning keeps both requests pending")

    // This unbundled executable has no notification center and sends no real banners.
    let notifier = Notifier()
    notifier.show(notices, finish: home.finishNotice)
    check(!manager.fileExists(atPath: receipt.path) && !manager.fileExists(atPath: modern.path), "refusal leaves no receipt")
    check(manager.fileExists(atPath: legacy.path), "legacy refusal remains owed until the hub reclaims it")
    try data.write(to: modern)
    for notice in home.pendingNotices() { home.finishNotice(notice, accepted: true) }
    check(manager.fileExists(atPath: receipt.path) && home.pendingNotices().isEmpty, "acceptance publishes only the new receipt")
    check(!manager.fileExists(atPath: legacy.path), "legacy acceptance removes its request")
}
try checkDesktopReceipts()

/// Drive the stream handler used when the board reconnects. Refusal stays retryable, while
/// pending, accepted and foreground requests are coalesced across snapshots and launches.
func checkInboxSubmissions() {
    let suite = "nypi-test-" + UUID().uuidString
    let prefs = UserDefaults(suiteName: suite)!
    defer { prefs.removePersistentDomain(forName: suite) }
    var attempts: [String] = []
    var callbacks: [String: (Bool) -> Void] = [:]
    let submit: Notifier.Submit = { request, done in
        attempts.append(request.identifier)
        callbacks[request.identifier] = done
    }
    let approval = ["kind": "approval", "key": "a", "id": "a", "tool": "read", "summary": "file", "reason": "review"]
    let join = ["kind": "join", "key": "j", "id": "j", "code": "local", "name": "node", "asker": "node", "from": "local"]
    let snapshot = ["inbox": [approval, join]]
    let app = Notifier(defaults: prefs, submit: submit)
    _ = app.now(snapshot)
    _ = app.now(snapshot)
    check(attempts == ["a", "j"] && prefs.stringArray(forKey: "notifiedInbox") == nil, "submitting is not a receipt")
    callbacks.removeValue(forKey: "a")?(false)
    callbacks.removeValue(forKey: "j")?(true)
    _ = app.now(snapshot)
    check(attempts == ["a", "j", "a"] && prefs.stringArray(forKey: "notifiedInbox") == ["j"], "only the refusal is offered again")
    callbacks.removeValue(forKey: "a")?(true)
    let relaunched = Notifier(defaults: prefs, submit: submit)
    _ = relaunched.now(snapshot)
    var visible = approval
    visible["id"] = "b"
    visible["key"] = "b"
    relaunched.userIsLooking = { true }
    _ = relaunched.now(["inbox": [visible]])
    relaunched.userIsLooking = { false }
    _ = relaunched.now(["inbox": [visible]])
    check(attempts == ["a", "j", "a"] && Set(prefs.stringArray(forKey: "notifiedInbox") ?? []) == ["a", "j", "b"],
          "relaunch and foreground snapshots preserve accepted and visible keys")
}
checkInboxSubmissions()

/// Lucia asks the user to decide exactly where the board's inbox says so (`open_decisions`): a
/// proactive turn whose stimulus offers choices or asks a question.
func checkDecisions() {
    let turns = examples("ChatTurn")
    for turn in turns {
        guard let entry = ChatTurnEntry(turn) else { continue }
        let stimulus = turn["stimulus"] as? [String: Any]
        let choices = stimulus?["choices"] as? [Any] ?? []
        let asked = (stimulus?["askUser"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let expected = turn["origin"] as? String == "principalStimulus" && (!choices.isEmpty || !asked.isEmpty)
        check(entry.decision == expected, "ChatTurn \(turn["turnId"] ?? "?"): the app reads decision \(entry.decision)")
    }
    check(turns.contains { ChatTurnEntry($0)?.decision == true }, "no ChatTurn of the fixture asks for a decision")
    func turn(_ origin: String, _ stimulus: [String: Any]?) -> ChatTurnEntry? {
        var turn: [String: Any] = ["turnId": "c-9", "origin": origin, "skipped": false, "replyText": "Ready"]
        turn["stimulus"] = stimulus
        return ChatTurnEntry(turn)
    }
    check(turn("principalStimulus", ["askUser": "Merge it now?", "choices": []])?.decision == true, "a question alone is a decision")
    check(turn("principalStimulus", ["choices": [["label": "Merge"]]])?.decision == true, "choices alone are a decision")
    check(turn("principalStimulus", ["askUser": "  \n", "choices": []])?.decision == false, "a blank question is no decision")
    check(turn("principalStimulus", nil)?.decision == false, "a report is no decision")
    check(turn("userSay", ["choices": [["label": "Merge"]]])?.decision == false, "only Lucia's own turns ask")
}
checkDecisions()

/// A decision's banner carries 去拍板, which opens the window at the turn as a click does; other
/// banners keep their buttons; nothing is answered from a decision's banner.
func checkDecisionBanners() {
    let categories = Notifier.categories()
    check(Set(categories.map(\.identifier)) == [Category.approval, Category.join, Category.joinBrowser, Category.decision],
          "the banners' categories: \(categories.map(\.identifier))")
    let decide = categories.first { $0.identifier == Category.decision }?.actions ?? []
    check(decide.count == 1 && decide.first?.identifier == ActionID.decide && decide.first?.title == Words.decide
          && decide.first?.options.contains(.foreground) == true, "the decision banner's one button is 去拍板, which brings the app forward")

    let suite = "nypi-test-" + UUID().uuidString
    guard let prefs = UserDefaults(suiteName: suite) else { return failures.append("no defaults suite") }
    defer { prefs.removePersistentDomain(forName: suite) }
    var posted: [String: String] = [:]
    let notifier = Notifier(defaults: prefs, submit: { request, done in
        posted[request.identifier] = request.content.categoryIdentifier
        done(true)
    })
    func proactive(_ id: String, _ stimulus: [String: Any]?) -> [String: Any] {
        var turn: [String: Any] = ["turnId": id, "at": "2026-01-01T10:00:0\(id.count)Z", "origin": "principalStimulus",
                                   "skipped": false, "replyText": "Ready"]
        turn["stimulus"] = stimulus
        return turn
    }
    notifier.chat(["turns": []])
    notifier.changed(["turns": [proactive("c-9", ["askUser": "Merge it now?", "choices": []]), proactive("c-10", nil)]])
    check(posted == ["turn:c-9": Category.decision, "turn:c-10": ""], "decision banners carry 去拍板 and only they do: \(posted)")
    notifier.changed(["turns": [proactive("c-9", ["askUser": "Merge it now?", "choices": []])]])
    check(posted.count == 2, "a decision's turn is not posted twice")

    var opened: [String] = []
    var sent = 0
    notifier.open = { opened.append($0) }
    notifier.send = { _, done in sent += 1; done(true, "") }
    var finished = 0
    notifier.respond(ActionID.decide, info: ["path": "/?turn=c-9"]) { finished += 1 }
    notifier.respond(UNNotificationDefaultActionIdentifier, info: ["path": "/?turn=c-10"]) { finished += 1 }
    notifier.respond(UNNotificationDismissActionIdentifier, info: ["path": "/?turn=c-11"]) { finished += 1 }
    check(opened == ["/?turn=c-9", "/?turn=c-10"] && sent == 0 && finished == 3,
          "去拍板 and a click open the turn, sending nothing: \(opened)")
    notifier.respond(ActionID.approve, info: ["id": "ap-1", "path": "/?approval=ap-1"]) { finished += 1 }
    check(sent == 1 && finished == 4 && opened.count == 2, "an approval's button answers from the banner")
}
checkDecisionBanners()

/// Whether banners are off is told on the main queue when it changes, and the menu bar's word
/// about it is said once: dismissed, it stays quiet while they stay off, and comes back only after
/// they were on again.
func checkBannersOff() {
    let suite = "nypi-test-" + UUID().uuidString
    guard let prefs = UserDefaults(suiteName: suite) else { return failures.append("no defaults suite") }
    defer { prefs.removePersistentDomain(forName: suite) }
    var off = true
    let notifier = Notifier(defaults: prefs, submit: { _, done in done(false) }, permission: { answer in
        let value = off
        DispatchQueue.global().async { answer(value) }
    })
    var told: [Banners] = []
    notifier.bannersChanged = {
        check(Thread.isMainThread, "banners are told on the main queue")
        told.append(notifier.banners)
    }
    func refresh() {
        let before = told.count
        notifier.refreshPermission()
        let deadline = Date().addingTimeInterval(2)
        while told.count == before && Date() < deadline { RunLoop.main.run(until: Date().addingTimeInterval(0.01)) }
    }
    check(notifier.banners == .shown && !notifier.bannersDisabled, "banners are taken as shown until macOS says")
    refresh()
    check(notifier.bannersDisabled && told == [.off(hint: true)], "banners turned off are told at once: \(told)")
    refresh()
    check(told == [.off(hint: true)], "the same answer again tells nothing")
    notifier.dismissBannersHint()
    check(told == [.off(hint: true), .off(hint: false)], "the hint, dismissed, is told gone")
    notifier.dismissBannersHint()
    let relaunched = Notifier(defaults: prefs, submit: { _, done in done(false) }, permission: { $0(true) })
    var relaunchedTold = 0
    relaunched.bannersChanged = { relaunchedTold += 1 }
    relaunched.refreshPermission()
    RunLoop.main.run(until: Date().addingTimeInterval(0.05))
    check(relaunched.banners == .off(hint: false) && relaunchedTold == 1, "a dismissed hint stays dismissed across launches")
    off = false
    refresh()
    check(told.last == .shown && told.count == 3, "banners turned on again are told: \(told)")
    off = true
    refresh()
    check(told.last == .off(hint: true), "turned off again after being on, the hint is said once more")
}
checkBannersOff()

if failures.isEmpty {
    print("NyPi.app reads and writes the board's wire types as the golden fixture has them.")
} else {
    FileHandle.standardError.write(Data(("NyPi.app disagrees with the board's contract (decision D123):\n"
        + failures.map { "  - \($0)" }.joined(separator: "\n") + "\n").utf8))
    exit(1)
}

/// A reconnect reports the proactive turn received during sleep once, including after relaunch.
do {
    func proactive(_ id: String, _ at: String) -> ChatTurnEntry {
        ChatTurnEntry(["turnId": id, "at": at, "origin": "principalStimulus", "skipped": false, "replyText": "Done"])!
    }
    let first = proactive("c-1", "2026-01-01T10:00:00Z")
    let offline = proactive("c-2", "2026-01-01T11:00:00Z")
    var receipts = TurnReceipts(saved: nil)
    precondition(receipts.observe([first]).isEmpty)
    var resumed = TurnReceipts(saved: receipts.saved)
    precondition(resumed.observe([first, offline]).map(\.id) == ["c-2"])
    precondition(resumed.observe([offline]).isEmpty)
}
