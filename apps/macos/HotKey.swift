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
    /// "NyPi" as the signature.
    private static let id = EventHotKeyID(signature: OSType(0x4E79_5069), id: 1)

    init(pressed: @escaping () -> Void) {
        self.pressed = pressed
    }

    /// The handler holds this object unretained, so it goes first.
    deinit { unregister() }

    var isRegistered: Bool { reference != nil }

    /// Take the shortcut. When another app holds it, nothing is left registered, the handler
    /// included, so trying again starts clean and `isRegistered` says no.
    func register() {
        guard reference == nil else { return }
        var type = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let me = Unmanaged.passUnretained(self).toOpaque()
        let installed = InstallEventHandler(GetApplicationEventTarget(), { _, event, context in
            guard let event, let context, HotKey.isOurs(event) else { return OSStatus(eventNotHandledErr) }
            let pressed = Unmanaged<HotKey>.fromOpaque(context).takeUnretainedValue().pressed
            DispatchQueue.main.async { pressed() }
            return noErr
        }, 1, &type, me, &handler)
        guard installed == noErr, handler != nil else { return unregister() }
        let status = RegisterEventHotKey(HotKey.keyCode, HotKey.modifiers, HotKey.id,
                                         GetApplicationEventTarget(), 0, &reference)
        guard status == noErr, reference != nil else { return unregister() }
    }

    /// Whether a hot key event is this shortcut's: the application's target hears every one.
    private static func isOurs(_ event: EventRef) -> Bool {
        var pressed = EventHotKeyID()
        let status = GetEventParameter(event, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID),
                                       nil, MemoryLayout<EventHotKeyID>.size, nil, &pressed)
        return status == noErr && pressed.signature == id.signature && pressed.id == id.id
    }

    func unregister() {
        if let reference { UnregisterEventHotKey(reference) }
        if let handler { RemoveEventHandler(handler) }
        reference = nil
        handler = nil
    }
}
