// NyPi.app's controller (decision D103): it keeps the menu-bar item, shows the window (and the app
// in the Dock and Cmd-Tab only while the window is open), starts this Mac's services through the
// bundled `nypi` when they are set up but not running, follows the local board's live stream for
// notifications (passively: the menu bar is not somebody reading), and shows the notices `nypi`
// hands over. Work never stops when the window closes or the menu bar quits: the supervisor keeps
// it, and only the menu's 停止所有 NyPi 服务 stops it. What it shows is worded in Words.swift.
import AppKit
import UserNotifications

final class AppDelegate: NSObject, NSApplicationDelegate, StatusActions, WindowActions {
    /// A second launch asks the running app, by this distributed notification, to open its window.
    static let openWindowNotice = NSNotification.Name("dev.nypi.app.open-window")

    private enum Shown: Equatable { case nothing, setup, stopped, node, loading, board, command }

    private let options: LaunchOptions
    private let home: NyPiHome
    private let defaults = UserDefaults.standard
    private var status: StatusItem?
    private var main: MainWindow?
    private let notifier = Notifier()
    private var hotKey: HotKey?
    private var client: BoardClient?
    private var stream: LiveStream?
    private var nextStream = Date.distantPast
    private var nextBootstrap = Date.distantPast
    private var waiting = Waiting()
    private var command: Process?
    private var shown = Shown.nothing
    private var loadingSince = Date()
    private var slowShown = false
    private var pendingPath: String?
    private var ticker: Timer?
    private var terminate: DispatchSourceSignal?

    init(options: LaunchOptions) {
        self.options = options
        home = NyPiHome(root: options.home)
        super.init()
    }

    // MARK: Lifecycle

    func applicationWillFinishLaunching(_ notification: Notification) {
        // The notification delegate must be set before launch ends, to get the answer a banner
        // that launched the app carries.
        notifier.start()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        home.writeAppStatus(version: appVersion)
        let byNotification = notification.userInfo?[NSApplication.launchUserNotificationUserInfoKey] != nil
        if !options.notifyOnly && !byNotification { defaults.set(false, forKey: "quitByUser") }
        NSApp.mainMenu = mainMenu()
        status = StatusItem(actions: self)
        let window = MainWindow(actions: self)
        window.closed = { [weak self] in self?.windowClosed() }
        main = window
        notifier.userIsLooking = { [weak self] in NSApp.isActive && (self?.main?.isVisible ?? false) }
        notifier.open = { [weak self] path in self?.openWindow(path: path) }
        notifier.send = { [weak self] action, done in
            guard let client = self?.client else { return done(false, Words.noBoard) }
            client.send(action, done: done)
        }
        hotKey = HotKey { [weak self] in self?.toggleWindow() }
        if defaults.object(forKey: "hotKey") as? Bool ?? true { hotKey?.register() }
        DistributedNotificationCenter.default().addObserver(
            self, selector: #selector(openFromAnotherLaunch), name: AppDelegate.openWindowNotice, object: nil)
        signal(SIGTERM, SIG_IGN)
        let source = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        source.setEventHandler { NSApp.terminate(nil) }
        source.resume()
        terminate = source

        bootstrap()
        tick()
        ticker = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.tick() }
        if !options.notifyOnly && !byNotification {
            openWindow()
        } else if defaults.bool(forKey: "quitByUser") {
            // The user quit the menu bar: a notice that started the app is shown, and it leaves again.
            leaveWhenQuiet(since: Date())
        }
    }

    /// How long a launch by a notice stays before it leaves again.
    static let noticeGrace: TimeInterval = 8
    /// How long it waits beyond that for an answer sent from a banner: a `BoardClient` request may
    /// take 15 s, and an answer is a CSRF look and the action, each asked once more after a 403.
    static let answerGrace: TimeInterval = 60

    /// Leave once the notice's grace is over and no banner's answer is under way (or the answers'
    /// grace is over too); stay for good once the window is open.
    private func leaveWhenQuiet(since: Date) {
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
            guard let self, !(self.main?.isVisible ?? false) else { return }
            let waited = Date().timeIntervalSince(since)
            let answering = self.notifier.answering > 0 && waited < AppDelegate.answerGrace
            if waited < AppDelegate.noticeGrace || answering { return self.leaveWhenQuiet(since: since) }
            NSApp.terminate(nil)
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        openWindow()
        return true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationWillTerminate(_ notification: Notification) {
        stopStream()
        client?.invalidate()
        hotKey?.unregister()
        home.removeAppStatus()
    }

    @objc private func openFromAnotherLaunch() { openWindow() }

    // MARK: Services

    /// Set up but not running: start the supervisor quietly through `up`, which installs it. Not
    /// while an update is pending (`run/update-pending.json`, decision D98): the supervisor then
    /// stops on purpose and launchd starts it again on the new binary, and an `up` of the app's in
    /// that gap would race it.
    private func bootstrap() {
        guard let which = home.mode.command, !home.mode.stopped, !home.supervisorAlive, home.board == nil,
              command == nil, Date() >= nextBootstrap else { return }
        if home.updatePending {
            nextBootstrap = Date().addingTimeInterval(15)
            return
        }
        nextBootstrap = Date().addingTimeInterval(6)
        command = NyPiCommand.run([which, "up"], home: home, done: { [weak self] _ in
            self?.command = nil
            self?.refreshWindow()
        })
    }

    private var nextPermissionCheck = Date.distantPast

    func applicationDidBecomeActive(_ notification: Notification) {
        notifier.refreshPermission()
    }

    private func tick() {
        // Also catch System Settings changes while the app lives only in the menu bar.
        if Date() >= nextPermissionCheck {
            nextPermissionCheck = Date().addingTimeInterval(60)
            notifier.refreshPermission()
        }
        notifier.show(home.pendingNotices(), finish: home.finishNotice)
        let board = home.board
        if board == nil { bootstrap() }
        if board != client?.address {
            stopStream()
            client?.invalidate()
            client = board.map { BoardClient(address: $0) }
            nextStream = .distantPast
        }
        if let client, stream == nil, Date() >= nextStream {
            notifier.streamStarted()
            // A stream stopped and replaced says nothing more (`LiveStream.stop`), so `ended`
            // is always this one's.
            stream = LiveStream(client: client, event: { [weak self] name, json in
                self?.live(name, json)
            }, ended: { [weak self] in
                self?.stream = nil
                self?.notifier.streamEnded()
                self?.nextStream = Date().addingTimeInterval(3)
            })
        }
        // Only an open stream may say an item left the inbox.
        if stream != nil { notifier.sweep() }
        if board == nil { waiting = Waiting() }
        refreshWindow()
        updateStatus()
    }

    private func live(_ name: String, _ json: [String: Any]) {
        switch name {
        case LiveEventName.now:
            if let now = liveBody(name, json) { waiting = notifier.now(now) }
            updateStatus()
        case LiveEventName.chat:
            if let chat = liveBody(name, json) { notifier.chat(chat) }
        case LiveEventName.chatTurns:
            notifier.changed(json)
        default:
            break
        }
    }

    private func stopStream() {
        stream?.stop()
        stream = nil
        notifier.streamEnded()
    }

    private func updateStatus() {
        var lines: [String] = []
        switch home.mode {
        case .unconfigured:
            lines.append(Words.notSetUp)
        case .hub(let name, let stopped):
            let state = stopped ? Words.stopped : (client != nil ? Words.running : Words.starting)
            lines.append(Words.hub(name, state: state))
            if client != nil { lines.append(Words.devicesLinked(waiting.devicesLinked)) }
        case .node(let name, let trust, let stopped):
            let state = stopped ? Words.stopped : (home.supervisorAlive ? Words.running : Words.starting)
            lines.append(Words.node(name, trust: trust, state: state))
        }
        lines.append(Words.waiting(waiting.total))
        status?.update(summary: lines, attention: waiting.total > 0, bannersDisabled: notifier.bannersDisabled)
    }

    // MARK: The window

    /// What the window shows for the state of this Mac, changed only when it should change.
    private func refreshWindow(force: Bool = false) {
        guard let main, main.isVisible || force, shown != .command else { return }
        switch home.mode {
        case .unconfigured:
            if shown != .setup { main.showSetup(); shown = .setup }
        case .hub(_, true), .node(_, _, true):
            if shown != .stopped { main.showStopped(home.mode.command ?? "hub"); shown = .stopped }
        case .node(let name, let trust, false):
            if shown != .node { main.showNode(name: name, trust: trust); shown = .node }
        case .hub:
            if let board = home.board {
                if shown != .board || pendingPath != nil || main.address != board || main.boardRetryDue {
                    main.show(board: board, path: pendingPath)
                    pendingPath = nil
                    shown = .board
                }
            } else if shown != .loading {
                loadingSince = Date()
                slowShown = false
                main.showLoading(Words.startingNyPi)
                shown = .loading
            } else if !slowShown && Date().timeIntervalSince(loadingSince) > 20 {
                slowShown = true
                // The hub serves the board itself (decision D127): no board means no hub serving yet.
                main.showLoading(Words.startingNyPi,
                                 detail: Words.boardNotServed(log: "\(home.root.path)/logs/hub.log"))
            }
        }
    }

    func openWindow() { openWindow(path: nil) }

    private func openWindow(path: String?) {
        guard let main else { return }
        defaults.set(false, forKey: "quitByUser")
        NSApp.setActivationPolicy(.regular)
        if let path {
            if shown == .board, main.address != nil {
                main.navigate(path)
            } else {
                pendingPath = path
            }
        }
        main.window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        refreshWindow(force: true)
    }

    private func windowClosed() {
        // Out of the Dock and Cmd-Tab; the menu bar and every service stay.
        NSApp.setActivationPolicy(.accessory)
    }

    private func toggleWindow() {
        if let main, main.isVisible, NSApp.isActive { main.window.performClose(nil) } else { openWindow() }
    }

    // MARK: StatusActions

    var hotKeyOn: Bool { hotKey?.isRegistered ?? false }
    var windowVisible: Bool { main?.isVisible ?? false }

    func newMessage() {
        openWindow(path: "/")
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { [weak self] in self?.main?.focusComposer() }
    }

    func toggleHotKey() {
        if hotKeyOn { hotKey?.unregister() } else { hotKey?.register() }
        defaults.set(hotKeyOn, forKey: "hotKey")
    }

    func checkForUpdates() {
        NyPiCommand.output(["update", "--check"], home: home) { [weak self] code, said in
            guard let self else { return }
            let alert = NSAlert()
            alert.messageText = code == 0 ? Words.updatesTitle : Words.updateCheckFailed
            alert.informativeText = said.isEmpty ? Words.updateCheckSaidNothing : said
            // `nypi update --check` says so in its own words; the app shows them as they are.
            let available = code == 0 && said.contains("is available")
            if available {
                alert.addButton(withTitle: Words.updateNow)
                alert.addButton(withTitle: Words.later)
            }
            NSApp.activate(ignoringOtherApps: true)
            if alert.runModal() == .alertFirstButtonReturn && available { self.update() }
        }
    }

    private func update() {
        NyPiCommand.output(["update", "--yes"], home: home) { code, said in
            let alert = NSAlert()
            alert.messageText = code == 0 ? Words.updated : Words.updateFailed
            alert.informativeText = said
            alert.runModal()
        }
    }

    func closeWindow() { main?.window.performClose(nil) }

    func quitMenuBar() {
        defaults.set(true, forKey: "quitByUser")
        NSApp.terminate(nil)
    }

    func stopServices() {
        guard let which = home.mode.command else {
            NSApp.terminate(nil)
            return
        }
        let alert = NSAlert()
        alert.messageText = Words.stopQuestion
        alert.informativeText = which == "hub" ? Words.stopHub : Words.stopNode
        alert.addButton(withTitle: Words.stop)
        alert.addButton(withTitle: Words.cancel)
        alert.buttons.first?.hasDestructiveAction = true
        NSApp.activate(ignoringOtherApps: true)
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        NyPiCommand.output([which, "down"], home: home) { code, said in
            if code != 0 {
                let failed = NSAlert()
                failed.messageText = Words.stopFailed
                failed.informativeText = said
                failed.runModal()
                return
            }
            NSApp.terminate(nil)
        }
    }

    // MARK: WindowActions

    func useAsHub() { runInWindow(["hub", "up"], title: Words.makingHub) }

    func joinHub(entry: String, code: String) {
        var arguments = ["node", "up"]
        if !entry.isEmpty { arguments += ["--entry", entry] }
        if !code.isEmpty { arguments += ["--code", code] }
        runInWindow(arguments, title: Words.askingToJoin)
    }

    func startServices() {
        guard let which = home.mode.command else { return }
        runInWindow([which, "up"], title: Words.startingNyPi)
    }

    func reloadState() -> BoardAddress? {
        stopStream()
        client?.invalidate()
        client = nil
        nextStream = .distantPast
        return home.board
    }

    private func runInWindow(_ arguments: [String], title: String) {
        guard let main, command == nil else { return }
        shown = .command
        main.showCommand(title)
        main.appendLog("$ nypi \(arguments.joined(separator: " "))")
        command = NyPiCommand.run(arguments, home: home, line: { [weak main] line in
            main?.appendLog(line)
        }, done: { [weak self] code in
            guard let self, let main = self.main else { return }
            self.command = nil
            if code == 0 {
                self.shown = .nothing
                self.refreshWindow(force: true)
            } else {
                main.appendLog(Words.commandEnded(code))
                main.addButtons([(Words.back, { [weak self] in
                    self?.shown = .nothing
                    self?.refreshWindow(force: true)
                })])
            }
        })
    }

    // MARK: The menus of the window

    @objc private func reloadPage() { main?.reload() }
    @objc private func zoomIn() { main?.zoom(by: 1.1) }
    @objc private func zoomOut() { main?.zoom(by: 1 / 1.1) }
    @objc private func actualSize() { main?.zoom(by: nil) }
    @objc private func openFromMenu() { openWindow() }
    @objc private func newMessageFromMenu() { newMessage() }
    @objc private func updatesFromMenu() { checkForUpdates() }
    @objc private func quitFromMenu() { quitMenuBar() }

    private func mainMenu() -> NSMenu {
        let bar = NSMenu()
        func menu(_ title: String, _ items: [NSMenuItem]) {
            let holder = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            let submenu = NSMenu(title: title)
            items.forEach(submenu.addItem)
            holder.submenu = submenu
            bar.addItem(holder)
        }
        func item(_ title: String, _ action: Selector?, _ key: String = "",
                  _ modifiers: NSEvent.ModifierFlags = .command, mine: Bool = true) -> NSMenuItem {
            let entry = NSMenuItem(title: title, action: action, keyEquivalent: key)
            entry.keyEquivalentModifierMask = modifiers
            if mine { entry.target = self }
            return entry
        }
        menu("NyPi", [
            item(Words.aboutNyPi, #selector(NSApplication.orderFrontStandardAboutPanel(_:)), mine: false),
            item(Words.checkForUpdates, #selector(updatesFromMenu)),
            .separator(),
            item(Words.hideNyPi, #selector(NSApplication.hide(_:)), "h", mine: false),
            item(Words.hideOthers, #selector(NSApplication.hideOtherApplications(_:)), "h", [.command, .option], mine: false),
            item(Words.showAll, #selector(NSApplication.unhideAllApplications(_:)), mine: false),
            .separator(),
            item(Words.quitMenuBar, #selector(quitFromMenu), "q"),
        ])
        menu(Words.fileMenu, [
            item(Words.newMessage, #selector(newMessageFromMenu), "n"),
            item(Words.openNyPi, #selector(openFromMenu), "o"),
            .separator(),
            item(Words.closeWindow, #selector(NSWindow.performClose(_:)), "w", mine: false),
        ])
        menu(Words.editMenu, [
            item(Words.undo, Selector(("undo:")), "z", mine: false),
            item(Words.redo, Selector(("redo:")), "z", [.command, .shift], mine: false),
            .separator(),
            item(Words.cut, #selector(NSText.cut(_:)), "x", mine: false),
            item(Words.copy, #selector(NSText.copy(_:)), "c", mine: false),
            item(Words.paste, #selector(NSText.paste(_:)), "v", mine: false),
            item(Words.selectAll, #selector(NSText.selectAll(_:)), "a", mine: false),
        ])
        menu(Words.viewMenu, [
            item(Words.reload, #selector(reloadPage), "r"),
            .separator(),
            item(Words.actualSize, #selector(actualSize), "0"),
            item(Words.zoomIn, #selector(zoomIn), "="),
            item(Words.zoomOut, #selector(zoomOut), "-"),
        ])
        menu(Words.windowMenu, [
            item(Words.minimize, #selector(NSWindow.performMiniaturize(_:)), "m", mine: false),
            item(Words.zoom, #selector(NSWindow.performZoom(_:)), mine: false),
        ])
        return bar
    }
}
