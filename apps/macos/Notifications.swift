// NyPi.app's notifications (decision D103), from three sources: what waits on the user in the
// board's live stream (an approval, a machine or browser asking to join, a task that asks a
// question), Lucia's proactive replies in the conversation, and the desktop notices `nypi` hands
// the app in `run/app-notices/` (read in Home.swift). An approval's banner approves or denies, and
// a join request's admits or refuses, from the banner itself, with the page's words for each
// answer (Words.swift); clicking a banner opens the window at the item.
// The menu's count is the inbox's own (decision D146): every item of it, as the page's badge
// counts them. A decision Lucia asked for in the conversation is counted there and has no banner
// of its own, since the reply that asked it is one of her proactive replies and has one: that
// reply's banner carries 去拍板, which opens the window at the turn, as a click on it does.
// When macOS shows no banners from the app, the menu bar says so once (`Banners`), until the
// user dismisses it or turns them on.
import AppKit
import UserNotifications

enum Category {
    static let approval = "NYPI_APPROVAL"
    static let join = "NYPI_JOIN_REQUEST"
    /// A browser asks to join: it is let in or refused, as the page's card offers.
    static let joinBrowser = "NYPI_JOIN_BROWSER"
    /// Lucia asks the user to decide (`ChatTurnEntry.decision`): 去拍板 opens the turn.
    static let decision = "NYPI_DECISION"
}

enum ActionID {
    static let approve = "APPROVE"
    static let deny = "DENY"
    static let admitPersonal = "ADMIT_PERSONAL"
    static let admitExec = "ADMIT_EXEC"
    static let refuse = "REFUSE"
    static let decide = "DECIDE"
}

/// Whether macOS shows the app's banners, and whether the menu bar still owes the user its one
/// word about it.
enum Banners: Equatable {
    case shown
    /// Off in System Settings; `hint` until the user dismissed the menu bar's word about it.
    case off(hint: Bool)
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
    var send: (BoardAction, @escaping (Bool, String) -> Void) -> Void = { _, done in done(false, Words.noBoard) }

    private let center: UNUserNotificationCenter?
    /// The system returns submission results on the main queue used by the stream and app timer.
    typealias Submit = (UNNotificationRequest, @escaping (Bool) -> Void) -> Void
    private let submit: Submit
    private let defaults: UserDefaults
    private var submittingInbox = Set<String>()
    /// The keys of inbox items already notified, kept across launches so a restart says nothing twice.
    private var notified: Set<String>
    /// A tick may scan the same file while macOS still owns its submission callback.
    private var submittedNotices: Set<URL> = []
    /// When a snapshot of the stream now open first lacked a notified item. An item is forgotten
    /// (and its banner taken away) only once it has stayed out of the inbox for `goneAfter` on one
    /// live stream: a snapshot made while the hub was still reading its stores, or a reconnect,
    /// must not make every item that waits on the user be posted again.
    private var missingSince: [String: Date] = [:]
    static let goneAfter: TimeInterval = 10
    /// A bounded receipt list survives sleep, hub restarts and relaunches. Absence means first launch.
    private var receipts: TurnReceipts
    private(set) var bannersDisabled = false
    /// Asks macOS whether it shows the app's banners; the answer (true: it does not) may come on
    /// any queue.
    typealias Permission = (@escaping (Bool) -> Void) -> Void
    private let permission: Permission
    /// Called on the main queue when `banners` changes.
    var bannersChanged: () -> Void = {}
    /// Called on the main queue when `nextSweep` may have moved without a call from the app (a
    /// banner's submission settled).
    var sweepMoved: () -> Void = {}
    private static let hintDismissed = "bannersHintDismissed"

    var banners: Banners {
        bannersDisabled ? .off(hint: !defaults.bool(forKey: Notifier.hintDismissed)) : .shown
    }

    /// Ask again whether macOS shows the app's banners (as the app comes to the front, the Mac
    /// wakes, or the menu opens: System Settings may have changed it meanwhile).
    func refreshPermission() {
        permission { [weak self] disabled in
            DispatchQueue.main.async { self?.settle(bannersDisabled: disabled) }
        }
    }

    private func settle(bannersDisabled disabled: Bool) {
        let before = banners
        bannersDisabled = disabled
        // Turned on again: if they are turned off some later day, that is news once more.
        if !disabled, defaults.object(forKey: Notifier.hintDismissed) != nil {
            defaults.removeObject(forKey: Notifier.hintDismissed)
        }
        if banners != before { bannersChanged() }
    }

    /// The user read the menu bar's word that banners are off: it is not said again while they stay off.
    func dismissBannersHint() {
        guard banners == .off(hint: true) else { return }
        defaults.set(true, forKey: Notifier.hintDismissed)
        bannersChanged()
    }

    init(defaults: UserDefaults = .standard, submit: Submit? = nil, permission: Permission? = nil) {
        // A bare executable can read the stream and exercise handoffs without a notification center.
        let center = Bundle.main.bundleIdentifier == nil ? nil : UNUserNotificationCenter.current()
        self.center = center
        self.defaults = defaults
        self.submit = submit ?? { request, done in
            guard let center else { done(false); return }
            center.add(request) { error in DispatchQueue.main.async { done(error == nil) } }
        }
        self.permission = permission ?? { answer in
            center?.getNotificationSettings { settings in
                answer(settings.authorizationStatus == .denied || settings.alertSetting == .disabled
                    || (settings.authorizationStatus == .authorized && settings.alertStyle == .none))
            }
        }
        notified = Set(defaults.stringArray(forKey: "notifiedInbox") ?? [])
        receipts = TurnReceipts(saved: defaults.dictionary(forKey: "recentNotificationTurns"))
        super.init()
    }

    func start() {
        guard let center else { return }
        center.delegate = self
        center.setNotificationCategories(Notifier.categories())
        center.requestAuthorization(options: [.alert, .sound, .badge]) { [weak self] _, _ in self?.refreshPermission() }
    }

    /// The banners' buttons, by category.
    static func categories() -> Set<UNNotificationCategory> {
        let approval = UNNotificationCategory(
            identifier: Category.approval,
            actions: [
                UNNotificationAction(identifier: ActionID.approve, title: Words.approve, options: []),
                UNNotificationAction(identifier: ActionID.deny, title: Words.deny, options: [.destructive]),
            ],
            intentIdentifiers: [], options: [])
        let join = UNNotificationCategory(
            identifier: Category.join,
            actions: [
                UNNotificationAction(identifier: ActionID.admitPersonal, title: Words.admitPersonal, options: []),
                UNNotificationAction(identifier: ActionID.admitExec, title: Words.admitExecOnly, options: []),
                UNNotificationAction(identifier: ActionID.refuse, title: Words.refuse, options: [.destructive]),
            ],
            intentIdentifiers: [], options: [])
        let joinBrowser = UNNotificationCategory(
            identifier: Category.joinBrowser,
            actions: [
                UNNotificationAction(identifier: ActionID.admitPersonal, title: Words.admitBrowser, options: []),
                UNNotificationAction(identifier: ActionID.refuse, title: Words.refuse, options: [.destructive]),
            ],
            intentIdentifiers: [], options: [])
        // Deciding needs the page (its choices, or the user's own words), so the button brings
        // the app forward instead of answering from the banner.
        let decision = UNNotificationCategory(
            identifier: Category.decision,
            actions: [UNNotificationAction(identifier: ActionID.decide, title: Words.decide, options: [.foreground])],
            intentIdentifiers: [], options: [])
        return [approval, join, joinBrowser, decision]
    }

    /// A new stream starts its own grace period for vanished inbox items.
    func streamStarted() {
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
        // Keep a missing item's timestamp until its outstanding submission has settled.
        let gone = Set(missingSince.filter { now.timeIntervalSince($0.value) >= Notifier.goneAfter }.keys).subtracting(submittingInbox)
        guard !gone.isEmpty else { return }
        // Answered elsewhere: its banner goes, and it is forgotten.
        center?.removeDeliveredNotifications(withIdentifiers: Array(gone))
        for key in gone { missingSince.removeValue(forKey: key) }
        let before = notified
        notified.subtract(gone)
        saveNotified(ifChangedFrom: before)
    }

    /// When `sweep` next has something to forget, for the app's one timer; nil while nothing
    /// is missing. An item whose submission is under way is left to that submission's answer.
    var nextSweep: Date? {
        missingSince.filter { !submittingInbox.contains($0.key) }.values.min()?.addingTimeInterval(Notifier.goneAfter)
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
                offerInbox(key, looking: looking) { done in
                    postApproval(id: id, tool: tool, summary: summary, reason: reason, task: task, key: key, submitted: done)
                }
            case .join(_, let code, let name, let asker, let from):
                current.insert(key)
                offerInbox(key, looking: looking) { done in
                    postJoin(code: code, name: name, asker: asker, from: from, key: key, submitted: done)
                }
            case .decision, .other:
                // Counted, with no banner of its own: a decision's is the banner of the reply
                // that asked it (`turns`), and an alert has none.
                continue
            }
        }
        // Out of this snapshot: perhaps answered, perhaps not yet read again (`sweep` decides).
        let now = Date()
        for key in notified.union(submittingInbox).subtracting(current) where missingSince[key] == nil { missingSince[key] = now }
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
        let before = receipts
        let fresh = receipts.observe(turns)
        if receipts != before { defaults.set(receipts.saved, forKey: "recentNotificationTurns") }
        guard !userIsLooking() else { return }
        for turn in fresh {
            post(key: "turn:\(turn.id)", title: Words.lucia, body: turn.reply, info: ["path": "/?turn=\(queryPart(turn.id))"],
                 category: turn.decision ? Category.decision : nil)
        }
    }

    /// An inbox item already visible in the window needs no banner. In the background only a
    /// successful submission survives relaunch; a later snapshot can offer a refused item again.
    private func offerInbox(_ key: String, looking: Bool, post: (@escaping (Bool) -> Void) -> Void) {
        guard !notified.contains(key) else { return }
        if looking {
            notified.insert(key)
            return
        }
        guard submittingInbox.insert(key).inserted else { return }
        post { [weak self] accepted in
            guard let self else { return }
            self.submittingInbox.remove(key)
            if accepted {
                let before = self.notified
                self.notified.insert(key)
                self.saveNotified(ifChangedFrom: before)
            }
            self.sweep()
            self.sweepMoved()
        }
    }

    private func postApproval(id: String, tool: String, summary: String, reason: String, task: String?, key: String,
                              submitted: @escaping (Bool) -> Void) {
        var info: [String: Any] = ["kind": "approval", "id": id, "path": "/?approval=\(queryPart(id))"]
        if let task { info["task"] = task }
        post(key: key, title: Words.approveTitle(tool),
             body: [summary, reason].filter { !$0.isEmpty }.joined(separator: "\n"), info: info, category: Category.approval, submitted: submitted)
    }

    private func postJoin(code: String, name: String, asker: String, from: String, key: String,
                          submitted: @escaping (Bool) -> Void) {
        let browser = asker == "browser"
        post(key: key, title: Words.joinTitle(browser: browser, name: name), body: Words.joinBody(code: code, from: from),
             info: ["kind": "join", "code": code, "path": "/?join=\(queryPart(code))"],
             category: browser ? Category.joinBrowser : Category.join, submitted: submitted)
    }

    // MARK: Notices `nypi` handed over

    /// Submit each pending request once and pass the operating system's answer back to its sender.
    func show(_ notices: [HandedNotice], finish: @escaping (HandedNotice, Bool) -> Void) {
        submittedNotices.formIntersection(notices.map(\.file))
        for notice in notices where submittedNotices.insert(notice.file).inserted {
            if let at = notice.at, let when = parseDate(at), Date().timeIntervalSince(when) > 86_400 {
                finish(notice, false)
                continue
            }
            post(key: "notice:\(notice.name)", title: notice.title ?? "NyPi", body: notice.text,
                 info: ["path": "/", "handed": true]) { accepted in finish(notice, accepted) }
        }
    }

    func post(key: String, title: String, body: String, info: [String: Any], category: String? = nil,
              submitted: ((Bool) -> Void)? = nil) {
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = String(body.prefix(600))
        content.sound = .default
        content.userInfo = info
        if let category { content.categoryIdentifier = category }
        submit(UNNotificationRequest(identifier: key, content: content, trigger: nil), submitted ?? { _ in })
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
        let identifier = response.actionIdentifier
        DispatchQueue.main.async { self.respond(identifier, info: info, done: completionHandler) }
    }

    /// What a banner's click or button does, on the main queue: an answer is sent to the board;
    /// a click, or 去拍板, opens the window at the banner's item. `done` once it is over.
    func respond(_ identifier: String, info: [AnyHashable: Any], done: @escaping () -> Void) {
        let id = info["id"] as? String ?? ""
        let code = info["code"] as? String ?? ""
        let action: BoardAction?
        switch identifier {
        case ActionID.approve: action = .approve(id: id)
        case ActionID.deny: action = .deny(id: id)
        case ActionID.admitPersonal: action = .admit(code: code, execOnly: false)
        case ActionID.admitExec: action = .admit(code: code, execOnly: true)
        case ActionID.refuse: action = .refuse(code: code)
        default: action = nil
        }
        guard let action else {
            if identifier == UNNotificationDefaultActionIdentifier || identifier == ActionID.decide {
                open(info["path"] as? String ?? "/")
            }
            return done()
        }
        answering += 1
        send(action) { ok, message in
            self.answering -= 1
            // Said only when it did not work: the banner going is the answer otherwise.
            if !ok {
                self.post(key: "answer:\(UUID().uuidString)", title: Words.answerFailed,
                          body: message, info: ["path": info["path"] as? String ?? "/", "handed": true])
            }
            done()
        }
    }
}

/// A value for a query string.
func queryPart(_ value: String) -> String {
    var allowed = CharacterSet.alphanumerics
    allowed.insert(charactersIn: "-._~")
    return value.addingPercentEncoding(withAllowedCharacters: allowed) ?? value
}
