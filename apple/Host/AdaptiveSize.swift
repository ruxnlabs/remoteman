// Automatic picture size: when this Mac's encoder can't keep up with the rate the device asked
// for, the stream is made smaller (the display the device asked for stays as it is), and larger
// again once the encoder has room. Decided once a second from that second's figures.
import Foundation

struct AdaptiveSize {
    /// Of the display's width and height. Never below a half, or below 1280×720.
    static let factors: [Double] = [1, 0.75, 2.0 / 3, 0.5]

    /// On for this session (the host's option and the device's wish).
    var on = true
    /// Interactive gaming mode and smoothed path RTT (µs) for WAN-safe hysteresis.
    var gaming = false
    var rttUs: UInt64 = 0
    static let wanRttThresholdUs: UInt64 = 8_000
    var isWan: Bool { rttUs >= Self.wanRttThresholdUs }
    private(set) var factor = 1.0
    private var over = 0, under = 0
    private var lastChange = -1e9, lastDown = -1e9, lastUp = -1e9
    /// How long after a step down before a step up; doubles when a step up didn't hold.
    private(set) var upWait = 30.0

    mutating func setWanContext(gaming: Bool, rttUs: UInt64) {
        self.gaming = gaming
        self.rttUs = rttUs
    }

    static func size(_ w: Int, _ h: Int, _ f: Double) -> (Int, Int) {
        guard f < 1 else { return (w, h) }
        return (Int((Double(w) * f).rounded()) & ~1, Int((Double(h) * f).rounded()) & ~1)
    }
    static func pixels(_ w: Int, _ h: Int, _ f: Double) -> Double {
        let (a, b) = size(w, h, f)
        return Double(a * b)
    }
    /// The factors this display may go to, largest first.
    static func allowed(_ w: Int, _ h: Int) -> [Double] {
        factors.filter { f in
            if f == 1 { return true }
            let (a, b) = size(w, h, f)
            return a >= 1280 && b >= 720
        }
    }
    /// The largest allowed factor whose pixels fit in `wanted`, or the smallest there is.
    static func fit(_ w: Int, _ h: Int, wanted: Double) -> Double {
        let all = allowed(w, h)
        return all.first { pixels(w, h, $0) <= wanted } ?? all.last ?? 1
    }
    static func frameMs(_ fps: Int) -> Double { 1000 / Double(min(max(fps, 1), 120)) }
    /// A marginal overload is kept: going a step down to save it costs sharpness for a ms or two
    /// (measured: 8.6 to 9.6 ms a frame at 2560×1440 from a 4K display against 8.3 ms at 120 Hz,
    /// nothing dropped; 1.15 left seconds at 9.57 against 9.58, so 1.2).
    static let tolerance = 1.2
    /// Seconds after a change that say nothing yet (a new encoder, a whole frame, the capture settling).
    static let settle = 2.0

    /// The encode time a picture of `pixels` is expected to take, from the times measured at other
    /// sizes (stream pixels to median ms): the nearest size measured, in proportion. Time per pixel
    /// is not the same at every size (smaller pictures cost more a pixel), so the nearest is used.
    /// Only a size within twice or half the pixels says much: scaled up from a much smaller one
    /// it overestimates badly (a 640×806 picture at 2.7 ms gave 48 ms for 3840×2160, which takes
    /// 18), so that is taken only from above, where it errs on the large side; none near: unknown.
    static func estimate(_ pixels: Double, from measured: [Int: Double]) -> Double? {
        let near = measured.filter { abs(log(Double($0.key) / pixels)) <= log(2.0) }
        if let n = near.min(by: { abs(log(Double($0.key) / pixels)) < abs(log(Double($1.key) / pixels)) }) {
            return n.value * pixels / Double(n.key)
        }
        // From the nearest larger size: a smaller picture costs more a pixel, so this is low if anything.
        if let above = measured.filter({ Double($0.key) > pixels }).min(by: { $0.key < $1.key }) {
            return above.value * pixels / Double(above.key)
        }
        return nil
    }

    /// Where a new picture starts: the largest size expected to stay under the same limit as the
    /// stepping down, from the times measured so far (none: full size).
    static func start(_ w: Int, _ h: Int, fps: Int, measured: [Int: Double]) -> Double {
        let limit = tolerance * frameMs(fps), all = allowed(w, h)
        return all.first { f in (estimate(pixels(w, h, f), from: measured) ?? 0) <= limit } ?? all.last ?? 1
    }

    /// A new picture (a connection, or a configure to another display): counting starts again.
    mutating func begin(at f: Double) {
        factor = f
        over = 0
        under = 0
    }

    /// One second's figures; returns the factor to go to, if the picture should change now.
    /// `encodeMs` is the median encode time of the frames sent in that second.
    mutating func second(now: Double, width w: Int, height h: Int, fps: Int, encodeMs: Double, sent: Int, dropped: Int) -> Double? {
        // A still desktop says nothing about the encoder.
        guard on, sent >= 20, encodeMs > 0, now - lastChange >= AdaptiveSize.settle else { return nil }
        let allowed = AdaptiveSize.frameMs(fps)
        let all = AdaptiveSize.allowed(w, h)
        let pixNow = AdaptiveSize.pixels(w, h, factor)
        let wanOrGaming = gaming || isWan
        let changeCooldown = wanOrGaming ? 10.0 : 5.0
        let overNeeded = wanOrGaming ? 5 : 3
        // The encoder works on two frames at once, so it keeps up while one frame takes up to a
        // frame time (measured: 8.05 ms a frame at 2560×1440 against 8.3 ms at 120 Hz, nothing dropped).
        // On WAN or in Gaming Mode, transient network backpressure in `rm_host_send_frame` can drop
        // frames while VideoToolbox itself is fast; only count drops as encoder overload when
        // encode time is actually near the frame budget so WAN jitter never thrashes resolution.
        let encoderOver = encodeMs > AdaptiveSize.tolerance * allowed
        let dropOver = dropped * 10 > sent + dropped && (!wanOrGaming || encodeMs > 0.85 * allowed)
        let slow = encoderOver || dropOver
        if slow {
            over += 1
            under = 0
            guard over >= overNeeded, now - lastChange >= changeCooldown else { return nil }
            // Encode time goes roughly with pixels.
            var f = AdaptiveSize.fit(w, h, wanted: pixNow * allowed / encodeMs)
            if f >= factor {
                // Dropping frames at a time that would seem to fit: one step down all the same.
                guard let next = all.first(where: { $0 < factor }) else { return nil }
                f = next
            }
            if now - lastUp < (wanOrGaming ? 60 : 15) { upWait = min(upWait * 2, 300) }
            factor = f
            lastChange = now
            lastDown = now
            over = 0
            return f
        }
        over = 0
        // Hold current resolution against upscaling while Gaming Mode is active to avoid mid-game
        // stream restarts, decoder resets, and IDR keyframe bursts.
        guard !gaming, factor < 1, let up = all.last(where: { $0 > factor }) else {
            under = 0
            return nil
        }
        let estimate = encodeMs * AdaptiveSize.pixels(w, h, up) / pixNow
        let upHeadroom = isWan ? 0.6 : 0.7
        let underNeeded = isWan ? 20 : 10
        let minUpWait = isWan ? max(upWait, 60.0) : upWait
        under = estimate < upHeadroom * allowed ? under + 1 : 0
        guard under >= underNeeded, now - lastChange >= changeCooldown, now - lastDown >= minUpWait else { return nil }
        factor = up
        lastChange = now
        lastUp = now
        under = 0
        return up
    }
}
