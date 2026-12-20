// This Mac's sound for the device: what ScreenCaptureKit hears (everything the Mac plays, bar
// this app) becomes Opus at 48 kHz stereo in 10 ms packets. Nothing is sent while there is only
// silence; the first packet afterwards is marked, and the numbering has no hole across a pause.
import AVFoundation
import AudioToolbox
import CoreAudio
import CoreMedia

final class HostSound {
    static let format = #"{"t":"sound_format","codec":"opus","rate":48000,"channels":2,"frame_us":10000}"#
    private static let frames = 480
    /// Bound buffered audio (60 ms cap -> trim to 20 ms) so capture stalls never bloat latency.
    private static let maxBufferedFrames = frames * 6
    private static let trimTargetFrames = frames * 2
    /// Target HAL IO buffer size (5.33 ms at 48 kHz) when the default output device is configured higher.
    private static let lowLatencyBufferFrames: UInt32 = 256

    private let pcm = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, channels: 2, interleaved: false)!
    private var encoder: AVAudioConverter?
    private var opus: AVAudioFormat?
    private var encodeBuffer: AVAudioPCMBuffer?
    private var compressedBuffer: AVAudioCompressedBuffer?
    private var captureASBD: AudioStreamBasicDescription?
    private var captureFormat: AVAudioFormat?
    private var captureBuffer: AVAudioPCMBuffer?
    private var resampler: AVAudioConverter?
    private var resamplerFrom: AVAudioFormat?
    private var resampleBuffer: AVAudioPCMBuffer?
    private var left: [Float] = [], right: [Float] = []
    private var readIndex = 0
    private var seq: UInt32 = 0
    private var quiet = Int.max  // packets of silence in a row; "max": nothing sent yet
    private var bufferDevice = AudioObjectID(kAudioObjectUnknown)
    private var savedBufferFrames: UInt32?
    /// Packets and bytes sent, and pauses begun, since the start.
    private(set) var totals = (packets: 0, bytes: 0, pauses: 0)
    /// One packet, on the sound queue.
    /// `behindUs`: how long before now the packet's first sample was captured, so that each
    /// packet of a capture buffer gets its own time, 10 ms apart.
    var send: ((UnsafeRawBufferPointer, _ start: Bool, _ seq: UInt32, _ behindUs: UInt64) -> Void)?
    /// For tests: the times between capture buffers, in milliseconds.
    private var gaps: [Double] = []
    private var lastBuffer: UInt64 = 0
    var gapReport: String {
        guard gaps.count > 2 else { return "too few buffers" }
        let s = gaps.sorted()
        return String(format: "between capture buffers: median %.1f ms, p99 %.1f ms, max %.1f ms", s[s.count / 2], s[min(s.count - 1, s.count * 99 / 100)], s[s.count - 1])
    }
    /// For tests on a Mac that plays nothing: a quiet 440 Hz tone in place of what was captured,
    /// at the capture's own pace.
    var testTone = false
    private var phase = 0
    private(set) var buffers = 0

    init?() {
        var d = AudioStreamBasicDescription(
            mSampleRate: 48000, mFormatID: kAudioFormatOpus, mFormatFlags: 0, mBytesPerPacket: 0, mFramesPerPacket: UInt32(Self.frames),
            mBytesPerFrame: 0, mChannelsPerFrame: 2, mBitsPerChannel: 0, mReserved: 0)
        guard
            let opus = AVAudioFormat(streamDescription: &d),
            let e = AVAudioConverter(from: pcm, to: opus),
            let encBuf = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: AVAudioFrameCount(Self.frames))
        else { return nil }
        e.bitRate = 128_000
        self.opus = opus
        encoder = e
        encodeBuffer = encBuf
        compressedBuffer = AVAudioCompressedBuffer(format: opus, packetCapacity: 4, maximumPacketSize: max(1500, e.maximumOutputPacketSize))
        left.reserveCapacity(Self.frames * 8)
        right.reserveCapacity(Self.frames * 8)
        lowerOutputBufferSize()
    }

    deinit {
        restoreOutputBufferSize()
    }

    /// Restore any temporarily lowered CoreAudio buffer frame size immediately on stop.
    func stop() {
        restoreOutputBufferSize()
    }

    /// Trim large CoreAudio output IO buffers (e.g. 512–4096 frames) down to 256 frames (5.33 ms
    /// at 48 kHz) while streaming sound so ScreenCaptureKit delivers audio promptly. Restored on stop.
    private func lowerOutputBufferSize() {
        var defaultAddr = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDefaultOutputDevice, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        var id = AudioObjectID(kAudioObjectUnknown)
        var idSize = UInt32(MemoryLayout<AudioObjectID>.size)
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &defaultAddr, 0, nil, &idSize, &id) == noErr,
            id != kAudioObjectUnknown
        else { return }
        var bufAddr = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyBufferFrameSize, mScope: kAudioObjectPropertyScopeOutput, mElement: kAudioObjectPropertyElementMain)
        var settable: DarwinBoolean = false
        guard AudioObjectHasProperty(id, &bufAddr),
            AudioObjectIsPropertySettable(id, &bufAddr, &settable) == noErr,
            settable.boolValue
        else { return }
        var current: UInt32 = 0
        var size = UInt32(MemoryLayout<UInt32>.size)
        guard AudioObjectGetPropertyData(id, &bufAddr, 0, nil, &size, &current) == noErr,
            current > Self.lowLatencyBufferFrames
        else { return }
        var target = Self.lowLatencyBufferFrames
        var rangeAddr = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyBufferFrameSizeRange, mScope: kAudioObjectPropertyScopeOutput, mElement: kAudioObjectPropertyElementMain)
        var range = AudioValueRange()
        var rangeSize = UInt32(MemoryLayout<AudioValueRange>.size)
        if AudioObjectGetPropertyData(id, &rangeAddr, 0, nil, &rangeSize, &range) == noErr, range.mMaximum >= range.mMinimum, range.mMaximum > 0 {
            let clamped = min(max(Double(target), range.mMinimum), range.mMaximum)
            target = UInt32(clamped.rounded())
        }
        guard target < current else { return }
        if AudioObjectSetPropertyData(id, &bufAddr, 0, nil, size, &target) == noErr {
            bufferDevice = id
            savedBufferFrames = current
        }
    }

    private func restoreOutputBufferSize() {
        guard let saved = savedBufferFrames, bufferDevice != kAudioObjectUnknown else { return }
        var bufAddr = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyBufferFrameSize, mScope: kAudioObjectPropertyScopeOutput, mElement: kAudioObjectPropertyElementMain)
        var value = saved
        AudioObjectSetPropertyData(bufferDevice, &bufAddr, 0, nil, UInt32(MemoryLayout<UInt32>.size), &value)
        savedBufferFrames = nil
        bufferDevice = AudioObjectID(kAudioObjectUnknown)
    }

    private static func sameASBD(_ a: AudioStreamBasicDescription, _ b: AudioStreamBasicDescription) -> Bool {
        a.mSampleRate == b.mSampleRate
            && a.mFormatID == b.mFormatID
            && a.mFormatFlags == b.mFormatFlags
            && a.mBytesPerPacket == b.mBytesPerPacket
            && a.mFramesPerPacket == b.mFramesPerPacket
            && a.mBytesPerFrame == b.mBytesPerFrame
            && a.mChannelsPerFrame == b.mChannelsPerFrame
            && a.mBitsPerChannel == b.mBitsPerChannel
    }

    /// One buffer of sound from the capture (the sound queue).
    func take(_ sb: CMSampleBuffer) {
        guard let desc = sb.formatDescription, let asbd = desc.audioStreamBasicDescription else { return }
        let n = AVAudioFrameCount(sb.numSamples)
        guard n > 0 else { return }
        let from: AVAudioFormat
        if let cachedASBD = captureASBD, let cachedFormat = captureFormat, Self.sameASBD(cachedASBD, asbd) {
            from = cachedFormat
        } else {
            var a = asbd
            guard let made = AVAudioFormat(streamDescription: &a) else { return }
            captureASBD = asbd
            captureFormat = made
            captureBuffer = nil
            from = made
        }
        let buffer: AVAudioPCMBuffer
        if let existing = captureBuffer, existing.frameCapacity >= n {
            buffer = existing
        } else {
            guard let made = AVAudioPCMBuffer(pcmFormat: from, frameCapacity: max(n, 1024)) else { return }
            captureBuffer = made
            buffer = made
        }
        buffer.frameLength = n
        guard CMSampleBufferCopyPCMDataIntoAudioBufferList(sb, at: 0, frameCount: Int32(n), into: buffer.mutableAudioBufferList) == noErr
        else { return }
        var ready = buffer
        if from != pcm {
            // Not 48 kHz stereo float: bring it there.
            if resampler == nil || resamplerFrom != from {
                resampler = AVAudioConverter(from: from, to: pcm)
                resamplerFrom = from
            }
            let capacity = AVAudioFrameCount(Double(n) * 48000 / from.sampleRate) + 64
            let out: AVAudioPCMBuffer
            if let existing = resampleBuffer, existing.frameCapacity >= capacity {
                out = existing
            } else {
                guard let made = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: max(capacity, 1024)) else { return }
                resampleBuffer = made
                out = made
            }
            out.frameLength = 0
            guard let resampler else { return }
            var fed = false
            var err: NSError?
            let status = resampler.convert(to: out, error: &err) { _, s in
                if fed {
                    s.pointee = .noDataNow
                    return nil
                }
                fed = true
                s.pointee = .haveData
                return buffer
            }
            guard status != .error, out.frameLength > 0 else { return }
            ready = out
        }
        guard let data = ready.floatChannelData else { return }
        let count = Int(ready.frameLength)
        buffers += 1
        let arrived = DispatchTime.now().uptimeNanoseconds
        if lastBuffer != 0, gaps.count < 100_000 { gaps.append(Double(arrived - lastBuffer) / 1e6) }
        lastBuffer = arrived
        if testTone {
            for c in 0..<Int(ready.format.channelCount) {
                for i in 0..<count { data[c][i] = 0.05 * Float(sin(2 * Double.pi * 440 * Double(phase + i) / 48000)) }
            }
            phase += count
        }
        left.append(contentsOf: UnsafeBufferPointer(start: data[0], count: count))
        right.append(contentsOf: UnsafeBufferPointer(start: data[ready.format.channelCount > 1 ? 1 : 0], count: count))
        // Drop oldest queued samples if capture ever stalls and delivers a large backlog burst.
        if left.count - readIndex > Self.maxBufferedFrames {
            readIndex = left.count - Self.trimTargetFrames
        }
        while left.count - readIndex >= Self.frames {
            packet()
            readIndex += Self.frames
        }
        if readIndex == left.count {
            left.removeAll(keepingCapacity: true)
            right.removeAll(keepingCapacity: true)
            readIndex = 0
        } else if readIndex >= 4096 {
            left.removeFirst(readIndex)
            right.removeFirst(readIndex)
            readIndex = 0
        }
    }

    private func packet() {
        // Silence: after 200 ms of it nothing more is sent, until there is sound again.
        var loud = false
        let end = readIndex + Self.frames
        for i in readIndex..<end where abs(left[i]) > 1e-4 || abs(right[i]) > 1e-4 {
            loud = true
            break
        }
        if loud {
            let start = quiet >= 20
            quiet = 0
            encode(start: start)
        } else if quiet < 20 {
            quiet += 1
            if quiet == 20 { totals.pauses += 1 }
            encode(start: false)
        }
    }

    private func encode(start: Bool) {
        guard let encoder, let buffer = encodeBuffer, let out = compressedBuffer else { return }
        buffer.frameLength = AVAudioFrameCount(Self.frames)
        left.withUnsafeBufferPointer {
            buffer.floatChannelData![0].update(from: $0.baseAddress! + readIndex, count: Self.frames)
        }
        right.withUnsafeBufferPointer {
            buffer.floatChannelData![1].update(from: $0.baseAddress! + readIndex, count: Self.frames)
        }
        if start { encoder.reset() }
        out.packetCount = 0
        out.byteLength = 0
        var fed = false
        var err: NSError?
        let status = encoder.convert(to: out, error: &err) { _, s in
            if fed {
                s.pointee = .noDataNow
                return nil
            }
            fed = true
            s.pointee = .haveData
            return buffer
        }
        guard status != .error, let descriptions = out.packetDescriptions else { return }
        var first = start
        let queuedSamples = left.count - readIndex
        for i in 0..<Int(out.packetCount) {
            let d = descriptions[i]
            // What is still waiting, this packet included, was captured that long before now.
            let behind = UInt64(queuedSamples) * 1_000_000 / 48000
            send?(UnsafeRawBufferPointer(start: out.data + Int(d.mStartOffset), count: Int(d.mDataByteSize)), first, seq, behind)
            first = false
            seq &+= 1
            totals.packets += 1
            totals.bytes += Int(d.mDataByteSize)
        }
    }
}
