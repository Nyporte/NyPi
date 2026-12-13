// Exercise the app's real WebKit navigation delegate against a board that starts listening late,
// and a window that lets its web view go while closed and makes it again for a deep link. Binding
// first reserves the same port for both attempts. No installed hub or user home is read.
import AppKit
import Darwin
import WebKit

final class Actions: WindowActions {
    let board: BoardAddress
    /// Whether `run/` names a board now; a 401 then finds none.
    var serving = true
    init(_ port: Int) { board = BoardAddress(port: port, token: "fixture") }
    func useAsHub() {}
    func joinHub(entry: String, code: String) {}
    func startServices() {}
    func reloadState() -> BoardAddress? { serving ? board : nil }
}

func waitUntil(_ what: String, _ ready: () -> Bool) {
    let deadline = Date().addingTimeInterval(45)
    while !ready() {
        precondition(Date() < deadline, what)
        RunLoop.current.run(until: Date().addingTimeInterval(0.02))
    }
}

/// A socket bound to a free port on 127.0.0.1, not yet listening.
func reserve() -> (socket: Int32, port: Int) {
    let listener = socket(AF_INET, SOCK_STREAM, 0)
    precondition(listener >= 0)
    var address = sockaddr_in()
    address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    address.sin_family = sa_family_t(AF_INET)
    address.sin_addr.s_addr = inet_addr("127.0.0.1")
    var size = socklen_t(MemoryLayout<sockaddr_in>.size)
    withUnsafeMutablePointer(to: &address) { ptr in
        ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            precondition(bind(listener, $0, size) == 0)
            precondition(getsockname(listener, $0, &size) == 0)
        }
    }
    return (listener, Int(UInt16(bigEndian: address.sin_port)))
}

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
app.finishLaunching()

// MARK: A board that starts listening late

let (listener, port) = reserve()
let actions = Actions(port)
let main = MainWindow(actions: actions, dataStore: .nonPersistent())
main.show(board: actions.board, path: "/task/fixture")
waitUntil("refused board load never scheduled a retry") { main.boardRetryDue }
precondition(main.web?.isHidden ?? false)
precondition(listen(listener, 4) == 0)
DispatchQueue.global().async {
    let client = accept(listener, nil, nil)
    precondition(client >= 0)
    let socket = FileHandle(fileDescriptor: client, closeOnDealloc: true)
    let request = String(decoding: socket.availableData, as: UTF8.self)
    precondition(request.hasPrefix("GET /task/fixture?token=fixture "))
    let body = "<title>Board is ready</title>"
    let response = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)"
    socket.write(Data(response.utf8))
    socket.closeFile()
    close(listener)
}
// The app looks at `run/` when this retry becomes due, and calls show.
main.show(board: actions.board)
waitUntil("board never loaded after the listener started") { main.web?.title == "Board is ready" && !(main.web?.isLoading ?? true) }
precondition(!main.boardRetryDue)

// MARK: A deep link through a late board, an idle release, a cold start, and a 401

/// Serves as the board does: a token link sets the cookie and redirects to the same path without
/// the token; a page is titled by its path. `/?approval=ap-3` and `/?approval=ap-4` without the
/// token are each refused once with a 401, as a board started again refuses an old cookie.
final class Board {
    private let lock = NSLock()
    private var seen: [String] = []
    private var refuseOnce: Set<String> = ["/?approval=ap-3", "/?approval=ap-4"]

    var requests: [String] { lock.lock(); defer { lock.unlock() }; return seen }

    func serve(_ listener: Int32) {
        precondition(listen(listener, 16) == 0)
        Thread.detachNewThread {
            while true {
                let client = accept(listener, nil, nil)
                guard client >= 0 else { return }
                let socket = FileHandle(fileDescriptor: client, closeOnDealloc: true)
                let request = String(decoding: socket.availableData, as: UTF8.self)
                let target = request.split(separator: " ").dropFirst().first.map(String.init) ?? "/"
                socket.write(Data(self.answer(target).utf8))
                socket.closeFile()
            }
        }
    }

    private func answer(_ target: String) -> String {
        lock.lock()
        seen.append(target)
        let refuse = refuseOnce.remove(target) != nil
        lock.unlock()
        if refuse {
            return "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        }
        if var parts = URLComponents(string: target), parts.queryItems?.contains(where: { $0.name == "token" }) == true {
            parts.queryItems = parts.queryItems?.filter { $0.name != "token" }
            if parts.queryItems?.isEmpty == true { parts.queryItems = nil }
            return "HTTP/1.1 302 Found\r\nLocation: \(parts.string ?? "/")\r\nSet-Cookie: nypi_board=fixture; HttpOnly; Path=/\r\n"
                + "Content-Length: 0\r\nConnection: close\r\n\r\n"
        }
        let body = "<title>\(target)</title>"
        return "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)"
    }
}

/// The window's release timer, fired by hand.
final class Clock {
    private var waiting: [Int: () -> Void] = [:]
    private var next = 0
    private(set) var cancelled = 0
    var pending: Int { waiting.count }

    func later(_ after: TimeInterval, _ work: @escaping () -> Void) -> () -> Void {
        precondition(after == 90, "the window waits as long as it was told")
        let id = next
        next += 1
        waiting[id] = work
        return { [weak self] in
            if self?.waiting.removeValue(forKey: id) != nil { self?.cancelled += 1 }
        }
    }

    func fire() {
        let due = waiting
        waiting = [:]
        due.values.forEach { $0() }
    }
}

func loaded(_ window: MainWindow, _ path: String) {
    waitUntil("the page at \(path) never loaded") {
        window.web?.title == path && !(window.web?.isLoading ?? true) && window.pendingPath == nil
    }
}

/// The web view is under the native card, which is under the strip that moves the window.
func layered(_ window: MainWindow) -> Bool {
    guard let content = window.window.contentView, let web = window.web,
          let page = content.subviews.firstIndex(of: web),
          let strip = content.subviews.firstIndex(where: { $0 is DragStrip }) else { return false }
    return page == 0 && strip == content.subviews.count - 1 && content.subviews.count == 3
}

let (late, latePort) = reserve()
let board = Board()
let clock = Clock()
// The window holds its actions weakly, as the app's delegate outlives it.
let deepActions = Actions(latePort)
let deep = MainWindow(actions: deepActions, dataStore: .nonPersistent(), releaseAfter: 90, later: clock.later)
deep.window.alphaValue = 0
deep.window.setFrame(NSRect(x: 40, y: 40, width: 900, height: 640), display: false)

// A banner's path before any board serves waits in the window, and survives the late board's retry.
deep.open(path: "/?approval=ap-1")
// As AppKit placed it on the screen.
let frame = deep.window.frame
precondition(deep.web == nil && deep.pendingPath == "/?approval=ap-1", "a path asked for before the board waits")
deep.show(board: deepActions.board)
waitUntil("the late board was never retried") { deep.boardRetryDue }
precondition(deep.pendingPath == "/?approval=ap-1", "a retry keeps the path asked for")
board.serve(late)
deep.show(board: deepActions.board)
loaded(deep, "/?approval=ap-1")
precondition(board.requests.contains("/?approval=ap-1&token=fixture"), "the late board was asked for the deep link")
precondition(layered(deep), "the page is under the native card and the drag strip")
deep.zoom(by: 1.25)

// Closed, then opened again before the release is due: the release is called off, the page kept.
let page = deep.web
deep.window.close()
precondition(clock.pending == 1, "a closed window waits to let its page go")
let calledOff = clock.cancelled
deep.open()
precondition(clock.pending == 0 && clock.cancelled == calledOff + 1, "opening the window calls the release off")
precondition(deep.web === page, "a window opened in time keeps its page")

// A release already due when the window opened again lets nothing go.
deep.window.close()
deep.window.orderFront(nil)
precondition(deep.window.isVisible)
clock.fire()
precondition(deep.web === page, "a release that finds the window open again lets nothing go")

// Closed past the release: the page goes, and its place is kept.
deep.window.close()
clock.fire()
precondition(deep.web == nil, "the closed window let its page go")
deep.zoom(by: nil)
deep.zoom(by: 1.25)
deep.reload()
deep.focusComposer()
precondition(deep.web == nil, "the menus touch no page while the window is closed")

// A banner's path made the page again, signed in again through the token link.
deep.open(path: "/?turn=c-9")
loaded(deep, "/?turn=c-9")
precondition(board.requests.contains("/?turn=c-9&token=fixture"), "a page made again signs in through the token link")
guard let made = deep.web else { preconditionFailure("no page made again") }
precondition(made !== page, "a page let go is made new")
precondition(layered(deep), "the page made again is under the native card and the drag strip")
precondition(made.navigationDelegate === deep && made.uiDelegate === deep, "the page made again answers to the window")
precondition(made.configuration.applicationNameForUserAgent == "NyPiApp/\(appVersion)", "the page made again is the app's")
precondition(made.allowsBackForwardNavigationGestures, "the page made again keeps its gestures")
precondition(abs(made.pageZoom - 1.25) < 0.001, "the page made again keeps its zoom")
precondition(deep.window.frame == frame, "the window keeps its frame")

// Reopened with no path: the page it last showed.
deep.window.close()
clock.fire()
deep.open()
loaded(deep, "/?turn=c-9")

// A join link while the page is let go, then a 401 on a signed-in page: the path survives both.
deep.window.close()
clock.fire()
deep.open(path: "/?join=123456")
loaded(deep, "/?join=123456")
deep.navigate("/?approval=ap-3")
loaded(deep, "/?approval=ap-3")
let asked = board.requests.filter { $0.hasPrefix("/?approval=ap-3") }
precondition(asked == ["/?approval=ap-3", "/?approval=ap-3&token=fixture", "/?approval=ap-3"],
             "a 401 signs in again at the path asked for: \(asked)")

// The board stops while the window is closed and its page let go: opening the window makes no
// page for it, and the path asked for waits until a board serves again.
deep.window.close()
clock.fire()
precondition(deep.web == nil)
deep.follow(board: nil)
precondition(deep.address == nil, "a board that stopped lets the window's address go")
// The hub comes back on the same port with the same token while the window is still closed.
deep.follow(board: deepActions.board)
precondition(deep.address == nil && deep.web == nil, "a closed window not for a board takes no address")
deep.open(path: "/?approval=ap-5")
precondition(deep.web == nil && deep.pendingPath == "/?approval=ap-5", "no page is made for a board that stopped")
// What the app's refresh checks: the same board is still new to the window, which has no page.
precondition(deep.address != deepActions.board, "the same board after a restart is shown again")
deep.show(board: deepActions.board)
precondition(deep.web != nil, "the page is made again for the same board")
loaded(deep, "/?approval=ap-5")
precondition(deep.address == deepActions.board, "the page made again is the same board's")

// The board moves while the window is closed: the page made again goes to where it serves now.
let (moved, movedPort) = reserve()
let movedBoard = Board()
movedBoard.serve(moved)
let movedAddress = BoardAddress(port: movedPort, token: "fixture")
deep.window.close()
clock.fire()
let before = board.requests.count
deep.follow(board: movedAddress)
deep.open()
loaded(deep, "/?approval=ap-5")
precondition(deep.address == movedAddress, "the page made again is the moved board's")
precondition(board.requests.count == before, "the board that moved is not asked: \(board.requests.dropFirst(before))")
precondition(movedBoard.requests.first == "/?approval=ap-5&token=fixture", "the moved board signs the page in: \(movedBoard.requests)")

// A 401 when no board serves: the refused load is over and the path asked for waits for the
// board, then signs in again at that path. A window of its own: one 401 is answered per ten seconds.
let (lost, lostPort) = reserve()
let lostBoard = Board()
lostBoard.serve(lost)
let lostActions = Actions(lostPort)
let lone = MainWindow(actions: lostActions, dataStore: .nonPersistent(), releaseAfter: 90, later: clock.later)
lone.window.alphaValue = 0
lone.open(path: "/?join=7")
lone.show(board: lostActions.board)
loaded(lone, "/?join=7")
lostActions.serving = false
lone.navigate("/?approval=ap-4")
waitUntil("a 401 with no board serving never waited for one") { lone.boardRetryAt != nil }
precondition(lone.pendingPath == "/?approval=ap-4", "a 401 with no board keeps the path asked for")
precondition(lone.web?.isHidden ?? false, "the refused page is not shown")
lostActions.serving = true
lone.show(board: lostActions.board)
loaded(lone, "/?approval=ap-4")
let again = lostBoard.requests.filter { $0.hasPrefix("/?approval=ap-4") }
precondition(again == ["/?approval=ap-4", "/?approval=ap-4&token=fixture", "/?approval=ap-4"],
             "the path asked for signs in again once a board serves: \(again)")
lone.window.close()

print("The window recovers a late board and keeps deep links across a page let go and made again.")
