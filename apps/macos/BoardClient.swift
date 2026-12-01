// NyPi.app's link to the local board (decision D103): the board's CSRF value (`/api/hello`), the
// actions a notification's buttons send (`POST /api/action`, `BoardAction` in BoardWire.swift),
// and the live stream (`/api/live?chat=1&passive=1`, server-sent events) that tells the app what
// waits on the user. The app authenticates as the board's own page does after its link was
// opened: with the `nypi_board` cookie, whose value is the token in `run/board.token`.
//
// The app's stream is passive: it follows the board from the menu bar, where nobody reads, so it
// must not count as a viewer. A counted viewer tells the hub the user is watching, and the hub
// then holds back what it would send to Telegram, a webhook, or the outbox.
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
            let body = data.flatMap { try? JSONSerialization.jsonObject(with: $0) } as? [String: Any]
            done(body?["csrf"] as? String)
        }
        if !started { done(nil) }
    }

    /// Send `action`; `done` gets whether the board did it and what it said, on the main queue.
    func send(_ action: BoardAction, retried: Bool = false, done: @escaping (Bool, String) -> Void) {
        let finish = { (ok: Bool, message: String) in DispatchQueue.main.async { done(ok, message) } }
        guard let csrf = storedCsrf else {
            hello { value in
                guard let value else { return finish(false, "The board did not answer.") }
                self.storedCsrf = value
                self.send(action, retried: retried, done: done)
            }
            return
        }
        guard var request = request("/api/action", method: "POST"),
              let body = try? JSONSerialization.data(withJSONObject: action.json) else {
            return finish(false, "The answer could not be sent.")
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
            let result = data.flatMap { try? JSONSerialization.jsonObject(with: $0) } as? [String: Any]
            finish(result?["ok"] as? Bool ?? false, result?["message"] as? String ?? "The board answered \(status).")
        }
        if !started { finish(false, "The board changed while the answer was sent; try again.") }
    }
}

/// The board's live stream, read as server-sent events, passive (it is never counted as a
/// viewer). `event` gets each event's name and its JSON on the main queue; `ended` is called once
/// when the stream stops by itself, for the caller to start another (not after `stop()`).
final class LiveStream: NSObject, URLSessionDataDelegate {
    private var session: URLSession?
    private var buffer = Data()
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
        guard var request = client.request("/api/live?chat=1&passive=1") else {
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
        buffer.append(data)
        // Events end with a blank line.
        while let range = buffer.range(of: Data("\n\n".utf8)) {
            let block = String(decoding: buffer[buffer.startIndex..<range.lowerBound], as: UTF8.self)
            buffer.removeSubrange(buffer.startIndex..<range.upperBound)
            var name = "message"
            var lines: [String] = []
            for line in block.split(separator: "\n", omittingEmptySubsequences: false) {
                if line.hasPrefix(":") { continue }
                if line.hasPrefix("event:") {
                    name = line.dropFirst(6).trimmingCharacters(in: .whitespaces)
                } else if line.hasPrefix("data:") {
                    var value = line.dropFirst(5)
                    if value.hasPrefix(" ") { value = value.dropFirst() }
                    lines.append(String(value))
                }
            }
            guard !lines.isEmpty,
                  let json = try? JSONSerialization.jsonObject(with: Data(lines.joined(separator: "\n").utf8)),
                  let object = json as? [String: Any] else { continue }
            let deliver = event
            DispatchQueue.main.async { [weak self] in
                guard let self, !self.stopped else { return }
                deliver(name, object)
            }
        }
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
