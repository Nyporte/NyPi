// NyPi.app's link to the local board (decision D103): the board's CSRF value (`/api/hello`), the
// actions a notification's buttons send (`POST /api/action`, as `nypi_board_proto::Action`
// serializes them), and the live stream (`/api/live?chat=1`, server-sent events) that tells the app
// what waits on the user. The app authenticates as the board's own page does after its link was
// opened: with the `nypi_board` cookie, whose value is the token in `run/board.token`.
import Foundation

/// What the user answers from a notification. The JSON is exactly what the board's `Action` reads
/// (`#[serde(tag = "action", rename_all = "camelCase", rename_all_fields = "camelCase")]`).
enum BoardAction {
    case approve(id: String)
    case deny(id: String)
    case admit(code: String, execOnly: Bool)
    case refuse(code: String)

    var json: [String: Any] {
        switch self {
        case .approve(let id): return ["action": "approve", "id": id]
        case .deny(let id): return ["action": "deny", "id": id, "reason": NSNull()]
        case .admit(let code, let execOnly): return ["action": "admit", "code": code, "execOnly": execOnly]
        case .refuse(let code): return ["action": "refuse", "code": code]
        }
    }
}

final class BoardClient {
    let address: BoardAddress
    private var csrf: String?
    private let session: URLSession

    init(address: BoardAddress) {
        self.address = address
        let configuration = URLSessionConfiguration.ephemeral
        configuration.httpShouldSetCookies = false
        configuration.httpCookieAcceptPolicy = .never
        configuration.timeoutIntervalForRequest = 15
        session = URLSession(configuration: configuration)
    }

    func request(_ path: String, method: String = "GET") -> URLRequest? {
        guard let url = address.url(path) else { return nil }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue("nypi_board=\(address.token)", forHTTPHeaderField: "Cookie")
        return request
    }

    private func hello(_ done: @escaping (String?) -> Void) {
        guard let request = request("/api/hello") else { return done(nil) }
        session.dataTask(with: request) { data, _, _ in
            let body = data.flatMap { try? JSONSerialization.jsonObject(with: $0) } as? [String: Any]
            done(body?["csrf"] as? String)
        }.resume()
    }

    /// Send `action`; `done` gets whether the board did it and what it said, on the main queue.
    func send(_ action: BoardAction, retried: Bool = false, done: @escaping (Bool, String) -> Void) {
        let finish = { (ok: Bool, message: String) in DispatchQueue.main.async { done(ok, message) } }
        guard let csrf else {
            hello { value in
                guard let value else { return finish(false, "The board did not answer.") }
                self.csrf = value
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
        session.dataTask(with: request) { data, response, _ in
            let status = (response as? HTTPURLResponse)?.statusCode ?? 0
            // A board started again has a new CSRF value: asked once more.
            if status == 403 && !retried {
                self.csrf = nil
                self.send(action, retried: true, done: done)
                return
            }
            let result = data.flatMap { try? JSONSerialization.jsonObject(with: $0) } as? [String: Any]
            finish(result?["ok"] as? Bool ?? false, result?["message"] as? String ?? "The board answered \(status).")
        }.resume()
    }
}

/// The board's live stream, read as server-sent events. `event` gets each event's name and its
/// JSON on the main queue; `ended` is called once when the stream stops, for the caller to start
/// another.
final class LiveStream: NSObject, URLSessionDataDelegate {
    private var session: URLSession?
    private var buffer = Data()
    private let event: (String, [String: Any]) -> Void
    private let ended: () -> Void
    private var finished = false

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
        session = URLSession(configuration: configuration, delegate: self, delegateQueue: queue)
        guard var request = client.request("/api/live?chat=1") else {
            DispatchQueue.main.async(execute: ended)
            return
        }
        request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        session?.dataTask(with: request).resume()
    }

    func stop() {
        finished = true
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
            DispatchQueue.main.async { deliver(name, object) }
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        // A session keeps its delegate until it is invalidated.
        session.finishTasksAndInvalidate()
        guard !finished else { return }
        finished = true
        DispatchQueue.main.async(execute: ended)
    }
}
