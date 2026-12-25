// The Rust client core behind a Swift face. The core owns the connection; this passes its
// callbacks on and its input calls through.
import CoreGraphics
import Foundation
import RemotemanCore

final class CoreClient: SharingLink {
    struct Config {
        var host: String  // "name:port"
        var stateDir: String
        var name: String
        var pair: Bool
        var width: Int
        var height: Int
        var scale: Float
        var refresh: Int
        var decoders: String  // "av1,hevc444,hevc"
        /// "key=value;..." passed to the core: placement, way-in, hdr, expect-fp, relay*.
        var options: String = ""
        var relay: RelayConfig? = nil
        var expectFingerprint: String? = nil
    }

    struct Stats {
        var lost: UInt32 = 0
        var keyframeRequests: UInt32 = 0
        var roundTripUs: UInt32 = 0
        var latestRoundTripUs: UInt32 = 0
    }

    struct WanStats: Equatable {
        var repaired: UInt64 = 0
        var reorderSaved: UInt64 = 0
        var reorderEvicted: UInt64 = 0
        var oooPackets: UInt64 = 0
        var lastFragmentSpreadUs: UInt64 = 0
        var maxDatagramSize: UInt32 = 0
        var rttMinUs: UInt64 = 0
        var rttP50Us: UInt64 = 0
        var rttP95Us: UInt64 = 0
        var rttJitterUs: UInt64 = 0
        var freezeMsTotal: UInt64 = 0
        var freezeMsMax: UInt64 = 0
        var estimatedBps: UInt64 = 0
        var queuingDelayUs: UInt64 = 0
        var ecnCeEvents: UInt64 = 0
        var nackSent: UInt64 = 0
        var nackRepaired: UInt64 = 0
    }

    // Called on the core's threads, one at a time.
    var onStream: ((StreamInfo) -> Void)?
    /// `flags`: bit 0 a keyframe, bit 1 a recovery point (an ordinary frame to the decoder, the
    /// first one after a loss).
    var onFrame: ((UnsafeRawBufferPointer, _ flags: UInt8, _ number: UInt32, _ captureUs: UInt64, _ ageUs: Int64) -> Void)?
    /// The second display's picture (after `secondDisplay(on: true, …)`), as onStream and onFrame.
    var onStream2: ((StreamInfo) -> Void)?
    var onFrame2: ((UnsafeRawBufferPointer, _ flags: UInt8, _ number: UInt32, _ captureUs: UInt64, _ ageUs: Int64) -> Void)?
    var onClosed: ((String) -> Void)?
    /// The host's cursor image (nil: no cursor) and its hotspot, in the host display's pixels.
    /// Setting this before connecting is what makes the host leave the cursor out of the picture.
    var onCursorShape: ((CGImage?, _ hotX: Int, _ hotY: Int) -> Void)?
    /// Where the host's cursor is, as fractions of the display, and whether it is on it.
    var onCursorAt: ((Float, Float, Bool) -> Void)?
    /// One of the host's feature messages (sound_format, status, file_result, camera_keyframe).
    var onMessage: (([String: Any]) -> Void)?
    /// One Opus packet of the desktop's sound: the packet, whether it is the first after a
    /// pause, its number, and the host's clock at capture.
    var onSound: ((UnsafeRawBufferPointer, _ start: Bool, _ seq: UInt32, _ timeUs: UInt64) -> Void)?
    /// One Opus (or RFC-2198 RED) packet of the desktop's sound with full wire flags
    /// (bit 0 = FLAG_START, bit 1 = FLAG_RED). When set, invoked in place of `onSound`.
    var onSoundPacket: ((UnsafeRawBufferPointer, _ flags: UInt8, _ seq: UInt32, _ timeUs: UInt64) -> Void)?
    /// A blob from the host. what 0: opened (kind, header). 1: a piece. 2: closed (complete).
    var onBlob: ((_ what: UInt8, _ id: UInt32, _ kind: UInt8, _ header: [String: Any], UnsafeRawBufferPointer, _ complete: Bool) -> Void)?

    /// How far connecting has got: 0 looking the host up, 1 reaching it and checking
    /// identities (pairing happens here), 2 hello, 3 the host is making the display.
    var onStage: ((Int) -> Void)?
    /// The computer is holding this new device until its owner confirms: the six digits both
    /// sides show ("123 456"), and how long the owner has. On the connecting thread.
    var onPairing: ((String, Int) -> Void)?

    static let clipboardKind: UInt8 = 0x40
    static let fileKind: UInt8 = 0x41

    /// Why the host closed the connection, known once `onClosed` is called: 0 the host stopped
    /// or another device took over, 1 something failed there, 2 its owner ended this connection
    /// (connecting again is fine), 3 this device was taken off its trust list (pair again),
    /// -1 it ended some other way (the network, this side leaving).
    private(set) var closeCode = -1
    private var handle: OpaquePointer?
    private var rwLock = pthread_rwlock_t()
    private var closedSeen = false

    private init() {
        pthread_rwlock_init(&rwLock, nil)
    }

    deinit {
        pthread_rwlock_destroy(&rwLock)
    }

    /// Owned by the session and the connecting thread until the handshake ends.
    final class Attempt {
        fileprivate let handle = rm_connect_attempt_new()!
        func cancel() { rm_connect_attempt_cancel(handle) }
        deinit { rm_connect_attempt_free(handle) }
    }

    /// Blocks until the host answers or the attempt is cancelled.
    static func connect(_ c: Config, attempt: Attempt, configure: (CoreClient) -> Void) throws -> CoreClient {
        let client = CoreClient()
        configure(client)
        // The core keeps `ctx` until on_closed; hold the object for that long.
        let ctx = Unmanaged.passRetained(client).toOpaque()
        let callbacks = rm_callbacks(
            ctx: ctx,
            on_stream: { ctx, _, codec, chroma, depth, width, height, refresh, hdr in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                me.onStream?(
                    StreamInfo(
                        codec: Codec(rawValue: codec) ?? .hevc, chroma: Int(chroma), depth: Int(depth),
                        width: Int(width), height: Int(height), refresh: Int(refresh), hdr: hdr != 0))
            },
            on_frame: { ctx, data, len, key, number, captureUs, ageUs in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                me.onFrame?(UnsafeRawBufferPointer(start: data, count: len), key, number, captureUs, ageUs)
            },
            on_closed: { ctx, reason in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                pthread_rwlock_wrlock(&me.rwLock)
                let first = !me.closedSeen
                me.closedSeen = true
                if first, let h = me.handle { me.closeCode = Int(rm_client_close_code(h)) }
                pthread_rwlock_unlock(&me.rwLock)
                guard first else { return }
                me.onClosed?(reason.map { String(cString: $0) } ?? "closed")
                Unmanaged<CoreClient>.fromOpaque(ctx!).release()
            },
            on_cursor_shape: client.onCursorShape == nil
                ? nil
                : { ctx, rgba, width, height, hotX, hotY in
                    let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                    var image: CGImage?
                    if let rgba, width > 0, height > 0,
                       CursorAlpha.hasVisiblePixel(rgba, count: Int(width) * Int(height) * 4) {
                        let data = Data(bytes: rgba, count: Int(width) * Int(height) * 4)
                        if let provider = CGDataProvider(data: data as CFData) {
                            image = CGImage(
                                width: Int(width), height: Int(height), bitsPerComponent: 8, bitsPerPixel: 32,
                                bytesPerRow: Int(width) * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
                                provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
                        }
                    }
                    me.onCursorShape?(image, Int(hotX), Int(hotY))
                },
            on_cursor_at: client.onCursorAt == nil
                ? nil
                : { ctx, x, y, visible in
                    let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                    me.onCursorAt?(x, y, visible != 0)
                },
            on_message: { ctx, json in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                guard let json, let m = CoreClient.object(String(cString: json)) else { return }
                me.onMessage?(m)
            },
            on_sound: { ctx, data, len, start, seq, timeUs in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                let buffer = UnsafeRawBufferPointer(start: data, count: data == nil ? 0 : len)
                let flags = rm_current_sound_flags() | (start != 0 ? 1 : 0)
                if let onSoundPacket = me.onSoundPacket {
                    onSoundPacket(buffer, flags, seq, timeUs)
                } else {
                    me.onSound?(buffer, start != 0, seq, timeUs)
                }
            },
            on_blob: { ctx, what, id, kind, header, data, len, complete in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                let h = header.flatMap { CoreClient.object(String(cString: $0)) } ?? [:]
                me.onBlob?(what, id, kind, h, UnsafeRawBufferPointer(start: data, count: data == nil ? 0 : len), complete != 0)
            },
            on_stage: { ctx, stage in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                me.onStage?(Int(stage))
            },
            on_pairing: { ctx, code, seconds in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                print("remoteman: the computer is waiting for its owner; pairing code \(code.map { String(cString: $0) } ?? "?"), \(seconds) s")
                me.onPairing?(code.map { String(cString: $0) } ?? "", Int(seconds))
            },
            on_stream2: { ctx, _, codec, chroma, depth, width, height, refresh, hdr in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                me.onStream2?(
                    StreamInfo(
                        codec: Codec(rawValue: codec) ?? .hevc, chroma: Int(chroma), depth: Int(depth),
                        width: Int(width), height: Int(height), refresh: Int(refresh), hdr: hdr != 0))
            },
            on_frame2: { ctx, data, len, key, number, captureUs, ageUs in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                me.onFrame2?(UnsafeRawBufferPointer(start: data, count: len), key, number, captureUs, ageUs)
            })
        var parts = c.options.split(separator: ";").map(String.init)
        if let fp = c.expectFingerprint?.trimmingCharacters(in: .whitespacesAndNewlines), !fp.isEmpty {
            parts.append("expect-fp=\(fp.lowercased())")
        }
        if let relayOpts = c.relay?.ffiOptionsString(), !relayOpts.isEmpty {
            parts.append(relayOpts)
        }
        let mergedOptions = parts.joined(separator: ";")
        var err = [CChar](repeating: 0, count: 512)
        let h = withExtendedLifetime(attempt) {
            rm_client_connect_with_attempt(
                c.host, c.stateDir, c.name, c.pair ? 1 : 0, UInt32(c.width), UInt32(c.height), c.scale,
                UInt32(c.refresh), c.decoders, mergedOptions, callbacks, &err, err.count, attempt.handle)
        }
        guard let h else {
            Unmanaged<CoreClient>.fromOpaque(ctx).release()
            throw BitstreamError(String(cString: err))
        }
        pthread_rwlock_wrlock(&client.rwLock)
        client.handle = h
        pthread_rwlock_unlock(&client.rwLock)
        return client
    }

    private func with(_ body: (OpaquePointer) -> Void) {
        pthread_rwlock_rdlock(&rwLock)
        if let h = handle { body(h) }
        pthread_rwlock_unlock(&rwLock)
    }

    /// "name", "os", "fingerprint" of the host.
    var host: (name: String, os: String, fingerprint: String) {
        var out = [CChar](repeating: 0, count: 512)
        with { rm_client_host($0, &out, out.count) }
        let parts = String(cString: out).split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
        return (parts.first ?? "", parts.count > 1 ? parts[1] : "", parts.count > 2 ? parts[2] : "")
    }

    /// What the host can do ("video", "input", "cursor", "placement", "configure", "sound", ...).
    var features: Set<String> {
        var out = [CChar](repeating: 0, count: 512)
        with { rm_client_features($0, &out, out.count) }
        return Set(String(cString: out).split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) })
    }

    static func object(_ json: String) -> [String: Any]? {
        (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any]
    }

    /// One feature message. False if the core doesn't know it or the connection is gone.
    @discardableResult
    func send(_ message: [String: Any]) -> Bool {
        guard let data = try? JSONSerialization.data(withJSONObject: message), let json = String(data: data, encoding: .utf8)
        else { return false }
        var ok = false
        with { ok = rm_client_send_message($0, json) != 0 }
        return ok
    }

    func sendMic(_ packet: UnsafeRawBufferPointer, start: Bool, seq: UInt32, timeUs: UInt64) {
        with { rm_client_send_mic($0, packet.bindMemory(to: UInt8.self).baseAddress, packet.count, start ? 1 : 0, seq, timeUs) }
    }

    func sendCamera(_ frame: UnsafeRawBufferPointer, key: Bool, timeUs: UInt64) {
        with { rm_client_send_camera($0, frame.bindMemory(to: UInt8.self).baseAddress, frame.count, key ? 1 : 0, timeUs) }
    }

    /// Send a blob, a piece at a time from `next` (nil: the end). Waits while the network is
    /// behind: never call it on the main thread or from a callback. False if it didn't all go.
    func sendBlob(kind: UInt8, header: [String: Any], next: () throws -> Data?) -> Bool {
        guard let h = try? JSONSerialization.data(withJSONObject: header), let json = String(data: h, encoding: .utf8)
        else { return false }
        var blob: OpaquePointer?
        with { blob = rm_client_blob_open($0, kind, json) }
        guard let blob else { return false }
        return writeSharingBlob(blob, next: next)
    }

    static func currentSoundFlags() -> UInt8 {
        rm_current_sound_flags()
    }

    var connectionPath: ConnectionPath {
        var path: ConnectionPath = .unknown
        with { path = ConnectionPath(rawValue: rm_client_connection_path($0)) ?? .unknown }
        return path
    }

    var stats: Stats {
        var s = Stats()
        with {
            rm_client_stats($0, &s.lost, &s.keyframeRequests, &s.roundTripUs)
            s.latestRoundTripUs = rm_client_latest_round_trip_us($0)
        }
        return s
    }

    func wanStats() -> WanStats {
        var raw = rm_wan_stats()
        var ok = false
        with { ok = rm_client_wan_stats($0, &raw) != 0 }
        guard ok else { return WanStats() }
        return WanStats(
            repaired: raw.repaired,
            reorderSaved: raw.reorder_saved,
            reorderEvicted: raw.reorder_evicted,
            oooPackets: raw.ooo_packets,
            lastFragmentSpreadUs: raw.last_fragment_spread_us,
            maxDatagramSize: raw.max_datagram_size,
            rttMinUs: raw.rtt_min_us,
            rttP50Us: raw.rtt_p50_us,
            rttP95Us: raw.rtt_p95_us,
            rttJitterUs: raw.rtt_jitter_us,
            freezeMsTotal: raw.freeze_ms_total,
            freezeMsMax: raw.freeze_ms_max,
            estimatedBps: raw.estimated_bps,
            queuingDelayUs: raw.queuing_delay_us,
            ecnCeEvents: raw.ecn_ce_events,
            nackSent: raw.nack_sent,
            nackRepaired: raw.nack_repaired
        )
    }

    /// Estimated host session time in microseconds (0 if unsynchronized) and sample RTT.
    func inputClock() -> (hostUs: UInt64, rttUs: UInt64) {
        var hostUs: UInt64 = 0
        var rttUs: UInt64 = 0
        with { hostUs = rm_client_input_clock($0, &rttUs) }
        return (hostUs, rttUs)
    }

    func sendVsyncPhase(nextVsyncHostUs: UInt64, periodUs: UInt32, marginUs: UInt32) {
        with { _ = rm_client_send_vsync($0, nextVsyncHostUs, periodUs, marginUs) }
    }

    /// Ask for a second display of this size (again while on: another size), or give it back.
    /// `side`: which side of the computer's other displays it sits on (0 right, 1 left, 2 above, 3 below).
    func secondDisplay(on: Bool, width: Int = 0, height: Int = 0, scale: Float = 1, refresh: Int = 60, side: UInt8 = 0) {
        with { rm_client_second_display($0, on ? 1 : 0, UInt32(width), UInt32(height), scale, UInt32(refresh), side) }
    }
    /// Which display the pointer and touch events after this are on: 0 the first, 1 the second.
    func pointerOn(_ index: UInt8) { with { rm_client_pointer_on($0, index) } }
    func pointerTo(x: Float, y: Float) { with { rm_client_pointer_to($0, x, y) } }
    #if os(macOS)
    func trackedPointerTo(_ point: SIMD2<Float>) -> UInt64 {
        var id: UInt64 = 0
        with { id = rm_client_pointer_to_tracked($0, point.x, point.y) }
        return id
    }
    /// One critical section through the send queue, even with no click receipts.
    func buttonAt(_ point: SIMD2<Float>, button: UInt8, down: Bool) -> (motion: UInt64, click: UInt64, sequence: UInt64) {
        var motion: UInt64 = 0, click: UInt64 = 0, sequence: UInt64 = 0
        with { handle in
            click = rm_client_button_at_tracked(handle, point.x, point.y, button, down ? 1 : 0, &motion, &sequence)
        }
        return (motion, click, sequence)
    }
    #endif
    func pointerBy(dx: Float, dy: Float) { with { rm_client_pointer_by($0, dx, dy) } }
    func pointerByFps(_ dx: Float, _ dy: Float) { with { rm_client_pointer_by_fps($0, dx, dy) } }
    #if os(macOS)
    func trackedPointerBy(dx: Float, dy: Float) -> UInt64 {
        var id: UInt64 = 0
        with { id = rm_client_pointer_by_tracked($0, dx, dy) }
        return id
    }

    /// The down event is sent even if the host offers no click receipts.
    func trackedButton(_ button: UInt8) -> UInt64 {
        var id: UInt64 = 0
        with { id = rm_client_button_tracked($0, button) }
        return id
    }
    #endif
    func button(_ b: UInt8, down: Bool) { with { rm_client_button($0, b, down ? 1 : 0) } }
    func scroll(dx: Float, dy: Float) { with { rm_client_scroll($0, dx, dy) } }
    func key(usage: UInt16, down: Bool) { with { rm_client_key($0, usage, down ? 1 : 0) } }
    func touch(phase: UInt8, slot: UInt8, x: Float, y: Float) { with { rm_client_touch($0, phase, slot, x, y) } }
    /// Apple Pencil: phase 0 down, 1 move, 2 up, 3 hover, 4 out of range. Nothing goes to a host without `pen`.
    func pen(phase: UInt8, buttons: UInt8, x: Float, y: Float, pressure: Float, tiltX: Float, tiltY: Float, twist: Float) {
        with { _ = rm_client_pen($0, phase, buttons, x, y, pressure, tiltX, tiltY, twist) }
    }
    func text(_ s: String) { with { rm_client_text($0, s) } }

    /// A game controller's state (docs/PROTOCOL.md, "Gamepad"): `flags` bit 0 connected (clear: the
    /// pad was unplugged). Sticks are up and right positive. False when the host doesn't list `gamepad`.
    @discardableResult
    func gamepad(pad: UInt8, flags: UInt8, buttons: UInt16, lt: Float, rt: Float, lx: Float, ly: Float, rx: Float, ry: Float) -> Bool {
        var ok = false
        with { ok = rm_client_gamepad($0, pad, flags, buttons, lt, rt, lx, ly, rx, ry) != 0 }
        return ok
    }

    /// Called when the computer wants a code from an authenticator app: -1 the first time, after a
    /// wrong one the tries left. Set it right after connecting; it may be called at once.
    func onSecondFactor(_ handler: @escaping (Int) -> Void) {
        secondFactorHandler = handler
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        with {
            rm_client_set_second_factor_callback($0, { ctx, left in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                me.secondFactorHandler?(Int(left))
            }, ctx)
        }
    }
    private var secondFactorHandler: ((Int) -> Void)?

    /// Answer the computer's ask for a code; `remember` keeps this device from being asked for 30 days.
    func secondFactor(code: String, remember: Bool) {
        with { _ = rm_client_second_factor($0, code, remember ? 1 : 0) }
    }

    /// Called when the host sends controller rumble (`pad`, `large` low-frequency motor, `small`
    /// high-frequency motor, 0...255).
    func onRumble(_ handler: @escaping (UInt8, UInt8, UInt8) -> Void) {
        rumbleHandler = handler
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        with {
            rm_client_set_rumble_callback($0, { ctx, pad, large, small in
                let me = Unmanaged<CoreClient>.fromOpaque(ctx!).takeUnretainedValue()
                me.rumbleHandler?(pad, large, small)
            }, ctx)
        }
    }
    private var rumbleHandler: ((UInt8, UInt8, UInt8) -> Void)?

    /// Leave. Safe to call more than once.
    func close() {
        pthread_rwlock_wrlock(&rwLock)
        let h = handle
        handle = nil
        pthread_rwlock_unlock(&rwLock)
        if let h { rm_client_close(h) }
    }
}
