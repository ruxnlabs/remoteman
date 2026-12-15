// Run tools/test-macos-stats.sh [--present] [--measure] from the repository root.
import AppKit
import QuartzCore
import CoreVideo

@MainActor
func testMetalStats() {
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
    history.append(.init(time: 1, fps: 120, bitrate: 85, rtt: 55, lost: 0))
    precondition(owner.isHidden && card.visible && !card.details && revision() > 0)
    card.update(stats, history: history)
    precondition(view.bounds.contains(card.frame) && card.layout.frames[.rtt] != nil)
    precondition(!card.pointer(.leftMouseDown, .zero))
    precondition(!card.pointer(.leftMouseUp, center(.details)))

    let graphs = revision()
    click(.details)
    precondition(card.details && revision() > graphs)
    precondition(card.layout.frames[.p95] != nil && card.layout.frames[.transport] == nil)
    let waiting = revision()
    let stages = HostFrameTiming.Stages(captureUs: 0, encodeStartUs: 500, encodeEndUs: 1000, sendUs: 1200)
    let frame = FrameLatency(ageUs: 3600, receivedNs: 0, decodeStartNs: 600_000, decodedNs: 1_000_000,
                             presentedTime: 0.006, host: .init(stages: stages, syncRTTUs: 2000))!
    stats.frameLatency = FrameLatency.summary([frame])
    card.update(stats, history: history)
    precondition(revision() > waiting && card.layout.frames[.sync] != nil && card.layout.frames[.transport] != nil)

    if CommandLine.arguments.contains("--measure") {
        for details in [false, true] {
            if details != card.details { click(.details) }
            var times = [Double]()
            for i in 0..<55 {
                stats.shownFps = 118 + Double(i) / 30
                history.append(.init(time: 2 + Double(i) / 2, fps: stats.shownFps, bitrate: 85, rtt: 55, lost: 0))
                let start = CACurrentMediaTime()
                card.update(stats, history: history)
                if i >= 5 { times.append((CACurrentMediaTime() - start) * 1000) }
            }
            times.sort()
            print(details ? "details" : "graphs", "update + upload ms, n=50 p50", times[24], "p95", times[47], "max", times[49])
        }
    }

    // A drag starting on a button owns the gesture through mouse-up without pressing it.
    let beforeDrag = revision()
    let start = center(.details)
    let origin = card.frame.origin
    let end = CGPoint(x: start.x + 60, y: start.y + 40)
    precondition(card.pointer(.leftMouseDown, start))
    precondition(card.pointer(.leftMouseDragged, end))
    precondition(card.pointer(.leftMouseUp, end))
    precondition(card.details && revision() > beforeDrag)
    precondition(card.frame.origin == CGPoint(x: origin.x + 60, y: origin.y + 40))

    renderer.measureClick(at: CACurrentMediaTime(), x: 0.5, y: 0.5)
    precondition(renderer.clickSummary.total == 1)
    click(.reset)
    precondition(renderer.clickSummary.total == 0)
    precondition(card.key(48) && card.key(36)) // Tab to details, Return to graphs.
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
    let beforeMove = renderer.statsRevisions.uploaded
    precondition(card.key(123))
    precondition(renderer.statsRevisions.uploaded > beforeMove)
    presented(true, "move")
    session.showStats = false
    presented(false, "hide")
    session.showStats = true
    presented(true, "reopen")
    precondition(renderer.presentationDiagnostics.snapshot().count == 1)
    precondition(session.client == nil && session.input == nil && !panel.isKeyWindow)
    print("PASS live statistics presentation")
}

MainActor.assumeIsolated { testMetalStats() }
