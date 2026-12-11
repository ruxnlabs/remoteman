import AVFoundation

let toneFormat = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 44100, channels: 1, interleaved: false)!

func tone(_ index: Int) -> AVAudioPCMBuffer {
    let buffer = AVAudioPCMBuffer(pcmFormat: toneFormat, frameCapacity: 441)!
    buffer.frameLength = 441
    for i in 0..<441 {
        buffer.floatChannelData![0][i] = Float(0.18 * sin(2 * .pi * 660 * Double(index * 441 + i) / 44100))
    }
    return buffer
}

// Four bright/dark cells in a static split field encode the frame counter, least significant bit first.
func picture(_ index: Int) -> CVPixelBuffer {
    let w = 1280, h = 720
    var pb: CVPixelBuffer?
    precondition(CVPixelBufferCreate(nil, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary, &pb) == kCVReturnSuccess)
    let image = pb!
    CVPixelBufferLockBaseAddress(image, [])
    defer { CVPixelBufferUnlockBaseAddress(image, []) }
    for y in 0..<h {
        let row = CVPixelBufferGetBaseAddressOfPlane(image, 0)! + y * CVPixelBufferGetBytesPerRowOfPlane(image, 0)
        memset(row, 45, w / 2)
        memset(row + w / 2, 205, w / 2)
        // A repeatable textured patch makes the keyframe span several QUIC datagrams.
        if (530..<594).contains(y) {
            var random = UInt32(y)
            let patch = row.assumingMemoryBound(to: UInt8.self)
            for x in 0..<192 {
                random = random &* 1664525 &+ 1013904223
                patch[x] = 16 + UInt8(random >> 25)
            }
        }
        if (320..<400).contains(y) {
            for i in 0..<4 { memset(row + 128 + i * 256, index & (1 << i) == 0 ? 35 : 225, 96) }
        }
    }
    memset(CVPixelBufferGetBaseAddressOfPlane(image, 1)!, 128, CVPixelBufferGetBytesPerRowOfPlane(image, 1) * (h / 2))
    return image
}

// Read the split field and counter back from the decoded BGRA pixels.
func frameID(_ image: CVPixelBuffer) -> Int? {
    guard CVPixelBufferGetWidth(image) == 1280, CVPixelBufferGetHeight(image) == 720,
        CVPixelBufferGetPixelFormatType(image) == kCVPixelFormatType_32BGRA else { return nil }
    CVPixelBufferLockBaseAddress(image, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(image, .readOnly) }
    let bytes = CVPixelBufferGetBaseAddress(image)!.assumingMemoryBound(to: UInt8.self)
    let stride = CVPixelBufferGetBytesPerRow(image)
    guard bytes[100 * stride + 100 * 4] < 65 && bytes[100 * stride + 1000 * 4] > 190 else { return nil }
    var number = 0
    for bit in 0..<4 {
        let value = bytes[360 * stride + (170 + 256 * bit) * 4]
        guard value < 60 || value > 195 else { return nil }
        if value > 195 { number |= 1 << bit }
    }
    return number
}
