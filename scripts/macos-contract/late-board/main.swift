// Exercise the app's real WebKit navigation delegate against a board that starts listening late.
// Binding first reserves the same port for both attempts. No installed hub or user home is read.
import AppKit
import Darwin
import WebKit

final class Actions: WindowActions {
    let board: BoardAddress
    init(_ port: Int) { board = BoardAddress(port: port, token: "fixture") }
    func useAsHub() {}
    func joinHub(entry: String, code: String) {}
    func startServices() {}
    func reloadState() -> BoardAddress? { board }
}

func waitUntil(_ what: String, _ ready: () -> Bool) {
    let deadline = Date().addingTimeInterval(45)
    while !ready() {
        precondition(Date() < deadline, what)
        RunLoop.current.run(until: Date().addingTimeInterval(0.02))
    }
}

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

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
app.finishLaunching()
let actions = Actions(Int(UInt16(bigEndian: address.sin_port)))
let main = MainWindow(actions: actions, dataStore: .nonPersistent())
main.show(board: actions.board, path: "/task/fixture")
waitUntil("refused board load never scheduled a retry") { main.boardRetryDue }
precondition(main.web.isHidden)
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
// The app's run-directory tick calls show when this retry becomes due.
main.show(board: actions.board)
waitUntil("board never loaded after the listener started") { main.web.title == "Board is ready" && !main.web.isLoading }
precondition(!main.boardRetryDue)
