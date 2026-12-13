// NyPi.app's controller (decision D103): it keeps the menu-bar item, shows the window (and the app
// in the Dock and Cmd-Tab only while the window is open), starts this Mac's services through the
// bundled `nypi` when they are set up but not running, follows the local board's live stream for
// notifications (passively: the menu bar is not somebody reading), and shows the notices `nypi`
// hands over. Work never stops when the window closes or the menu bar quits: the supervisor keeps
// it, and only the menu's 停止所有 NyPi 服务 stops it. What it shows is worded in Words.swift.
//
// The app looks at the home when the home tells it something changed, never on a clock: a folder
// event (`FolderWatch`: the home, `run/`, `run/app-notices/`), the exit of the hub or supervisor
// the records name (`ProcessExit`), the Mac waking, a stream that ended, a command that finished.
// What is due with no such event (starting the services again, opening the stream again, a
// board's retry, the slow-start words, forgetting an answered banner, a supervisor whose rounds
// stopped) sets the one timer, `wake`, for the moment it is due; with the hub serving and nothing
// due, no timer runs.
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
    private var terminate: DispatchSourceSignal?
    /// The home as the last look found it.
    private var look = HomeLook()
    private var folders: FolderWatch?
    /// The hub and supervisor processes followed, by pid.
    private var exits: [pid_t: ProcessExit] = [:]
    /// Pids whose end was heard while a record still names them: not followed again (a dead pid
    /// is reported ended at once, which would look again, and again), until the records drop them.
    private var ended: Set<pid_t> = []
    /// The one timer: set for the next moment something is due that no event announces.
    private var wake: Timer?
    private var lookQueued = false
    /// The app is quitting: nothing more is looked at.
    private var terminating = false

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
        notifier.bannersChanged = { [weak self] in self?.updateStatus() }
        // Asked now, not only when the authorization request answers, whenever that is.
        notifier.refreshPermission()
        notifier.sweepMoved = { [weak self] in self?.plan() }
        window.retryScheduled = { [weak self] in self?.plan() }
        hotKey = HotKey { [weak self] in self?.toggleWindow() }
        if defaults.object(forKey: "hotKey") as? Bool ?? true { hotKey?.register() }
        DistributedNotificationCenter.default().addObserver(
            self, selector: #selector(openFromAnotherLaunch), name: AppDelegate.openWindowNotice, object: nil)
        signal(SIGTERM, SIG_IGN)
        let source = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        source.setEventHandler { NSApp.terminate(nil) }
        source.resume()
        terminate = source

        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(didWake), name: NSWorkspace.didWakeNotification, object: nil)
        folders = FolderWatch([home.root, home.run, home.appNotices]) { [weak self] in self?.lookSoon() }
        reconcile()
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
        terminating = true
        terminate?.cancel()
        terminate = nil
        folders?.stop()
        exits.values.forEach { $0.cancel() }
        exits = [:]
        wake?.invalidate()
        stopStream()
        client?.invalidate()
        hotKey?.unregister()
        home.removeAppStatus()
    }

    @objc private func openFromAnotherLaunch() { openWindow() }

    /// Asleep, the Mac may have missed what a timer was for, and System Settings may have changed.
    @objc private func didWake() {
        folders?.arm()
        notifier.refreshPermission()
        reconcile()
    }

    // MARK: Services

    /// Set up but not running: start the supervisor quietly through `up`, which installs it. Not
    /// while an update is pending (`run/update-pending.json`, decision D98): the supervisor then
    /// stops on purpose and launchd starts it again on the new binary, and an `up` of the app's in
    /// that gap would race it.
    private func bootstrap() {
        guard bootstrapWanted, let which = look.mode.command, Date() >= nextBootstrap else { return }
        if look.updatePending {
            nextBootstrap = Date().addingTimeInterval(15)
            return
        }
        nextBootstrap = Date().addingTimeInterval(6)
        command = NyPiCommand.run([which, "up"], home: home, done: { [weak self] _ in
            self?.command = nil
            self?.reconcile()
        })
    }

    /// Set up, not stopped, and nothing serving or doing its rounds: the services should start.
    private var bootstrapWanted: Bool {
        look.mode.command != nil && !look.mode.stopped && !look.supervisorAlive && look.board == nil && command == nil
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        notifier.refreshPermission()
    }

    /// Folder events come in bursts (a draft written, then renamed into place): one look after.
    private func lookSoon() {
        guard !lookQueued, !terminating else { return }
        lookQueued = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { [weak self] in
            guard let self else { return }
            self.lookQueued = false
            if !self.terminating { self.reconcile() }
        }
    }

    /// Look at the home and bring everything in line with it: the processes followed, the
    /// notices handed over, the services, the board's link and stream, the window, the menu bar,
    /// and the timer for what is due next.
    private func reconcile(forceWindow: Bool = false) {
        look = home.look()
        follow(look.processes)
        notifier.show(home.pendingNotices(), finish: home.finishNotice)
        let board = look.board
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
                self?.plan()
            })
        }
        // Only an open stream may say an item left the inbox.
        if stream != nil { notifier.sweep() }
        if board == nil { waiting = Waiting() }
        refreshWindow(force: forceWindow)
        updateStatus()
        plan()
    }

    /// Follow the exit of exactly the processes the home names now.
    private func follow(_ processes: Set<pid_t>) {
        ended.formIntersection(processes)
        for pid in Set(exits.keys).subtracting(processes) { exits.removeValue(forKey: pid)?.cancel() }
        for pid in processes where exits[pid] == nil && !ended.contains(pid) {
            exits[pid] = ProcessExit(pid) { [weak self] in
                self?.exits[pid] = nil
                self?.ended.insert(pid)
                self?.reconcile()
            }
        }
    }

    /// Set `wake` for the earliest moment something is due that no folder event, process exit,
    /// or stream will announce; none when nothing is. Each is due only while the look that
    /// clears it can (a retry not while a command holds the window), so the timer cannot spin.
    private func plan() {
        wake?.invalidate()
        wake = nil
        var due: [Date] = []
        if bootstrapWanted { due.append(nextBootstrap) }
        if client != nil && stream == nil { due.append(nextStream) }
        if stream != nil, let sweep = notifier.nextSweep { due.append(sweep) }
        if let main, main.isVisible {
            if shown == .loading && !slowShown { due.append(loadingSince.addingTimeInterval(AppDelegate.slowStart)) }
            if shown == .board, let retry = main.boardRetryAt { due.append(retry) }
        }
        if look.supervisorAlive, let stale = look.supervisorStaleAt { due.append(stale) }
        // An end heard a moment before the kernel lets the process go (`ended`): looked at again
        // shortly, so that a supervisor's death is not left to its heartbeat going stale.
        if !ended.isEmpty { due.append(Date().addingTimeInterval(AppDelegate.endedAgain)) }
        guard let first = due.min() else { return }
        // Never sooner than a quarter second, whatever is overdue.
        let timer = Timer(fire: max(first, Date().addingTimeInterval(0.25)), interval: 0, repeats: false) { [weak self] _ in
            self?.wake = nil
            self?.reconcile()
        }
        RunLoop.main.add(timer, forMode: .common)
        wake = timer
    }

    /// How long the window waits for the board before it says where the hub's log is.
    static let slowStart: TimeInterval = 20
    /// How soon a process whose end was heard, while a record still names it, is looked at again.
    static let endedAgain: TimeInterval = 0.5

    private func live(_ name: String, _ json: [String: Any]) {
        switch name {
        case LiveEventName.now:
            if let now = liveBody(name, json) { waiting = notifier.now(now) }
            updateStatus()
            plan()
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
        switch look.mode {
        case .unconfigured:
            lines.append(Words.notSetUp)
        case .hub(let name, let stopped):
            let state = stopped ? Words.stopped : (client != nil ? Words.running : Words.starting)
            lines.append(Words.hub(name, state: state))
            if client != nil { lines.append(Words.devicesLinked(waiting.devicesLinked)) }
        case .node(let name, let trust, let stopped):
            let state = stopped ? Words.stopped : (look.supervisorAlive ? Words.running : Words.starting)
            lines.append(Words.node(name, trust: trust, state: state))
        }
        lines.append(Words.waiting(waiting.total))
        status?.update(summary: lines, attention: waiting.total > 0, banners: notifier.banners)
    }

    // MARK: The window

    /// What the window shows for the state of this Mac (as the last look found it), changed only
    /// when it should change. A path asked for waits in the window (`MainWindow.pendingPath`).
    private func refreshWindow(force: Bool = false) {
        guard let main else { return }
        guard main.isVisible || force else {
            // Closed (or in the Dock): only where its page would go is kept true, so that opening
            // it makes no page for a board that stopped or moved meanwhile.
            main.follow(board: windowBoard)
            return
        }
        guard shown != .command else { return }
        switch look.mode {
        case .unconfigured:
            if shown != .setup { main.showSetup(); shown = .setup }
        case .hub(_, true), .node(_, _, true):
            if shown != .stopped { main.showStopped(look.mode.command ?? "hub"); shown = .stopped }
        case .node(let name, let trust, false):
            if shown != .node { main.showNode(name: name, trust: trust); shown = .node }
        case .hub:
            if let board = look.board {
                // A page let go while the window was closed is made again here as well.
                if shown != .board || main.address != board || main.boardRetryDue || main.web == nil {
                    main.show(board: board)
                    shown = .board
                }
            } else if shown != .loading {
                loadingSince = Date()
                slowShown = false
                main.showLoading(Words.startingNyPi)
                shown = .loading
            } else if !slowShown && Date().timeIntervalSince(loadingSince) >= AppDelegate.slowStart {
                slowShown = true
                // The hub serves the board itself (decision D127): no board means no hub serving yet.
                main.showLoading(Words.startingNyPi,
                                 detail: Words.boardNotServed(log: "\(home.root.path)/logs/hub.log"))
            }
        }
    }

    /// The board the window's page is for now: the one a running hub serves; none on a node, a
    /// Mac stopped or not set up, or a hub not serving yet.
    private var windowBoard: BoardAddress? {
        if case .hub(_, false) = look.mode { return look.board }
        return nil
    }

    func openWindow() { openWindow(path: nil) }

    private func openWindow(path: String?) {
        guard let main else { return }
        defaults.set(false, forKey: "quitByUser")
        NSApp.setActivationPolicy(.regular)
        if !main.isVisible {
            // A folder event may not have been looked at yet: the window learns where the board
            // is now before it opens, since opening makes a page let go again.
            look = home.look()
            main.follow(board: windowBoard)
        }
        // The window keeps `path` until a page at it has loaded: through a page made again after
        // the window let it go, a board still starting, and a sign-in again after a 401.
        main.open(path: path)
        NSApp.activate(ignoringOtherApps: true)
        reconcile(forceWindow: true)
    }

    private func windowClosed() {
        // Out of the Dock and Cmd-Tab; the menu bar and every service stay. What was due only
        // for the open window (the slow-start words, a board's retry) is due no more; planned once
        // the window has left the screen, which it has not yet as it says it will close.
        NSApp.setActivationPolicy(.accessory)
        DispatchQueue.main.async { [weak self] in self?.plan() }
    }

    private func toggleWindow() {
        if let main, main.isVisible, NSApp.isActive { main.window.performClose(nil) } else { openWindow() }
    }

    // MARK: StatusActions

    var hotKeyOn: Bool { hotKey?.isRegistered ?? false }
    var windowVisible: Bool { main?.isVisible ?? false }

    func newMessage() {
        openWindow(path: "/")
        // Once the page at `/` has loaded, however long a cold start of the page takes.
        main?.focusComposer()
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

    func dismissBannersHint() { notifier.dismissBannersHint() }

    func menuOpened() { notifier.refreshPermission() }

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
        // The link and the stream are made again by a look, and nothing else may come to make one.
        DispatchQueue.main.async { [weak self] in
            guard let self, !self.terminating else { return }
            self.reconcile()
        }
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
                self.reconcile(forceWindow: true)
            } else {
                main.appendLog(Words.commandEnded(code))
                main.addButtons([(Words.back, { [weak self] in
                    self?.shown = .nothing
                    self?.reconcile(forceWindow: true)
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
