// swiftc -O -parse-as-library tools/display-patch.swift -o ../display-patch; display-patch X Y W H seconds > frames.csv
// X/Y are display-relative points on the main screen. Save only color fractions in this patch.
import AppKit
import CoreMedia
import CoreVideo
import ImageIO
import ScreenCaptureKit

// Windows ClearType reference, in native pixels. The first stripe registers the crop.
struct TextPatch {
    static let width = 380, height = 122
    static let header = "marker_mae,black_mae,red_mae,blue_mae,cyan_mae"
    let reference: [UInt8]
    let masks: [[Int]]

    static func image(_ path: String) throws -> [UInt8] {
        guard let source = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
              let image = CGImageSourceCreateImageAtIndex(source, 0, nil),
              image.width == width, image.height == height else {
            throw NSError(domain: "TextPatch", code: 1, userInfo: [NSLocalizedDescriptionKey: "Expected a 380 × 122 reference or registered crop at \(path)"])
        }
        var pixels = [UInt8](repeating: 0, count: width * height * 4)
        try pixels.withUnsafeMutableBytes { bytes in
            let format = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
            guard let context = CGContext(data: bytes.baseAddress, width: width, height: height,
                bitsPerComponent: 8, bytesPerRow: width * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                bitmapInfo: format) else { throw NSError(domain: "TextPatch", code: 2) }
            context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        }
        return pixels
    }

    init(_ path: String) throws {
        let pixels = try Self.image(path)
        reference = pixels
        let marker = (3..<9).flatMap { y in (8..<136).map { x in y * Self.width + x } }
        var groups = [marker]
        for rows in [12..<52, 52..<75, 75..<97, 98..<122] {
            var group = [Int]()
            for y in rows {
                let background = (y * Self.width + Self.width - 1) * 4
                for x in 0..<Self.width {
                    let index = y * Self.width + x
                    if (0..<3).contains(where: { abs(Int(pixels[index * 4 + $0]) - Int(pixels[background + $0])) > 45 }) {
                        group.append(index)
                    }
                }
            }
            groups.append(group)
        }
        guard groups.dropFirst().map(\.count) == [1909, 867, 863, 574] else {
            throw NSError(domain: "TextPatch", code: 3, userInfo: [NSLocalizedDescriptionKey: "Unexpected reference glyph mask"])
        }
        masks = groups
    }

    func scores(_ base: UnsafePointer<UInt8>, stride: Int) -> String {
        masks.map { group in
            var sum = 0
            for index in group {
                let offset = index / Self.width * stride + index % Self.width * 4
                for c in 0..<3 { sum += abs(Int(base[offset + c]) - Int(reference[4 * index + c])) }
            }
            return String(format: "%.3f", locale: Locale(identifier: "en_US_POSIX"), Double(sum) / Double(3 * group.count))
        }.joined(separator: ",")
    }
}

final class Samples: NSObject, SCStreamOutput {
    let text: TextPatch?
    init(text: TextPatch?) { self.text = text }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .screen,
              let info = (CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]])?.first,
              let ticks = info[.displayTime] as? UInt64, ticks > 0,
              let state = info[.status] as? Int, state == SCFrameStatus.complete.rawValue,
              let image = sample.imageBuffer,
              CVPixelBufferLockBaseAddress(image, .readOnly) == kCVReturnSuccess else { return }
        defer { CVPixelBufferUnlockBaseAddress(image, .readOnly) }
        guard let base = CVPixelBufferGetBaseAddress(image) else { return }
        let w = CVPixelBufferGetWidth(image), h = CVPixelBufferGetHeight(image)
        let stride = CVPixelBufferGetBytesPerRow(image)
        let hostTime = CMClockMakeHostTimeFromSystemUnits(ticks)
        let stamp = CMTimeConvertScale(hostTime, timescale: 1_000_000_000, method: .roundHalfAwayFromZero).value
        if let text {
            guard w == TextPatch.width, h == TextPatch.height else { return }
            print("\(stamp),\(text.scores(base.assumingMemoryBound(to: UInt8.self), stride: stride))")
            fflush(stdout)
            return
        }
        var blue = 0, white = 0
        for y in 0..<h {
            let row = base.advanced(by: y * stride).assumingMemoryBound(to: UInt8.self)
            for x in 0..<w {
                let b = Int(row[4*x]), g = Int(row[4*x+1]), r = Int(row[4*x+2])
                if b-r > 60 && b > 110 { blue += 1 }
                if min(b,g,r) > 210 { white += 1 }
            }
        }
        print("\(stamp),\(blue),\(white),\(w*h)")
        fflush(stdout)
    }
}
@main struct Capture {
    static func main() async throws {
        var args = Array(CommandLine.arguments.dropFirst())
        var text: TextPatch?
        if args.first == "--score", args.count == 3 {
            let text = try TextPatch(args[1])
            let pixels = try TextPatch.image(args[2])
            print(TextPatch.header)
            print(pixels.withUnsafeBufferPointer { text.scores($0.baseAddress!, stride: TextPatch.width * 4) })
            return
        }
        if args.first == "--text", args.count == 7 {
            text = try TextPatch(args[1])
            args.removeFirst(2)
        }
        let v = args.compactMap(Int.init)
        guard args.count == 5, v.count == 5, v[2] > 0, v[3] > 0, v[4] > 0, UInt64(v[4]) <= UInt64.max / 1_000_000_000 else { exit(64) }
        let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
        guard let d = content.displays.first(where: { $0.displayID == CGMainDisplayID() }) else { exit(2) }
        let cfg = SCStreamConfiguration()
        cfg.sourceRect = CGRect(x:v[0], y:v[1], width:v[2], height:v[3])
        cfg.width = v[2]; cfg.height = v[3]; cfg.pixelFormat = kCVPixelFormatType_32BGRA
        if text != nil {
            cfg.width = TextPatch.width
            cfg.height = TextPatch.height
            cfg.colorSpaceName = CGColorSpace.sRGB
        }
        cfg.showsCursor = false; cfg.minimumFrameInterval = CMTime(value:1, timescale:240); cfg.queueDepth = 5
        let stream = SCStream(filter: SCContentFilter(display:d, excludingWindows:[]), configuration:cfg, delegate:nil)
        let samples = Samples(text: text)
        try stream.addStreamOutput(samples, type:.screen, sampleHandlerQueue:DispatchQueue(label:"patch"))
        print("display_ns," + (text == nil ? "blue_pixels,white_pixels,total_pixels" : TextPatch.header))
        try await stream.startCapture()
        try await Task.sleep(nanoseconds: UInt64(v[4]) * 1_000_000_000)
        try await stream.stopCapture()
        withExtendedLifetime(samples) {}
    }
}
