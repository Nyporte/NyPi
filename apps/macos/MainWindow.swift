// NyPi.app's window (decision D103): the board's page in a WKWebView once the local board serves,
// and native views before that: the first-run choice (this Mac as the hub, or joining one), what a
// running `nypi` command says, the wait for the board, and what a node shows (it serves no board).
// The page is loaded once through the token link, which the board turns into its HttpOnly cookie
// and a redirect, so the token never stays in the page's address. Links that leave the board open
// in the default browser. The native views' words are in Words.swift.
//
// The window is one surface: the title bar is transparent over the page (which keeps its top strip
// free of controls in the app, `body.in-app`), the traffic lights sit at a unified toolbar's inset,
// and the window is the page's own canvas colour. The web view is opaque (a transparent one is
// blended with the window at every frame) and is shown only once its first page has loaded, so
// nothing flashes white; a load cut short by the next one (the token link after a 401) is not that
// first load. It is hidden while the window is closed or in the Dock, so the page's animations and
// timers rest. A window only covered keeps its page: WebKit marks it hidden by itself when the
// window is occluded, and a hidden view would leave Mission Control's and the Spaces bar's
// pictures of the window blank and flash the canvas each time the window is uncovered. The native
// views are a card on that canvas.
//
// A window closed for `releaseAfter` (two minutes) lets its web view go: loading stops, the
// delegates are cut, and the view leaves the window, which ends WebKit's page process, its memory,
// and the page's own live stream while the app lives in the menu bar. Opening the window again, or
// a banner's or the menu's path, makes the view again from the same configuration, under the native
// card and the drag strip, at the zoom it had, and loads the page it showed. A path asked for
// (`pendingPath`) is kept until a page at it has loaded, through a cold start of the view, a board
// that starts listening late, and a 401's sign-in again, so it is never lost to an earlier page.
//
// Out of sight is also what makes the page stop counting as somebody reading the board: its live
// stream turns passive shortly after `document.visibilityState` becomes `hidden`, so the hub
// sends its notices elsewhere. WebKit reports `hidden` on its own, within a frame, when the window
// is ordered out or closed, miniaturized (once the genie ends), occluded, or the app is hidden,
// and when the view is hidden, and the page's timers then still fire on time; so the view stays in
// the window, with its page and stream, and nothing is run in the page.
import AppKit
import WebKit

/// What the first-run and status views ask the app to do.
protocol WindowActions: AnyObject {
    func useAsHub()
    func joinHub(entry: String, code: String)
    func startServices()
    /// Forget the app's link to the board and say where the board serves now (`run/board.json`
    /// and `run/board.token` read again), or nil while none serves.
    func reloadState() -> BoardAddress?
}

/// The workspace's colours (board.css's tokens), light and dark.
enum Palette {
    static let canvas = dynamic(light: 0xFAF9F6, dark: 0x0B0C0F)
    static let surface = dynamic(light: 0xFFFFFF, dark: 0x12141A)
    static let sunken = dynamic(light: 0xF3F1EC, dark: 0x171A22)
    static let hairline = NSColor(name: nil) { appearance in
        isDark(appearance) ? NSColor(white: 1, alpha: 0.08) : NSColor(white: 0.08, alpha: 0.09)
    }

    static func isDark(_ appearance: NSAppearance) -> Bool {
        appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
    }

    private static func dynamic(light: UInt32, dark: UInt32) -> NSColor {
        NSColor(name: nil) { appearance in rgb(isDark(appearance) ? dark : light) }
    }

    private static func rgb(_ hex: UInt32) -> NSColor {
        NSColor(srgbRed: CGFloat((hex >> 16) & 0xFF) / 255, green: CGFloat((hex >> 8) & 0xFF) / 255,
                blue: CGFloat(hex & 0xFF) / 255, alpha: 1)
    }
}

/// The strip under the transparent title bar: it moves the window, and a double click does what
/// the user set for a title bar (zoom, minimize, or nothing).
final class DragStrip: NSView {
    override var mouseDownCanMoveWindow: Bool { true }

    override func mouseDown(with event: NSEvent) {
        guard let window else { return }
        if event.clickCount == 2 {
            switch UserDefaults.standard.string(forKey: "AppleActionOnDoubleClick") {
            case "Minimize": window.performMiniaturize(nil)
            case "None": break
            default: window.performZoom(nil)
            }
            return
        }
        window.performDrag(with: event)
    }
}

final class MainWindow: NSObject, NSWindowDelegate, WKNavigationDelegate, WKUIDelegate {
    /// Runs `work` once after a delay; the closure it returns calls it off. A test fires it by hand.
    typealias Later = (_ after: TimeInterval, _ work: @escaping () -> Void) -> () -> Void

    /// A main-run-loop timer, in the common modes so that an open menu does not hold it back.
    static let timer: Later = { after, work in
        let timer = Timer(timeInterval: after, repeats: false) { _ in work() }
        RunLoop.main.add(timer, forMode: .common)
        return { timer.invalidate() }
    }

    let window: NSWindow
    /// The page's view: made when the board is shown, let go while the window stays closed.
    private(set) var web: WKWebView?
    /// What every web view of the window is made from (WebKit copies it for each).
    private let configuration: WKWebViewConfiguration
    private let content = NSView()
    private let native = NSView()
    private let strip = DragStrip()
    private let releaseAfter: TimeInterval
    private let later: Later
    /// Calls off the release under way, while the window is closed.
    private var cancelRelease: (() -> Void)?
    /// The page's zoom, kept for the view made next.
    private var zoomLevel: CGFloat = 1
    /// The board, not a native view of the app's, is what the window is for now (its own wait
    /// for a board that is late included).
    private var onBoard = false
    /// A path asked for that no page has finished loading yet.
    private(set) var pendingPath: String?
    /// Put the cursor in the message box once the page in flight has loaded.
    private var focusWanted = false
    /// Called when the window will try its board again (`boardRetryAt`), for the app to look then.
    var retryScheduled: () -> Void = {}
    private weak var actions: WindowActions?
    /// Called when the window closes (the app then leaves the Dock).
    var closed: () -> Void = {}
    private(set) var address: BoardAddress?
    /// The address whose page has loaded, so its cookie is set: from then on this window goes there
    /// without the token (D133).
    private var signedIn: BoardAddress?
    // The app looks again when a retry is due (`retryScheduled`), a restart on the same port included.
    private var retryAfter: Date?
    private var retryDelay: TimeInterval = 0.5
    private var boardPath = "/"
    private var navigationInFlight: WKNavigation?
    var boardRetryDue: Bool { retryAfter.map { Date() >= $0 } ?? false }
    var boardRetryAt: Date? { retryAfter }
    private var lastRetry = Date.distantPast
    private var log: NSTextView?
    /// The card's column, where buttons are added after a command.
    private var column: NSStackView?
    /// The page, not a native card, is what the window shows.
    private var showingPage = false
    /// The page has loaded once: before that the window shows its own canvas.
    private var pageLoaded = false

    /// How wide the native card's text runs.
    private let measure: CGFloat = 440

    /// `releaseAfter`: how long the window stays closed before its web view goes; `later` waits.
    init(actions: WindowActions, dataStore: WKWebsiteDataStore = .default(),
         releaseAfter: TimeInterval = 120, later: @escaping Later = MainWindow.timer) {
        self.actions = actions
        self.releaseAfter = releaseAfter
        self.later = later
        configuration = WKWebViewConfiguration()
        // The page tells it runs in the app by this (decision D102: it adds `body.in-app`).
        configuration.applicationNameForUserAgent = "NyPiApp/\(appVersion)"
        configuration.websiteDataStore = dataStore
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1180, height: 780),
                          styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView],
                          backing: .buffered, defer: false)
        super.init()
        window.title = "NyPi"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        // An empty unified toolbar gives the traffic lights a roomier inset than a bare title bar.
        let toolbar = NSToolbar(identifier: "NyPiMainWindow")
        toolbar.showsBaselineSeparator = false
        toolbar.displayMode = .iconOnly
        window.toolbar = toolbar
        window.toolbarStyle = .unified
        window.isMovableByWindowBackground = false
        window.backgroundColor = Palette.canvas
        window.minSize = NSSize(width: 420, height: 480)
        window.isReleasedWhenClosed = false
        window.setFrameAutosaveName("NyPiMainWindow")
        window.delegate = self
        window.contentView = content
        native.translatesAutoresizingMaskIntoConstraints = false
        content.addSubview(native)
        fill(native)
        // Above the page: the window always moves by its top strip, leaving the right corner clear
        // for the narrow mobile bar's settings link when the window is resized below 900pt.
        strip.translatesAutoresizingMaskIntoConstraints = false
        content.addSubview(strip)
        let titlebar = max(28, window.frame.height - window.contentLayoutRect.height)
        NSLayoutConstraint.activate([
            strip.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            strip.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -56),
            strip.topAnchor.constraint(equalTo: content.topAnchor),
            strip.heightAnchor.constraint(equalToConstant: titlebar),
        ])
        native.isHidden = true
        if window.frame.origin == .zero { window.center() }
    }

    deinit { cancelRelease?() }

    private func fill(_ view: NSView) {
        NSLayoutConstraint.activate([
            view.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            view.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            view.topAnchor.constraint(equalTo: content.topAnchor),
            view.bottomAnchor.constraint(equalTo: content.bottomAnchor),
        ])
    }

    /// The web view, made now if there is none. It goes under the native card and the drag strip,
    /// so the title bar still moves the window, and starts hidden, signed out, at the kept zoom.
    @discardableResult
    private func makeWeb() -> WKWebView {
        if let web { return web }
        let web = WKWebView(frame: .zero, configuration: configuration)
        web.navigationDelegate = self
        web.uiDelegate = self
        web.allowsBackForwardNavigationGestures = true
        web.underPageBackgroundColor = Palette.canvas
        web.pageZoom = zoomLevel
        web.isHidden = true
        web.translatesAutoresizingMaskIntoConstraints = false
        content.addSubview(web, positioned: .below, relativeTo: native)
        fill(web)
        self.web = web
        // A new view has no page yet, and WebKit may have ended the networking process that held
        // the board's session cookie with the last one: it signs in through the token link again.
        signedIn = nil
        pageLoaded = false
        navigationInFlight = nil
        // Made while the window is closed (a command that ended after it closed): it goes again.
        if !window.isVisible { scheduleRelease() }
        return web
    }

    var isVisible: Bool { window.isVisible && !window.isMiniaturized }

    func windowWillClose(_ notification: Notification) {
        if let url = web?.url { rememberBoardPath(url) }
        // The message box is wanted for a window being used; one opened again is asked again.
        focusWanted = false
        closed()
        scheduleRelease()
        DispatchQueue.main.async { [weak self] in self?.updatePage() }
    }

    func windowDidMiniaturize(_ notification: Notification) { updatePage() }
    func windowDidDeminiaturize(_ notification: Notification) {
        revive()
        updatePage()
    }
    func windowDidBecomeKey(_ notification: Notification) {
        revive()
        updatePage()
    }

    private func scheduleRelease() {
        cancelRelease?()
        cancelRelease = later(releaseAfter) { [weak self] in
            self?.cancelRelease = nil
            self?.release()
        }
    }

    /// Call off a release under way: the window is open again.
    private func keep() {
        cancelRelease?()
        cancelRelease = nil
    }

    /// Let the web view go, unless the window opened again while the release waited (a reopen
    /// calls it off, but a timer already due may still run). The page's place is kept.
    private func release() {
        guard !isVisible, let web else { return }
        if let url = web.url { rememberBoardPath(url) }
        // Stopped and cut off first: WebKit calls no delegate of a view this window let go.
        web.stopLoading()
        web.navigationDelegate = nil
        web.uiDelegate = nil
        web.removeFromSuperview()
        self.web = nil
        navigationInFlight = nil
        pageLoaded = false
        retryAfter = nil
        focusWanted = false
    }

    /// Where the board serves now (nil: none, or the window is not for a board now), told while
    /// the window holds no page. A board gone lets the window's board go, so that opening the
    /// window makes no page for it; one that moved is where the page made next goes. The path
    /// asked for stays. With a page, `show(board:)` and the native views say what changed.
    func follow(board: BoardAddress?) {
        guard web == nil, onBoard else { return }
        guard let board else {
            // The address goes too: a hub that comes back on the same port with the same token
            // (`run/board.token` outlives a restart) is then a new board to the app, which shows it.
            onBoard = false
            address = nil
            retryAfter = nil
            return
        }
        if address != board {
            address = board
            retryDelay = 0.5
            retryAfter = nil
        }
    }

    /// The window is open again: no release, and a page that was let go is loaded again.
    private func revive() {
        keep()
        guard onBoard, web == nil, let address else { return }
        show(board: address)
    }

    /// Bring the window forward at `path` (every way the app opens it comes here). A page let go
    /// is made again once, at the path: the path is set before the window comes forward, since
    /// becoming key revives the page too.
    func open(path: String? = nil) {
        keep()
        let kept = web != nil
        if let path { pendingPath = path }
        window.makeKeyAndOrderFront(nil)
        if kept, let path { navigate(path) } else { revive() }
    }

    /// Show the page only when it is what the window shows, it has loaded, and the window is open
    /// and not in the Dock (covered is still open: see the top of this file); native views show
    /// when the page is not what the window shows.
    private func updatePage() {
        let open = window.isVisible && !window.isMiniaturized
        web?.isHidden = !(showingPage && pageLoaded && open)
        native.isHidden = showingPage
    }

    private func showPage() {
        showingPage = true
        updatePage()
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard navigation === navigationInFlight, let url = webView.url, isBoard(url) else { return }
        rememberBoardPath(url)
        // The load that finished is the one that went to the path asked for.
        pendingPath = nil
        signedIn = address
        retryAfter = nil
        retryDelay = 0.5
        pageLoaded = true
        showPage()
        if focusWanted {
            focusWanted = false
            focus(webView)
        }
    }

    func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        navigationInFlight = navigation
    }

    /// Only a failure of the current board navigation may schedule a retry.
    private func failed(_ navigation: WKNavigation?, _ error: Error) {
        guard navigation === navigationInFlight, !Self.superseded(error), address != nil else { return }
        let failure = error as NSError
        if failure.domain == NSURLErrorDomain,
           [NSURLErrorCannotConnectToHost, NSURLErrorTimedOut, NSURLErrorNetworkConnectionLost,
            NSURLErrorNotConnectedToInternet, NSURLErrorCannotFindHost].contains(failure.code) {
            loading(Words.startingNyPi)
            retryAfter = Date().addingTimeInterval(retryDelay)
            retryDelay = min(4, retryDelay * 2)
            retryScheduled()
        } else {
            pageLoaded = true
            showPage()
        }
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        failed(navigation, error)
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        failed(navigation, error)
    }

    /// A load that did not fail but gave way: cancelled by the load after it, or stopped by this
    /// window's own policy (the 401 answered through the token link). The page shows when the load
    /// that took its place finishes; showing it now would show an empty, white view.
    static func superseded(_ error: Error) -> Bool {
        let error = error as NSError
        let cancelled = error.domain == NSURLErrorDomain && error.code == NSURLErrorCancelled
        // WebKitErrorFrameLoadInterruptedByPolicyChange: a response this window declined.
        let interrupted = error.domain == "WebKitErrorDomain" && error.code == 102
        return cancelled || interrupted
    }

    // MARK: The board's page

    /// Show the page at `path`. The first load, or a board with a new address or token, goes
    /// through the token link; later ones by the cookie it set. A cookie the board no longer takes
    /// is answered with a 401, which goes through the link once more.
    func show(board: BoardAddress, path: String? = nil) {
        if let path { pendingPath = path }
        let changed = address != board
        let retry = retryAfter != nil
        let made = web == nil
        let web = makeWeb()
        let returning = !showingPage && navigationInFlight == nil
        onBoard = true
        address = board
        if changed { retryDelay = 0.5 }
        retryAfter = nil
        if changed || retry || returning || made || path != nil || web.url == nil {
            if !pageLoaded && !retry { loading(Words.startingNyPi) }
            load(board)
        }
    }

    /// Go to `path` once the board shows; at once when it already does.
    func navigate(_ path: String) {
        pendingPath = path
        guard onBoard, let address else { return }
        show(board: address, path: path)
    }

    /// Where the next load goes: the path asked for, else the page the window last showed.
    private var route: String { pendingPath ?? boardPath }

    private func load(_ board: BoardAddress) {
        guard let web, let link = target(board, route) else { return }
        // The endpoint is local. Bound WebKit's own wait as well as the retry delay.
        navigationInFlight = web.load(URLRequest(url: link, timeoutInterval: 4))
    }

    /// Where `path` is loaded from: the token link until the board's cookie is set.
    private func target(_ board: BoardAddress, _ path: String) -> URL? {
        signedIn == board ? board.url(path) : board.link(path)
    }

    /// Keep the displayed deep link across a reconnect, including changes made by the page.
    /// A token-bearing request belongs to authentication and never becomes the saved route.
    private func rememberBoardPath(_ url: URL) {
        guard isBoard(url), let parts = URLComponents(url: url, resolvingAgainstBaseURL: false),
              !(parts.queryItems ?? []).contains(where: { $0.name == "token" }) else { return }
        boardPath = parts.percentEncodedPath.isEmpty ? "/" : parts.percentEncodedPath
        if let query = parts.percentEncodedQuery { boardPath += "?\(query)" }
        if let fragment = parts.percentEncodedFragment { boardPath += "#\(fragment)" }
    }

    func reload() {
        // A page let go is loaded when the window opens, not behind its back.
        if web == nil && !isVisible { return }
        // No page to reload (none yet, or one that failed), or a path still asked for: the board
        // is loaded at the route instead.
        guard let web, let url = web.url, retryAfter == nil, pendingPath == nil else {
            if onBoard, let address { show(board: address, path: pendingPath) }
            return
        }
        rememberBoardPath(url)
        navigationInFlight = web.reload()
    }

    func zoom(by factor: CGFloat?) {
        zoomLevel = factor.map { min(3, max(0.5, zoomLevel * $0)) } ?? 1
        web?.pageZoom = zoomLevel
    }

    /// Put the cursor in the page's message box, for the menu's 新消息; once the page in flight
    /// has loaded, when one is. The page draws its box after it loads, so the script waits for it
    /// a few seconds.
    func focusComposer() {
        guard let web, pageLoaded, pendingPath == nil, !web.isLoading else {
            focusWanted = true
            return
        }
        focus(web)
    }

    private func focus(_ web: WKWebView) {
        window.makeFirstResponder(web)
        web.evaluateJavaScript("""
            (() => {
              const box = () => document.querySelector('textarea') || document.querySelector('input[type=text]');
              if (box()) return box().focus();
              const watch = new MutationObserver(() => { if (box()) { watch.disconnect(); box().focus(); } });
              watch.observe(document.documentElement, { childList: true, subtree: true });
              setTimeout(() => watch.disconnect(), 5000);
            })()
            """)
    }

    private func isBoard(_ url: URL) -> Bool {
        guard let address, url.scheme == "http", let host = url.host else { return false }
        return (host == "127.0.0.1" || host == "localhost") && url.port == address.port
    }

    /// What may leave the window for the user's own apps: web pages and mail, never a scheme that
    /// opens a program (`file:`, `x-apple…:`, an app's own URL scheme). Schemes are compared
    /// lowercased, as WebKit hands them on as written.
    private static let openOutside: Set<String> = ["http", "https", "mailto"]

    private func opensOutside(_ url: URL) -> Bool {
        Self.openOutside.contains(url.scheme?.lowercased() ?? "")
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        guard let url = navigationAction.request.url else { return decisionHandler(.cancel) }
        // Beside the board only the empty page: a `data:`, `blob:`, or other `about:` page is none
        // the board's page makes, and one put in front of the window would carry the window's look
        // without being the board.
        if isBoard(url) || url.absoluteString.lowercased() == "about:blank" {
            if navigationAction.targetFrame?.isMainFrame == true { rememberBoardPath(url) }
            return decisionHandler(.allow)
        }
        if opensOutside(url) {
            NSWorkspace.shared.open(url)
        }
        decisionHandler(.cancel)
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationResponse: WKNavigationResponse,
                 decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        // A cookie the board no longer takes (its token was made again, or the hub that serves it
        // started again on another port): through the link once more, with the token and port
        // `run/` holds now. The address this window kept is what the board refused, so it is not
        // tried again.
        if navigationResponse.isForMainFrame, (navigationResponse.response as? HTTPURLResponse)?.statusCode == 401,
           Date().timeIntervalSince(lastRetry) > 10, let url = navigationResponse.response.url {
            lastRetry = Date()
            decisionHandler(.cancel)
            rememberBoardPath(url)
            guard let fresh = actions?.reloadState() else {
                // No board serves now: the refused load is over, and the window waits at the path
                // still asked for, signing in again when it tries once more or the app's next look
                // at `run/` shows a board.
                signedIn = nil
                loading(Words.startingNyPi)
                retryAfter = Date().addingTimeInterval(retryDelay)
                retryDelay = min(4, retryDelay * 2)
                retryScheduled()
                return
            }
            address = fresh
            signedIn = nil
            if let link = fresh.link(route) { navigationInFlight = webView.load(URLRequest(url: link, timeoutInterval: 4)) }
            return
        }
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                 for navigationAction: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        // A link with `target="_blank"` (Markdown's) goes by the same allowlist as any other.
        if let url = navigationAction.request.url {
            if isBoard(url) {
                webView.load(navigationAction.request)
            } else if opensOutside(url) {
                NSWorkspace.shared.open(url)
            }
        }
        return nil
    }

    func webView(_ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping ([URL]?) -> Void) {
        // Only the board's own page, in its own frame, may ask for files (decision D141): what the
        // user picks is uploaded to the board, which keeps it in the vault's attachments. A frame
        // of anything else gets none.
        guard frame.isMainFrame, let url = frame.request.url, isBoard(url) else {
            completionHandler(nil)
            return
        }
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = parameters.allowsMultipleSelection
        panel.resolvesAliases = true
        panel.beginSheetModal(for: window) { response in
            completionHandler(response == .OK ? panel.urls : nil)
        }
    }

    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping () -> Void) {
        let alert = NSAlert()
        alert.messageText = message
        alert.beginSheetModal(for: window) { _ in completionHandler() }
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        let alert = NSAlert()
        alert.messageText = message
        alert.addButton(withTitle: Words.ok)
        alert.addButton(withTitle: Words.cancel)
        alert.beginSheetModal(for: window) { completionHandler($0 == .alertFirstButtonReturn) }
    }

    // MARK: Native views

    /// A rounded surface with a hairline border, in the workspace's colours.
    private func surface(_ fill: NSColor, radius: CGFloat) -> NSBox {
        let box = NSBox()
        box.boxType = .custom
        box.titlePosition = .noTitle
        box.fillColor = fill
        box.borderColor = Palette.hairline
        box.borderWidth = 1
        box.cornerRadius = radius
        box.contentViewMargins = .zero
        return box
    }

    /// Show `views` in a card in the middle of the window, top to bottom, aligned at the left.
    /// `board`: the card is the board's own wait (a retry); otherwise the app shows a view of its
    /// own and the board is no longer what the window is for.
    private func present(_ views: [NSView], board: Bool = false) {
        if !board {
            onBoard = false
            focusWanted = false
        }
        showingPage = false
        pageLoaded = false
        navigationInFlight = nil
        retryAfter = nil
        updatePage()
        native.subviews.forEach { $0.removeFromSuperview() }
        log = nil
        let stack = NSStackView(views: views)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12
        stack.edgeInsets = NSEdgeInsets(top: 32, left: 32, bottom: 32, right: 32)
        stack.translatesAutoresizingMaskIntoConstraints = false
        for view in views { stack.setCustomSpacing(view is NSImageView ? 18 : 12, after: view) }
        let card = surface(Palette.surface, radius: 14)
        card.translatesAutoresizingMaskIntoConstraints = false
        card.contentView = stack
        card.wantsLayer = true
        card.shadow = {
            let shadow = NSShadow()
            shadow.shadowColor = NSColor.black.withAlphaComponent(0.08)
            shadow.shadowBlurRadius = 24
            shadow.shadowOffset = NSSize(width: 0, height: -6)
            return shadow
        }()
        native.addSubview(card)
        NSLayoutConstraint.activate([
            card.centerXAnchor.constraint(equalTo: native.centerXAnchor),
            card.centerYAnchor.constraint(equalTo: native.centerYAnchor, constant: 12),
            card.widthAnchor.constraint(lessThanOrEqualTo: native.widthAnchor, constant: -48),
            card.widthAnchor.constraint(equalToConstant: measure + 64).withPriority(.defaultHigh),
            card.heightAnchor.constraint(lessThanOrEqualTo: native.heightAnchor, constant: -96),
        ])
        column = stack
    }

    private func label(_ text: String, size: CGFloat = 13, weight: NSFont.Weight = .regular,
                       secondary: Bool = false) -> NSTextField {
        let field = NSTextField(wrappingLabelWithString: text)
        field.font = .systemFont(ofSize: size, weight: weight)
        field.alignment = .left
        field.textColor = secondary ? .secondaryLabelColor : .labelColor
        field.preferredMaxLayoutWidth = measure
        field.lineBreakMode = .byWordWrapping
        field.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        return field
    }

    private func title(_ text: String) -> NSTextField {
        label(text, size: 20, weight: .semibold)
    }

    private func button(_ title: String, primary: Bool = false, _ action: @escaping () -> Void) -> NSButton {
        let button = ClosureButton(title: title, run: action)
        button.bezelStyle = .rounded
        button.controlSize = .large
        if primary { button.keyEquivalent = "\r" }
        return button
    }

    private func row(_ views: [NSView]) -> NSStackView {
        let row = NSStackView(views: views)
        row.orientation = .horizontal
        row.spacing = 8
        return row
    }

    private func icon() -> NSImageView {
        let view = NSImageView(image: NSApp.applicationIconImage ?? NSImage())
        view.imageScaling = .scaleProportionallyUpOrDown
        view.widthAnchor.constraint(equalToConstant: 56).isActive = true
        view.heightAnchor.constraint(equalToConstant: 56).isActive = true
        return view
    }

    /// The app waits for a board that does not serve yet.
    func showLoading(_ message: String, detail: String = "") {
        loading(message, detail: detail, board: false)
    }

    private func loading(_ message: String, detail: String = "", board: Bool = true) {
        let spinner = NSProgressIndicator()
        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.startAnimation(nil)
        var views: [NSView] = [icon(), row([spinner, label(message, size: 15, weight: .semibold)])]
        if !detail.isEmpty { views.append(label(detail, secondary: true)) }
        present(views, board: board)
    }

    func showSetup() {
        let entry = NSTextField()
        entry.placeholderString = Words.entryPlaceholder
        let code = NSTextField()
        code.placeholderString = Words.codePlaceholder
        for field in [entry, code] {
            field.controlSize = .large
            field.bezelStyle = .roundedBezel
            field.widthAnchor.constraint(equalToConstant: measure).isActive = true
        }
        let join = NSStackView(views: [
            label(Words.joinHub, size: 13, weight: .semibold),
            entry, code,
            button(Words.join) { [weak self] in
                self?.actions?.joinHub(entry: entry.stringValue.trimmingCharacters(in: .whitespaces),
                                       code: code.stringValue.trimmingCharacters(in: .whitespaces))
            },
        ])
        join.orientation = .vertical
        join.alignment = .leading
        join.spacing = 8
        join.edgeInsets = NSEdgeInsets(top: 12, left: 0, bottom: 0, right: 0)
        join.isHidden = true
        present([
            icon(),
            title(Words.welcome),
            label(Words.welcomeAbout, secondary: true),
            row([
                button(Words.useAsHub, primary: true) { [weak self] in self?.actions?.useAsHub() },
                button(Words.joinExisting) { join.isHidden.toggle() },
            ]),
            join,
        ])
    }

    /// What a running command says, line by line.
    func showCommand(_ title: String) {
        let scroll = NSTextView.scrollableTextView()
        scroll.drawsBackground = false
        scroll.borderType = .noBorder
        let text = scroll.documentView as? NSTextView
        text?.isEditable = false
        text?.drawsBackground = false
        text?.textContainerInset = NSSize(width: 10, height: 10)
        text?.font = .monospacedSystemFont(ofSize: 11.5, weight: .regular)
        let frame = surface(Palette.sunken, radius: 8)
        frame.contentView = scroll
        frame.widthAnchor.constraint(equalToConstant: measure).isActive = true
        frame.heightAnchor.constraint(equalToConstant: 240).isActive = true
        present([icon(), self.title(title), frame])
        log = text
    }

    func appendLog(_ line: String) {
        guard let log else { return }
        log.textStorage?.append(NSAttributedString(string: line + "\n", attributes: [
            .font: NSFont.monospacedSystemFont(ofSize: 11.5, weight: .regular), .foregroundColor: NSColor.labelColor,
        ]))
        log.scrollToEndOfDocument(nil)
    }

    /// After a command: what to do next.
    func addButtons(_ buttons: [(String, () -> Void)]) {
        guard let column else { return }
        column.addArrangedSubview(row(buttons.enumerated().map { button($0.element.0, primary: $0.offset == 0, $0.element.1) }))
    }

    func showStopped(_ which: String) {
        present([
            icon(),
            title(Words.stoppedTitle),
            label(Words.stoppedAbout(which), secondary: true),
            button(Words.start(which), primary: true) { [weak self] in self?.actions?.startServices() },
        ])
    }

    func showNode(name: String, trust: String) {
        present([
            icon(),
            title(Words.nodeTitle),
            label(Words.nodeAbout(name, trust: trust), secondary: true),
            label(Words.nodeNotices, size: 12, secondary: true),
        ])
    }
}

private extension NSLayoutConstraint {
    func withPriority(_ priority: NSLayoutConstraint.Priority) -> NSLayoutConstraint {
        self.priority = priority
        return self
    }
}

/// A button that runs a closure.
final class ClosureButton: NSButton {
    private var run: () -> Void = {}

    convenience init(title: String, run: @escaping () -> Void) {
        self.init(frame: .zero)
        self.title = title
        self.run = run
        target = self
        action = #selector(clicked)
    }

    @objc private func clicked() { run() }
}
