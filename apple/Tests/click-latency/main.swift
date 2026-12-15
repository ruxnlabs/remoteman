// swiftc apple/Shared/{Bitstream,VideoDecoder,Renderer}.swift apple/Tests/click-latency/main.swift -o /tmp/click-latency && /tmp/click-latency
import CoreVideo
import Foundation

let format420 = kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
let format444 = kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange

// Neutral 10-bit picture with one optional square in source coordinates.
func picture(_ format: OSType = format420, size: Int = 128, left: Int = 60, top: Int = 60,
             side: Int = 8, channel: Int = 0, delta: Int = 0) -> CVPixelBuffer {
    var image: CVPixelBuffer?
    precondition(CVPixelBufferCreate(nil, size, size, format, nil, &image) == kCVReturnSuccess)
    let buffer = image!
    precondition(CVPixelBufferLockBaseAddress(buffer, []) == kCVReturnSuccess)
    defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
    for plane in 0...1 {
        let start = CVPixelBufferGetBaseAddressOfPlane(buffer, plane)!
        let scale = plane == 1 && format == format420 ? 2 : 1
        for y in 0..<CVPixelBufferGetHeightOfPlane(buffer, plane) {
            let row = (start + y * CVPixelBufferGetBytesPerRowOfPlane(buffer, plane)).assumingMemoryBound(to: UInt16.self)
            for x in 0..<CVPixelBufferGetWidthOfPlane(buffer, plane) {
                for c in 0...plane {
                    let inside = (left..<left + side).contains(x * scale) && (top..<top + side).contains(y * scale)
                    let sample = 512 + (inside && plane + c == channel ? delta : 0)
                    row[x * (plane + 1) + c] = UInt16(sample << 6)
                }
            }
        }
    }
    return buffer
}

var meter = VideoRenderer.ClickMeasurement()
let plain = picture(), changed = picture(delta: 100)
func present(_ image: CVPixelBuffer, at time: Double, received: Double? = nil) {
    let batch = meter.presented(image, at: time, generation: meter.generation, received: received ?? time)
    if !batch.isEmpty { meter.complete(batch, results: batch.map { $0.changed() }) }
}
func press(_ time: Double, x: Double = 0.5, y: Double = 0.5) {
    meter.start(at: time, x: x, y: y, now: time + 0.001)
}
func start(_ baseline: CVPixelBuffer = plain, x: Double = 0.5, y: Double = 0.5, time: Double = 10) {
    meter.newStream()
    meter.reset()
    present(baseline, at: 9.5)
    meter.start(at: time, x: x, y: y, now: 10.001)
}
func expect(_ ms: Double, matched: Int = 1, total: Int = 1, last: Double? = nil) {
    let stats = meter.summary
    precondition(stats.matched == matched && stats.total == total)
    precondition(abs(stats.meanMs! - ms) < 0.00001)
    precondition(abs(stats.lastMs! - (last ?? ms)) < 0.00001)
}
func noMatch() {
    precondition(meter.summary.total == 1 && meter.summary.matched == 0)
    precondition(meter.summary.meanMs == nil && meter.summary.lastMs == nil)
}
present(plain, at: 0)
present(plain, at: .nan)
press(10)
present(changed, at: 10.01)
noMatch()
for badTime in [0, -1, 8, 9.4, 10.5, .nan, .infinity] {
    start(time: badTime)
    present(changed, at: 10.6)
    noMatch()
}
for badPosition in [-0.01, 1.01, .nan, .infinity] {
    start(x: badPosition)
    present(changed, at: 10.02)
    noMatch()
}

start()
present(changed, at: 0) // discarded drawable
present(changed, at: 9.4) // older than the baseline
present(plain, at: 10.005)
present(picture(left: 0, top: 0, side: 24, delta: 300), at: 10.010)
present(picture(left: 0, top: 0, side: 128, delta: 15), at: 10.012)
present(picture(side: 2, delta: 300), at: 10.015)
noMatch()
present(changed, at: 10.0235)
present(plain, at: 10.050)
expect(23.5)

// Use the last picture shown before the click even if its handler was delayed.
start()
present(changed, at: 9.99)
present(changed, at: 10.01)
present(plain, at: 10.032)
expect(32)

// A frame already waiting for presentation at mouse-down is not a response.
start()
present(changed, at: 10.004, received: 9.999)
present(changed, at: 10.012)
present(plain, at: 10.034)
expect(34)

for format in [format420, format444] {
    for channel in 0...2 {
        start(picture(format), x: 1, y: 0)
        present(picture(format, left: 120, top: 120, channel: channel, delta: 150), at: 10.01)
        present(picture(format, left: 120, top: 0, channel: channel, delta: -150), at: 10.025)
        expect(25)
    }
}
start()
present(changed, at: 11.501)
noMatch()
for differentStream in [picture(size: 96), picture(format444)] {
    start()
    present(differentStream, at: 10.02)
    noMatch()
}

// A stationary desktop still supplies the reference for the next press.
start()
present(changed, at: 10.02)
press(10.2)
present(plain, at: 10.26)
expect(40, matched: 2, total: 2, last: 60)
press(11)
present(plain, at: 11.05)
present(changed, at: 12.51)
expect(40, matched: 2, total: 3, last: 60)
meter.reset()
precondition(meter.summary.total == 0 && meter.summary.meanMs == nil)
press(13)
present(plain, at: 13.03)
expect(30)
meter.newStream()
press(14)
present(changed, at: 14.02)
expect(30, total: 2)

// Independent targets may respond out of order. An overlapping double click
// without an intermediate change contributes just one sample.
start()
press(10.01, x: 0, y: 0)
present(picture(left: 0, top: 0, delta: 100), at: 10.03)
present(changed, at: 10.05)
expect(35, matched: 2, total: 2, last: 50)
start()
press(10.01)
present(changed, at: 10.03)
expect(20, total: 2)

// Late callbacks and worker results cannot cross a reset.
start()
let old = meter.generation
let work = meter.presented(changed, at: 10.01, generation: old, received: 10.01)
meter.reset()
press(10.02)
precondition(meter.presented(plain, at: 10.03, generation: old, received: 10.03).isEmpty)
meter.complete(work, results: work.map { $0.changed() })
noMatch()
present(plain, at: 10.06)
expect(40)

// The presentation timestamp wins even if sampling runs across the deadline.
start()
let last = meter.presented(changed, at: 11.499, generation: meter.generation, received: 11.499)
present(plain, at: 11.501)
meter.complete(last, results: last.map { $0.changed() })
expect(1499)

// Do not retain an unbounded queue of decoder surfaces or report a later hit.
start()
let active = meter.generation
let first = meter.presented(plain, at: 10.01, generation: active, received: 10.01)
let second = meter.presented(changed, at: 10.02, generation: active, received: 10.02)
precondition(meter.presented(changed, at: 10.03, generation: active, received: 10.03).isEmpty)
meter.complete(first, results: first.map { $0.changed() })
meter.complete(second, results: second.map { $0.changed() })
noMatch()
print("PASS: automatic click average, last, timeout, overlap, reset, stream change, luma, colour, stale callbacks and overload")


// Reference test for the former pixel-based estimate, excluded from the live renderer.
extension VideoRenderer {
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
