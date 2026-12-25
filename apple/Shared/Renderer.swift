// Metal presentation: the decoder's 10-bit biplanar pixel buffers become two textures with no
// copy, a shader turns BT.709 limited-range YCbCr into RGB, and the newest frame is drawn at
// each display refresh.
import CoreVideo
import Metal
#if canImport(MetalFX)
import MetalFX
#endif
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
    // Clamp out-of-P3 BT.2020 negative linear channels to >= 0.0 so physical Display-P3 light
    // stays non-negative and MetalFX `.hdr` scaling never sees negative inputs (NaN/ringing).
    const float3x3 toP3 = float3x3(float3(1.3435783, -0.0652975, 0.0028218),
                                   float3(-0.2821797, 1.0757879, -0.0195985),
                                   float3(-0.0613986, -0.0104905, 1.0167767));
    float3 v = max(toP3 * (nits / l.sdrWhite), float3(0.0));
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
    // Convert linear sRGB primaries into the Display P3 linear HDR render target.
    const float3x3 srgbToP3 = float3x3(float3(0.8224621, 0.0331941, 0.0170827),
                                       float3(0.1775380, 0.9668058, 0.0723974),
                                       float3(0.0000000, 0.0000000, 0.9105199));
    return float4(srgbToP3 * lin * a, a);
}

// Composites a MetalFX-upscaled texture into the framebufferOnly drawable so direct-to-display
// scanout stays intact while stats and cursor render in the same pass.
fragment float4 rm_fragment_blit(VOut in [[stage_in]], texture2d<float> tex [[texture(0)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    return tex.sample(s, in.uv);
}
"""

#if canImport(MetalFX)
@available(macOS 14.0, iOS 16.0, *)
private final class MetalFXCache {
    static let slotCount = 3

    struct Key: Equatable {
        let videoW: Int
        let videoH: Int
        let outW: Int
        let outH: Int
        let format: MTLPixelFormat
        let hdr: Bool
    }

    struct Lease {
        let scaler: MTLFXSpatialScaler
        let input: MTLTexture
        let output: MTLTexture
        let release: () -> Void
    }

    private let lock = NSLock()
    private var generation: UInt64 = 0
    private var key: Key?
    private var failedKey: Key?
    private var scaler: MTLFXSpatialScaler?
    private var inputs: [MTLTexture] = []
    private var outputs: [MTLTexture] = []
    private var busy: [Bool] = Array(repeating: false, count: slotCount)
    private var nextSlot = 0

    func acquire(device: MTLDevice, key newKey: Key) -> Lease? {
        lock.lock()
        defer { lock.unlock() }
        if failedKey == newKey {
            return nil
        }
        if key != newKey || scaler == nil || inputs.count < Self.slotCount || outputs.count < Self.slotCount {
            let desc = MTLFXSpatialScalerDescriptor()
            desc.inputWidth = newKey.videoW
            desc.inputHeight = newKey.videoH
            desc.outputWidth = newKey.outW
            desc.outputHeight = newKey.outH
            desc.colorTextureFormat = newKey.format
            desc.outputTextureFormat = newKey.format
            desc.colorProcessingMode = newKey.hdr && newKey.format == .rgba16Float ? .hdr : .perceptual
            guard let nextScaler = desc.makeSpatialScaler(device: device) else {
                clearLocked()
                failedKey = newKey
                return nil
            }
            let inDesc = MTLTextureDescriptor.texture2DDescriptor(
                pixelFormat: newKey.format, width: newKey.videoW, height: newKey.videoH, mipmapped: false)
            inDesc.usage = nextScaler.colorTextureUsage.union(.renderTarget)
            inDesc.storageMode = .private

            let outDesc = MTLTextureDescriptor.texture2DDescriptor(
                pixelFormat: newKey.format, width: newKey.outW, height: newKey.outH, mipmapped: false)
            outDesc.usage = nextScaler.outputTextureUsage.union(.shaderRead)
            outDesc.storageMode = .private

            var newInputs: [MTLTexture] = []
            var newOutputs: [MTLTexture] = []
            newInputs.reserveCapacity(Self.slotCount)
            newOutputs.reserveCapacity(Self.slotCount)
            for _ in 0..<Self.slotCount {
                guard let inTex = device.makeTexture(descriptor: inDesc),
                      let outTex = device.makeTexture(descriptor: outDesc) else {
                    clearLocked()
                    failedKey = newKey
                    return nil
                }
                newInputs.append(inTex)
                newOutputs.append(outTex)
            }
            generation &+= 1
            failedKey = nil
            key = newKey
            scaler = nextScaler
            inputs = newInputs
            outputs = newOutputs
            busy = Array(repeating: false, count: Self.slotCount)
            nextSlot = 0
        }
        guard let scaler else { return nil }
        var chosen: Int?
        for offset in 0..<Self.slotCount {
            let idx = (nextSlot + offset) % Self.slotCount
            if !busy[idx] {
                chosen = idx
                break
            }
        }
        guard let i = chosen else { return nil }
        busy[i] = true
        nextSlot = (i + 1) % Self.slotCount
        let gen = generation
        let release: () -> Void = { [weak self] in
            guard let self else { return }
            self.lock.lock()
            if self.generation == gen, i < self.busy.count {
                self.busy[i] = false
            }
            self.lock.unlock()
        }
        return Lease(scaler: scaler, input: inputs[i], output: outputs[i], release: release)
    }

    func clear() {
        lock.lock()
        clearLocked()
        lock.unlock()
    }

    private func clearLocked() {
        generation &+= 1
        key = nil
        failedKey = nil
        scaler = nil
        inputs.removeAll(keepingCapacity: false)
        outputs.removeAll(keepingCapacity: false)
        busy = Array(repeating: false, count: Self.slotCount)
        nextSlot = 0
    }
}
#endif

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
        guard presentedTime > 0, receivedNs <= decodeStartNs, decodeStartNs <= decodedNs,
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
    struct Frame {
        let pixelBuffer: CVPixelBuffer
        let number: UInt32
        /// The frame's age when it was handed over by the core, and when that was (uptime ns).
        let ageUs: Int64
        let receivedNs: UInt64
        // Some offline callers supply arrival time alone.
        var decoding: Range<UInt64>?
        var hostTiming = HostFrameTiming()
        var submittedNs: UInt64 = 0
    }

    struct PresentationTelemetry {
        var pendingMs: [Double] = []
        var gpuMs: [Double] = []
        var gpuToDispMs: [Double] = []
        var presentedGapsMs: [Double] = []
        var gridRuns: Int?
        var metalFX = false
        var inFlightLimit = 0
        var inFlightAtCommit: [Int] = []
        var presentCbLagMs: [Double] = []

        mutating func append(_ other: PresentationTelemetry) {
            pendingMs.append(contentsOf: other.pendingMs)
            gpuMs.append(contentsOf: other.gpuMs)
            gpuToDispMs.append(contentsOf: other.gpuToDispMs)
            presentedGapsMs.append(contentsOf: other.presentedGapsMs)
            gridRuns = other.gridRuns ?? gridRuns
            metalFX = other.metalFX
            inFlightLimit = other.inFlightLimit
            inFlightAtCommit.append(contentsOf: other.inFlightAtCommit)
            presentCbLagMs.append(contentsOf: other.presentCbLagMs)
        }
    }

    /// Optional A/B toggle for MetalFX spatial upscaling: `REMOTEMAN_METALFX=0|1` overrides
    /// `UserDefaults` key `video.metalFX` (default `true`).
    static var metalFXEnabled: Bool {
        if let raw = ProcessInfo.processInfo.environment["REMOTEMAN_METALFX"]?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
           !raw.isEmpty {
            switch raw {
            case "0", "false", "off", "no": return false
            case "1", "true", "on", "yes": return true
            default: break
            }
        }
        return UserDefaults.standard.object(forKey: "video.metalFX") as? Bool ?? true
    }

    let device: MTLDevice
    let layer: CAMetalLayer
    private let queue: MTLCommandQueue
    private let library: MTLLibrary
    private let pipelineLock = NSLock()
    private var pipelines: [String: MTLRenderPipelineState] = [:]
    private var metalFXStorage: AnyObject?
    private var reportedNoDrawable = false, reportedNoPipeline = false
    /// The stream is HDR (BT.2020, PQ): drawn into a float layer in which 1.0 is SDR white.
    private(set) var hdr = false
    /// Where SDR white sits in the HDR signal, in nits (the host says; 203 if it doesn't).
    var sdrWhite: Float = 203
    /// How many times brighter than SDR white the screen shows right now. Asked at each frame.
    var headroom: () -> Float = { 1 }
    private let sdrFormat: MTLPixelFormat

    /// Main thread: follow the stream between SDR and HDR.
    func setHDR(_ on: Bool) {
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
        let keep = encode(pb, into: target, format: .rgba16Float, commandBuffer: cb, zoomed: false, room: 1000, overlays: false)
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
    private var pending: Frame?
    private var current: Frame?
    private var needsRedraw = false
    #if REMOTEMAN_METAL_STATS
        let statsTexture = StatsTexture()
        let presentationDiagnostics = PresentationDiagnostics()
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

    /// Invoked on each display link refresh with `(targetTimestamp, duration)` so the session
    /// can report display vsync phase to the host for display-aligned frame pacing.
    var onDisplayRefresh: ((CFTimeInterval, CFTimeInterval) -> Void)?

    #if os(macOS)
    struct CursorStamp {
        let capture: UUID
        let sequence: UInt64
        let size: CGSize
    }
    private var cursorStamp: CursorStamp?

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
        // A raw move can arrive while the main thread prepares the texture.
        // Keep the new shape, but never undo that newer movement.
        let newer = visible && newTex != nil && stamp.map {
            cursorStamp?.capture == $0.capture && cursorStamp?.size == $0.size
                && (cursorStamp?.sequence ?? 0) > $0.sequence
        } == true
        let x = newer ? cursorOverlay.x : x
        let y = newer ? cursorOverlay.y : y
        if !newer { cursorStamp = visible && newTex != nil ? stamp : nil }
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
        endCursorUpdate(changed: changed)
    }

    /// The mouse queue may only move an existing overlay. Never wait for Metal
    /// here. The next main-thread refresh picks up a missed update.
    func moveCapturedCursor(x: Float, y: Float, stamp: CursorStamp) -> Bool {
        guard lock.try() else { return false }
        guard cursorOverlay.visible, let old = cursorStamp, old.capture == stamp.capture,
              old.sequence < stamp.sequence, old.size == stamp.size,
              let pb = (pending ?? current)?.pixelBuffer,
              CVPixelBufferGetWidth(pb) == Int(stamp.size.width),
              CVPixelBufferGetHeight(pb) == Int(stamp.size.height) else {
            lock.unlock()
            return false
        }
        let moved = cursorOverlay.x != x || cursorOverlay.y != y
        cursorStamp = stamp
        cursorOverlay.x = x
        cursorOverlay.y = y
        endCursorUpdate(changed: moved)
        return true
    }

    private static let baseMaxInFlightDrawables = 2
    private static let highRefreshMaxInFlightDrawables = 3
    // Above ~133 Hz (period <= 7.5 ms, e.g. 144/165/240 Hz), `addPresentedHandler` fires
    // ~10-14 ms after `draw()`, so a cap of 2 hard-walls throughput at ~174 fps. Matching
    // `layer.maximumDrawableCount = 3` lifts the ceiling above 240 fps while keeping
    // presentation gating intact. <= 120 Hz keeps 2 to avoid queuing extra refreshes ahead.
    private static let highRefreshPeriodThreshold: Double = 0.0075
    private static let inFlightWatchdogNs: UInt64 = 50_000_000
    private var refreshTarget: Double = 0
    private var refreshDuration: Double = 0
    private var lastDrawCommitTime: Double = 0
    private var lastVideoDrawCommitTime: Double = 0
    private var lastCommittedVBlankTarget: Double = 0
    private var vblankPaceTimer: DispatchSourceTimer?
    private var nextInFlightID: UInt64 = 0
    private var inFlightDeadlines: [UInt64: UInt64] = [:]
    private var inFlightDrawables: Int { inFlightDeadlines.count }
    private var watchdogScheduled = false
    private var cursorDeadlineScheduled = false
    private var inFlightLimitOverride: Int? = VideoRenderer.readInFlightLimitOverride()
    private var vblankPaceEnabled: Bool = VideoRenderer.readVBlankPaceEnabled()

    private static func readInFlightLimitOverride() -> Int? {
        if let raw = ProcessInfo.processInfo.environment["REMOTEMAN_INFLIGHT"]?.trimmingCharacters(in: .whitespacesAndNewlines),
           let v = Int(raw), (1...3).contains(v) {
            return v
        }
        if let v = UserDefaults.standard.object(forKey: "video.inFlightLimit") as? Int,
           (1...3).contains(v) {
            return v
        }
        return nil
    }

    private static func readVBlankPaceEnabled() -> Bool {
        if let raw = ProcessInfo.processInfo.environment["REMOTEMAN_VBLANK_PACE"]?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
           !raw.isEmpty {
            switch raw {
            case "0", "false", "off", "no": return false
            case "1", "true", "on", "yes": return true
            default: break
            }
        }
        return UserDefaults.standard.object(forKey: "video.vblankPace") as? Bool ?? true
    }

    deinit {
        vblankPaceTimer?.cancel()
    }

    // Called with `lock` held. Returns the earliest upcoming VBlank target achievable given
    // submission + MetalFX GPU lead time on high-refresh displays (>= ~118 Hz).
    private func nextVBlankTargetLocked(now: Double) -> (target: Double, lead: Double)? {
        guard refreshTarget > 0, refreshDuration > 0, refreshDuration <= 0.0085 else { return nil }
        let lead = min(0.0015, 0.36 * refreshDuration)
        var target = refreshTarget
        if target <= now + lead {
            let steps = floor((now + lead - target) / refreshDuration) + 1
            target += steps * refreshDuration
        }
        return (target, lead)
    }

    // Called with `lock` held. Arms a strict 0-leeway timer on `presentQueue` to retry
    // scheduling right after the current VBlank's submission cutoff.
    private func scheduleVBlankPaceLocked(fireAt: Double, now: Double) {
        let timer: DispatchSourceTimer
        if let existing = vblankPaceTimer {
            timer = existing
        } else {
            let created = DispatchSource.makeTimerSource(flags: .strict, queue: presentQueue)
            created.setEventHandler { [weak self] in
                guard let self else { return }
                self.lock.lock()
                if self.pending != nil || self.needsRedraw {
                    self.scheduleDrawLocked()
                }
                self.lock.unlock()
            }
            created.resume()
            vblankPaceTimer = created
            timer = created
        }
        let delay = max(0.0002, fireAt - now)
        timer.schedule(deadline: .now() + delay, repeating: .never, leeway: .nanoseconds(0))
    }

    private func maxInFlightDrawablesLocked() -> Int {
        if let override = inFlightLimitOverride {
            return override
        }
        if refreshDuration > 0 && refreshDuration <= Self.highRefreshPeriodThreshold {
            return Self.highRefreshMaxInFlightDrawables
        }
        return Self.baseMaxInFlightDrawables
    }

    // Always reserve at least one drawable slot exclusively for incoming video frames so
    // cursor-only redraws never stall 180-240 fps video presentation in `pending`.
    private func maxCursorInFlightDrawablesLocked() -> Int {
        max(1, maxInFlightDrawablesLocked() - 1)
    }

    private func releaseInFlightLocked(_ flightID: UInt64) {
        guard inFlightDeadlines.removeValue(forKey: flightID) != nil else { return }
        let limit = pending != nil ? maxInFlightDrawablesLocked() : maxCursorInFlightDrawablesLocked()
        if (pending != nil || needsRedraw) && inFlightDrawables < limit {
            scheduleDrawLocked()
        }
    }

    // Called with `lock` held. Arms at most one 50 ms coalesced watchdog while any drawable is
    // in flight, avoiding a per-frame `asyncAfter` timer closure at 180-240 Hz.
    private func scheduleWatchdogLocked() {
        guard !watchdogScheduled, let earliest = inFlightDeadlines.values.min() else { return }
        watchdogScheduled = true
        let now = DispatchTime.now().uptimeNanoseconds
        let delayNs = earliest > now ? max(1_000_000, earliest - now) : 1_000_000
        presentQueue.asyncAfter(deadline: .now() + .nanoseconds(Int(min(delayNs, UInt64(Int.max))))) { [weak self] in
            guard let self else { return }
            self.lock.lock()
            self.watchdogScheduled = false
            let now = DispatchTime.now().uptimeNanoseconds
            var expired = false
            for (id, deadline) in self.inFlightDeadlines where deadline <= now {
                self.inFlightDeadlines.removeValue(forKey: id)
                expired = true
            }
            if expired && (self.pending != nil || self.needsRedraw) {
                self.scheduleDrawLocked()
            }
            if !self.inFlightDeadlines.isEmpty {
                self.scheduleWatchdogLocked()
            }
            self.lock.unlock()
        }
    }

    // Called with lock held. Share the queued draw with incoming video and never contend with
    // video frames for the final in-flight drawable slot.
    private func endCursorUpdate(changed: Bool) {
        if changed { needsRedraw = true }
        guard changed && Self.onArrival else {
            lock.unlock()
            return
        }
        let cursorOnly = pending == nil
        if cursorOnly {
            if inFlightDrawables >= maxCursorInFlightDrawablesLocked() {
                scheduleWatchdogLocked()
                lock.unlock()
                return
            }
            if refreshDuration > 0 {
                let now = CACurrentMediaTime()
                let duration = refreshDuration
                var target = refreshTarget
                if target <= now {
                    let steps = floor((now - target) / duration) + 1
                    target += steps * duration
                }
                let lead = min(0.0020, 0.45 * duration)
                let fireAt = target - lead
                let videoActive = lastVideoDrawCommitTime > 0 && (now - lastVideoDrawCommitTime) < max(duration * 2.0, 0.012)
                let busy = videoActive || inFlightDrawables >= 1 || (now - lastDrawCommitTime) < duration * 0.6
                if busy && fireAt > now + 0.00025 {
                    let schedule = !cursorDeadlineScheduled
                    if schedule { cursorDeadlineScheduled = true }
                    lock.unlock()
                    if schedule {
                        presentQueue.asyncAfter(deadline: .now() + (fireAt - now)) { [weak self] in
                            guard let self else { return }
                            self.lock.lock()
                            self.cursorDeadlineScheduled = false
                            if self.pending != nil || (self.needsRedraw && self.inFlightDrawables < self.maxCursorInFlightDrawablesLocked()) {
                                self.scheduleDrawLocked()
                            }
                            self.lock.unlock()
                        }
                    }
                    return
                }
            }
        }
        scheduleDrawLocked()
        lock.unlock()
    }
    #endif

    /// Records display refresh timing from CADisplayLink (for scanout-aligned cursor latching on
    /// macOS) and notifies `onDisplayRefresh` on both macOS and iOS/iPadOS.
    func noteDisplayRefresh(target: Double, duration: Double) {
        guard target.isFinite, target > 0, duration.isFinite, duration >= 0.001, duration <= 0.1 else { return }
        lock.lock()
        #if os(macOS)
            refreshTarget = target
            refreshDuration = duration
        #endif
        let callback = onDisplayRefresh
        lock.unlock()
        callback?(target, duration)
    }

    private func cursorPipeline(_ format: MTLPixelFormat, hdr: Bool) -> MTLRenderPipelineState? {
        let key = "cur-\(format.rawValue)-\(hdr)"
        pipelineLock.lock()
        defer { pipelineLock.unlock() }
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
    private var pendingMsLog: [Double] = []
    private var gpuDurationLog: [Double] = []
    private var gpuToDispLog: [Double] = []
    private var inFlightAtCommitLog: [Int] = []
    private var presentCbLagLog: [Double] = []
    private var presentedTimesNsLog: [UInt64] = []
    private var lastPresentedTimeNs: UInt64 = 0
    private var telemetryPairSeq: UInt64 = 0
    private var telemetryPairs: [UInt64: (gpuEnd: Double, presented: Double)] = [:]
    private var lastFrameUsedMetalFX = false

    func takeStageLogs() -> (commit: [Double], gpu: [Double]) {
        lock.lock()
        defer { commitLog = []; gpuDoneLog = []; lock.unlock() }
        return (commitLog, gpuDoneLog)
    }

    func takePresentationTelemetry() -> PresentationTelemetry {
        #if os(macOS)
            let nextOverride = Self.readInFlightLimitOverride()
            let nextPace = Self.readVBlankPaceEnabled()
        #endif
        lock.lock()
        #if os(macOS)
            inFlightLimitOverride = nextOverride
            vblankPaceEnabled = nextPace
        #endif
        var t = PresentationTelemetry()
        t.pendingMs = pendingMsLog
        t.gpuMs = gpuDurationLog
        t.gpuToDispMs = gpuToDispLog
        t.inFlightAtCommit = inFlightAtCommitLog
        t.presentCbLagMs = presentCbLagLog
        let rawTimes = presentedTimesNsLog
        let prevTime = lastPresentedTimeNs
        pendingMsLog = []
        gpuDurationLog = []
        gpuToDispLog = []
        inFlightAtCommitLog = []
        presentCbLagLog = []
        presentedTimesNsLog = []
        t.metalFX = lastFrameUsedMetalFX
        #if os(macOS)
            t.inFlightLimit = maxInFlightDrawablesLocked()
        #else
            t.inFlightLimit = 1
        #endif
        lock.unlock()

        if !rawTimes.isEmpty {
            let sorted = rawTimes.sorted()
            var last = prevTime
            t.presentedGapsMs.reserveCapacity(sorted.count)
            for ts in sorted {
                if last > 0 && ts > last {
                    t.presentedGapsMs.append(Double(ts - last) / 1e6)
                }
                if ts > last { last = ts }
            }
            lock.lock()
            if last > lastPresentedTimeNs { lastPresentedTimeNs = last }
            lock.unlock()
        }
        #if REMOTEMAN_METAL_STATS
            t.gridRuns = presentationDiagnostics.snapshot().gridRuns
        #endif
        return t
    }

    // Called with `lock` held.
    private func recordTelemetryPairLocked(seq: UInt64, gpuEnd: Double? = nil, presented: Double? = nil) {
        var pair = telemetryPairs[seq] ?? (gpuEnd: 0, presented: 0)
        if let gpuEnd, gpuEnd > 0 { pair.gpuEnd = gpuEnd }
        if let presented, presented > 0 { pair.presented = presented }
        if pair.gpuEnd > 0 && pair.presented > 0 {
            telemetryPairs.removeValue(forKey: seq)
            if pair.presented >= pair.gpuEnd, gpuToDispLog.count < 2_000 {
                gpuToDispLog.append((pair.presented - pair.gpuEnd) * 1000)
            }
        } else {
            telemetryPairs[seq] = pair
            if telemetryPairs.count > 64, let oldest = telemetryPairs.keys.min() {
                telemetryPairs.removeValue(forKey: oldest)
            }
        }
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

    /// Main thread: sync `CAMetalLayer.drawableSize` immediately after a view resize or unhide
    /// so arrival-driven draws never render into a stale drawable size.
    func syncLayerSize() {
        lock.lock()
        let hasFrame = (pending ?? current) != nil
        lock.unlock()
        let size = hasFrame ? drawableSize : CGSize(width: 16, height: 16)
        if size.width >= 1, size.height >= 1, layer.drawableSize != size {
            layer.drawableSize = size
            setNeedsRedraw()
        }
        layerSize = layer.drawableSize
    }

    /// Main thread: combined display-refresh update + layer sync + draw scheduling + video size
    /// query under a single lock acquisition per tick in steady state.
    func displayRefreshTick(target: Double, duration: Double) -> CGSize? {
        let validTiming = target.isFinite && target > 0 && duration.isFinite && duration >= 0.001 && duration <= 0.1
        guard Self.onArrival else {
            noteDisplayRefresh(target: target, duration: duration)
            draw()
            return videoSize
        }
        lock.lock()
        if validTiming {
            #if os(macOS)
                refreshTarget = target
                refreshDuration = duration
            #endif
        }
        let callback = validTiming ? onDisplayRefresh : nil
        let pb = (pending ?? current)?.pixelBuffer
        let hasFrame = pb != nil
        let vSize = pb.map { CGSize(width: CVPixelBufferGetWidth($0), height: CVPixelBufferGetHeight($0)) }
        let wantedSize = hasFrame ? drawableSize : CGSize(width: 16, height: 16)
        if layerSize == wantedSize, needsRedraw || pending != nil {
            scheduleDrawLocked()
        }
        lock.unlock()
        callback?(target, duration)
        if wantedSize.width >= 1, wantedSize.height >= 1, layer.drawableSize != wantedSize {
            layer.drawableSize = wantedSize
            lock.lock()
            needsRedraw = true
            scheduleDrawLocked()
            lock.unlock()
        }
        layerSize = layer.drawableSize
        return vSize
    }

    /// Main thread: keep the layer's size and, when frames are drawn as they come, draw what needs
    /// drawing again (a zoom, a new size, the end of a picture). Call at each display refresh.
    func tick() {
        guard Self.onArrival else { return draw() }
        syncLayerSize()
        lock.lock()
        if needsRedraw || pending != nil { scheduleDrawLocked() }
        lock.unlock()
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
            // Keep 3 swapchain buffers (`maximumDrawableCount = 3`) and gate unpresented drawables
            // on `addPresentedHandler` with a refresh-aware cap (2 at <= 120 Hz to avoid queuing
            // extra refreshes ahead, 3 above ~133 Hz to avoid the ~174 fps callback-lag wall on
            // 240 Hz displays). A single coalesced 50 ms watchdog releases stuck occluded entries.
            layer.displaySyncEnabled = false
            layer.maximumDrawableCount = 3
            layer.allowsNextDrawableTimeout = true
        #endif
        #if canImport(MetalFX)
            if #available(macOS 14.0, iOS 16.0, *) {
                metalFXStorage = MetalFXCache()
            }
        #endif
        CVMetalTextureCacheCreate(nil, nil, device, nil, &cache)
    }

    private func pipeline(_ format: MTLPixelFormat, hdr: Bool, eightBit: Bool = false) -> MTLRenderPipelineState? {
        let key = "\(format.rawValue)-\(hdr)-\(eightBit)"
        pipelineLock.lock()
        defer { pipelineLock.unlock() }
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

    private func blitPipeline(_ format: MTLPixelFormat) -> MTLRenderPipelineState? {
        let key = "blit-\(format.rawValue)"
        pipelineLock.lock()
        defer { pipelineLock.unlock() }
        if let p = pipelines[key] { return p }
        let d = MTLRenderPipelineDescriptor()
        d.vertexFunction = library.makeFunction(name: "rm_vertex")
        d.fragmentFunction = library.makeFunction(name: "rm_fragment_blit")
        d.colorAttachments[0].pixelFormat = format
        let p = try? device.makeRenderPipelineState(descriptor: d)
        pipelines[key] = p
        return p
    }

    // Called with `lock` held. Keeps at most one draw queued and never dispatches when all
    // allowed unpresented drawables are already in flight, so newer frames supersede older pending ones.
    private func scheduleDrawLocked() {
        guard Self.onArrival, !drawQueued else { return }
        #if os(macOS)
            let limit = pending != nil ? maxInFlightDrawablesLocked() : maxCursorInFlightDrawablesLocked()
            if inFlightDrawables >= limit {
                scheduleWatchdogLocked()
                return
            }
        #endif
        drawQueued = true
        presentQueue.async { [weak self] in
            guard let self else { return }
            self.lock.lock()
            self.drawQueued = false
            self.lock.unlock()
            self.draw(sized: false)
        }
    }

    /// Hand over a decoded frame. Any thread. The newest frame wins.
    func submit(_ f: DecodedFrame) {
        submit(Frame(pixelBuffer: f.pixelBuffer, number: f.number, ageUs: f.ageUs, receivedNs: f.receivedNs,
                     decoding: f.decodeStartNs..<f.decodedNs, hostTiming: f.hostTiming))
    }

    func submit(_ f: Frame) {
        var f = f
        if f.submittedNs == 0 { f.submittedNs = DispatchTime.now().uptimeNanoseconds }
        lock.lock()
        if pending != nil { superseded += 1 }
        pending = f
        // One draw waiting at a time: frames that come while it waits only replace what it will
        // draw, so that a burst never queues up drawables (newest wins, as at the tick).
        scheduleDrawLocked()
        lock.unlock()
    }
    private var drawQueued = false

    func clear() {
        lock.lock()
        pending = nil
        current = nil
        #if REMOTEMAN_METAL_STATS
            presentationDiagnostics.reset()
            statsTexture.hide()
        #endif
        cursorOverlay.visible = false
        #if os(macOS)
            cursorStamp = nil
            lastDrawCommitTime = 0
            lastVideoDrawCommitTime = 0
            lastCommittedVBlankTarget = 0
            vblankPaceTimer?.cancel()
            vblankPaceTimer = nil
            inFlightDeadlines.removeAll(keepingCapacity: true)
        #endif
        pendingMsLog = []
        gpuDurationLog = []
        gpuToDispLog = []
        inFlightAtCommitLog = []
        presentCbLagLog = []
        presentedTimesNsLog = []
        lastPresentedTimeNs = 0
        telemetryPairs.removeAll(keepingCapacity: true)
        lastFrameUsedMetalFX = false
        needsRedraw = true
        lock.unlock()
        #if canImport(MetalFX)
            if #available(macOS 14.0, iOS 16.0, *), let cache = metalFXStorage as? MetalFXCache {
                cache.clear()
            }
        #endif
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

    /// One pass for video and optional live controls (or 3-pass MetalFX spatial upscale when
    /// upscaling a lower-resolution stream to a high-DPI panel, while keeping the drawable
    /// `framebufferOnly = true` for direct-to-display scanout). Probes and saved images request
    /// the video alone, independently of zoom.
    func encode(
        _ pb: CVPixelBuffer?, into target: MTLTexture, format: MTLPixelFormat, commandBuffer: MTLCommandBuffer, zoomed: Bool = true,
        room: Float? = nil, overlays: Bool = true
    ) -> [Any] {
        // An HDR picture into a float target keeps its light; into any other (a screenshot) it is
        // eased down to SDR white.
        let float = format == .rgba16Float
        if pb != nil, pipeline(format, hdr: hdr) == nil, !reportedNoPipeline {
            reportedNoPipeline = true
            print("remoteman: no pipeline for format \(format.rawValue), HDR \(hdr)")
        }
        var keep: [Any] = []
        let tw = Double(target.width), th = Double(target.height)
        var upscaledTexture: MTLTexture?
        var videoDims: (vw: Double, vh: Double, rect: CGRect)?
        var directVideo: (ty: MTLTexture, tc: MTLTexture, p: MTLRenderPipelineState, rect: CGRect, vw: Double, vh: Double)?

        var usedMetalFX = false

        if let pb, let (ty, tc, ky, kc, eightBit) = textures(pb), let p = pipeline(format, hdr: hdr, eightBit: eightBit) {
            let videoW = CVPixelBufferGetWidth(pb), videoH = CVPixelBufferGetHeight(pb)
            let vw = Double(videoW), vh = Double(videoH)
            let r = videoRect(in: CGSize(width: tw, height: th), zoomed: zoomed)
            let outW = max(1, Int(r.width.rounded())), outH = max(1, Int(r.height.rounded()))
            keep = [ky, kc, pb]

            #if canImport(MetalFX)
            if #available(macOS 14.0, iOS 16.0, *),
               Self.metalFXEnabled,
               (!zoomed || zoom <= 1),
               (outW > videoW || outH > videoH), outW >= videoW, outH >= videoH,
               videoW > 0, videoH > 0, outW <= target.width, outH <= target.height,
               MTLFXSpatialScalerDescriptor.supportsDevice(device),
               let fxCache = metalFXStorage as? MetalFXCache,
               let lease = fxCache.acquire(
                   device: device,
                   key: MetalFXCache.Key(videoW: videoW, videoH: videoH, outW: outW, outH: outH, format: format, hdr: hdr)
               ),
               blitPipeline(format) != nil
            {
                // Pass 1: YCbCr -> RGB/HDR into cached video-resolution intermediate texture.
                let colorPass = MTLRenderPassDescriptor()
                colorPass.colorAttachments[0].texture = lease.input
                colorPass.colorAttachments[0].loadAction = .dontCare
                colorPass.colorAttachments[0].storeAction = .store
                if let colorEnc = commandBuffer.makeRenderCommandEncoder(descriptor: colorPass) {
                    var fullQuad = SIMD4<Float>(1, 1, 0, 0)
                    colorEnc.setRenderPipelineState(p)
                    colorEnc.setVertexBytes(&fullQuad, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
                    colorEnc.setFragmentTexture(ty, index: 0)
                    colorEnc.setFragmentTexture(tc, index: 1)
                    if hdr {
                        var light = SIMD2<Float>(max(sdrWhite, 1), float ? (room ?? max(headroom(), 1)) : 1)
                        colorEnc.setFragmentBytes(&light, length: MemoryLayout<SIMD2<Float>>.size, index: 0)
                    }
                    colorEnc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
                    colorEnc.endEncoding()

                    // Pass 2: MetalFX Spatial Scaler into cached output-resolution texture.
                    lease.scaler.colorTexture = lease.input
                    lease.scaler.outputTexture = lease.output
                    lease.scaler.inputContentWidth = videoW
                    lease.scaler.inputContentHeight = videoH
                    lease.scaler.encode(commandBuffer: commandBuffer)

                    let releaseFX = lease.release
                    commandBuffer.addCompletedHandler { _ in releaseFX() }

                    upscaledTexture = lease.output
                    videoDims = (vw, vh, r)
                    usedMetalFX = true
                    keep.append(lease.input)
                    keep.append(lease.output)
                } else {
                    lease.release()
                }
            }
            #endif

            if upscaledTexture == nil {
                directVideo = (ty, tc, p, r, vw, vh)
                videoDims = (vw, vh, r)
            }
        }

        if overlays, pb != nil {
            lock.lock()
            lastFrameUsedMetalFX = usedMetalFX
            lock.unlock()
        }

        // Final pass onto `target` (keeps `layer.framebufferOnly = true` intact): either composites
        // the MetalFX-upscaled texture or converts YCbCr directly, then overlays stats & cursor.
        // Skip the full-screen 4K `.clear` when the video quad covers every pixel of `target`.
        let coversTarget = videoDims.map {
            $0.rect.minX <= 0 && $0.rect.minY <= 0 && $0.rect.maxX >= tw && $0.rect.maxY >= th
        } ?? false
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = target
        pass.colorAttachments[0].loadAction = coversTarget ? .dontCare : .clear
        if !coversTarget {
            pass.colorAttachments[0].clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
        }
        pass.colorAttachments[0].storeAction = .store
        guard let enc = commandBuffer.makeRenderCommandEncoder(descriptor: pass) else { return [] }

        if let outTex = upscaledTexture, let (_, _, r) = videoDims, let bp = blitPipeline(format) {
            var uniforms = SIMD4<Float>(
                Float(r.width / tw), Float(r.height / th), Float((r.midX / tw) * 2 - 1), Float(1 - (r.midY / th) * 2))
            enc.setRenderPipelineState(bp)
            enc.setVertexBytes(&uniforms, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
            enc.setFragmentTexture(outTex, index: 0)
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        } else if let dv = directVideo {
            let r = dv.rect
            var uniforms = SIMD4<Float>(
                Float(r.width / tw), Float(r.height / th), Float((r.midX / tw) * 2 - 1), Float(1 - (r.midY / th) * 2))
            enc.setRenderPipelineState(dv.p)
            enc.setVertexBytes(&uniforms, length: MemoryLayout<SIMD4<Float>>.size, index: 0)
            enc.setFragmentTexture(dv.ty, index: 0)
            enc.setFragmentTexture(dv.tc, index: 1)
            if hdr {
                var light = SIMD2<Float>(max(sdrWhite, 1), float ? (room ?? max(headroom(), 1)) : 1)
                enc.setFragmentBytes(&light, length: MemoryLayout<SIMD2<Float>>.size, index: 0)
            }
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        }

        if let (vw, vh, r) = videoDims, overlays {
            #if REMOTEMAN_METAL_STATS
                statsTexture.encode(into: target, encoder: enc, commandBuffer: commandBuffer) {
                    cursorPipeline(format, hdr: float)
                }
            #endif
            // Keep the captured host cursor above the card.
            lock.lock()
            let cur = cursorOverlay
            lock.unlock()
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
        enc.endEncoding()
        return keep
    }

    /// Draw the newest frame if there is one that hasn't been shown. Call at each display refresh.
    func draw(sized: Bool = true) {
        let drawStartNs = DispatchTime.now().uptimeNanoseconds
        lock.lock()
        #if os(macOS)
            // Never block presentQueue waiting inside nextDrawable() when all allowed unpresented
            // drawables are already in flight: leave the newest frame in `pending` so subsequent
            // decoded frames supersede it, and let presentation completion trigger the next draw.
            // Cursor-only/redraw work also leaves one slot reserved for incoming video frames.
            if Self.onArrival {
                let limit = pending != nil ? maxInFlightDrawablesLocked() : maxCursorInFlightDrawablesLocked()
                if inFlightDrawables >= limit {
                    scheduleWatchdogLocked()
                    lock.unlock()
                    return
                }
            }
            var prevCommittedVBlankTarget: Double = 0
            if Self.onArrival && pending != nil && vblankPaceEnabled {
                let nowCommitCheck = CACurrentMediaTime()
                if let (target, lead) = nextVBlankTargetLocked(now: nowCommitCheck) {
                    let minSpacing = 0.70 * refreshDuration
                    let tooSoon = lastVideoDrawCommitTime > 0
                        && nowCommitCheck >= lastVideoDrawCommitTime
                        && (nowCommitCheck - lastVideoDrawCommitTime) < minSpacing
                    let sameVBlank = lastCommittedVBlankTarget > 0
                        && target >= lastCommittedVBlankTarget - refreshDuration * 2
                        && lastCommittedVBlankTarget <= nowCommitCheck + 0.1
                        && target <= lastCommittedVBlankTarget + 0.5 * refreshDuration
                    if sameVBlank || tooSoon {
                        var fireAt = nowCommitCheck + 0.0002
                        if sameVBlank {
                            fireAt = max(fireAt, lastCommittedVBlankTarget - lead + 0.00015)
                        }
                        if tooSoon {
                            fireAt = max(fireAt, lastVideoDrawCommitTime + minSpacing)
                        }
                        scheduleVBlankPaceLocked(fireAt: fireAt, now: nowCommitCheck)
                        lock.unlock()
                        return
                    }
                    prevCommittedVBlankTarget = lastCommittedVBlankTarget
                    lastCommittedVBlankTarget = target
                }
            }
        #endif
        #if REMOTEMAN_METAL_STATS
            let ticket = pending.map { _ in presentationDiagnostics.beginFrame() }
        #endif
        let fresh = pending
        pending = nil
        if let fresh { current = fresh }
        let frame = current
        let redraw = needsRedraw
        needsRedraw = false
        guard fresh != nil || redraw else {
            lock.unlock()
            return
        }
        #if os(macOS)
            if fresh != nil && inFlightAtCommitLog.count < 2_000 {
                inFlightAtCommitLog.append(inFlightDrawables)
            }
            nextInFlightID &+= 1
            let flightID = nextInFlightID
            inFlightDeadlines[flightID] = drawStartNs &+ Self.inFlightWatchdogNs
            let nowCommit = CACurrentMediaTime()
            lastDrawCommitTime = nowCommit
            if fresh != nil { lastVideoDrawCommitTime = nowCommit }
            scheduleWatchdogLocked()
        #endif
        var pairSeq: UInt64 = 0
        if fresh != nil {
            telemetryPairSeq &+= 1
            pairSeq = telemetryPairSeq
        }
        lock.unlock()
        // With no picture the layer is black whatever its size: a few pixels then, so that the
        // full-size buffers behind the view go back until there is a picture again.
        if sized {
            let size = frame == nil ? CGSize(width: 16, height: 16) : drawableSize
            if size.width >= 1, size.height >= 1, layer.drawableSize != size { layer.drawableSize = size }
        }
        #if MAC_GPUI_REPLAY
            let waiting = DispatchTime.now().uptimeNanoseconds
        #endif
        let drawable = layer.nextDrawable()
        guard let drawable, let cb = queue.makeCommandBuffer() else {
            lock.lock()
            #if os(macOS)
                inFlightDeadlines.removeValue(forKey: flightID)
                if fresh != nil { lastCommittedVBlankTarget = prevCommittedVBlankTarget }
            #endif
            if let fresh, pending == nil { pending = fresh }
            if redraw || fresh != nil { needsRedraw = true }
            lock.unlock()
            if !reportedNoDrawable { reportedNoDrawable = true; print("remoteman: the layer gave no drawable (format \(layer.pixelFormat.rawValue))") }
            return
        }
        let keep = encode(frame?.pixelBuffer, into: drawable.texture, format: layer.pixelFormat, commandBuffer: cb)
        #if os(macOS)
            let hasPresentedWork = true
        #elseif !targetEnvironment(simulator)
            let hasPresentedWork = fresh != nil && !keep.isEmpty
        #else
            let hasPresentedWork = false
        #endif
        if hasPresentedWork {
            #if !targetEnvironment(simulator)
                let freshForPresent = !keep.isEmpty ? fresh : nil
                let came = freshForPresent?.receivedNs ?? 0
                let age = freshForPresent?.ageUs ?? -1
                let host = freshForPresent?.hostTiming ?? HostFrameTiming()
                let decode = freshForPresent.flatMap { $0.decoding ?? $0.receivedNs..<$0.receivedNs }
                #if MAC_GPUI_REPLAY
                    let waitingForReplay = waiting
                    let number = freshForPresent?.number ?? 0
                    if freshForPresent != nil {
                        ReplayTrace.shared.add("drawable", number, waitingForReplay, DispatchTime.now().uptimeNanoseconds)
                    }
                #endif
            #endif
            #if REMOTEMAN_METAL_STATS
                let diagTicket = !keep.isEmpty ? ticket : nil
            #endif
            let trackTelemetry = fresh != nil && !keep.isEmpty
            drawable.addPresentedHandler { [weak self] d in
                let handlerNow = CACurrentMediaTime()
                guard let self else { return }
                let presentedTime = d.presentedTime
                let validTime = presentedTime.isFinite && presentedTime > 0
                #if os(macOS)
                    self.lock.lock()
                    self.releaseInFlightLocked(flightID)
                    self.lock.unlock()
                #endif
                #if REMOTEMAN_METAL_STATS
                    if let diagTicket, validTime {
                        self.presentationDiagnostics.presented(diagTicket, at: presentedTime)
                    }
                #endif
                #if !targetEnvironment(simulator)
                    if validTime {
                        if trackTelemetry, let ns = UInt64(exactly: (presentedTime * 1e9).rounded()), ns > 0 {
                            let cbLagMs = (handlerNow - presentedTime) * 1000
                            self.lock.lock()
                            if self.presentedTimesNsLog.count < 2_000 { self.presentedTimesNsLog.append(ns) }
                            if cbLagMs >= 0 && cbLagMs < 1_000 && self.presentCbLagLog.count < 2_000 {
                                self.presentCbLagLog.append(cbLagMs)
                            }
                            self.recordTelemetryPairLocked(seq: pairSeq, presented: presentedTime)
                            self.lock.unlock()
                        }
                        if freshForPresent != nil, let decode {
                            #if MAC_GPUI_REPLAY
                                ReplayTrace.shared.add("display", number, UInt64(presentedTime * 1e9), 0)
                            #endif
                            if let timing = FrameLatency(ageUs: age, receivedNs: came, decodeStartNs: decode.lowerBound,
                                                         decodedNs: decode.upperBound, presentedTime: presentedTime, host: host) {
                                self.lock.lock()
                                if self.onScreenLog.count < 200_000 { self.onScreenLog.append(timing.localMs) }
                                if self.onScreenRecent.count < 2_000 { self.onScreenRecent.append(timing) }
                                self.lock.unlock()
                            }
                        }
                    }
                #endif
            }
        }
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
            guard let self else { return }
            #if os(macOS)
                if done.status != .completed {
                    self.lock.lock()
                    self.releaseInFlightLocked(flightID)
                    self.lock.unlock()
                }
            #endif
            // When the GPU had finished drawing it, against when it came.
            #if REMOTEMAN_METAL_STATS
                if let ticket, !keep.isEmpty, done.status == .completed {
                    self.presentationDiagnostics.gpuEnded(ticket, at: done.gpuEndTime)
                }
            #endif
            if let came, done.gpuEndTime > 0 {
                #if MAC_GPUI_REPLAY
                    if let n = gpuFrame { ReplayTrace.shared.add("gpu", n, UInt64(done.gpuEndTime * 1e9), 0) }
                #endif
                let ms = (done.gpuEndTime * 1e9 - Double(came)) / 1e6
                let gpuMs = done.gpuStartTime > 0 && done.gpuEndTime >= done.gpuStartTime
                    ? (done.gpuEndTime - done.gpuStartTime) * 1000 : -1
                self.lock.lock()
                if self.gpuDoneLog.count < 200_000 { self.gpuDoneLog.append(ms) }
                if !keep.isEmpty, done.status == .completed {
                    if gpuMs >= 0, self.gpuDurationLog.count < 2_000 { self.gpuDurationLog.append(gpuMs) }
                    if pairSeq > 0 { self.recordTelemetryPairLocked(seq: pairSeq, gpuEnd: done.gpuEndTime) }
                }
                self.lock.unlock()
            }
        }
        cb.commit()
        if let came {
            let nowNs = DispatchTime.now().uptimeNanoseconds
            let ms = Double(nowNs - came) / 1e6
            let waitBase = (fresh?.submittedNs ?? 0) > 0 && drawStartNs >= (fresh?.submittedNs ?? 0)
                ? fresh!.submittedNs : came
            let waitMs = drawStartNs >= waitBase ? Double(drawStartNs - waitBase) / 1e6 : 0
            lock.lock()
            if commitLog.count < 200_000 { commitLog.append(ms) }
            if pendingMsLog.count < 2_000 { pendingMsLog.append(waitMs) }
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
        let keep = encode(pb, into: target, format: .bgra8Unorm, commandBuffer: cb, zoomed: false, overlays: false)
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
