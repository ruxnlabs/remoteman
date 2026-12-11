import Foundation
import RemotemanCore

struct Received {
    var messages: [[String: Any]] = []
    var micNumbers: [UInt32] = [], starts: [UInt32] = []
    var cameraNumbers: [UInt32] = [], keys: [UInt32] = []
    var micBytes = 0, cameraBytes = 0, largestFrame = 0
    var concealed = 0, undecodable = 0
    var pcm: [Float] = [], lengths: [Int] = [], frameIDs: [Int] = []

    func announcedOff(_ device: String, after count: Int) -> Bool {
        messages.dropFirst(count).contains { $0["t"] as? String == device && $0["on"] as? Bool == false }
    }
}

// Decode in the host callback while the core owns the bytes. The two sinks
// record what the virtual devices would receive. Only the snapshots cross threads.
final class Receiver {
    private let lock = NSLock()
    private var received = Received()
    private let camera = HostCamera()
    private lazy var mic = HostMicrophone { [unowned self] data in
        received.lengths.append(data.count / MemoryLayout<Float>.size)
        data.withUnsafeBytes { received.pcm.append(contentsOf: $0.bindMemory(to: Float.self)) }
        return 0
    }!

    init() {
        camera.start { [unowned self] image in received.frameIDs.append(frameID(image) ?? -1) }
    }

    func stop() { camera.stop() }
    func snapshot() -> Received { lock.withLock { received } }

    private func audio(_ data: UnsafeRawBufferPointer, start: Bool, seq: UInt32) {
        lock.withLock {
            received.micNumbers.append(seq)
            received.micBytes += data.count
            if start { received.starts.append(seq) }
            mic.packet(data, start: start, seq: seq)
            received.concealed = mic.totals.concealed
        }
    }

    private func picture(_ frame: UnsafeRawBufferPointer, key: Bool, seq: UInt32) {
        lock.withLock {
            received.cameraNumbers.append(seq)
            received.cameraBytes += frame.count
            received.largestFrame = max(received.largestFrame, frame.count)
            if key {
                received.keys.append(seq)
                let types = HostCamera.nals(frame).compactMap { $0.first.map { $0 & 31 } }
                check([7, 8, 5].allSatisfy(types.contains), "frame \(seq) has SPS, PPS and IDR")
            }
            camera.frame(frame, key: key)
            received.undecodable = camera.totals.undecodable
        }
    }

    private static func from(_ ctx: UnsafeMutableRawPointer?) -> Receiver {
        Unmanaged<Receiver>.fromOpaque(ctx!).takeUnretainedValue()
    }

    func callbacks() -> rm_host_callbacks {
        var cb = rm_host_callbacks()
        cb.ctx = Unmanaged.passUnretained(self).toOpaque()
        cb.on_client = { _, _, accept in
            accept!.pointee.width = 640
            accept!.pointee.height = 360
            accept!.pointee.chroma = 420
            accept!.pointee.depth = 10
            accept!.pointee.refresh = 30
            return 1
        }
        cb.on_message = { ctx, json in
            if let json, let message = CoreClient.object(String(cString: json)) {
                let receiver = Receiver.from(ctx)
                receiver.lock.withLock { receiver.received.messages.append(message) }
            }
        }
        cb.on_mic = { ctx, p, n, start, seq, _ in
            Receiver.from(ctx).audio(UnsafeRawBufferPointer(start: p, count: n), start: start != 0, seq: seq)
        }
        cb.on_camera = { ctx, p, n, key, seq, _ in
            Receiver.from(ctx).picture(UnsafeRawBufferPointer(start: p, count: n), key: key != 0, seq: seq)
        }
        return cb
    }
}
