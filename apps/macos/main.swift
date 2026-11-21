// NyPi.app's entry point (decision D103): reads the launch arguments, keeps one copy of the app
// per user, and starts AppKit with the app's delegate. The app is a thin shell around the bundled
// `nypi`: it holds no model, session, or tool.
//
// Arguments:
//   --notify          background notification mode: show what was handed to the app, open no window
//   --home <folder>   the NyPi home (default: $NYPI_HOME, else ~/.nypi)
import AppKit

struct LaunchOptions {
    var notifyOnly = false
    var home: URL

    static func parse(_ arguments: [String]) -> LaunchOptions {
        let environment = ProcessInfo.processInfo.environment
        var options = LaunchOptions(home: NyPiHome.defaultRoot(environment))
        var index = 1
        while index < arguments.count {
            switch arguments[index] {
            case "--notify":
                options.notifyOnly = true
            case "--home" where index + 1 < arguments.count:
                index += 1
                options.home = URL(fileURLWithPath: (arguments[index] as NSString).expandingTildeInPath)
            default:
                // LaunchServices may add arguments of its own (such as -psn_...); they are not ours.
                break
            }
            index += 1
        }
        return options
    }
}

let options = LaunchOptions.parse(CommandLine.arguments)

// One copy per user: a second launch asks the running one to open its window, then leaves.
if let bundleID = Bundle.main.bundleIdentifier {
    let others = NSRunningApplication.runningApplications(withBundleIdentifier: bundleID)
        .filter { $0.processIdentifier != ProcessInfo.processInfo.processIdentifier }
    if let running = others.first {
        if !options.notifyOnly {
            DistributedNotificationCenter.default().postNotificationName(
                AppDelegate.openWindowNotice, object: nil, userInfo: nil, deliverImmediately: true)
            running.activate()
        }
        exit(0)
    }
}

let app = NSApplication.shared
let delegate = AppDelegate(options: options)
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
