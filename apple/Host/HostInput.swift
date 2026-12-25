// A client's input on the virtual display, posted at the HID tap. Positions arrive as
// fractions of the display; double and triple clicks are derived here. A touch is played as
// the left mouse button (macOS has no touchscreen to inject into).
// Adapted from espalier's ScreenInput.
import AppKit
import CoreGraphics
import Foundation
import IOKit.pwr_mgt

final class HostInput {
    /// The display's bounds in global coordinates (points) and its pixels per point.
    var display: () -> (bounds: CGRect, scale: CGFloat)? = { nil }
    /// Called right after posting a pointer move (on `queue`) so the host reports the updated
    /// cursor position immediately rather than waiting for the 120 Hz poll timer.
    var onMoved: ((CGPoint, CGRect) -> Void)?

    private let queue = DispatchQueue(label: "remoteman.host.input", qos: .userInteractive)
    private let source = CGEventSource(stateID: .hidSystemState)
    /// Cached once at init so high-frequency clicks never hit AppKit (`NSEvent`) from the input queue.
    private let doubleClickInterval: TimeInterval = NSEvent.doubleClickInterval
    private var pressed: [CGMouseButton] = []
    private var modifiers: CGEventFlags = []
    private var last = CGPoint.zero
    /// Subpixel fractional remainder for relative `mouseEventDeltaX`/`Y` so small deltas never vanish.
    private var fracDeltaX = 0.0, fracDeltaY = 0.0
    /// Subpixel fractional remainder for continuous scroll wheel events so slow scrolls on Retina don't vanish.
    private var fracScrollX = 0.0, fracScrollY = 0.0
    private var lastScrollAt = 0.0
    /// When this host last put the pointer somewhere (uptime seconds).
    private var movedAt = 0.0
    private var lastDown: (button: CGMouseButton, at: CGPoint, time: TimeInterval, count: Int)?
    private var touchSlot: UInt8?

    /// HID usage to macOS virtual key code, from the viewer's table the other way round.
    private static let keys: [UInt16: CGKeyCode] = {
        var m: [UInt16: CGKeyCode] = [:]
        for code in UInt16(0)...127 {
            if let usage = hidUsage(forMacKeyCode: code), m[usage] == nil { m[usage] = CGKeyCode(code) }
        }
        return m
    }()

    private static let modifierFlags: [UInt16: CGEventFlags] = [
        0xE0: .maskControl, 0xE1: .maskShift, 0xE2: .maskAlternate, 0xE3: .maskCommand,
        0xE4: .maskControl, 0xE5: .maskShift, 0xE6: .maskAlternate, 0xE7: .maskCommand,
    ]

    /// Count as user activity: wakes a dimmed or sleeping display. At most once a second: each is a
    /// call to the power manager, and a fast mouse sends thousands of events a second.
    ///
    /// One assertion is kept and declared again each time. A new one each time is never given
    /// back while the display's sleep timer is off, and the system has room for only so many
    /// for every program together (macOS 27.2.1 refused more with 9,662 held): once they are
    /// gone nothing on the Mac can wake its screen, and a locked Mac can't be unlocked from afar.
    private static let wakeLock = NSLock()
    private static var wokenAt = 0.0
    private static var wakeID: IOPMAssertionID = 0
    private static var wakeRefused = false
    static func wake(at now: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        wakeLock.lock()
        defer { wakeLock.unlock() }
        guard now - wokenAt >= 1 else { return }
        wokenAt = now
        let result = IOPMAssertionDeclareUserActivity("remoteman input" as CFString, kIOPMUserActiveLocal, &wakeID)
        let refused = result != kIOReturnSuccess
        if refused != wakeRefused {
            wakeRefused = refused
            hostLog(
                refused
                    ? "host: this Mac refused to count input as activity (\(String(format: "0x%08x", UInt32(bitPattern: result)))), so a sleeping or locked screen may not wake. If no power assertions are left, `pmset -g assertions` shows which program holds them."
                    : "host: this Mac counts input as activity again")
        }
    }

    /// A pointer move waiting in the queue. Moves that come while it waits only change where it goes,
    /// so the queue can't fall behind a fast mouse; anything else seals it, so that a click lands
    /// where the pointer was when the click was made.
    private final class Move {
        var x: Float, y: Float
        init(_ x: Float, _ y: Float) { self.x = x; self.y = y }
    }
    /// A relative pointer delta waiting in the queue. High-frequency (1000–8000 Hz) gaming mouselook
    /// reports that arrive while one is queued are summed into it with zero lost movement; any
    /// click, key, scroll, or absolute move seals it so ordering stays exact.
    private final class Delta {
        var dx: Double, dy: Double
        init(_ dx: Double, _ dy: Double) { self.dx = dx; self.dy = dy }
    }
    private let moveLock = NSLock()
    private var waitingMove: Move?
    private var waitingDelta: Delta?
    /// The longest an event waited in the queue, and how many moves were merged, since last asked.
    private var longestWait = 0.0, merged = 0
    func takeQueueFigures() -> (longestWaitMs: Double, merged: Int) {
        moveLock.lock()
        defer { longestWait = 0; merged = 0; moveLock.unlock() }
        return (longestWait * 1000, merged)
    }

    enum Event {
        case pointerTo(Float, Float)
        case pointerBy(Float, Float)
        case button(UInt8, Bool)
        case scroll(Float, Float)
        case key(UInt16, Bool)
        case touch(phase: UInt8, slot: UInt8, Float, Float)
        case text(String)
    }

    func handle(_ e: Event) {
        let queued = ProcessInfo.processInfo.systemUptime
        HostInput.wake(at: queued)
        moveLock.lock()
        switch e {
        case .pointerTo(let x, let y):
            waitingDelta = nil
            if let m = waitingMove {
                m.x = x
                m.y = y
                merged += 1
                moveLock.unlock()
                return
            }
            let m = Move(x, y)
            waitingMove = m
            moveLock.unlock()
            queue.async { [self] in
                moveLock.lock()
                if waitingMove === m { waitingMove = nil }
                let x = m.x, y = m.y
                moveLock.unlock()
                run(.pointerTo(x, y), queued: queued)
            }
            return
        case .pointerBy(let dx, let dy):
            guard dx.isFinite && dy.isFinite else {
                moveLock.unlock()
                return
            }
            waitingMove = nil
            // Zero-delta `(0, 0)` marks a relative capture boundary: seal any prior burst first
            // so the boundary resets fractional remainders without merging into or dropping deltas.
            if dx == 0 && dy == 0 {
                waitingDelta = nil
                moveLock.unlock()
                queue.async { [self] in run(.pointerBy(0, 0), queued: queued) }
                return
            }
            if let d = waitingDelta {
                d.dx += Double(dx)
                d.dy += Double(dy)
                merged += 1
                moveLock.unlock()
                return
            }
            let d = Delta(Double(dx), Double(dy))
            waitingDelta = d
            moveLock.unlock()
            queue.async { [self] in
                moveLock.lock()
                if waitingDelta === d { waitingDelta = nil }
                let dx = d.dx, dy = d.dy
                moveLock.unlock()
                run(.pointerBy(Float(dx), Float(dy)), queued: queued)
            }
            return
        default:
            waitingMove = nil
            waitingDelta = nil
            moveLock.unlock()
            queue.async { [self] in run(e, queued: queued) }
        }
    }

    private func run(_ e: Event, queued: TimeInterval) {
        let waited = ProcessInfo.processInfo.systemUptime - queued
        moveLock.lock()
        longestWait = max(longestWait, waited)
        moveLock.unlock()
        do {
            guard let (b, scale) = display() else { return }
            func at(_ x: Float, _ y: Float) -> CGPoint {
                CGPoint(
                    x: b.minX + b.width * CGFloat(min(1, max(0, x))), y: b.minY + b.height * CGFloat(min(1, max(0, y))))
            }
            switch e {
            case .pointerTo(let x, let y):
                fracDeltaX = 0
                fracDeltaY = 0
                move(to: at(x, y))
                onMoved?(last, b)
            case .pointerBy(let dx, let dy):
                guard dx.isFinite && dy.isFinite, scale.isFinite, scale > 0 else { return }
                if dx == 0 && dy == 0 {
                    if let real = CGEvent(source: source)?.location { last = real }
                    fracDeltaX = 0
                    fracDeltaY = 0
                    return
                }
                // From where the pointer really is, when this host hasn't just put it somewhere
                // itself: the first relative movement of a session used to start from the display's
                // corner, and so did the first after anything else had moved the pointer. Between
                // quick movements the running position is kept, so that none of them is lost to
                // an event that hasn't landed yet.
                let now = ProcessInfo.processInfo.systemUptime
                if now - movedAt > 0.3 {
                    if let real = CGEvent(source: source)?.location { last = real }
                    fracDeltaX = 0
                    fracDeltaY = 0
                }
                // Display pixels to logical points, kept on the display, while carrying the
                // logical relative delta on the CGEvent so 3D games / pointer-locked cameras keep
                // consistent sensitivity on 2× Retina displays even at a display edge.
                let scaleD = Double(scale)
                let deltaX = Double(dx) / scaleD
                let deltaY = Double(dy) / scaleD
                guard deltaX.isFinite && deltaY.isFinite else { return }
                let p = CGPoint(x: last.x + CGFloat(deltaX), y: last.y + CGFloat(deltaY))
                let totalX = deltaX + fracDeltaX
                let totalY = deltaY + fracDeltaY
                let stepX = min(100_000.0, max(-100_000.0, totalX.rounded(.towardZero)))
                let stepY = min(100_000.0, max(-100_000.0, totalY.rounded(.towardZero)))
                let remX = totalX - stepX
                let remY = totalY - stepY
                fracDeltaX = remX.isFinite && abs(remX) < 1.0 ? remX : 0
                fracDeltaY = remY.isFinite && abs(remY) < 1.0 ? remY : 0
                move(
                    to: CGPoint(x: min(b.maxX - 1, max(b.minX, p.x)), y: min(b.maxY - 1, max(b.minY, p.y))),
                    delta: (Int64(stepX), Int64(stepY)))
                onMoved?(last, b)
            case .button(let n, let down):
                // 0 left, 1 right, 2 middle, 3 back, 4 forward: macOS numbers its buttons the same
                // way, and posts the side buttons as other-mouse events with that number.
                button(n <= 4 ? CGMouseButton(rawValue: UInt32(n)) ?? .left : .left, down: down)
            case .scroll(let dx, let dy):
                // Positive dy means towards the end of the document, which is a negative wheel delta.
                guard dx.isFinite && dy.isFinite, scale.isFinite, scale > 0 else { return }
                let now = ProcessInfo.processInfo.systemUptime
                if now - lastScrollAt > 0.3 {
                    fracScrollX = 0
                    fracScrollY = 0
                }
                lastScrollAt = now
                let totalY = -Double(dy) / Double(scale) + fracScrollY
                let totalX = -Double(dx) / Double(scale) + fracScrollX
                let stepY = totalY.rounded(.towardZero)
                let stepX = totalX.rounded(.towardZero)
                fracScrollY = totalY - stepY
                fracScrollX = totalX - stepX
                if stepY == 0 && stepX == 0 { return }
                let e = CGEvent(
                    scrollWheelEvent2Source: source, units: .pixel, wheelCount: 2,
                    wheel1: Int32(min(100_000.0, max(-100_000.0, stepY))),
                    wheel2: Int32(min(100_000.0, max(-100_000.0, stepX))),
                    wheel3: 0)
                e?.setIntegerValueField(.scrollWheelEventIsContinuous, value: 1)
                e?.location = last
                post(e)
            case .key(let usage, let down):
                key(usage: usage, down: down)
            case .touch(let phase, let slot, let x, let y):
                // The first finger down is the mouse; other fingers are ignored for now.
                fracDeltaX = 0
                fracDeltaY = 0
                switch phase {
                case 0 where touchSlot == nil:
                    touchSlot = slot
                    move(to: at(x, y))
                    button(.left, down: true)
                case 1 where touchSlot == slot:
                    move(to: at(x, y))
                case 2 where touchSlot == slot:
                    move(to: at(x, y))
                    button(.left, down: false)
                    touchSlot = nil
                default: break
                }
            case .text(let s):
                let text = Array(s.utf16)
                for chunk in stride(from: 0, to: text.count, by: 20).map({ Array(text[$0..<min($0 + 20, text.count)]) }) {
                    for down in [true, false] {
                        let e = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: down)
                        chunk.withUnsafeBufferPointer {
                            e?.keyboardSetUnicodeString(stringLength: chunk.count, unicodeString: $0.baseAddress)
                        }
                        post(e)
                    }
                }
            }
        }
    }

    // MARK: Pen (input type 9, when the core has it)

    /// The pen is in range of the device's screen (hovering or touching).
    private var penNear = false

    /// A pen event: phase 0 down, 1 move in contact, 2 up, 3 hover move, 4 left range. Pressure 0 to 1;
    /// tilt in degrees (−90 to 90, x to the right, y towards the user); twist in degrees.
    /// macOS takes it as mouse events carrying tablet fields, after a proximity event that says a
    /// pen has come near; programs that know tablets read pressure and tilt from them.
    func pen(phase: UInt8, buttons: UInt8, at p: CGPoint, pressure: Float, tiltX: Float, tiltY: Float, twist: Float) {
        moveLock.lock()
        waitingMove = nil
        waitingDelta = nil
        moveLock.unlock()
        queue.async { [self] in
            if phase != 4, !penNear {
                proximity(true, eraser: buttons & 2 != 0)
                penNear = true
            }
            let type: CGEventType
            switch phase {
            case 0: type = .leftMouseDown
            case 1: type = .leftMouseDragged
            case 2: type = .leftMouseUp
            case 3: type = .mouseMoved
            default:
                if penNear { proximity(false, eraser: false) }
                penNear = false
                return
            }
            if phase == 0 { if !pressed.contains(.left) { pressed.append(.left) } }
            if phase == 2 { pressed.removeAll { $0 == .left } }
            last = p
            movedAt = ProcessInfo.processInfo.systemUptime
            guard let e = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: p, mouseButton: .left) else {
                return hostLog("pen: no event for phase \(phase)")
            }
            e.setIntegerValueField(.mouseEventSubtype, value: Int64(CGEventMouseSubtype.tabletPoint.rawValue))
            e.setDoubleValueField(.mouseEventPressure, value: Double(phase == 2 || phase == 3 ? 0 : pressure))
            e.setDoubleValueField(.tabletEventPointPressure, value: Double(phase == 2 || phase == 3 ? 0 : pressure))
            // Tilt as macOS has it: −1 to 1 for −90 to 90 degrees.
            e.setDoubleValueField(.tabletEventTiltX, value: Double(max(-90, min(90, tiltX)) / 90))
            e.setDoubleValueField(.tabletEventTiltY, value: Double(max(-90, min(90, tiltY)) / 90))
            e.setDoubleValueField(.tabletEventRotation, value: Double(twist))
            e.setIntegerValueField(.tabletEventPointButtons, value: Int64(phase == 0 || phase == 1 ? 1 : 0) | Int64(buttons & 1 != 0 ? 2 : 0))
            e.setIntegerValueField(.tabletEventDeviceID, value: 1)
            post(e)
        }
    }

    /// A pen event with its place as fractions of the device's display.
    func penAt(phase: UInt8, buttons: UInt8, x: Float, y: Float, pressure: Float, tiltX: Float, tiltY: Float, twist: Float) {
        guard let (b, _) = display() else { return }
        let p = CGPoint(x: b.minX + b.width * CGFloat(min(1, max(0, x))), y: b.minY + b.height * CGFloat(min(1, max(0, y))))
        HostInput.wake()
        pen(phase: phase, buttons: buttons, at: p, pressure: pressure, tiltX: tiltX, tiltY: tiltY, twist: twist)
    }

    private func proximity(_ near: Bool, eraser: Bool) {
        guard let e = CGEvent(source: source) else { return }
        e.type = .tabletProximity
        e.setIntegerValueField(.tabletProximityEventEnterProximity, value: near ? 1 : 0)
        e.setIntegerValueField(.tabletProximityEventDeviceID, value: 1)
        e.setIntegerValueField(.tabletProximityEventPointerType, value: eraser ? 3 : 1)  // 1 pen, 3 eraser
        e.setIntegerValueField(.tabletProximityEventCapabilityMask, value: 0x0400 | 0x0040 | 0x0020 | 0x0080)  // pressure, tilt x/y, rotation
        e.setIntegerValueField(.tabletProximityEventSystemTabletID, value: 1)
        post(e)
    }

    private func move(to p: CGPoint, delta: (Int64, Int64)? = nil) {
        last = p
        movedAt = ProcessInfo.processInfo.systemUptime
        let type: CGEventType =
            pressed.contains(.left)
            ? .leftMouseDragged
            : pressed.contains(.right) ? .rightMouseDragged : pressed.isEmpty ? .mouseMoved : .otherMouseDragged
        let e = mouse(type, p, button: pressed.first ?? .left)
        if let delta {
            e?.setIntegerValueField(.mouseEventDeltaX, value: delta.0)
            e?.setIntegerValueField(.mouseEventDeltaY, value: delta.1)
        }
        post(e)
    }

    private func button(_ button: CGMouseButton, down: Bool) {
        var count = 1
        if down {
            let now = ProcessInfo.processInfo.systemUptime
            if let l = lastDown, l.button == button, now - l.time < doubleClickInterval,
                abs(l.at.x - last.x) < 5, abs(l.at.y - last.y) < 5
            {
                count = l.count + 1
            }
            lastDown = (button, last, now, count)
            if !pressed.contains(button) { pressed.append(button) }
        } else {
            count = lastDown?.button == button ? lastDown!.count : 1
            pressed.removeAll { $0 == button }
        }
        let type: CGEventType =
            switch (button, down) {
            case (.left, true): .leftMouseDown
            case (.left, false): .leftMouseUp
            case (.right, true): .rightMouseDown
            case (.right, false): .rightMouseUp
            case (_, true): .otherMouseDown
            case (_, false): .otherMouseUp
            }
        let e = mouse(type, last, button: button)
        e?.setIntegerValueField(.mouseEventClickState, value: Int64(count))
        post(e)
    }

    private func mouse(_ type: CGEventType, _ p: CGPoint, button: CGMouseButton) -> CGEvent? {
        let e = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: p, mouseButton: button)
        e?.flags = modifiers
        return e
    }

    private func post(_ e: CGEvent?) { e?.post(tap: .cghidEventTap) }

    private func key(usage: UInt16, down: Bool) {
        guard let code = HostInput.keys[usage] else { return }
        if let flag = HostInput.modifierFlags[usage] {
            if down { modifiers.insert(flag) } else { modifiers.remove(flag) }
            let e = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down)
            e?.type = .flagsChanged
            e?.flags = modifiers
            post(e)
            return
        }
        let e = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down)
        e?.flags = modifiers
        post(e)
    }

    /// Let go of held buttons and modifiers when the client leaves.
    func release() {
        moveLock.lock()
        waitingMove = nil
        waitingDelta = nil
        moveLock.unlock()
        queue.async { [self] in
            for b in pressed {
                post(mouse(b == .left ? .leftMouseUp : b == .right ? .rightMouseUp : .otherMouseUp, last, button: b))
            }
            pressed = []
            touchSlot = nil
            fracDeltaX = 0
            fracDeltaY = 0
            fracScrollX = 0
            fracScrollY = 0
            lastScrollAt = 0
            if !modifiers.isEmpty {
                modifiers = []
                let e = CGEvent(source: source)
                e?.type = .flagsChanged
                e?.flags = []
                post(e)
            }
        }
    }
}
