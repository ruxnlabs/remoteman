// Compile with the same live Swift sources as apple/Tests/gaming-session/main.swift.
// RM_CURSOR_TIMING=1 cursor-feedback --synthetic > synthetic.log
import Foundation

// Pass the actual Swift summaries and details through the direct log reader.
// A 24 ms gap with input, a 40 ms break in input, and one constructed
// pre/post distance on the same ID. All timestamps and positions are synthetic.
if CommandLine.arguments.dropFirst().elementsEqual(["--synthetic"]) {
    precondition(ProcessInfo.processInfo.environment["RM_CURSOR_TIMING"] == "1")
    print("SYNTHETIC direct capture, simulated presentation and Windows feedback")
    print("remoteman: capture prediction=true mice=1 click=true local=true captured=true direct=true abba=false stable=true shadow=false t_s=1.000000")
    let paths = VideoRenderer.CursorBatches()
    var timing = VideoRenderer.CursorTiming()
    var shown = VideoRenderer.CursorPresentation()
    var model = CursorPrediction(stable: true)
    var anchor: UInt64 = 1_000_000_000
    model.confirm(x: 0.25, y: 0.5, visible: true, motion: 0, width: 1100, height: 720, now: anchor)
    for i in 1...120 {
        let ns = UInt64(1000 + i * 4 + (i > 80 ? 40 : 0)) * 1_000_000
        let motion = UInt64(i + (i > 61 ? 2 : 0))
        model.move(dx: 1, dy: 0, motion: motion, now: ns, inputNs: ns)
        let predicted = model.position(now: ns)!
        let point = SIMD2(predicted.x, predicted.y)
        timing.probes.input.offer(ns)
        paths.sent(i == 22 ? .busy : (i == 23 ? nil : .direct), at: ns, raw: true,
                   anchorNs: anchor, switched: false, reversed: false)
        if !(20..<25).contains(i) {
            let time = Double(ns + 2_000_000) / 1e9
            let start = ns - (i == 25 ? 18_000_000 : 100_000)
            timing.probes.drawable.offer(.init(start: start, end: ns, failed: false))
            timing.presented(at: time, generation: timing.generation, inputNs: ns, motionNs: ns,
                             receivedNs: ns, firstNs: ns, hotspot: point, epoch: 1,
                             width: 1100, height: 720, motionID: motion)
            shown.presented(at: time, motion: motion, visible: true, x: point.x, y: point.y,
                            hotX: 0, hotY: 0, width: 1100, height: 720)
        }
        if i == 61 {
            let id = motion + 1
            model.markClick(id: id)
            let meta = VideoRenderer.CursorPresentation.Context(sentNs: ns + 3_000_000, anchorNs: anchor,
                oldestNs: model.oldestPendingNs, pending: model.pendingCount, modelGapPx: model.modelGapPx, raw: true)
            shown.press(id: id, at: Double(ns + 2_500_000) / 1e9, motion: model.displayedMotion,
                        predicted: point, shadow: nil, width: 1100, height: 720, context: meta)
            let after = point + SIMD2<Float>(49, 12) / SIMD2(1100, 720)
            let receipt = CoreClient.CursorClick(["click": id, "motion": motion, "x": after.x,
                "y": after.y, "before": [point.x, point.y]], receivedNs: ns + 5_000_000)!
            shown.receipt(id: receipt.id, motion: receipt.motion, x: receipt.point.x, y: receipt.point.y,
                          before: receipt.before, receivedNs: receipt.receivedNs)
        }
        anchor = ns + 3_500_000
        model.confirm(x: point.x, y: point.y, visible: true, motion: motion, width: 1100, height: 720, now: anchor)
    }
    let counts = paths.take(), samples = timing.finish(), clicks = shown.finish()
    let cadence = VideoRenderer.CursorTiming.Cadence(samples, offered: counts.raw)
    precondition(cadence.stalls.count == 1 && cadence.duration.maximum == 24 && cadence.pause.count == 1)
    precondition(clicks.rows.count == 1 && clicks.rows[0].gap == 0 && clicks.rows[0].shownBefore == 0)
    samples.report(batches: counts, direct: true)
    clicks.report()
    counts.report()
    exit(0)
}

let suite = "cursor-test-" + UUID().uuidString
let defaults = UserDefaults(suiteName: suite)!
let standard = VideoRenderer.CursorOptions([:])
let play = VideoRenderer.CursorOptions([
    "RM_CURSOR_PREDICT":"1", "RM_CURSOR_ADAPT":"1", "RM_CURSOR_QUALITY":"1",
    "RM_CURSOR_STABLE":"1", "RM_CURSOR_DIRECT":"1", "RM_CURSOR_TIMING":"0",
    "RM_CURSOR_ABBA":"0", "RM_CURSOR_SHADOW":"0"
])
precondition(standard == play && standard.predict && standard.direct && standard.stable)
precondition(standard.adaptive && standard.quality && !standard.timing && !standard.crossover && !standard.shadow)
let off = VideoRenderer.CursorOptions(["RM_CURSOR_PREDICT":"0", "RM_CURSOR_DIRECT":"0", "RM_CURSOR_STABLE":"0"])
precondition(!off.predict && !off.direct && !off.stable)
precondition(!VideoRenderer.CursorOptions(["RM_CURSOR_QUALITY":"0"]).stable)
precondition(InputSettings.captureEnabled(in: defaults))
defaults.set(false, forKey: InputSettings.capturedKey)
precondition(!InputSettings.captureEnabled(in: defaults))
defaults.removeObject(forKey: InputSettings.capturedKey)
print("PASS default captured cursor matches the direct profile, honors opt-outs and leaves diagnostics off")

let profile = ["RM_CURSOR_PREDICT":"1", "RM_CURSOR_TIMING":"1", "RM_CURSOR_ABBA":"0", "RM_CURSOR_DIRECT":"1"]
let initial = defaults.volatileDomain(forName: UserDefaults.argumentDomain)
for key in profile.keys {
    var env = profile
    env[key] = nil
    InputSettings.prepareCursorTest(env, defaults: defaults)
    precondition(NSDictionary(dictionary: defaults.volatileDomain(forName: UserDefaults.argumentDomain)).isEqual(to: initial))
}
InputSettings.prepareCursorTest(profile, defaults: defaults)
precondition(defaults.bool(forKey: InputSettings.localPointerKey) && defaults.bool(forKey: InputSettings.capturedKey))
precondition(defaults.persistentDomain(forName: suite)?.isEmpty != false)
defaults.setVolatileDomain(initial, forName: UserDefaults.argumentDomain)
InputSettings.prepareCursorTest(["RM_CURSOR_PREDICT":"1", "RM_CURSOR_ABBA":"1", "RM_CURSOR_TIMING":"1"], defaults: defaults)
precondition(defaults.bool(forKey: InputSettings.capturedKey))
defaults.setVolatileDomain(initial, forName: UserDefaults.argumentDomain)
print("PASS continuous direct profile, W9 compatibility, no persistent changes")

let inbox = CursorInbox()
var tasks = 0
for i in 0..<1000 {
    if inbox.offer((Float(i) / 1000, 0.25, true, UInt64(i))) { tasks += 1 }
}
precondition(tasks == 1)
let last = inbox.take()!.position
precondition(last.x == 0.999 && last.y == 0.25 && last.visible && last.motion == 999)
precondition(inbox.take() == nil)
precondition(inbox.offer((0.2, 0.3, true, 1000)))
precondition(!inbox.offer((0.1, 0.4, false, 1001)))
precondition(!inbox.take()!.position.visible)
precondition(inbox.offer((0.4, 0.6, false, nil)))
precondition(!inbox.offer((0.5, 0.7, true, 1002)))
let next = CursorInbox()
precondition(next.take() == nil)
precondition(next.offer((0.3, 0.6, true, 1003)))
let shown = inbox.take()!
precondition(shown.position.visible && shown.reset && shown.position.motion == 1002)
precondition(next.take()?.position.motion == 1003)
print("cursor-feedback: 1,000 pending reports, one drain with the final position. Hide, redisplay and stream change passed.")

var wire: [String: Any] = ["click": UInt64(3), "motion": UInt64(2), "x": 0.6, "y": 0.4]
precondition(CoreClient.CursorClick(wire)!.before == nil)
for invalid in [[0.5], [0.2, 1.0], [-0.1, 0.2], [Double.nan, 0.3]] {
    wire["before"] = invalid
    precondition(CoreClient.CursorClick(wire)!.before == nil)
}
wire["before"] = [0.5, 0.25]
let click = CoreClient.CursorClick(wire, receivedNs: 10)!
precondition(click.before == SIMD2(0.5, 0.25))
for (visible, motion, time, valid): (Bool, UInt64?, UInt64, Bool) in [
    (true, 2, 11, true), (true, 2, 9, false), (true, 2, 80_000_011, false),
    (false, 2, 11, false), (true, 4, 11, false), (true, nil, 11, false)
] {
    inbox.awaiting = click
    precondition(inbox.nextAfterClick(visible: visible, motion: motion, at: time) == (valid ? 3 : nil))
    precondition(inbox.nextAfterClick(visible: true, motion: 2, at: 12) == nil)
}
precondition(inbox.offer((0.2, 0.3, true, 3), receivedNs: 10))
precondition(!inbox.offer((0.3, 0.3, true, 4), receivedNs: 22))
precondition(inbox.take()?.receivedNs == 22)
print("PASS legacy receipt, optional before point, first same-motion feedback only, latest arrival timestamp")

// Optional second half of remoteman-core's cursor_swift_loopback test.
if CommandLine.arguments.count == 3 {
    let received = DispatchSemaphore(value: 0)
    let reports = CursorInbox()
    let clicked = DispatchSemaphore(value: 0)
    let lock = NSLock()
    var receipts: [CoreClient.CursorClick] = []
    let config = CoreClient.Config(host: CommandLine.arguments[1], stateDir: CommandLine.arguments[2],
                                   name: "test", pair: true, width: 640, height: 480,
                                   scale: 1, refresh: 60, decoders: "hevc")
    let client = try CoreClient.connect(config, attempt: CoreClient.Attempt()) { client in
        client.onCursorShape = { _, _, _ in }
        client.onCursorClick = { sample in
            lock.withLock { receipts.append(sample) }
            clicked.signal()
        }
        client.onCursorAt = { x, y, visible, motion in
            if reports.offer((x, y, visible, motion)) { received.signal() }
        }
    }
    defer { client.close() }
    let session = ViewerSession()
    let view = ViewerView(session: session)
    defer { withExtendedLifetime(view) {} }
    let renderer = session.renderer!
    renderer.measureInputs(true)
    let raw = RawMouse()
    raw.start(client, redraw: {}, output: renderer)
    defer { raw.stop() }
    var pressTimes: [UInt64: Double] = [:]
    var cursor = CursorPrediction()
    func confirm(_ x: Float, motion: UInt64, sent: UInt64? = nil) {
        precondition(received.wait(timeout: .now() + 3) == .success)
        let report = reports.take()!.position
        precondition(report.visible && report.motion == motion && report.x * 640 == x && report.y == 0.5)
        let now = (sent ?? motion * 1_000_000) + 500_000
        cursor.confirm(x: report.x, y: report.y, visible: report.visible, motion: report.motion,
                       width: 640, height: 480, now: now)
        precondition(cursor.anchored && cursor.position(now: now) == nil)
    }
    confirm(320, motion: 0)
    for (down, dx, x, order) in [(true, Float(8), Float(328), UInt64(2)), (false, -8, 320, 5)] {
        client.key(usage: 4, down: down)
        let id = client.trackedPointerBy(dx: dx, dy: 0)
        precondition(id == order)
        cursor.move(dx: dx, dy: 0, motion: id, now: id * 1_000_000)
        precondition(cursor.position(now: id * 1_000_000)!.x * 640 == x)
        if down {
            // This mouse has no prediction anchor yet. It should still
            // request one receipt and send exactly one down at position 3.
            let start = ProcessInfo.processInfo.systemUptime
            raw.button(0, down: true, to: client, at: start)
            pressTimes[3] = start
            cursor.markClick(id: 3)
        } else { client.button(0, down: false) }
        confirm(x, motion: id)
    }
    print("PASS Swift to QUIC: 320 -> 328 (press, ID 2) -> 320 (release, ID 5)")

    // The test desktop doubles larger steps. Use a synthetic 1 kHz send
    // clock to keep the gain independent of test machine scheduling.
    for i in 0...10 {
        let forward = i.isMultiple(of: 2)
        let dx: Float = forward ? 10 : -10
        let x: Float = forward ? 340 : 320
        let id = client.trackedPointerBy(dx: dx, dy: 0)
        let sent = UInt64(6 + i) * 1_000_000
        cursor.move(dx: dx, dy: 0, motion: id, now: sent)
        if i >= 6 {
            let predicted = cursor.position(now: sent)!.x * 640
            precondition(abs(predicted - x) < 0.001)
        }
        if i == 8 {
            let start = ProcessInfo.processInfo.systemUptime
            let click = client.trackedButton(0)
            renderer.noteButton(click, at: start)
            pressTimes[click] = start
            precondition(click == 16)
            cursor.markClick(id: click)
        }
        if i == 9 { client.button(0, down: false) }
        confirm(x, motion: id, sent: sent)
    }
    // Retire all motion first, including the reversal following the press.
    precondition(cursor.evaluatedClicks == 0)
    for (id, motion, point) in [(UInt64(3), UInt64(2), Float(328)), (16, 15, 340)] {
        precondition(clicked.wait(timeout: .now() + 3) == .success)
        let sample = lock.withLock { receipts.removeFirst() }
        precondition(sample.id == id && sample.motion == motion && sample.point.x * 640 == point && sample.point.y == 0.5)
        if ProcessInfo.processInfo.environment["RM_CURSOR_PROBE"] == "1" {
            precondition(sample.before == SIMD2((point - 1) / 640, 0.25))
        } else {
            precondition(sample.before == nil)
        }
        session.cursorClicked?(sample)
        let expected = 1000 * (Double(sample.receivedNs) / 1e9 - pressTimes[id]!)
        guard let measured = renderer.inputReadings().clickMs, measured > 0, abs(expected - measured) < 0.00001
        else { fatalError("Missing or incorrect click time for id \(id)") }
        precondition(renderer.inputReadings().clickMs == measured)
        cursor.confirmClick(id: id, motion: motion, x: sample.point.x, y: sample.point.y, now: 22_000_000)
    }
    precondition(cursor.markedClicks == 2 && cursor.evaluatedClicks == 1)
    let size = CGSize(width: 640, height: 480)
    _ = raw.cursor(x: 0.5, y: 0.5, motion: 17, receivedNs: nil, size: size, confirm: true)
    raw.fallback(dx: 4, dy: 0)
    let moved = raw.cursor(x: 0.5, y: 0.5, motion: 17, receivedNs: nil, size: size, confirm: false)
    precondition(moved.stamp?.appKitNs != nil && moved.stamp?.inputNs == nil && moved.x > 0.5)
    print("PASS expert readings for unanchored and free clicks, separate trackpad timestamp")
    print("PASS Swift to QUIC: learned 2x, press at 340, release at 320, one exact click after baseline")
}
