// Decodes an HEVC Annex B stream (4:2:0 10-bit, no reordering) with VideoToolbox and writes the
// pictures as planar yuv420p10le, for tools/split-quality.py. `swiftc -O hevc-to-yuv.swift`.
//   hevc-to-yuv IN.h265 OUT.yuv [SKIP]     (SKIP: leave the first so many pictures out)
import CoreMedia
import Foundation
import VideoToolbox

let args = CommandLine.arguments
guard args.count >= 3 else { FileHandle.standardError.write("usage: hevc-to-yuv IN.h265 OUT.yuv [SKIP]\n".data(using: .utf8)!); exit(2) }
let data = [UInt8](try! Data(contentsOf: URL(fileURLWithPath: args[1])))
let skip = args.count > 3 ? Int(args[3])! : 0

// The NAL units, without their start codes.
var nals: [Range<Int>] = []
var i = 0, start = -1
while i + 3 <= data.count {
    if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
        if start >= 0 { var end = i; while end > start && data[end - 1] == 0 { end -= 1 }; nals.append(start..<end) }
        start = i + 3
        i += 3
    } else { i += 1 }
}
if start >= 0 { nals.append(start..<data.count) }

// Access units: a picture's first slice (and what stands before it) begins one.
var sets: [Int: [UInt8]] = [:]
var units: [[Range<Int>]] = []
var pending: [Range<Int>] = []
var has_slice = false
for nal in nals where nal.count > 2 {
    let type = Int(data[nal.lowerBound] >> 1) & 63
    if type >= 32 && type <= 34 { if sets[type] == nil { sets[type] = Array(data[nal]) } }
    let vcl = type < 32
    let first = vcl && data[nal.lowerBound + 2] & 0x80 != 0
    if has_slice && (first || !vcl) { units.append(pending); pending = []; has_slice = false }
    if type >= 32 && type <= 35 { continue }
    pending.append(nal)
    if vcl { has_slice = true }
}
if has_slice { units.append(pending) }
guard let vps = sets[32], let sps = sets[33], let pps = sets[34] else { fatalError("no parameter sets") }

var format: CMVideoFormatDescription?
vps.withUnsafeBufferPointer { v in sps.withUnsafeBufferPointer { s in pps.withUnsafeBufferPointer { p in
    let pointers = [v.baseAddress!, s.baseAddress!, p.baseAddress!]
    let sizes = [v.count, s.count, p.count]
    let status = CMVideoFormatDescriptionCreateFromHEVCParameterSets(allocator: nil, parameterSetCount: 3, parameterSetPointers: pointers, parameterSetSizes: sizes, nalUnitHeaderLength: 4, extensions: nil, formatDescriptionOut: &format)
    precondition(status == 0, "format description: \(status)")
} } }

FileManager.default.createFile(atPath: args[2], contents: nil)
let out = FileHandle(forWritingAtPath: args[2])!
var session: VTDecompressionSession?
let wanted = [kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange] as CFDictionary
precondition(VTDecompressionSessionCreate(allocator: nil, formatDescription: format!, decoderSpecification: nil, imageBufferAttributes: wanted, outputCallback: nil, decompressionSessionOut: &session) == 0, "no decoder")

var written = 0, failed = 0
for (n, unit) in units.enumerated() {
    var bytes: [UInt8] = []
    for nal in unit {
        let c = UInt32(nal.count)
        bytes += [UInt8(c >> 24), UInt8(c >> 16 & 255), UInt8(c >> 8 & 255), UInt8(c & 255)]
        bytes += data[nal]
    }
    var block: CMBlockBuffer?
    CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: bytes.count, blockAllocator: nil, customBlockSource: nil, offsetToData: 0, dataLength: bytes.count, flags: 0, blockBufferOut: &block)
    CMBlockBufferReplaceDataBytes(with: bytes, blockBuffer: block!, offsetIntoDestination: 0, dataLength: bytes.count)
    var sample: CMSampleBuffer?
    var size = bytes.count
    CMSampleBufferCreateReady(allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1, sampleTimingEntryCount: 0, sampleTimingArray: nil, sampleSizeEntryCount: 1, sampleSizeArray: &size, sampleBufferOut: &sample)
    let status = VTDecompressionSessionDecodeFrame(session!, sampleBuffer: sample!, flags: [], infoFlagsOut: nil) { status, _, image, _, _ in
        guard status == 0, let image else { failed += 1; return }
        if n < skip { return }
        CVPixelBufferLockBaseAddress(image, .readOnly)
        let (w, h) = (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image))
        var planes = [UInt16](repeating: 0, count: w * h * 3 / 2)
        let luma = CVPixelBufferGetBaseAddressOfPlane(image, 0)!, luma_pitch = CVPixelBufferGetBytesPerRowOfPlane(image, 0)
        let chroma = CVPixelBufferGetBaseAddressOfPlane(image, 1)!, chroma_pitch = CVPixelBufferGetBytesPerRowOfPlane(image, 1)
        for y in 0..<h {
            let row = (luma + y * luma_pitch).assumingMemoryBound(to: UInt16.self)
            for x in 0..<w { planes[y * w + x] = row[x] >> 6 }
        }
        let (cb, cr) = (w * h, w * h + w * h / 4)
        for y in 0..<h / 2 {
            let row = (chroma + y * chroma_pitch).assumingMemoryBound(to: UInt16.self)
            for x in 0..<w / 2 { planes[cb + y * (w / 2) + x] = row[2 * x] >> 6; planes[cr + y * (w / 2) + x] = row[2 * x + 1] >> 6 }
        }
        CVPixelBufferUnlockBaseAddress(image, .readOnly)
        planes.withUnsafeBytes { out.write(Data($0)) }
        written += 1
    }
    if status != 0 { failed += 1 }
}
VTDecompressionSessionWaitForAsynchronousFrames(session!)
try! out.close()
FileHandle.standardError.write("\(units.count) pictures in the stream, \(written) written, \(failed) failed\n".data(using: .utf8)!)
exit(failed == 0 ? 0 : 1)
