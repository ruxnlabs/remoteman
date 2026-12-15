// Metal presentation: the decoder's 10-bit biplanar pixel buffers become two textures with no
// copy, a shader turns BT.709 limited-range YCbCr into RGB, and the newest frame is drawn at
// each display refresh.
import CoreVideo
import Foundation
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
        let fromEncoder: Bool
        var medianMs: Double { fromEncoder ? median.encodedToDisplayMs : median.totalMs }
    }

    static func summary(_ frames: [Self], fromCapture: Bool = false) -> Summary? {
        // Prefer pictures with the requested starting point. Occasional loss
        // of a timing datagram must not change the meaning of the headline.
        let encoded = fromCapture ? [] : frames.filter { $0.encodedToDisplayMs.isFinite }
        let field: KeyPath<Self, Double> = encoded.isEmpty ? \.totalMs : \.encodedToDisplayMs
        let timed = (encoded.isEmpty ? frames.filter { $0.totalMs.isFinite } : encoded)
            .sorted { $0[keyPath: field] < $1[keyPath: field] }
        guard !timed.isEmpty else { return nil }
        return Summary(median: timed[timed.count / 2], p95Ms: timed[(timed.count * 95 - 1) / 100][keyPath: field],
                       fromEncoder: !encoded.isEmpty)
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
    // The renderer lock protects both the overlay and its presentation history.
    struct CursorOptions: Equatable {
        let predict, adaptive, quality, stable, direct: Bool
        let timing, shadow, crossover: Bool

        init(_ env: [String: String]) {
            predict = (env["RM_CURSOR_PREDICT"] ?? "1") == "1"
            adaptive = env["RM_CURSOR_ADAPT"] != "0"
            quality = env["RM_CURSOR_QUALITY"] != "0"
            stable = (env["RM_CURSOR_STABLE"] ?? "1") == "1" && adaptive && quality
            direct = (env["RM_CURSOR_DIRECT"] ?? "1") == "1"
            timing = env["RM_CURSOR_TIMING"] == "1"
            shadow = env["RM_CURSOR_SHADOW"] == "1"
            crossover = env["RM_CURSOR_ABBA"] == "1"
        }
    }
    static let cursorOptions = CursorOptions(ProcessInfo.processInfo.environment)
    private static let timeCursor = cursorOptions.timing
    private static let scoreCursor = timeCursor || cursorOptions.shadow
    // RawMouse and nextDrawable never acquire the renderer lock to log an event.
    // cursorTiming itself is always accessed under that lock, including first use.
    private let cursorProbes: CursorProbes? = timeCursor ? CursorProbes() : nil
    private lazy var cursorTiming = cursorProbes.map { CursorTiming(probes: $0) }

    func cursorInput(at ns: UInt64) {
        cursorProbes?.input.offer(ns)
    }
    private var cursorPresentation: CursorPresentation? = scoreCursor ? CursorPresentation() : nil
    private var captureEpoch: UInt64 = 0
    var scoresCursor: Bool { Self.scoreCursor }

    enum CursorRoute { case main, direct, busy, overlay, stale, size, prediction }

    // Independent of the renderer lock. Count offered batches even when the
    // main queue coalesces them before placing a single cursor texture.
    final class CursorBatches {
        struct Counts {
            var sent = 0, direct = 0, main = 0, busy = 0, overlay = 0, stale = 0, size = 0, prediction = 0
            var appKit = 0, unanchored = 0, switches = 0, turns = 0
            var anchor = CursorTiming.Metric()
            var fallback: Int { sent - direct - main }
            var raw: Int { sent + unanchored }

            func report() {
                guard sent + appKit + unanchored > 0 else { return }
                print("remoteman: cursor paths main=\(main) lock=\(busy) overlay=\(overlay)"
                      + " stale=\(stale) size=\(size) prediction=\(prediction) unanchored=\(unanchored)"
                      + " appkit=\(appKit) switches=\(switches) reversals=\(turns) anchor_ms[\(anchor.summary)]")
            }
        }
        private let lock = NSLock()
        private var counts = Counts()
        func sent(_ route: CursorRoute?, at ns: UInt64, raw: Bool, anchorNs: UInt64?,
                  switched: Bool, reversed: Bool) {
            lock.withLock {
                if switched { counts.switches += 1 }
                if reversed { counts.turns += 1 }
                guard raw else { counts.appKit += 1; return }
                guard let route else { counts.unanchored += 1; return }
                counts.sent += 1
                switch route {
                case .main: counts.main += 1
                case .direct: counts.direct += 1
                case .busy: counts.busy += 1
                case .overlay: counts.overlay += 1
                case .stale: counts.stale += 1
                case .size: counts.size += 1
                case .prediction: counts.prediction += 1
                }
                if let anchorNs, ns >= anchorNs { counts.anchor.add(Double(ns - anchorNs) / 1e6, at: ns) }
            }
        }
        func take() -> Counts {
            lock.withLock {
                defer { counts = Counts() }
                return counts
            }
        }
    }
    let cursorBatches: CursorBatches? = timeCursor ? CursorBatches() : nil

    // Called at the boundary between two routes while RawMouse excludes
    // new sends. Summarize the detached sample buffers after releasing both locks.
    func endCursorBlock() -> ((Bool) -> Void)? {
        guard let batches = cursorBatches?.take() else { return nil }
        lock.lock()
        let timing = cursorTiming?.finish()
        let scoring = cursorPresentation?.finish()
        captureEpoch &+= 1
        cursorOverlay.inputNs = nil
        lock.unlock()
        return { direct in
            timing?.report(batches: batches, direct: direct)
            scoring?.report()
            batches.report()
        }
    }

    func resetCursorCapture(releasing: Bool = false) {
        lock.withLock {
            captureEpoch &+= 1
            // Keep the last reading on release so the user can inspect it.
            // A new capture and a new stream each start a fresh measurement.
            if !releasing, inputMeter != nil { inputMeter = InputMeter() }
            cursorPresentation?.reset()
            cursorOverlay.stamp = nil
            cursorOverlay.inputNs = nil
        }
    }

    func cursorPress(id: UInt64, at time: Double, motion: UInt64?, predicted: SIMD2<Float>?,
                     shadow: SIMD2<Float>?, width: Int, height: Int, context: CursorPresentation.Context) {
        lock.withLock {
            cursorPresentation?.press(id: id, at: time, motion: motion, predicted: predicted,
                                      shadow: shadow, width: width, height: height, context: context)
        }
    }

    func cursorReceipt(id: UInt64, motion: UInt64, point: SIMD2<Float>, before: SIMD2<Float>?, receivedNs: UInt64) {
        lock.withLock {
            inputMeter?.confirm(id, received: receivedNs)
            cursorPresentation?.receipt(id: id, motion: motion, x: point.x, y: point.y,
                                        before: before, receivedNs: receivedNs)
        }
    }

    func cursorFollowup(id: UInt64, point: SIMD2<Float>, receivedNs: UInt64) {
        lock.withLock { cursorPresentation?.followup(id: id, point: point, receivedNs: receivedNs) }
    }

    // Enabled only on the expert page. All writes happen under the renderer
    // lock. Never block the raw mouse queue or record coordinates in a log.
    struct InputReadings {
        var cursorMs: Double?
        var clickMs: Double?
        var missingReply = false
    }
    struct InputMeter {
        let start = DispatchTime.now().uptimeNanoseconds
        private var presses: [UInt64: Double] = [:]
        private var reply: (time: UInt64, ms: Double)?
        private var lastTime: Double = 0
        private var lastPoint: SIMD2<Float>?
        private var lastInput: UInt64 = 0
        private var moves: [Double] = []
        private var readMoves = false

        mutating func press(_ id: UInt64, at time: Double) {
            guard id != 0 else { return }
            if presses.count >= 32, let first = presses.min(by: { $0.value < $1.value }) {
                presses.removeValue(forKey: first.key)
            }
            presses[id] = time
        }
        mutating func confirm(_ id: UInt64, received: UInt64) {
            guard let time = presses.removeValue(forKey: id), received > (reply?.time ?? 0) else { return }
            let ms = (Double(received) / 1e9 - time) * 1000
            if ms >= 0 { reply = (received, ms) }
        }
        mutating func presented(_ time: Double, input: UInt64?, point: SIMD2<Float>?) {
            guard time > lastTime, time * 1e9 >= Double(start) else { return }
            lastTime = time
            defer { lastPoint = point }
            guard let input, input >= start, input > lastInput, time * 1e9 >= Double(input) else { return }
            lastInput = input
            guard let point, let lastPoint, point != lastPoint else { return }
            // Replace the previous window only when a new movement actually
            // reached the screen. A quiet half-second is not a measurement.
            if readMoves { moves = []; readMoves = false }
            guard moves.count < 1024 else { return }
            moves.append((time - Double(input) / 1e9) * 1000)
        }
        mutating func take() -> (moves: [Double], click: Double?, missingReply: Bool) {
            readMoves = true
            let now = Double(DispatchTime.now().uptimeNanoseconds) / 1e9
            let lastReply = Double(reply?.time ?? 0) / 1e9
            let missing = presses.values.contains { $0 > lastReply && now - $0 >= 1 }
            return (moves, reply?.ms, missing)
        }
    }
    private var inputMeter: InputMeter?
    var measuringInputs: Bool { lock.withLock { inputMeter != nil } }
    func measureInputs(_ enabled: Bool) {
        lock.withLock {
            if enabled != (inputMeter != nil) { inputMeter = enabled ? InputMeter() : nil }
        }
    }
    func noteButton(_ id: UInt64, at time: Double) {
        lock.withLock { inputMeter?.press(id, at: time) }
    }
    func inputReadings() -> InputReadings {
        guard let batch = lock.withLock({ inputMeter?.take() }) else { return InputReadings() }
        let sorted = batch.moves.sorted()
        return InputReadings(cursorMs: sorted.isEmpty ? nil : sorted[sorted.count / 2],
                             clickMs: batch.click, missingReply: batch.missingReply)
    }

    private var videoGeneration: UInt64 = 0
    #endif

    /// Main thread: follow the stream between SDR and HDR.
    func setHDR(_ on: Bool) {
        #if os(macOS)
            // Called for every new stream, including a restart in the same format.
            lock.lock()
            videoGeneration &+= 1
            cursorTiming?.newStream()
            captureEpoch &+= 1
            if inputMeter != nil { inputMeter = InputMeter() }
            cursorPresentation?.reset()
            cursorOverlay.stamp = nil
            cursorOverlay.inputNs = nil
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
    func probe(x: Double, y: Double, includeCursor: Bool = false) -> SIMD4<Float>? {
        lock.lock()
        let frame = pending ?? current
        lock.unlock()
        guard let pb = frame?.pixelBuffer, let cb = queue.makeCommandBuffer() else { return nil }
        let w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb)
        let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rgba16Float, width: w, height: h, mipmapped: false)
        d.usage = [.renderTarget, .shaderRead]
        d.storageMode = .shared
        guard let target = device.makeTexture(descriptor: d) else { return nil }
        let keep = encode(pb, into: target, format: .rgba16Float, commandBuffer: cb, zoomed: includeCursor, room: 1000).keep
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
    // At most one job can wait behind a draw. A direct position is read
    // late, during encoding, while a size/zoom change still needs a redraw.
    struct DrawRequests {
        var redraw = false, cursor = false
        private var queued = false
        var needed: Bool { redraw || cursor }

        mutating func enqueue() -> Bool {
            guard !queued else { return false }
            queued = true
            return true
        }

        mutating func begin(fromQueue: Bool) -> (needed: Bool, cursor: Bool) {
            if fromQueue { queued = false }
            defer { redraw = false; cursor = false }
            return (needed, cursor)
        }
    }
    private var requests = DrawRequests()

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
    // The main thread owns shape and visibility. Compare snapshots from the
    // same capture so an earlier main-thread read cannot undo a raw update.
    struct CursorStamp {
        let capture: UUID
        let sequence: UInt64
        let motion: UInt64?
        let inputNs, firstNs: UInt64?
        let width, height: Int
        // Trackpads use the AppKit callback. Keep it separate from raw mouse
        // timestamps so it cannot change the hardware mouse diagnostics.
        var appKitNs: UInt64? = nil

        func succeeds(_ older: Self) -> Bool {
            capture == older.capture && width == older.width && height == older.height && sequence > older.sequence
        }
    }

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
        var stamp: CursorStamp?
        #if os(macOS)
            var inputNs: UInt64?
        #endif
    }
    private var cursorOverlay = CursorOverlay()
    private var cursorPipelines: [String: MTLRenderPipelineState] = [:]

    func setCapturedCursor(image: CGImage?, hotX: Int, hotY: Int, x: Float, y: Float, visible: Bool,
                           stamp: CursorStamp? = nil) {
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
        let newer = visible && newTex != nil && stamp.map { cursorOverlay.stamp?.succeeds($0) == true } == true
        let x = newer ? cursorOverlay.x : x
        let y = newer ? cursorOverlay.y : y
        if !newer { cursorOverlay.stamp = visible && newTex != nil ? stamp : nil }
        let changed = cursorOverlay.visible != (visible && newTex != nil)
            || cursorOverlay.imageId != newId
            || cursorOverlay.hotX != hotX || cursorOverlay.hotY != hotY
            || (visible && (cursorOverlay.x != x || cursorOverlay.y != y))
        #if os(macOS)
            if cursorTiming != nil {
                let moved = !cursorOverlay.visible || cursorOverlay.x != x || cursorOverlay.y != y
                cursorOverlay.inputNs = cursorTiming?.update(inputNs: cursorOverlay.stamp?.inputNs,
                                                            moved: moved, previous: cursorOverlay.inputNs)
            }
        #endif
        cursorOverlay.visible = visible && newTex != nil
        cursorOverlay.x = x
        cursorOverlay.y = y
        cursorOverlay.hotX = hotX
        cursorOverlay.hotY = hotY
        cursorOverlay.width = width
        cursorOverlay.height = height
        cursorOverlay.imageId = newId
        cursorOverlay.texture = newTex
        endCursorUpdate(changed: changed)
    }

    #if os(macOS)
    // No AppKit, resource creation, drawable acquisition or lock wait here.
    // If busy, the caller schedules the regular coalescing main-thread path.
    func moveCapturedCursor(x: Float, y: Float, stamp: CursorStamp) -> CursorRoute {
        guard lock.try() else { return .busy }
        guard cursorOverlay.visible, let old = cursorOverlay.stamp, old.capture == stamp.capture
        else { lock.unlock(); return .overlay }
        guard stamp.sequence > old.sequence else { lock.unlock(); return .stale }
        guard stamp.width == old.width, stamp.height == old.height, let pb = (pending ?? current)?.pixelBuffer,
              CVPixelBufferGetWidth(pb) == stamp.width, CVPixelBufferGetHeight(pb) == stamp.height
        else { lock.unlock(); return .size }
        let moved = cursorOverlay.x != x || cursorOverlay.y != y
        cursorOverlay.inputNs = cursorTiming?.update(inputNs: stamp.inputNs, moved: moved, previous: cursorOverlay.inputNs)
        cursorOverlay.stamp = stamp
        cursorOverlay.x = x
        cursorOverlay.y = y
        endCursorUpdate(changed: moved, direct: true)
        return .direct
    }
    #endif

    // Called with lock held. Share the same redraw slot as incoming video.
    private func endCursorUpdate(changed: Bool, direct: Bool = false) {
        if changed {
            if direct { requests.cursor = true }
            else { requests.redraw = true }
        }
        unlockAndScheduleDraw(changed)
    }

    // All producers, including the display tick, use the same slot. Release
    // it atomically with taking pending video and redraws in draw().
    private func unlockAndScheduleDraw(_ requested: Bool) {
        let start = requested && Self.onArrival && requests.enqueue()
        lock.unlock()
        if start { presentQueue.async { [weak self] in self?.draw(sized: false) } }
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
        let redraw = requests.needed
        lock.unlock()
        let size = drawingSize(hasVideo: frame != nil)
        if size.width >= 1, size.height >= 1, layer.drawableSize != size {
            layer.drawableSize = size
            setNeedsRedraw()
        }
        layerSize = layer.drawableSize
        if redraw {
            lock.lock()
            unlockAndScheduleDraw(requests.needed)
        }
    }

    func takeShownLog() -> [(UInt64, Int64)] {
        lock.lock()
        defer { lock.unlock() }
        let l = shownLog
        shownLog = []
        return l
    }

    init?(layer: CAMetalLayer = CAMetalLayer()) {
        guard let device = MTLCreateSystemDefaultDevice(), let queue = device.makeCommandQueue() else { return nil }
        self.device = device
        self.queue = queue
        do { library = try device.makeLibrary(source: shaderSource, options: nil) } catch {
            NSLog("remoteman: shader: \(error)")
            return nil
        }
        self.layer = layer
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
            pendingStream = videoGeneration
        #endif
        unlockAndScheduleDraw(true)
    }

    func clear() {
        lock.lock()
        #if os(macOS)
            videoGeneration &+= 1
            cursorOverlay.inputNs = nil
            cursorOverlay.stamp = nil
            captureEpoch &+= 1
            inputMeter = nil
            let scoring = cursorPresentation?.finish()
            let samples = cursorTiming?.finish()
        #endif
        pending = nil
        current = nil
        cursorOverlay.visible = false
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
            statsOverlay = StatsOverlay()
            presentationDiagnostics.reset()
        #endif
        onScreenRecent.removeAll(keepingCapacity: true)
        requests.cursor = false
        requests.redraw = true
        lock.unlock()
        // The next session starts with the whole picture in view.
        zoom = 1
        zoomOrigin = .zero
        #if os(macOS)
            let batches = cursorBatches?.take()
            samples?.report(batches: batches, direct: Self.cursorOptions.direct)
            scoring?.report()
            batches?.report()
        #endif
    }

    func setNeedsRedraw() {
        lock.lock()
        requests.redraw = true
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

    #if os(macOS)
    // Value snapshot only. A presentation handler must not retain the texture
    // or a decoder surface while waiting for the compositor.
    private struct CursorFrame {
        var visible = false
        var x: Float = 0, y: Float = 0
        var hotX = 0, hotY = 0, width = 0, height = 0
        var stamp: CursorStamp?
    }
    #endif
    private struct Encoded {
        var keep: [Any] = []
        #if os(macOS)
            var cursor = CursorFrame()
            var measuredInput: UInt64?
            var motionNs: UInt64?
            var inputNs: UInt64?
        #endif
    }

    private func encode(
        _ pb: CVPixelBuffer?, into target: MTLTexture, format: MTLPixelFormat, commandBuffer: MTLCommandBuffer, zoomed: Bool = true,
        drawable: CAMetalDrawable? = nil,
        room: Float? = nil, presenting: Bool = false
    ) -> Encoded {
        // An HDR picture into a float target keeps its light; into any other (a screenshot) it is
        // eased down to SDR white.
        let float = format == .rgba16Float
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = target
        pass.colorAttachments[0].loadAction = .clear
        pass.colorAttachments[0].clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
        pass.colorAttachments[0].storeAction = .store
        var result = Encoded()
        guard let enc = commandBuffer.makeRenderCommandEncoder(descriptor: pass) else { return result }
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
            result.keep = [ky, kc, pb]

            // Draw captured host cursor inside Metal (live view only, not probe/snapshot).
            if zoomed {
                lock.lock()
                #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
                    let stats = statsOverlay
                #endif
                let cur = cursorOverlay
                #if os(macOS)
                    // This drawable already includes moves received during
                    // nextDrawable(). A probe must never consume a pending draw.
                    if presenting, cur.stamp?.width == Int(vw), cur.stamp?.height == Int(vh) {
                        requests.cursor = false
                    }
                    let measuring = inputMeter != nil
                    result.motionNs = cursorTiming?.motionNs
                #endif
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
                    result.keep.append(curTex)
                    #if os(macOS)
                        if Self.scoreCursor || measuring, cx < tw, cy < th, cx + cw > 0, cy + ch > 0 {
                            let stamp = cur.stamp.flatMap { $0.width == Int(vw) && $0.height == Int(vh) ? $0 : nil }
                            result.cursor = CursorFrame(visible: true, x: cur.x, y: cur.y,
                                hotX: cur.hotX, hotY: cur.hotY, width: Int(vw), height: Int(vh), stamp: stamp)
                            result.inputNs = stamp == nil ? nil : cur.inputNs
                            if measuring { result.measuredInput = stamp?.inputNs ?? stamp?.appKitNs }
                        }
                    #endif
                }
            }
        }
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
            // The card can open before the first decoded picture arrives.
            if result.keep.isEmpty, let drawable {
                encodeStats(lock.withLock { statsOverlay }, into: drawable, encoder: enc)
            }
        #endif
        enc.endEncoding()
        return result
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
                if statsOverlay.revision > statsOverlay.displayed { requests.redraw = true }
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
        let canReplace = adaptive && fresh != nil && !requests.redraw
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
        let request = requests.begin(fromQueue: !sized)
        #if os(macOS)
            let readInputs = inputMeter != nil
            let timingGeneration = cursorTiming?.generation
            let epoch = captureEpoch
        #endif
        lock.unlock()
        guard fresh != nil || request.needed else { return }
        if sized {
            let size = drawingSize(hasVideo: frame != nil)
            if size.width >= 1, size.height >= 1, layer.drawableSize != size { layer.drawableSize = size }
        }
        #if MAC_GPUI_REPLAY
            let waiting = DispatchTime.now().uptimeNanoseconds
        #endif
        #if os(macOS)
            #if REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
                let measureWait = canReplace || timingGeneration != nil
            #else
                let measureWait = timingGeneration != nil
            #endif
            let waitStart = measureWait ? DispatchTime.now().uptimeNanoseconds : 0
        #endif
        let next = layer.nextDrawable()
        #if os(macOS)
            let ready = measureWait ? DispatchTime.now().uptimeNanoseconds : 0
            if let timingGeneration {
                cursorProbes?.drawable.offer(.init(start: waitStart, end: ready, failed: next == nil),
                                             generation: timingGeneration)
            }
        #endif
        guard let drawable = next, let cb = queue.makeCommandBuffer() else {
            #if os(macOS)
                if request.cursor {
                    lock.withLock {
                        if epoch == captureEpoch && cursorOverlay.visible { requests.redraw = true }
                    }
                }
            #endif
            reportNoDrawable()
            return
        }
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
        if canReplace, ready - waitStart > 2_000_000, let old = fresh,
           let replacement = replacement(for: old, stream: stream, ready: ready) {
            frame = replacement
            fresh = replacement
        }
        #endif
        let encoded = encode(frame?.pixelBuffer, into: drawable.texture, format: drawable.texture.pixelFormat,
                             commandBuffer: cb, drawable: drawable, presenting: true)
        let keep = encoded.keep
        #if os(macOS) && REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
        let ticket = fresh != nil && !keep.isEmpty ? presentationDiagnostics.beginFrame(generation: generation) : nil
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
        #if os(macOS)
        if Self.scoreCursor || readInputs {
            let measuredInput = encoded.measuredInput
            // A cursor-only redraw can show new input, but repeats the old video.
            let input = encoded.inputNs, motion = encoded.motionNs, received = keep.isEmpty ? nil : fresh?.receivedNs
            let shown = encoded.cursor
            drawable.addPresentedHandler { [weak self] d in
                guard let self else { return }
                let time = d.presentedTime
                self.lock.lock()
                if let timingGeneration, epoch == self.captureEpoch {
                    self.cursorTiming?.presented(at: time, generation: timingGeneration, inputNs: input,
                                                 motionNs: motion, receivedNs: received, firstNs: shown.stamp?.firstNs,
                                                 hotspot: shown.visible ? SIMD2(shown.x, shown.y) : nil,
                                                 epoch: epoch, width: shown.width, height: shown.height,
                                                 motionID: shown.stamp?.motion)
                }
                if epoch == self.captureEpoch {
                    if readInputs {
                        self.inputMeter?.presented(time, input: measuredInput, point: shown.visible ? SIMD2(shown.x, shown.y) : nil)
                    }
                    self.cursorPresentation?.presented(at: time, motion: shown.stamp?.motion, visible: shown.visible,
                        x: shown.x, y: shown.y, hotX: shown.hotX, hotY: shown.hotY, width: shown.width, height: shown.height)
                }
                self.lock.unlock()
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
        let keep = encode(pb, into: target, format: .bgra8Unorm, commandBuffer: cb, zoomed: false).keep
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
            guard adaptive, !requests.redraw, stream == videoGeneration, pendingStream == stream,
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

    // While captured, AppKit's cursor is parked. Use the same hot spot and
    // top-left video rectangle as the cursor drawn above the card, in points.
    func capturedCursorPoint(in size: CGSize) -> CGPoint? {
        let cur = lock.withLock { cursorOverlay }
        guard cur.visible, cur.texture != nil else { return nil }
        let rect = videoRect(in: size)
        let point = CGPoint(x: rect.minX + CGFloat(cur.x) * rect.width,
                            y: rect.minY + CGFloat(cur.y) * rect.height)
        return CGRect(origin: .zero, size: size).contains(point) ? point : nil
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
            if statsOverlay.texture == nil { requests.redraw = true }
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
            requests.redraw = true
        }
    }

    func hideStats() {
        lock.withLock {
            statsOverlay.texture = nil
            statsOverlay.shaderFailure = nil
            statsOverlay.revision += 1
            requests.redraw = true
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
    // Keep only timestamps and derived distances beyond the reorder window.
    // Detach rings in O(1). Read and sort them only outside the renderer lock.
    struct CursorRing<Element> {
        let capacity: Int
        private(set) var total = 0
        private var values: [Element] = []

        init(_ capacity: Int, reserve: Bool = true) {
            self.capacity = capacity
            if reserve { values.reserveCapacity(capacity) }
        }

        var count: Int { values.count }

        mutating func add(_ value: Element) {
            guard capacity > 0 else { return }
            if total < capacity { values.append(value) }
            else { values[total % capacity] = value }
            total += 1
        }

        var ordered: [Element] {
            guard total > capacity else { return values }
            let start = total % capacity
            return Array(values[start...] + values[..<start])
        }
    }

    final class CursorProbes {
        struct Wait {
            let start, end: UInt64
            let failed: Bool
        }

        // Separate producers. Never wait for teardown or another producer.
        final class History<Element> {
            private let lock = NSLock()
            private var ring: CursorRing<Element>
            private var minimumGeneration: UInt64 = 0

            init(_ capacity: Int) { ring = CursorRing(capacity) }

            func offer(_ value: Element, generation: UInt64? = nil) {
                guard lock.try() else { return }
                defer { lock.unlock() }
                if let generation, generation < minimumGeneration { return }
                ring.add(value)
            }

            func take(next: UInt64) -> CursorRing<Element> {
                lock.withLock {
                    minimumGeneration = next
                    defer { ring = CursorRing(ring.capacity) }
                    return ring
                }
            }
        }

        let input = History<UInt64>(65_536)
        let drawable = History<Wait>(CursorTiming.Series.capacity)
    }

    struct CursorTiming {
        let probes: CursorProbes
        init(probes: CursorProbes = CursorProbes()) { self.probes = probes }

        private(set) var generation: UInt64 = 0
        private(set) var motionNs: UInt64?
        private var streamStartNs: UInt64 = 0
        private struct Presentation {
            let end: Double
            let input, motion, received, first: UInt64?
            let motionID: UInt64?
            let hotspot: SIMD2<Float>?
            let epoch: UInt64?
            let width, height: Int
        }
        private var pending: [Presentation] = []
        private var previous: Presentation?
        private var sampledNs: UInt64 = 0
        private var samples = Samples()

        mutating func newStream(now: UInt64 = DispatchTime.now().uptimeNanoseconds) {
            for frame in pending { record(frame) }
            pending.removeAll(keepingCapacity: true)
            previous = nil
            sampledNs = 0
            generation &+= 1
            streamStartNs = now
            motionNs = nil
        }

        // A repeated placement may keep the same prediction. Never revive a
        // mark after hiding the cursor, confirming it or replacing it at an edge.
        mutating func update(inputNs: UInt64?, moved: Bool, previous: UInt64?,
                             now: UInt64 = DispatchTime.now().uptimeNanoseconds) -> UInt64? {
            guard let inputNs, inputNs > 0, inputNs >= streamStartNs, inputNs <= now else { return nil }
            if inputNs == motionNs { return previous == inputNs ? inputNs : nil }
            guard inputNs > (motionNs ?? 0) else { return nil }
            motionNs = inputNs
            return moved ? inputNs : nil
        }

        // Use the motion snapshot taken with the encoded cursor. Newer input
        // may already be waiting by the time the display callback runs.
        mutating func presented(at time: Double, generation id: UInt64, inputNs: UInt64?,
                                motionNs: UInt64?, receivedNs: UInt64?, firstNs: UInt64? = nil,
                                hotspot: SIMD2<Float>? = nil, epoch: UInt64? = nil,
                                width: Int = 0, height: Int = 0, motionID: UInt64? = nil) {
            let end = (time * 1e9).rounded()
            guard id == generation, end < Double(UInt64.max), end > (previous?.end ?? 0),
                  end >= Double(streamStartNs) else { return }
            // Compositor callbacks can overtake each other. Keep 32 drawables
            // in presentation order, including video-only and hidden frames.
            let frame = Presentation(end: end, input: inputNs, motion: motionNs, received: receivedNs,
                                     first: firstNs, motionID: motionID, hotspot: hotspot,
                                     epoch: epoch, width: width, height: height)
            let at = pending.lastIndex { $0.end <= end }.map { $0 + 1 } ?? 0
            if at > 0 && pending[at - 1].end == end { return }
            pending.insert(frame, at: at)
            if pending.count > 32 {
                let ready = pending.removeFirst()
                record(ready)
            }
        }

        private mutating func record(_ frame: Presentation) {
            let end = frame.end, motionNs = frame.motion, firstNs = frame.first
            let reset = previous == nil || frame.epoch != previous?.epoch
            let baseline = reset || frame.width != previous?.width || frame.height != previous?.height
                || frame.hotspot == nil || previous?.hotspot == nil
            let moved = !baseline && frame.hotspot != previous?.hotspot
            let visibleMove = frame.epoch == nil || moved
            var correction: Double?
            if moved, let id = frame.motionID, id == previous?.motionID,
               let a = previous?.hotspot, let b = frame.hotspot, frame.width > 0, frame.height > 0 {
                correction = hypot((Double(b.x) - Double(a.x)) * Double(frame.width),
                                   (Double(b.y) - Double(a.y)) * Double(frame.height))
            }
            samples.frames.add(.init(ns: UInt64(end), reset: reset, baseline: baseline, input: frame.input,
                                     video: frame.received.map { $0 > 0 && Double($0) <= end } ?? false,
                                     moved: moved, correction: correction))
            previous = frame
            if let inputNs = frame.input, inputNs > sampledNs, inputNs == motionNs,
               inputNs >= streamStartNs, end >= Double(inputNs), visibleMove {
                sampledNs = inputNs
                samples.displayed += 1
                // Don't count a stale prediction redisplayed after a long stall.
                let ms = (end - Double(inputNs)) / 1e6
                if ms <= 250 {
                    samples.cursor.add(ms)
                    if let firstNs, firstNs >= streamStartNs, firstNs <= inputNs {
                        samples.first.add((end - Double(firstNs)) / 1e6)
                    }
                }
                else { samples.stale += 1 }
            }
            guard let receivedNs = frame.received, receivedNs > 0, end >= Double(receivedNs) else { return }
            let ms = (end - Double(receivedNs)) / 1e6
            if let motionNs, (0...100_000_000).contains(end - Double(motionNs)) {
                samples.moving.add(ms)
            } else {
                samples.idle.add(ms)
            }
        }

        mutating func finish() -> Samples {
            newStream()
            samples.raw = probes.input.take(next: generation)
            samples.waits = probes.drawable.take(next: generation)
            defer { samples = Samples() }
            return samples
        }

        struct Frame {
            let ns: UInt64
            let reset, baseline: Bool
            let input: UInt64?
            let video, moved: Bool
            let correction: Double?
        }

        struct Metric {
            private var values = CursorRing<(value: Double, ns: UInt64)>(Series.capacity, reserve: false)
            var count: Int { values.count }
            private var peak: (value: Double, ns: UInt64)? { values.ordered.max { $0.value < $1.value } }
            var maximum: Double { peak?.value ?? 0 }
            var peakNs: UInt64 { peak?.ns ?? 0 }

            mutating func add(_ value: Double, at ns: UInt64) {
                values.add((value, ns))
            }

            var summary: String {
                guard let peak else { return "n=0" }
                return Series.summary(values.ordered.map(\.value))
                    + String(format: " max=%.2f peak_s=%.6f", peak.value, Double(peak.ns) / 1e9)
            }
        }

        struct Cadence {
            // Diagnostic thresholds, independent of the display refresh rate.
            static let quietNs: UInt64 = 16_000_000
            static let stallNs: UInt64 = 16_000_000
            var frame = Metric(), video = Metric(), drawable = Metric()
            var active = Metric(), pause = Metric(), sparse = Metric(), unknown = 0
            var correction = Metric(), tail = Metric(), tailAge = Metric()
            var failed = 0

            struct Stall {
                let start: UInt64
                var end: UInt64
                var steps = 0, batches = 0
                var worstNs: UInt64 = 0, frameNs: UInt64 = 0, waitNs: UInt64?
                var duration: UInt64 { end - start }
            }
            var stalls: [Stall] = []
            var duration = Metric()

            // A gap can span a 240 Hz refresh without reaching the 16 ms
            // threshold. Keep the worst active gap in each uptime second.
            struct ActiveSecond {
                let second: UInt64
                var steps = 0, over240 = 0, over120 = 0
                var peakNs: UInt64 = 0, gapNs: UInt64 = 0, oldestNs: UInt64 = 0
                var batches = 0, frameNs: UInt64 = 0, waitNs: UInt64?

                mutating func add(end: UInt64, gap: UInt64, firstRaw: UInt64, count: Int,
                                  frame: UInt64, wait: UInt64?) {
                    steps += 1
                    if gap > 1_000_000_000 / 240 { over240 += 1 }
                    if gap > 1_000_000_000 / 120 { over120 += 1 }
                    guard gap > gapNs else { return }
                    peakNs = end
                    gapNs = gap
                    oldestNs = end - firstRaw
                    batches = count
                    frameNs = frame
                    waitNs = wait
                }

                var detail: String {
                    let wait = waitNs.map { String(format: "%.2f", Double($0) / 1e6) } ?? "na"
                    return "remoteman: cursor second s=\(second) steps=\(steps) gt_240hz=\(over240) gt_120hz=\(over120)"
                        + String(format: " peak_s=%.6f gap_ms=%.2f raw=%d oldest_ms=%.2f max_frame_ms=%.2f",
                                 Double(peakNs) / 1e9, Double(gapNs) / 1e6, batches,
                                 Double(oldestNs) / 1e6, Double(frameNs) / 1e6)
                        + " max_drawable_ms=\(wait)"
                }
            }
            var seconds: [ActiveSecond] = []

            // Traverse offered batches in (previous visible step, current step].
            // Unchanged frames never consume an input interval. Include the two
            // edges, so a last-minute burst cannot turn a hand pause into a stall.
            init(_ samples: Samples, offered: Int? = nil) {
                let waits = samples.waits.ordered.filter { $0.end >= $0.start }.sorted { $0.end < $1.end }
                for wait in waits {
                    drawable.add(Double(wait.end - wait.start) / 1e6, at: wait.end)
                    if wait.failed { failed += 1 }
                }
                let raw = samples.raw.ordered.sorted()
                let truncated = samples.raw.total > raw.count
                let complete = offered == nil || offered == samples.raw.total
                var index = 0, w = 0
                var largestFrameNs: UInt64 = 0
                var lastFrame: UInt64?, lastVideo: UInt64?, lastStep: UInt64?, lastRaw: UInt64?
                for f in samples.frames.ordered {
                    let end = f.ns
                    if f.reset { lastFrame = nil; lastVideo = nil }
                    let first = lastFrame == nil
                    if let start = lastFrame {
                        frame.add(Double(end - start) / 1e6, at: end)
                        largestFrameNs = max(largestFrameNs, end - start)
                    }
                    lastFrame = end
                    if f.video {
                        if let start = lastVideo { video.add(Double(end - start) / 1e6, at: end) }
                        lastVideo = end
                    }
                    if f.baseline || first {
                        lastStep = nil
                        while index < raw.count && raw[index] <= end { index += 1 }
                        // A first visible prediction can itself be the last raw
                        // input before a late correction. Never inherit another
                        // capture's input merely because it was recent.
                        lastRaw = index > 0 && raw[index - 1] == f.input ? f.input : nil
                    }
                    guard f.moved else { continue }
                    defer { largestFrameNs = 0 }
                    let from = lastStep
                    lastStep = end
                    let before = index
                    let priorRaw = lastRaw
                    var gap: UInt64 = 0
                    var edge = from ?? 0
                    while index < raw.count && raw[index] <= end {
                        gap = max(gap, raw[index] - edge)
                        edge = raw[index]
                        lastRaw = edge
                        index += 1
                    }
                    gap = max(gap, end - edge)
                    if let px = f.correction {
                        correction.add(px, at: end)
                        if complete, let lastRaw, end - lastRaw > Self.quietNs {
                            tail.add(px, at: end)
                            tailAge.add(Double(end - lastRaw) / 1e6, at: end)
                        }
                    }
                    guard let start = from else { continue }
                    let ns = end - start, ms = Double(ns) / 1e6
                    let batches = index - before
                    if !complete || (truncated && start < (raw.first ?? 0)) {
                        unknown += 1
                    } else if gap > Self.quietNs {
                        pause.add(ms, at: end)
                    } else if batches == 0 || (ns >= Self.stallNs && batches < 2) {
                        sparse.add(ms, at: end)
                    } else {
                        active.add(ms, at: end)
                        // Only waits ending in this exact gap, including calls
                        // that returned no drawable. Don't borrow a pause's wait.
                        var waitNs: UInt64?
                        while w < waits.count && waits[w].end <= end {
                            if waits[w].end > start {
                                waitNs = max(waitNs ?? 0, waits[w].end - waits[w].start)
                            }
                            w += 1
                        }
                        let second = end / 1_000_000_000
                        if seconds.last?.second != second { seconds.append(ActiveSecond(second: second)) }
                        seconds[seconds.count - 1].add(end: end, gap: ns, firstRaw: raw[before], count: batches,
                                                       frame: largestFrameNs, wait: waitNs)
                        if ns >= Self.stallNs {
                            let connected = priorRaw.map { raw[before] - $0 <= Self.quietNs } ?? false
                            if stalls.last?.end != start || !connected {
                                stalls.append(Stall(start: start, end: start))
                            }
                            let i = stalls.count - 1
                            stalls[i].end = end
                            stalls[i].steps += 1
                            stalls[i].batches += batches
                            stalls[i].worstNs = max(stalls[i].worstNs, ns)
                            stalls[i].frameNs = max(stalls[i].frameNs, largestFrameNs)
                            if let waitNs { stalls[i].waitNs = max(stalls[i].waitNs ?? 0, waitNs) }
                        }
                    }
                }
                for s in stalls { duration.add(Double(s.duration) / 1e6, at: s.end) }
            }

            func report() {
                print("remoteman: cursor cadence ms frame[\(frame.summary)] video[\(video.summary)]"
                      + " next_drawable[\(drawable.summary)] failed=\(failed)"
                      + " move_active[\(active.summary)] move_pause[\(pause.summary)]"
                      + " move_sparse[\(sparse.summary)] unknown=\(unknown) stall_duration[\(duration.summary)]")
                print("remoteman: cursor corrections same_id_px[\(correction.summary)]"
                      + " tail_px[\(tail.summary)] tail_since_raw_ms[\(tailAge.summary)]")
                for second in seconds { print(second.detail) }
                let longest = stalls.sorted { $0.duration > $1.duration }.prefix(8)
                for s in longest.sorted(by: { $0.start < $1.start }) {
                    let wait = s.waitNs.map { String(format: "%.2f", Double($0) / 1e6) } ?? "na"
                    print(String(format: "remoteman: cursor stall start_s=%.6f end_s=%.6f duration_ms=%.2f"
                                 + " max_gap_ms=%.2f steps=%d raw=%d max_frame_ms=%.2f",
                                 Double(s.start) / 1e9, Double(s.end) / 1e9, Double(s.duration) / 1e6,
                                 Double(s.worstNs) / 1e6, s.steps, s.batches, Double(s.frameNs) / 1e6)
                          + " max_drawable_ms=\(wait)")
                }
            }
        }

        struct Samples {
            var frames = CursorRing<Frame>(Series.capacity)
            var raw = CursorRing<UInt64>(0)
            var waits = CursorRing<CursorProbes.Wait>(0)
            var cursor = Series(), first = Series(), moving = Series(), idle = Series()
            var stale = 0, displayed = 0

            func report(batches: CursorBatches.Counts? = nil, direct: Bool = false) {
                // Keep the legacy route, batch, timing and click lines contiguous.
                if frames.total > 0 || waits.total > 0 {
                    print("remoteman: cursor history frames=\(frames.total) raw=\(raw.total) waits=\(waits.total)"
                          + " frame_limit=\(frames.capacity) raw_limit=\(raw.capacity) wait_limit=\(waits.capacity)"
                          + " quiet_ms=\(Cadence.quietNs / 1_000_000) stall_ms=\(Cadence.stallNs / 1_000_000)")
                    Cadence(self, offered: batches?.raw).report()
                }
                if let batches, batches.sent > 0 {
                    print("remoteman: cursor route=\(direct ? "direct" : "main")")
                    let missed = max(0, batches.sent - displayed)
                    print("remoteman: raw batches offered=\(batches.sent) direct=\(batches.direct)"
                          + " fallback=\(batches.fallback) observed=\(displayed) unobserved=\(missed)"
                          + String(format: " unobserved_pct=%.2f", Double(missed) * 100 / Double(batches.sent)))
                }
                guard cursor.count + moving.count + idle.count + stale > 0 else { return }
                print("remoteman: cursor timing ms (last \(Series.capacity) per group)"
                      + " callback_to_present[\(cursor.summary)] skipped_over_250ms=\(stale)"
                      + " oldest_callback_to_present[\(first.summary)]"
                      + " video_received_to_present_moving[\(moving.summary)]"
                      + " video_received_to_present_idle[\(idle.summary)]")
            }
        }

        struct Series {
            static let capacity = 16_384
            private var values = CursorRing<Double>(capacity, reserve: false)
            var count: Int { values.count }

            mutating func add(_ ms: Double) { values.add(ms) }

            // Only at teardown, outside the renderer lock.
            var summary: String { Self.summary(values.ordered) }
            static func summary(_ values: [Double]) -> String {
                let count = values.count
                guard count > 0 else { return "n=0" }
                let sorted = values.sorted()
                func p(_ rank: Int) -> Double { sorted[(count * rank - 1) / 100] }
                return String(format: "n=%d p50=%.2f p95=%.2f p99=%.2f", count, p(50), p(95), p(99))
            }
        }
    }
}
#endif

#if os(macOS)
extension VideoRenderer {
    /// Local diagnostics. The caller serializes access and filters callbacks by stream.
    struct CursorPresentation {
        struct Context {
            var sentNs, anchorNs, oldestNs, switchedNs, reversedNs: UInt64?
            var pending: Int?
            var modelGapPx: Float?
            var raw: Bool?
        }

        private struct Frame: Equatable {
            let time: Double
            let motion: UInt64?
            let visible: Bool
            let point: SIMD2<Float>
            let width, height: Int
        }

        private struct Press {
            let id: UInt64
            let time: Double
            let motion: UInt64?
            let predicted, shadow: SIMD2<Float>?
            let width, height: Int
            let discardedThrough: Double
            let context: Context
            var frame: Frame?
            var ambiguous = false
            var receipt: (motion: UInt64, point: SIMD2<Float>, before: SIMD2<Float>?, ns: UInt64?)?
            var next: (point: SIMD2<Float>, ns: UInt64)?

            // Select by presentation time alone. A hide or resize must supersede
            // an older visible frame, even when its callback arrives last.
            mutating func consider(_ candidate: Frame) {
                guard candidate.time < time, candidate.time > discardedThrough else { return }
                if let frame, candidate.time <= frame.time {
                    if candidate.time == frame.time && candidate != frame { ambiguous = true }
                    return
                }
                frame = candidate
                ambiguous = false
            }
        }

        private var frames: [Frame] = []
        private var nextFrame = 0
        private var discardedThrough = 0.0
        private var presses: [Press] = []
        private var latestPress = 0.0
        private var samples = Samples()

        init() {}

        mutating func presented(at time: Double, motion: UInt64?, visible: Bool, x: Float, y: Float,
                                hotX: Int, hotY: Int, width: Int, height: Int) {
            guard time.isFinite, time > 0 else { return }
            // x/y already locate the hotspot. hotX/hotY only offset the texture.
            let frame = Frame(time: time, motion: motion, visible: visible, point: SIMD2(x, y),
                              width: width, height: height)
            if frames.count < 128 {
                frames.append(frame)
            } else {
                // A delayed press must never fall back to a frame older than a lost hide.
                discardedThrough = max(discardedThrough, frames[nextFrame].time)
                frames[nextFrame] = frame
                nextFrame = (nextFrame + 1) % frames.count
            }
            guard time < latestPress else { return }
            for i in presses.indices { presses[i].consider(frame) }
        }

        mutating func press(id: UInt64, at time: Double, motion: UInt64?, predicted: SIMD2<Float>?,
                            shadow: SIMD2<Float>?, width: Int, height: Int, context: Context = Context()) {
            // Button downs are numbered in send order. Keep the last 32 open
            // even after a receipt, so late display callbacks can amend them.
            guard id > (presses.last?.id ?? 0) else { return }
            if presses.count == 32 {
                let oldest = presses.removeFirst()
                score(oldest)
            }
            var press = Press(id: id, time: time, motion: motion, predicted: predicted, shadow: shadow,
                              width: width, height: height, discardedThrough: discardedThrough, context: context)
            if time.isFinite && time > 0 {
                for frame in frames { press.consider(frame) }
                latestPress = max(latestPress, time)
            }
            presses.append(press)
        }

        mutating func receipt(id: UInt64, motion: UInt64, x: Float, y: Float,
                              before: SIMD2<Float>? = nil, receivedNs: UInt64? = nil) {
            guard let i = presses.firstIndex(where: { $0.id == id }), presses[i].receipt == nil else { return }
            presses[i].receipt = (motion, SIMD2(x, y), before, receivedNs)
        }

        mutating func followup(id: UInt64, point: SIMD2<Float>, receivedNs: UInt64) {
            guard let i = presses.indices.last, presses[i].id == id, presses[i].next == nil,
                  let receiptNs = presses[i].receipt?.ns, receivedNs > receiptNs else { return }
            presses[i].next = (point, receivedNs)
        }

        mutating func reset() {
            for press in presses { score(press) }
            presses.removeAll(keepingCapacity: true)
            frames.removeAll(keepingCapacity: true)
            latestPress = 0
            nextFrame = 0
            discardedThrough = 0
        }

        mutating func finish() -> Samples {
            reset()
            defer { samples = Samples() }
            return samples
        }

        private mutating func score(_ press: Press) {
            samples.downs += 1
            guard let receipt = press.receipt else { samples.unanswered += 1; return }
            guard receipt.motion < press.id, press.motion == nil || press.motion == receipt.motion else {
                samples.mismatch += 1
                return
            }
            func valid(_ p: SIMD2<Float>) -> Bool { (0..<1).contains(p.x) && (0..<1).contains(p.y) }
            guard valid(receipt.point), press.width > 0, press.height > 0,
                  press.time.isFinite, press.time > 0 else { samples.invalid += 1; return }

            func distance(_ a: SIMD2<Float>?, _ b: SIMD2<Float>?) -> Double? {
                guard let a, let b, valid(a), valid(b) else { return nil }
                return hypot((Double(a.x) - Double(b.x)) * Double(press.width),
                             (Double(a.y) - Double(b.y)) * Double(press.height))
            }
            var row = Samples.Errors(id: press.id, time: press.time, context: press.context,
                                     predicted: distance(press.predicted, receipt.point),
                                     shadow: distance(press.shadow, receipt.point),
                                     predictedBefore: distance(press.predicted, receipt.before),
                                     hostChange: distance(receipt.point, receipt.before),
                                     nextChange: distance(receipt.point, press.next?.point),
                                     receiptNs: receipt.ns, nextNs: press.next?.ns)
            defer { samples.record(row) }
            guard let frame = press.frame else { samples.noFrame += 1; return }
            guard !press.ambiguous else { samples.ambiguous += 1; return }
            guard press.time - frame.time <= 0.250 else { samples.stale += 1; return }
            guard frame.visible else { samples.hidden += 1; return }
            guard frame.width == press.width, frame.height == press.height else { samples.resized += 1; return }
            guard let shown = distance(frame.point, receipt.point) else { samples.invalidFrame += 1; return }
            if let motion = frame.motion {
                guard motion <= receipt.motion else { samples.ahead += 1; return }
                // Stream positions include buttons and keys, too.
                row.gap = receipt.motion - motion
            }
            row.shown = shown
            row.shownBefore = distance(frame.point, receipt.before)
            row.shownPredicted = distance(frame.point, press.predicted)
            row.frameAge = (press.time - frame.time) * 1000
        }

        struct Samples {
            struct Errors {
                let id: UInt64
                let time: Double
                let context: Context
                let predicted, shadow: Double?
                let predictedBefore, hostChange, nextChange: Double?
                let receiptNs, nextNs: UInt64?
                var shown, shownBefore, shownPredicted, frameAge: Double?
                var gap: UInt64?

                // Contains distances, intervals and a stream-local identifier.
                // No coordinates, raw movement vectors or button/key values.
                var detail: String {
                    func number(_ value: Double?) -> String {
                        guard let value, value.isFinite, value >= 0 else { return "na" }
                        return String(format: "%.2f", value)
                    }
                    func interval(_ start: UInt64?, _ end: UInt64?) -> String {
                        guard let start, let end, end >= start else { return "na" }
                        return number(Double(end - start) / 1e6)
                    }
                    let sent = context.sentNs
                    let source = context.raw.map { $0 ? "raw" : "appkit" } ?? "na"
                    return "remoteman: cursor click id=\(id) t_s=" + String(format: "%.6f", time)
                        + " gap=\(gap.map(String.init) ?? "na") shown_px=\(number(shown)) predicted_px=\(number(predicted))"
                        + " shown_before_px=\(number(shownBefore)) predicted_before_px=\(number(predictedBefore))"
                        + " host_change_px=\(number(hostChange)) shown_predicted_px=\(number(shownPredicted))"
                        + " model_gap_px=\(number(context.modelGapPx.map(Double.init))) frame_ms=\(number(frameAge))"
                        + " event_send_ms=\(number(sent.map { (Double($0) / 1e9 - time) * 1000 }))"
                        + " anchor_ms=\(interval(context.anchorNs, sent)) pending=\(context.pending.map(String.init) ?? "na")"
                        + " oldest_ms=\(interval(context.oldestNs, sent)) reply_ms=\(interval(sent, receiptNs))"
                        + " next_rx_ms=\(interval(receiptNs, nextNs)) next_rx_change_px=\(number(nextChange))"
                        + " source=\(source) switch_ms=\(interval(context.switchedNs, sent)) turn_ms=\(interval(context.reversedNs, sent))"
                }
            }

            static let capacity = 4096
            private(set) var rows: [Errors] = []
            private(set) var matched = 0
            var downs = 0, unanswered = 0, mismatch = 0, invalid = 0
            var noFrame = 0, ambiguous = 0, stale = 0, hidden = 0, resized = 0, invalidFrame = 0, ahead = 0

            mutating func record(_ row: Errors) {
                if rows.count < Self.capacity { rows.append(row) }
                else { rows[matched % Self.capacity] = row }
                matched += 1
            }

            // Sorting and formatting happen only after releasing the renderer lock.
            static func summary(_ errors: [Double]) -> String {
                guard !errors.isEmpty else { return "n=0" }
                let sorted = errors.sorted()
                let n = sorted.count
                let over = sorted.filter { $0 > 2 }.count
                return String(format: "n=%d p95=%.2f max=%.2f >2px=%.2f%%",
                              n, sorted[(n * 95 - 1) / 100], sorted[n - 1], 100 * Double(over) / Double(n))
            }

            var summary: String {
                let shown = rows.compactMap(\.shown)
                let predicted = rows.compactMap(\.predicted)
                let shadow = rows.compactMap(\.shadow)
                let paired = rows.filter { $0.predicted != nil && $0.shadow != nil }
                let gaps = rows.compactMap(\.gap).sorted()
                var lag = "known=\(gaps.count) unknown=\(shown.count - gaps.count) behind=\(gaps.filter { $0 > 0 }.count)"
                if let largest = gaps.last {
                    lag += " p95=\(gaps[(gaps.count * 95 - 1) / 100]) max=\(largest)"
                }
                return "remoteman: cursor down vs Windows query downs=\(downs) matched=\(matched)"
                      + " unanswered=\(unanswered) motion_mismatch=\(mismatch) invalid=\(invalid)"
                      + " no_frame=\(noFrame) ambiguous=\(ambiguous) older_250ms=\(stale) hidden=\(hidden)"
                      + " resized=\(resized) invalid_frame=\(invalidFrame) motion_ahead=\(ahead)"
                      + " host_px_last=\(rows.count) shown[\(Self.summary(shown))]"
                      + " motion_id_gap[\(lag)] predicted[\(Self.summary(predicted))]"
                      + " shadow[\(Self.summary(shadow))]"
                      + " paired_predicted[\(Self.summary(paired.compactMap(\.predicted)))]"
                      + " paired_shadow[\(Self.summary(paired.compactMap(\.shadow)))]"
            }

            func report() {
                if downs > 0 { print(summary) }
                if VideoRenderer.timeCursor {
                    for row in rows.sorted(by: { $0.id < $1.id }) { print(row.detail) }
                }
            }
        }
    }
}
#endif
