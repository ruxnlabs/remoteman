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
