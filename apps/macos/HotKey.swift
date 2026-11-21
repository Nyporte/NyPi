// The global keyboard shortcut that shows or hides NyPi.app's window from any app (decision D103):
// Control-Option-Space, registered with Carbon's RegisterEventHotKey, which needs no
// accessibility permission. The menu turns it on and off.
import Carbon

final class HotKey {
    private var reference: EventHotKeyRef?
    private var handler: EventHandlerRef?
    private let pressed: () -> Void

    /// Space with Control and Option.
    static let keyCode = UInt32(kVK_Space)
    static let modifiers = UInt32(controlKey | optionKey)
    static let label = "⌃⌥Space"

    init(pressed: @escaping () -> Void) {
        self.pressed = pressed
    }

    var isRegistered: Bool { reference != nil }

    func register() {
        guard reference == nil else { return }
        var type = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let me = Unmanaged.passUnretained(self).toOpaque()
        InstallEventHandler(GetApplicationEventTarget(), { _, _, context in
            guard let context else { return noErr }
            let hotKey = Unmanaged<HotKey>.fromOpaque(context).takeUnretainedValue()
            DispatchQueue.main.async { hotKey.pressed() }
            return noErr
        }, 1, &type, me, &handler)
        // "NyPi" as the signature.
        let id = EventHotKeyID(signature: OSType(0x4E79_5069), id: 1)
        RegisterEventHotKey(HotKey.keyCode, HotKey.modifiers, id, GetApplicationEventTarget(), 0, &reference)
    }

    func unregister() {
        if let reference { UnregisterEventHotKey(reference) }
        if let handler { RemoveEventHandler(handler) }
        reference = nil
        handler = nil
    }
}
