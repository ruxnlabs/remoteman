// The C interface carries a window view, replay commands and metadata. Pixels stay in Metal.
import AppKit
import Metal
import QuartzCore

final class ReplayTrace {
    static let shared = ReplayTrace()
    private let path = ProcessInfo.processInfo.environment["RM_REPLAY_TRACE"]
    private let lock = NSLock()
    private var rows: [(String, UInt32, UInt64, UInt64)] = []

    func add(_ kind: String, _ frame: UInt32, _ time: UInt64, _ extra: UInt64) {
        guard path != nil else { return }
        lock.lock()
        rows.append((kind, frame, time, extra))
        lock.unlock()
    }

    func save() throws {
        guard let path else { return }
        lock.lock()
        let batch = rows
        lock.unlock()
        let csv = batch.map { "\($0.0),\($0.1),\($0.2),\($0.3)" }
        try ("event,frame,time_ns,extra\n" + csv.joined(separator: "\n") + "\n")
            .write(toFile: path, atomically: true, encoding: .utf8)
    }
}

private final class VideoSurface: NSView {
    let renderer: VideoRenderer
    init(frame: NSRect, renderer: VideoRenderer) {
        self.renderer = renderer
        super.init(frame: frame)
        layer = renderer.layer
        wantsLayer = true
        autoresizingMask = [.width, .height]
    }
    required init?(coder: NSCoder) { fatalError("no archived view") }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        updatePixels()
    }
    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        updatePixels()
    }
    func updatePixels() {
        let size = convertToBacking(bounds).size
        guard size.width > 0, size.height > 0 else { return }
        renderer.layer.contentsScale = window?.backingScaleFactor ?? 1
        renderer.layer.drawableSize = size
        renderer.setNeedsRedraw()
    }
}

private final class Replay {
    let recording: Recording
    let renderer: VideoRenderer
    let surface: VideoSurface
    let condition = NSCondition()
    var paused = false
    var bar: Bool
    var audit: Timer?

    init(view: NSView, clip: String, bar: Bool) throws {
        guard let parent = view.superview, let renderer = VideoRenderer() else {
            throw BitstreamError("GPUI window or Metal device unavailable")
        }
        recording = try Recording(url: URL(fileURLWithPath: clip))
        guard !recording.frames.isEmpty else { throw BitstreamError("empty recording") }
        self.renderer = renderer
        self.bar = bar
        VideoRenderer.onArrival = true
        renderer.layer.maximumDrawableCount = 2
        renderer.layer.displaySyncEnabled = false
        renderer.setHDR(recording.info.hdr)
        surface = VideoSurface(frame: view.frame, renderer: renderer)
        parent.addSubview(surface, positioned: .below, relativeTo: view)
        surface.updatePixels()
    }

    func start(seconds: UInt32) {
        let info = recording.info
        let period = 1.0 / Double(max(info.refresh, 1))
        let limit = seconds == 0 ? recording.frames.count
            : min(recording.frames.count, Int(ceil(Double(seconds) / period)))
        if ProcessInfo.processInfo.environment["RM_REPLAY_TRACE"] != nil {
            audit = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.auditWindow() }
        }
        auditWindow()
        Thread.detachNewThread { [self] in
            let decoder = VideoDecoder(info: info, onFrame: { [renderer] f in
                renderer.submit(.init(pixelBuffer: f.pixelBuffer, number: f.number,
                                      ageUs: f.ageUs, receivedNs: f.receivedNs))
            }, onError: { error in
                fputs("VideoToolbox: \(error)\n", stderr)
                exit(2)
            })
            var start = DispatchTime.now().uptimeNanoseconds
            do {
                for (i, frame) in recording.frames.prefix(limit).enumerated() {
                    condition.lock()
                    if paused {
                        let began = DispatchTime.now().uptimeNanoseconds
                        while paused { condition.wait() }
                        start += DispatchTime.now().uptimeNanoseconds - began
                    }
                    condition.unlock()
                    let due = start + UInt64(Double(i) * period * 1e9)
                    let now = DispatchTime.now().uptimeNanoseconds
                    if due > now { usleep(UInt32((due - now) / 1000)) }
                    try recording.data.withUnsafeBytes { bytes in
                        try decoder.decode(UnsafeRawBufferPointer(rebasing: bytes[frame.range]),
                                           key: frame.key, number: frame.number, captureUs: frame.captureUs)
                    }
                    if i == 0 {
                        print("stream=\(info.label) hardware=\(decoder.usingHardware) frames=\(limit) present=arrival pick=early")
                    }
                }
                decoder.finish()
                // Let the final submitted drawable reach its presented handler before exporting.
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) {
                    self.audit?.invalidate()
                    do { try ReplayTrace.shared.save() }
                    catch { fputs("trace: \(error)\n", stderr); exit(2) }
                    exit(0)
                }
            } catch {
                fputs("replay: \(error)\n", stderr)
                exit(2)
            }
        }
    }

    func auditWindow() {
        guard let w = surface.window, let screen = w.screen else { return }
        let l = renderer.layer, s = l.drawableSize
        let display = (screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value ?? 0
        let hz = CGDisplayCopyDisplayMode(display)?.refreshRate ?? 0
        let f = w.frame
        print("audit ns=\(DispatchTime.now().uptimeNanoseconds) id=\(w.windowNumber) display=\(screen.localizedName) hz=\(hz) maxHz=\(screen.maximumFramesPerSecond) frame=\(Int(f.width))x\(Int(f.height)) pixels=\(Int(s.width))x\(Int(s.height)) scale=\(l.contentsScale) layer=\(type(of:l)) format=\(l.pixelFormat.rawValue) count=\(l.maximumDrawableCount) vsync=\(l.displaySyncEnabled) visible=\(w.occlusionState.contains(.visible)) key=\(w.isKeyWindow) full=\(w.styleMask.contains(.fullScreen)) bar=\(bar)")
        fflush(stdout)
    }
}

private var active: Replay?

@_cdecl("rm_attach")
public func attach(_ raw: UnsafeRawPointer, _ path: UnsafePointer<CChar>, _ seconds: UInt32,
                   _ bar: Bool) -> UnsafeMutablePointer<CChar>? {
    do {
        let view = Unmanaged<NSView>.fromOpaque(raw).takeUnretainedValue()
        let session = try Replay(view: view, clip: String(cString: path), bar: bar)
        active = session
        DispatchQueue.main.async { session.start(seconds: seconds) }
        return strdup(session.recording.info.label)
    } catch { fputs("replay: \(error)\n", stderr); return nil }
}

@_cdecl("rm_free_label")
public func freeLabel(_ label: UnsafeMutablePointer<CChar>) { free(label) }

@_cdecl("rm_bar")
public func setBar(_ on: Bool) {
    active?.bar = on
    print("control bar=\(on)")
    fflush(stdout)
}

@_cdecl("rm_pause")
public func pause(_ on: Bool) {
    guard let active else { return }
    active.condition.lock()
    active.paused = on
    active.condition.signal()
    active.condition.unlock()
    print("control paused=\(on)")
    fflush(stdout)
}

@_cdecl("rm_take_presentations")
public func takePresentations() -> UInt32 {
    UInt32(active?.renderer.takeOnScreenRecent().count ?? 0)
}
