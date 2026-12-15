// Metal presentation: the decoder's 10-bit biplanar pixel buffers become two textures with no
// copy, a shader turns BT.709 limited-range YCbCr into RGB, and the newest frame is drawn at
// each display refresh.
import CoreVideo
import Metal
import QuartzCore

private let shaderSource = """
#include <metal_stdlib>
using namespace metal;

struct VOut { float4 pos [[position]]; float2 uv; };

struct Uniforms { float2 scale; float2 offset; };

vertex VOut rm_vertex(uint vid [[vertex_id]], constant Uniforms &u [[buffer(0)]]) {
    float2 p[4] = { float2(-1, -1), float2(1, -1), float2(-1, 1), float2(1, 1) };
    float2 t[4] = { float2(0, 1), float2(1, 1), float2(0, 0), float2(1, 0) };
    VOut o;
    o.pos = float4(p[vid] * u.scale + u.offset, 0, 1);
    o.uv = t[vid];
    return o;
}

// 8-bit limited-range BT.709 YCbCr (native 420v output for 8-bit SDR streams).
fragment float4 rm_fragment_8bit(VOut in [[stage_in]], texture2d<float> luma [[texture(0)]],
                                 texture2d<float> chroma [[texture(1)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float y = (luma.sample(s, in.uv).r - 16.0 / 255.0) * (255.0 / 219.0);
    float2 c = (chroma.sample(s, in.uv).rg - 128.0 / 255.0) * (255.0 / 224.0);
    float3 rgb = float3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
    return float4(saturate(rgb), 1.0);
}

// 10 bits sit in the top of each 16-bit sample, so a sample reads as value/1023 (near enough).
fragment float4 rm_fragment(VOut in [[stage_in]], texture2d<float> luma [[texture(0)]],
                            texture2d<float> chroma [[texture(1)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float y = (luma.sample(s, in.uv).r - 64.0 / 1023.0) * (1023.0 / 876.0);
    float2 c = (chroma.sample(s, in.uv).rg - 512.0 / 1023.0) * (1023.0 / 896.0);
    float3 rgb = float3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
    return float4(saturate(rgb), 1.0);
}

struct Light { float sdrWhite; float headroom; };

// HDR: BT.2020 limited-range YCbCr with the PQ curve becomes linear BT.2020 light in which 1.0
// is the host's SDR white, so that its ordinary white lands on this screen's and what is brighter
// goes into the screen's headroom. What is brighter than the screen can show is eased towards
// the top instead of cut off; nothing at or under SDR white is touched.
fragment float4 rm_fragment_hdr(VOut in [[stage_in]], texture2d<float> luma [[texture(0)]],
                                texture2d<float> chroma [[texture(1)]], constant Light &l [[buffer(0)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float y = (luma.sample(s, in.uv).r - 64.0 / 1023.0) * (1023.0 / 876.0);
    float2 c = (chroma.sample(s, in.uv).rg - 512.0 / 1023.0) * (1023.0 / 896.0);
    float3 e = saturate(float3(y + 1.4746 * c.y, y - 0.16455 * c.x - 0.57135 * c.y, y + 1.8814 * c.x));
    float3 p = pow(e, float3(1.0 / 78.84375));
    float3 nits = 10000.0 * pow(max(p - 0.8359375, 0.0) / (18.8515625 - 18.6875 * p), float3(1.0 / 0.1593017578125));
    // BT.2020 to Display P3 primaries (linear light): an extended-range P3 layer is what iOS draws
    // with headroom (it doesn't take an extended BT.2020 one), and macOS takes it too.
    const float3x3 toP3 = float3x3(float3(1.3435783, -0.0652975, 0.0028218),
                                   float3(-0.2821797, 1.0757879, -0.0195985),
                                   float3(-0.0613986, -0.0104905, 1.0167767));
    float3 v = toP3 * (nits / l.sdrWhite);
    float m = max(v.r, max(v.g, v.b));
    float room = max(l.headroom - 1.0, 0.001);
    if (m > 1.0) { v *= (1.0 + room * (1.0 - exp(-(m - 1.0) / room))) / m; }
    return float4(v, 1.0);
}

// Captured host cursor (premultiplied sRGB RGBA8), drawn in the same pass as the video so
// fullscreen direct-to-display scanout stays intact when the pointer is captured.
fragment float4 rm_fragment_cursor(VOut in [[stage_in]], texture2d<float> tex [[texture(0)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    return tex.sample(s, in.uv);
}

fragment float4 rm_fragment_cursor_hdr(VOut in [[stage_in]], texture2d<float> tex [[texture(0)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    float4 c = tex.sample(s, in.uv);
    float a = c.a;
    if (a <= 0.0001) { return float4(0.0); }
    float3 srgb = saturate(c.rgb / a);
    float3 lin = select(pow((srgb + 0.055) / 1.055, float3(2.4)), srgb / 12.92, srgb <= 0.04045);
    return float4(lin * a, a);
}
"""

/// One actually presented frame. Only the network leg crosses clocks.
struct FrameLatency {
    let host: HostFrameTiming
    let hostAndNetworkMs: Double
    let preparationMs: Double
    let decodeMs: Double
    let displayMs: Double
    var localMs: Double { preparationMs + decodeMs + displayMs }
    var totalMs: Double { hostAndNetworkMs + localMs }
    var transportMs: Double {
        guard let stages = host.stages, hostAndNetworkMs >= stages.captureToSendMs else { return .nan }
        return hostAndNetworkMs - stages.captureToSendMs
    }
    var encodedToDisplayMs: Double {
        guard let stages = host.stages else { return .nan }
        return stages.afterEncodeMs + transportMs + localMs
    }

    init?(ageUs: Int64, receivedNs: UInt64, decodeStartNs: UInt64, decodedNs: UInt64, presentedTime: Double,
          host: HostFrameTiming = .init()) {
        let presentedNs = presentedTime * 1e9
        guard receivedNs <= decodeStartNs, decodeStartNs <= decodedNs,
              presentedNs.isFinite, presentedNs >= Double(decodedNs) else { return nil }
        self.host = host
        hostAndNetworkMs = ageUs >= 0 ? Double(ageUs) / 1000 : .nan
        preparationMs = Double(decodeStartNs - receivedNs) / 1e6
        decodeMs = Double(decodedNs - decodeStartNs) / 1e6
        displayMs = (presentedNs - Double(decodedNs)) / 1e6
    }

    // Keep every leg of the median frame together. Independent medians need
    // not add up to the latency of any frame the user saw.
    struct Summary {
        let median: FrameLatency
        let p95Ms: Double
        var fromEncoder: Bool { median.encodedToDisplayMs.isFinite }
        var medianMs: Double { fromEncoder ? median.encodedToDisplayMs : median.totalMs }
    }

    static func summary(_ frames: [Self]) -> Summary? {
        // Prefer pictures with the requested starting point. Occasional loss
        // of a timing datagram must not change the meaning of the headline.
        let encoded = frames.filter { $0.encodedToDisplayMs.isFinite }
        let field: KeyPath<Self, Double> = encoded.isEmpty ? \.totalMs : \.encodedToDisplayMs
        let timed = (encoded.isEmpty ? frames.filter { $0.totalMs.isFinite } : encoded)
            .sorted { $0[keyPath: field] < $1[keyPath: field] }
        guard !timed.isEmpty else { return nil }
        return Summary(median: timed[timed.count / 2], p95Ms: timed[(timed.count * 95 - 1) / 100][keyPath: field])
    }
}

final class VideoRenderer {

    let device: MTLDevice
    let layer: CAMetalLayer
    private let queue: MTLCommandQueue
    private let library: MTLLibrary
    private var pipelines: [String: MTLRenderPipelineState] = [:]
    private var reportedNoDrawable = false, reportedNoPipeline = false
    /// The stream is HDR (BT.2020, PQ): drawn into a float layer in which 1.0 is SDR white.
    private(set) var hdr = false
    /// Where SDR white sits in the HDR signal, in nits (the host says; 203 if it doesn't).
    var sdrWhite: Float = 203
    /// How many times brighter than SDR white the screen shows right now. Asked at each frame.
    var headroom: () -> Float = { 1 }
    private let sdrFormat: MTLPixelFormat

    #if os(macOS)
    struct ClickSummary {
        var total = 0
        var matched = 0
        var meanMs: Double?
        var lastMs: Double?

        mutating func record(_ ms: Double) {
            matched += 1
            let previous = meanMs ?? 0
            meanMs = previous + (ms - previous) / Double(matched)
            lastMs = ms
        }
    }

    // Only the primary live viewer needs a reference picture. The renderer lock
    // protects the state and only the serial worker maps decoder surfaces.
    private var trackClicks = false
    private var click = ClickMeasurement()
    private lazy var clickQueue = DispatchQueue(label: "remoteman.click", qos: .userInitiated)

    var clickSummary: ClickSummary {
        lock.lock()
        defer { lock.unlock() }
        return click.summary
    }

    func enableClickMeasurement() {
        lock.lock()
        trackClicks = true
        needsRedraw = true
        lock.unlock()
    }

    func resetClickSummary() {
        lock.lock()
        click.reset()
        lock.unlock()
    }

    /// NSEvent uptime seconds, fractions from the top left of the remote image.
    /// The result is milliseconds to a visible change. Motion can also trigger it.
    func measureClick(at time: Double, x: Double, y: Double) {
        lock.lock()
        click.start(at: time, x: x, y: y, now: CACurrentMediaTime())
        lock.unlock()
    }

    private func clickPresented(_ buffer: CVPixelBuffer, received: Double, at time: Double, generation: UInt64) {
        lock.lock()
        defer { lock.unlock() }
        let comparisons = click.presented(buffer, at: time, generation: generation, received: received)
        guard !comparisons.isEmpty else { return }
        clickQueue.async { [weak self] in
            let results = comparisons.map { $0.changed() }
            guard let self else { return }
            self.lock.lock()
            self.click.complete(comparisons, results: results)
            self.lock.unlock()
        }
    }
    #endif

    /// Main thread: follow the stream between SDR and HDR.
    func setHDR(_ on: Bool) {
        #if os(macOS)
            // Called for every new stream, including a restart in the same format.
            lock.lock()
            click.newStream()
            lock.unlock()
        #endif
        guard on != hdr else { return }
        hdr = on
        if #available(iOS 16.0, macOS 10.11, *) { layer.wantsExtendedDynamicRangeContent = on }
        layer.pixelFormat = on ? .rgba16Float : sdrFormat
        layer.colorspace = CGColorSpace(name: on ? CGColorSpace.extendedLinearDisplayP3 : CGColorSpace.sRGB)
        setNeedsRedraw()
    }

    /// For checking HDR: the picture's value at a point (fractions from its top left), in the
    /// viewer's linear light where 1.0 is SDR white, with nothing eased for the screen.
    func probe(x: Double, y: Double) -> SIMD4<Float>? {
        lock.lock()
        let frame = pending ?? current
        lock.unlock()
        guard let pb = frame?.pixelBuffer, let cb = queue.makeCommandBuffer() else { return nil }
        let w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb)
        let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rgba16Float, width: w, height: h, mipmapped: false)
        d.usage = [.renderTarget, .shaderRead]
        d.storageMode = .shared
        guard let target = device.makeTexture(descriptor: d) else { return nil }
        let keep = encode(pb, into: target, format: .rgba16Float, commandBuffer: cb, zoomed: false, room: 1000)
        cb.commit()
        cb.waitUntilCompleted()
        _ = keep
        var px = [Float16](repeating: 0, count: 4)
        let at = MTLRegionMake2D(min(w - 1, max(0, Int(x * Double(w)))), min(h - 1, max(0, Int(y * Double(h)))), 1, 1)
        target.getBytes(&px, bytesPerRow: 8, from: at, mipmapLevel: 0)
        return SIMD4(Float(px[0]), Float(px[1]), Float(px[2]), Float(px[3]))
    }
    private var cache: CVMetalTextureCache!
    private let lock = NSLock()
    /// The size to draw at, in pixels: the view's. Set and used on the main thread.
    var drawableSize = CGSize.zero
    private var pending: DecodedFrame?
    private var current: DecodedFrame?
    private var needsRedraw = false

    #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
    let presentationDiagnostics = PresentationDiagnostics()
    private var statsOverlay = StatsOverlay()
    private var pendingStream: UInt64 = 0
    private var adaptive = false
    var adaptivePresentation: Bool {
        get { lock.withLock { adaptive } }
        set { lock.withLock { adaptive = newValue } }
    }
    #endif

    // Metal-drawn captured host cursor (macOS captured pointer mode): keeps the view tree free
    // of AppKit subviews above CAMetalLayer so direct-to-display scanout works while captured.
    private struct CursorOverlay {
        var visible = false
        var x: Float = 0
        var y: Float = 0
        var hotX: Int = 0
        var hotY: Int = 0
        var width: Int = 0
        var height: Int = 0
        var imageId: ObjectIdentifier?
        var texture: MTLTexture?
    }
    private var cursorOverlay = CursorOverlay()
    private var cursorPipelines: [String: MTLRenderPipelineState] = [:]

    func setCapturedCursor(image: CGImage?, hotX: Int, hotY: Int, x: Float, y: Float, visible: Bool) {
        var newTex: MTLTexture?
        var newId: ObjectIdentifier?
        var width = 0, height = 0
        if visible, let image, image.width > 0, image.height > 0 {
            let id = ObjectIdentifier(image)
            newId = id
            width = image.width
            height = image.height
            lock.lock()
            let cached = (cursorOverlay.imageId == id) ? cursorOverlay.texture : nil
            lock.unlock()
            if let cached {
                newTex = cached
            } else if let data = image.dataProvider?.data {
                let bytes = CFDataGetBytePtr(data)
                let len = CFDataGetLength(data)
                let bpr = image.bytesPerRow
                if let bytes, len >= bpr * height {
                    let desc = MTLTextureDescriptor.texture2DDescriptor(
                        pixelFormat: .rgba8Unorm, width: width, height: height, mipmapped: false)
                    desc.usage = .shaderRead
                    if let tex = device.makeTexture(descriptor: desc) {
                        tex.replace(
                            region: MTLRegionMake2D(0, 0, width, height), mipmapLevel: 0,
                            withBytes: bytes, bytesPerRow: bpr)
                        newTex = tex
                    }
                }
            }
        }
        lock.lock()
        let changed = cursorOverlay.visible != (visible && newTex != nil)
            || cursorOverlay.imageId != newId
            || cursorOverlay.hotX != hotX || cursorOverlay.hotY != hotY
            || (visible && (cursorOverlay.x != x || cursorOverlay.y != y))
        cursorOverlay.visible = visible && newTex != nil
        cursorOverlay.x = x
        cursorOverlay.y = y
        cursorOverlay.hotX = hotX
        cursorOverlay.hotY = hotY
        cursorOverlay.width = width
        cursorOverlay.height = height
        cursorOverlay.imageId = newId
        cursorOverlay.texture = newTex
        if changed { needsRedraw = true }
        let startDraw = changed && Self.onArrival && !drawQueued
        if startDraw { drawQueued = true }
        lock.unlock()
        if startDraw {
            presentQueue.async { [weak self] in
                guard let self else { return }
                self.lock.lock()
                self.drawQueued = false
                self.lock.unlock()
                self.draw(sized: false)
            }
        }
    }

    private func cursorPipeline(_ format: MTLPixelFormat, hdr: Bool) -> MTLRenderPipelineState? {
        let key = "cur-\(format.rawValue)-\(hdr)"
        if let p = cursorPipelines[key] { return p }
        let d = MTLRenderPipelineDescriptor()
        d.vertexFunction = library.makeFunction(name: "rm_vertex")
        d.fragmentFunction = library.makeFunction(name: hdr ? "rm_fragment_cursor_hdr" : "rm_fragment_cursor")
        let ca = d.colorAttachments[0]!
        ca.pixelFormat = format
        ca.isBlendingEnabled = true
        ca.rgbBlendOperation = .add
        ca.alphaBlendOperation = .add
        ca.sourceRGBBlendFactor = .one
        ca.destinationRGBBlendFactor = .oneMinusSourceAlpha
        ca.sourceAlphaBlendFactor = .one
        ca.destinationAlphaBlendFactor = .oneMinusSourceAlpha
        let p = try? device.makeRenderPipelineState(descriptor: d)
        cursorPipelines[key] = p
        return p
    }

    /// Frames replaced before they were ever drawn, and frames drawn. Read under `lock` via `counters()`.
    private var superseded = 0
    private var presented = 0
    private var lastAgeAtPresentUs: Int64 = -1
    /// Every frame shown: when (uptime ns) and how old it was (µs, -1 unknown). For run summaries.
    private var shownLog: [(UInt64, Int64)] = []
    /// For each frame, ms from its arrival here to the moment the screen showed it.
    private var onScreenLog: [Double] = []
    /// From a picture's coming to its drawing being handed to the GPU, and to the GPU finishing it.
    private var commitLog: [Double] = [], gpuDoneLog: [Double] = []
    func takeStageLogs() -> (commit: [Double], gpu: [Double]) {
        lock.lock()
        defer { commitLog = []; gpuDoneLog = []; lock.unlock() }
        return (commitLog, gpuDoneLog)
    }

    /// Each frame is drawn and presented the moment it is handed over, instead of at the next tick of
    /// the display link: it reaches the screen at the screen's next refresh, up to a whole tick
    /// sooner, and frames that come unevenly are shown unevenly as they came. Set before frames come.
    /// Off by default: on the iPad Pro (120 Hz) a frame presented as it came reached the screen no
    /// sooner (median 15.0 against 14.3 ms) and the slowest 5% a frame later (30 against 20 ms):
    /// presented at a random moment it often misses the compositor's deadline for the coming
    /// refresh, where the display link's tick comes just after one. `--present arrival` to compare.
    /// Draw each picture as it comes (true), or the newest at each refresh of the screen.
    /// On the Mac as it comes, and the layer doesn't wait for the refresh to hand it over:
    /// measured 2026-11-28 from a Windows host at 2560x1440 and 144 Hz, a picture was on screen
    /// 10 ms after it came (median; 14 at the 95th percentile) and all 141 a second were shown,
    /// against 37 ms and 116 a second drawn at the refresh, and 40 ms as it comes with the wait.
    #if os(macOS)
        static var onArrival = true
    #else
        static var onArrival = false
    #endif
    private let presentQueue = DispatchQueue(label: "remoteman.present", qos: .userInteractive)
    /// The size the layer is drawn at, set on the main thread only (CAMetalLayer's own is read off it).
    private var layerSize = CGSize.zero

    /// The same, since last asked: for the figures kept each second.
    private var onScreenRecent: [FrameLatency] = []
    func takeOnScreenRecent() -> [FrameLatency] {
        lock.lock()
        defer { lock.unlock() }
        #if os(macOS)
            // Release old references even when a stationary host stops sending video.
            if trackClicks { click.expire(at: CACurrentMediaTime()) }
        #endif
        let l = onScreenRecent
        onScreenRecent = []
        return l
    }

    func takeOnScreenLog() -> [Double] {
        lock.lock()
        defer { lock.unlock() }
        let l = onScreenLog
        onScreenLog = []
        return l
    }

    /// Main thread: keep the layer's size and, when frames are drawn as they come, draw what needs
    /// drawing again (a zoom, a new size, the end of a picture). Call at each display refresh.
    func tick() {
        guard Self.onArrival else { return draw() }
        lock.lock()
        let frame = pending ?? current
        let redraw = needsRedraw
        lock.unlock()
        let size = drawingSize(hasVideo: frame != nil)
        if size.width >= 1, size.height >= 1, layer.drawableSize != size {
            layer.drawableSize = size
            setNeedsRedraw()
        }
        layerSize = layer.drawableSize
        if redraw { presentQueue.async { [weak self] in self?.draw(sized: false) } }
    }

    func takeShownLog() -> [(UInt64, Int64)] {
        lock.lock()
        defer { lock.unlock() }
        let l = shownLog
        shownLog = []
        return l
    }

    init?() {
        guard let device = MTLCreateSystemDefaultDevice(), let queue = device.makeCommandQueue() else { return nil }
        self.device = device
        self.queue = queue
        do { library = try device.makeLibrary(source: shaderSource, options: nil) } catch {
            NSLog("remoteman: shader: \(error)")
            return nil
        }
        layer = CAMetalLayer()
        layer.device = device
        #if os(macOS)
            sdrFormat = .bgr10a2Unorm
        #else
            sdrFormat = .bgra8Unorm
        #endif
        layer.pixelFormat = sdrFormat
        layer.framebufferOnly = true
        layer.colorspace = CGColorSpace(name: CGColorSpace.sRGB)
        layer.isOpaque = true
        #if os(macOS)
            // Handed to the window server at once, not held for the next refresh (see `onArrival`).
            // Keep at most 2 drawables in flight: with 3 drawables and onArrival presentation on a
            // 120 Hz display, Metal queues 2-3 frames ahead of scanout (+22 ms latency, +50% jitter).
            layer.displaySyncEnabled = false
            layer.maximumDrawableCount = 2
        #endif
        CVMetalTextureCacheCreate(nil, nil, device, nil, &cache)
    }

    private func pipeline(_ format: MTLPixelFormat, hdr: Bool, eightBit: Bool = false) -> MTLRenderPipelineState? {
        let key = "\(format.rawValue)-\(hdr)-\(eightBit)"
        if let p = pipelines[key] { return p }
        let d = MTLRenderPipelineDescriptor()
        d.vertexFunction = library.makeFunction(name: "rm_vertex")
        let frag = hdr ? "rm_fragment_hdr" : (eightBit ? "rm_fragment_8bit" : "rm_fragment")
        d.fragmentFunction = library.makeFunction(name: frag)
        d.colorAttachments[0].pixelFormat = format
        let p = try? device.makeRenderPipelineState(descriptor: d)
        pipelines[key] = p
        return p
    }

    /// Hand over a decoded frame. Any thread. The newest frame wins.
    func submit(_ f: DecodedFrame) {
        lock.lock()
        if pending != nil { superseded += 1 }
        pending = f
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
            // setHDR advances this even when a stream restarts in the same format.
            pendingStream = click.generation
        #endif
        lock.unlock()
        // One draw waiting at a time: frames that come while it waits only replace what it will
        // draw, so that a burst never queues up drawables (newest wins, as at the tick).
        if Self.onArrival {
            lock.lock()
            let start = !drawQueued
            drawQueued = true
            lock.unlock()
            if start {
                presentQueue.async { [weak self] in
                    guard let self else { return }
                    self.lock.lock()
                    self.drawQueued = false
                    self.lock.unlock()
                    self.draw(sized: false)
                }
            }
        }
    }
    private var drawQueued = false

    func clear() {
        lock.lock()
        #if os(macOS)
            click.newStream()
            click.reset()
        #endif
        pending = nil
        current = nil
        cursorOverlay.visible = false
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
            statsOverlay = StatsOverlay()
            presentationDiagnostics.reset()
        #endif
        onScreenRecent.removeAll(keepingCapacity: true)
        needsRedraw = true
        lock.unlock()
        // The next session starts with the whole picture in view.
        zoom = 1
        zoomOrigin = .zero
    }

    func setNeedsRedraw() {
        lock.lock()
        needsRedraw = true
        lock.unlock()
    }

    func counters() -> (presented: Int, superseded: Int, ageAtPresentUs: Int64) {
        lock.lock()
        defer { lock.unlock() }
        return (presented, superseded, lastAgeAtPresentUs)
    }

    /// The size of the picture being shown, in pixels, if any.
    var videoSize: CGSize? {
        lock.lock()
        defer { lock.unlock() }
        guard let pb = (pending ?? current)?.pixelBuffer else { return nil }
        return CGSize(width: CVPixelBufferGetWidth(pb), height: CVPixelBufferGetHeight(pb))
    }

    /// The view's own magnification of the picture (1: the whole picture fits), and where the
    /// magnified picture's top left sits, as fractions of the view from its top left. Set on
    /// the main thread (a pinch on iPhone and iPad); input is mapped through the same rectangle.
    var zoom: CGFloat = 1 { didSet { setNeedsRedraw() } }
    var zoomOrigin = CGPoint.zero { didSet { setNeedsRedraw() } }

    /// Where the picture sits inside a view of `bounds` (aspect fit, centred; magnified if the
    /// view is zoomed), in the view's units.
    func videoRect(in bounds: CGSize, zoomed: Bool = true) -> CGRect {
        guard let v = videoSize, v.width > 0, v.height > 0, bounds.width > 0, bounds.height > 0 else {
            return CGRect(origin: .zero, size: bounds)
        }
        let s = min(bounds.width / v.width, bounds.height / v.height)
        let z = zoomed ? max(1, zoom) : 1
        let w = v.width * s * z, h = v.height * s * z
        // A picture larger than the view covers it edge to edge; a smaller one is centred.
        func place(_ origin: CGFloat, _ size: CGFloat, _ room: CGFloat) -> CGFloat {
            size <= room ? (room - size) / 2 : min(0, max(room - size, origin))
        }
        return CGRect(
            x: place(z > 1 ? zoomOrigin.x * bounds.width : 0, w, bounds.width), y: place(z > 1 ? zoomOrigin.y * bounds.height : 0, h, bounds.height),
            width: w, height: h)
    }

    private func textures(_ pb: CVPixelBuffer) -> (MTLTexture, MTLTexture, CVMetalTexture, CVMetalTexture, Bool)? {
        guard CVPixelBufferGetPlaneCount(pb) == 2 else { return nil }
        let eightBit = CVPixelBufferGetPixelFormatType(pb) == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        let yFmt: MTLPixelFormat = eightBit ? .r8Unorm : .r16Unorm
        let cFmt: MTLPixelFormat = eightBit ? .rg8Unorm : .rg16Unorm
        var y: CVMetalTexture?
        var c: CVMetalTexture?
        CVMetalTextureCacheCreateTextureFromImage(
            nil, cache, pb, nil, yFmt, CVPixelBufferGetWidthOfPlane(pb, 0), CVPixelBufferGetHeightOfPlane(pb, 0), 0, &y)
        CVMetalTextureCacheCreateTextureFromImage(
            nil, cache, pb, nil, cFmt, CVPixelBufferGetWidthOfPlane(pb, 1), CVPixelBufferGetHeightOfPlane(pb, 1), 1, &c)
        guard let y, let c, let ty = CVMetalTextureGetTexture(y), let tc = CVMetalTextureGetTexture(c) else { return nil }
        return (ty, tc, y, c, eightBit)
    }

    private func encode(
        _ pb: CVPixelBuffer?, into target: MTLTexture, format: MTLPixelFormat, commandBuffer: MTLCommandBuffer, zoomed: Bool = true,
        drawable: CAMetalDrawable? = nil,
        room: Float? = nil
    ) -> [Any] {
        // An HDR picture into a float target keeps its light; into any other (a screenshot) it is
        // eased down to SDR white.
        let float = format == .rgba16Float
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = target
        pass.colorAttachments[0].loadAction = .clear
        pass.colorAttachments[0].clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
        pass.colorAttachments[0].storeAction = .store
        guard let enc = commandBuffer.makeRenderCommandEncoder(descriptor: pass) else { return [] }
        var keep: [Any] = []
        if pb != nil, pipeline(format, hdr: hdr) == nil, !reportedNoPipeline {
            reportedNoPipeline = true
            print("remoteman: no pipeline for format \(format.rawValue), HDR \(hdr)")
        }
        if let pb, let (ty, tc, ky, kc, eightBit) = textures(pb), let p = pipeline(format, hdr: hdr, eightBit: eightBit) {
            let tw = Double(target.width), th = Double(target.height)
            let vw = Double(CVPixelBufferGetWidth(pb)), vh = Double(CVPixelBufferGetHeight(pb))
            // The same rectangle input is mapped through, here in the target's pixels.
            _ = (vw, vh)
            let r = videoRect(in: CGSize(width: tw, height: th), zoomed: zoomed)
            var uniforms = SIMD4<Float>(
                Float(r.width / tw), Float(r.height / th), Float((r.midX / tw) * 2 - 1), Float(1 - (r.midY / th) * 2))
            enc.setRenderPipelineState(p)
            enc.setVertexBytes(&uniforms, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
            enc.setFragmentTexture(ty, index: 0)
            enc.setFragmentTexture(tc, index: 1)
            if hdr {
                var light = SIMD2<Float>(max(sdrWhite, 1), float ? (room ?? max(headroom(), 1)) : 1)
                enc.setFragmentBytes(&light, length: MemoryLayout<SIMD2<Float>>.size, index: 0)
            }
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
            keep = [ky, kc, pb]

            // Draw captured host cursor inside Metal (live view only, not probe/snapshot).
            if zoomed {
                lock.lock()
                #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
                    let stats = statsOverlay
                #endif
                let cur = cursorOverlay
                lock.unlock()
                #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
                    if let drawable { encodeStats(stats, into: drawable, encoder: enc) }
                #endif
                if cur.visible, let curTex = cur.texture, vw > 0, vh > 0,
                    let cp = cursorPipeline(format, hdr: float && hdr)
                {
                    let k = r.width / vw
                    let cw = Double(cur.width) * k
                    let ch = Double(cur.height) * k
                    let cx = r.minX + Double(cur.x) * r.width - Double(cur.hotX) * k
                    let cy = r.minY + Double(cur.y) * r.height - Double(cur.hotY) * k
                    let midX = cx + cw * 0.5
                    let midY = cy + ch * 0.5
                    var curU = SIMD4<Float>(
                        Float(cw / tw), Float(ch / th), Float((midX / tw) * 2 - 1), Float(1 - (midY / th) * 2))
                    enc.setRenderPipelineState(cp)
                    enc.setVertexBytes(&curU, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
                    enc.setFragmentTexture(curTex, index: 0)
                    enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
                    keep.append(curTex)
                }
            }
        }
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
            // The card can open before the first decoded picture arrives.
            if keep.isEmpty, let drawable {
                encodeStats(lock.withLock { statsOverlay }, into: drawable, encoder: enc)
            }
        #endif
        enc.endEncoding()
        return keep
    }

    private func drawingSize(hasVideo: Bool) -> CGSize {
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
            if !hasVideo, lock.withLock({ statsOverlay.texture != nil }) { return drawableSize }
        #endif
        return hasVideo ? drawableSize : CGSize(width: 16, height: 16)
    }

    private func reportNoDrawable() {
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
            // Retry an unconfirmed overlay change on the next tick, including a hide.
            lock.withLock {
                if statsOverlay.revision > statsOverlay.displayed { needsRedraw = true }
            }
        #endif
        guard !reportedNoDrawable else { return }
        reportedNoDrawable = true
        print("remoteman: the layer gave no drawable (format \(layer.pixelFormat.rawValue))")
    }

    /// Draw the newest frame if there is one that hasn't been shown. Call at each display refresh.
    func draw(sized: Bool = true) {
        lock.lock()
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
        var fresh = pending
        let stream = pendingStream
        let canReplace = adaptive && fresh != nil && !needsRedraw
        let generation = presentationDiagnostics.generation
        #else
        let fresh = pending
        #endif
        pending = nil
        if let fresh { current = fresh }
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
        var frame = current
        #else
        let frame = current
        #endif
        let redraw = needsRedraw
        #if os(macOS)
            let clickGeneration = trackClicks ? click.generation : nil
        #endif
        needsRedraw = false
        lock.unlock()
        guard fresh != nil || redraw else { return }
        // Release the full-size buffers while the layer is entirely black.
        if sized {
            let size = drawingSize(hasVideo: frame != nil)
            if size.width >= 1, size.height >= 1, layer.drawableSize != size { layer.drawableSize = size }
        }
        #if MAC_GPUI_REPLAY
            let waiting = DispatchTime.now().uptimeNanoseconds
        #endif
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
        let waitStart = canReplace ? DispatchTime.now().uptimeNanoseconds : 0
        let output = layer.nextDrawable()
        let ready = canReplace ? DispatchTime.now().uptimeNanoseconds : 0
        guard let drawable = output, let cb = queue.makeCommandBuffer() else {
            reportNoDrawable()
            return
        }
        if canReplace, ready - waitStart > 2_000_000, let old = fresh,
           let next = replacement(for: old, stream: stream, ready: ready) {
            frame = next
            fresh = next
        }
        let keep = encode(frame?.pixelBuffer, into: drawable.texture, format: drawable.texture.pixelFormat,
                          commandBuffer: cb, drawable: drawable)
        let ticket = fresh != nil && !keep.isEmpty ? presentationDiagnostics.beginFrame(generation: generation) : nil
        #else
        guard let drawable = layer.nextDrawable(), let cb = queue.makeCommandBuffer() else {
            reportNoDrawable()
            return
        }
        #endif
        #if !targetEnvironment(simulator)  // the simulator's drawables have no presented handler
        if let fresh {
            // When the screen really showed it, against when it came.
            let came = fresh.receivedNs
            #if MAC_GPUI_REPLAY
                let number = fresh.number
                ReplayTrace.shared.add("drawable", number, waiting, DispatchTime.now().uptimeNanoseconds)
            #endif
            // Capture only timestamps so the handler never holds a decoder surface.
            let age = fresh.ageUs, start = fresh.decodeStartNs, decoded = fresh.decodedNs, host = fresh.hostTiming
            drawable.addPresentedHandler { [weak self] d in
                guard d.presentedTime > 0, let self else { return }
                #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
                    if let ticket { self.presentationDiagnostics.presented(ticket, at: d.presentedTime) }
                #endif
                #if MAC_GPUI_REPLAY
                    ReplayTrace.shared.add("display", number, UInt64(d.presentedTime * 1e9), 0)
                #endif
                guard let timing = FrameLatency(ageUs: age, receivedNs: came, decodeStartNs: start,
                                                decodedNs: decoded, presentedTime: d.presentedTime, host: host) else { return }
                self.lock.lock()
                if self.onScreenLog.count < 200_000 { self.onScreenLog.append(timing.localMs) }
                if self.onScreenRecent.count < 2_000 { self.onScreenRecent.append(timing) }
                self.lock.unlock()
            }
        }
        #endif
        #if !os(macOS) || !REMOTEMAN_GPUI || MAC_GPUI_REPLAY
        let keep = encode(frame?.pixelBuffer, into: drawable.texture, format: layer.pixelFormat, commandBuffer: cb)
        #endif
        #if os(macOS)
        if let clickGeneration, let frame, !keep.isEmpty {
            let buffer = frame.pixelBuffer, received = Double(frame.receivedNs) / 1e9
            drawable.addPresentedHandler { [weak self] d in
                self?.clickPresented(buffer, received: received, at: d.presentedTime, generation: clickGeneration)
            }
        }
        #endif
        cb.present(drawable)
        // With no picture left to show, the decoded pictures the texture cache still holds go
        // back once this (black) frame is done.
        let cache = frame == nil ? self.cache : nil
        let came = fresh?.receivedNs
        #if MAC_GPUI_REPLAY
            let gpuFrame = fresh?.number
        #endif
        cb.addCompletedHandler { [weak self] done in
            _ = keep
            if let cache { CVMetalTextureCacheFlush(cache, 0) }
            #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
                if let ticket { self?.presentationDiagnostics.gpuEnded(ticket, at: done.gpuEndTime) }
            #endif
            // When the GPU had finished drawing it, against when it came.
            if let came, let self, done.gpuEndTime > 0 {
                #if MAC_GPUI_REPLAY
                    if let n = gpuFrame { ReplayTrace.shared.add("gpu", n, UInt64(done.gpuEndTime * 1e9), 0) }
                #endif
                let ms = (done.gpuEndTime * 1e9 - Double(came)) / 1e6
                self.lock.lock()
                if self.gpuDoneLog.count < 200_000 { self.gpuDoneLog.append(ms) }
                self.lock.unlock()
            }
        }
        cb.commit()
        if let came {
            let ms = Double(DispatchTime.now().uptimeNanoseconds - came) / 1e6
            lock.lock()
            if commitLog.count < 200_000 { commitLog.append(ms) }
            lock.unlock()
        }
        if let fresh {
            let now = DispatchTime.now().uptimeNanoseconds
            lock.lock()
            presented += 1
            lastAgeAtPresentUs = fresh.ageUs < 0 ? -1 : fresh.ageUs + Int64((now - fresh.receivedNs) / 1000)
            if shownLog.count < 200_000 { shownLog.append((now, lastAgeAtPresentUs)) }
            lock.unlock()
        }
    }

    /// The frame on screen, drawn through the same shader into an 8-bit image (for screenshots).
    func snapshot() -> CGImage? {
        lock.lock()
        let frame = pending ?? current
        lock.unlock()
        guard let pb = frame?.pixelBuffer else { return nil }
        let w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb)
        let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: w, height: h, mipmapped: false)
        d.usage = [.renderTarget, .shaderRead]
        d.storageMode = .shared
        guard let target = device.makeTexture(descriptor: d), let cb = queue.makeCommandBuffer() else { return nil }
        let keep = encode(pb, into: target, format: .bgra8Unorm, commandBuffer: cb, zoomed: false)
        guard !keep.isEmpty else { return nil }
        withExtendedLifetime(keep) {
            cb.commit()
            cb.waitUntilCompleted()
        }
        guard cb.status == .completed else { return nil }
        var bytes = [UInt8](repeating: 0, count: w * h * 4)
        target.getBytes(&bytes, bytesPerRow: w * 4, from: MTLRegionMake2D(0, 0, w, h), mipmapLevel: 0)
        guard let provider = CGDataProvider(data: Data(bytes) as CFData) else { return nil }
        return CGImage(
            width: w, height: h, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: w * 4,
            space: CGColorSpace(name: CGColorSpace.sRGB)!,
            bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue),
            provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
    }
}

#if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
extension VideoRenderer {
    // Called only for a fresh frame after a long nextDrawable wait. Leave a
    // redraw, stream change or format transition to its own queued draw.
    private func replacement(for old: DecodedFrame, stream: UInt64, ready: UInt64) -> DecodedFrame? {
        lock.withLock {
            guard adaptive, !needsRedraw, stream == click.generation, pendingStream == stream,
                  let next = pending, next.decoderID == old.decoderID, next.number > old.number,
                  next.decodedNs > old.decodedNs, next.decodedNs <= ready,
                  CVPixelBufferGetWidth(next.pixelBuffer) == CVPixelBufferGetWidth(old.pixelBuffer),
                  CVPixelBufferGetHeight(next.pixelBuffer) == CVPixelBufferGetHeight(old.pixelBuffer),
                  CVPixelBufferGetPixelFormatType(next.pixelBuffer) == CVPixelBufferGetPixelFormatType(old.pixelBuffer)
            else { return nil }
            pending = nil
            current = next
            superseded += 1
            return next
        }
    }

    private struct StatsOverlay {
        let generation = UUID()
        var texture: MTLTexture?
        var shaderFailure: (@MainActor () -> Void)?
        var origin = CGPoint.zero
        var revision = 0
        var displayed = 0
        var displayedVisible = false
    }

    var statsRevisions: (uploaded: Int, displayed: Int, visible: Bool) {
        lock.withLock { (statsOverlay.revision, statsOverlay.displayed, statsOverlay.displayedVisible) }
    }

    /// Accept premultiplied RGBA in the layer's primaries. Positions are in drawable pixels.
    func uploadStats(_ image: CGImage, at origin: CGPoint, shaderFailure: @escaping @MainActor () -> Void) -> Bool {
        let w = image.width, h = image.height
        guard (1...16384).contains(w), (1...16384).contains(h),
              image.bitsPerComponent == 8, image.bitsPerPixel == 32, image.bytesPerRow >= w * 4,
              image.alphaInfo == .premultipliedLast,
              image.bitmapInfo.intersection(.byteOrderMask) == .byteOrder32Big,
              let data = image.dataProvider?.data, let bytes = CFDataGetBytePtr(data),
              CFDataGetLength(data) / h >= image.bytesPerRow else { return false }
        let desc = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rgba8Unorm, width: w, height: h,
                                                           mipmapped: false)
        desc.usage = .shaderRead
        guard let texture = device.makeTexture(descriptor: desc) else { return false }
        withExtendedLifetime(data) {
            texture.replace(region: MTLRegionMake2D(0, 0, w, h), mipmapLevel: 0,
                            withBytes: bytes, bytesPerRow: image.bytesPerRow)
        }
        // In-flight command buffers retain the previous texture. Show the first
        // upload even on an idle stream and let periodic updates ride the video.
        lock.withLock {
            if statsOverlay.texture == nil { needsRedraw = true }
            statsOverlay.texture = texture
            statsOverlay.shaderFailure = shaderFailure
            statsOverlay.origin = origin
            statsOverlay.revision += 1
        }
        return true
    }

    func moveStats(to origin: CGPoint) {
        lock.withLock {
            statsOverlay.origin = origin
            statsOverlay.revision += 1
            needsRedraw = true
        }
    }

    func hideStats() {
        lock.withLock {
            statsOverlay.texture = nil
            statsOverlay.shaderFailure = nil
            statsOverlay.revision += 1
            needsRedraw = true
        }
    }

    private func encodeStats(_ stats: StatsOverlay, into drawable: CAMetalDrawable, encoder: MTLRenderCommandEncoder) {
        let generation = stats.generation, revision = stats.revision
        if let texture = stats.texture {
            let target = drawable.texture
            let width = Double(target.width), height = Double(target.height)
            // A queued draw can still get the tiny black drawable from the idle layer.
            guard width > 16 || height > 16 else { return }
            let format = target.pixelFormat
            guard let pipeline = cursorPipeline(format, hdr: format == .rgba16Float) else {
                DispatchQueue.main.async { [weak self] in
                    guard let self else { return }
                    let callback = self.lock.withLock {
                        self.statsOverlay.generation == generation && self.statsOverlay.revision == revision
                            ? self.statsOverlay.shaderFailure : nil
                    }
                    callback?()
                }
                return
            }
            let w = Double(texture.width), h = Double(texture.height)
            let x = Double(stats.origin.x), y = Double(stats.origin.y)
            var rect = SIMD4<Float>(Float(w / width), Float(h / height),
                                    Float((2 * x + w) / width - 1), Float(1 - (2 * y + h) / height))
            encoder.setRenderPipelineState(pipeline)
            encoder.setVertexBytes(&rect, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
            encoder.setFragmentTexture(texture, index: 0)
            encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        }

        // Confirm both draws and hides only once a drawable reaches the screen.
        guard revision > stats.displayed else { return }
        let visible = stats.texture != nil
        drawable.addPresentedHandler { [weak self] d in
            guard let self, d.presentedTime > 0 else { return }
            self.lock.withLock {
                guard self.statsOverlay.generation == generation, revision > self.statsOverlay.displayed else { return }
                self.statsOverlay.displayed = revision
                self.statsOverlay.displayedVisible = visible
            }
        }
    }
}
#endif

#if os(macOS)
extension VideoRenderer {
    struct ClickMeasurement {
        private static let timeout = 1.5
        private(set) var summary = ClickSummary()
        private(set) var generation: UInt64 = 0
        private var latest: (buffer: CVPixelBuffer, time: Double)?
        private var pending: [Press] = []
        private var outstanding = 0

        private struct Press {
            let id: Int
            let time, x, y: Double
            var baseline: CVPixelBuffer
        }

        // Keep the last confirmed picture for a reset on a stationary desktop.
        mutating func reset() {
            summary = ClickSummary()
            invalidate()
        }

        mutating func newStream() {
            latest = nil
            invalidate()
        }

        private mutating func invalidate() {
            generation &+= 1
            pending.removeAll(keepingCapacity: true)
        }

        mutating func start(at time: Double, x: Double, y: Double, now: Double) {
            summary.total += 1
            guard time > 0, time <= now, now - time < Self.timeout,
                  (0...1).contains(x), (0...1).contains(y),
                  let latest, latest.time <= time else { return }
            // One change in overlapping sample regions should only count once.
            // Independent targets can respond in either order. Bound retained surfaces.
            let w = Double(CVPixelBufferGetWidth(latest.buffer))
            let h = Double(CVPixelBufferGetHeight(latest.buffer))
            pending.removeAll { time - $0.time > Self.timeout ||
                (abs($0.x - x) * w <= 48 && abs($0.y - y) * h <= 48) }
            if pending.count == 4 { pending.removeFirst() }
            pending.append(Press(id: summary.total, time: time, x: x, y: y, baseline: latest.buffer))
        }

        mutating func expire(at time: Double) {
            // Allow work already submitted before the deadline to finish.
            if outstanding == 0 { pending.removeAll { time - $0.time > Self.timeout } }
        }

        mutating func presented(_ buffer: CVPixelBuffer, at time: Double, generation id: UInt64,
                                received: Double) -> [Comparison] {
            guard id == generation, time.isFinite, time > (latest?.time ?? 0) else { return [] }
            latest = (buffer, time)
            guard !pending.isEmpty else { return [] }
            expire(at: time)
            var batch: [Comparison] = []
            for i in pending.indices {
                let event = pending[i]
                guard time - event.time <= Self.timeout else { continue }
                // A frame already on the Mac at mouse-down cannot contain the response.
                guard time > event.time, received > event.time else {
                    pending[i].baseline = buffer
                    continue
                }
                batch.append(Comparison(generation: id, press: event.id, ms: (time - event.time) * 1000,
                                        x: event.x, y: event.y, before: event.baseline, after: buffer))
            }
            guard !batch.isEmpty else { return [] }
            guard outstanding < 2 else {
                invalidate()
                return []
            }
            outstanding += 1
            return batch
        }

        mutating func complete(_ batch: [Comparison], results: [Bool?]) {
            outstanding -= 1
            for (comparison, changed) in zip(batch, results) {
                guard comparison.generation == generation, changed != false,
                      let i = pending.firstIndex(where: { $0.id == comparison.press }) else { continue }
                pending.remove(at: i)
                if changed == true { summary.record(comparison.ms) }
            }
        }

        struct Comparison {
            let generation: UInt64
            let press: Int
            let ms: Double
            let x, y: Double
            let before, after: CVPixelBuffer

            // Compare video alone, before the viewer overlays its pointer. Sample every
            // other pixel within 24 source pixels. Require several changes well above
            // small codec fluctuations, including colour changes at constant luma.
            func changed() -> Bool? {
                let w = CVPixelBufferGetWidth(before), h = CVPixelBufferGetHeight(before)
                let format = CVPixelBufferGetPixelFormatType(before)
                guard w == CVPixelBufferGetWidth(after), h == CVPixelBufferGetHeight(after),
                      format == CVPixelBufferGetPixelFormatType(after) else { return nil }
                let scale: Int
                switch format {
                case kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange: scale = 2
                case kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange: scale = 1
                default: return nil
                }
                if before === after { return false }
                guard CVPixelBufferLockBaseAddress(before, .readOnly) == kCVReturnSuccess else { return nil }
                defer { CVPixelBufferUnlockBaseAddress(before, .readOnly) }
                guard CVPixelBufferLockBaseAddress(after, .readOnly) == kCVReturnSuccess else { return nil }
                defer { CVPixelBufferUnlockBaseAddress(after, .readOnly) }

                let cx = min(w - 1, Int(x * Double(w))), cy = min(h - 1, Int(y * Double(h)))
                for plane in 0...1 {
                    guard let a = CVPixelBufferGetBaseAddressOfPlane(before, plane),
                          let b = CVPixelBufferGetBaseAddressOfPlane(after, plane) else { return nil }
                    let rowA = CVPixelBufferGetBytesPerRowOfPlane(before, plane)
                    let rowB = CVPixelBufferGetBytesPerRowOfPlane(after, plane)
                    let divisor = plane == 0 ? 1 : scale
                    let channels = plane + 1
                    var count = 0
                    for j in stride(from: max(0, cy - 24), through: min(h - 1, cy + 24), by: 2) {
                        let p = (a + j / divisor * rowA).assumingMemoryBound(to: UInt16.self)
                        let q = (b + j / divisor * rowB).assumingMemoryBound(to: UInt16.self)
                        for i in stride(from: max(0, cx - 24), through: min(w - 1, cx + 24), by: 2) {
                            let k = i / divisor * channels
                            // 48 code values in the high ten bits of each 16-bit channel.
                            if abs(Int(p[k]) - Int(q[k])) >= 48 << 6 ||
                                (plane == 1 && abs(Int(p[k + 1]) - Int(q[k + 1])) >= 48 << 6) {
                                count += 1
                                if count >= 8 { return true }
                            }
                        }
                    }
                }
                return false
            }
        }
    }
}
#endif
