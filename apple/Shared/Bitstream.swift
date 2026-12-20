// Just enough HEVC and AV1 bitstream reading to set VideoToolbox up: finding parameter sets in
// Annex-B, turning NAL units into the length-prefixed form, and reading an AV1 sequence header
// to build the av1C record.
import CoreMedia
import Foundation

struct BitstreamError: Error, CustomStringConvertible {
    let description: String
    init(_ s: String) { description = s }
}

private enum BitstreamDiagnostics {
    private static let lock = NSLock()
    private static var loggedAV1DisplayDelay = false
    private static var loggedHEVCReorder = false

    static func logAV1DisplayDelayOnce(delayMinus1: Int?) {
        let shouldLog: Bool = lock.withLock {
            guard !loggedAV1DisplayDelay else { return false }
            loggedAV1DisplayDelay = true
            return true
        }
        guard shouldLog else { return }
        if let delayMinus1 {
            NSLog("remoteman: AV1 sequence header sets initial_display_delay_present_flag (delay=%d frames)", delayMinus1 + 1)
        } else {
            NSLog("remoteman: AV1 sequence header sets initial_display_delay_present_flag")
        }
    }

    static func logHEVCReorderOnce(maxReorderPics: Int) {
        let shouldLog: Bool = lock.withLock {
            guard !loggedHEVCReorder else { return false }
            loggedHEVCReorder = true
            return true
        }
        guard shouldLog else { return }
        NSLog("remoteman: HEVC SPS reports sps_max_num_reorder_pics=%d (may add decode buffering latency)", maxReorderPics)
    }
}

// MARK: HEVC

/// Populates `out` with the byte ranges of NAL units in an Annex-B buffer (start codes and
/// trailing zeros left out), reusing `out`'s existing storage.
func scanAnnexBNALRanges(_ d: UnsafeBufferPointer<UInt8>, into out: inout [Range<Int>]) {
    out.removeAll(keepingCapacity: true)
    let n = d.count
    var i = 0
    var start = -1
    while i + 2 < n {
        if d[i + 2] > 1 {
            i += 3  // no start code can end here or at the next two bytes
        } else if d[i] == 0, d[i + 1] == 0, d[i + 2] == 1 {
            if start >= 0 {
                var end = i
                while end > start, d[end - 1] == 0 { end -= 1 }
                if end > start { out.append(start..<end) }
            }
            start = i + 3
            i += 3
        } else {
            i += 1
        }
    }
    if start >= 0 {
        var end = n
        while end > start, d[end - 1] == 0 { end -= 1 }
        if end > start { out.append(start..<end) }
    }
}

/// The byte ranges of the NAL units in an Annex-B buffer (start codes and trailing zeros left out).
func annexBNALRanges(_ d: UnsafeBufferPointer<UInt8>) -> [Range<Int>] {
    var out: [Range<Int>] = []
    scanAnnexBNALRanges(d, into: &out)
    return out
}

/// Writes `ranges` from `src` as 4-byte big-endian length-prefixed NAL units directly into `dst`.
/// Caller must ensure `dst` has space for `ranges.reduce(0) { $0 + 4 + $1.count }` bytes.
@discardableResult
func writeHEVCLengthPrefixed(
    from src: UnsafeBufferPointer<UInt8>,
    ranges: [Range<Int>],
    into dst: UnsafeMutablePointer<UInt8>
) -> Int {
    guard let base = src.baseAddress else { return 0 }
    var offset = 0
    for r in ranges where !r.isEmpty {
        let count = r.count
        let len = UInt32(count)
        dst[offset] = UInt8(len >> 24)
        dst[offset + 1] = UInt8((len >> 16) & 0xff)
        dst[offset + 2] = UInt8((len >> 8) & 0xff)
        dst[offset + 3] = UInt8(len & 0xff)
        offset += 4
        memcpy(dst + offset, base + r.lowerBound, count)
        offset += count
    }
    return offset
}

struct HEVCAccessUnit {
    /// VPS, SPS and PPS found in the access unit, in order (empty on frames that carry none).
    var parameterSets: [[UInt8]] = []
    /// The remaining NAL units, each behind a 4-byte big-endian length.
    var lengthPrefixed: [UInt8] = []
}

func parseHEVCAccessUnit(_ d: UnsafeBufferPointer<UInt8>) -> HEVCAccessUnit {
    var au = HEVCAccessUnit()
    au.lengthPrefixed.reserveCapacity(d.count + 16)
    for r in annexBNALRanges(d) where !r.isEmpty {
        let type = (d[r.lowerBound] >> 1) & 0x3f
        switch type {
        case 32, 33, 34:
            au.parameterSets.append(Array(UnsafeBufferPointer(rebasing: d[r])))
        case 35:
            continue  // access unit delimiter
        default:
            let len = UInt32(r.count)
            au.lengthPrefixed.append(UInt8(len >> 24))
            au.lengthPrefixed.append(UInt8((len >> 16) & 0xff))
            au.lengthPrefixed.append(UInt8((len >> 8) & 0xff))
            au.lengthPrefixed.append(UInt8(len & 0xff))
            au.lengthPrefixed.append(contentsOf: UnsafeBufferPointer(rebasing: d[r]))
        }
    }
    return au
}

/// Lightweight defensive inspection of an HEVC SPS NAL (type 33) for `sps_max_num_reorder_pics`.
/// Returns nil if the SPS cannot be parsed; never fails or alters decoding.
func parseHEVCSPSMaxReorderPics(_ nal: [UInt8]) -> Int? {
    guard nal.count > 2, ((nal[0] >> 1) & 0x3f) == 33 else { return nil }
    // Unescape Annex-B emulation prevention bytes (0x00 0x00 0x03 -> 0x00 0x00).
    var rbsp: [UInt8] = []
    rbsp.reserveCapacity(nal.count - 2)
    var i = 2
    while i < nal.count {
        if i + 2 < nal.count, nal[i] == 0, nal[i + 1] == 0, nal[i + 2] == 3 {
            rbsp.append(0)
            rbsp.append(0)
            i += 3
        } else {
            rbsp.append(nal[i])
            i += 1
        }
    }
    return rbsp.withUnsafeBufferPointer { buf -> Int? in
        var r = BitReader(buf)
        do {
            _ = try r.f(4)  // sps_video_parameter_set_id
            let maxSubLayersMinus1 = try r.f(3)
            _ = try r.f(1)  // sps_temporal_id_nesting_flag
            // profile_tier_level(1, maxSubLayersMinus1): 12-byte general part.
            try r.skip(96)
            var subProfile = [Bool](repeating: false, count: maxSubLayersMinus1)
            var subLevel = [Bool](repeating: false, count: maxSubLayersMinus1)
            for layer in 0..<maxSubLayersMinus1 {
                subProfile[layer] = try r.f(1) == 1
                subLevel[layer] = try r.f(1) == 1
            }
            if maxSubLayersMinus1 > 0 {
                try r.skip((8 - maxSubLayersMinus1) * 2)
            }
            for layer in 0..<maxSubLayersMinus1 {
                if subProfile[layer] { try r.skip(88) }
                if subLevel[layer] { try r.skip(8) }
            }
            _ = try r.ue()  // sps_seq_parameter_set_id
            let chromaFormatIdc = try r.ue()
            if chromaFormatIdc == 3 { _ = try r.f(1) }  // separate_colour_plane_flag
            _ = try r.ue()  // pic_width_in_luma_samples
            _ = try r.ue()  // pic_height_in_luma_samples
            if try r.f(1) == 1 {  // conformance_window_flag
                for _ in 0..<4 { _ = try r.ue() }
            }
            _ = try r.ue()  // bit_depth_luma_minus8
            _ = try r.ue()  // bit_depth_chroma_minus8
            _ = try r.ue()  // log2_max_pic_order_cnt_lsb_minus4
            let subLayerOrderingInfoPresent = try r.f(1) == 1
            let startLayer = subLayerOrderingInfoPresent ? 0 : maxSubLayersMinus1
            var maxReorder = 0
            for _ in startLayer...maxSubLayersMinus1 {
                _ = try r.ue()  // sps_max_dec_pic_buffering_minus1
                let reorder = try r.ue()  // sps_max_num_reorder_pics
                if reorder > maxReorder { maxReorder = reorder }
                _ = try r.ue()  // sps_max_latency_increase_plus1
            }
            return maxReorder
        } catch {
            return nil
        }
    }
}

func hevcFormatDescription(parameterSets: [[UInt8]]) throws -> CMFormatDescription {
    let types = parameterSets.map { ($0[0] >> 1) & 0x3f }
    guard types.contains(32), types.contains(33), types.contains(34) else {
        throw BitstreamError("HEVC keyframe without VPS+SPS+PPS (NAL types \(types))")
    }
    if let sps = parameterSets.first(where: { ($0[0] >> 1) & 0x3f == 33 }),
       let reorder = parseHEVCSPSMaxReorderPics(sps), reorder > 0
    {
        BitstreamDiagnostics.logHEVCReorderOnce(maxReorderPics: reorder)
    }
    let total = parameterSets.reduce(0) { $0 + $1.count }
    let buf = UnsafeMutablePointer<UInt8>.allocate(capacity: total)
    defer { buf.deallocate() }
    var ptrs: [UnsafePointer<UInt8>] = []
    var sizes: [Int] = []
    var off = 0
    for p in parameterSets {
        p.withUnsafeBufferPointer { (buf + off).update(from: $0.baseAddress!, count: p.count) }
        ptrs.append(UnsafePointer(buf + off))
        sizes.append(p.count)
        off += p.count
    }
    var fmt: CMFormatDescription?
    let st = CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        allocator: nil, parameterSetCount: parameterSets.count, parameterSetPointers: ptrs,
        parameterSetSizes: sizes, nalUnitHeaderLength: 4, extensions: nil,
        formatDescriptionOut: &fmt)
    guard st == 0, let f = fmt else {
        throw BitstreamError("CMVideoFormatDescriptionCreateFromHEVCParameterSets: \(st)")
    }
    return f
}

// MARK: AV1

private struct BitReader {
    let b: UnsafeBufferPointer<UInt8>
    var pos = 0
    init(_ b: UnsafeBufferPointer<UInt8>) { self.b = b }
    mutating func f(_ n: Int) throws -> Int {
        var v = 0
        for _ in 0..<n {
            guard pos / 8 < b.count else { throw BitstreamError("bitstream header truncated") }
            v = (v << 1) | Int((b[pos / 8] >> (7 - UInt8(pos % 8))) & 1)
            pos += 1
        }
        return v
    }
    mutating func skip(_ n: Int) throws {
        guard n >= 0, (pos + n + 7) / 8 <= b.count else { throw BitstreamError("bitstream header truncated") }
        pos += n
    }
    mutating func ue() throws -> Int {
        var zeros = 0
        while try f(1) == 0 {
            zeros += 1
            if zeros > 31 { throw BitstreamError("Exp-Golomb overflow") }
        }
        if zeros == 0 { return 0 }
        return ((1 << zeros) - 1) + (try f(zeros))
    }
}

struct AV1OBU {
    let type: UInt8
    let whole: Range<Int>  // header, size field and payload
    let payload: Range<Int>
}

/// Populates `out` with the OBUs in an AV1 temporal unit, reusing `out`'s existing storage.
func scanAV1OBUs(_ d: UnsafeBufferPointer<UInt8>, into out: inout [AV1OBU]) throws {
    out.removeAll(keepingCapacity: true)
    var i = 0
    while i < d.count {
        let start = i
        let hdr = d[i]
        i += 1
        if hdr & 0x04 != 0 { i += 1 }  // extension byte
        guard hdr & 0x02 != 0 else { throw BitstreamError("AV1 OBU without a size field") }
        var size = 0
        var shift = 0
        while i < d.count {
            let byte = d[i]
            i += 1
            size |= Int(byte & 0x7f) << shift
            shift += 7
            if byte & 0x80 == 0 { break }
        }
        guard i + size <= d.count else { throw BitstreamError("AV1 OBU runs past the frame") }
        out.append(AV1OBU(type: (hdr >> 3) & 0xf, whole: start..<(i + size), payload: i..<(i + size)))
        i += size
    }
}

func av1OBUs(_ d: UnsafeBufferPointer<UInt8>) throws -> [AV1OBU] {
    var out: [AV1OBU] = []
    try scanAV1OBUs(d, into: &out)
    return out
}

/// Copies kept AV1 OBU byte ranges from `src` directly into `dst`.
/// Caller must ensure `dst` has space for `ranges.reduce(0) { $0 + $1.count }` bytes.
@discardableResult
func writeAV1OBUs(
    from src: UnsafeBufferPointer<UInt8>,
    ranges: [Range<Int>],
    into dst: UnsafeMutablePointer<UInt8>
) -> Int {
    guard let base = src.baseAddress else { return 0 }
    var offset = 0
    for r in ranges where !r.isEmpty {
        let count = r.count
        memcpy(dst + offset, base + r.lowerBound, count)
        offset += count
    }
    return offset
}

struct AV1SequenceHeader {
    var profile = 0, level = 0, tier = 0
    var highBitdepth = 0, twelveBit = 0, mono = 0, subX = 1, subY = 1, chromaPos = 0
    var width = 0, height = 0
    var initialDisplayDelayPresent = false
    var initialDisplayDelayMinus1: Int?
}

func parseAV1SequenceHeader(_ p: UnsafeBufferPointer<UInt8>) throws -> AV1SequenceHeader {
    var r = BitReader(p)
    var s = AV1SequenceHeader()
    s.profile = try r.f(3)
    _ = try r.f(1)  // still_picture
    let reduced = try r.f(1)
    var decoderModel = 0
    var bufferDelayLength = 0
    if reduced == 1 {
        s.level = try r.f(5)
    } else {
        if try r.f(1) == 1 {  // timing_info_present
            _ = try r.f(32); _ = try r.f(32)
            if try r.f(1) == 1 {  // equal_picture_interval, then a uvlc
                var zeros = 0
                while try r.f(1) == 0 { zeros += 1; if zeros > 32 { break } }
                if zeros < 32 { _ = try r.f(zeros) }
            }
            decoderModel = try r.f(1)
            if decoderModel == 1 {
                bufferDelayLength = try r.f(5) + 1
                _ = try r.f(32); _ = try r.f(5); _ = try r.f(5)
            }
        }
        let displayDelayPresent = try r.f(1)
        s.initialDisplayDelayPresent = displayDelayPresent == 1
        let points = try r.f(5) + 1
        for op in 0..<points {
            _ = try r.f(12)
            let level = try r.f(5)
            let tier = level > 7 ? try r.f(1) : 0
            if op == 0 { s.level = level; s.tier = tier }
            if decoderModel == 1, try r.f(1) == 1 {
                _ = try r.f(bufferDelayLength); _ = try r.f(bufferDelayLength); _ = try r.f(1)
            }
            if displayDelayPresent == 1, try r.f(1) == 1 {
                let delayMinus1 = try r.f(4)
                if op == 0 { s.initialDisplayDelayMinus1 = delayMinus1 }
            }
        }
    }
    let wBits = try r.f(4) + 1
    let hBits = try r.f(4) + 1
    s.width = try r.f(wBits) + 1
    s.height = try r.f(hBits) + 1
    if reduced == 0, try r.f(1) == 1 { _ = try r.f(4); _ = try r.f(3) }  // frame ids
    _ = try r.f(3)  // 128x128 superblocks, filter_intra, intra_edge_filter
    if reduced == 0 {
        _ = try r.f(4)  // interintra, masked compound, warped motion, dual filter
        let orderHint = try r.f(1)
        if orderHint == 1 { _ = try r.f(2) }
        var forceScreenContent = 2
        if try r.f(1) == 0 { forceScreenContent = try r.f(1) }
        if forceScreenContent > 0, try r.f(1) == 0 { _ = try r.f(1) }
        if orderHint == 1 { _ = try r.f(3) }
    }
    _ = try r.f(3)  // superres, cdef, restoration
    s.highBitdepth = try r.f(1)
    if s.profile == 2, s.highBitdepth == 1 { s.twelveBit = try r.f(1) }
    if s.profile != 1 { s.mono = try r.f(1) }
    var cp = 2, tc = 2, mc = 2
    if try r.f(1) == 1 { cp = try r.f(8); tc = try r.f(8); mc = try r.f(8) }
    if s.mono == 1 {
        _ = try r.f(1)
    } else if cp == 1, tc == 13, mc == 0 {
        s.subX = 0; s.subY = 0
    } else {
        _ = try r.f(1)  // colour range
        if s.profile == 0 {
            s.subX = 1; s.subY = 1
        } else if s.profile == 1 {
            s.subX = 0; s.subY = 0
        } else if s.highBitdepth == 1, s.twelveBit == 1 {
            s.subX = try r.f(1)
            s.subY = s.subX == 1 ? try r.f(1) : 0
        } else {
            s.subX = 1; s.subY = 0
        }
        if s.subX == 1, s.subY == 1 { s.chromaPos = try r.f(2) }
    }
    return s
}

/// The format description for an AV1 stream, from the sequence header OBU (header included).
func av1FormatDescription(sequenceHeaderOBU obu: [UInt8], payload: Range<Int>) throws -> CMFormatDescription {
    let s = try obu.withUnsafeBufferPointer {
        try parseAV1SequenceHeader(UnsafeBufferPointer(rebasing: $0[payload]))
    }
    if s.initialDisplayDelayPresent {
        BitstreamDiagnostics.logAV1DisplayDelayOnce(delayMinus1: s.initialDisplayDelayMinus1)
    }
    var av1C: [UInt8] = [
        0x81,
        UInt8(s.profile << 5 | s.level),
        UInt8(s.tier << 7 | s.highBitdepth << 6 | s.twelveBit << 5 | s.mono << 4 | s.subX << 3
            | s.subY << 2 | s.chromaPos),
        0x00,
    ]
    av1C += obu
    let ext: [CFString: Any] = [
        kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: ["av1C": Data(av1C)]
    ]
    var fmt: CMFormatDescription?
    let st = CMVideoFormatDescriptionCreate(
        allocator: nil, codecType: kCMVideoCodecType_AV1, width: Int32(s.width),
        height: Int32(s.height), extensions: ext as CFDictionary, formatDescriptionOut: &fmt)
    guard st == 0, let f = fmt else {
        throw BitstreamError("CMVideoFormatDescriptionCreate(AV1): \(st)")
    }
    return f
}
