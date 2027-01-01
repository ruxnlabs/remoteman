// A picture in a larger buffer, as an AV1 encoder that pads leaves it, drawn by the real renderer
// without a window: nothing of the padding (zeros, which are green) may show, at any size.
// Run by tools/test-macos-picture.sh.
import CoreGraphics
import CoreVideo
import Foundation
import Metal

VideoRenderer.onArrival = false
guard let renderer = VideoRenderer(), let queue = renderer.device.makeCommandQueue() else { fatalError("Metal renderer unavailable") }

/// Mid grey where the picture is, zeros beyond it.
func padded(_ format: OSType, _ width: Int, _ height: Int, in coded: (Int, Int)) -> CVPixelBuffer {
    var made: CVPixelBuffer?
    let options: [CFString: Any] = [kCVPixelBufferMetalCompatibilityKey: true, kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary]
    guard CVPixelBufferCreate(nil, coded.0, coded.1, format, options as CFDictionary, &made) == kCVReturnSuccess, let buffer = made else {
        fatalError("no buffer of format \(format)")
    }
    let wide = format != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    let half = format != kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange
    CVPixelBufferLockBaseAddress(buffer, [])
    for plane in 0...1 {
        let base = CVPixelBufferGetBaseAddressOfPlane(buffer, plane)!, row = CVPixelBufferGetBytesPerRowOfPlane(buffer, plane)
        memset(base, 0, row * CVPixelBufferGetHeightOfPlane(buffer, plane))
        let down = plane == 1 && half ? height / 2 : height
        let samples = plane == 0 ? width : half ? width : width * 2
        for y in 0..<down {
            if wide {
                let line = (base + y * row).assumingMemoryBound(to: UInt16.self)
                for x in 0..<samples { line[x] = 512 << 6 }
            } else {
                memset(base + y * row, 128, samples)
            }
        }
    }
    CVPixelBufferUnlockBaseAddress(buffer, [])
    return buffer
}

func draw(_ buffer: CVPixelBuffer, _ visible: VisiblePicture?, _ width: Int, _ height: Int) -> [UInt32] {
    let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: width, height: height, mipmapped: false)
    d.usage = [.renderTarget, .shaderRead]
    d.storageMode = .shared
    let target = renderer.device.makeTexture(descriptor: d)!, command = queue.makeCommandBuffer()!
    let keep = renderer.encode(buffer, visible: visible, into: target, format: .bgra8Unorm, commandBuffer: command, zoomed: false, overlays: false)
    precondition(!keep.isEmpty)
    withExtendedLifetime(keep) {
        command.commit()
        command.waitUntilCompleted()
    }
    precondition(command.status == .completed)
    var pixels = [UInt32](repeating: 0, count: width * height)
    target.getBytes(&pixels, bytesPerRow: width * 4, from: MTLRegionMake2D(0, 0, width, height), mipmapLevel: 0)
    return pixels
}

let cases: [(String, OSType, (Int, Int), (Int, Int))] = [
    ("8-bit 4:2:0", kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, (2212, 1152), (2240, 1152)),
    ("10-bit 4:2:0", kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange, (1370, 1044), (1408, 1056)),
    ("10-bit 4:2:0", kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange, (1920, 1080), (1920, 1082)),
    ("10-bit 4:4:4", kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange, (1370, 1044), (1408, 1056)),
]
for hdr in [false, true] {
    renderer.setHDR(hdr)
    for (name, format, size, coded) in cases where !hdr || format != kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange {
        let buffer = padded(format, size.0, size.1, in: coded)
        let visible = VisiblePicture(decodedWidth: coded.0, decodedHeight: coded.1, agreedWidth: size.0, agreedHeight: size.1)
        precondition(visible == VisiblePicture(width: size.0, height: size.1))
        // Its own size, smaller and larger: one even grey.
        for (w, h) in [size, (size.0 / 2, size.1 / 2), (size.0 * 3 / 2, size.1 * 3 / 2)] {
            let pixels = draw(buffer, visible, w, h)
            let other = pixels.firstIndex { $0 != pixels[0] }
            precondition(other == nil, "\(name) \(size) at \(w)x\(h): \(String(pixels[other!], radix: 16)) at \(other! % w),\(other! / w), not \(String(pixels[0], radix: 16))")
        }
        // The check can fail: with the whole buffer drawn, the padding shows.
        let whole = draw(buffer, nil, coded.0, coded.1)
        precondition(whole.contains { $0 != whole[0] })
        // The size everything else goes by (the pointer, the window, a screenshot) is the picture's.
        renderer.submit(VideoRenderer.Frame(pixelBuffer: buffer, visible: visible, number: 1, ageUs: -1, receivedNs: 0))
        precondition(renderer.videoSize == CGSize(width: size.0, height: size.1))
        let shot = renderer.snapshot()!
        precondition(shot.width == size.0 && shot.height == size.1)
        renderer.clear()
    }
}
print("PASS: no padding in the picture, 8 and 10 bits, 4:2:0 and 4:4:4, SDR and HDR")

// A picture of another size waits while one is on screen: input goes by the one on screen.
renderer.setHDR(false)
renderer.drawableSize = CGSize(width: 2000, height: 1000)
func submit(_ width: Int, _ height: Int, in coded: (Int, Int)) {
    let visible = VisiblePicture(decodedWidth: coded.0, decodedHeight: coded.1, agreedWidth: width, agreedHeight: height)
    precondition(visible.width == width && visible.height == height)
    renderer.submit(VideoRenderer.Frame(pixelBuffer: padded(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, width, height, in: coded),
                                        visible: visible, number: 1, ageUs: -1, receivedNs: 1))
}
let before = PicturePlace(size: CGSize(width: 1370, height: 1044), in: renderer.drawableSize)
let after = PicturePlace(size: CGSize(width: 1920, height: 1080), in: renderer.drawableSize)
submit(1370, 1044, in: (1408, 1056))
renderer.draw()
precondition(renderer.place(in: renderer.drawableSize) == before)
submit(1920, 1080, in: (1920, 1082))
precondition(renderer.place(in: renderer.drawableSize) == before, "the waiting picture's place was taken for the one on screen")
renderer.draw()
precondition(renderer.place(in: renderer.drawableSize) == after)
renderer.clear()
precondition(renderer.place(in: renderer.drawableSize) == nil)
print("PASS: a picture that waits doesn't move the pointer")

// Cleared while a drawing waits for a drawable that doesn't come: the picture stays gone.
renderer.nextDrawable = { _ in
    renderer.clear()
    return nil
}
submit(1370, 1044, in: (1408, 1056))
renderer.draw()
precondition(renderer.place(in: renderer.drawableSize) == nil && renderer.snapshot() == nil, "a cleared picture came back")
// Without a clearing it is kept, and drawn the next time.
renderer.nextDrawable = { _ in nil }
submit(1920, 1080, in: (1920, 1082))
renderer.draw()
precondition(renderer.place(in: renderer.drawableSize) == after && renderer.snapshot()?.width == 1920)
print("PASS: a cleared picture doesn't come back")

// Out at once, with the renderer alive. Left to be taken down at the end of this file it crashed
// now and then: its texture cache goes while the last drawing's completion handler still lets go
// of textures from it. That is the renderer's to put right, not this test's to hide: nothing here
// takes a renderer down.
exit(0)
