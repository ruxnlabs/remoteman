// Game controllers (docs/PROTOCOL.md, "Game controllers"): what is plugged in or paired with
// this device is sent to a computer that lists "gamepad", in XInput's terms. Started by the
// session while it streams; each controller gets a pad number from 0 to 3.
// All controller callbacks, quantization, analog coalescing, and rumble watchdogs run on a
// dedicated user-interactive queue so gamepad I/O never blocks or wakes the main thread.
import Foundation
import GameController
#if canImport(CoreHaptics)
import CoreHaptics
#endif

final class Gamepads {
    /// What `send` is given: pad, flags (bit 0 connected), buttons, triggers, sticks (up and right positive).
    typealias Send = (_ pad: UInt8, _ flags: UInt8, _ buttons: UInt16, _ lt: Float, _ rt: Float, _ lx: Float, _ ly: Float, _ rx: Float, _ ry: Float) -> Bool

    /// Quantized controller state matching XInput wire precision (`Int16` sticks, `UInt8` triggers).
    /// Quantizing before diffing suppresses sub-LSB ADC noise floods.
    struct State: Equatable {
        var buttons: UInt16 = 0
        var lt: UInt8 = 0
        var rt: UInt8 = 0
        var lx: Int16 = 0
        var ly: Int16 = 0
        var rx: Int16 = 0
        var ry: Int16 = 0
        var neutral: Bool { self == State() }

        static func quantizeTrigger(_ v: Float) -> UInt8 {
            guard v.isFinite else { return 0 }
            let clamped = min(1.0, max(0.0, v))
            return UInt8((clamped * 255.0).rounded())
        }

        static func quantizeStick(_ v: Float) -> Int16 {
            guard v.isFinite else { return 0 }
            let clamped = min(1.0, max(-1.0, v))
            return Int16((clamped * 32767.0).rounded())
        }
    }

    /// Print what would be sent, and whether the computer takes it (for tests).
    static var debug = false

    private static let rumbleWatchdogSeconds: TimeInterval = 3.0

    private let queue = DispatchQueue(label: "remoteman.gamepad", qos: .userInteractive)
    private let wanted: () -> Bool
    private let send: Send
    private var pads: [ObjectIdentifier: (controller: GCController, pad: UInt8)] = [:]
    private var last: [UInt8: State] = [:]
    private var pending: [UInt8: State] = [:]
    private var lastSentNs: [UInt8: UInt64] = [:]
    private var flushScheduled: Set<UInt8> = []
    private var rttUs: UInt64 = 0
    private var observers: [NSObjectProtocol] = []
    private var repeatTimer: DispatchSourceTimer?
    private var ownership: UUID?
    #if canImport(CoreHaptics)
    private var rumbles: [UInt8: ControllerRumble] = [:]
    private var rumbleWatchdogs: [UInt8: DispatchWorkItem] = [:]
    #endif

    /// Coalesce analog-only updates at 4 ms (250 Hz) on WAN and 2 ms (500 Hz) on LAN.
    private var analogCoalesceNs: UInt64 {
        rttUs >= 8_000 ? 4_000_000 : 2_000_000
    }

    /// `wanted`: whether the computer lists "gamepad" (must be safe to call off the main thread).
    init(wanted: @escaping () -> Bool, send: @escaping Send) {
        self.wanted = wanted
        self.send = send
    }

    deinit {
        stop()
    }

    func setRoundTripUs(_ rttUs: UInt64) {
        queue.async { [weak self] in
            self?.rttUs = rttUs
        }
    }

    func start() {
        let existing = GCController.controllers()
        var startedOwner: UUID?
        queue.sync {
            guard ownership == nil else { return }
            let owner = UUID()
            ownership = owner
            startedOwner = owner
            for c in existing { addLocked(c, owner: owner) }
            let timer = DispatchSource.makeTimerSource(queue: queue)
            timer.schedule(deadline: .now() + .milliseconds(100), repeating: .milliseconds(100), leeway: .milliseconds(10))
            timer.setEventHandler { [weak self] in
                guard let self, self.ownership == owner else { return }
                self.repeatNonNeutralLocked()
            }
            timer.resume()
            repeatTimer = timer
        }
        guard let owner = startedOwner else { return }
        let center = NotificationCenter.default
        observers = [
            center.addObserver(forName: .GCControllerDidConnect, object: nil, queue: nil) { [weak self] n in
                guard let self, let c = n.object as? GCController else { return }
                self.queue.async { [weak self] in
                    guard let self, self.ownership == owner else { return }
                    self.addLocked(c, owner: owner)
                }
            },
            center.addObserver(forName: .GCControllerDidDisconnect, object: nil, queue: nil) { [weak self] n in
                guard let self, let c = n.object as? GCController else { return }
                self.queue.async { [weak self] in
                    guard let self, self.ownership == owner else { return }
                    self.removeLocked(c)
                }
            },
        ]
    }

    func stop() {
        let obs = observers
        observers = []
        obs.forEach(NotificationCenter.default.removeObserver)
        queue.sync {
            guard ownership != nil || !pads.isEmpty || repeatTimer != nil else { return }
            ownership = nil
            repeatTimer?.cancel()
            repeatTimer = nil
            pending.removeAll()
            flushScheduled.removeAll()
            lastSentNs.removeAll()
            for (_, entry) in pads {
                entry.controller.extendedGamepad?.valueChangedHandler = nil
                emitLocked(entry.pad, connected: false, State())
            }
            pads.removeAll()
            last.removeAll()
            #if canImport(CoreHaptics)
            rumbleWatchdogs.values.forEach { $0.cancel() }
            rumbleWatchdogs.removeAll()
            rumbles.values.forEach { $0.stop() }
            rumbles.removeAll()
            #endif
        }
    }

    private func addLocked(_ c: GCController, owner: UUID) {
        guard ownership == owner, pads[ObjectIdentifier(c)] == nil, let gamepad = c.extendedGamepad else { return }
        let used = Set(pads.values.map(\.pad))
        guard let pad = (UInt8(0)..<4).first(where: { !used.contains($0) }) else { return }
        c.handlerQueue = queue
        pads[ObjectIdentifier(c)] = (c, pad)
        let controllerKey = ObjectIdentifier(c)
        gamepad.valueChangedHandler = { [weak self] g, _ in
            guard let self, self.ownership == owner, self.pads[controllerKey]?.pad == pad else { return }
            self.changedLocked(pad, Self.state(of: g), owner: owner)
        }
        pending[pad] = nil
        emitLocked(pad, connected: true, Self.state(of: gamepad))
    }

    private func removeLocked(_ c: GCController) {
        guard let entry = pads.removeValue(forKey: ObjectIdentifier(c)) else { return }
        c.extendedGamepad?.valueChangedHandler = nil
        pending[entry.pad] = nil
        flushScheduled.remove(entry.pad)
        lastSentNs[entry.pad] = nil
        emitLocked(entry.pad, connected: false, State())
        last[entry.pad] = nil
        #if canImport(CoreHaptics)
        rumbleWatchdogs.removeValue(forKey: entry.pad)?.cancel()
        rumbles.removeValue(forKey: entry.pad)?.stop()
        #endif
    }

    func rumble(pad: UInt8, large: UInt8, small: UInt8) {
        #if canImport(CoreHaptics)
        queue.async { [weak self] in
            guard let self, let owner = self.ownership else { return }
            guard let entry = self.pads.values.first(where: { $0.pad == pad }) else { return }
            let sink = self.rumbles[pad] ?? {
                guard let created = ControllerRumble(controller: entry.controller) else { return nil }
                self.rumbles[pad] = created
                return created
            }()
            self.rumbleWatchdogs.removeValue(forKey: pad)?.cancel()
            sink?.set(large: large, small: small)
            if large > 0 || small > 0 {
                let watchdog = DispatchWorkItem { [weak self] in
                    guard let self, self.ownership == owner else { return }
                    self.rumbleWatchdogs[pad] = nil
                    self.rumbles[pad]?.set(large: 0, small: 0)
                }
                self.rumbleWatchdogs[pad] = watchdog
                self.queue.asyncAfter(deadline: .now() + Self.rumbleWatchdogSeconds, execute: watchdog)
            }
        }
        #endif
    }

    private func changedLocked(_ pad: UInt8, _ s: State, owner: UUID) {
        let effective = pending[pad] ?? last[pad]
        guard effective != s else { return }

        // Flush immediately (0 us wait) on any button edge so press/release latency adds 0 ms.
        let buttonEdge = (last[pad]?.buttons ?? 0) != s.buttons
        if buttonEdge {
            pending[pad] = nil
            emitLocked(pad, connected: true, s)
            return
        }

        // Analog-only change: if it returned to the last transmitted state before the flush fired,
        // drop the pending update.
        if last[pad] == s {
            pending[pad] = nil
            return
        }

        let now = DispatchTime.now().uptimeNanoseconds
        let interval = analogCoalesceNs
        let prev = lastSentNs[pad] ?? 0
        if prev == 0 || now < prev || now &- prev >= interval {
            pending[pad] = nil
            emitLocked(pad, connected: true, s)
        } else {
            pending[pad] = s
            if flushScheduled.insert(pad).inserted {
                let deadline = prev &+ interval
                queue.asyncAfter(deadline: DispatchTime(uptimeNanoseconds: deadline)) { [weak self] in
                    guard let self, self.ownership == owner else { return }
                    self.flushScheduled.remove(pad)
                    guard let next = self.pending.removeValue(forKey: pad), self.last[pad] != next else { return }
                    self.emitLocked(pad, connected: true, next)
                }
            }
        }
    }

    private func repeatNonNeutralLocked() {
        for (pad, queued) in pending {
            pending[pad] = nil
            if last[pad] != queued {
                emitLocked(pad, connected: true, queued)
            }
        }
        for (pad, s) in last where !s.neutral {
            emitLocked(pad, connected: true, s)
        }
    }

    private func emitLocked(_ pad: UInt8, connected: Bool, _ s: State) {
        last[pad] = connected ? s : nil
        lastSentNs[pad] = DispatchTime.now().uptimeNanoseconds
        let lt = Float(s.lt) / 255.0
        let rt = Float(s.rt) / 255.0
        let lx = Float(s.lx) / 32767.0
        let ly = Float(s.ly) / 32767.0
        let rx = Float(s.rx) / 32767.0
        let ry = Float(s.ry) / 32767.0
        let sent = wanted() && send(pad, connected ? 1 : 0, s.buttons, lt, rt, lx, ly, rx, ry)
        if Self.debug {
            print("remoteman: gamepad \(pad) \(connected ? "state" : "gone") buttons \(String(s.buttons, radix: 16)): \(sent ? "sent" : "not sent (the computer has no gamepad)")")
        }
    }

    private static func state(of g: GCExtendedGamepad) -> State {
        var b: UInt16 = 0
        func set(_ on: Bool, _ bit: UInt16) { if on { b |= bit } }
        set(g.dpad.up.isPressed, 0x0001)
        set(g.dpad.down.isPressed, 0x0002)
        set(g.dpad.left.isPressed, 0x0004)
        set(g.dpad.right.isPressed, 0x0008)
        set(g.buttonMenu.isPressed, 0x0010)
        set(g.buttonOptions?.isPressed ?? false, 0x0020)
        set(g.leftThumbstickButton?.isPressed ?? false, 0x0040)
        set(g.rightThumbstickButton?.isPressed ?? false, 0x0080)
        set(g.leftShoulder.isPressed, 0x0100)
        set(g.rightShoulder.isPressed, 0x0200)
        set(g.buttonHome?.isPressed ?? false, 0x0400)
        set(g.buttonA.isPressed, 0x1000)
        set(g.buttonB.isPressed, 0x2000)
        set(g.buttonX.isPressed, 0x4000)
        set(g.buttonY.isPressed, 0x8000)
        // GameController's sticks are already up and right positive, as the core wants them.
        return State(
            buttons: b,
            lt: State.quantizeTrigger(g.leftTrigger.value),
            rt: State.quantizeTrigger(g.rightTrigger.value),
            lx: State.quantizeStick(g.leftThumbstick.xAxis.value),
            ly: State.quantizeStick(g.leftThumbstick.yAxis.value),
            rx: State.quantizeStick(g.rightThumbstick.xAxis.value),
            ry: State.quantizeStick(g.rightThumbstick.yAxis.value)
        )
    }
}

#if canImport(CoreHaptics)
private final class ControllerRumble {
    private struct Channel {
        let engine: CHHapticEngine
        let player: CHHapticAdvancedPatternPlayer
        var running = false
        var lastLevel: UInt8 = 0

        init?(engine: CHHapticEngine, sharpness: Float) {
            self.engine = engine
            let event = CHHapticEvent(
                eventType: .hapticContinuous,
                parameters: [
                    CHHapticEventParameter(parameterID: .hapticIntensity, value: 1.0),
                    CHHapticEventParameter(parameterID: .hapticSharpness, value: sharpness),
                ],
                relativeTime: 0,
                duration: 60)
            guard let pattern = try? CHHapticPattern(events: [event], parameters: []),
                  let player = try? engine.makeAdvancedPlayer(with: pattern)
            else { return nil }
            player.loopEnabled = true
            self.player = player
        }

        mutating func set(_ level: UInt8) {
            guard level != lastLevel else { return }
            lastLevel = level
            if level == 0 {
                if running {
                    try? player.stop(atTime: CHHapticTimeImmediate)
                    running = false
                }
                return
            }
            try? engine.start()
            if !running {
                try? player.start(atTime: CHHapticTimeImmediate)
                running = true
            }
            let param = CHHapticDynamicParameter(
                parameterID: .hapticIntensityControl,
                value: Float(level) / 255.0,
                relativeTime: 0)
            try? player.sendParameters([param], atTime: CHHapticTimeImmediate)
        }

        mutating func stop() {
            if running {
                try? player.stop(atTime: CHHapticTimeImmediate)
                running = false
            }
            lastLevel = 0
        }
    }

    private var engines: [CHHapticEngine] = []
    private var left: Channel?
    private var right: Channel?

    init?(controller: GCController) {
        guard let haptics = controller.haptics else { return nil }
        let localities = haptics.supportedLocalities
        if localities.contains(.leftHandle) && localities.contains(.rightHandle),
           let le = haptics.createEngine(withLocality: .leftHandle),
           let re = haptics.createEngine(withLocality: .rightHandle)
        {
            engines = [le, re]
            left = Channel(engine: le, sharpness: 0.2)
            right = Channel(engine: re, sharpness: 0.85)
        } else {
            let loc: GCHapticsLocality = localities.contains(.handles) ? .handles : .default
            guard let shared = haptics.createEngine(withLocality: loc) else { return nil }
            engines = [shared]
            left = Channel(engine: shared, sharpness: 0.2)
            right = Channel(engine: shared, sharpness: 0.85)
        }
        guard left != nil || right != nil else { return nil }
        for e in engines {
            e.isAutoShutdownEnabled = true
        }
    }

    func set(large: UInt8, small: UInt8) {
        left?.set(large)
        right?.set(small)
    }

    func stop() {
        left?.stop()
        right?.stop()
        engines.forEach { $0.stop() }
        engines = []
    }
}
#endif
