// swiftc -O -parse-as-library tools/display-patch.swift -o ../display-patch; display-patch X Y W H seconds > frames.csv
// X/Y are display-relative points on the main screen. Save only color fractions in this patch.
import AppKit
import CoreMedia
import CoreVideo
import ScreenCaptureKit

final class Samples: NSObject, SCStreamOutput {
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
        var blue = 0, white = 0
        for y in 0..<h {
            let row = base.advanced(by: y * stride).assumingMemoryBound(to: UInt8.self)
            for x in 0..<w {
                let b = Int(row[4*x]), g = Int(row[4*x+1]), r = Int(row[4*x+2])
                if b-r > 60 && b > 110 { blue += 1 }
                if min(b,g,r) > 210 { white += 1 }
            }
        }
        let hostTime = CMClockMakeHostTimeFromSystemUnits(ticks)
        let stamp = CMTimeConvertScale(hostTime, timescale: 1_000_000_000, method: .roundHalfAwayFromZero).value
        print("\(stamp),\(blue),\(white),\(w*h)")
        fflush(stdout)
    }
}
@main struct Capture {
    static func main() async throws {
        let v = CommandLine.arguments.dropFirst().compactMap(Int.init)
        guard v.count == 5, v[2] > 0, v[3] > 0, v[4] > 0 else { exit(64) }
        let content = try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: true)
        guard let d = content.displays.first(where: { $0.displayID == CGMainDisplayID() }) else { exit(2) }
        let cfg = SCStreamConfiguration()
        cfg.sourceRect = CGRect(x:v[0], y:v[1], width:v[2], height:v[3])
        cfg.width = v[2]; cfg.height = v[3]; cfg.pixelFormat = kCVPixelFormatType_32BGRA
        cfg.showsCursor = false; cfg.minimumFrameInterval = CMTime(value:1, timescale:240); cfg.queueDepth = 5
        let stream = SCStream(filter: SCContentFilter(display:d, excludingWindows:[]), configuration:cfg, delegate:nil)
        let samples = Samples()
        try stream.addStreamOutput(samples, type:.screen, sampleHandlerQueue:DispatchQueue(label:"patch"))
        print("display_ns,blue_pixels,white_pixels,total_pixels")
        try await stream.startCapture()
        try await Task.sleep(nanoseconds: UInt64(v[4]) * 1_000_000_000)
        try await stream.stopCapture()
        withExtendedLifetime(samples) {}
    }
}
