// Direct high-priority desktop input for macOS Variant A (native hardware cursor + off-main-thread
// mouse & keyboard delivery). Runs a listen-only CGEventTap on a dedicated user-interactive thread
// so mouse moves, atomic clicks (buttonAt) and keyboard events reach QUIC in true hardware order
// without waiting on the AppKit main thread. Falls back seamlessly to AppKit when listen-event
// permission is not granted.
#if os(macOS)
import ApplicationServices
import CoreGraphics
import Foundation
import simd

final class FastDesktopInput {
    struct Snapshot {
        var active = false
        var capturing = false
        var captureOnClick = false
        var canSendPointer = false
        var canSendKeys = false
        var supportsTrackedAbsolute = false
        var supportsButtonAt = false
        var displayIndex: UInt8 = 0
        /// Current round-trip time in microseconds for RTT-adaptive move coalescing.
        var rttUs: UInt64 = 0
        var hostOS: String = ""
        var pcKeyboard = false
        var rightCommandAltGr = false
        var commandSendsCtrl = false
        var controlSendsSuper = false
        var systemShortcutsActive = false
        var systemShortcutsEveryKey = false
        var videoCGFrame = CGRect.zero
        var videoSize = CGSize.zero
        var excludedCGFrames: [CGRect] = []
        var sendMove: ((SIMD2<Float>, UInt8, Bool) -> Void)?
        var sendButtonAt: ((SIMD2<Float>, UInt8, Bool, UInt8, Bool) -> Void)?
        var sendKey: ((UInt16, Bool, Double) -> Void)?

        func mapUsage(_ usage: UInt16) -> UInt16 {
            guard hostOS != "macos" else { return usage }
            if pcKeyboard {
                switch usage {
                case 0xE3: return 0xE2
                case 0xE7: return 0xE6
                case 0xE2: return 0xE3
                case 0xE6: return 0xE4
                default: return usage
                }
            }
            switch usage {
            case 0xE7 where rightCommandAltGr: return 0xE6
            case 0xE3 where commandSendsCtrl: return 0xE0
            case 0xE7 where commandSendsCtrl: return 0xE4
            case 0xE0 where controlSendsSuper: return 0xE3
            case 0xE4 where controlSendsSuper: return 0xE7
            default: return usage
            }
        }
    }

    struct Deduplicator {
        private struct ButtonEntry {
            let button: UInt8
            let down: Bool
            let timestampNs: UInt64
        }
        private struct KeyEntry {
            let usage: UInt16
            let down: Bool
            let timestampNs: UInt64
        }

        private(set) var lastMoveTimestampNs: UInt64 = 0
        private(set) var lastWire: SIMD2<Float>?
        private var buttons: [ButtonEntry] = []
        private var keys: [KeyEntry] = []
        private(set) var heldButtons: Set<UInt8> = []
        private(set) var heldKeys: Set<UInt16> = []
        private(set) var heldModifiers: Set<UInt16> = []

        private static let matchToleranceNs: UInt64 = 1_500_000  // 1.5 ms for Double->UInt64 event timestamp conversion

        static func timestampNs(_ seconds: TimeInterval) -> UInt64? {
            guard seconds.isFinite, seconds > 0 else { return nil }
            return UInt64(exactly: (seconds * 1e9).rounded())
        }

        mutating func recordMove(timestampNs: UInt64, wire: SIMD2<Float>) {
            if timestampNs >= lastMoveTimestampNs { lastMoveTimestampNs = timestampNs }
            lastWire = wire
        }

        func wasMoveHandled(at eventSeconds: TimeInterval) -> Bool {
            guard lastMoveTimestampNs > 0, let ns = Self.timestampNs(eventSeconds) else { return false }
            return ns <= lastMoveTimestampNs &+ Self.matchToleranceNs
        }

        mutating func recordButton(_ button: UInt8, down: Bool, timestampNs: UInt64) {
            if down { heldButtons.insert(button) } else { heldButtons.remove(button) }
            if buttons.count >= 24 { buttons.removeFirst() }
            buttons.append(ButtonEntry(button: button, down: down, timestampNs: timestampNs))
        }

        mutating func consumeButton(_ button: UInt8, down: Bool, at eventSeconds: TimeInterval) -> Bool {
            guard let ns = Self.timestampNs(eventSeconds) else { return false }
            guard let i = buttons.firstIndex(where: {
                $0.button == button && $0.down == down && Self.close($0.timestampNs, ns)
            }) else { return false }
            buttons.remove(at: i)
            return true
        }

        mutating func recordKey(usage: UInt16, down: Bool, timestampNs: UInt64, modifier: Bool) {
            if modifier {
                if down { heldModifiers.insert(usage) } else { heldModifiers.remove(usage) }
            } else {
                if down { heldKeys.insert(usage) } else { heldKeys.remove(usage) }
            }
            if keys.count >= 48 { keys.removeFirst() }
            keys.append(KeyEntry(usage: usage, down: down, timestampNs: timestampNs))
        }

        mutating func consumeKey(usage: UInt16, down: Bool, at eventSeconds: TimeInterval) -> Bool {
            guard let ns = Self.timestampNs(eventSeconds) else { return false }
            guard let i = keys.firstIndex(where: {
                $0.usage == usage && $0.down == down && Self.close($0.timestampNs, ns)
            }) else { return false }
            keys.remove(at: i)
            return true
        }

        mutating func clearTracking() {
            lastMoveTimestampNs = 0
            lastWire = nil
            buttons.removeAll(keepingCapacity: true)
            keys.removeAll(keepingCapacity: true)
        }

        mutating func takeHeld() -> (buttons: [UInt8], keys: [UInt16], modifiers: [UInt16]) {
            let result = (Array(heldButtons), Array(heldKeys), Array(heldModifiers))
            heldButtons.removeAll(keepingCapacity: true)
            heldKeys.removeAll(keepingCapacity: true)
            heldModifiers.removeAll(keepingCapacity: true)
            clearTracking()
            return result
        }

        private static func close(_ a: UInt64, _ b: UInt64) -> Bool {
            (a >= b ? a - b : b - a) <= matchToleranceNs
        }
    }

    /// Maps a Quartz global point (top-left origin) into the exact host pixel-cell center
    /// `(floor(px) + 0.5) / extent`, matching `AbsoluteCursor.Target.wire`.
    static func pixelWire(at location: CGPoint, in frame: CGRect, videoSize: CGSize,
                          excluded: [CGRect] = [], clamp: Bool = false) -> SIMD2<Float>? {
        guard frame.width > 0, frame.height > 0,
              videoSize.width >= 1, videoSize.height >= 1,
              location.x.isFinite, location.y.isFinite else { return nil }
        if !clamp {
            guard frame.contains(location) else { return nil }
            for rect in excluded where !rect.isEmpty && rect.contains(location) { return nil }
        }
        let fx = min(max((location.x - frame.minX) / frame.width, 0), 1)
        let fy = min(max((location.y - frame.minY) / frame.height, 0), 1)
        let px = min(floor(fx * videoSize.width), videoSize.width - 1)
        let py = min(floor(fy * videoSize.height), videoSize.height - 1)
        return SIMD2(Float((px + 0.5) / videoSize.width), Float((py + 0.5) / videoSize.height))
    }

    /// Maps a local view point (flipped top-left origin) into exact host pixel-cell center.
    static func viewPixelWire(at point: CGPoint, in videoRect: CGRect, videoSize: CGSize) -> SIMD2<Float>? {
        pixelWire(at: point, in: videoRect, videoSize: videoSize, clamp: true)
    }

    /// RTT-adaptive mouse coalescing interval in nanoseconds for free-desktop pointer moves:
    /// LAN (<8 ms): 0 us (immediate); moderate WAN (8..20 ms): 2 ms (500 Hz);
    /// higher WAN (>=20 ms): 4 ms (250 Hz).
    static func moveCoalesceNs(forRttUs rttUs: UInt64) -> UInt64 {
        if rttUs >= 20_000 { return 4_000_000 }
        if rttUs >= 8_000 { return 2_000_000 }
        return 0
    }

    private struct PendingMove {
        let wire: SIMD2<Float>
        let displayIndex: UInt8
        let tracked: Bool
        let timestampNs: UInt64
        let sendMove: (SIMD2<Float>, UInt8, Bool) -> Void
    }

    /// Always acquire `sendLock` before `lock` to guarantee strict wire ordering across the
    /// event tap thread and the coalescing flush queue without deadlock.
    private let sendLock = NSLock()
    private let lock = NSLock()
    private let flushQueue = DispatchQueue(label: "remoteman.fast-input.flush", qos: .userInteractive)
    private var snapshot = Snapshot()
    private var dedup = Deduplicator()
    private var pendingMove: PendingMove?
    private var lastMoveSentNs: UInt64 = 0
    private var moveFlushDueNs: UInt64?
    private var thread: Thread?
    private var runLoop: CFRunLoop?
    private var tap: CFMachPort?
    private var source: CFRunLoopSource?
    private var started = false
    private var generation: UInt64 = 0

    // SystemKeys shortcuts (Command + Tab/Space/Q/Grave) are owned by SystemKeys when active.
    private static let systemShortcutCodes: Set<Int64> = [48, 49, 12, 50]
    private static let modifierMasks: [UInt16: UInt64] = [
        59: 0x1, 56: 0x2, 60: 0x4, 55: 0x8, 54: 0x10, 58: 0x20, 61: 0x40, 62: 0x2000,
    ]

    static var hasPermission: Bool {
        CGPreflightListenEventAccess() || AXIsProcessTrusted()
    }

    var isRunning: Bool {
        lock.withLock { started && tap != nil }
    }

    deinit {
        stop()
    }

    func update(_ mutate: (inout Snapshot) -> Void) {
        let shouldRun: Bool = lock.withLock {
            let wasActive = snapshot.active
            mutate(&snapshot)
            if !snapshot.active && wasActive {
                dedup.clearTracking()
                pendingMove = nil
                moveFlushDueNs = nil
                lastMoveSentNs = 0
            }
            return snapshot.active && (snapshot.canSendPointer || snapshot.canSendKeys)
        }
        if shouldRun {
            ensureStarted()
        } else {
            stop()
        }
    }

    /// Lightweight RTT update without restarting the tap or re-evaluating permissions.
    func setRoundTripUs(_ rttUs: UInt64) {
        lock.withLock { snapshot.rttUs = rttUs }
    }

    /// Immediately flush any coalesced pending move (0 us wait).
    func flushPendingMove() {
        flushPendingMove(expectedDue: nil)
    }

    private func flushPendingMove(expectedDue: UInt64?) {
        sendLock.lock()
        defer { sendLock.unlock() }
        let move: PendingMove? = lock.withLock {
            if let expectedDue, moveFlushDueNs != expectedDue { return nil }
            let pm = pendingMove
            pendingMove = nil
            moveFlushDueNs = nil
            if let pm { lastMoveSentNs = pm.timestampNs }
            return pm
        }
        if let move {
            move.sendMove(move.wire, move.displayIndex, move.tracked)
        }
    }

    func wasMoveHandled(at eventSeconds: TimeInterval) -> Bool {
        lock.withLock { dedup.wasMoveHandled(at: eventSeconds) }
    }

    func consumeHandledButton(_ button: UInt8, down: Bool, at eventSeconds: TimeInterval) -> Bool {
        lock.withLock { dedup.consumeButton(button, down: down, at: eventSeconds) }
    }

    func consumeHandledKey(usage: UInt16, down: Bool, at eventSeconds: TimeInterval) -> Bool {
        lock.withLock { dedup.consumeKey(usage: usage, down: down, at: eventSeconds) }
    }

    func releaseHeld(sendButton: (UInt8) -> Void, sendKey: (UInt16) -> Void) {
        sendLock.lock()
        defer { sendLock.unlock() }
        let held = lock.withLock {
            pendingMove = nil
            moveFlushDueNs = nil
            lastMoveSentNs = 0
            return dedup.takeHeld()
        }
        for b in held.buttons { sendButton(b) }
        for k in held.keys { sendKey(k) }
        for m in held.modifiers { sendKey(m) }
    }

    private func ensureStarted() {
        guard Self.hasPermission else { return }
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
        worker.name = "remoteman.fast-input"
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

    func stop() {
        let rl: CFRunLoop? = lock.withLock {
            generation &+= 1
            started = false
            let rl = runLoop
            runLoop = nil
            tap = nil
            source = nil
            thread = nil
            pendingMove = nil
            moveFlushDueNs = nil
            lastMoveSentNs = 0
            dedup.clearTracking()
            return rl
        }
        if let rl {
            CFRunLoopPerformBlock(rl, CFRunLoopMode.commonModes.rawValue) {
                CFRunLoopStop(rl)
            }
            CFRunLoopWakeUp(rl)
        }
    }

    private func runTapThread(generation myGen: UInt64) {
        let mask: CGEventMask =
            (1 << CGEventType.mouseMoved.rawValue)
            | (1 << CGEventType.leftMouseDragged.rawValue)
            | (1 << CGEventType.rightMouseDragged.rawValue)
            | (1 << CGEventType.otherMouseDragged.rawValue)
            | (1 << CGEventType.leftMouseDown.rawValue)
            | (1 << CGEventType.leftMouseUp.rawValue)
            | (1 << CGEventType.rightMouseDown.rawValue)
            | (1 << CGEventType.rightMouseUp.rawValue)
            | (1 << CGEventType.otherMouseDown.rawValue)
            | (1 << CGEventType.otherMouseUp.rawValue)
            | (1 << CGEventType.keyDown.rawValue)
            | (1 << CGEventType.keyUp.rawValue)
            | (1 << CGEventType.flagsChanged.rawValue)

        let me = Unmanaged.passUnretained(self).toOpaque()
        guard let port = CGEvent.tapCreate(
            tap: .cgSessionEventTap,
            place: .headInsertEventTap,
            options: .listenOnly,
            eventsOfInterest: mask,
            callback: { _, type, event, me in
                guard let me else { return Unmanaged.passUnretained(event) }
                let input = Unmanaged<FastDesktopInput>.fromOpaque(me).takeUnretainedValue()
                let currentTap: CFMachPort? = input.lock.withLock {
                    guard input.started, input.runLoop === CFRunLoopGetCurrent() else { return nil }
                    return input.tap
                }
                guard let currentTap else { return Unmanaged.passUnretained(event) }
                if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
                    CGEvent.tapEnable(tap: currentTap, enable: true)
                    return Unmanaged.passUnretained(event)
                }
                input.handle(type: type, event: event)
                return Unmanaged.passUnretained(event)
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

    /// Processes one event on the high-priority input thread (or directly in unit tests).
    func handle(type: CGEventType, event: CGEvent) {
        let timestampNs = UInt64(event.timestamp)
        switch type {
        case .mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged:
            handleMove(location: event.location, timestampNs: timestampNs)
        case .leftMouseDown:
            handleButton(0, down: true, location: event.location, timestampNs: timestampNs)
        case .leftMouseUp:
            handleButton(0, down: false, location: event.location, timestampNs: timestampNs)
        case .rightMouseDown:
            handleButton(1, down: true, location: event.location, timestampNs: timestampNs)
        case .rightMouseUp:
            handleButton(1, down: false, location: event.location, timestampNs: timestampNs)
        case .otherMouseDown, .otherMouseUp:
            let num = event.getIntegerValueField(.mouseEventButtonNumber)
            guard (2...4).contains(num) else { return }
            handleButton(UInt8(num), down: type == .otherMouseDown, location: event.location, timestampNs: timestampNs)
        case .keyDown, .keyUp:
            let code = event.getIntegerValueField(.keyboardEventKeycode)
            let isRepeat = event.getIntegerValueField(.keyboardEventAutorepeat) != 0
            handleKey(code: code, down: type == .keyDown, isRepeat: isRepeat,
                      flags: event.flags.rawValue, timestampNs: timestampNs)
        case .flagsChanged:
            let code = event.getIntegerValueField(.keyboardEventKeycode)
            handleFlags(code: code, flags: event.flags.rawValue, timestampNs: timestampNs)
        default:
            break
        }
    }

    func handleMove(location: CGPoint, timestampNs: UInt64) {
        enum Action {
            case none
            case sendNow(PendingMove)
            case schedule(UInt64)
        }
        sendLock.lock()
        let action: Action = lock.withLock {
            guard snapshot.active, !snapshot.capturing, snapshot.canSendPointer,
                  let sendMove = snapshot.sendMove else { return .none }
            let dragging = !dedup.heldButtons.isEmpty
            guard let wire = Self.pixelWire(at: location, in: snapshot.videoCGFrame,
                                            videoSize: snapshot.videoSize,
                                            excluded: snapshot.excludedCGFrames,
                                            clamp: dragging) else { return .none }
            let changed = dedup.lastWire != wire
            dedup.recordMove(timestampNs: timestampNs, wire: wire)
            guard changed else { return .none }
            let move = PendingMove(
                wire: wire, displayIndex: snapshot.displayIndex,
                tracked: snapshot.supportsTrackedAbsolute, timestampNs: timestampNs, sendMove: sendMove)
            let intervalNs = Self.moveCoalesceNs(forRttUs: snapshot.rttUs)
            if intervalNs == 0 || lastMoveSentNs == 0 || timestampNs < lastMoveSentNs || timestampNs &- lastMoveSentNs >= intervalNs {
                pendingMove = nil
                moveFlushDueNs = nil
                lastMoveSentNs = timestampNs
                return .sendNow(move)
            }
            pendingMove = move
            if moveFlushDueNs == nil {
                let remainingNs = min(intervalNs, (lastMoveSentNs &+ intervalNs) &- timestampNs)
                let due = DispatchTime.now().uptimeNanoseconds &+ remainingNs
                moveFlushDueNs = due
                return .schedule(due)
            }
            return .none
        }
        switch action {
        case .none:
            sendLock.unlock()
        case .sendNow(let move):
            move.sendMove(move.wire, move.displayIndex, move.tracked)
            sendLock.unlock()
        case .schedule(let due):
            sendLock.unlock()
            flushQueue.asyncAfter(deadline: DispatchTime(uptimeNanoseconds: due)) { [weak self] in
                self?.flushPendingMove(expectedDue: due)
            }
        }
    }

    func handleButton(_ button: UInt8, down: Bool, location: CGPoint, timestampNs: UInt64) {
        sendLock.lock()
        defer { sendLock.unlock() }
        let action: (PendingMove?, (SIMD2<Float>, UInt8, Bool, UInt8, Bool) -> Void, SIMD2<Float>, UInt8, Bool, UInt8, Bool)? = lock.withLock {
            guard snapshot.active, !snapshot.capturing, !snapshot.captureOnClick, snapshot.canSendPointer,
                  let sendButtonAt = snapshot.sendButtonAt else { return nil }
            if !down && !dedup.heldButtons.contains(button) { return nil }
            guard let wire = Self.pixelWire(at: location, in: snapshot.videoCGFrame,
                                            videoSize: snapshot.videoSize,
                                            excluded: snapshot.excludedCGFrames,
                                            clamp: !down) else { return nil }
            let queued = pendingMove
            pendingMove = nil
            moveFlushDueNs = nil
            lastMoveSentNs = timestampNs
            // Flush a queued move on another display; on the same display `sendButtonAt`
            // atomically delivers the exact final pointer coordinate with 0 us delay.
            let flushFirst = (queued?.displayIndex != snapshot.displayIndex) ? queued : nil
            dedup.recordMove(timestampNs: timestampNs, wire: wire)
            dedup.recordButton(button, down: down, timestampNs: timestampNs)
            return (flushFirst, sendButtonAt, wire, button, down, snapshot.displayIndex, snapshot.supportsButtonAt)
        }
        if let (flushFirst, sendButtonAt, wire, b, isDown, displayIndex, supportsButtonAt) = action {
            if let flushFirst {
                flushFirst.sendMove(flushFirst.wire, flushFirst.displayIndex, flushFirst.tracked)
            }
            sendButtonAt(wire, b, isDown, displayIndex, supportsButtonAt)
        }
    }

    func handleKey(code: Int64, down: Bool, isRepeat: Bool, flags: UInt64, timestampNs: UInt64) {
        guard (0...Int64(UInt16.max)).contains(code),
              let rawUsage = hidUsage(forMacKeyCode: UInt16(code)) else { return }
        sendLock.lock()
        defer { sendLock.unlock() }
        let action: (PendingMove?, (UInt16, Bool, Double) -> Void, UInt16, Bool, Double)? = lock.withLock {
            guard snapshot.active, snapshot.canSendKeys, let sendKey = snapshot.sendKey else { return nil }
            let cgFlags = CGEventFlags(rawValue: flags)
            // Leave local app shortcuts and SystemKeys shortcuts to their owners.
            if down {
                if snapshot.systemShortcutsEveryKey { return nil }
                if cgFlags.contains(.maskCommand) {
                    // ⌘, (43), ⌃⌘F (3), ⌥⌘I (34) always stay local; ⌘Q (12) unless PC/AltGr.
                    if code == 43 { return nil }
                    if cgFlags.contains(.maskControl) && code == 3 { return nil }
                    if cgFlags.contains(.maskAlternate) && code == 34 { return nil }
                    if code == 12 {
                        let rightCmdOnly = (flags & 0x10 != 0) && (flags & 0x8 == 0)
                        let forHost = (snapshot.hostOS != "macos" && snapshot.pcKeyboard)
                            || (snapshot.hostOS != "macos" && snapshot.rightCommandAltGr && rightCmdOnly)
                        if !forHost { return nil }
                    }
                    if snapshot.systemShortcutsActive && Self.systemShortcutCodes.contains(code) { return nil }
                }
            }
            let mapped = snapshot.mapUsage(rawUsage)
            if down {
                if isRepeat && !dedup.heldKeys.contains(mapped) { return nil }
            } else if !dedup.heldKeys.contains(mapped) {
                return nil
            }
            let flushFirst = pendingMove
            if flushFirst != nil {
                pendingMove = nil
                moveFlushDueNs = nil
                lastMoveSentNs = timestampNs
            }
            dedup.recordKey(usage: mapped, down: down, timestampNs: timestampNs, modifier: false)
            return (flushFirst, sendKey, mapped, down, Double(timestampNs) / 1e9)
        }
        if let (flushFirst, sendKey, usage, isDown, time) = action {
            if let flushFirst {
                flushFirst.sendMove(flushFirst.wire, flushFirst.displayIndex, flushFirst.tracked)
            }
            sendKey(usage, isDown, time)
        }
    }

    func handleFlags(code: Int64, flags: UInt64, timestampNs: UInt64) {
        guard (0...Int64(UInt16.max)).contains(code) else { return }
        let keyCode = UInt16(code)
        guard let rawUsage = hidUsage(forMacKeyCode: keyCode) else { return }
        if keyCode == 57 {
            // Caps Lock sends down+up; let AppKit handle the toggle cleanly so it never double-fires.
            return
        }
        guard let mask = Self.modifierMasks[keyCode] else { return }
        let down = (flags & mask) != 0
        sendLock.lock()
        defer { sendLock.unlock() }
        let action: (PendingMove?, (UInt16, Bool, Double) -> Void, UInt16, Bool, Double)? = lock.withLock {
            guard snapshot.active, snapshot.canSendKeys, let sendKey = snapshot.sendKey else { return nil }
            // Never swallow the ⌃⌥ capture-release chord when capturing.
            let cgFlags = CGEventFlags(rawValue: flags)
            if snapshot.capturing, down,
               cgFlags.contains(.maskControl), cgFlags.contains(.maskAlternate),
               !cgFlags.contains(.maskCommand), !cgFlags.contains(.maskShift) {
                return nil
            }
            let mapped = snapshot.mapUsage(rawUsage)
            if down == dedup.heldModifiers.contains(mapped) { return nil }
            let flushFirst = pendingMove
            if flushFirst != nil {
                pendingMove = nil
                moveFlushDueNs = nil
                lastMoveSentNs = timestampNs
            }
            dedup.recordKey(usage: mapped, down: down, timestampNs: timestampNs, modifier: true)
            return (flushFirst, sendKey, mapped, down, Double(timestampNs) / 1e9)
        }
        if let (flushFirst, sendKey, usage, isDown, time) = action {
            if let flushFirst {
                flushFirst.sendMove(flushFirst.wire, flushFirst.displayIndex, flushFirst.tracked)
            }
            sendKey(usage, isDown, time)
        }
    }
}
#endif
