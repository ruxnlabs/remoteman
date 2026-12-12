// Automatic picture size: when this Mac's encoder can't keep up with the rate the device asked
// for, the stream is made smaller (the display the device asked for stays as it is), and larger
// again once the encoder has room. Decided once a second from that second's figures.
import Foundation

struct AdaptiveSize {
    /// Of the display's width and height. Never below a half, or below 1280×720.
    static let factors: [Double] = [1, 0.75, 2.0 / 3, 0.5]

    /// On for this session (the host's option and the device's wish).
    var on = true
    private(set) var factor = 1.0
    private var over = 0, under = 0
    private var lastChange = -1e9, lastDown = -1e9, lastUp = -1e9
    /// How long after a step down before a step up; doubles when a step up didn't hold.
    private(set) var upWait = 30.0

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

    /// Where a new picture starts, from the encoder's last measured speed (nil: not known, full size).
    static func start(_ w: Int, _ h: Int, fps: Int, msPerMegapixel: Double?) -> Double {
        guard let ms = msPerMegapixel, ms > 0 else { return 1 }
        let allowed = frameMs(fps)
        if ms * Double(w * h) / 1e6 <= allowed { return 1 }
        return fit(w, h, wanted: allowed / ms * 1e6)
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
        guard on, sent >= 20, encodeMs > 0 else { return nil }
        let allowed = AdaptiveSize.frameMs(fps)
        let all = AdaptiveSize.allowed(w, h)
        let pixNow = AdaptiveSize.pixels(w, h, factor)
        // The encoder works on two frames at once, so it keeps up while one frame takes up to a
        // frame time (measured: 8.05 ms a frame at 2560×1440 against 8.3 ms at 120 Hz, nothing dropped).
        let slow = encodeMs > allowed || dropped * 10 > sent + dropped
        if slow {
            over += 1
            under = 0
            guard over >= 3, now - lastChange >= 5 else { return nil }
            // Encode time goes roughly with pixels.
            var f = AdaptiveSize.fit(w, h, wanted: pixNow * allowed / encodeMs)
            if f >= factor {
                // Dropping frames at a time that would seem to fit: one step down all the same.
                guard let next = all.first(where: { $0 < factor }) else { return nil }
                f = next
            }
            if now - lastUp < 15 { upWait = min(upWait * 2, 300) }
            factor = f
            lastChange = now
            lastDown = now
            over = 0
            return f
        }
        over = 0
        guard factor < 1, let up = all.last(where: { $0 > factor }) else {
            under = 0
            return nil
        }
        let estimate = encodeMs * AdaptiveSize.pixels(w, h, up) / pixNow
        under = estimate < 0.7 * allowed ? under + 1 : 0
        guard under >= 10, now - lastChange >= 5, now - lastDown >= upWait else { return nil }
        factor = up
        lastChange = now
        lastUp = now
        under = 0
        return up
    }
}
