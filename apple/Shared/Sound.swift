// The computer's sound on this device, and this device's microphone on the computer.
// Playback is pull-based via AVAudioSourceNode backed by the Rust core's adaptive Opus
// jitter buffer (rm_audio_jitter_*), providing UDP packet reordering, RFC-2198 RED loss
// recovery, adaptive depth, and Catmull-Rom cubic micro-resampling for 1, 2, 6, and 8
// channels (Apple's WAVE_5_1_A / WAVE_7_1 order).
// Microphone capture encodes mono Opus in 10 ms packets with RMS silence gating.
import AVFoundation
import AudioToolbox
import os

#if os(macOS)
    import CoreAudio
#endif

#if canImport(RemotemanCore)
    import RemotemanCore
#endif

private func opusFormat(channels: UInt32, framesPerPacket: UInt32) -> AVAudioFormat? {
    var d = AudioStreamBasicDescription(
        mSampleRate: 48000, mFormatID: kAudioFormatOpus, mFormatFlags: 0, mBytesPerPacket: 0,
        mFramesPerPacket: framesPerPacket, mBytesPerFrame: 0, mChannelsPerFrame: channels, mBitsPerChannel: 0, mReserved: 0)
    return AVAudioFormat(streamDescription: &d)
}

private func connectAudioNode(_ engine: AVAudioEngine, _ source: AVAudioNode, to destination: AVAudioNode, format: AVAudioFormat?) throws {
    #if compiler(>=6.4)
        if #available(macOS 27.0, iOS 27.0, *) {
            try engine.connectNode(source, to: destination, format: format)
        } else {
            engine.connect(source, to: destination, format: format)
        }
    #else
        engine.connect(source, to: destination, format: format)
    #endif
}

#if os(iOS)
    /// The app's audio session: playback, and recording too while the microphone is on.
    enum AudioSession {
        private static var playing = false
        private static var recording = false
        static func set(playing p: Bool? = nil, recording r: Bool? = nil) {
            if let p { playing = p }
            if let r { recording = r }
            let s = AVAudioSession.sharedInstance()
            do {
                if recording {
                    try s.setCategory(.playAndRecord, mode: .default, options: [.defaultToSpeaker, .allowBluetoothA2DP])
                } else if playing {
                    try s.setCategory(.playback, mode: .default)
                }
                try s.setPreferredIOBufferDuration(0.005)
                try s.setActive(playing || recording, options: .notifyOthersOnDeactivation)
            } catch {
                NSLog("audio session: \(error)")
            }
        }
    }
#endif

#if canImport(RemotemanCore)
    /// Owns an `rm_audio_jitter` handle and pre-allocated real-time scratch buffer so the
    /// CoreAudio render callback never allocates heap memory and can never observe a freed handle.
    private final class JitterBox {
        let handle: OpaquePointer
        let channels: Int
        private let scratchCapacityFrames: Int
        private let scratch: UnsafeMutablePointer<Float>
        private var stateLock = os_unfair_lock()
        private var gain: Float = 1.0
        private var silenced: Bool = false

        // Tone measurements (left channel zero crossings and RMS, for tests).
        private var crossings = 0
        private var measured = 0
        private var squares = 0.0
        private var lastSample: Float = 0

        init?(channels: Int, minDepthFrames: UInt32) {
            guard let h = rm_audio_jitter_new(UInt8(channels), minDepthFrames) else { return nil }
            self.handle = h
            self.channels = channels
            let cap = 2048
            self.scratchCapacityFrames = cap
            let buf = UnsafeMutablePointer<Float>.allocate(capacity: cap * channels)
            buf.initialize(repeating: 0, count: cap * channels)
            self.scratch = buf
        }

        deinit {
            scratch.deallocate()
            rm_audio_jitter_free(handle)
        }

        func setGain(_ g: Float) {
            os_unfair_lock_lock(&stateLock)
            gain = g
            os_unfair_lock_unlock(&stateLock)
        }

        func setSilenced(_ s: Bool) {
            os_unfair_lock_lock(&stateLock)
            silenced = s
            os_unfair_lock_unlock(&stateLock)
        }

        func reset() {
            rm_audio_jitter_reset(handle)
        }

        func push(seq: UInt32, flags: UInt8, data: UnsafeRawBufferPointer, arrivalUs: UInt64) {
            let ptr = data.baseAddress?.assumingMemoryBound(to: UInt8.self)
            rm_audio_jitter_push(handle, seq, flags, ptr, data.count, arrivalUs)
        }

        func stats() -> rm_audio_jitter_stats {
            var s = rm_audio_jitter_stats()
            rm_audio_jitter_get_stats(handle, &s)
            return s
        }

        var toneReport: String {
            os_unfair_lock_lock(&stateLock)
            let c = crossings, m = measured, sq = squares
            os_unfair_lock_unlock(&stateLock)
            guard m > 0 else { return "nothing decoded" }
            return String(
                format: "%.2f s decoded, %.1f Hz by zero crossings, level %.4f rms",
                Double(m) / 48000, Double(c) * 48000 / Double(m), (sq / Double(m)).squareRoot())
        }

        /// Called from the CoreAudio real-time render thread. Zero heap allocations.
        func render(frameCount: AVAudioFrameCount, audioBufferList: UnsafeMutablePointer<AudioBufferList>) -> OSStatus {
            os_unfair_lock_lock(&stateLock)
            let g = gain
            let muteRoute = silenced
            var prev = lastSample
            os_unfair_lock_unlock(&stateLock)

            let abl = UnsafeMutableAudioBufferListPointer(audioBufferList)
            let total = Int(frameCount)
            guard total > 0 else { return noErr }

            if muteRoute {
                for buf in abl {
                    if let dst = buf.mData {
                        memset(dst, 0, Int(buf.mDataByteSize))
                    }
                }
                return noErr
            }

            let ch = channels
            let interleavedOut = abl.count == 1 && Int(abl[0].mNumberChannels) == ch
            var localCrossings = 0
            var localMeasured = 0
            var localSquares = 0.0

            var offset = 0
            while offset < total {
                let chunk = min(total - offset, scratchCapacityFrames)
                let pulled = rm_audio_jitter_pull(handle, scratch, chunk)
                if pulled < chunk {
                    let zeroOffset = pulled * ch
                    let zeroCount = (chunk - pulled) * ch
                    scratch.advanced(by: zeroOffset).initialize(repeating: 0, count: zeroCount)
                }

                // Measure channel 0 for diagnostics / tests.
                for i in 0..<chunk {
                    let s = scratch[i * ch]
                    if prev <= 0 && s > 0 { localCrossings += 1 }
                    prev = s
                    localSquares += Double(s * s)
                }
                localMeasured += chunk

                if interleavedOut {
                    if let dst = abl[0].mData?.assumingMemoryBound(to: Float.self) {
                        let out = dst.advanced(by: offset * ch)
                        let sampleCount = chunk * ch
                        if g == 0 {
                            out.initialize(repeating: 0, count: sampleCount)
                        } else if g == 1 {
                            out.update(from: scratch, count: sampleCount)
                        } else {
                            for i in 0..<sampleCount { out[i] = scratch[i] * g }
                        }
                    }
                } else {
                    let planeCount = min(abl.count, ch)
                    for c in 0..<planeCount {
                        guard let dst = abl[c].mData?.assumingMemoryBound(to: Float.self) else { continue }
                        let out = dst.advanced(by: offset)
                        if g == 0 {
                            out.initialize(repeating: 0, count: chunk)
                        } else if g == 1 {
                            for i in 0..<chunk { out[i] = scratch[i * ch + c] }
                        } else {
                            for i in 0..<chunk { out[i] = scratch[i * ch + c] * g }
                        }
                    }
                }
                offset += chunk
            }

            os_unfair_lock_lock(&stateLock)
            crossings += localCrossings
            measured += localMeasured
            squares += localSquares
            lastSample = prev
            os_unfair_lock_unlock(&stateLock)
            return noErr
        }

        /// Pull and measure decoded audio when `SoundPlayer.silent` is enabled (tests).
        func pullSilent(frames: Int) {
            guard frames > 0 else { return }
            let ch = channels
            var offset = 0
            os_unfair_lock_lock(&stateLock)
            var prev = lastSample
            os_unfair_lock_unlock(&stateLock)
            var localCrossings = 0
            var localMeasured = 0
            var localSquares = 0.0
            while offset < frames {
                let chunk = min(frames - offset, scratchCapacityFrames)
                let pulled = rm_audio_jitter_pull(handle, scratch, chunk)
                for i in 0..<pulled {
                    let s = scratch[i * ch]
                    if prev <= 0 && s > 0 { localCrossings += 1 }
                    prev = s
                    localSquares += Double(s * s)
                }
                localMeasured += pulled
                offset += chunk
            }
            os_unfair_lock_lock(&stateLock)
            crossings += localCrossings
            measured += localMeasured
            squares += localSquares
            lastSample = prev
            os_unfair_lock_unlock(&stateLock)
        }
    }
#endif

/// Plays the computer's sound via pull-based CoreAudio (`AVAudioSourceNode`) and Rust's adaptive
/// jitter buffer (`rm_audio_jitter_*`).
final class SoundPlayer {
    #if os(macOS)
        private static func defaultAudioDevice(selector: AudioObjectPropertySelector) -> AudioObjectID {
            var device = AudioObjectID(kAudioObjectUnknown)
            var size = UInt32(MemoryLayout<AudioObjectID>.size)
            var address = AudioObjectPropertyAddress(
                mSelector: selector, mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMain)
            guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &size, &device) == noErr
            else { return AudioObjectID(kAudioObjectUnknown) }
            return device
        }

        fileprivate static func transportType(of device: AudioObjectID) -> UInt32 {
            guard device != kAudioObjectUnknown else { return 0 }
            var transport: UInt32 = 0
            var size = UInt32(MemoryLayout<UInt32>.size)
            var address = AudioObjectPropertyAddress(
                mSelector: kAudioDevicePropertyTransportType, mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMain)
            guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, &transport) == noErr else { return 0 }
            return transport
        }

        fileprivate static func isBluetooth(_ transport: UInt32) -> Bool {
            transport == kAudioDeviceTransportTypeBluetooth || transport == kAudioDeviceTransportTypeBluetoothLE
        }

        private static func channelCount(of device: AudioObjectID, scope: AudioObjectPropertyScope) -> Int {
            var size: UInt32 = 0
            var address = AudioObjectPropertyAddress(
                mSelector: kAudioDevicePropertyStreamConfiguration, mScope: scope,
                mElement: kAudioObjectPropertyElementMain)
            guard AudioObjectGetPropertyDataSize(device, &address, 0, nil, &size) == noErr, size > 0 else { return 0 }
            let raw = UnsafeMutableRawPointer.allocate(byteCount: Int(size), alignment: MemoryLayout<AudioBufferList>.alignment)
            defer { raw.deallocate() }
            guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, raw) == noErr else { return 0 }
            let buffers = UnsafeMutableAudioBufferListPointer(raw.assumingMemoryBound(to: AudioBufferList.self))
            return buffers.reduce(0) { $0 + Int($1.mNumberChannels) }
        }

        /// Request a low-latency CoreAudio IO buffer (128 frames = 2.67 ms @ 48 kHz for wired/built-in
        /// outputs, 256 frames for Bluetooth) clamped safely to the device's declared range.
        private static func configureLowLatencyOutputBuffer() {
            let device = defaultAudioDevice(selector: kAudioHardwarePropertyDefaultOutputDevice)
            guard device != kAudioObjectUnknown else { return }
            let transport = transportType(of: device)
            let targetFrames: UInt32 = isBluetooth(transport) ? 256 : 128

            var range = AudioValueRange(mMinimum: 64, mMaximum: 4096)
            var rangeSize = UInt32(MemoryLayout<AudioValueRange>.size)
            var scope = kAudioObjectPropertyScopeOutput
            var rangeAddress = AudioObjectPropertyAddress(
                mSelector: kAudioDevicePropertyBufferFrameSizeRange, mScope: scope,
                mElement: kAudioObjectPropertyElementMain)
            if AudioObjectGetPropertyData(device, &rangeAddress, 0, nil, &rangeSize, &range) != noErr {
                scope = kAudioObjectPropertyScopeGlobal
                rangeAddress.mScope = scope
                guard AudioObjectGetPropertyData(device, &rangeAddress, 0, nil, &rangeSize, &range) == noErr else { return }
            }

            let lo = UInt32(max(32.0, range.mMinimum.rounded(.up)))
            let hi = UInt32(max(Double(lo), range.mMaximum.rounded(.down)))
            var desired = min(hi, max(lo, targetFrames))

            var sizeAddress = AudioObjectPropertyAddress(
                mSelector: kAudioDevicePropertyBufferFrameSize, mScope: scope,
                mElement: kAudioObjectPropertyElementMain)
            var settable: DarwinBoolean = false
            guard AudioObjectIsPropertySettable(device, &sizeAddress, &settable) == noErr, settable.boolValue else { return }

            var current: UInt32 = 0
            var currentSize = UInt32(MemoryLayout<UInt32>.size)
            if AudioObjectGetPropertyData(device, &sizeAddress, 0, nil, &currentSize, &current) != noErr || current > desired {
                let propSize = UInt32(MemoryLayout<UInt32>.size)
                _ = AudioObjectSetPropertyData(device, &sizeAddress, 0, nil, propSize, &desired)
            }
        }

        /// When macOS default output is Bluetooth (e.g. AirPods A2DP) and default input is also
        /// Bluetooth, prefer the Mac's built-in microphone (or another non-Bluetooth input) so
        /// enabling the mic does not downgrade AirPods playback to low-quality HFP/SCO.
        fileprivate static func preferredNonBluetoothInputDevice() -> AudioObjectID? {
            let outDev = defaultAudioDevice(selector: kAudioHardwarePropertyDefaultOutputDevice)
            guard isBluetooth(transportType(of: outDev)) else { return nil }
            let inDev = defaultAudioDevice(selector: kAudioHardwarePropertyDefaultInputDevice)
            guard isBluetooth(transportType(of: inDev)) else { return nil }

            var address = AudioObjectPropertyAddress(
                mSelector: kAudioHardwarePropertyDevices, mScope: kAudioObjectPropertyScopeGlobal,
                mElement: kAudioObjectPropertyElementMain)
            var size: UInt32 = 0
            guard AudioObjectGetPropertyDataSize(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &size) == noErr,
                size > 0
            else { return nil }
            let count = Int(size) / MemoryLayout<AudioObjectID>.size
            var devices = [AudioObjectID](repeating: AudioObjectID(kAudioObjectUnknown), count: count)
            guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &size, &devices) == noErr
            else { return nil }

            var fallback: AudioObjectID?
            for dev in devices {
                guard channelCount(of: dev, scope: kAudioObjectPropertyScopeInput) > 0 else { continue }
                let t = transportType(of: dev)
                if t == kAudioDeviceTransportTypeBuiltIn { return dev }
                if !isBluetooth(t) && fallback == nil { fallback = dev }
            }
            return fallback
        }
    #endif

    /// The most channels to ask the computer for: 8 or 6 when this device's output has that
    /// many (a receiver or soundbar over HDMI, set up in Audio MIDI Setup), otherwise 2.
    static func outputChannels() -> Int {
        #if os(macOS) && canImport(RemotemanCore)
            let device = defaultAudioDevice(selector: kAudioHardwarePropertyDefaultOutputDevice)
            guard device != kAudioObjectUnknown else { return 2 }
            let n = channelCount(of: device, scope: kAudioObjectPropertyScopeOutput)
            return n >= 8 ? 8 : n >= 6 ? 6 : 2
        #else
            return 2
        #endif
    }

    /// The layout surround is decoded in (matching `remoteman_audio::Channels`).
    private static func surroundLayout(_ channels: Int) -> AVAudioChannelLayout? {
        switch channels {
        case 6: return AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_WAVE_5_1_A)
        case 8: return AVAudioChannelLayout(layoutTag: kAudioChannelLayoutTag_WAVE_7_1)
        default: return nil
        }
    }

    struct JitterStats: Equatable {
        var bufferMs = 0.0
        var targetBufferMs = 0.0
        var concealed: UInt64 = 0
        var redRecovered: UInt64 = 0
        var dropped: UInt64 = 0
        var jitterMs = 0.0
        var ratePpm: Int32 = 0
        var played: UInt64 = 0
    }

    struct Counters {
        var packets = 0
        var concealed = 0
        var redRecovered = 0
        var dropped = 0
        var underruns = 0
        var queuedMs = 0.0
        var bufferMs: Double { queuedMs }
        var jitterMs = 0.0
        var ratePpm: Int32 = 0
    }

    let route = ViewerMediaRoute()
    private let lock = NSLock()
    /// Serializes every AVAudioEngine lifecycle transition (start, stop, and route-change restarts)
    /// so `stop()` can never race concurrently with `restartEngineIfCurrent`.
    private let engineQueue = DispatchQueue(label: "remoteman.sound.engine")
    private var pendingRestart: DispatchWorkItem?
    private var installed: ViewerMediaRoute.Grant?
    private var engine: AVAudioEngine?
    private var sourceNode: AVAudioSourceNode?
    private var configObserver: NSObjectProtocol?
    private var playbackGain: Float = 1
    private var activeChannels = 0
    private var activePcm: AVAudioFormat?
    private var framesPerPacket: UInt32 = 480

    deinit {
        stopOnEngineQueue()
    }

    #if canImport(RemotemanCore)
        private var jitterBox: JitterBox?
        private var lastConcealed: UInt64 = 0
        private var lastRedRecovered: UInt64 = 0
        private var lastDropped: UInt64 = 0
    #else
        // Standalone test fallback when RemotemanCore is not linked (e.g. Tests/viewer-media).
        private var fallbackDecoder: AVAudioConverter?
        private var fallbackOpus: AVAudioFormat?
        private var fallbackPcm: AVAudioFormat?
        private var fallbackCrossings = 0, fallbackMeasured = 0, fallbackSquares = 0.0, fallbackLast: Float = 0
    #endif

    private var counters = Counters()
    private var _totals = (packets: 0, bytes: 0, concealed: 0, dropped: 0, underruns: 0, starts: 0)
    /// Over the whole time since `start`: packets, bytes, concealed, left out, times run dry, starts marked.
    var totals: (packets: Int, bytes: Int, concealed: Int, dropped: Int, underruns: Int, starts: Int) {
        #if canImport(RemotemanCore)
            let box = lock.withLock { jitterBox }
            let raw = box?.stats()
            return lock.withLock {
                var t = _totals
                if let raw {
                    t.concealed = Int(raw.concealed)
                    t.dropped = Int(raw.dropped)
                }
                return t
            }
        #else
            return lock.withLock { _totals }
        #endif
    }
    private(set) var format = ""

    /// Kept for backward compatibility; `rm_audio_jitter` adapts depth automatically from real jitter.
    var deep = false
    /// For tests on one Mac, where the host would hear the viewer: decode and count, play nothing.
    static var silent = false

    var tone: String {
        #if canImport(RemotemanCore)
            let box = lock.withLock { jitterBox }
            return box?.toneReport ?? "nothing decoded"
        #else
            return lock.withLock {
                guard fallbackMeasured > 0 else { return "nothing decoded" }
                return String(
                    format: "%.2f s decoded, %.1f Hz by zero crossings, level %.4f rms",
                    Double(fallbackMeasured) / 48000, Double(fallbackCrossings) * 48000 / Double(fallbackMeasured),
                    (fallbackSquares / Double(fallbackMeasured)).squareRoot())
            }
        #endif
    }

    var running: Bool {
        lock.withLock {
            #if canImport(RemotemanCore)
                return jitterBox != nil
            #else
                return fallbackDecoder != nil
            #endif
        }
    }

    func setPlaybackGain(_ gain: Float) {
        lock.lock()
        playbackGain = gain
        #if canImport(RemotemanCore)
            let box = jitterBox
            let active = installed != nil
            lock.unlock()
            box?.setGain(active ? gain : 0)
        #else
            lock.unlock()
        #endif
    }

    /// Silence queued samples synchronously. A later grant gets a fresh playback setup.
    func silence() {
        #if canImport(RemotemanCore)
            let box: JitterBox? = lock.withLock {
                installed = nil
                return jitterBox
            }
            box?.setSilenced(true)
            box?.setGain(0)
        #else
            lock.withLock {
                installed = nil
            }
        #endif
    }

    /// Set up for the format the host announced. Returns why not, if it can't be played.
    @discardableResult
    func start(channels: Int, frameUs: Int, grant: ViewerMediaRoute.Grant) -> ViewerText? {
        engineQueue.sync {
            startOnEngineQueue(channels: channels, frameUs: frameUs, grant: grant)
        }
    }

    private func startOnEngineQueue(channels: Int, frameUs: Int, grant: ViewerMediaRoute.Grant) -> ViewerText? {
        guard route.current(for: grant.connection) == grant else { return nil }
        stopOnEngineQueue()
        let fpp = UInt32(max(120, 48 * frameUs / 1000))

        #if canImport(RemotemanCore)
            let pcm: AVAudioFormat
            if let layout = Self.surroundLayout(channels) {
                pcm = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, interleaved: false, channelLayout: layout)
            } else if let p = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, channels: UInt32(channels), interleaved: false) {
                pcm = p
            } else {
                return ViewerText("This device has no decoder for the computer's sound.", "Auf diesem Gerät ist kein Decoder für das Tonformat der VM verfügbar.")
            }
            // Minimum depth 2 frames (20 ms): enables 0 ms extra-latency RFC-2198 RED recovery
            // while still adapting smoothly up to 80 ms under WAN jitter.
            guard let box = JitterBox(channels: channels, minDepthFrames: 2) else {
                return ViewerText("This device has no decoder for the computer's sound.", "Auf diesem Gerät ist kein Decoder für das Tonformat der VM verfügbar.")
            }

            let initialGain = lock.withLock { playbackGain }
            box.setGain(initialGain)
            box.setSilenced(false)

            var createdEngine: AVAudioEngine?
            var createdNode: AVAudioSourceNode?
            if !Self.silent {
                switch buildAndStartEngine(box: box, pcm: pcm, channels: channels) {
                case .success(let engine, let node):
                    createdEngine = engine
                    createdNode = node
                case .failure(let detail):
                    return ViewerText(
                        "The sound output couldn't be started: \(detail)",
                        "Die Tonausgabe konnte nicht gestartet werden. \(detail)")
                }
            }

            let active = route.current(for: grant.connection) == grant
            if !active {
                box.setSilenced(true)
                createdEngine?.stop()
                #if os(iOS)
                    if createdEngine != nil { AudioSession.set(playing: false) }
                #endif
                return nil
            }

            #if os(macOS)
                let observer = createdEngine.map { observeConfigurationChange(for: $0) }
            #else
                let observer: NSObjectProtocol? = nil
            #endif

            lock.lock()
            installed = grant
            engine = createdEngine
            sourceNode = createdNode
            jitterBox = box
            activeChannels = channels
            activePcm = pcm
            framesPerPacket = fpp
            lastConcealed = 0
            lastRedRecovered = 0
            lastDropped = 0
            counters = Counters()
            _totals = (0, 0, 0, 0, 0, 0)
            format = "opus 48000 Hz, \(channels) channels, \(frameUs / 1000) ms"
            configObserver = observer
            lock.unlock()
            return nil
        #else
            guard let p = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, channels: UInt32(channels), interleaved: false),
                let o = opusFormat(channels: UInt32(channels), framesPerPacket: fpp),
                let d = AVAudioConverter(from: o, to: p)
            else {
                return ViewerText("This device has no decoder for the computer's sound.", "Auf diesem Gerät ist kein Decoder für das Tonformat der VM verfügbar.")
            }
            lock.lock()
            installed = route.current(for: grant.connection) == grant ? grant : nil
            fallbackDecoder = d
            fallbackOpus = o
            fallbackPcm = p
            activeChannels = channels
            framesPerPacket = fpp
            counters = Counters()
            _totals = (0, 0, 0, 0, 0, 0)
            fallbackCrossings = 0
            fallbackMeasured = 0
            fallbackSquares = 0
            fallbackLast = 0
            format = "opus 48000 Hz, \(channels) channels, \(frameUs / 1000) ms"
            lock.unlock()
            return nil
        #endif
    }

    #if canImport(RemotemanCore)
        private enum EngineStartResult {
            case success(engine: AVAudioEngine, node: AVAudioSourceNode)
            case failure(String)
        }

        private func buildAndStartEngine(box: JitterBox, pcm: AVAudioFormat, channels: Int) -> EngineStartResult {
            #if os(iOS)
                AudioSession.set(playing: true)
            #elseif os(macOS)
                Self.configureLowLatencyOutputBuffer()
            #endif
            let e = AVAudioEngine()
            let n = AVAudioSourceNode(format: pcm) { _, _, frameCount, audioBufferList in
                box.render(frameCount: frameCount, audioBufferList: audioBufferList)
            }
            e.attach(n)
            do {
                try connectAudioNode(e, n, to: e.mainMixerNode, format: pcm)
                if channels > 2 {
                    let hw = e.outputNode.outputFormat(forBus: 0)
                    if hw.channelCount > 2 {
                        let unnamed = hw.channelLayout == nil && hw.channelCount == pcm.channelCount
                        let to = unnamed
                            ? pcm.channelLayout.flatMap { AVAudioFormat(standardFormatWithSampleRate: hw.sampleRate, channelLayout: $0) } ?? hw
                            : hw
                        try connectAudioNode(e, e.mainMixerNode, to: e.outputNode, format: to)
                    }
                }
                try e.start()
            } catch {
                #if os(iOS)
                    AudioSession.set(playing: false)
                #endif
                return .failure(error.localizedDescription)
            }
            return .success(engine: e, node: n)
        }

        #if os(macOS)
            private static let restartDebounceSeconds: TimeInterval = 0.05
            /// Bounded backoff ladder after a transient CoreAudio/Bluetooth route-switch failure.
            private static let restartRetryDelays: [TimeInterval] = [0.15, 0.30, 0.60, 1.20]

            private func observeConfigurationChange(for targetEngine: AVAudioEngine) -> NSObjectProtocol {
                NotificationCenter.default.addObserver(
                    forName: .AVAudioEngineConfigurationChange, object: targetEngine, queue: nil
                ) { [weak self, weak targetEngine] _ in
                    guard let self, let targetEngine else { return }
                    self.scheduleEngineRestart(for: targetEngine, delay: Self.restartDebounceSeconds, retryIndex: 0)
                }
            }

            private func scheduleEngineRestart(for changedEngine: AVAudioEngine, delay: TimeInterval, retryIndex: Int) {
                engineQueue.async { [weak self, weak changedEngine] in
                    guard let self, let changedEngine else { return }
                    self.scheduleEngineRestartOnEngineQueue(for: changedEngine, delay: delay, retryIndex: retryIndex)
                }
            }

            private func scheduleEngineRestartOnEngineQueue(for changedEngine: AVAudioEngine, delay: TimeInterval, retryIndex: Int) {
                pendingRestart?.cancel()
                let work = DispatchWorkItem { [weak self, weak changedEngine] in
                    guard let self, let changedEngine else { return }
                    self.pendingRestart = nil
                    self.restartEngineIfCurrent(changedEngine, retryIndex: retryIndex)
                }
                pendingRestart = work
                // Debounce rapid hardware-switch notification bursts (e.g. AirPods connect)
                // or back off on transient CoreAudio errors.
                engineQueue.asyncAfter(deadline: .now() + delay, execute: work)
            }

            private func restartEngineIfCurrent(_ changedEngine: AVAudioEngine, retryIndex: Int) {
                let snapshot: (grant: ViewerMediaRoute.Grant, box: JitterBox, pcm: AVAudioFormat, channels: Int)? =
                    lock.withLock {
                        guard self.engine === changedEngine, let grant = installed,
                            let box = jitterBox, let pcm = activePcm, activeChannels > 0
                        else { return nil }
                        return (grant, box, pcm, activeChannels)
                    }
                guard let snapshot, route.current(for: snapshot.grant.connection) == snapshot.grant else { return }

                if retryIndex == 0 || changedEngine.isRunning {
                    changedEngine.stop()
                }
                snapshot.box.reset()

                switch buildAndStartEngine(box: snapshot.box, pcm: snapshot.pcm, channels: snapshot.channels) {
                case .success(let newEngine, let newNode):
                    let newObserver = observeConfigurationChange(for: newEngine)
                    let swap: (keep: Bool, oldObserver: NSObjectProtocol?) = lock.withLock {
                        guard self.engine === changedEngine, self.installed == snapshot.grant,
                            self.jitterBox === snapshot.box,
                            route.current(for: snapshot.grant.connection) == snapshot.grant
                        else { return (false, nil) }
                        let oldObs = configObserver
                        self.engine = newEngine
                        self.sourceNode = newNode
                        self.configObserver = newObserver
                        return (true, oldObs)
                    }
                    if swap.keep {
                        if let oldObs = swap.oldObserver {
                            NotificationCenter.default.removeObserver(oldObs)
                        }
                    } else {
                        NotificationCenter.default.removeObserver(newObserver)
                        newEngine.stop()
                    }
                case .failure(let detail):
                    let attempt = retryIndex + 1
                    let maxAttempts = Self.restartRetryDelays.count + 1
                    NSLog("remoteman: audio engine restart after configuration change failed (attempt \(attempt)/\(maxAttempts)): \(detail)")
                    // Keep `changedEngine` and its `configObserver` installed so either a bounded
                    // backoff retry or a subsequent CoreAudio route notification recovers playback.
                    guard retryIndex < Self.restartRetryDelays.count else { return }
                    let stillCurrent: Bool = lock.withLock {
                        self.engine === changedEngine && self.installed == snapshot.grant
                            && self.jitterBox === snapshot.box
                    } && route.current(for: snapshot.grant.connection) == snapshot.grant
                    if stillCurrent {
                        scheduleEngineRestartOnEngineQueue(
                            for: changedEngine,
                            delay: Self.restartRetryDelays[retryIndex],
                            retryIndex: retryIndex + 1)
                    }
                }
            }
        #endif
    #endif

    func stop() {
        engineQueue.sync {
            stopOnEngineQueue()
        }
    }

    private func stopOnEngineQueue() {
        pendingRestart?.cancel()
        pendingRestart = nil

        lock.lock()
        let e = engine
        let obs = configObserver
        #if canImport(RemotemanCore)
            let box = jitterBox
            jitterBox = nil
            lastConcealed = 0
            lastRedRecovered = 0
            lastDropped = 0
        #else
            fallbackDecoder = nil
            fallbackOpus = nil
            fallbackPcm = nil
        #endif
        installed = nil
        engine = nil
        sourceNode = nil
        configObserver = nil
        activeChannels = 0
        activePcm = nil
        lock.unlock()

        if let obs { NotificationCenter.default.removeObserver(obs) }
        #if canImport(RemotemanCore)
            box?.setSilenced(true)
        #endif
        e?.stop()
        #if os(iOS)
            if e != nil { AudioSession.set(playing: false) }
        #endif
    }

    func jitterStats() -> JitterStats {
        #if canImport(RemotemanCore)
            guard let box = lock.withLock({ jitterBox }) else { return JitterStats() }
            let raw = box.stats()
            return JitterStats(
                bufferMs: Double(raw.queued_frames) * 10.0,
                targetBufferMs: Double(raw.target_depth_frames) * 10.0,
                concealed: raw.concealed,
                redRecovered: raw.red_recovered,
                dropped: raw.dropped,
                jitterMs: Double(raw.jitter_us) / 1000.0,
                ratePpm: raw.rate_ppm,
                played: raw.played
            )
        #else
            return JitterStats()
        #endif
    }

    func takeCounters() -> Counters {
        #if canImport(RemotemanCore)
            let box = lock.withLock { jitterBox }
            let raw = box?.stats()
            return lock.withLock {
                var c = counters
                counters = Counters()
                if let raw {
                    let dConcealed = raw.concealed >= lastConcealed ? raw.concealed - lastConcealed : 0
                    let dRed = raw.red_recovered >= lastRedRecovered ? raw.red_recovered - lastRedRecovered : 0
                    let dDropped = raw.dropped >= lastDropped ? raw.dropped - lastDropped : 0
                    lastConcealed = raw.concealed
                    lastRedRecovered = raw.red_recovered
                    lastDropped = raw.dropped
                    c.concealed = Int(dConcealed)
                    c.redRecovered = Int(dRed)
                    c.dropped = Int(dDropped)
                    c.queuedMs = Double(raw.queued_frames) * 10.0
                    c.jitterMs = Double(raw.jitter_us) / 1000.0
                    c.ratePpm = raw.rate_ppm
                    _totals.concealed = Int(raw.concealed)
                    _totals.dropped = Int(raw.dropped)
                }
                return c
            }
        #else
            return lock.withLock {
                let c = counters
                counters = Counters()
                return c
            }
        #endif
    }

    /// One sound packet from the core (its thread), carrying full wire flags
    /// (`bit 0 = FLAG_START`, `bit 1 = FLAG_RED`). Pushing takes <1 us; Opus decode and
    /// micro-resampling happen on CoreAudio's real-time render thread.
    func packet(_ data: UnsafeRawBufferPointer, flags: UInt8, seq: UInt32, arrivalUs: UInt64, connection: Int) {
        #if canImport(RemotemanCore)
            let target: (box: JitterBox, silentPull: Int)? = lock.withLock {
                guard installed?.connection == connection, let box = jitterBox else { return nil }
                counters.packets += 1
                _totals.packets += 1
                _totals.bytes += data.count
                if flags & 1 != 0 { _totals.starts += 1 }
                return (box, (Self.silent && engine == nil) ? Int(framesPerPacket) : 0)
            }
            guard let target else { return }
            target.box.push(seq: seq, flags: flags, data: data, arrivalUs: arrivalUs)
            if target.silentPull > 0 {
                target.box.pullSilent(frames: target.silentPull)
            }
        #else
            lock.lock()
            defer { lock.unlock() }
            guard installed?.connection == connection, let decoder = fallbackDecoder, let opus = fallbackOpus, let pcm = fallbackPcm
            else { return }
            counters.packets += 1
            _totals.packets += 1
            _totals.bytes += data.count
            if flags & 1 != 0 {
                _totals.starts += 1
                decoder.reset()
            }
            let size = data.count
            let pkt = AVAudioCompressedBuffer(format: opus, packetCapacity: 1, maximumPacketSize: max(size, 1))
            if size > 0, let base = data.baseAddress { pkt.data.copyMemory(from: base, byteCount: size) }
            pkt.byteLength = UInt32(size)
            pkt.packetCount = 1
            pkt.packetDescriptions?[0] = AudioStreamPacketDescription(
                mStartOffset: 0, mVariableFramesInPacket: 0, mDataByteSize: UInt32(size))
            guard let out = AVAudioPCMBuffer(pcmFormat: pcm, frameCapacity: framesPerPacket * 4) else { return }
            var fed = false
            var err: NSError?
            let status = decoder.convert(to: out, error: &err) { _, s in
                if fed { s.pointee = .noDataNow; return nil }
                fed = true
                s.pointee = .haveData
                return pkt
            }
            if status != .error, out.frameLength > 0, let p = out.floatChannelData?[0] {
                for i in 0..<Int(out.frameLength) {
                    if fallbackLast <= 0, p[i] > 0 { fallbackCrossings += 1 }
                    fallbackLast = p[i]
                    fallbackSquares += Double(p[i] * p[i])
                }
                fallbackMeasured += Int(out.frameLength)
            }
        #endif
    }

    /// Legacy overload without explicit `flags` / `arrivalUs`.
    func packet(_ data: UnsafeRawBufferPointer, start: Bool, seq: UInt32, connection: Int) {
        packet(data, flags: start ? 1 : 0, seq: seq, arrivalUs: DispatchTime.now().uptimeNanoseconds / 1000, connection: connection)
    }
}

/// For tests: a quiet 440 Hz tone from this device's own output, for so many seconds.
enum TestTone {
    private static var engine: AVAudioEngine?
    static func play(seconds: Double) -> String {
        let format = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, channels: 2, interleaved: false)!
        let n = AVAudioFrameCount(48000 * seconds)
        guard let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: n) else { return "no buffer" }
        buffer.frameLength = n
        for c in 0..<2 {
            let p = buffer.floatChannelData![c]
            for i in 0..<Int(n) { p[i] = 0.05 * Float(sin(2 * Double.pi * 440 * Double(i) / 48000)) }
        }
        let e = AVAudioEngine(), node = AVAudioPlayerNode()
        e.attach(node)
        do {
            try connectAudioNode(e, node, to: e.mainMixerNode, format: format)
            try e.start()
            node.scheduleBuffer(buffer)
            #if compiler(>=6.4)
                if #available(macOS 27.0, iOS 27.0, *) {
                    try node.playAudio()
                } else {
                    node.play()
                }
            #else
                node.play()
            #endif
        } catch { return "the output couldn't be started: \(error.localizedDescription)" }
        engine = e
        return "playing 440 Hz for \(seconds) s"
    }
}

/// Sends this device's microphone: mono Opus, 10 ms packets, with RMS silence gating.
final class MicSender {
    /// -72 dBFS linear RMS silence floor, matching Linux `frame.rs` (~100 ms hangover).
    private static let silenceRmsThreshold: Float = 0.00025118864
    private static let silenceHoldFrames = 10

    private var engine: AVAudioEngine?
    private var resampler: AVAudioConverter?
    private var encoder: AVAudioConverter?
    private var mono: AVAudioFormat?
    private var opus: AVAudioFormat?
    private var pending: [Float] = []
    private var seq: UInt32 = 0
    private var first = true
    private var quietFrames = silenceHoldFrames
    private var gated = true
    private let began = DispatchTime.now().uptimeNanoseconds
    private let queue = DispatchQueue(label: "remoteman.mic")
    private var running = false  // microphone queue
    /// Packets and bytes sent since the microphone went on, for comparing with the host's count.
    private var sent = (packets: 0, bytes: 0)
    var totals: (packets: Int, bytes: Int) { queue.sync { sent } }
    var send: ((UnsafeRawBufferPointer, _ start: Bool, _ seq: UInt32, _ timeUs: UInt64) -> Void)?

    static func allowed(_ then: @escaping (Bool) -> Void) {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: then(true)
        case .notDetermined: AVCaptureDevice.requestAccess(for: .audio) { ok in DispatchQueue.main.async { then(ok) } }
        default: then(false)
        }
    }

    /// Returns why not, if the microphone can't be started.
    func start() -> ViewerText? {
        guard !queue.sync(execute: { running }) else { return nil }
        #if os(iOS)
            AudioSession.set(recording: true)
        #endif
        let engine = AVAudioEngine()
        let input = engine.inputNode
        #if os(macOS)
            // Keep Bluetooth headphones (e.g. AirPods A2DP) out of low-quality HFP/SCO when a
            // built-in or non-Bluetooth Mac microphone is available.
            if var preferred = SoundPlayer.preferredNonBluetoothInputDevice() {
                #if compiler(>=6.4)
                    if #available(macOS 27.0, *) {
                        input.withAudioUnit { au in
                            guard let au else { return }
                            _ = AudioUnitSetProperty(
                                au, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                                &preferred, UInt32(MemoryLayout<AudioDeviceID>.size))
                        }
                    } else if let au = input.audioUnit {
                        _ = AudioUnitSetProperty(
                            au, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                            &preferred, UInt32(MemoryLayout<AudioDeviceID>.size))
                    }
                #else
                    if let au = input.audioUnit {
                        _ = AudioUnitSetProperty(
                            au, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                            &preferred, UInt32(MemoryLayout<AudioDeviceID>.size))
                    }
                #endif
            }
        #endif
        let native = input.outputFormat(forBus: 0)
        return startEncoding(format: native) {
            #if compiler(>=6.4)
                if #available(macOS 27.0, iOS 27.0, *) {
                    do {
                        try input.installAudioTap(onBus: 0, bufferSize: 480, format: native) { [weak self] buffer, _ in
                            self?.submit(AVAudioPCMBuffer(copying: buffer))
                        }
                    } catch {
                        #if os(iOS)
                            AudioSession.set(recording: false)
                        #endif
                        let detail = error.localizedDescription
                        return ViewerText("The microphone couldn't be started: \(detail)", "Das Mikrofon konnte nicht gestartet werden. \(detail)")
                    }
                } else {
                    input.installTap(onBus: 0, bufferSize: 480, format: native) { [weak self] buffer, _ in
                        self?.submit(buffer)
                    }
                }
            #else
                input.installTap(onBus: 0, bufferSize: 480, format: native) { [weak self] buffer, _ in
                    self?.submit(buffer)
                }
            #endif
            do { try engine.start() } catch {
                input.removeTap(onBus: 0)
                #if os(iOS)
                    AudioSession.set(recording: false)
                #endif
                let detail = error.localizedDescription
                return ViewerText("The microphone couldn't be started: \(detail)", "Das Mikrofon konnte nicht gestartet werden. \(detail)")
            }
            self.engine = engine
            return nil
        }
    }

    /// Set up conversion before capture starts, then accept buffers once the source is ready.
    func startEncoding(format native: AVAudioFormat, startInput: () -> ViewerText? = { nil }) -> ViewerText? {
        guard native.sampleRate > 0, native.channelCount > 0,
            let mono = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48000, channels: 1, interleaved: false),
            let opus = opusFormat(channels: 1, framesPerPacket: 480), let resampler = AVAudioConverter(from: native, to: mono),
            let encoder = AVAudioConverter(from: mono, to: opus)
        else { return ViewerText("This device has no microphone to use.", "Auf diesem Gerät ist kein Mikrofon verfügbar.") }
        encoder.bitRate = 32000
        self.mono = mono
        self.opus = opus
        self.resampler = resampler
        self.encoder = encoder
        first = true
        quietFrames = Self.silenceHoldFrames
        gated = true
        pending.removeAll()
        if let why = startInput() { return why }
        queue.sync { running = true }
        return nil
    }

    func stop() {
        let wasRunning = queue.sync {
            let previous = running
            running = false
            return previous
        }
        guard wasRunning, let engine else { return }
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        self.engine = nil
        #if os(iOS)
            AudioSession.set(recording: false)
        #endif
    }

    func submit(_ buffer: AVAudioPCMBuffer) {
        queue.async { self.take(buffer) }
    }

    private func take(_ buffer: AVAudioPCMBuffer) {
        guard running, let resampler, let mono else { return }
        let capacity = AVAudioFrameCount(Double(buffer.frameLength) * 48000 / buffer.format.sampleRate) + 64
        guard let out = AVAudioPCMBuffer(pcmFormat: mono, frameCapacity: capacity) else { return }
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
        guard status != .error, out.frameLength > 0, let samples = out.floatChannelData?[0] else { return }
        pending.append(contentsOf: UnsafeBufferPointer(start: samples, count: Int(out.frameLength)))
        while pending.count >= 480 {
            encode(Array(pending.prefix(480)))
            pending.removeFirst(480)
        }
    }

    private func encode(_ samples: [Float]) {
        guard let encoder, let mono, let opus, let pcm = AVAudioPCMBuffer(pcmFormat: mono, frameCapacity: 480) else { return }
        var sumSq: Float = 0
        for s in samples { sumSq += s * s }
        let rms = (sumSq / Float(samples.count)).squareRoot()
        if rms < Self.silenceRmsThreshold {
            quietFrames += 1
            if quietFrames > Self.silenceHoldFrames {
                gated = true
                return
            }
        } else {
            if gated {
                encoder.reset()
                first = true
                gated = false
            }
            quietFrames = 0
        }
        pcm.frameLength = 480
        samples.withUnsafeBufferPointer { pcm.floatChannelData![0].update(from: $0.baseAddress!, count: 480) }
        let out = AVAudioCompressedBuffer(format: opus, packetCapacity: 4, maximumPacketSize: max(1500, encoder.maximumOutputPacketSize))
        var fed = false
        var err: NSError?
        let status = encoder.convert(to: out, error: &err) { _, s in
            if fed {
                s.pointee = .noDataNow
                return nil
            }
            fed = true
            s.pointee = .haveData
            return pcm
        }
        guard status != .error, let descriptions = out.packetDescriptions else { return }
        let timeUs = (DispatchTime.now().uptimeNanoseconds - began) / 1000
        for i in 0..<Int(out.packetCount) {
            let d = descriptions[i]
            let bytes = UnsafeRawBufferPointer(start: out.data + Int(d.mStartOffset), count: Int(d.mDataByteSize))
            send?(bytes, first, seq, timeUs)
            sent.packets += 1
            sent.bytes += bytes.count
            first = false
            seq &+= 1
        }
    }
}
