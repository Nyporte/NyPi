// NyPi.app's notifications (decision D103), from three sources: what waits on the user in the
// board's live stream (an approval, a machine or browser asking to join, a task that asks a
// question), Lucia's proactive replies in the conversation, and the desktop notices `nypi` hands
// the app in `run/app-notices/`. An approval's banner approves or denies, and a join request's
// admits or refuses, from the banner itself; clicking a banner opens the window at the item.
import AppKit
import UserNotifications

enum Category {
    static let approval = "NYPI_APPROVAL"
    static let join = "NYPI_JOIN_REQUEST"
}

enum ActionID {
    static let approve = "APPROVE"
    static let deny = "DENY"
    static let admitPersonal = "ADMIT_PERSONAL"
    static let admitExec = "ADMIT_EXEC"
    static let refuse = "REFUSE"
}

/// What the live stream said waits on the user, and what Lucia said on her own.
struct Waiting {
    var approvals = 0
    var joins = 0
    var blocked = 0
    var devicesLinked = 0
    var total: Int { approvals + joins + blocked }
}

final class Notifier: NSObject, UNUserNotificationCenterDelegate {
    /// Whether the user sees the app now: it is in front with its window open. Banners for what
    /// the window already shows are then left out.
    var userIsLooking: () -> Bool = { false }
    /// Open the window at a path of the board (`/?approval=<id>`, `/?join=<code>`, `/task/<id>`,
    /// `/?turn=<id>`, `/`).
    var open: (String) -> Void = { _ in }
    /// Send a notification's answer to the board.
    var send: (BoardAction, @escaping (Bool, String) -> Void) -> Void = { _, done in done(false, "No board.") }

    private let center: UNUserNotificationCenter?
    private let defaults = UserDefaults.standard
    /// The keys of inbox items already notified, kept across launches so a restart says nothing twice.
    private var notified: Set<String>
    /// The conversation's turns seen since the stream started; None until the first look.
    private var seenTurns: Set<String>?

    override init() {
        // Notifications need a bundle; a bare executable (a build check) runs without them.
        center = Bundle.main.bundleIdentifier == nil ? nil : UNUserNotificationCenter.current()
        notified = Set(UserDefaults.standard.stringArray(forKey: "notifiedInbox") ?? [])
        super.init()
    }

    func start() {
        guard let center else { return }
        center.delegate = self
        let approval = UNNotificationCategory(
            identifier: Category.approval,
            actions: [
                UNNotificationAction(identifier: ActionID.approve, title: "Approve", options: []),
                UNNotificationAction(identifier: ActionID.deny, title: "Deny", options: [.destructive]),
            ],
            intentIdentifiers: [], options: [])
        let join = UNNotificationCategory(
            identifier: Category.join,
            actions: [
                UNNotificationAction(identifier: ActionID.admitPersonal, title: "Admit (Personal)", options: []),
                UNNotificationAction(identifier: ActionID.admitExec, title: "Admit (Exec-Only)", options: []),
                UNNotificationAction(identifier: ActionID.refuse, title: "Refuse", options: [.destructive]),
            ],
            intentIdentifiers: [], options: [])
        center.setNotificationCategories([approval, join])
        center.requestAuthorization(options: [.alert, .sound, .badge]) { _, _ in }
    }

    /// A new stream: its first look at the conversation is a baseline, not news.
    func streamStarted() {
        seenTurns = nil
    }

    // MARK: What the live stream says

    /// The home screen (`now` event): banners for new items that wait on the user; returns the
    /// counts for the menu.
    func now(_ now: [String: Any]) -> Waiting {
        var waiting = Waiting()
        let devices = now["devices"] as? [[String: Any]] ?? []
        waiting.devicesLinked = devices.filter { $0["connected"] as? Bool ?? false }.count
        var current = Set<String>()
        let looking = userIsLooking()
        for item in now["inbox"] as? [[String: Any]] ?? [] {
            guard let kind = item["kind"] as? String else { continue }
            switch kind {
            case "approval":
                waiting.approvals += 1
                guard let id = item["id"] as? String else { continue }
                let key = "approval:\(id)"
                current.insert(key)
                if notified.insert(key).inserted && !looking { postApproval(item, id: id, key: key) }
            case "join":
                waiting.joins += 1
                guard let id = item["id"] as? String, let code = item["code"] as? String else { continue }
                let key = "join:\(id)"
                current.insert(key)
                if notified.insert(key).inserted && !looking { postJoin(item, code: code, key: key) }
            case "blocked":
                waiting.blocked += 1
                let task = item["task"] as? [String: Any] ?? [:]
                guard let id = task["id"] as? String else { continue }
                let key = "blocked:\(id)"
                current.insert(key)
                if notified.insert(key).inserted && !looking {
                    post(key: key, title: "A task asks you something",
                         body: item["question"] as? String ?? task["goal"] as? String ?? "",
                         info: ["path": "/task/\(pathPart(id))"])
                }
            default:
                continue
            }
        }
        // Answered elsewhere: its banner goes, and it is forgotten.
        let gone = notified.subtracting(current)
        if !gone.isEmpty {
            center?.removeDeliveredNotifications(withIdentifiers: Array(gone))
        }
        notified = current
        defaults.set(Array(notified), forKey: "notifiedInbox")
        return waiting
    }

    /// The conversation (`chat` event): a banner for each new reply Lucia gave on her own (a
    /// stimulus from the Principal: a settled task's report, a reminder, an alert).
    func chat(_ view: [String: Any]) {
        let turns = view["turns"] as? [[String: Any]] ?? []
        let ids = turns.compactMap { $0["turnId"] as? String }
        guard var seen = seenTurns else {
            seenTurns = Set(ids)
            return
        }
        let looking = userIsLooking()
        for turn in turns {
            guard let id = turn["turnId"] as? String, seen.insert(id).inserted else { continue }
            let reply = (turn["replyText"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let proactive = (turn["origin"] as? String) == "principalStimulus"
            if looking || !proactive || (turn["skipped"] as? Bool ?? false) || reply.isEmpty { continue }
            post(key: "turn:\(id)", title: "Lucia", body: reply, info: ["path": "/?turn=\(queryPart(id))"])
        }
        seenTurns = seen
    }

    private func postApproval(_ item: [String: Any], id: String, key: String) {
        let tool = item["tool"] as? String ?? "A tool"
        let summary = item["summary"] as? String ?? ""
        let task = (item["task"] as? [String: Any])?["id"] as? String
        var info: [String: Any] = ["kind": "approval", "id": id, "path": "/?approval=\(queryPart(id))"]
        if let task { info["task"] = task }
        let reason = item["reason"] as? String ?? ""
        post(key: key, title: "Approve \(tool)?", body: [summary, reason].filter { !$0.isEmpty }.joined(separator: "\n"),
             info: info, category: Category.approval)
    }

    private func postJoin(_ item: [String: Any], code: String, key: String) {
        let name = item["name"] as? String ?? "A machine"
        let asker = (item["asker"] as? String) == "browser" ? "A browser" : name
        let from = item["from"] as? String ?? ""
        let shown = code.count == 6 ? "\(code.prefix(3)) \(code.suffix(3))" : code
        let body = "Code \(shown)" + (from.isEmpty ? "" : " — from \(from)") + ". Admit it only if its screen shows this code."
        post(key: key, title: "\(asker) asks to join", body: body,
             info: ["kind": "join", "code": code, "path": "/?join=\(queryPart(code))"], category: Category.join)
    }

    // MARK: Notices `nypi` handed over

    /// Show and remove the notices in `run/app-notices/`; ones older than a day are only removed.
    func drain(_ folder: URL) {
        let files = (try? FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)) ?? []
        for file in files.filter({ $0.pathExtension == "json" }).sorted(by: { $0.lastPathComponent < $1.lastPathComponent }) {
            defer { try? FileManager.default.removeItem(at: file) }
            guard let data = try? Data(contentsOf: file),
                  let notice = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
                  let text = notice["text"] as? String else { continue }
            if let at = notice["at"] as? String, let when = parseDate(at), Date().timeIntervalSince(when) > 86_400 {
                continue
            }
            post(key: "notice:\(file.deletingPathExtension().lastPathComponent)",
                 title: notice["title"] as? String ?? "NyPi", body: text, info: ["path": "/", "handed": true])
        }
    }

    func post(key: String, title: String, body: String, info: [String: Any], category: String? = nil) {
        guard let center else { return }
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = String(body.prefix(600))
        content.sound = .default
        content.userInfo = info
        if let category { content.categoryIdentifier = category }
        center.add(UNNotificationRequest(identifier: key, content: content, trigger: nil))
    }

    // MARK: UNUserNotificationCenterDelegate

    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification,
                                withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        // In front: what the window shows needs no banner; a notice `nypi` handed over still shows.
        let handed = notification.request.content.userInfo["handed"] as? Bool ?? false
        let looking = Thread.isMainThread ? userIsLooking() : DispatchQueue.main.sync { self.userIsLooking() }
        completionHandler(handed || !looking ? [.banner, .list, .sound] : [.list])
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
                                withCompletionHandler completionHandler: @escaping () -> Void) {
        let info = response.notification.request.content.userInfo
        let id = info["id"] as? String ?? ""
        let code = info["code"] as? String ?? ""
        let action: BoardAction?
        switch response.actionIdentifier {
        case ActionID.approve: action = .approve(id: id)
        case ActionID.deny: action = .deny(id: id)
        case ActionID.admitPersonal: action = .admit(code: code, execOnly: false)
        case ActionID.admitExec: action = .admit(code: code, execOnly: true)
        case ActionID.refuse: action = .refuse(code: code)
        default: action = nil
        }
        DispatchQueue.main.async {
            guard let action else {
                if response.actionIdentifier == UNNotificationDefaultActionIdentifier {
                    self.open(info["path"] as? String ?? "/")
                }
                completionHandler()
                return
            }
            self.send(action) { ok, message in
                // Said only when it did not work: the banner going is the answer otherwise.
                if !ok {
                    self.post(key: "answer:\(UUID().uuidString)", title: "That answer did not go through",
                              body: message, info: ["path": info["path"] as? String ?? "/", "handed": true])
                }
                completionHandler()
            }
        }
    }
}

/// A value for a query string.
func queryPart(_ value: String) -> String {
    var allowed = CharacterSet.alphanumerics
    allowed.insert(charactersIn: "-._~")
    return value.addingPercentEncoding(withAllowedCharacters: allowed) ?? value
}

/// One step of a path.
func pathPart(_ value: String) -> String { queryPart(value) }

func parseDate(_ text: String) -> Date? {
    let formatter = ISO8601DateFormatter()
    formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
    if let date = formatter.date(from: text) { return date }
    formatter.formatOptions = [.withInternetDateTime]
    // chrono writes up to nine digits of a second, which the formatter does not read: cut them.
    if let dot = text.firstIndex(of: "."), let zone = text[dot...].firstIndex(where: { $0 == "+" || $0 == "-" || $0 == "Z" }) {
        return formatter.date(from: String(text[..<dot]) + String(text[zone...]))
    }
    return formatter.date(from: text)
}
