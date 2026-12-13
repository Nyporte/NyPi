// NyPi.app's menu-bar item (decision D103): always there, window open or not. Its icon is the
// mark as a template image, with the spark-coloured dot when something waits on the user, and
// its menu says what this Mac is, how many devices are linked, and what waits, beside the app's
// commands. When macOS shows no banners from the app, the tooltip, the accessibility label, and a
// short block at the top of the menu say so once, with a way to System Settings and 知道了; after
// that only the quiet settings link stays in the menu, and it all goes when banners are back.
//
// The app tells the item what it shows at every look, most often the same as before: the button is
// painted again only when what it shows changed, since each change makes the menu bar redraw.
import AppKit

/// What the menu acts on; the app's delegate does it.
protocol StatusActions: AnyObject {
    func openWindow()
    func newMessage()
    func toggleHotKey()
    func checkForUpdates()
    func closeWindow()
    func quitMenuBar()
    func stopServices()
    func dismissBannersHint()
    /// The menu opens: a moment to ask macOS again whether it shows the app's banners.
    func menuOpened()
    var hotKeyOn: Bool { get }
    var windowVisible: Bool { get }
}

/// What the menu-bar button shows.
struct StatusLook: Equatable {
    var attention = false
    var bannersHint = false
    var label: String { Words.statusLabel(attention: attention, bannersHint: bannersHint) }
    var tip: String { Words.statusTip(bannersHint: bannersHint) }
}

final class StatusItem: NSObject, NSMenuDelegate {
    let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    private weak var actions: StatusActions?
    private var summary: [String] = ["NyPi"]
    private var banners = Banners.shown
    /// What the button shows now; nil before it was first painted.
    private(set) var shown: StatusLook?

    /// The attention dot, as fractions of the icon's square (y down): it lights up the central
    /// spark of the mark; scripts/make-icon.swift leaves that centre transparent in
    /// MenuBarIconAttention so the spark paints cleanly with no fringe.
    private static let badge = (x: 0.5, y: 0.5, radius: 0.125)

    init(actions: StatusActions) {
        self.actions = actions
        super.init()
        let menu = NSMenu()
        menu.autoenablesItems = false
        menu.delegate = self
        item.menu = menu
        update(summary: summary, attention: false, banners: .shown)
    }

    /// Take what the item shows; the button is painted only when its look changed. Returns
    /// whether anything changed (the menu's words are read as it opens).
    @discardableResult
    func update(summary: [String], attention: Bool, banners: Banners) -> Bool {
        let look = StatusLook(attention: attention, bannersHint: banners == .off(hint: true))
        let changed = look != shown || summary != self.summary || banners != self.banners
        self.summary = summary
        self.banners = banners
        guard look != shown else { return changed }
        if look.attention != shown?.attention {
            item.button?.image = look.attention ? StatusItem.attentionImage : StatusItem.plainImage
        }
        // Each told only when it changed: attention alone changes the label, not the tip.
        if look.label != shown?.label { item.button?.setAccessibilityLabel(look.label) }
        if look.tip != shown?.tip { item.button?.toolTip = look.tip }
        shown = look
        return changed
    }

    private static var plainImage: NSImage = {
        let image = NSImage(named: "MenuBarIcon")
            ?? NSImage(systemSymbolName: "circle.circle", accessibilityDescription: "NyPi")
            ?? NSImage(size: NSSize(width: 18, height: 18))
        image.isTemplate = true
        image.size = NSSize(width: 18, height: 18)
        return image
    }()

    /// The glyph with its gap cut, drawn in the menu bar's text colour, and the dot drawn again
    /// in the spark's colour, which a template image cannot carry.
    private static var attentionImage: NSImage = {
        let glyph = NSImage(named: "MenuBarIconAttention") ?? plainImage
        let size = NSSize(width: 18, height: 18)
        let image = NSImage(size: size, flipped: true) { rect in
            glyph.draw(in: rect)
            NSColor.labelColor.set()
            rect.fill(using: .sourceAtop)
            let dot = badge.radius * rect.width
            let centre = NSPoint(x: badge.x * rect.width, y: badge.y * rect.height)
            NSColor(srgbRed: 0xEB / 255.0, green: 0x7A / 255.0, blue: 0x47 / 255.0, alpha: 1).setFill()
            NSBezierPath(ovalIn: NSRect(x: centre.x - dot, y: centre.y - dot, width: dot * 2, height: dot * 2)).fill()
            return true
        }
        image.isTemplate = false
        return image
    }()

    // MARK: NSMenuDelegate

    func menuWillOpen(_ menu: NSMenu) { actions?.menuOpened() }

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        for line in summary {
            let entry = NSMenuItem(title: line, action: nil, keyEquivalent: "")
            entry.isEnabled = false
            menu.addItem(entry)
        }
        menu.addItem(.separator())
        switch banners {
        case .shown:
            break
        case .off(hint: true):
            let status = NSMenuItem(title: Words.bannersOffHint, action: nil, keyEquivalent: "")
            status.isEnabled = false
            menu.addItem(status)
            add(menu, Words.openNotificationSettings, #selector(notificationSettings), "")
            add(menu, Words.dismissHint, #selector(dismissBannersHint), "")
            menu.addItem(.separator())
        case .off(hint: false):
            add(menu, Words.enableNotifications, #selector(notificationSettings), "")
            menu.addItem(.separator())
        }
        add(menu, Words.openNyPi, #selector(open), "o")
        add(menu, Words.newMessage, #selector(newMessage), "n")
        let hotKey = add(menu, Words.globalShortcut(HotKey.label), #selector(toggleHotKey), "")
        hotKey.state = actions?.hotKeyOn == true ? .on : .off
        menu.addItem(.separator())
        add(menu, Words.checkForUpdates, #selector(checkForUpdates), "")
        menu.addItem(.separator())
        let close = add(menu, Words.closeWindow, #selector(closeWindow), "w")
        close.isEnabled = actions?.windowVisible == true
        add(menu, Words.quitMenuBar, #selector(quit), "q")
        add(menu, Words.stopServices, #selector(stopServices), "")
    }

    @discardableResult
    private func add(_ menu: NSMenu, _ title: String, _ action: Selector, _ key: String) -> NSMenuItem {
        let entry = NSMenuItem(title: title, action: action, keyEquivalent: key)
        entry.target = self
        menu.addItem(entry)
        return entry
    }

    @objc private func notificationSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.Notifications-Settings.extension") {
            NSWorkspace.shared.open(url)
        }
    }

    @objc private func dismissBannersHint() { actions?.dismissBannersHint() }
    @objc private func open() { actions?.openWindow() }
    @objc private func newMessage() { actions?.newMessage() }
    @objc private func toggleHotKey() { actions?.toggleHotKey() }
    @objc private func checkForUpdates() { actions?.checkForUpdates() }
    @objc private func closeWindow() { actions?.closeWindow() }
    @objc private func quit() { actions?.quitMenuBar() }
    @objc private func stopServices() { actions?.stopServices() }
}
