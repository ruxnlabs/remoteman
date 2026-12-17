// One captured desktop. Coordinates refer to the host's hotspot in video pixels.
import Foundation
import simd

struct AbsoluteCursor {
    struct Target: Equatable {
        let pixel: SIMD2<Double>
        let extent: SIMD2<Double>

        // GetCursorInfo and Metal use the pixel origin. PointerTo truncates,
        // so put the transmitted fraction safely inside that very same cell.
        var display: SIMD2<Float> { SIMD2(pixel / extent) }
        var wire: SIMD2<Float> { SIMD2((pixel + 0.5) / extent) }
    }

    // Both policies use the logical point at the button edge, before any
    // subsequent drag. Only a press may substitute a presented hotspot.
    struct ButtonTarget {
        let logical: Target
        let shown: Target?
        let frameTime: Double?
        let logicalMode: Bool
        let late: Bool

        var chosen: Target { logicalMode ? logical : shown ?? logical }
    }

    func buttonTarget(down: Bool, edge: Target?, frame: (point: SIMD2<Float>, time: Double)?,
                      logicalMode: Bool) -> ButtonTarget {
        let shown = down ? frame.flatMap { target(at: $0.point) } : nil
        return ButtonTarget(logical: edge ?? target, shown: shown, frameTime: shown == nil ? nil : frame?.time,
                            logicalMode: logicalMode, late: edge != nil)
    }

    struct ButtonRoute {
        enum Path: String { case standard, early, raw }
        var path: Path = .standard
        var monitorNs, routeNs: UInt64?
    }

    // A snapshot taken at dispatch. Later presentations and receipts cannot
    // change the frame used to choose this click, even on an unnumbered host.
    struct PressTiming {
        var event: Double?
        let sentNs, click, motion: UInt64
        let aim: ButtonTarget
        let raw: Bool?
        var route = ButtonRoute()
        var rawNs, lockNs, coreEndNs: UInt64?
        // A raw press was chosen from an interval. Evaluate the actual
        // NSEvent separately, without changing the target sent to the host.
        var eventFrame: (target: Target, time: Double)?

        var line: String {
            func ns(_ seconds: Double) -> UInt64? { UInt64(exactly: (seconds * 1e9).rounded()) }
            func stamp(_ value: UInt64?) -> String { value.map(String.init) ?? "na" }
            func difference(_ end: UInt64?, _ start: UInt64?) -> String {
                guard let start, let end, end >= start else { return "na" }
                return String(end - start)
            }
            let eventNs = event.flatMap(ns)
            let shown = route.path == .raw ? eventFrame?.target.pixel : aim.shown?.pixel
            let frameTime = route.path == .raw ? eventFrame?.time : aim.frameTime
            let logical = aim.logical.pixel, chosen = aim.chosen.pixel, size = aim.logical.extent
            let source = raw.map { $0 ? "raw" : "appkit" } ?? "na"
            let origin = !aim.logicalMode && aim.shown != nil ? "presented" : "logical"
            return "remoteman: cursor absolute event_ns=\(eventNs.map(String.init) ?? "na") send_ns=\(sentNs)"
                + " event_send_ns=\(difference(sentNs, eventNs)) click=\(click) motion=\(motion)"
                + " shown_x=\(shown.map { String(Int($0.x)) } ?? "na") shown_y=\(shown.map { String(Int($0.y)) } ?? "na")"
                + " logical_x=\(Int(logical.x)) logical_y=\(Int(logical.y))"
                + " target_x=\(Int(chosen.x)) target_y=\(Int(chosen.y)) width=\(Int(size.x)) height=\(Int(size.y))"
                + " frame_age_ns=\(difference(eventNs, frameTime.flatMap(ns))) source=\(source)"
                + " late=\(aim.late ? 1 : 0) mode=\(aim.logicalMode ? "logical" : "presented") origin=\(origin)"
                + " raw_ns=\(stamp(rawNs)) monitor_ns=\(stamp(route.monitorNs)) route_ns=\(stamp(route.routeNs))"
                + " lock_ns=\(stamp(lockNs)) core_end_ns=\(stamp(coreEndNs)) path=\(route.path.rawValue)"
        }
    }

    /// Compose clamped moves while batching. A large overshoot followed by a
    /// one-count reversal must come back one count even within a single batch.
    struct Travel {
        private var delta = SIMD2<Double>.zero
        private var low = SIMD2<Double>.zero
        private var high: SIMD2<Double>
        private let limit: SIMD2<Double>

        init(_ cursor: AbsoluteCursor) {
            limit = cursor.extent - 1
            high = limit
        }

        mutating func add(_ step: SIMD2<Double>) {
            guard step.x.isFinite, step.y.isFinite else { return }
            delta += step
            low = simd_clamp(low + step, .zero, limit)
            high = simd_clamp(high + step, .zero, limit)
        }

        // A delayed button may require replay from the displayed point. Store
        // just the composed transform, even for thousands of raw samples.
        mutating func append(_ next: Travel) {
            delta += next.delta
            low = next.apply(to: low)
            high = next.apply(to: high)
        }

        func apply(to point: SIMD2<Double>) -> SIMD2<Double> {
            simd_clamp(point + delta, low, high)
        }
    }

    private let extent: SIMD2<Double>
    private let tracked: Bool
    private var point: SIMD2<Double>
    private(set) var motion: UInt64?
    private(set) var receivedNs: UInt64?
    // A Windows relocation invalidates buffered input from the old origin.
    // The pixel shown at an earlier button time is still part of the same
    // visible capture until a hide, stream change, resize or release.
    let presentation = UUID()
    private(set) var anchor = UUID()
    private var sentNs: UInt64?
    private var deferred: (target: Target, firstNs: UInt64)?
    private var recent: [SIMD2<Double>] = []
    private static let quietNs: UInt64 = 80_000_000
    // Leave room for the next Windows poll and repair datagrams even when
    // the network has already used up the local 80 ms settling interval.
    private static let correctionNs: UInt64 = 40_000_000

    init?(size: CGSize, host: SIMD2<Float>, motion: UInt64?, receivedNs: UInt64?, tracked: Bool) {
        guard size.width >= 1, size.height >= 1, size.width.isFinite, size.height.isFinite,
              (0..<1).contains(host.x), (0..<1).contains(host.y) else { return nil }
        extent = SIMD2(Double(size.width), Double(size.height))
        point = simd_min((SIMD2<Double>(host) * extent).rounded(.toNearestOrAwayFromZero), extent - 1)
        self.tracked = tracked
        self.motion = tracked ? motion : nil
        self.receivedNs = receivedNs
        if !tracked { recent.append(point) }
    }

    var target: Target { Target(pixel: point.rounded(.toNearestOrAwayFromZero), extent: extent) }

    // At 1x, one raw count covers one point in the displayed picture.
    // Keep fractions for downscaled and magnified desktops alike.
    func rawPixelsPerCount(pictureWidth: CGFloat?, sensitivity: Double) -> Double {
        guard let pictureWidth, pictureWidth.isFinite, pictureWidth > 0 else { return sensitivity }
        return sensitivity * extent.x / Double(pictureWidth)
    }

    func target(at display: SIMD2<Float>) -> Target? {
        guard (0..<1).contains(display.x), (0..<1).contains(display.y) else { return nil }
        return Target(pixel: simd_min((SIMD2<Double>(display) * extent).rounded(.toNearestOrAwayFromZero), extent - 1), extent: extent)
    }

    @discardableResult
    mutating func move(_ travel: Travel) -> Bool {
        let previous = target
        point = travel.apply(to: point)
        return target != previous
    }

    /// Rebase only when the click chose a different, already presented pixel.
    mutating func select(_ clicked: Target) {
        if target != clicked { point = clicked.pixel }
    }

    mutating func replay(from clicked: Target, following: Travel) {
        point = following.apply(to: clicked.pixel)
    }

    mutating func sent(_ id: UInt64, at now: UInt64) {
        sentNs = now
        deferred = nil
        if tracked {
            if id != 0 { motion = id }
        } else {
            // Legacy hosts can echo a previous target without its stream ID.
            if recent.count == 96 { recent.removeFirst() }
            recent.append(target.pixel)
        }
    }

    private mutating func accept(_ host: Target) {
        deferred = nil
        sentNs = nil
        recent.removeAll(keepingCapacity: true)
        if !tracked { recent.append(host.pixel) }
        // Preserve the fractional displacement on matching acknowledgements.
        guard host != target else { return }
        point = host.pixel
        anchor = UUID()
    }

    mutating func confirm(_ position: SIMD2<Float>, motion id: UInt64?, receivedNs ns: UInt64) {
        guard ns > (receivedNs ?? 0), let host = target(at: position) else { return }
        receivedNs = ns
        if tracked {
            if let id {
                guard id >= (motion ?? 0) else { return }
                // The ID acknowledges submission. Windows can still sample
                // the previous hotspot before the HID report takes effect.
                // Keep integrating from our own target during that interval.
                if id == motion, let sentNs, host != target {
                    guard ns >= sentNs else { return }
                    deferred = (host, deferred?.firstNs ?? ns)
                    settle(at: ns)
                    return
                }
                motion = id
            } else if let sentNs, ns < sentNs {
                return
            }
            // Unnumbered positions after refused injection are authoritative.
            accept(host)
            return
        }
        if let sentNs {
            // Never interpret an older host's relative ID as an absolute ACK.
            guard ns >= sentNs else { return }
            if ns - sentNs < Self.quietNs {
                deferred = host == target || recent.contains(host.pixel) ? nil : (host, ns)
                return
            }
        }
        accept(host)
    }

    /// An unmatched sample can be a delayed echo or an external relocation.
    /// A matching receipt or the next local send cancels the correction.
    mutating func settle(at now: UInt64) {
        guard let deferred, let sentNs, now >= sentNs, now - sentNs >= Self.quietNs else { return }
        if tracked, now < deferred.firstNs || now - deferred.firstNs < Self.correctionNs { return }
        accept(deferred.target)
    }
}
