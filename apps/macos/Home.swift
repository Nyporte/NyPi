// What NyPi.app reads from, and writes to, the NyPi home (decision D103): what this Mac is
// (`instance.json`), where the local board serves (`run/board.json`, `run/board.token`; the hub
// serves the board in its own process, so the file names the hub's pid, decision D127), whether
// the supervisor is doing its rounds (`run/supervisor.json`), whether an update is under way
// (`run/update-pending.json`), the app's own `run/app.json`, which tells `nypi` that the app runs
// and shows desktop notices, and the notices `nypi` hands it (`run/app-notices/`). The home's own
// files are read here and nowhere else in the app, as the board's JSON is in BoardWire.swift
// (scripts/check-macos-contract.sh holds both). Nothing here is a secret the app sends anywhere but
// to the board on 127.0.0.1.
//
// The app does not poll these files. `FolderWatch` hears the home, `run/`, and `run/app-notices/`
// change (every writer here renames a whole file into place, which changes its folder), and
// `ProcessExit` hears the hub or supervisor the records name end; the app looks again only then.
import Foundation

/// What this Mac is to NyPi.
enum MachineMode: Equatable {
    case unconfigured
    case hub(name: String, stopped: Bool)
    case node(name: String, trust: String, stopped: Bool)

    var stopped: Bool {
        switch self {
        case .unconfigured: return false
        case .hub(_, let stopped), .node(_, _, let stopped): return stopped
        }
    }

    /// `hub` or `node`, as `nypi` names the commands.
    var command: String? {
        switch self {
        case .unconfigured: return nil
        case .hub: return "hub"
        case .node: return "node"
        }
    }
}

/// The board this Mac serves, as `run/board.json` says.
struct BoardAddress: Equatable {
    let port: Int
    let token: String

    var base: String { "http://127.0.0.1:\(port)" }

    /// `path` (starting with `/`) with the token, which the board takes once, sets as its
    /// HttpOnly cookie, and drops from the address by a redirect. The token joins the query, before
    /// any `#fragment`, which is never sent to the board.
    func link(_ path: String) -> URL? {
        guard var parts = URLComponents(string: "\(base)\(path)") else { return nil }
        let token = self.token.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? ""
        let query = parts.percentEncodedQuery ?? ""
        parts.percentEncodedQuery = "\(query)\(query.isEmpty ? "" : "&")token=\(token)"
        return parts.url
    }

    func url(_ path: String) -> URL? { URL(string: "\(base)\(path)") }
}

struct NyPiHome {
    let root: URL

    static func defaultRoot(_ environment: [String: String]) -> URL {
        if let home = environment["NYPI_HOME"], !home.isEmpty {
            return URL(fileURLWithPath: (home as NSString).expandingTildeInPath)
        }
        return FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".nypi")
    }

    var run: URL { root.appendingPathComponent("run") }
    var appStatus: URL { run.appendingPathComponent("app.json") }
    var appNotices: URL { run.appendingPathComponent("app-notices") }

    /// Whether `root` is the home `nypi` finds on its own; else its children are told.
    var isDefault: Bool {
        root.standardizedFileURL == FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent(".nypi").standardizedFileURL
    }

    private func json(_ url: URL) -> [String: Any]? {
        guard let data = try? Data(contentsOf: url) else { return nil }
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    }

    var mode: MachineMode {
        guard let instance = json(root.appendingPathComponent("instance.json")) else { return .unconfigured }
        let name = instance["name"] as? String ?? ""
        let stopped = instance["down"] as? Bool ?? false
        if (instance["mode"] as? String) == "hub" {
            return .hub(name: name, stopped: stopped)
        }
        return .node(name: name, trust: instance["trust"] as? String ?? "", stopped: stopped)
    }

    /// The board that serves now: its file names a live process (the hub that serves it) and its
    /// token is there. A hub started again may serve on another port or with another token: the
    /// file is read again each time, and a 401 makes the app read it again at once.
    var board: BoardAddress? { serving().address }

    /// The board's address, and the live process that serves it, whose exit the app follows.
    private func serving() -> (address: BoardAddress?, process: pid_t?) {
        guard let serving = json(run.appendingPathComponent("board.json")),
              let process = liveProcessID(serving) else { return (nil, nil) }
        guard let port = serving["port"] as? Int,
              let token = try? String(contentsOf: run.appendingPathComponent("board.token"), encoding: .utf8)
        else { return (nil, process) }
        let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
        return (trimmed.isEmpty ? nil : BoardAddress(port: port, token: trimmed), process)
    }

    /// Everything the app shows of the home, read once for one look.
    func look() -> HomeLook {
        let (board, boardProcess) = serving()
        let (staleAt, supervisorProcess) = heartbeat()
        return HomeLook(mode: mode, board: board, boardProcess: boardProcess, updatePending: updatePending,
                        supervisorStaleAt: staleAt, supervisorProcess: supervisorProcess)
    }

    /// Whether an update was put in place and the supervisor has not yet kept it or put the old
    /// binary back (`run/update-pending.json`, decision D98). The supervisor writes the file again
    /// each time it starts on the new binary and removes it within about two minutes (kept after
    /// 30 seconds up, put back after 90 seconds down); a file not written for ten minutes has no
    /// supervisor working on it, and is not waited on.
    var updatePending: Bool {
        let file = run.appendingPathComponent("update-pending.json")
        guard let written = (try? FileManager.default.attributesOfItem(atPath: file.path))?[.modificationDate] as? Date
        else { return false }
        return Date().timeIntervalSince(written) < NyPiHome.updatePendingStale
    }

    static let updatePendingStale: TimeInterval = 600

    /// Whether a supervisor is doing its rounds: its heartbeat names a live process and its last
    /// round (`lastRound`) was within three minutes, the test the supervisor's own `alive` makes
    /// (decision D126). The file's time is not the round's: a copy or a restore changes it.
    var supervisorAlive: Bool { heartbeat().staleAt.map { Date() < $0 } ?? false }

    /// When the supervisor's last round goes stale, and its live process. A supervisor that hangs
    /// writes nothing more, so no folder event says so: the app sets a timer for `staleAt`.
    private func heartbeat() -> (staleAt: Date?, process: pid_t?) {
        guard let beat = json(run.appendingPathComponent("supervisor.json")),
              let process = liveProcessID(beat) else { return (nil, nil) }
        guard let stamp = beat["lastRound"] as? String, let round = NyPiHome.instant(stamp) else { return (nil, process) }
        return (round.addingTimeInterval(NyPiHome.supervisorStale), process)
    }

    static let supervisorStale: TimeInterval = 180

    /// An RFC 3339 time as the records write it: to the second (`2026-12-01T09:30:00Z`), or, in a
    /// file written before decision D126, with up to nine digits of fraction and an offset.
    static func instant(_ stamp: String) -> Date? {
        let plain = ISO8601DateFormatter()
        if let date = plain.date(from: stamp) { return date }
        // Drop the fraction, which the formatter reads only to the millisecond.
        guard let dot = stamp.firstIndex(of: ".") else { return nil }
        let rest = stamp[stamp.index(after: dot)...].drop(while: { $0.isNumber })
        return plain.date(from: String(stamp[..<dot]) + rest)
    }

    /// Write `run/app.json` (owner-only): the app runs, with this pid.
    func writeAppStatus(version: String) {
        guard let identity = processIdentity(getpid()) else { return }
        let status: [String: Any] = [
            "processStart": identity.start,
            "pid": Int(ProcessInfo.processInfo.processIdentifier),
            "started": ISO8601DateFormatter().string(from: Date()),
            "version": version,
        ]
        guard let data = try? JSONSerialization.data(withJSONObject: status, options: [.sortedKeys]) else { return }
        try? FileManager.default.createDirectory(at: run, withIntermediateDirectories: true,
                                                 attributes: [.posixPermissions: 0o700])
        NyPiHome.writeWhole(data, to: appStatus)
    }

    /// Write `file` whole, owner-only: a new draft of its own beside it, never one that was there or
    /// a link, renamed into place once it is on disk. `replaceItemAt` would keep the old file's
    /// mode. On failure the draft is removed and `file` is as it was.
    @discardableResult
    static func writeWhole(_ data: Data, to file: URL) -> Bool {
        let draft = file.deletingLastPathComponent()
            .appendingPathComponent(".\(file.lastPathComponent).\(UUID().uuidString).tmp").path
        let descriptor = open(draft, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard descriptor >= 0 else { return false }
        let written = writeAll(data, to: descriptor) && fsync(descriptor) == 0
        close(descriptor)
        if written, Darwin.rename(draft, file.path) == 0 { return true }
        unlink(draft)
        return false
    }

    /// All of `data`, however many writes it takes.
    private static func writeAll(_ data: Data, to descriptor: Int32) -> Bool {
        data.withUnsafeBytes { bytes in
            var sent = 0
            while sent < bytes.count {
                let count = Darwin.write(descriptor, bytes.baseAddress! + sent, bytes.count - sent)
                if count > 0 {
                    sent += count
                } else if count == 0 || errno != EINTR {
                    return false
                }
            }
            return true
        }
    }

    /// Opening a request leaves it pending until Notification Center answers. A crashed sender's
    /// requests and receipts expire after the same day as its banners.
    func pendingNotices() -> [HandedNotice] {
        let manager = FileManager.default
        let files = (try? manager.contentsOfDirectory(at: appNotices, includingPropertiesForKeys: [.contentModificationDateKey])) ?? []
        var notices: [HandedNotice] = []
        for file in files.sorted(by: { $0.lastPathComponent < $1.lastPathComponent }) {
            guard ["request", "accepted", "json"].contains(file.pathExtension) else { continue }
            if let modified = try? file.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate,
               Date().timeIntervalSince(modified) > 86_400 {
                try? manager.removeItem(at: file)
                continue
            }
            guard file.pathExtension != "accepted", let notice = json(file), let text = notice["text"] as? String else { continue }
            notices.append(HandedNotice(file: file, title: notice["title"] as? String, text: text, at: notice["at"] as? String))
        }
        return notices
    }

    /// Rename after system acceptance so a hub reclaiming the request on timeout wins or sees
    /// the receipt. Older hubs only understand deletion, so retain their file on refusal.
    func finishNotice(_ notice: HandedNotice, accepted: Bool) {
        let file = notice.file
        if file.pathExtension == "request" && accepted {
            let receipt = file.deletingPathExtension().appendingPathExtension("accepted")
            _ = Darwin.rename(file.path, receipt.path)
        } else if accepted || file.pathExtension == "request" {
            try? FileManager.default.removeItem(at: file)
        }
    }

    /// Remove `run/app.json`, when it is this process's.
    func removeAppStatus() {
        guard let status = json(appStatus), let pid = status["pid"] as? Int,
              pid == Int(ProcessInfo.processInfo.processIdentifier) else { return }
        try? FileManager.default.removeItem(at: appStatus)
    }
}

/// Keep the original request path through asynchronous submission and use its stable name for the banner.
struct HandedNotice {
    let file: URL
    var name: String { file.deletingPathExtension().lastPathComponent }
    let title: String?
    let text: String
    let at: String?
}

/// Darwin exposes the same start timeval through KERN_PROC_PID and Rust's PROC_PIDTBSDINFO.
private func processIdentity(_ pid: pid_t) -> (start: String, name: String)? {
    var mib = [CTL_KERN, KERN_PROC, KERN_PROC_PID, pid]
    var info = kinfo_proc()
    var size = MemoryLayout.size(ofValue: info)
    guard sysctl(&mib, 4, &info, &size, nil, 0) == 0, size == MemoryLayout.size(ofValue: info),
          info.kp_proc.p_stat != SZOMB else { return nil }
    let time = info.kp_proc.p_un.__p_starttime
    let name = withUnsafeBytes(of: info.kp_proc.p_comm) {
        String(decoding: $0.prefix(while: { $0 != 0 }), as: UTF8.self)
    }
    return (String(format: "%lld.%06d", Int64(time.tv_sec), Int32(time.tv_usec)), name)
}

/// The record's pid, when it names a live process. Old NyPi records identify a live NyPi program by
/// name. A present start must match exactly.
private func liveProcessID(_ record: [String: Any]) -> pid_t? {
    guard let number = record["pid"] as? Int, let pid = pid_t(exactly: number), pid > 0,
          kill(pid, 0) == 0, let identity = processIdentity(pid) else { return nil }
    if let recorded = record["processStart"] {
        return (recorded as? String) == identity.start ? pid : nil
    }
    return pid == getpid() || identity.name.lowercased().hasPrefix("nypi") ? pid : nil
}

/// The app's version, from its Info.plist.
var appVersion: String {
    Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "dev"
}

/// What one look at the home found: what this Mac is, the board that serves, whether an update is
/// under way, and the processes whose end changes it.
struct HomeLook {
    var mode: MachineMode = .unconfigured
    var board: BoardAddress?
    var boardProcess: pid_t?
    var updatePending = false
    /// When the supervisor's last round goes stale; nil without a live supervisor.
    var supervisorStaleAt: Date?
    var supervisorProcess: pid_t?

    var supervisorAlive: Bool { supervisorStaleAt.map { Date() < $0 } ?? false }
    var processes: Set<pid_t> { Set([boardProcess, supervisorProcess].compactMap { $0 }) }
}

/// A file's identity on its volume: what a path names, told apart from what it named before.
struct FileID: Equatable {
    let device: dev_t
    let inode: ino_t

    /// What `path` names now (through links, as `open` follows them); nil when nothing is there.
    init?(path: String) {
        var info = stat()
        guard stat(path, &info) == 0 else { return nil }
        self.init(info)
    }

    /// What an open descriptor is.
    init?(descriptor: Int32) {
        var info = stat()
        guard fstat(descriptor, &info) == 0 else { return nil }
        self.init(info)
    }

    private init(_ info: stat) {
        device = info.st_dev
        inode = info.st_ino
    }
}

/// Calls `changed` on `queue` when an entry of a watched folder comes, goes, or is replaced (a
/// draft renamed into place), or when the folder itself goes. A folder that is not there yet is
/// stood in for by the nearest folder above it that is (up to another target, which stands for
/// itself, or `/`), so its creation is heard too; the folder is then watched itself (`arm`, which
/// every event runs again).
///
/// Each watch remembers the folder it opened (`FileID`): `arm` lets go of one whose path now names
/// another folder, or nothing, and watches what is there, so a folder replaced while an event was
/// missed (the Mac asleep) is not followed as the unlinked one forever.
///
/// Each source owns one `O_EVTONLY` descriptor (which never keeps a volume from unmounting) and
/// closes it in its cancel handler alone, the one place libdispatch guarantees runs after the
/// last event handler: closing it sooner could hand the number to another file the source still
/// reads. A source is resumed once as it is made and never suspended, so a cancel never meets a
/// suspended source.
final class FolderWatch {
    private struct Watch {
        let source: DispatchSourceFileSystemObject
        let folder: FileID
    }

    private let targets: [URL]
    private let queue: DispatchQueue
    private let changed: () -> Void
    private var watches: [String: Watch] = [:]

    init(_ targets: [URL], queue: DispatchQueue = .main, changed: @escaping () -> Void) {
        self.targets = targets.map(\.standardizedFileURL)
        self.queue = queue
        self.changed = changed
        arm()
    }

    deinit { stop() }

    /// The folders watched now.
    var watched: Set<String> { Set(watches.keys) }

    /// The folder the watch at `path` holds open; nil when it watches nothing there.
    func folder(at path: String) -> FileID? { watches[path]?.folder }

    /// Watch every target that is there, and the nearest folder above each one that is not; let
    /// go of a stand-in once its target is watched, and of a watch whose path names another
    /// folder now. Call on `queue`.
    func arm() {
        let paths = Set(targets.map(\.path))
        var wanted = Set<String>()
        for target in targets {
            var path = target.path
            while true {
                if watching(path) {
                    wanted.insert(path)
                    break
                }
                let above = (path as NSString).deletingLastPathComponent
                // Another target stands for itself (or by its own stand-in).
                if above == path || above.isEmpty || paths.contains(above) { break }
                path = above
            }
        }
        for path in Set(watches.keys).subtracting(wanted) { watches.removeValue(forKey: path)?.source.cancel() }
    }

    /// Stop watching; nothing is called after this returns on `queue`.
    func stop() {
        for watch in watches.values { watch.source.cancel() }
        watches = [:]
    }

    /// Whether the folder at `path` is watched now: a watch that holds it already, or one made.
    private func watching(_ path: String) -> Bool {
        if let watch = watches[path] {
            if FileID(path: path) == watch.folder { return true }
            watches.removeValue(forKey: path)?.source.cancel()
        }
        return start(path)
    }

    private func start(_ path: String) -> Bool {
        let descriptor = open(path, O_EVTONLY | O_CLOEXEC | O_DIRECTORY)
        guard descriptor >= 0 else { return false }
        guard let folder = FileID(descriptor: descriptor) else {
            close(descriptor)
            return false
        }
        let source = DispatchSource.makeFileSystemObjectSource(
            fileDescriptor: descriptor, eventMask: [.write, .link, .extend, .delete, .rename, .revoke], queue: queue)
        source.setEventHandler { [weak self, weak source] in
            guard let self, let source, !source.isCancelled else { return }
            // The folder itself was removed, moved, or its volume went: whatever is at the path
            // now (perhaps a new folder) is watched in its place.
            if !source.data.isDisjoint(with: [.delete, .rename, .revoke]), self.watches[path]?.source === source {
                self.watches.removeValue(forKey: path)?.source.cancel()
            }
            self.arm()
            self.changed()
        }
        source.setCancelHandler { close(descriptor) }
        watches[path] = Watch(source: source, folder: folder)
        source.resume()
        return true
    }
}

/// Calls `exited` once, on `queue`, when process `pid` ends: also when it ended before the watch
/// began, which libdispatch reports as an exit at once and `kill` confirms. Not after `cancel()`.
final class ProcessExit {
    let pid: pid_t
    private let source: DispatchSourceProcess
    private let exited: () -> Void
    /// Read and written on `queue` only.
    private var done = false

    init(_ pid: pid_t, queue: DispatchQueue = .main, exited: @escaping () -> Void) {
        self.pid = pid
        self.exited = exited
        source = DispatchSource.makeProcessSource(identifier: pid, eventMask: .exit, queue: queue)
        source.setEventHandler { [weak self] in self?.fire() }
        source.resume()
        // A process gone between reading its record and this watch: said once, through the queue.
        queue.async { [weak self] in
            guard let self, kill(pid, 0) != 0, errno == ESRCH else { return }
            self.fire()
        }
    }

    deinit { source.cancel() }

    /// Stop following the process; `exited` is not called after this returns on the queue.
    func cancel() {
        done = true
        source.cancel()
    }

    private func fire() {
        guard !done else { return }
        done = true
        source.cancel()
        exited()
    }
}
