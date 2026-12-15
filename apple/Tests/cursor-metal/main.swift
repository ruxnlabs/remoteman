// swiftc apple/Shared/{Bitstream,VideoDecoder,Renderer}.swift apple/Tests/cursor-metal/main.swift -o /tmp/cursor-metal
import CoreVideo
import Foundation
import CoreGraphics
import QuartzCore

// Use a real Metal command buffer and a private texture without opening a window.
VideoRenderer.onArrival = false
guard let renderer = VideoRenderer() else {
    print("SKIP Metal device unavailable")
    exit(77)
}
let side = 64
var buffer: CVPixelBuffer?
let props = [kCVPixelBufferMetalCompatibilityKey: true, kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary
precondition(CVPixelBufferCreate(nil, side, side, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                                 props, &buffer) == kCVReturnSuccess)
let pb = buffer!
CVPixelBufferLockBaseAddress(pb, [])
for plane in 0...1 {
    memset(CVPixelBufferGetBaseAddressOfPlane(pb, plane)!, plane == 0 ? 16 : 128,
           CVPixelBufferGetBytesPerRowOfPlane(pb, plane) * CVPixelBufferGetHeightOfPlane(pb, plane))
}
CVPixelBufferUnlockBaseAddress(pb, [])
renderer.submit(DecodedFrame(pixelBuffer: pb, number: 1, captureUs: 0, decodeStartNs: 0, decodedNs: 0,
                             ageUs: 0, receivedNs: 1, hostTiming: .init()))
let bytes = Data(repeating: 255, count: 4 * 4 * 4)
let image = CGImage(width: 4, height: 4, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: 16,
                    space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
                    provider: CGDataProvider(data: bytes as CFData)!, decode: nil, shouldInterpolate: false, intent: .defaultIntent)!
let token = UUID()
func stamp(_ n: UInt64, capture: UUID = token, width: Int = side) -> VideoRenderer.CursorStamp {
    .init(capture: capture, sequence: n, motion: n, inputNs: nil, firstNs: nil, width: width, height: side)
}
func visible(_ x: Double) -> Bool { renderer.probe(x: x, y: 0.5, includeCursor: true)!.x > 0.5 }
func place() {
    renderer.setCapturedCursor(image: image, hotX: 2, hotY: 2, x: 0.25, y: 0.5, visible: true, stamp: stamp(1))
}
place()
precondition(visible(0.25) && !visible(0.75))
let done = DispatchSemaphore(value: 0)
DispatchQueue(label: "test.raw").async {
    precondition(renderer.moveCapturedCursor(x: 0.75, y: 0.5, stamp: stamp(3)) == .direct)
    done.signal()
}
precondition(done.wait(timeout: .now() + 2) == .success)
place() // Main thread was still processing an older snapshot.
precondition(!visible(0.25) && visible(0.75))
for (invalid, reason): (VideoRenderer.CursorStamp, VideoRenderer.CursorRoute) in [
    (stamp(2), .stale), (stamp(3), .stale), (stamp(4, capture: UUID()), .overlay), (stamp(4, width: 128), .size)
] {
    precondition(renderer.moveCapturedCursor(x: 0.5, y: 0.5, stamp: invalid) == reason)
}
renderer.setCapturedCursor(image: nil, hotX: 0, hotY: 0, x: 0, y: 0, visible: false)
precondition(renderer.moveCapturedCursor(x: 0.75, y: 0.5, stamp: stamp(5)) == .overlay && !visible(0.75))
place()
renderer.setHDR(false)
precondition(renderer.moveCapturedCursor(x: 0.75, y: 0.5, stamp: stamp(6)) == .overlay)
renderer.clear()
print("PASS offscreen Metal cursor pixels, raw queue, stale main update, wrong capture, resize, hide and stream reset")

// Keep the layer offscreen. Simulate an update arriving during acquisition,
// and a one-shot failure on a stationary video frame.
final class TestLayer: CAMetalLayer {
    var acquire: (() -> Void)?
    var fail = false, calls = 0
    override func nextDrawable() -> CAMetalDrawable? {
        calls += 1
        let callback = acquire
        acquire = nil
        callback?()
        return fail ? nil : super.nextDrawable()
    }
}
let layer = TestLayer()
let live = VideoRenderer(layer: layer)!
live.drawableSize = CGSize(width: side, height: side)
live.submit(DecodedFrame(pixelBuffer: pb, number: 2, captureUs: 0, decodeStartNs: 0, decodedNs: 0,
                         ageUs: 0, receivedNs: 1, hostTiming: .init()))
live.setCapturedCursor(image: image, hotX: 2, hotY: 2, x: 0.25, y: 0.5, visible: true, stamp: stamp(1))
layer.acquire = {
    precondition(live.moveCapturedCursor(x: 0.75, y: 0.5, stamp: stamp(2)) == .direct)
}
live.tick()
precondition(live.counters().presented == 1)
live.tick()
precondition(layer.calls == 1, "late read already included this cursor")
precondition(live.moveCapturedCursor(x: 0.25, y: 0.5, stamp: stamp(3)) == .direct)
layer.fail = true
live.tick()
precondition(layer.calls == 2)
layer.fail = false
live.tick()
live.tick()
precondition(layer.calls == 3, "one retry after a failed drawable")
precondition(live.moveCapturedCursor(x: 0.75, y: 0.5, stamp: stamp(4)) == .direct)
layer.fail = true
live.tick()
live.tick()
live.tick()
precondition(layer.calls == 5, "no unbounded retry after a repeated failure")
live.clear()
print("PASS offscreen drawable, move during acquisition, one redraw retry on failure")

var slot = VideoRenderer.DrawRequests()
slot.cursor = true
precondition(slot.enqueue())
for _ in 0..<1000 { precondition(!slot.enqueue()) }
precondition(slot.begin(fromQueue: true).cursor && slot.enqueue())
slot.redraw = true
slot.cursor = true
slot.cursor = false
precondition(slot.begin(fromQueue: true).needed && !slot.needed)
print("PASS one queued draw during a burst, independent resize preserved")

let batches = VideoRenderer.CursorBatches()
for route: VideoRenderer.CursorRoute? in [.main, .direct, .busy, .overlay, .size, .stale, .prediction, nil] {
    batches.sent(route, at: 1_003_000_000, raw: true, anchorNs: 1_000_000_000, switched: false, reversed: route == .direct)
}
batches.sent(nil, at: 1_004_000_000, raw: false, anchorNs: nil, switched: true, reversed: false)
let paths = batches.take()
precondition(paths.raw == 8 && paths.sent == 7 && paths.direct == 1 && paths.fallback == 5)
precondition(paths.main == 1 && paths.busy == 1 && paths.prediction == 1)
precondition(paths.overlay == 1 && paths.size == 1 && paths.stale == 1 && paths.unanchored == 1)
precondition(paths.appKit == 1 && paths.switches == 1 && paths.turns == 1 && paths.anchor.maximum == 3)
precondition(batches.take().sent == 0)
paths.report()
print("PASS fallback reasons, input source changes, reversals and anchor age")
