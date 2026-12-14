// Game controllers (docs/PROTOCOL.md, "Game controllers"): what is plugged in or paired with
// this device is sent to a computer that lists "gamepad", in XInput's terms. Started by the
// session while it streams; each controller gets a pad number from 0 to 3.
import Foundation
import GameController
#if canImport(CoreHaptics)
import CoreHaptics
#endif

final class Gamepads {
    /// What `send` is given: pad, flags (bit 0 connected), buttons, triggers, sticks (up and right positive).
    typealias Send = (_ pad: UInt8, _ flags: UInt8, _ buttons: UInt16, _ lt: Float, _ rt: Float, _ lx: Float, _ ly: Float, _ rx: Float, _ ry: Float) -> Bool

    struct State: Equatable {
        var buttons: UInt16 = 0
        var lt: Float = 0, rt: Float = 0, lx: Float = 0, ly: Float = 0, rx: Float = 0, ry: Float = 0
        var neutral: Bool { self == State() }
    }

    /// Print what would be sent, and whether the computer takes it (for tests).
    static var debug = false

    private let wanted: () -> Bool
    private let send: Send
    private var pads: [ObjectIdentifier: (controller: GCController, pad: UInt8)] = [:]
    private var last: [UInt8: State] = [:]
    private var observers: [NSObjectProtocol] = []
    private var timer: Timer?
    private var ownership: UUID?
    #if canImport(CoreHaptics)
    private var rumbles: [UInt8: ControllerRumble] = [:]
    #endif

    /// `wanted`: whether the computer lists "gamepad". Called on the main thread.
    init(wanted: @escaping () -> Bool, send: @escaping Send) {
        self.wanted = wanted
        self.send = send
    }

    func start() {
        guard ownership == nil else { return }
        let owner = UUID()
        ownership = owner
        let center = NotificationCenter.default
        observers = [
            center.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) { [weak self] n in
                if self?.ownership == owner, let c = n.object as? GCController { self?.add(c) }
            },
            center.addObserver(forName: .GCControllerDidDisconnect, object: nil, queue: .main) { [weak self] n in
                if self?.ownership == owner, let c = n.object as? GCController { self?.remove(c) }
            },
        ]
        GCController.controllers().forEach(add)
        let t = Timer(timeInterval: 0.1, repeats: true) { [weak self] _ in self?.repeatNonNeutral() }
        RunLoop.main.add(t, forMode: .common)
        timer = t
    }

    func stop() {
        ownership = nil
        observers.forEach(NotificationCenter.default.removeObserver)
        observers = []
        timer?.invalidate()
        timer = nil
        for (_, entry) in pads {
            entry.controller.extendedGamepad?.valueChangedHandler = nil
            emit(entry.pad, connected: false, State())
        }
        pads = [:]
        last = [:]
        #if canImport(CoreHaptics)
        rumbles.values.forEach { $0.stop() }
        rumbles = [:]
        #endif
    }

    private func add(_ c: GCController) {
        guard let owner = ownership, pads[ObjectIdentifier(c)] == nil, let gamepad = c.extendedGamepad else { return }
        let used = Set(pads.values.map(\.pad))
        guard let pad = (UInt8(0)..<4).first(where: { !used.contains($0) }) else { return }
        pads[ObjectIdentifier(c)] = (c, pad)
        gamepad.valueChangedHandler = { [weak self, weak c] g, _ in
            guard let self, ownership == owner, let c, pads[ObjectIdentifier(c)]?.pad == pad else { return }
            changed(pad, Self.state(of: g))
        }
        emit(pad, connected: true, Self.state(of: gamepad))
    }

    private func remove(_ c: GCController) {
        guard let entry = pads.removeValue(forKey: ObjectIdentifier(c)) else { return }
        c.extendedGamepad?.valueChangedHandler = nil
        emit(entry.pad, connected: false, State())
        last[entry.pad] = nil
        #if canImport(CoreHaptics)
        rumbles.removeValue(forKey: entry.pad)?.stop()
        #endif
    }

    func rumble(pad: UInt8, large: UInt8, small: UInt8) {
        #if canImport(CoreHaptics)
        DispatchQueue.main.async { [weak self] in
            guard let self, self.ownership != nil else { return }
            guard let entry = self.pads.values.first(where: { $0.pad == pad }) else { return }
            let sink = self.rumbles[pad] ?? {
                guard let created = ControllerRumble(controller: entry.controller) else { return nil }
                self.rumbles[pad] = created
                return created
            }()
            sink?.set(large: large, small: small)
        }
        #endif
    }

    private func changed(_ pad: UInt8, _ s: State) {
        guard last[pad] != s else { return }
        emit(pad, connected: true, s)
    }

    private func repeatNonNeutral() {
        for (pad, s) in last where !s.neutral { emit(pad, connected: true, s) }
    }

    private func emit(_ pad: UInt8, connected: Bool, _ s: State) {
        last[pad] = connected ? s : nil
        let sent = wanted() && send(pad, connected ? 1 : 0, s.buttons, s.lt, s.rt, s.lx, s.ly, s.rx, s.ry)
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
            buttons: b, lt: g.leftTrigger.value, rt: g.rightTrigger.value,
            lx: g.leftThumbstick.xAxis.value, ly: g.leftThumbstick.yAxis.value,
            rx: g.rightThumbstick.xAxis.value, ry: g.rightThumbstick.yAxis.value)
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
