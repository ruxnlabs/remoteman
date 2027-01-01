// Hardware decode of the frames the core hands over: HEVC access units in Annex-B, or AV1
// temporal units. Output is GPU-backed 10-bit biplanar pixel buffers for Metal.
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

enum Codec: UInt8 {
    case hevc = 0
    case av1 = 1
}

struct StreamInfo: Equatable {
    var codec: Codec
    var chroma: Int  // 420 or 444
    var depth: Int
    var width: Int
    var height: Int
    var refresh: Int
    var hdr: Bool

    var label: String {
        "\(codec == .av1 ? "AV1" : "HEVC") \(chroma == 444 ? "4:4:4" : "4:2:0") \(depth)-bit \(width)×\(height) @\(refresh)"
    }

    /// What of this stream's decoded picture is picture. HEVC says it itself (its conformance
    /// window), and the decoder has already cut it out.
    func visible(in image: CVImageBuffer) -> VisiblePicture {
        let w = CVPixelBufferGetWidth(image), h = CVPixelBufferGetHeight(image)
        guard codec == .av1 else { return VisiblePicture(width: w, height: h) }
        return VisiblePicture(decodedWidth: w, decodedHeight: h, agreedWidth: width, agreedHeight: height)
    }
}

/// Host intervals use a single monotonic clock. The RTT is the sample used
/// to align that clock with the viewer, independent of the latest ping.
struct HostFrameTiming {
    struct Stages {
        let beforeEncodeMs: Double
        let encodeMs: Double
        let afterEncodeMs: Double
        let captureToSendMs: Double

        init?(captureUs: UInt64, encodeStartUs: UInt64, encodeEndUs: UInt64, sendUs: UInt64) {
            guard captureUs <= encodeStartUs, encodeStartUs <= encodeEndUs, encodeEndUs <= sendUs else { return nil }
            beforeEncodeMs = Double(encodeStartUs - captureUs) / 1000
            encodeMs = Double(encodeEndUs - encodeStartUs) / 1000
            afterEncodeMs = Double(sendUs - encodeEndUs) / 1000
            captureToSendMs = Double(sendUs - captureUs) / 1000
        }
    }

    var stages: Stages?
    var syncRTTUs: UInt64 = 0
}

struct DecodedFrame {
    let pixelBuffer: CVPixelBuffer
    /// What of it is picture. Worked out from the stream it came in, not from the latest one:
    /// a picture from before a change of size can still arrive after it.
    let visible: VisiblePicture
    let number: UInt32
    let captureUs: UInt64
    /// From handing the frame to VideoToolbox to getting the picture back.
    var decodeSeconds: Double { Double(decodedNs - decodeStartNs) / 1e9 }
    let decodeStartNs: UInt64
    let decodedNs: UInt64
    /// The frame's age when the core handed it over (-1 if unknown), and when that was (uptime ns).
    let ageUs: Int64
    let receivedNs: UInt64
    let hostTiming: HostFrameTiming
}

final class VideoDecoder {
    let info: StreamInfo
    private let onFrame: (DecodedFrame) -> Void
    private let onError: (String) -> Void
    private var session: VTDecompressionSession?
    private var format: CMFormatDescription?
    private var formatKey: [UInt8] = []
    private var nalRanges: [Range<Int>] = []
    private var payloadRanges: [Range<Int>] = []
    private var obus: [AV1OBU] = []
    private var parameterSets: [[UInt8]] = []
    private var nextFormatKey: [UInt8] = []
    private let decodeQueue = DispatchQueue(label: "remoteman.video-decode", qos: .userInteractive)
    private let decodeQueueKey = DispatchSpecificKey<Void>()
    private let stateLock = NSLock()
    private var invalidated = false
    private(set) var usingHardware = false

    /// `onFrame` and `onError` are called on VideoToolbox's threads.
    init(info: StreamInfo, onFrame: @escaping (DecodedFrame) -> Void, onError: @escaping (String) -> Void) {
        self.info = info
        self.onFrame = onFrame
        self.onError = onError
        decodeQueue.setSpecific(key: decodeQueueKey, value: ())
        #if os(macOS)
            if info.codec == .av1 { VTRegisterSupplementalVideoDecoderIfAvailable(kCMVideoCodecType_AV1) }
        #endif
    }

    deinit { invalidate() }

    private func runOnDecodeQueueSync(_ body: () -> Void) {
        if DispatchQueue.getSpecific(key: decodeQueueKey) != nil {
            body()
        } else {
            decodeQueue.sync(execute: body)
        }
    }

    func invalidate() {
        stateLock.withLock { invalidated = true }
        runOnDecodeQueueSync {
            if let s = session {
                VTDecompressionSessionWaitForAsynchronousFrames(s)
                VTDecompressionSessionInvalidate(s)
            }
            session = nil
            format = nil
            formatKey = []
        }
    }

    func finish() {
        runOnDecodeQueueSync {
            if let s = session { VTDecompressionSessionWaitForAsynchronousFrames(s) }
        }
    }

    /// Queue one frame for ordered decoding on the decoder's dedicated real-time queue so
    /// `VTDecompressionSessionDecodeFrame` XPC waits never block the caller's network thread.
    func enqueue(_ data: UnsafeRawBufferPointer, key: Bool, number: UInt32, captureUs: UInt64, ageUs: Int64 = -1,
                 receivedNs: UInt64 = DispatchTime.now().uptimeNanoseconds, hostTiming: HostFrameTiming = .init()) {
        guard !stateLock.withLock({ invalidated }) else { return }
        let copy = Data(data)
        decodeQueue.async { [weak self] in
            guard let self, !self.stateLock.withLock({ self.invalidated }) else { return }
            do {
                try copy.withUnsafeBytes { raw in
                    try self.decode(raw, key: key, number: number, captureUs: captureUs, ageUs: ageUs,
                                    receivedNs: receivedNs, hostTiming: hostTiming)
                }
            } catch {
                self.onError("\(error)")
            }
        }
    }

    /// Decode one frame. Call from one thread at a time, in stream order.
    func decode(_ data: UnsafeRawBufferPointer, key: Bool, number: UInt32, captureUs: UInt64, ageUs: Int64 = -1,
                receivedNs: UInt64 = DispatchTime.now().uptimeNanoseconds, hostTiming: HostFrameTiming = .init()) throws {
        let bytes = data.bindMemory(to: UInt8.self)
        payloadRanges.removeAll(keepingCapacity: true)
        var totalPayloadBytes = 0

        switch info.codec {
        case .hevc:
            scanAnnexBNALRanges(bytes, into: &nalRanges)
            parameterSets.removeAll(keepingCapacity: true)
            for r in nalRanges where !r.isEmpty {
                let type = (bytes[r.lowerBound] >> 1) & 0x3f
                switch type {
                case 32, 33, 34:
                    parameterSets.append(Array(UnsafeBufferPointer(rebasing: bytes[r])))
                case 35:
                    continue  // access unit delimiter
                default:
                    payloadRanges.append(r)
                    totalPayloadBytes += 4 + r.count
                }
            }
            if !parameterSets.isEmpty {
                nextFormatKey.removeAll(keepingCapacity: true)
                for p in parameterSets {
                    nextFormatKey.append(contentsOf: p)
                    nextFormatKey.append(0xff)
                }
                if nextFormatKey != formatKey {
                    try makeSession(hevcFormatDescription(parameterSets: parameterSets))
                    formatKey = nextFormatKey
                }
            }
        case .av1:
            try scanAV1OBUs(bytes, into: &obus)
            for o in obus {
                switch o.type {
                // Temporal delimiter, tile list, padding: not in a sample. Metadata (HDR mastering
                // display and light levels) neither: the iPad's decoder gives no picture for a sample
                // that carries it (2026-11-20), and the light levels also come as stream_light.
                case 2, 5, 8, 15: continue
                case 1:
                    let slice = UnsafeBufferPointer(rebasing: bytes[o.whole])
                    if slice.count != formatKey.count || !slice.elementsEqual(formatKey) {
                        let whole = Array(slice)
                        let p = (o.payload.lowerBound - o.whole.lowerBound)..<(o.payload.upperBound - o.whole.lowerBound)
                        try makeSession(av1FormatDescription(sequenceHeaderOBU: whole, payload: p))
                        formatKey = whole
                    }
                    payloadRanges.append(o.whole)
                    totalPayloadBytes += o.whole.count
                default:
                    payloadRanges.append(o.whole)
                    totalPayloadBytes += o.whole.count
                }
            }
        }
        guard let session, let format else {
            throw BitstreamError("frame \(number) arrived before any keyframe with parameters")
        }
        guard totalPayloadBytes > 0 else { return }

        // Write filtered / length-prefixed frame bytes directly into the CMBlockBuffer memory
        // block in one pass, avoiding an intermediate per-frame Swift [UInt8] allocation + copy.
        var block: CMBlockBuffer?
        var st = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: totalPayloadBytes,
            blockAllocator: kCFAllocatorDefault, customBlockSource: nil, offsetToData: 0,
            dataLength: totalPayloadBytes, flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &block)
        guard st == 0, let block else { throw BitstreamError("CMBlockBufferCreate: \(st)") }

        var lengthAtOffset = 0
        var totalLength = 0
        var rawDst: UnsafeMutablePointer<CChar>?
        st = CMBlockBufferGetDataPointer(
            block, atOffset: 0, lengthAtOffsetOut: &lengthAtOffset,
            totalLengthOut: &totalLength, dataPointerOut: &rawDst)
        guard st == 0, let rawDst, lengthAtOffset >= totalPayloadBytes, totalLength >= totalPayloadBytes else {
            throw BitstreamError("CMBlockBufferGetDataPointer: \(st)")
        }
        let dst = UnsafeMutableRawPointer(rawDst).assumingMemoryBound(to: UInt8.self)
        let written: Int
        switch info.codec {
        case .hevc:
            written = writeHEVCLengthPrefixed(from: bytes, ranges: payloadRanges, into: dst)
        case .av1:
            written = writeAV1OBUs(from: bytes, ranges: payloadRanges, into: dst)
        }
        guard written == totalPayloadBytes else {
            throw BitstreamError("payload write mismatch: \(written) != \(totalPayloadBytes)")
        }

        var timing = CMSampleTimingInfo(
            duration: .invalid, presentationTimeStamp: CMTime(value: CMTimeValue(captureUs), timescale: 1_000_000),
            decodeTimeStamp: .invalid)
        var size = totalPayloadBytes
        var sample: CMSampleBuffer?
        st = CMSampleBufferCreateReady(
            allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1,
            sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleSizeEntryCount: 1,
            sampleSizeArray: &size, sampleBufferOut: &sample)
        guard st == 0, let sample else { throw BitstreamError("CMSampleBufferCreateReady: \(st)") }

        let started = DispatchTime.now().uptimeNanoseconds
        let info = self.info
        let onFrame = self.onFrame
        let onError = self.onError
        st = VTDecompressionSessionDecodeFrame(
            session, sampleBuffer: sample,
            flags: [._EnableAsynchronousDecompression, ._1xRealTimePlayback],
            infoFlagsOut: nil
        ) { status, _, image, _, _ in
            guard status == 0, let image else {
                onError("decode of frame \(number) failed: \(status)")
                return
            }
            let decoded = DispatchTime.now().uptimeNanoseconds
            #if MAC_GPUI_REPLAY
                ReplayTrace.shared.add("decoded", number, decoded, receivedNs)
            #endif
            onFrame(
                DecodedFrame(
                    pixelBuffer: image, visible: info.visible(in: image), number: number, captureUs: captureUs, decodeStartNs: started,
                    decodedNs: decoded, ageUs: ageUs, receivedNs: receivedNs, hostTiming: hostTiming))
        }
        guard st == 0 else { throw BitstreamError("VTDecompressionSessionDecodeFrame(\(number)): \(st)") }
    }

    private func makeSession(_ fmt: CMFormatDescription) throws {
        if let s = session {
            if VTDecompressionSessionCanAcceptFormatDescription(s, formatDescription: fmt) {
                format = fmt
                return
            }
            VTDecompressionSessionWaitForAsynchronousFrames(s)
            VTDecompressionSessionInvalidate(s)
            session = nil
        }
        #if targetEnvironment(simulator)
            let spec: [CFString: Any] = [:]
        #else
            let spec: [CFString: Any] = [
                kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: true
            ]
        #endif
        let pixelFormat: OSType
        if info.chroma == 444 {
            pixelFormat = kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange
        } else if info.depth <= 8 && !info.hdr {
            // Match an 8-bit SDR stream natively: asking VideoToolbox for 10-bit output on an
            // 8-bit stream forces an extra pixel-format conversion pass (~1.0-1.5 ms on Apple silicon).
            pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        } else {
            pixelFormat = kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
        }
        let attrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: pixelFormat,
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary,
        ]
        var s: VTDecompressionSession?
        let st = VTDecompressionSessionCreate(
            allocator: nil, formatDescription: fmt, decoderSpecification: spec as CFDictionary,
            imageBufferAttributes: attrs as CFDictionary, outputCallback: nil, decompressionSessionOut: &s)
        guard st == 0, let s else {
            throw BitstreamError("no hardware decoder for \(info.label): VTDecompressionSessionCreate \(st)")
        }
        // Keep Apple silicon's media engine at real-time priority. Do NOT also set
        // kVTDecompressionPropertyKey_MaximizePowerEfficiency: VTDecompressionProperties.h
        // explicitly documents setting both keys as unsupported (undefined behavior).
        VTSessionSetProperty(s, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        var v: CFTypeRef?
        let pst = withUnsafeMutablePointer(to: &v) {
            VTSessionCopyProperty(
                s, key: kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder, allocator: nil,
                valueOut: $0)
        }
        usingHardware = pst == 0 && ((v as? Bool) ?? false)
        session = s
        format = fmt
    }
}
