import AppKit
import CoreVideo
import Metal

// No connection, displayed window, real pointer capture or synthetic system events.
@MainActor
func exerciseCard() {
    _ = NSApplication.shared
    var history = ConnectionHistory()
    for i in 0...61 {
        history.append(.init(time: Double(i) / 2, fps: 90, rtt: 12, lost: i < 2 ? 0 : 3))
    }
    precondition(history.hasFullWindow && history.recentLosses == 3 && history.lossWarning == .none)
    history.append(.init(time: 31, fps: 60, rtt: 90, lost: 3))
    precondition(history.recentLosses == 0)
    history.append(.init(time: 32, fps: 0, rtt: .nan, lost: 0))
    precondition(history.samples.count == 1 && history.recentLosses == 0)
    var sample = ViewerSession.Snapshot()
    sample.onScreenMedianMs = 5
    sample.roundTripMs = 2
    #if REMOTEMAN_FRAME_TIMING
    sample.latestRoundTripMs = 7
    let stages = HostFrameTiming.Stages(captureUs: 11000, encodeStartUs: 12000, encodeEndUs: 15500, sendUs: 16000)
    let frame = FrameLatency(ageUs: 17500, receivedNs: 1_000_000_000, decodeStartNs: 1_000_250_000,
                             decodedNs: 1_001_750_000, presentedTime: 1.005,
                             host: HostFrameTiming(stages: stages, syncRTTUs: 1800))!
    sample.frameLatency = FrameLatency.summary([frame], fromCapture: true)
    precondition(abs(sample.cardLatency - 22.5) < 0.00001 && sample.cardPing == 7)
    let values = ConnectionValues(sample, history, hdr: false, details: true, diagnostics: nil)
    precondition(values.rows.contains { $0.label == "Encode" && $0.value == "3.5 ms" })
    #else
    precondition(sample.cardLatency == 5 && sample.cardPing == 2)
    #endif

    let session = ViewerSession()
    guard let renderer = session.renderer else { fatalError("Metal renderer unavailable") }
    let view = ViewerView(session: session)
    let size = CGRect(x: 0, y: 0, width: 1280, height: 720)
    view.frame = size
    var captured = false
    session.pointerCaptured = { captured = $0 }
    var changes: [Bool] = []
    let card = MetalStats(session: session, renderer: renderer, view: view) { changes.append($0) }
    session.pointerCaptured?(true)
    precondition(captured)
    session.showStats = true
    card.setActive(true)
    precondition(!card.visible)

    final class Window: NSWindow {
        var failBitmap = false
        override var backingScaleFactor: CGFloat { failBitmap ? 100 : super.backingScaleFactor }
    }
    let first = Window(contentRect: size, styleMask: .borderless, backing: .buffered, defer: false)
    let second = Window(contentRect: size, styleMask: .borderless, backing: .buffered, defer: false)
    first.contentView?.addSubview(view)
    defer { view.removeFromSuperview() }
    precondition(card.visible && card.frame.width == 360)
    // Draw a black NV12 picture through the real renderer and inspect the same
    // texel inside the card with and without live overlays. No screen readback.
    let scale = first.backingScaleFactor
    let width = Int(size.width * scale), height = Int(size.height * scale)
    var buffer: CVPixelBuffer?
    let options = [kCVPixelBufferMetalCompatibilityKey: true] as CFDictionary
    let result = CVPixelBufferCreate(nil, width, height, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                                     options, &buffer)
    guard result == kCVReturnSuccess, let buffer, let queue = renderer.device.makeCommandQueue() else {
        fatalError("Missing video fixture")
    }
    CVPixelBufferLockBaseAddress(buffer, [])
    for plane in 0...1 {
        let bytes = CVPixelBufferGetBytesPerRowOfPlane(buffer, plane) * CVPixelBufferGetHeightOfPlane(buffer, plane)
        memset(CVPixelBufferGetBaseAddressOfPlane(buffer, plane)!, plane == 0 ? 16 : 128, bytes)
    }
    CVPixelBufferUnlockBaseAddress(buffer, [])
    let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: width,
                                                            height: height, mipmapped: false)
    descriptor.usage = .renderTarget
    descriptor.storageMode = .shared
    let target = renderer.device.makeTexture(descriptor: descriptor)!
    func pixel(overlays: Bool) -> UInt32 {
        let command = queue.makeCommandBuffer()!
        let keep = renderer.encode(buffer, into: target, format: .bgra8Unorm, commandBuffer: command,
                                   zoomed: false, overlays: overlays)
        precondition(!keep.isEmpty)
        withExtendedLifetime(keep) {
            command.commit()
            command.waitUntilCompleted()
        }
        precondition(command.status == .completed)
        var value: UInt32 = 0
        let x = Int(card.frame.midX * scale), y = Int(card.frame.midY * scale)
        target.getBytes(&value, bytesPerRow: 4, from: MTLRegionMake2D(x, y, 1, 1), mipmapLevel: 0)
        return value & 0x00ff_ffff
    }
    precondition(pixel(overlays: true) != 0 && pixel(overlays: false) == 0)

    func center(_ target: StatsTarget) -> CGPoint {
        guard let rect = card.layout.frames[target] else { fatalError("Missing control") }
        return CGPoint(x: card.frame.minX + rect.midX, y: card.frame.minY + rect.midY)
    }
    func click(_ key: StatsTarget) {
        let point = center(key)
        precondition(card.pointer(.leftMouseDown, point))
        precondition(card.pointer(.leftMouseUp, point))
    }
    for key in StatsTarget.metrics {
        click(key)
        precondition(card.explanation == key && card.frame.height == 248)
        click(key)
        precondition(card.explanation == nil && card.frame.height == 196)
    }
    click(.details)
    click(.expert)
    precondition(card.details && card.expert && card.layout.frames[.presentation] != nil)
    precondition(card.key(48) && card.key(123))
    precondition(view.bounds.contains(card.frame))

    let centerPoint = center(.expert)
    precondition(card.capturedPoint(centerPoint, remoteDrag: true) == nil)
    precondition(card.capturedPoint(centerPoint, remoteDrag: false) == centerPoint)
    func send(_ type: NSEvent.EventType, allow: Bool = true) -> Bool {
        let event = NSEvent.mouseEvent(with: type, location: .zero, modifierFlags: [], timestamp: 0,
                                       windowNumber: first.windowNumber, context: nil,
                                       eventNumber: 1, clickCount: 1, pressure: 0)!
        return card.route(event, captured: true, allowStart: allow)
    }
    precondition(send(.mouseMoved))
    // This offline session has no host cursor. Its redraw hides the cursor
    // and ends local hover. A fresh host report can re-enter the card.
    precondition(!send(.mouseMoved))
    precondition(card.capturedPoint(centerPoint, remoteDrag: false) == centerPoint)
    precondition(!send(.leftMouseDragged))
    precondition(!send(.leftMouseDown, allow: false))
    precondition(send(.leftMouseDown) && send(.leftMouseDragged))
    precondition(send(.leftMouseUp) && !card.expert)
    precondition(!send(.leftMouseUp))
    let start = card.frame
    precondition(send(.leftMouseDown))
    let drag = CGEvent(mouseEventSource: nil, mouseType: .leftMouseDragged,
                       mouseCursorPosition: .zero, mouseButton: .left)!
    drag.setIntegerValueField(.mouseEventDeltaX, value: -24)
    precondition(card.route(NSEvent(cgEvent: drag)!, captured: true, allowStart: true))
    precondition(card.frame.minX == start.minX - 24)
    precondition(send(.leftMouseUp) && !card.expert)
    precondition(send(.rightMouseDown))
    session.showStats = false
    precondition(send(.rightMouseUp) && !card.visible && view.statisticsRect.isEmpty)
    session.showStats = true

    view.removeFromSuperview()
    precondition(!card.visible)
    second.contentView?.addSubview(view)
    let prior = renderer.statsTexture.revisions.uploaded
    let center = NotificationCenter.default
    center.post(name: NSWindow.didChangeScreenNotification, object: first)
    precondition(renderer.statsTexture.revisions.uploaded == prior)
    second.failBitmap = true
    center.post(name: NSWindow.didChangeBackingPropertiesNotification, object: second)
    precondition(!card.visible && session.showStats && changes.last == false)
    second.failBitmap = false
    center.post(name: NSWindow.didChangeBackingPropertiesNotification, object: second)
    precondition(card.visible && changes.last == true)
    click(.close)
    precondition(!session.showStats && !card.visible)
    card.setActive(false)
    session.showStats = true
    precondition(!card.visible)

    let defaults = UserDefaults.standard
    let savedMetalFX = defaults.object(forKey: VideoRenderer.metalFXKey)
    defer {
        if let savedMetalFX {
            defaults.set(savedMetalFX, forKey: VideoRenderer.metalFXKey)
        } else {
            defaults.removeObject(forKey: VideoRenderer.metalFXKey)
        }
        VideoRenderer.syncMetalFXFromDefaults(defaults)
    }
    defaults.removeObject(forKey: VideoRenderer.metalFXKey)
    VideoRenderer.syncMetalFXFromDefaults(defaults)
    precondition(!VideoRenderer.metalFXEnabled && !ViewerPrefs.metalFX)
    VideoRenderer.setMetalFXEnabled(true, defaults: defaults)
    precondition(VideoRenderer.metalFXEnabled && ViewerPrefs.metalFX && defaults.bool(forKey: VideoRenderer.metalFXKey))
    VideoRenderer.setMetalFXEnabled(false, defaults: defaults)
    precondition(!VideoRenderer.metalFXEnabled && !ViewerPrefs.metalFX && !defaults.bool(forKey: VideoRenderer.metalFXKey))
    defaults.set(true, forKey: VideoRenderer.metalFXKey)
    VideoRenderer.syncMetalFXFromDefaults(defaults)
    precondition(VideoRenderer.metalFXEnabled && ViewerPrefs.metalFX)
    defaults.removeObject(forKey: VideoRenderer.metalFXKey)
    VideoRenderer.syncMetalFXFromDefaults(defaults)
    precondition(!VideoRenderer.metalFXEnabled && !ViewerPrefs.metalFX)

    print("PASS Metal card, captured events, observer isolation, fallback and recovery")
}

MainActor.assumeIsolated { exerciseCard() }
