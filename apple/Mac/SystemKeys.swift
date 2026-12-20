// Shortcuts macOS keeps for itself (⌘Tab, ⌘Space, ⌘Q, ⌘`), sent to the computer instead while
// a session is in full screen, for those who turn that on. Catching them takes an event tap,
// which macOS allows only to apps granted Accessibility; that is asked for when the setting is
// switched on, never before.
// Runs the active CGEventTap on a dedicated user-interactive background thread and CFRunLoop so
// PC-keyboard mode in fullscreen never routes WASD or other keystrokes through the AppKit main
// RunLoop.
import AppKit
import ApplicationServices

final class SystemKeys {
    static let settingKey = "input.systemShortcuts"
    static var wanted: Bool { UserDefaults.standard.bool(forKey: settingKey) }

    /// Whether the keys should go to the computer right now, and the way to send one.
    /// Evaluated on the main thread and snapshotted for the background event tap thread.
    var active: () -> Bool = { false }
    /// The session's computer has the PC keyboard: every key goes to it, not only these four.
    /// Evaluated on the main thread and snapshotted for the background event tap thread.
    var everyKey: () -> Bool = { false }
    /// Shortcuts owned by the viewer's own menus, including a layout-dependent ⌘,.
    var staysLocal: (CGEvent) -> Bool = { _ in false } {
        didSet {
            lock.withLock {
                snapshot.hasCustomStaysLocal = true
                snapshot.staysLocal = staysLocal
            }
        }
    }
    var send: (_ usage: UInt16, _ down: Bool) -> Void = { _, _ in } {
        didSet {
            lock.withLock { snapshot.send = send }
        }
    }

    private struct Snapshot {
        var active = false
        var everyKey = false
        var wanted = false
        var menuTracking = false
        var hasCustomStaysLocal = false
        var staysLocal: (CGEvent) -> Bool = { _ in false }
        var send: (_ usage: UInt16, _ down: Bool) -> Void = { _, _ in }
    }

    private let lock = NSLock()
    private var snapshot = Snapshot()
    private var thread: Thread?
    private var runLoop: CFRunLoop?
    private var tap: CFMachPort?
    private var source: CFRunLoopSource?
    private var started = false
    private var generation: UInt64 = 0
    private var held: Set<Int64> = []
    private var mainObserver: CFRunLoopObserver?
    private var notifications: [NSObjectProtocol] = []
    // Tab, Space, Q, grave: with Command held.
    private static let codes: [Int64: UInt16] = [48: 0x2B, 49: 0x2C, 12: 0x14, 50: 0x35]

    deinit {
        stop()
    }

    /// Asks macOS for Accessibility if the app doesn't have it. True if it has.
    static func askForAccess() -> Bool {
        AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary)
    }

    /// Start or stop catching, as the setting and the permission stand. Call on the main thread.
    func refresh(eligible: Bool? = nil) {
        // Only while this app is in front: in the background the tap would only cost every
        // keystroke on this Mac a trip through this app's tap.
        let want = (eligible ?? (Self.wanted || InputSettings.anyWindowsKeyboard)) && NSApp.isActive && AXIsProcessTrusted()
        if want {
            syncSnapshotOnMain(menuTrackingOverride: nil)
            installMainSyncIfNeeded()
            ensureStarted()
        } else {
            stop()
        }
    }

    private func installMainSyncIfNeeded() {
        guard mainObserver == nil else { return }
        let obs = CFRunLoopObserverCreateWithHandler(
            kCFAllocatorDefault,
            CFRunLoopActivity.beforeWaiting.rawValue,
            true,
            0
        ) { [weak self] _, _ in
            self?.syncSnapshotOnMain(menuTrackingOverride: nil)
        }
        if let obs {
            CFRunLoopAddObserver(CFRunLoopGetMain(), obs, .commonModes)
            mainObserver = obs
        }
        let center = NotificationCenter.default
        notifications = [
            center.addObserver(forName: NSMenu.didBeginTrackingNotification, object: nil, queue: .main) { [weak self] _ in
                self?.syncSnapshotOnMain(menuTrackingOverride: true)
            },
            center.addObserver(forName: NSMenu.didEndTrackingNotification, object: nil, queue: .main) { [weak self] _ in
                self?.syncSnapshotOnMain(menuTrackingOverride: false)
            },
            center.addObserver(forName: UserDefaults.didChangeNotification, object: nil, queue: .main) { [weak self] _ in
                self?.syncSnapshotOnMain(menuTrackingOverride: nil)
            },
        ]
    }

    private func removeMainSync() {
        if let obs = mainObserver {
            CFRunLoopRemoveObserver(CFRunLoopGetMain(), obs, .commonModes)
            CFRunLoopObserverInvalidate(obs)
            mainObserver = nil
        }
        notifications.forEach(NotificationCenter.default.removeObserver)
        notifications = []
    }

    private func syncSnapshotOnMain(menuTrackingOverride: Bool?) {
        let isActive = active()
        let isEveryKey = everyKey()
        let isWanted = Self.wanted
        let tracking = menuTrackingOverride ?? (RunLoop.main.currentMode == .eventTracking)
        let currentSend = send
        lock.withLock {
            snapshot.active = isActive
            snapshot.everyKey = isEveryKey
            snapshot.wanted = isWanted
            snapshot.menuTracking = tracking
            snapshot.send = currentSend
        }
    }

    private func ensureStarted() {
        let myGen: UInt64? = lock.withLock {
            guard !started else { return nil }
            started = true
            generation &+= 1
            return generation
        }
        guard let myGen else { return }

        let worker = Thread { [weak self] in
            self?.runTapThread(generation: myGen)
        }
        worker.name = "remoteman.system-keys"
        worker.qualityOfService = .userInteractive
        let shouldStart: Bool = lock.withLock {
            guard started && generation == myGen else { return false }
            thread = worker
            return true
        }
        if shouldStart {
            worker.start()
        }
    }

    private func runTapThread(generation myGen: UInt64) {
        let mask = (1 << CGEventType.keyDown.rawValue) | (1 << CGEventType.keyUp.rawValue)
        let me = Unmanaged.passUnretained(self).toOpaque()
        guard let port = CGEvent.tapCreate(
            tap: .cgSessionEventTap,
            place: .headInsertEventTap,
            options: .defaultTap,
            eventsOfInterest: CGEventMask(mask),
            callback: { _, type, event, me in
                guard let me else { return Unmanaged.passUnretained(event) }
                let keys = Unmanaged<SystemKeys>.fromOpaque(me).takeUnretainedValue()
                let currentTap: CFMachPort? = keys.lock.withLock {
                    guard keys.started, keys.runLoop === CFRunLoopGetCurrent() else { return nil }
                    return keys.tap
                }
                guard let currentTap else { return Unmanaged.passUnretained(event) }
                if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
                    keys.releaseHeldKeys()
                    CGEvent.tapEnable(tap: currentTap, enable: true)
                    return Unmanaged.passUnretained(event)
                }
                return keys.took(type, event) ? nil : Unmanaged.passUnretained(event)
            },
            userInfo: me
        ) else {
            lock.withLock {
                if self.generation == myGen {
                    self.started = false
                    self.thread = nil
                }
            }
            return
        }

        let rl = CFRunLoopGetCurrent()
        guard let src = CFMachPortCreateRunLoopSource(nil, port, 0) else {
            CGEvent.tapEnable(tap: port, enable: false)
            CFMachPortInvalidate(port)
            lock.withLock {
                if self.generation == myGen {
                    self.started = false
                    self.thread = nil
                }
            }
            return
        }
        let installed: Bool = lock.withLock {
            guard started && self.generation == myGen else { return false }
            tap = port
            source = src
            runLoop = rl
            return true
        }
        guard installed else {
            CGEvent.tapEnable(tap: port, enable: false)
            CFMachPortInvalidate(port)
            return
        }

        CFRunLoopAddSource(rl, src, .commonModes)
        CGEvent.tapEnable(tap: port, enable: true)
        let shouldRun: Bool = lock.withLock {
            started && self.generation == myGen
        }
        if shouldRun {
            CFRunLoopRun()
        }
        CGEvent.tapEnable(tap: port, enable: false)
        CFRunLoopRemoveSource(rl, src, .commonModes)
        CFMachPortInvalidate(port)
        lock.withLock {
            if self.generation == myGen {
                self.tap = nil
                self.source = nil
                self.runLoop = nil
                self.thread = nil
            }
        }
    }

    func stop() {
        if Thread.isMainThread {
            removeMainSync()
        } else {
            DispatchQueue.main.async { [weak self] in self?.removeMainSync() }
        }
        let rl: CFRunLoop? = lock.withLock {
            generation &+= 1
            started = false
            snapshot.active = false
            let rl = runLoop
            runLoop = nil
            tap = nil
            source = nil
            thread = nil
            return rl
        }
        if let rl {
            CFRunLoopPerformBlock(rl, CFRunLoopMode.commonModes.rawValue) {
                CFRunLoopStop(rl)
            }
            CFRunLoopWakeUp(rl)
        }
        releaseHeldKeys()
    }

    private func releaseHeldKeys() {
        let (codes, sendFn): ([Int64], (UInt16, Bool) -> Void) = lock.withLock {
            let list = Array(held)
            held.removeAll()
            return (list, snapshot.send)
        }
        for code in codes {
            if let usage = hidUsage(forMacKeyCode: UInt16(code)) { sendFn(usage, false) }
        }
    }

    /// True if the key was sent to the computer and is not for this Mac.
    /// Runs on the dedicated user-interactive tap thread without touching AppKit or RunLoop.main.
    private func took(_ type: CGEventType, _ event: CGEvent) -> Bool {
        let code = event.getIntegerValueField(.keyboardEventKeycode)
        if type == .keyUp {
            // A key let go that the computer was told is down, wherever the keyboard is now.
            let action: ((UInt16, Bool) -> Void, UInt16)? = lock.withLock {
                guard held.remove(code) != nil, let usage = hidUsage(forMacKeyCode: UInt16(code)) else { return nil }
                return (snapshot.send, usage)
            }
            guard let (sendFn, usage) = action else { return false }
            sendFn(usage, false)
            return true
        }

        let isAutorepeat = event.getIntegerValueField(.keyboardEventAutorepeat) != 0
        let flags = event.flags

        let decision: (taken: Bool, sendFn: ((UInt16, Bool) -> Void)?, usage: UInt16) = lock.withLock {
            // A menu of this app is open (the pill's Keys or Display): its keys are the menu's.
            guard snapshot.active, !snapshot.menuTracking else { return (false, nil, 0) }
            // A press that began in a different responder or before the tap was installed
            // must keep its matching release on that path.
            if isAutorepeat, !held.contains(code) { return (false, nil, 0) }
            if flags.contains(.maskCommand), snapshot.hasCustomStaysLocal, snapshot.staysLocal(event) {
                return (false, nil, 0)
            }
            if snapshot.everyKey {
                // ⌃⌘F (full screen) and ⌥⌘I (figures) stay this Mac's: the way out.
                if flags.contains(.maskCommand),
                   (flags.contains(.maskControl) && code == 3) || (flags.contains(.maskAlternate) && code == 34) {
                    return (false, nil, 0)
                }
                guard let usage = hidUsage(forMacKeyCode: UInt16(code)) else { return (false, nil, 0) }
                // A key held down repeats, and so do its repeats on the computer.
                held.insert(code)
                return (true, snapshot.send, usage)
            }
            guard snapshot.wanted, let usage = Self.codes[code], flags.contains(.maskCommand) else {
                return (false, nil, 0)
            }
            if held.insert(code).inserted {
                return (true, snapshot.send, usage)
            }
            return (true, nil, 0)
        }

        if let sendFn = decision.sendFn {
            sendFn(decision.usage, true)
        }
        return decision.taken
    }
}
