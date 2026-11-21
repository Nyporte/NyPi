// Runs the bundled `nypi` for NyPi.app (decision D103): `hub up` and `node up` to set this Mac up
// or start its services again, `hub down` and `node down` to stop them, and `update` to check for
// and put a release in place. Output comes back line by line, for the window to show.
import Foundation

final class NyPiCommand {
    /// The `nypi` beside the app's own executable; outside a bundle (a development build), the
    /// installed one.
    static var binary: URL {
        let beside = Bundle.main.executableURL?.deletingLastPathComponent().appendingPathComponent("nypi")
        if let beside, FileManager.default.isExecutableFile(atPath: beside.path) {
            return beside
        }
        return NyPiHome.defaultRoot(ProcessInfo.processInfo.environment)
            .appendingPathComponent("bin").appendingPathComponent("nypi")
    }

    /// Where launchd and LaunchServices leave PATH bare; `up` writes the PATH it runs with into
    /// the supervisor's service, and the agent's tools need the usual places.
    static let usualPath = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"

    /// Run `nypi <arguments>`; `line` gets each line of its output on the main queue, `done` its
    /// exit status.
    @discardableResult
    static func run(_ arguments: [String], home: NyPiHome,
                    line: @escaping (String) -> Void = { _ in },
                    done: @escaping (Int32) -> Void = { _ in }) -> Process? {
        let process = Process()
        process.executableURL = binary
        process.arguments = arguments
        var environment = ProcessInfo.processInfo.environment
        let path = environment["PATH"] ?? ""
        environment["PATH"] = path.isEmpty ? usualPath : "\(usualPath):\(path)"
        if !home.isDefault {
            environment["NYPI_HOME"] = home.root.path
        }
        // Plain lines, not a terminal's colours.
        environment["NO_COLOR"] = "1"
        process.environment = environment
        process.currentDirectoryURL = FileManager.default.homeDirectoryForCurrentUser
        process.standardInput = FileHandle.nullDevice
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = pipe
        do {
            try process.run()
        } catch {
            DispatchQueue.main.async {
                line("Cannot start \(binary.path): \(error.localizedDescription)")
                done(-1)
            }
            return nil
        }
        // One reader to the end of the output, then the status: lines arrive in order.
        let reader = pipe.fileHandleForReading
        Thread.detachNewThread {
            var pending = Data()
            while true {
                let chunk = reader.availableData
                if chunk.isEmpty { break }
                pending.append(chunk)
                while let end = pending.firstIndex(of: 0x0A) {
                    let text = String(decoding: pending[pending.startIndex..<end], as: UTF8.self)
                    pending.removeSubrange(pending.startIndex...end)
                    DispatchQueue.main.async { line(text) }
                }
            }
            process.waitUntilExit()
            let tail = String(decoding: pending, as: UTF8.self)
            let status = process.terminationStatus
            DispatchQueue.main.async {
                if !tail.isEmpty { line(tail) }
                done(status)
            }
        }
        return process
    }

    /// Run `nypi <arguments>` and collect its output.
    static func output(_ arguments: [String], home: NyPiHome, done: @escaping (Int32, String) -> Void) {
        var lines: [String] = []
        run(arguments, home: home, line: { lines.append($0) }, done: { done($0, lines.joined(separator: "\n")) })
    }
}
