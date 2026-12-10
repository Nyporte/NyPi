// NyPi.app's notifications (decision D103), from three sources: what waits on the user in the
// board's live stream (an approval, a machine or browser asking to join, a task that asks a
// question), Lucia's proactive replies in the conversation, and the desktop notices `nypi` hands
// the app in `run/app-notices/`. An approval's banner approves or denies, and a join request's
// admits or refuses, from the banner itself; clicking a banner opens the window at the item.
// The menu's count is the inbox's own (decision D146): every item of it, as the page's badge
// counts them. A decision Lucia asked for in the conversation is counted there and has no banner
// of its own, since the reply that asked it is one of her proactive replies and has one.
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

/// What the live stream said waits on the user: the items of the home screen's inbox, of every
/// kind, which is the one count the page's badges show too (decision D146).
struct Waiting {
    var total = 0
    var devicesLinked = 0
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
    /// When a snapshot of the stream now open first lacked a notified item. An item is forgotten
    /// (and its banner taken away) only once it has stayed out of the inbox for `goneAfter` on one
    /// live stream: a snapshot made while the hub was still reading its stores, or a reconnect,
    /// must not make every item that waits on the user be posted again.
    private var missingSince: [String: Date] = [:]
    static let goneAfter: TimeInterval = 10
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
        missingSince = [:]
    }

    /// The stream stopped (dropped, or the board moved): what it last lacked is not known to be
    /// gone, so nothing is forgotten until a stream says so again.
    func streamEnded() {
        missingSince = [:]
    }

    /// While a stream is open: forget the items that have stayed out of its inbox long enough.
    /// The board sends the home screen again when it changes, so a quiet stream still says it.
    func sweep() {
        let now = Date()
        let gone = Set(missingSince.filter { now.timeIntervalSince($0.value) >= Notifier.goneAfter }.keys)
        guard !gone.isEmpty else { return }
        // Answered elsewhere: its banner goes, and it is forgotten.
        center?.removeDeliveredNotifications(withIdentifiers: Array(gone))
        for key in gone { missingSince.removeValue(forKey: key) }
        let before = notified
        notified.subtract(gone)
        saveNotified(ifChangedFrom: before)
    }

    /// Keep `notified` across launches, written only when it changed: `now` runs on every home
    /// screen the stream sends, most of which change nothing here.
    private func saveNotified(ifChangedFrom before: Set<String>) {
        guard notified != before else { return }
        defaults.set(Array(notified), forKey: "notifiedInbox")
    }

    /// How many answers sent from a banner are still under way; the app does not leave while one is.
    private(set) var answering = 0

    // MARK: What the live stream says

    /// The home screen (`now` event): banners for new items that wait on the user; returns the
    /// counts for the menu.
    func now(_ now: [String: Any]) -> Waiting {
        var waiting = Waiting()
        waiting.devicesLinked = devicesLinked(now)
        var current = Set<String>()
        let before = notified
        let looking = userIsLooking()
        for entry in inboxEntries(now) {
            waiting.total += 1
            let key = entry.key
            switch entry.need {
            case .approval(let id, let tool, let summary, let reason, let task):
                current.insert(key)
                if notified.insert(key).inserted && !looking {
                    postApproval(id: id, tool: tool, summary: summary, reason: reason, task: task, key: key)
                }
            case .join(_, let code, let name, let asker, let from):
                current.insert(key)
                if notified.insert(key).inserted && !looking { postJoin(code: code, name: name, asker: asker, from: from, key: key) }
            case .blocked(let task, let goal, let question):
                current.insert(key)
                if notified.insert(key).inserted && !looking {
                    post(key: key, title: "A task asks you something", body: question.isEmpty ? goal : question,
                         info: ["path": "/task/\(pathPart(task))"])
                }
            case .decision, .other:
                // Counted, with no banner of its own: a decision's is the banner of the reply
                // that asked it (`turns`), and an alert or a stuck task has none.
                continue
            }
        }
        // Out of this snapshot: perhaps answered, perhaps not yet read again (`sweep` decides).
        let now = Date()
        for key in notified.subtracting(current) where missingSince[key] == nil { missingSince[key] = now }
        for key in current { missingSince.removeValue(forKey: key) }
        saveNotified(ifChangedFrom: before)
        sweep()
        return waiting
    }

    /// The whole conversation (`chat` event): a banner for each new reply Lucia gave on her own (a
    /// stimulus from the Principal: a settled task's report, a reminder, an alert).
    func chat(_ view: [String: Any]) {
        turns(chatTurns(view))
    }

    /// Turns added or changed since (`chatTurns` event, decision D127): the same, by turn id, so a
    /// turn that changed is not news again.
    func changed(_ event: [String: Any]) {
        turns(changedTurns(event))
    }

    private func turns(_ turns: [ChatTurnEntry]) {
        guard var seen = seenTurns else {
            seenTurns = Set(turns.map(\.id))
            return
        }
        let looking = userIsLooking()
        for turn in turns {
            guard seen.insert(turn.id).inserted else { continue }
            let reply = turn.reply.trimmingCharacters(in: .whitespacesAndNewlines)
            if looking || !turn.proactive || turn.skipped || reply.isEmpty { continue }
            post(key: "turn:\(turn.id)", title: "Lucia", body: reply, info: ["path": "/?turn=\(queryPart(turn.id))"])
        }
        seenTurns = seen
    }

    private func postApproval(id: String, tool: String, summary: String, reason: String, task: String?, key: String) {
        var info: [String: Any] = ["kind": "approval", "id": id, "path": "/?approval=\(queryPart(id))"]
        if let task { info["task"] = task }
        post(key: key, title: "Approve \(tool.isEmpty ? "A tool" : tool)?",
             body: [summary, reason].filter { !$0.isEmpty }.joined(separator: "\n"), info: info, category: Category.approval)
    }

    private func postJoin(code: String, name: String, asker: String, from: String, key: String) {
        let who = asker == "browser" ? "A browser" : (name.isEmpty ? "A machine" : name)
        let shown = code.count == 6 ? "\(code.prefix(3)) \(code.suffix(3))" : code
        let body = "Code \(shown)" + (from.isEmpty ? "" : " — from \(from)") + ". Admit it only if its screen shows this code."
        post(key: key, title: "\(who) asks to join", body: body,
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
        // Asked on the main thread, never waited for from this one: it may be what the main thread
        // waits on.
        DispatchQueue.main.async {
            completionHandler(handed || !self.userIsLooking() ? [.banner, .list, .sound] : [.list])
        }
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
            self.answering += 1
            self.send(action) { ok, message in
                self.answering -= 1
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
