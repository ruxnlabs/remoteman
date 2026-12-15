// Run tools/test-macos-stats.sh [--present] [--measure] from the repository root.
import AppKit
import QuartzCore
import CoreVideo

@MainActor
func testMetalStats() {
    setbuf(stdout, nil)
    let session = ViewerSession()
    guard let renderer = session.renderer else { fatalError("Metal renderer unavailable") }
    let clip = VideoClip(frame: CGRect(x: 0, y: 0, width: 1280, height: 720))
    let view = ViewerView(session: session)
    view.frame = clip.bounds
    clip.addSubview(view)
    defer { view.removeFromSuperview() }
    let owner = ConnectionCard(session: session, in: clip, picture: view)
    session.showStats = true
    precondition(owner.isHidden && renderer.statsRevisions.uploaded == 0)
    precondition(!renderer.adaptivePresentation)
    renderer.adaptivePresentation = true
    // demo only enters the streaming state. No connection or statistics timer.
    session.demo(name: "Metal statistics")
    if UserDefaults.standard.bool(forKey: "disableMetalStats") {
        precondition(owner.metal == nil && !owner.isHidden && !owner.subviews.isEmpty)
        session.showStats = false
        precondition(owner.isHidden)
        session.showStats = true
        precondition(!owner.isHidden && renderer.statsRevisions.uploaded == 0)
        precondition(view.window == nil && renderer.adaptivePresentation)
        print("PASS metal-stats fallback")
        return
    }
    guard let card = owner.metal else { fatalError("Metal statistics unavailable") }

    func center(_ target: StatsTarget) -> CGPoint {
        guard let rect = card.layout.frames[target], !rect.isEmpty else { fatalError("Missing \(target)") }
        let point = CGPoint(x: card.frame.minX + rect.midX, y: card.frame.minY + rect.midY)
        precondition(card.frame.contains(point))
        return point
    }
    func click(_ target: StatsTarget) {
        let point = center(target)
        precondition(card.pointer(.leftMouseDown, point))
        precondition(card.pointer(.leftMouseUp, point))
    }
    func revision() -> Int { renderer.statsRevisions.uploaded }

    var stats = ViewerSession.Snapshot()
    stats.shownFps = 120
    stats.latestRoundTripMs = 55
    var history = ConnectionHistory()
    history.append(.init(time: 1, fps: 120, latency: 12, rtt: 55, lost: 0))
    precondition(owner.isHidden && card.visible && !card.details && revision() > 0)
    card.update(stats, history: history)
    precondition(view.bounds.contains(card.frame) && card.layout.frames[.rtt] != nil)
    precondition(!card.pointer(.leftMouseDown, .zero))
    precondition(!card.pointer(.leftMouseUp, center(.details)))

    precondition(card.frame.width == 360 && card.frame.height == 196)
    precondition(card.frame.maxX == view.bounds.maxX - 17)
    for target in StatsTarget.metrics {
        click(target)
        precondition(card.explanation == target && card.frame.height == 248)
        click(target)
        precondition(card.explanation == nil && card.frame.height == 196)
    }
    let graphs = revision()
    click(.details)
    precondition(card.details && revision() > graphs)
    precondition(card.layout.frames[.expert] != nil && card.layout.frames[.transport] == nil)
    let waiting = revision()
    let stages = HostFrameTiming.Stages(captureUs: 0, encodeStartUs: 500, encodeEndUs: 1000, sendUs: 1200)
    let frame = FrameLatency(ageUs: 3600, receivedNs: 0, decodeStartNs: 600_000, decodedNs: 1_000_000,
                             presentedTime: 0.006, host: .init(stages: stages, syncRTTUs: 2000))!
    stats.frameLatency = FrameLatency.summary([frame])
    card.update(stats, history: history)
    precondition(revision() > waiting && card.frame.height == 374 && card.layout.frames[.transport] != nil)

    click(.expert)
    precondition(card.expert && card.layout.frames[.cursor] != nil && card.layout.frames[.click] != nil)
    renderer.noteButton(4, at: 123)
    renderer.cursorReceipt(id: 5, motion: 7, point: .zero, before: nil, receivedNs: 123_001_000_000)
    precondition(renderer.inputReadings().clickMs == nil)
    renderer.cursorReceipt(id: 4, motion: 7, point: .zero, before: nil, receivedNs: 123_006_500_000)
    precondition(abs(renderer.inputReadings().clickMs! - 6.5) < 0.00001)
    renderer.resetCursorCapture(releasing: true)
    precondition(abs(renderer.inputReadings().clickMs! - 6.5) < 0.00001)
    renderer.noteButton(8, at: 124)
    renderer.resetCursorCapture()
    renderer.cursorReceipt(id: 8, motion: 7, point: .zero, before: nil, receivedNs: 124_009_000_000)
    precondition(renderer.inputReadings().clickMs == nil)
    renderer.noteButton(0, at: 120)
    precondition(!renderer.inputReadings().missingReply)
    renderer.noteButton(9, at: ProcessInfo.processInfo.systemUptime - 2)
    precondition(renderer.inputReadings().missingReply)
    click(.expert)
    precondition(!card.expert && renderer.inputReadings().clickMs == nil && !renderer.measuringInputs)
    var meter = VideoRenderer.InputMeter()
    let base = meter.start
    let time = Double(base) / 1e9
    meter.presented(time + 0.001, input: nil, point: .zero)
    meter.presented(time + 0.005, input: base + 2_000_000, point: SIMD2(0.1, 0.2))
    meter.presented(time + 0.006, input: base + 2_000_000, point: SIMD2(0.2, 0.2))
    meter.presented(time + 0.009, input: base + 7_000_000, point: SIMD2(0.2, 0.2))
    let batch = meter.take()
    precondition(batch.moves.count == 1 && abs(batch.moves[0] - 3) < 0.001)
    precondition(meter.take().moves == batch.moves)
    meter.presented(time + 0.020, input: base + 15_000_000, point: SIMD2(0.7, 0.2))
    let next = meter.take()
    precondition(next.moves.count == 1 && abs(next.moves[0] - 5) < 0.001)
    for context in [ConnectionValues.InputContext(captured: false), .init(hidden: true),
                    .init(motion: false, receipts: false), .init()] {
        let hints = ConnectionValues(stats, history, hdr: false, details: true, expert: true, context: context)
        precondition(hints.rows.prefix(2).allSatisfy { !$0.value.isEmpty && $0.value != "—" })
    }
    let compact = ConnectionValues(stats, history, hdr: false, details: true)
    precondition(compact.ping && compact.rows.count == 6)
    precondition(compact.metrics[2].value == "≈ 10" && compact.rows[2].target == .transport)
    precondition(ConnectionValues(.init(), .init(), hdr: false, details: false).waiting)
    if let output = ProcessInfo.processInfo.environment["RM_CARD_OUTPUT"] {
        try! saveExamples(output)
    }
    if CommandLine.arguments.contains("--measure") {
        for details in [false, true] {
            if details != card.details { click(.details) }
            var times = [Double]()
            for i in 0..<55 {
                stats.shownFps = 118 + Double(i) / 30
                history.append(.init(time: 2 + Double(i) / 2, fps: stats.shownFps, latency: 12, rtt: 55, lost: 0))
                let start = CACurrentMediaTime()
                card.update(stats, history: history)
                if i >= 5 { times.append((CACurrentMediaTime() - start) * 1000) }
            }
            times.sort()
            print(details ? "details" : "graphs", "update + upload ms, n=50 p50", times[24], "p95", times[47], "max", times[49])
        }
    }

    // The scaled-down texture and its hit regions must agree.
    let original = view.frame
    view.frame = CGRect(x: 0, y: 0, width: 340, height: 298)
    card.update(stats, history: history)
    precondition(view.bounds.contains(card.frame) && card.frame.minY >= 64)
    click(.rtt)
    precondition(card.explanation == .rtt && view.bounds.contains(card.frame))
    click(.rtt)
    view.frame = original
    card.update(stats, history: history)
    // A drag starting on a button owns the gesture through mouse-up without pressing it.
    let beforeDrag = revision()
    let start = center(.details)
    let origin = card.frame.origin
    let end = CGPoint(x: start.x - 60, y: start.y + 40)
    precondition(card.pointer(.leftMouseDown, start))
    precondition(card.pointer(.leftMouseDragged, end))
    precondition(card.pointer(.leftMouseUp, end))
    precondition(card.details && revision() > beforeDrag)
    precondition(card.frame.origin == CGPoint(x: origin.x - 60, y: origin.y + 40))

    // Shift-Tab goes to Close, then Advanced, Details and Video latency.
    for _ in 0..<4 { precondition(card.key(48, reverse: true)) }
    precondition(card.key(36))
    precondition(card.explanation == .latency)
    precondition(card.key(36) && card.explanation == nil)
    precondition(card.key(48) && card.key(36))
    precondition(!card.details && card.layout.frames[.transport] == nil && card.layout.frames[.loss] != nil)

    // Closing must propagate through the session publisher to the card owner.
    let moved = card.frame
    let beforeClose = revision()
    click(.close)
    precondition(!session.showStats)
    precondition(!card.visible && revision() > beforeClose)
    let hidden = revision()
    card.update(stats, history: history)
    precondition(!card.pointer(.leftMouseDown, moved.origin) && !card.key(36) && revision() == hidden)
    session.showStats = true
    precondition(card.visible && card.frame == moved && revision() > hidden)
    precondition(view.statisticsRect == moved)
    session.showStats = false
    precondition(!card.visible && owner.metal === card && owner.isHidden)
    precondition(view.statisticsRect.isEmpty)
    precondition(renderer.adaptivePresentation)
    precondition(renderer.statsRevisions.displayed == 0 && !renderer.statsRevisions.visible)
    precondition(view.window == nil)
    print("PASS metal-stats")
    if CommandLine.arguments.contains("--present") {
        testPresentations(session, clip, view, renderer, card)
    }
}

// No application activation, injected input, recording or remote session.
@MainActor
private func testPresentations(_ session: ViewerSession, _ clip: VideoClip, _ view: ViewerView,
                               _ renderer: VideoRenderer, _ card: MetalStats) {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    app.finishLaunching()
    session.setInteractionActive(false)
    let rect = CGRect(x: 0, y: 0, width: 720, height: 520)
    let panel = NSPanel(contentRect: rect, styleMask: [.borderless, .nonactivatingPanel],
                        backing: .buffered, defer: false)
    panel.ignoresMouseEvents = true
    panel.isReleasedWhenClosed = false
    panel.hidesOnDeactivate = false
    panel.disableCursorRects()
    panel.contentView = clip
    view.frame = rect
    renderer.layer.maximumDrawableCount = 2
    panel.center()
    panel.orderFrontRegardless()
    defer { panel.orderOut(nil); panel.contentView = nil }
    func presented(_ visible: Bool, _ label: String, requireVideo: Bool = false) {
        let target = renderer.statsRevisions.uploaded
        let deadline = CACurrentMediaTime() + 1.5
        repeat {
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.01))
            let state = renderer.statsRevisions
            if state.displayed >= target && state.visible == visible &&
                (!requireVideo || renderer.presentationDiagnostics.snapshot().count > 0) {
                print(label, "revision", state.displayed, "visible", visible)
                return
            }
        } while CACurrentMediaTime() < deadline
        fatalError("Presentation missing for \(label), \(renderer.statsRevisions)")
    }
    session.showStats = true
    presented(true, "open")
    var buffer: CVPixelBuffer?
    let attributes = [kCVPixelBufferMetalCompatibilityKey: true, kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary
    let result = CVPixelBufferCreate(nil, 720, 520, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, attributes, &buffer)
    guard result == kCVReturnSuccess, let buffer else { fatalError("Pixel buffer unavailable") }
    CVPixelBufferLockBaseAddress(buffer, [])
    for i in 0..<2 {
        memset(CVPixelBufferGetBaseAddressOfPlane(buffer, i), i == 0 ? 50 : 128,
               CVPixelBufferGetHeightOfPlane(buffer, i) * CVPixelBufferGetBytesPerRowOfPlane(buffer, i))
    }
    CVPixelBufferUnlockBaseAddress(buffer, [])
    card.press(.details)
    let now = DispatchTime.now().uptimeNanoseconds
    renderer.submit(DecodedFrame(pixelBuffer: buffer, number: 1, captureUs: 0, decodeStartNs: now, decodedNs: now,
                                 ageUs: -1, receivedNs: now, hostTiming: .init(), decoderID: UUID()))
    presented(true, "video and details", requireVideo: true)
    // Synthetic events only. The parked AppKit position deliberately disagrees
    // with the Metal cursor and cannot be used for any captured hit test.
    let cursor = NSCursor.arrow.image.cgImage(forProposedRect: nil, context: nil, hints: nil)!
    let token = UUID()
    var sequence: UInt64 = 0
    func place(_ point: CGPoint?, timed: Bool = false, trackpad: Bool = false) {
        sequence += 1
        let stamp = VideoRenderer.CursorStamp(capture: token, sequence: sequence, motion: sequence,
            inputNs: timed ? DispatchTime.now().uptimeNanoseconds : nil, firstNs: nil,
            width: CVPixelBufferGetWidth(buffer), height: CVPixelBufferGetHeight(buffer),
            appKitNs: trackpad ? DispatchTime.now().uptimeNanoseconds : nil)
        let video = renderer.videoRect(in: view.bounds.size)
        renderer.setCapturedCursor(image: point == nil ? nil : cursor, hotX: 3, hotY: 7,
            x: Float(((point?.x ?? 0) - video.minX) / video.width),
            y: Float(((point?.y ?? 0) - video.minY) / video.height), visible: point != nil, stamp: stamp)
    }
    func center(_ key: StatsTarget) -> CGPoint {
        let box = card.layout.frames[key]!
        return CGPoint(x: card.frame.minX + box.midX, y: card.frame.minY + box.midY)
    }
    func route(_ type: NSEvent.EventType) -> Bool {
        let event = NSEvent.mouseEvent(with: type, location: .zero, modifierFlags: [], timestamp: 0,
            windowNumber: panel.windowNumber, context: nil, eventNumber: 1, clickCount: 1, pressure: 1)!
        return card.route(event, captured: true)
    }
    func press(_ key: StatsTarget) {
        place(center(key))
        precondition(route(.leftMouseDown) && route(.leftMouseUp))
    }
    place(nil)
    precondition(!route(.leftMouseDown))
    place(center(.details))
    precondition(!route(.leftMouseUp) && card.details)
    place(CGPoint(x: 8, y: 8))
    precondition(!route(.leftMouseDown))
    place(center(.close))
    precondition(!route(.leftMouseDragged) && !route(.leftMouseUp) && card.visible)
    precondition(route(.leftMouseDown))
    place(nil)
    precondition(route(.leftMouseUp) && card.visible)
    place(center(.close))
    precondition(route(.rightMouseDown))
    place(CGPoint(x: 10, y: 10))
    precondition(route(.rightMouseUp))
    press(.details)
    precondition(!card.details)
    press(.details)
    precondition(card.details)
    press(.expert)
    precondition(card.expert && renderer.measuringInputs)
    presented(true, "captured details and expert")
    // Also check a letterboxed view, in points, independent of backing scale.
    let size = CGSize(width: 1000, height: 520)
    place(CGPoint(x: 180, y: 260))
    let point = renderer.capturedCursorPoint(in: size)!
    precondition(abs(point.x - 320) < 0.001 && abs(point.y - 260) < 0.001)
    card.update(.init(), history: .init())
    presented(true, "cursor baseline")
    place(CGPoint(x: 200, y: 260), timed: true)
    card.update(.init(), history: .init())
    presented(true, "cursor movement")
    let deadline = CACurrentMediaTime() + 1
    while renderer.inputReadings().cursorMs == nil && CACurrentMediaTime() < deadline {
        RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.01))
    }
    guard let last = renderer.inputReadings().cursorMs, last > 0 else { fatalError("Missing Metal cursor time") }
    renderer.resetCursorCapture(releasing: true)
    precondition(renderer.inputReadings().cursorMs == last)
    renderer.resetCursorCapture()
    precondition(renderer.inputReadings().cursorMs == nil)
    place(CGPoint(x: 212, y: 260))
    card.update(.init(), history: .init())
    presented(true, "new capture")
    place(CGPoint(x: 220, y: 260), trackpad: true)
    card.update(.init(), history: .init())
    presented(true, "trackpad movement")
    precondition((renderer.inputReadings().cursorMs ?? 0) > 0)
    let origin = card.frame.origin
    let start = center(.close)
    place(start)
    precondition(route(.leftMouseDown))
    place(CGPoint(x: start.x - 30, y: start.y + 15))
    precondition(route(.leftMouseDragged) && route(.leftMouseUp))
    precondition(card.frame.minX == origin.x - 30 && card.visible)
    press(.expert)
    precondition(!card.expert && !renderer.measuringInputs)
    print("PASS captured clicks, paired releases, hidden cursor, scaled hit test, drag and persistent Metal reading")
    let beforeMove = renderer.statsRevisions.uploaded
    precondition(card.key(123))
    precondition(renderer.statsRevisions.uploaded > beforeMove)
    presented(true, "move")
    press(.close)
    precondition(!session.showStats && !card.visible)
    place(nil)
    presented(false, "hide")
    session.showStats = true
    presented(true, "reopen")
    precondition(renderer.presentationDiagnostics.snapshot().count == 1)
    precondition(session.client == nil && session.input == nil && !panel.isKeyWindow)
    print("PASS live statistics presentation")
}

@MainActor
private func saveExamples(_ directory: String) throws {
    let painter = FastCard()
    var s = ViewerSession.Snapshot()
    s.size = "1920 × 1080"
    s.refreshHz = 144
    s.shownFps = 144
    s.latestRoundTripMs = 3.6
    s.codec = "HEVC 10-bit"
    s.chroma = "4:2:0"
    s.megabitsPerSecond = 48.5
    let stages = HostFrameTiming.Stages(captureUs: 0, encodeStartUs: 500, encodeEndUs: 3000, sendUs: 3100)
    let f = FrameLatency(ageUs: 5800, receivedNs: 0, decodeStartNs: 100_000, decodedNs: 1_300_000,
                         presentedTime: 0.0062, host: .init(stages: stages, syncRTTUs: 1600))!
    s.frameLatency = FrameLatency.summary([f], fromCapture: true)
    var h = ConnectionHistory()
    for i in 0...60 {
        let n = Double(i)
        h.append(.init(time: n / 2, fps: 144 - Double(i % 5), latency: 12 + sin(n) * 2,
                       rtt: 3.6 + cos(n * 0.8), lost: 0))
    }
    for name in ["overview", "details", "help", "expert", "ready", "hidden", "free", "loss", "ping", "missing"] {
        let expert = ["expert", "ready", "hidden", "free"].contains(name)
        let expanded = expert || ["details", "missing"].contains(name)
        var sample = s, history = h
        if name == "loss" {
            sample.lost = 4
            history.append(.init(time: 30.5, fps: 110, latency: 14, rtt: 3.6, lost: 4))
        }
        if name == "ping" { sample.latestRoundTripMs = 86 }
        if name == "missing" { sample = .init(); history = .init() }
        let data = ConnectionValues(sample, history, hdr: false, details: expanded, expert: expert,
                                    input: name == "expert" ? .init(cursorMs: 3.42, clickMs: 6.62) : .init(),
                                    context: .init(captured: name != "free", hidden: name == "hidden"))
        precondition(data.loss == (name == "loss") && data.ping == (name == "ping"))
        let layout = StatsLayout()
        let image = painter.render(data: data, history: history, details: expanded, expert: expert,
            explanation: name == "help" ? .latency : nil, scale: 2, layout: layout, focus: nil,
            hdr: name == "expert", available: CGSize(width: 1280, height: 720))!
        let png = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])!
        try png.write(to: URL(fileURLWithPath: directory).appendingPathComponent(name + ".png"))
    }
}
MainActor.assumeIsolated { testMetalStats() }
