// What NyPi.app reads from, and writes to, the NyPi home (decision D103): what this Mac is
// (`instance.json`), where the local board serves (`run/board.json`, `run/board.token`; the hub
// serves the board in its own process, so the file names the hub's pid, decision D127), whether
// the supervisor is doing its rounds (`run/supervisor.json`), whether an update is under way
// (`run/update-pending.json`), the app's own `run/app.json`, which tells `nypi` that the app runs
// and shows desktop notices, and the notices `nypi` hands it (`run/app-notices/`). The home's own
// files are read here and nowhere else in the app, as the board's JSON is in BoardWire.swift
// (scripts/check-macos-contract.sh holds both). Nothing here is a secret the app sends anywhere but
// to the board on 127.0.0.1.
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
    var board: BoardAddress? {
        guard let serving = json(run.appendingPathComponent("board.json")),
              let port = serving["port"] as? Int, liveProcess(serving),
              let token = try? String(contentsOf: run.appendingPathComponent("board.token"), encoding: .utf8)
        else { return nil }
        let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : BoardAddress(port: port, token: trimmed)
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
    var supervisorAlive: Bool {
        guard let beat = json(run.appendingPathComponent("supervisor.json")),
              liveProcess(beat),
              let stamp = beat["lastRound"] as? String, let round = NyPiHome.instant(stamp)
        else { return false }
        return Date().timeIntervalSince(round) < NyPiHome.supervisorStale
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

/// Old NyPi records identify a live NyPi program by name. A present start must match exactly.
private func liveProcess(_ record: [String: Any]) -> Bool {
    guard let number = record["pid"] as? Int, let pid = pid_t(exactly: number), pid > 0,
          kill(pid, 0) == 0, let identity = processIdentity(pid) else { return false }
    if let recorded = record["processStart"] {
        return (recorded as? String) == identity.start
    }
    return pid == getpid() || identity.name.lowercased().hasPrefix("nypi")
}

/// The app's version, from its Info.plist.
var appVersion: String {
    Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "dev"
}
