// Shortcuts macOS keeps for itself (⌘Tab, ⌘Space, ⌘Q, ⌘`), sent to the computer instead while
// a session is in full screen, for those who turn that on. Catching them takes an event tap,
// which macOS allows only to apps granted Accessibility; that is asked for when the setting is
// switched on, never before.
import AppKit
import ApplicationServices

final class SystemKeys {
    static let settingKey = "input.systemShortcuts"
    static var wanted: Bool { UserDefaults.standard.bool(forKey: settingKey) }

    /// Whether the keys should go to the computer right now, and the way to send one.
    var active: () -> Bool = { false }
    /// The session's computer has the PC keyboard: every key goes to it, not only these four.
    var everyKey: () -> Bool = { false }
    /// Shortcuts owned by the viewer's own menus, including a layout-dependent ⌘,.
    var staysLocal: (CGEvent) -> Bool = { _ in false }
    var send: (_ usage: UInt16, _ down: Bool) -> Void = { _, _ in }
    private var tap: CFMachPort?
    private var source: CFRunLoopSource?
    private var held: Set<Int64> = []
    // Tab, Space, Q, grave: with Command held.
    private static let codes: [Int64: UInt16] = [48: 0x2B, 49: 0x2C, 12: 0x14, 50: 0x35]

    /// Asks macOS for Accessibility if the app doesn't have it. True if it has.
    static func askForAccess() -> Bool {
        AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary)
    }

    /// Start or stop catching, as the setting and the permission stand.
    func refresh(eligible: Bool? = nil) {
        // Only while this app is in front: in the background the tap would only cost every
        // keystroke on this Mac a trip through this app's main thread.
        let want = (eligible ?? (Self.wanted || InputSettings.anyWindowsKeyboard)) && NSApp.isActive && AXIsProcessTrusted()
        if want, tap == nil {
            let mask = (1 << CGEventType.keyDown.rawValue) | (1 << CGEventType.keyUp.rawValue)
            let me = Unmanaged.passUnretained(self).toOpaque()
            guard let t = CGEvent.tapCreate(
                tap: .cgSessionEventTap, place: .headInsertEventTap, options: .defaultTap, eventsOfInterest: CGEventMask(mask),
                callback: { _, type, event, me in
                    guard let me else { return Unmanaged.passUnretained(event) }
                    let keys = Unmanaged<SystemKeys>.fromOpaque(me).takeUnretainedValue()
                    if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
                        keys.releaseHeldKeys()
                        if let t = keys.tap { CGEvent.tapEnable(tap: t, enable: true) }
                        return Unmanaged.passUnretained(event)
                    }
                    return keys.took(type, event) ? nil : Unmanaged.passUnretained(event)
                }, userInfo: me)
            else { return }
            tap = t
            source = CFMachPortCreateRunLoopSource(nil, t, 0)
            CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
            CGEvent.tapEnable(tap: t, enable: true)
        } else if !want { stop() }
    }

    func stop() {
        if let t = tap {
            CGEvent.tapEnable(tap: t, enable: false)
            if let source { CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes) }
            CFMachPortInvalidate(t)
            tap = nil
            source = nil
        }
        releaseHeldKeys()
    }

    private func releaseHeldKeys() {
        for code in held {
            if let usage = hidUsage(forMacKeyCode: UInt16(code)) { send(usage, false) }
        }
        held.removeAll()
    }

    /// True if the key was sent to the computer and is not for this Mac.
    private func took(_ type: CGEventType, _ event: CGEvent) -> Bool {
        let code = event.getIntegerValueField(.keyboardEventKeycode)
        if type == .keyUp {
            // A key let go that the computer was told is down, wherever the keyboard is now.
            guard held.remove(code) != nil, let usage = hidUsage(forMacKeyCode: UInt16(code)) else { return false }
            send(usage, false)
            return true
        }
        // A menu of this app is open (the pill's Keys or Display): its keys are the menu's.
        guard active(), RunLoop.main.currentMode != .eventTracking else { return false }
        // A press that began in a different responder or before the tap was installed
        // must keep its matching release on that path.
        if event.getIntegerValueField(.keyboardEventAutorepeat) != 0, !held.contains(code) { return false }
        if event.flags.contains(.maskCommand), staysLocal(event) { return false }
        if everyKey() {
            // ⌃⌘F (full screen) and ⌥⌘I (figures) stay this Mac's: the way out.
            let f = event.flags
            if f.contains(.maskCommand), (f.contains(.maskControl) && code == 3) || (f.contains(.maskAlternate) && code == 34) { return false }
            guard let usage = hidUsage(forMacKeyCode: UInt16(code)) else { return false }
            // A key held down repeats, and so do its repeats on the computer.
            held.insert(code)
            send(usage, true)
            return true
        }
        guard Self.wanted, let usage = Self.codes[code], event.flags.contains(.maskCommand) else { return false }
        if held.insert(code).inserted { send(usage, true) }
        return true
    }
}
