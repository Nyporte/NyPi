// NyPi.app's link to the local board (decision D103): the board's CSRF value (`/api/hello`), the
// actions a notification's buttons send (`POST /api/action`), and the live stream
// (`LiveStream.path`, server-sent events) that tells the app what waits on the user.
// This file only moves bytes: what they say, both ways, is read and written in BoardWire.swift
// (decisions D123, D158), and the words the app shows for it are in Words.swift. The app
// authenticates as the board's own page does after its link was opened: with the `nypi_board`
// cookie, whose value is the token in `run/board.token`.
//
// The app's stream is passive: it follows the board from the menu bar, where nobody reads, so it
// must not count as a viewer. A counted viewer tells the hub the user is watching, and the hub
// then holds back what it would send to Telegram, a webhook, or the outbox. It asks for no
// flights (`flights=0`): the planes' running steps are the page's to draw, and the menu bar would
// only read and drop them, many a second while Lucia works.
import Foundation

final class BoardClient {
    let address: BoardAddress
    private let session: URLSession
    /// Guards `csrf` and `invalidated`: sends run on the main queue and finish on the session's.
    private let lock = NSLock()
    private var csrf: String?
    /// After `invalidate()` the session takes no new task (it would raise), so a send still
    /// under way when the board's address changed ends with an answer instead.
    private var invalidated = false

    init(address: BoardAddress) {
        self.address = address
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpShouldSetCookies = false
        configuration.httpCookieAcceptPolicy = .never
        configuration.timeoutIntervalForRequest = 15
        session = URLSession(configuration: configuration)
    }

    /// Let what is under way finish and release the session; the client takes nothing more.
    func invalidate() {
        lock.lock()
        defer { lock.unlock() }
        guard !invalidated else { return }
        invalidated = true
        session.finishTasksAndInvalidate()
    }

    func request(_ path: String, method: String = "GET") -> URLRequest? {
        guard let url = address.url(path) else { return nil }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue("nypi_board=\(address.token)", forHTTPHeaderField: "Cookie")
        return request
    }

    private var storedCsrf: String? {
        get { lock.lock(); defer { lock.unlock() }; return csrf }
        set { lock.lock(); defer { lock.unlock() }; csrf = newValue }
    }

    /// Start `request` unless the client was invalidated; false when it was not started.
    private func start(_ request: URLRequest, _ done: @escaping (Data?, URLResponse?, Error?) -> Void) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard !invalidated else { return false }
        session.dataTask(with: request, completionHandler: done).resume()
        return true
    }

    private func hello(_ done: @escaping (String?) -> Void) {
        guard let request = request("/api/hello") else { return done(nil) }
        let started = start(request) { data, _, _ in
            done(data.flatMap(helloCsrf))
        }
        if !started { done(nil) }
    }

    /// Send `action`; `done` gets whether the board did it and what came of it in the app's words
    /// (`Words.answer`), on the main queue.
    func send(_ action: BoardAction, retried: Bool = false, done: @escaping (Bool, String) -> Void) {
        let finish = { (ok: Bool, message: String) in DispatchQueue.main.async { done(ok, message) } }
        guard let csrf = storedCsrf else {
            hello { value in
                guard let value else { return finish(false, Words.boardSilent) }
                self.storedCsrf = value
                self.send(action, retried: retried, done: done)
            }
            return
        }
        guard var request = request("/api/action", method: "POST"), let body = action.body else {
            return finish(false, Words.answerNotSent)
        }
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(csrf, forHTTPHeaderField: "x-board-csrf")
        request.httpBody = body
        let started = start(request) { data, response, _ in
            let status = (response as? HTTPURLResponse)?.statusCode ?? 0
            // A board started again has a new CSRF value: asked once more.
            if status == 403 && !retried {
                self.storedCsrf = nil
                self.send(action, retried: true, done: done)
                return
            }
            guard let answer = data.flatMap({ ActionAnswer(data: $0) }) else {
                return finish(false, Words.boardAnswered(status))
            }
            finish(answer.ok, Words.answer(answer))
        }
        if !started { finish(false, Words.boardChanged) }
    }
}

/// The board's live stream, read as server-sent events, passive (it is never counted as a
/// viewer). `event` gets each event's name and its JSON on the main queue; `ended` is called once
/// when the stream stops by itself, for the caller to start another (not after `stop()`).
final class LiveStream: NSObject, URLSessionDataDelegate {
    /// What the menu bar follows: the home screen and the conversation, passively, without flights.
    static let path = "/api/live?chat=1&passive=1&flights=0"

    private var session: URLSession?
    /// Read and fed on the session's serial delegate queue only.
    private var events = ServerSentEvents()
    private let event: (String, [String: Any]) -> Void
    private let ended: () -> Void
    /// Guards `finished`: `stop()` runs on the main queue, the session's callbacks on its own.
    private let lock = NSLock()
    private var finished = false
    /// Set by `stop()`, read on the main queue only: an event or an end the session's queue
    /// handed the main queue before the stop is dropped there, never delivered after it.
    private var stopped = false

    init(client: BoardClient, event: @escaping (String, [String: Any]) -> Void, ended: @escaping () -> Void) {
        self.event = event
        self.ended = ended
        super.init()
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpShouldSetCookies = false
        configuration.timeoutIntervalForRequest = 120
        configuration.timeoutIntervalForResource = 7 * 24 * 3600
        let queue = OperationQueue()
        queue.maxConcurrentOperationCount = 1
        let session = URLSession(configuration: configuration, delegate: self, delegateQueue: queue)
        self.session = session
        guard var request = client.request(LiveStream.path) else {
            // The session holds its delegate (this stream) until it is invalidated.
            session.invalidateAndCancel()
            self.session = nil
            if finish() { deliverEnd() }
            return
        }
        request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        session.dataTask(with: request).resume()
    }

    /// Mark the stream finished; true for the one caller that did it first.
    private func finish() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if finished { return false }
        finished = true
        return true
    }

    /// Close the stream (on the main queue); `ended` is not called.
    func stop() {
        stopped = true
        _ = finish()
        session?.invalidateAndCancel()
        session = nil
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
                    completionHandler: @escaping (URLSession.ResponseDisposition) -> Void) {
        let ok = (response as? HTTPURLResponse)?.statusCode == 200
        completionHandler(ok ? .allow : .cancel)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        for sent in events.feed(data) {
            guard let object = liveEventObject(sent.data) else { continue }
            let deliver = event
            DispatchQueue.main.async { [weak self] in
                guard let self, !self.stopped else { return }
                deliver(sent.name, object)
            }
        }
        // An event past the bound is never whole here: the stream ends, and the app opens another.
        if events.overflowed { dataTask.cancel() }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        // A session keeps its delegate until it is invalidated.
        session.finishTasksAndInvalidate()
        if finish() { deliverEnd() }
    }

    /// `ended`, on the main queue, unless the stream was stopped before it got there.
    private func deliverEnd() {
        let ended = self.ended
        DispatchQueue.main.async { [weak self] in
            guard let self, !self.stopped else { return }
            ended()
        }
    }
}

/// The live stream's framing (server-sent events), fed its bytes in whatever pieces they arrive.
/// Lines end with LF, CRLF, or CR, and a blank line ends an event; `:` starts a comment (the
/// board's keep-alive); `data:` lines join with LF; an event with no data is no event. A CR ends
/// its line at once, even as the last byte so far: an LF that comes next is the rest of a CRLF.
///
/// The bytes wait in one buffer read from `head` on: taking a line moves `head`, never the bytes
/// after it, and the search for a line's end goes on from `scan`, so a long line coming in many
/// pieces is looked through once. The buffer is emptied when all of it is read and shifted only
/// once the read part is both 4 KiB and half of it, which keeps the work per byte constant.
/// Lines are split at CR and LF only, which never occur inside a multi-byte UTF-8 character, so a
/// character split between pieces is decoded whole. What one event may hold is bounded, line by
/// line as its lines are found, so an event past the bound is never put together, whatever the
/// pieces it came in.
struct ServerSentEvents {
    struct Event: Equatable {
        let name: String
        let data: String
    }

    /// The largest event the app reads (the whole conversation, as the stream opens, is the largest).
    static let defaultLimit = 32 << 20

    private let limit: Int
    private var buffer = Data()
    private var head = 0
    private var scan = 0
    private var name = ""
    private var data: [String] = []
    private var held = 0
    private var started = false
    /// The last line ended with a CR at the end of what had come: an LF that starts the next piece
    /// belongs to it.
    private var skipLF = false
    /// An event went past the bound: nothing more is read.
    private(set) var overflowed = false

    init(limit: Int = ServerSentEvents.defaultLimit) {
        self.limit = limit
    }

    /// The bytes kept now, read or not.
    var buffered: Int { buffer.count }

    /// Take the next piece of the stream; the events it completed, in order.
    mutating func feed(_ chunk: Data) -> [Event] {
        guard !overflowed else { return [] }
        buffer.append(chunk)
        var events: [Event] = []
        while let found = nextLine() {
            // A line that would take its event past the bound is never read.
            if held + found.line.count > limit {
                overflow()
                return events
            }
            if let event = take(found.line) { events.append(event) }
            head = found.next
            scan = found.next
        }
        compact()
        if buffer.count - head + held > limit { overflow() }
        return events
    }

    /// Past the bound: everything kept goes, and nothing more is read.
    private mutating func overflow() {
        overflowed = true
        buffer = Data()
        head = 0
        scan = 0
        name = ""
        data = []
        held = 0
    }

    private enum Found {
        /// `crLast`: the line ended with a CR that is the last byte so far.
        case line(Range<Int>, next: Int, crLast: Bool)
        /// No whole line yet: the search goes on from here when more comes.
        case wait(from: Int)
    }

    /// The next whole line (its bytes, without its end) and where the line after it starts.
    private mutating func nextLine() -> (line: Range<Int>, next: Int)? {
        if skipLF, head < buffer.count {
            skipLF = false
            if buffer[buffer.startIndex + head] == 0x0A {
                head += 1
                scan = max(scan, head)
            }
        }
        let from = scan, head = self.head
        let found: Found = buffer.withUnsafeBytes { bytes in
            var index = from
            while index < bytes.count {
                switch bytes[index] {
                case 0x0A:
                    return .line(head..<index, next: index + 1, crLast: false)
                case 0x0D:
                    let after = index + 1
                    if after < bytes.count && bytes[after] == 0x0A {
                        return .line(head..<index, next: after + 1, crLast: false)
                    }
                    return .line(head..<index, next: after, crLast: after == bytes.count)
                default:
                    index += 1
                }
            }
            return .wait(from: index)
        }
        switch found {
        case .line(let line, let next, let crLast):
            if crLast { skipLF = true }
            return (line: line, next: next)
        case .wait(let from):
            scan = from
            return nil
        }
    }

    private mutating func take(_ line: Range<Int>) -> Event? {
        var bytes = buffer[(buffer.startIndex + line.lowerBound)..<(buffer.startIndex + line.upperBound)]
        if !started {
            started = true
            if bytes.starts(with: [0xEF, 0xBB, 0xBF]) { bytes = bytes.dropFirst(3) }
        }
        guard let first = bytes.first else { return dispatch() }
        if first == UInt8(ascii: ":") { return nil }
        let colon = bytes.firstIndex(of: UInt8(ascii: ":"))
        let field = String(decoding: bytes[..<(colon ?? bytes.endIndex)], as: UTF8.self)
        var value = colon.map { bytes[bytes.index(after: $0)...] } ?? bytes[bytes.endIndex...]
        if value.first == UInt8(ascii: " ") { value = value.dropFirst() }
        switch field {
        case "event":
            name = String(decoding: value, as: UTF8.self).trimmingCharacters(in: .whitespaces)
        case "data":
            data.append(String(decoding: value, as: UTF8.self))
            held += value.count + 1
        default:
            // `id` and `retry`: the app reconnects on its own terms and resumes nothing.
            break
        }
        return nil
    }

    /// A blank line: the event so far, if it has data; a new one begins either way.
    private mutating func dispatch() -> Event? {
        defer {
            name = ""
            data = []
            held = 0
        }
        guard !data.isEmpty else { return nil }
        return Event(name: name.isEmpty ? "message" : name, data: data.joined(separator: "\n"))
    }

    private mutating func compact() {
        if head == buffer.count {
            // A large buffer is let go rather than kept for the next small piece.
            buffer.removeAll(keepingCapacity: buffer.count <= 64 << 10)
            head = 0
            scan = 0
        } else if head >= 4096 && head * 2 >= buffer.count {
            buffer.removeSubrange(buffer.startIndex..<(buffer.startIndex + head))
            scan -= head
            head = 0
        }
    }
}
