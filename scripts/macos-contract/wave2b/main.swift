// Checks what NyPi.app does without polling or redrawing for nothing: the live stream's framing
// (`ServerSentEvents`) and path, the menu-bar item painted only when it changes and its one word
// about banners that are off, and the folder and process watches that replaced the app's 1 Hz
// look at the home. It reads no installed hub or user home: folders are made in a temporary one.
// It lives outside apps/macos so the app's own build never compiles it. Build and run it from the
// repository root:
//
//   work="$(mktemp -d)"
//   swiftc -O -swift-version 5 -target "$(uname -m)-apple-macos14.0" -o "$work/wave2b" \
//       apps/macos/{BoardClient,BoardWire,Home,HotKey,Notifications,StatusItem,Words}.swift \
//       scripts/macos-contract/wave2b/main.swift
//   "$work/wave2b"; rm -rf "$work"
import AppKit
import Darwin

var failures: [String] = []
func check(_ ok: Bool, _ what: @autoclosure () -> String) {
    if !ok { failures.append(what()) }
}

/// Run the main run loop until `ready`, for at most `seconds`; whether it came.
@discardableResult
func spin(_ seconds: TimeInterval = 5, until ready: () -> Bool) -> Bool {
    let deadline = Date().addingTimeInterval(seconds)
    while !ready() {
        if Date() >= deadline { return false }
        RunLoop.main.run(until: Date().addingTimeInterval(0.01))
    }
    return true
}

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
app.finishLaunching()

// MARK: The live stream

check(LiveStream.path == "/api/live?chat=1&passive=1&flights=0", "the menu bar's stream path: \(LiveStream.path)")
let query = Set(URLComponents(string: LiveStream.path)?.queryItems?.map { "\($0.name)=\($0.value ?? "")" } ?? [])
check(query == ["chat=1", "passive=1", "flights=0"], "the stream asks for chat, passively, without flights: \(query)")

typealias Event = ServerSentEvents.Event

/// A stream with every framing the parser must read, and the events it holds.
let wire = Data((
    ": keep-alive\n\n"
    + "event: now\ndata: {\"event\":\"now\",\"now\":{\"inbox\":[]}}\n\n"
    + "event: chat\r\ndata: {\"event\":\"chat\",\r\ndata: \"text\":\"你好，Lucia 🌿\"}\r\n\r\n"
    + ": a comment between events\r\n"
    + "data: first line\ndata:second line\ndata\n\n"
    + "event: chatTurns\rdata: {\"turns\":[]}\r\r"
    + "id: 7\nretry: 100\nevent: empty\n\n"
    + "data: é and 中文 split anywhere\n\n"
).utf8)
let expected = [
    Event(name: "now", data: #"{"event":"now","now":{"inbox":[]}}"#),
    Event(name: "chat", data: "{\"event\":\"chat\",\n\"text\":\"你好，Lucia 🌿\"}"),
    Event(name: "message", data: "first line\nsecond line\n"),
    Event(name: "chatTurns", data: #"{"turns":[]}"#),
    Event(name: "message", data: "é and 中文 split anywhere"),
]

func read(_ data: Data, in pieces: [Int]) -> [Event] {
    var parser = ServerSentEvents()
    var events: [Event] = []
    var at = 0
    for size in pieces where at < data.count {
        let end = min(data.count, at + size)
        events += parser.feed(data.subdata(in: at..<end))
        at = end
    }
    if at < data.count { events += parser.feed(data.subdata(in: at..<data.count)) }
    return events
}

check(read(wire, in: [wire.count]) == expected, "one piece: \(read(wire, in: [wire.count]))")
check(read(wire, in: Array(repeating: 1, count: wire.count)) == expected, "byte by byte, through CRLFs and UTF-8")
// Every place the stream can be cut in two, inside `\r\n\r\n` and inside a character included.
for cut in 1..<wire.count where read(wire, in: [cut, wire.count]) != expected {
    failures.append("the stream cut at byte \(cut) reads differently")
    break
}
var generator = SystemRandomNumberGenerator()
for _ in 0..<200 {
    let pieces = (0..<wire.count).map { _ in Int.random(in: 1...9, using: &generator) }
    if read(wire, in: pieces) != expected {
        failures.append("the stream in random pieces \(pieces.prefix(12)) reads differently")
        break
    }
}
check(read(Data([0xEF, 0xBB, 0xBF]) + Data("data: x\n\n".utf8), in: [2, 100]) == [Event(name: "message", data: "x")],
      "a byte order mark is not part of the first field")

// A week of small events, and a large one now and then, keeps a bounded buffer.
do {
    var parser = ServerSentEvents()
    let small = Data("event: now\ndata: {\"event\":\"now\",\"now\":{}}\n\n: keep-alive\n\n".utf8)
    let large = Data(("data: " + String(repeating: "x", count: 300_000) + "\n\n").utf8)
    var count = 0
    var most = 0
    for round in 0..<20_000 {
        // The event split so that a part of it waits in the buffer every time.
        let piece = round % 500 == 0 ? large : small
        let cut = piece.count / 3
        count += parser.feed(piece.subdata(in: 0..<cut)).count
        most = max(most, parser.buffered)
        count += parser.feed(piece.subdata(in: cut..<piece.count)).count
        most = max(most, parser.buffered)
    }
    check(count == 20_000, "every event of a long stream is read: \(count)")
    check(parser.buffered == 0, "a stream at an event's end keeps nothing: \(parser.buffered)")
    check(most < 400_000, "the buffer stays near one event's size: \(most)")
    // Many events in one piece, then a partial one: only the partial one stays.
    let many = Data(repeating: 0, count: 0) + Data(String(repeating: "data: a\n\n", count: 2_000).utf8) + Data("data: b".utf8)
    check(parser.feed(many).count == 2_000 && parser.buffered < 4_096 + 16, "a piece of many events is compacted: \(parser.buffered)")
    check(parser.feed(Data("\n\n".utf8)) == [Event(name: "message", data: "b")], "the partial event ends whole")
}

// An event past the bound stops the reading, and keeps nothing.
do {
    var parser = ServerSentEvents(limit: 1_024)
    check(parser.feed(Data("data: \(String(repeating: "y", count: 600))\n".utf8)).isEmpty && !parser.overflowed, "under the bound")
    check(parser.feed(Data("data: \(String(repeating: "y", count: 600))\n".utf8)).isEmpty && parser.overflowed, "an event past the bound")
    check(parser.buffered == 0 && parser.feed(Data("\n\ndata: z\n\n".utf8)).isEmpty, "nothing is read after the bound")
}

// An event past the bound in one piece, ended in the same piece, is never put together.
do {
    var parser = ServerSentEvents(limit: 1_024)
    let whole = parser.feed(Data("data: \(String(repeating: "y", count: 2_000))\n\n".utf8))
    check(whole.isEmpty && parser.overflowed && parser.buffered == 0, "an event past the bound in one piece: \(whole.count) read")
    var mixed = ServerSentEvents(limit: 1_024)
    let read = mixed.feed(Data("data: a\n\ndata: \(String(repeating: "y", count: 700))\ndata: \(String(repeating: "y", count: 700))\n\n".utf8))
    check(read == [Event(name: "message", data: "a")] && mixed.overflowed && mixed.buffered == 0,
          "the events before one past the bound are read, and that one is not: \(read.map(\.data.count))")
}

// A CR ends its line at once, even as a piece's last byte; an LF after it is the rest of a CRLF.
do {
    var parser = ServerSentEvents()
    check(parser.feed(Data("data: x\r\r".utf8)) == [Event(name: "message", data: "x")], "\\r\\r at a piece's end ends the event at once")
    check(parser.feed(Data("\ndata: y\r\n\r\n".utf8)) == [Event(name: "message", data: "y")], "an LF after that CR is no blank line")
    check(parser.feed(Data("data: z\r".utf8)).isEmpty && parser.feed(Data("\n".utf8)).isEmpty, "a CRLF split in two is one line end")
    check(parser.feed(Data("\n".utf8)) == [Event(name: "message", data: "z")] && parser.buffered == 0, "then a blank line ends the event")
}

// MARK: The menu-bar item

final class Actions: StatusActions {
    let notifier: Notifier
    var opened = 0
    init(_ notifier: Notifier) { self.notifier = notifier }
    func openWindow() {}
    func newMessage() {}
    func toggleHotKey() {}
    func checkForUpdates() {}
    func closeWindow() {}
    func quitMenuBar() {}
    func stopServices() {}
    func dismissBannersHint() { notifier.dismissBannersHint() }
    func menuOpened() { opened += 1; notifier.refreshPermission() }
    var hotKeyOn: Bool { false }
    var windowVisible: Bool { false }
}

do {
    let suite = "nypi-test-" + UUID().uuidString
    guard let prefs = UserDefaults(suiteName: suite) else { fatalError("no defaults suite") }
    defer { prefs.removePersistentDomain(forName: suite) }
    var off = false
    let notifier = Notifier(defaults: prefs, submit: { _, done in done(false) }, permission: { answer in
        let value = off
        DispatchQueue.global().async { answer(value) }
    })
    let actions = Actions(notifier)
    // The item holds its actions weakly; under -O they would go after their last use here, before 知道了.
    defer { withExtendedLifetime(actions) {} }
    let status = StatusItem(actions: actions)
    defer { NSStatusBar.system.removeStatusItem(status.item) }
    let summary = ["Hub · 运行中", "没有等你处理的事"]
    var repainted = 0
    notifier.bannersChanged = {
        repainted += 1
        status.update(summary: summary, attention: false, banners: notifier.banners)
    }

    check(status.update(summary: summary, attention: false, banners: .shown), "a new summary is a change")
    let image = status.item.button?.image
    status.item.button?.toolTip = "sentinel"
    check(!status.update(summary: summary, attention: false, banners: .shown), "the same update is no change")
    check(status.item.button?.toolTip == "sentinel" && status.item.button?.image === image, "the same update paints nothing")
    check(status.update(summary: summary, attention: true, banners: .shown), "attention is a change")
    check(status.item.button?.image !== image && status.item.button?.accessibilityLabel() == Words.attentionLabel,
          "attention paints the dot and says so")
    check(status.item.button?.toolTip == "sentinel", "attention alone leaves the tip as it was")
    let lit = status.item.button?.image
    check(status.update(summary: ["Hub · 运行中", "1 件事等你处理"], attention: true, banners: .shown), "a new count is a change")
    check(status.item.button?.image === lit, "a change of the menu's words alone paints nothing")
    status.update(summary: summary, attention: false, banners: .shown)

    func titles() -> [String] {
        guard let menu = status.item.menu else { return [] }
        status.menuNeedsUpdate(menu)
        return menu.items.map(\.title)
    }
    check(!titles().contains(Words.bannersOffHint) && !titles().contains(Words.enableNotifications), "banners shown: no word about them")

    // Banners turned off: the menu's opening asks, and the hint is said in the tip, the label, and the menu.
    off = true
    if let menu = status.item.menu { status.menuWillOpen(menu) }
    check(actions.opened == 1, "opening the menu asks macOS again")
    check(spin { notifier.banners == .off(hint: true) }, "banners turned off are heard")
    check(repainted == 1 && status.shown == StatusLook(attention: false, bannersHint: true), "the item takes the hint")
    check(status.item.button?.toolTip == Words.statusTip(bannersHint: true)
          && status.item.button?.accessibilityLabel() == Words.statusLabel(attention: false, bannersHint: true),
          "the tip and label say banners are off")
    let hinted = titles()
    check(hinted.contains(Words.bannersOffHint) && hinted.contains(Words.openNotificationSettings) && hinted.contains(Words.dismissHint),
          "the menu says it once, with a way to Settings and 知道了: \(hinted)")
    check(!status.update(summary: summary, attention: false, banners: notifier.banners), "the hint again is no change")

    // 知道了: the hint goes, and the quiet link stays.
    if let dismiss = status.item.menu?.items.first(where: { $0.title == Words.dismissHint }), let action = dismiss.action {
        NSApp.sendAction(action, to: dismiss.target, from: dismiss)
    } else {
        failures.append("no 知道了 in the menu")
    }
    check(notifier.banners == .off(hint: false) && status.shown == StatusLook(attention: false, bannersHint: false),
          "知道了 takes the hint away")
    check(status.item.button?.toolTip == "NyPi", "the tip is quiet again")
    let quiet = titles()
    check(!quiet.contains(Words.bannersOffHint) && !quiet.contains(Words.dismissHint) && quiet.contains(Words.enableNotifications),
          "after 知道了 only the settings link stays: \(quiet)")

    // Still off at the next look: no nagging.
    let told = repainted
    notifier.refreshPermission()
    RunLoop.main.run(until: Date().addingTimeInterval(0.1))
    check(repainted == told && notifier.banners == .off(hint: false), "banners still off are not said again")

    // Turned on: everything about them goes; off again later, it is said once more.
    off = false
    notifier.refreshPermission()
    check(spin { notifier.banners == .shown }, "banners turned on are heard")
    check(!titles().contains(Words.enableNotifications), "banners on: the menu says nothing of them")
    off = true
    notifier.refreshPermission()
    check(spin { notifier.banners == .off(hint: true) } && status.shown?.bannersHint == true, "off again later: said once more")
}

// MARK: Watching the home

do {
    let manager = FileManager.default
    let root = manager.temporaryDirectory.appendingPathComponent("nypi-wave2b-\(UUID().uuidString)")
    try? manager.createDirectory(at: root, withIntermediateDirectories: true)
    defer { try? manager.removeItem(at: root) }
    let run = root.appendingPathComponent("run").standardizedFileURL
    let notices = run.appendingPathComponent("app-notices")
    let top = root.standardizedFileURL.path
    var changes = 0
    let openBefore = openDescriptors()
    let watch = FolderWatch([root, run, notices]) { changes += 1 }

    check(watch.watched == [top], "missing folders are stood in for by the home: \(watch.watched)")
    try? manager.createDirectory(at: notices, withIntermediateDirectories: true)
    check(spin { watch.watched == [top, run.path, notices.path] }, "folders that appear are watched: \(watch.watched)")

    // A file written whole, as every writer of the home does: a draft renamed into place.
    var seen = changes
    NyPiHome.writeWhole(Data(#"{"port":1}"#.utf8), to: run.appendingPathComponent("board.json"))
    check(spin { changes > seen }, "a file renamed into run/ is heard")
    seen = changes
    NyPiHome.writeWhole(Data(#"{"port":2}"#.utf8), to: run.appendingPathComponent("board.json"))
    check(spin { changes > seen }, "a file replaced in run/ is heard")
    seen = changes
    NyPiHome.writeWhole(Data(#"{"text":"hi"}"#.utf8), to: notices.appendingPathComponent("a.request"))
    check(spin { changes > seen }, "a notice handed over is heard")
    seen = changes
    NyPiHome.writeWhole(Data(#"{"mode":"hub"}"#.utf8), to: root.appendingPathComponent("instance.json"))
    check(spin { changes > seen }, "instance.json written is heard")

    // run/ removed: its watch goes and the home stands in again; made again, it is watched again.
    try? manager.removeItem(at: run)
    check(spin { watch.watched == [top] }, "a folder removed is let go: \(watch.watched)")
    try? manager.createDirectory(at: run, withIntermediateDirectories: true)
    check(spin { watch.watched == [top, run.path] }, "a folder made again is watched again: \(watch.watched)")
    // Replaced by another folder renamed into place.
    let other = root.appendingPathComponent("run-new")
    try? manager.createDirectory(at: other, withIntermediateDirectories: true)
    try? manager.removeItem(at: run)
    try? manager.moveItem(at: other, to: run)
    seen = changes
    check(spin { watch.watched.contains(run.path) && changes > seen }, "a folder renamed into place is watched")
    seen = changes
    NyPiHome.writeWhole(Data("{}".utf8), to: run.appendingPathComponent("supervisor.json"))
    check(spin { changes > seen }, "the folder renamed into place is the one heard")

    watch.stop()
    check(watch.watched.isEmpty, "a stopped watch watches nothing")
    // Cancel handlers close the descriptors on the queue: let them run.
    RunLoop.main.run(until: Date().addingTimeInterval(0.1))
    check(openDescriptors() <= openBefore, "a stopped watch closes its descriptors: \(openBefore) -> \(openDescriptors())")
    seen = changes
    NyPiHome.writeWhole(Data("{}".utf8), to: run.appendingPathComponent("board.json"))
    RunLoop.main.run(until: Date().addingTimeInterval(0.2))
    check(changes == seen, "a stopped watch says nothing more")

    // A folder replaced while no event was heard (its queue held, as asleep): the next `arm`
    // watches the folder at the path now, not the one unlinked.
    let held = DispatchQueue(label: "nypi-wave2b-held")
    held.suspend()
    let quiet = FolderWatch([root, run], queue: held) {}
    let first = quiet.folder(at: run.path)
    check(first != nil && first == FileID(path: run.path), "a watch holds the folder at its path")
    let fresh = root.appendingPathComponent("run-fresh")
    try? manager.createDirectory(at: fresh, withIntermediateDirectories: true)
    try? manager.removeItem(at: run)
    try? manager.moveItem(at: fresh, to: run)
    check(FileID(path: run.path) != first && quiet.folder(at: run.path) == first, "unheard, the watch still holds the old folder")
    quiet.arm()
    check(quiet.folder(at: run.path) == FileID(path: run.path), "arm watches the folder that replaced it")
    try? manager.removeItem(at: run)
    quiet.arm()
    check(quiet.watched == [top], "arm lets go of a folder gone unheard: \(quiet.watched)")
    quiet.stop()
    held.resume()
    held.sync {}
    RunLoop.main.run(until: Date().addingTimeInterval(0.1))
    check(openDescriptors() <= openBefore, "the held watch closes its descriptors: \(openBefore) -> \(openDescriptors())")

    // A folder several levels from being there: the nearest folder above stands in, level by level.
    let deep = root.appendingPathComponent("a/b/c").standardizedFileURL
    var heard = 0
    let far = FolderWatch([deep]) { heard += 1 }
    check(far.watched == [top], "the nearest folder that is there stands in: \(far.watched)")
    try? manager.createDirectory(at: root.appendingPathComponent("a/b"), withIntermediateDirectories: true)
    let b = root.appendingPathComponent("a/b").standardizedFileURL.path
    check(spin { far.watched == [b] }, "folders made below the stand-in move it down: \(far.watched)")
    try? manager.createDirectory(at: deep, withIntermediateDirectories: true)
    check(spin { far.watched == [deep.path] }, "the folder itself is watched once it is there: \(far.watched)")
    heard = 0
    NyPiHome.writeWhole(Data("{}".utf8), to: deep.appendingPathComponent("x.json"))
    check(spin { heard > 0 }, "the folder made at last is heard")
    // A file at a target's path is no folder: the folder above stands in.
    try? manager.removeItem(at: deep)
    NyPiHome.writeWhole(Data("{}".utf8), to: deep)
    check(spin { far.watched == [b] }, "a file where the folder was is not watched as it: \(far.watched)")
    far.stop()
}

/// How many descriptors this process holds open.
func openDescriptors() -> Int {
    (0..<Int32(getdtablesize())).filter { fcntl($0, F_GETFD) != -1 }.count
}

// MARK: Following a process

func child(_ path: String, _ arguments: [String] = []) -> Process? {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: path)
    process.arguments = arguments
    do { try process.run() } catch { failures.append("cannot start \(path): \(error)"); return nil }
    return process
}

if let sleeper = child("/bin/sleep", ["30"]) {
    var ended = 0
    let exit = ProcessExit(sleeper.processIdentifier) { ended += 1 }
    RunLoop.main.run(until: Date().addingTimeInterval(0.1))
    check(ended == 0, "a live process is not taken for ended")
    sleeper.terminate()
    check(spin { ended == 1 }, "a process that ends is heard")
    RunLoop.main.run(until: Date().addingTimeInterval(0.1))
    check(ended == 1, "an end is said once")
    exit.cancel()
}

if let quick = child("/usr/bin/true") {
    quick.waitUntilExit()
    var ended = 0
    let exit = ProcessExit(quick.processIdentifier) { ended += 1 }
    // The watch answers through `[weak self]`: under -O a watch not used again goes at once.
    withExtendedLifetime(exit) {
        check(spin { ended == 1 }, "a process that ended before the watch is heard")
        RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        check(ended == 1, "an end found twice is said once")
    }
}

if let sleeper = child("/bin/sleep", ["30"]) {
    var ended = 0
    let exit = ProcessExit(sleeper.processIdentifier) { ended += 1 }
    exit.cancel()
    sleeper.terminate()
    sleeper.waitUntilExit()
    RunLoop.main.run(until: Date().addingTimeInterval(0.2))
    check(ended == 0, "a cancelled watch says nothing")
}

if failures.isEmpty {
    print("NyPi.app reads its stream, paints its menu-bar item, and hears its home without polling.")
} else {
    FileHandle.standardError.write(Data(("NyPi.app's wave 2B checks failed:\n"
        + failures.map { "  - \($0)" }.joined(separator: "\n") + "\n").utf8))
    exit(1)
}
