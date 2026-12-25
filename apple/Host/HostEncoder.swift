// The Mac host's encoder: HEVC (8-bit Main or 10-bit Main10) in hardware, no reordering, no frame
// delay, no periodic keyframes, and never a queue. A frame offered while two are still being
// encoded or sent is dropped, which is how a slow network (or a slow encoder) holds the picture
// back. Each frame comes out in Annex-B, with the parameter sets in front of every keyframe.
// Adapted from espalier's ScreenEncoder.
import CoreMedia
import Foundation
import QuartzCore
import VideoToolbox

/// Viewer display Vsync-phase feedback on the host's session clock (microseconds).
struct VsyncPhase: Equatable {
    var nextVsyncHostUs: UInt64
    var periodUs: UInt32
    var marginUs: UInt32
}

final class HostEncoder {
    struct Output {
        let annexB: Data
        let keyframe: Bool
        /// The capture time, on the host time clock.
        let pts: CMTime
        let encodeMs: Double
    }

    /// RTT threshold (8 ms) separating LAN from WAN for tight VBV shaping and refinement gating.
    static let wanRttThresholdUs: UInt64 = 8_000
    /// Tighter RTT threshold (4 ms) for 8× still-frame refinement so 6–7 ms Wi-Fi links do not
    /// fire huge refinement bursts into a WAN-paced pipe.
    static let refineRttThresholdUs: UInt64 = 4_000
    /// Static still-frame refinement is disabled at or below 60 Mb/s to prevent burst spikes.
    static let wanRefineBitrateThreshold = 60_000_000

    /// For measuring only (`--encoder`): "plain" (as shipped, real-time), "nonrealtime", or "lowlatency".
    static var testMode = "plain"

    let width: Int, height: Int, tenBit: Bool, depth: Int
    private var session: VTCompressionSession?
    private let lock = NSLock()
    /// Frames inside the encoder or being sent. The hardware works on more than one at a time
    /// (a 5.7 MP frame takes 13.5 ms alone, but two overlapping come out 9 ms apart), so a
    /// second may go in while the first is still inside; a third is dropped.
    private var inFlight = 0
    var maxInFlight = 2
    private var forceKey = true
    private var currentBitrate: Int
    private var gaming: Bool
    private var rttUs: UInt64
    private var vsyncPhase: VsyncPhase?
    /// The newest frame that found the encoder busy. It is encoded as soon as a frame comes out:
    /// ScreenCaptureKit sends nothing while the screen is still, so if the last frame of a burst
    /// were simply dropped, the device would keep an old picture until something else changed.
    private var waiting: (CVPixelBuffer, CMTime)?
    /// Where `encode` is called from (the capture's queue); the waiting frame goes in from there too.
    var queue: DispatchQueue?
    /// For measuring only: off drops a busy frame for good, as before.
    static var keepsLast = true
    /// Counted for the log: frames encoded late from `waiting`, and times a dropped frame was
    /// followed by nothing for a quarter of a second (the device was left with an old picture).
    private var late = 0, stale = 0, droppedAt = 0.0
    /// Frames taken in so far: the waiting frame goes in only if none newer went in meanwhile.
    private var taken = 0
    private var sinceKey = 0
    static var wholeEvery = 2000
    func takeCounts() -> (late: Int, stale: Int) {
        lock.lock()
        defer { late = 0; stale = 0; lock.unlock() }
        return (late, stale)
    }
    /// Called on VideoToolbox's thread; the encoder takes no new frame until it returns.
    var onFrame: ((Output) -> Void)?

    /// Hard data-rate limit (`[bytesInWindow, windowSeconds]`) for `kVTCompressionPropertyKey_DataRateLimits`.
    /// On WAN (`rttUs >= 8_000`) or during Gaming Mode (`gaming == true`), tighten the VBV window
    /// so VideoToolbox never emits giant keyframe or sudden-motion spikes into ISP queues.
    static func dataRateLimits(bitrate: Int, gaming: Bool, rttUs: UInt64) -> [NSNumber] {
        let bytesPerSec = Double(max(bitrate, 500_000)) / 8.0
        let wan = rttUs >= wanRttThresholdUs
        if gaming && wan {
            let bytes = max(1, Int((bytesPerSec * 1.10 * 0.10).rounded()))
            return [NSNumber(value: bytes), NSNumber(value: 0.10)]
        }
        if gaming || wan {
            let bytes = max(1, Int((bytesPerSec * 1.15 * 0.25).rounded()))
            return [NSNumber(value: bytes), NSNumber(value: 0.25)]
        }
        let bytes = max(1, Int((bytesPerSec * 1.5).rounded()))
        return [NSNumber(value: bytes), NSNumber(value: 1.0)]
    }

    /// Static still-frame refinement is disabled during Gaming Mode, when RTT >= 4 ms
    /// (`refineRttThresholdUs`), or when the target bitrate is constrained (`<= 60 Mb/s`) so huge
    /// refinement bursts never collide with interactive frames.
    static func allowsRefinement(bitrate: Int, gaming: Bool, rttUs: UInt64) -> Bool {
        !gaming && rttUs < refineRttThresholdUs && bitrate > wanRefineBitrateThreshold
    }

    /// Whether this Mac's hardware encodes HEVC 4:4:4 (asked once: one small frame goes through
    /// the encoder and its parameter sets are read). Macs differ, so it is asked, not assumed.
    static let has444: Bool = {
        var s: VTCompressionSession?
        let spec = [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: true] as CFDictionary
        guard
            VTCompressionSessionCreate(
                allocator: nil, width: 640, height: 360, codecType: kCMVideoCodecType_HEVC, encoderSpecification: spec,
                imageBufferAttributes: nil, compressedDataAllocator: nil, outputCallback: nil, refcon: nil, compressionSessionOut: &s) == noErr,
            let s
        else { return false }
        defer { VTCompressionSessionInvalidate(s) }
        var pb: CVPixelBuffer?
        CVPixelBufferCreate(
            nil, 640, 360, kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange, [kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary] as CFDictionary, &pb)
        guard let pb else { return false }
        var chroma = 0
        let st = VTCompressionSessionEncodeFrame(s, imageBuffer: pb, presentationTimeStamp: .zero, duration: .invalid, frameProperties: nil, infoFlagsOut: nil) { status, _, sb in
            guard status == noErr, let d = sb?.formatDescription,
                let atoms = CMFormatDescriptionGetExtension(d, extensionKey: kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms) as? [String: Any],
                let hvcc = atoms["hvcC"] as? Data, hvcc.count > 16
            else { return }
            // hvcC's chroma_format_idc: 1 is 4:2:0, 3 is 4:4:4.
            chroma = Int(hvcc[hvcc.startIndex + 16] & 3)
        }
        guard st == noErr else { return false }
        // The frame's handler has run by the time this returns.
        VTCompressionSessionCompleteFrames(s, untilPresentationTimeStamp: .invalid)
        return chroma == 3
    }()

    /// `chroma444`: the frames given are 4:4:4 and are to stay so (only where `has444`).
    /// `tenBit`: false selects 8-bit HEVC Main (`NV12`), true selects 10-bit HEVC Main10 (`P010`).
    init(
        width: Int, height: Int, fps: Int, bitrate: Int, tenBit: Bool = true, hdr: Bool = false, chroma444: Bool = false,
        gaming: Bool = false, rttUs: UInt64 = 0, vsyncPhase: VsyncPhase? = nil
    ) throws {
        self.width = width
        self.height = height
        self.tenBit = tenBit
        self.depth = tenBit ? 10 : 8
        self.currentBitrate = bitrate
        self.gaming = gaming
        self.rttUs = rttUs
        self.vsyncPhase = vsyncPhase
        var s: VTCompressionSession?
        // The ordinary rate control, not the low-latency one: with reordering off it too gives
        // each frame back before the next goes in, and the hardware takes about half as long
        // over a frame (espalier measured it on an M4).
        var specKeys: [CFString: Any] = [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: true]
        if Self.testMode == "lowlatency" { specKeys[kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = true }
        let spec = specKeys as CFDictionary
        let status = VTCompressionSessionCreate(
            allocator: nil, width: Int32(width), height: Int32(height), codecType: kCMVideoCodecType_HEVC,
            encoderSpecification: spec, imageBufferAttributes: nil, compressedDataAllocator: nil,
            outputCallback: nil, refcon: nil, compressionSessionOut: &s)
        guard status == noErr, let s else { throw NSError(domain: NSOSStatusErrorDomain, code: Int(status)) }
        let limits = Self.dataRateLimits(bitrate: bitrate, gaming: gaming, rttUs: rttUs)
        let realTime = Self.testMode != "nonrealtime"
        let props: [(CFString, Any)] = [
            (kVTCompressionPropertyKey_RealTime, realTime ? kCFBooleanTrue! : kCFBooleanFalse!),
            (kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse!),
            (kVTCompressionPropertyKey_ExpectedFrameRate, fps as CFNumber),
            (kVTCompressionPropertyKey_AverageBitRate, bitrate as CFNumber),
            (kVTCompressionPropertyKey_DataRateLimits, limits as CFArray),
            // Keyframes only when the client asks.
            (kVTCompressionPropertyKey_MaxKeyFrameInterval, Int(Int32.max) as CFNumber),
            (kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, kCFBooleanTrue!),
            // What the stream says it is: BT.709 limited range (SDR) or BT.2020 PQ (HDR).
            (kVTCompressionPropertyKey_ColorPrimaries, hdr ? kCVImageBufferColorPrimaries_ITU_R_2020 : kCVImageBufferColorPrimaries_ITU_R_709_2),
            (kVTCompressionPropertyKey_TransferFunction, hdr ? kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ : kCVImageBufferTransferFunction_ITU_R_709_2),
            (kVTCompressionPropertyKey_YCbCrMatrix, hdr ? kCVImageBufferYCbCrMatrix_ITU_R_2020 : kCVImageBufferYCbCrMatrix_ITU_R_709_2),
        ] + (realTime ? [] : [(kVTCompressionPropertyKey_MaximizePowerEfficiency, kCFBooleanFalse! as Any)])
            + (hdr ? [(kVTCompressionPropertyKey_HDRMetadataInsertionMode, kVTHDRMetadataInsertionMode_Auto as Any)] : [])
            // 4:4:4 has no profile to name: left alone, the encoder takes the one the frames need
            // (range extensions). Naming Main or Main10 would make it 4:2:0.
            + (chroma444 ? [] : [(kVTCompressionPropertyKey_ProfileLevel, (tenBit ? kVTProfileLevel_HEVC_Main10_AutoLevel : kVTProfileLevel_HEVC_Main_AutoLevel) as Any)])
        for (k, v) in props {
            let st = VTSessionSetProperty(s, key: k, value: v as CFTypeRef)
            if st != noErr { hostLog("encoder: property \(k) refused (\(st))") }
        }
        VTCompressionSessionPrepareToEncodeFrames(s)
        session = s
    }

    /// Update WAN/gaming rate-control state live without forcing a keyframe.
    func setWanContext(gaming: Bool, rttUs: UInt64) {
        lock.lock()
        defer { lock.unlock() }
        let wasWan = self.rttUs >= Self.wanRttThresholdUs
        let nowWan = rttUs >= Self.wanRttThresholdUs
        let regimeChanged = self.gaming != gaming || wasWan != nowWan
        self.gaming = gaming
        self.rttUs = rttUs
        let rate = currentBitrate
        let limits = Self.dataRateLimits(bitrate: rate, gaming: gaming, rttUs: rttUs)
        let abortRefine = refining != nil && !Self.allowsRefinement(bitrate: rate, gaming: gaming, rttUs: rttUs)
        if abortRefine { refining = nil }
        let applyLimits = (regimeChanged && refining == nil) || abortRefine
        guard let s = session, applyLimits else { return }
        if abortRefine {
            VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AverageBitRate, value: rate as CFNumber)
            VTSessionSetProperty(s, key: kVTCompressionPropertyKey_Quality, value: 0.5 as CFNumber)
        }
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_DataRateLimits, value: limits as CFArray)
    }

    /// Store the latest viewer Vsync-phase feedback.
    func setVsyncPhase(_ phase: VsyncPhase?) {
        lock.lock()
        vsyncPhase = phase
        lock.unlock()
    }

    var currentVsyncPhase: VsyncPhase? {
        lock.lock()
        defer { lock.unlock() }
        return vsyncPhase
    }

    /// The picture has been still for a moment: encode it once more at a much higher bitrate, so
    /// that what the first, quick frames left soft (text above all) comes out sharp. The next
    /// ordinary frame puts the bitrate back. Disabled on WAN, in Gaming Mode, or at <= 60 Mb/s.
    private var refining: Int?
    func refine(_ pb: CVPixelBuffer, pts: CMTime, bitrate: Int) {
        _ = encodeFrame(pb, pts: pts, refining: true, refineBitrate: bitrate)
    }
    static var refineFactor = 8

    /// Another average bitrate, from the next frame on, with no keyframe.
    func setBitrate(_ bitrate: Int) {
        lock.lock()
        defer { lock.unlock() }
        currentBitrate = bitrate
        let limits = Self.dataRateLimits(bitrate: bitrate, gaming: gaming, rttUs: rttUs)
        let abortRefine = refining != nil && !Self.allowsRefinement(bitrate: bitrate, gaming: gaming, rttUs: rttUs)
        if abortRefine {
            refining = nil
        } else if refining != nil {
            refining = bitrate
        }
        guard let s = session, refining == nil else { return }
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AverageBitRate, value: bitrate as CFNumber)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_DataRateLimits, value: limits as CFArray)
        if abortRefine {
            VTSessionSetProperty(s, key: kVTCompressionPropertyKey_Quality, value: 0.5 as CFNumber)
        }
    }

    func invalidate() {
        lock.lock()
        let s = session
        session = nil
        waiting = nil
        refining = nil
        lock.unlock()
        if let s { VTCompressionSessionInvalidate(s) }
    }

    func requestKeyframe() {
        lock.lock()
        forceKey = true
        lock.unlock()
    }

    /// Encode now, or drop the frame (returns false) if the previous one isn't out and sent yet.
    @discardableResult
    func encode(_ pb: CVPixelBuffer, pts: CMTime, refining isRefine: Bool = false) -> Bool {
        encodeFrame(pb, pts: pts, refining: isRefine, refineBitrate: nil)
    }

    private func encodeFrame(_ pb: CVPixelBuffer, pts: CMTime, refining isRefine: Bool, refineBitrate: Int?) -> Bool {
        lock.lock()
        guard let session else {
            lock.unlock()
            return false
        }
        if let bitrate = refineBitrate {
            // Serialize refinement eligibility, state transition, and VTSessionSetProperty calls
            // under `lock` so concurrent `setWanContext`/`setBitrate` cannot be overwritten.
            guard Self.allowsRefinement(bitrate: bitrate, gaming: gaming, rttUs: rttUs),
                  inFlight < maxInFlight else {
                lock.unlock()
                return false
            }
            if refining == nil { refining = currentBitrate }
            let high = bitrate * Self.refineFactor
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: high as CFNumber)
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_DataRateLimits, value: [NSNumber(value: high / 4), NSNumber(value: 1.0)] as CFArray)
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_Quality, value: 1.0 as CFNumber)
        } else if !isRefine, let normal = refining {
            // An ordinary frame after a refining one: the ordinary bitrate and VBV limits again.
            refining = nil
            let limits = Self.dataRateLimits(bitrate: normal, gaming: gaming, rttUs: rttUs)
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: normal as CFNumber)
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_DataRateLimits, value: limits as CFArray)
            VTSessionSetProperty(session, key: kVTCompressionPropertyKey_Quality, value: 0.5 as CFNumber)
        }
        let now = CACurrentMediaTime()
        guard inFlight < maxInFlight else {
            if Self.keepsLast { waiting = (pb, pts) }
            if droppedAt == 0 { droppedAt = now }
            lock.unlock()
            return false
        }
        // A newer frame goes in: the one that waited is not needed.
        waiting = nil
        if droppedAt > 0 {
            if now - droppedAt > 0.25 { stale += 1 }
            droppedAt = 0
        }
        inFlight += 1
        taken += 1
        // Never as far as frame 2048 after a keyframe: there the encoder's picture count wraps,
        // and the frame at the wrap names four earlier pictures where every other names one.
        // Apple's decoder lets that pass; FFmpeg's (the Linux viewer's) has dropped three of them
        // and decodes nothing more until a keyframe. A whole frame every 2000 starts the count again.
        sinceKey += 1
        let force = forceKey || sinceKey >= Self.wholeEvery
        if force { sinceKey = 0 }
        forceKey = false
        lock.unlock()
        let started = CACurrentMediaTime()
        let props = force ? [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary : nil
        let status = VTCompressionSessionEncodeFrame(
            session, imageBuffer: pb, presentationTimeStamp: pts, duration: .invalid, frameProperties: props,
            infoFlagsOut: nil
        ) { [weak self] status, _, sb in
            guard let self else { return }
            defer {
                self.lock.lock()
                self.inFlight -= 1
                let w = self.waiting
                self.waiting = nil
                let mark = self.taken
                self.lock.unlock()
                if let w {
                    let again = { [weak self] in
                        guard let self else { return }
                        // A newer frame got in first: this one would put an older picture after it.
                        self.lock.lock()
                        let newest = self.taken == mark && self.waiting == nil
                        if newest { self.late += 1 }
                        self.lock.unlock()
                        if newest { _ = self.encode(w.0, pts: w.1) }
                    }
                    if let q = self.queue { q.async(execute: again) } else { again() }
                }
            }
            guard status == noErr, let sb else {
                // -12903: the session was replaced while this frame was in it (a change of size); not a fault.
                if status != noErr, status != kVTInvalidSessionErr { hostLog("encoder: frame failed (\(status))") }
                // The frame that was to be a keyframe is gone: ask again.
                if force { self.requestKeyframe() }
                return
            }
            self.output(sb, encodeMs: (CACurrentMediaTime() - started) * 1000)
        }
        if status != noErr {
            lock.lock()
            inFlight -= 1
            if force { forceKey = true }
            lock.unlock()
            return false
        }
        return true
    }

    private func output(_ sb: CMSampleBuffer, encodeMs: Double) {
        guard let desc = sb.formatDescription, let block = sb.dataBuffer else { return }
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]]
        let keyframe = !((attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false)
        var nalLength: Int32 = 4
        let params = HostEncoder.parameterSets(desc, nalLength: &nalLength)
        var lengthAtOffset = 0
        var length = 0
        var pointer: UnsafeMutablePointer<CChar>?
        guard
            CMBlockBufferGetDataPointer(
                block, atOffset: 0, lengthAtOffsetOut: &lengthAtOffset, totalLengthOut: &length,
                dataPointerOut: &pointer) == noErr,
            let pointer
        else { return }
        var annexB = Data(capacity: length + 256)
        if keyframe, let params { annexB.append(params) }
        let appendAnnexB = { (bytes: UnsafePointer<UInt8>) in
            var offset = 0
            let n = Int(nalLength)
            while offset + n <= length {
                var size = 0
                for i in 0..<n { size = size << 8 | Int(bytes[offset + i]) }
                offset += n
                guard size > 0, offset + size <= length else { break }
                annexB.append(contentsOf: [0, 0, 0, 1])
                annexB.append(bytes + offset, count: size)
                offset += size
            }
        }
        if lengthAtOffset == length {
            appendAnnexB(UnsafeRawPointer(pointer).assumingMemoryBound(to: UInt8.self))
        } else {
            var copy = Data(count: length)
            let copied = copy.withUnsafeMutableBytes { buf in
                guard let base = buf.baseAddress else { return kCMBlockBufferBadLengthParameterErr }
                return CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: length, destination: base)
            }
            guard copied == noErr else { return }
            copy.withUnsafeBytes { raw in
                guard let base = raw.baseAddress else { return }
                appendAnnexB(base.assumingMemoryBound(to: UInt8.self))
            }
        }
        onFrame?(Output(annexB: annexB, keyframe: keyframe, pts: sb.presentationTimeStamp, encodeMs: encodeMs))
    }

    /// VPS, SPS and PPS, each with a start code.
    static func parameterSets(_ desc: CMFormatDescription, nalLength: inout Int32) -> Data? {
        var count = 0
        guard
            CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                desc, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil,
                parameterSetCountOut: &count, nalUnitHeaderLengthOut: &nalLength) == noErr
        else { return nil }
        var out = Data()
        for i in 0..<count {
            var p: UnsafePointer<UInt8>?
            var size = 0
            guard
                CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                    desc, parameterSetIndex: i, parameterSetPointerOut: &p, parameterSetSizeOut: &size,
                    parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil) == noErr, let p
            else { return nil }
            out.append(contentsOf: [0, 0, 0, 1])
            out.append(p, count: size)
        }
        return out
    }
}
