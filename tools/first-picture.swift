// Measures connection setup, HEVC decode and first high-contrast decoder output on macOS.
import CoreVideo
import Foundation
import RemotemanCore

private final class Probe {
    var start = DispatchTime.now()
    var decoder: VideoDecoder? // Only used by the serialized stream/frame callbacks.
    let finished = DispatchSemaphore(value: 0)
    let closed = DispatchSemaphore(value: 0)
    private let lock = NSLock()
    private var marks: [String: (UInt64, String)] = [:]

    func mark(_ name: String, at stamp: DispatchTime = .now(), _ detail: String = "") {
        lock.withLock {
            let time = stamp.uptimeNanoseconds
            if let previous = marks[name], previous.0 <= time { return }
            marks[name] = (time, detail)
        }
    }

    func report() -> Bool {
        lock.withLock {
            print("connect_start_ns=\(start.uptimeNanoseconds)")
            for (name, value) in marks.sorted(by: { $0.value.0 < $1.value.0 }) {
                let ms = Double(value.0 - start.uptimeNanoseconds) / 1e6
                print(String(format: "%@ %.3f ms %@", name, ms, value.1))
            }
            return marks["decoded_contrast"] != nil
        }
    }

    func decoded(_ frame: DecodedFrame) {
        let stamp = DispatchTime.now()
        let detail = String(format: "frame=%u capture_us=%llu vt_ms=%.3f",
                            frame.number, frame.captureUs, frame.decodeSeconds * 1e3)
        mark("decoded", at: stamp, detail)
        let image = frame.pixelBuffer
        let format = CVPixelBufferGetPixelFormatType(image)
        guard format == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange ||
              format == kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange,
              CVPixelBufferLockBaseAddress(image, .readOnly) == kCVReturnSuccess else {
            mark("luma_unavailable", at: stamp, detail)
            return
        }
        defer { CVPixelBufferUnlockBaseAddress(image, .readOnly) }
        guard let plane = CVPixelBufferGetBaseAddressOfPlane(image, 0) else { return }
        let width = CVPixelBufferGetWidthOfPlane(image, 0)
        let height = CVPixelBufferGetHeightOfPlane(image, 0)
        let stride = CVPixelBufferGetBytesPerRowOfPlane(image, 0)
        var samples = [UInt16]()
        samples.reserveCapacity(80 * 45)
        for y in 0..<45 {
            let row = plane.advanced(by: ((2 * y + 1) * height / 90) * stride).assumingMemoryBound(to: UInt16.self)
            for x in 0..<80 { samples.append(row[(2 * x + 1) * width / 160] >> 6) }
        }
        samples.sort()
        // 10-bit luma codes. Ignore isolated highlights (e.g. a pointer) or noise.
        let range = Int(samples[(samples.count * 99 - 1) / 100]) - Int(samples[samples.count / 100])
        if range >= 64 {
            // VideoToolbox callbacks can finish out of order. Both timestamps must refer to the
            // same output frame, including when an earlier callback wins the race to report.
            lock.withLock {
                if let previous = marks["decoded_contrast"], previous.0 <= stamp.uptimeNanoseconds { return }
                marks["contrast_decode_input"] = (frame.receivedNs, "frame=\(frame.number)")
                marks["decoded_contrast"] = (stamp.uptimeNanoseconds, "\(detail) p99_minus_p01=\(range)")
            }
            finished.signal()
        }
    }
}

@main private struct FirstPicture {
    // The core can call on_closed shortly after rm_client_close returns.
    private static let probe = Probe()

    static func main() {
        let args = CommandLine.arguments
        guard args.count == 7, ["only", "mirror"].contains(args[3]),
              let width = UInt32(args[4]), let height = UInt32(args[5]), let hz = UInt32(args[6]),
              width > 0, height > 0, hz > 0 else {
            fputs("usage: first-picture HOST:PORT PAIRED_STATE only|mirror WIDTH HEIGHT HZ\n", stderr)
            exit(64)
        }
        var cb = rm_callbacks()
        cb.ctx = Unmanaged.passUnretained(probe).toOpaque()
        cb.on_stage = { ctx, stage in
            let names = ["lookup", "handshake_start", "quic_ready", "host_hello_received"]
            if Int(stage) < names.count {
                Unmanaged<Probe>.fromOpaque(ctx!).takeUnretainedValue().mark(names[Int(stage)])
            }
        }
        cb.on_stream = { ctx, epoch, codec, chroma, depth, width, height, refresh, hdr in
            let p = Unmanaged<Probe>.fromOpaque(ctx!).takeUnretainedValue()
            p.mark("stream", at: .now(), "epoch=\(epoch) \(width)x\(height)@\(refresh)")
            guard let format = Codec(rawValue: codec) else { return }
            p.decoder?.finish()
            let info = StreamInfo(codec: format, chroma: Int(chroma), depth: Int(depth), width: Int(width),
                                  height: Int(height), refresh: Int(refresh), hdr: hdr != 0)
            p.decoder = VideoDecoder(info: info, onFrame: { [weak p] frame in p?.decoded(frame) },
                                     onError: { [weak p] why in p?.mark("decoder_error", at: .now(), why) })
        }
        cb.on_frame = { ctx, bytes, count, flags, number, capture, age in
            guard count > 0, let bytes else { return }
            let p = Unmanaged<Probe>.fromOpaque(ctx!).takeUnretainedValue()
            p.mark("received", at: .now(), "frame=\(number) key=\(flags & 1) capture_us=\(capture) age_us=\(age)")
            do {
                try p.decoder?.decode(UnsafeRawBufferPointer(start: bytes, count: count), key: flags & 1 != 0,
                                      number: number, captureUs: capture, ageUs: age)
            } catch { p.mark("decoder_error", at: .now(), String(describing: error)) }
        }
        cb.on_cursor_shape = { _, _, _, _, _, _ in } // Negotiate a separate cursor, as the viewer does.
        cb.on_closed = { ctx, _ in
            let p = Unmanaged<Probe>.fromOpaque(ctx!).takeUnretainedValue()
            p.decoder?.finish()
            p.finished.signal()
            p.closed.signal()
        }
        var error = [CChar](repeating: 0, count: 512)
        probe.start = .now()
        guard let client = rm_client_connect(args[1], args[2], "first-picture probe", 0, width, height, 1, hz,
                                             "hevc444,hevc", "placement=\(args[3]);way-in=attach", cb, &error, error.count) else {
            _ = probe.report()
            fputs("connect: \(String(cString: error))\n", stderr)
            exit(1)
        }
        _ = probe.finished.wait(timeout: .now() + .seconds(8))
        rm_client_close(client)
        if probe.closed.wait(timeout: .now() + .seconds(2)) == .timedOut {
            fputs("client close callback not observed\n", stderr)
        }
        if !probe.report() {
            print("decoded_contrast unobserved")
            exit(2)
        }
    }
}
