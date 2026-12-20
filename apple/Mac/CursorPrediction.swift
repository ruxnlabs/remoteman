import Foundation

/// Display only. The caller serializes access and resets on capture or session changes.
struct CursorPrediction {
    enum Source { case raw, appKit }

    /// White-box Windows OS relative pointer parameters sent by the host.
    /// Eliminates cold-start calibration and black-box curve errors on relative moves.
    struct PointerCurve: Equatable {
        let speed: Int          // Windows SPI_GETMOUSESPEED (1..20, 10 = 1:1)
        let threshold1: Int     // SPI_GETMOUSE[0]
        let threshold2: Int     // SPI_GETMOUSE[1]
        let accel: Int          // SPI_GETMOUSE[2] (0 = off, 1 = EPP/2x, 2 = 4x)
        let dpi: Int            // Effective display DPI (e.g. 96, 144, 192)
        let refresh: Int        // Effective display refresh rate in Hz
        let smoothX: [Float]?   // Five 16.16 SmoothMouseXCurve points
        let smoothY: [Float]?   // Five 16.16 SmoothMouseYCurve points

        // Official Windows SPI_GETMOUSESPEED (1..20) linear sensitivity table.
        private static let speedTable: [Float] = [
            0.03125, 0.0625, 0.125, 0.25, 0.375,
            0.5,     0.625,  0.75,  0.875, 1.0,
            1.25,    1.5,    1.75,  2.0,   2.25,
            2.5,     2.75,   3.0,   3.25,  3.5,
        ]

        init(speed: Int, threshold1: Int = 0, threshold2: Int = 0, accel: Int = 0,
             dpi: Int = 96, refresh: Int = 60, smoothX: [Float]? = nil, smoothY: [Float]? = nil) {
            self.speed = min(20, max(1, speed))
            self.threshold1 = threshold1
            self.threshold2 = threshold2
            self.accel = accel
            self.dpi = max(96, dpi)
            self.refresh = max(30, refresh)
            if let sx = smoothX, let sy = smoothY, sx.count == 5, sy.count == 5 {
                self.smoothX = sx
                self.smoothY = sy
            } else {
                self.smoothX = nil
                self.smoothY = nil
            }
        }

        init?(_ message: [String: Any]) {
            guard message["t"] as? String == "pointer_curve",
                  let speedNum = message["speed"] as? NSNumber else { return nil }
            let t1 = (message["threshold1"] as? NSNumber)?.intValue ?? 0
            let t2 = (message["threshold2"] as? NSNumber)?.intValue ?? 0
            let accel = (message["accel"] as? NSNumber)?.intValue ?? 0
            let dpi = (message["dpi"] as? NSNumber)?.intValue ?? 96
            let refresh = (message["refresh"] as? NSNumber)?.intValue ?? 60
            let sx = (message["smooth_x"] as? [NSNumber]).flatMap { $0.count == 5 ? $0.map(\.floatValue) : nil }
            let sy = (message["smooth_y"] as? [NSNumber]).flatMap { $0.count == 5 ? $0.map(\.floatValue) : nil }
            self.init(speed: speedNum.intValue, threshold1: t1, threshold2: t2, accel: accel,
                      dpi: dpi, refresh: refresh, smoothX: sx, smoothY: sy)
        }

        var linearSensitivity: Float {
            Self.speedTable[min(19, max(0, speed - 1))]
        }

        var isLinear: Bool { accel <= 0 }

        func scale(dx: Float, dy: Float) -> Float {
            let ax = abs(dx), ay = abs(dy)
            let major = max(ax, ay), minor = min(ax, ay)
            guard major > 0 else { return linearSensitivity }
            if accel <= 0 {
                return linearSensitivity
            }
            if let sx = smoothX, let sy = smoothY {
                // Windows win32k EPP octagonal mickey norm & 5-point piecewise-linear spline.
                let m = major + 0.5 * minor
                let x = m / 3.5
                var y: Float = 0
                if x <= sx[0] {
                    y = sy[0]
                } else {
                    var found = false
                    for i in 1..<5 where x <= sx[i] {
                        let span = sx[i] - sx[i - 1]
                        let t = span > 1e-6 ? (x - sx[i - 1]) / span : 0
                        y = sy[i - 1] + t * (sy[i] - sy[i - 1])
                        found = true
                        break
                    }
                    if !found {
                        let span = sx[4] - sx[3]
                        let slope = span > 1e-6 ? (sy[4] - sy[3]) / span : 1
                        y = sy[4] + (x - sx[4]) * slope
                    }
                }
                let rawGain = x > 1e-6 ? (y / x) : 1
                let scaled = rawGain * (Float(dpi) / 150.0) * (Float(speed) / 10.0)
                return min(8.0, max(0.03, scaled))
            }
            // Classic Windows threshold acceleration without SmoothMouse curves.
            var mult: Float = 1
            if threshold1 > 0, major > Float(threshold1) {
                mult *= 2
                if accel >= 2, threshold2 > 0, major > Float(threshold2) { mult *= 2 }
            }
            return min(8.0, max(0.03, mult * linearSensitivity))
        }
    }

    private struct Delta {
        let motion: UInt64
        let sent: UInt64
        let dx: Float
        let dy: Float
        var speed: Float
        // Freeze the display estimate at send time. Updating a band must
        // never rescale the entire tail of movements already on screen.
        let scale: Float
        var displayFixed = false
        var correction: Float = 0
        var estimate: Estimate?
        var clicked = false
    }

    private struct Anchor {
        var x, y: Float
        let width, height: Float

        // Windows reports pixel / dimension. Clip each step so reversing at an edge
        // immediately moves back in, even before the host reports the edge.
        mutating func apply(_ delta: Delta, fixed: Bool = false, correction: Float = 0) {
            let scale = (fixed ? 1 : delta.scale) + correction
            x = min(width - 1, max(0, x + delta.dx * scale))
            y = min(height - 1, max(0, y + delta.dy * scale))
        }

        var nearEdge: Bool { x <= 1 || y <= 1 || x >= width - 2 || y >= height - 2 }

        func isJump(dx: Float, dy: Float) -> Bool {
            abs(dx) > min(width / 4, 256) || abs(dy) > min(height / 4, 256)
        }
    }

    private var host: Anchor?
    private var lastSize: (width: Float, height: Float)?
    private var pending: [Delta] = []
    // While suspended, wait for a report covering the discarded input.
    private var minimumMotion: UInt64 = 0

    // On a feedback gap stop predicting at 80 ms. Keep the final point briefly
    // so late feedback can replace it without first showing the pre-sweep point.
    private var held: (point: Anchor, since: UInt64)?
    // Keep quantization noise from several partial reports from walking a
    // stationary cursor. Always show the final acknowledgement immediately.
    private var restingPoint: Anchor?
    // Both paths start at the very same Windows report. Keep only the
    // current projections and one pair of endpoints per outstanding move.
    private struct Estimate {
        let fixed, learned: SIMD2<Float>
        let context: Int

        // A subpixel win near a reversal says little about a long sweep
        // at the same instantaneous speed. Compare similar separations.
        var clickBand: Int {
            let d = learned - fixed
            let squared = d.x * d.x + d.y * d.y
            return squared <= 4 ? 0 : (squared <= 64 ? 1 : 2)
        }
    }

    private struct Projection {
        var fixed, learned, displayed: Anchor
        var nearEdge: Bool
        var minScale: Float = .infinity
        var maxScale: Float = 0

        init(_ start: Anchor) {
            fixed = start
            learned = start
            displayed = start
            nearEdge = start.nearEdge
        }

        mutating func project(_ delta: Delta) {
            fixed.apply(delta, fixed: true)
            learned.apply(delta)
            nearEdge = nearEdge || fixed.nearEdge || learned.nearEdge
            minScale = min(minScale, delta.scale)
            maxScale = max(maxScale, delta.scale)
        }

        mutating func display(_ delta: Delta) {
            displayed.apply(delta, fixed: delta.displayFixed, correction: delta.correction)
        }

        // A switch changes only the new step. Where successive steps used
        // different gains, let the hand absorb at most one pixel along its
        // current direction. Never move sideways, reverse, or pull at rest.
        func correction(for delta: Delta) -> Float {
            let count = hypot(delta.dx, delta.dy)
            guard count > 0 else { return 0 }
            let target = delta.displayFixed ? fixed : learned
            let scale = delta.displayFixed ? 1 : delta.scale
            let along = ((target.x - displayed.x) * delta.dx + (target.y - displayed.y) * delta.dy) / count
            let limit = min(1 / count, 0.25 * scale)
            return min(8.0 - scale, limit, max(0.03 - scale, -limit, along / count - scale))
        }

        func estimate(speed: Float) -> Estimate {
            let a = SIMD2(fixed.x, fixed.y), b = SIMD2(learned.x, learned.y)
            let d = a - b
            // A difference of two rounded Windows positions can be off
            // by a pixel per axis. Start conservatively within that diagonal
            // when different scales contribute to the same prediction.
            let uncertain = maxScale - minScale > 0.01 && d.x * d.x + d.y * d.y <= 2
            return Estimate(fixed: a, learned: b, context: uncertain ? CursorGain.bandCount : CursorGain.band(speed))
        }
    }

    private struct ClickChoice {
        var click = CursorQuality()
        var lastClick: UInt64?

        func recentClick(_ now: UInt64) -> Bool {
            guard let lastClick, now >= lastClick else { return false }
            return now - lastClick < 3_000_000_000
        }

        mutating func observe(fixedError: Float, adaptiveError: Float, now: UInt64) {
            if !recentClick(now) { click = CursorQuality() }
            lastClick = now
            click.observe(fixedError: fixedError, adaptiveError: adaptiveError)
        }
    }
    private struct Choice {
        var motion = CursorQuality()
        var legacy = ClickChoice()
        var bands = [ClickChoice](repeating: ClickChoice(), count: 3)

        func fixed(for pair: Estimate, at now: UInt64) -> Bool {
            if motion.prefersFixed { return true }
            let band = bands[pair.clickBand]
            return (band.click.prefersFixed && band.recentClick(now))
                || (legacy.click.prefersFixed && legacy.recentClick(now))
        }
    }
    private var choices: [Choice] = []
    // Button receipts arrive on the control stream. A newer motion report
    // can retire the entire pending movement queue before the receipt arrives.
    private struct Click {
        let id, motion, sent: UInt64
        let estimate: Estimate
    }
    private var clicks: [Click] = []
    private var lastClickID: UInt64 = 0
    private var projection: Projection?
    private var gain: CursorGain?
    // On individually acknowledged raw events, learn by event size as well.
    // A short timer or click flush changes counts/ms without changing the
    // relative event the OS actually receives.
    private var eventGain: CursorGain?
    private var isolated: UInt8 = 0
    private var source: Source?
    private var previousSend: UInt64?
    private var previousInputNs: UInt64?
    private var needsBaseline = true
    private var hostCurve: PointerCurve?
    private var curveTrim: Double = 1.0
    private var curveTrimVar: Double = 0.25
    private var subpixel = SIMD2<Float>.zero
    private var roundTripNs: UInt64 = 0
    private var timeoutNs: UInt64 {
        min(500_000_000, max(80_000_000, roundTripNs &* 3 &+ 40_000_000))
    }

    // Collect consecutive tiny movements before estimating gain. In particular,
    // Windows carries fractions between injections and reports integer pixels.
    private struct Stroke {
        var dx: Float = 0, dy: Float = 0
        var actualX: Float = 0, actualY: Float = 0
        var speed: Float = 0
        var distance: Float = 0

        func accepts(_ delta: Delta) -> Bool {
            guard delta.speed > 0 else { return false }
            if speed == 0 { return true }
            let dot = dx * delta.dx + dy * delta.dy
            return dot > 0 && abs(dx * delta.dy - dy * delta.dx) <= dot * 0.25
                && CursorGain.band(delta.speed) == CursorGain.band(speed)
                && max(speed, delta.speed) <= 1.4 * min(speed, delta.speed)
        }
    }

    private var stroke = Stroke()

    var anchored: Bool { host != nil }

    mutating func reset() {
        let curve = hostCurve
        let rtt = roundTripNs
        self = CursorPrediction()
        hostCurve = curve
        roundTripNs = rtt
    }

    mutating func setPointerCurve(_ curve: PointerCurve?) {
        guard hostCurve != curve else { return }
        hostCurve = curve
        curveTrim = 1.0
        curveTrimVar = 0.25
    }

    mutating func setRoundTripNs(_ rttNs: UInt64) {
        roundTripNs = rttNs
    }

    private mutating func clearLearning() {
        clicks.removeAll(keepingCapacity: true)
        projection = nil
        restingPoint = nil
        choices.removeAll(keepingCapacity: true)
        gain = nil
        eventGain = nil
        isolated = 0
        previousSend = nil
        previousInputNs = nil
        needsBaseline = true
        curveTrim = 1.0
        curveTrimVar = 0.25
        subpixel = .zero
        stroke = Stroke()
    }

    // A later cursor report can cover several movements. Only its exact
    // endpoint has ground truth, never the clicks or movements it skipped.
    private mutating func evaluate(_ delta: Delta, at end: Anchor, now: UInt64) {
        guard let pair = delta.estimate else { return }
        evaluate(pair, clicked: delta.clicked, at: end, now: now)
    }

    private mutating func evaluate(_ pair: Estimate, clicked: Bool, at end: Anchor, now: UInt64, numbered: Bool = false) {
        guard !end.nearEdge, !choices.isEmpty else { return }
        let target = SIMD2(end.x, end.y)
        let a = pair.fixed - target, b = pair.learned - target
        let fixedError = (a.x * a.x + a.y * a.y).squareRoot()
        let adaptiveError = (b.x * b.x + b.y * b.y).squareRoot()
        if clicked {
            if numbered {
                choices[pair.context].bands[pair.clickBand].observe(fixedError: fixedError, adaptiveError: adaptiveError, now: now)
            } else {
                choices[pair.context].legacy.observe(fixedError: fixedError, adaptiveError: adaptiveError, now: now)
            }
        } else {
            choices[pair.context].motion.observe(fixedError: fixedError, adaptiveError: adaptiveError)
        }
    }

    mutating func markClick(id: UInt64) {
        guard let last = pending.last, !last.clicked, id > last.motion, id > lastClickID else { return }
        lastClickID = id
        let i = pending.count - 1
        pending[i].clicked = true
        // A motion acknowledgement must never stand in for the button receipt.
        pending[i].estimate = nil
        guard let projection, !projection.nearEdge, !needsBaseline, last.speed > 0 else { return }
        if clicks.count >= 32 { clicks.removeFirst() }
        clicks.append(Click(id: id, motion: last.motion, sent: last.sent,
                            estimate: projection.estimate(speed: last.speed)))
    }

    mutating func confirmClick(id: UInt64, motion: UInt64, x: Float, y: Float, now: UInt64) {
        guard let i = clicks.firstIndex(where: { $0.id == id }) else { return }
        let click = clicks.remove(at: i)
        guard click.motion == motion, now >= click.sent, now - click.sent < timeoutNs,
              (0..<1).contains(x), (0..<1).contains(y), var point = host else { return }
        point.x = x * point.width
        point.y = y * point.height
        // Score the frozen pair only. A late click cannot rebase the live cursor.
        evaluate(click.estimate, clicked: true, at: point, now: now, numbered: true)
    }

    mutating func markClick() {
        guard let last = pending.last, !last.clicked else { return }
        let i = pending.count - 1
        pending[i].clicked = true
        // An older confirmation may have rebased the tail since the send.
        // Freeze both candidates as they stand now, before the button.
        if let projection, !projection.nearEdge, !needsBaseline, last.speed > 0 {
            pending[i].estimate = projection.estimate(speed: last.speed)
        } else {
            pending[i].estimate = nil
        }
    }

    private mutating func learn(from start: Anchor, to end: Anchor, count: Int, motion: UInt64) {
        guard count > 0 else {
            if start.x != end.x || start.y != end.y { stroke = Stroke() }
            return
        }
        guard pending[count - 1].motion == motion else {
            clearLearning()
            return
        }
        // The first acknowledgement after capture may include older motion.
        guard !needsBaseline, !start.nearEdge, !end.nearEdge else {
            needsBaseline = false
            stroke = Stroke()
            return
        }
        if let curve = hostCurve, !curve.isLinear, source == .raw {
            var predX: Double = 0, predY: Double = 0
            for d in pending.prefix(count) {
                let s = Double(curve.scale(dx: d.dx, dy: d.dy))
                predX += Double(d.dx) * s
                predY += Double(d.dy) * s
            }
            let predNormSq = predX * predX + predY * predY
            if predNormSq >= 16 {
                let actualX = Double(end.x - start.x), actualY = Double(end.y - start.y)
                let dot = predX * actualX + predY * actualY
                if dot > 0 {
                    let ratio = dot / predNormSq
                    if ratio >= 0.25 && ratio <= 4.0 {
                        let p = min(2.0, curveTrimVar / 0.92)
                        let k = p / (p + 0.08)
                        curveTrim = min(4.0, max(0.25, curveTrim + k * (ratio - curveTrim)))
                        curveTrimVar = (1.0 - k) * p
                    }
                }
            }
        }
        if source == .raw {
            let d = pending[0], distance = hypot(d.dx, d.dy)
            isolated <<= 1
            if count == 1, d.speed > 0, distance >= 4, d.dx.rounded() == d.dx, d.dy.rounded() == d.dy {
                if eventGain == nil { eventGain = CursorGain() }
                eventGain?.observe(dx: d.dx, dy: d.dy, actualX: end.x - start.x, actualY: end.y - start.y,
                                   speed: distance)
            }
            if count == 1 { isolated |= 1 }
        }
        if !stroke.accepts(pending[0]) { stroke = Stroke() }
        for delta in pending.prefix(count) {
            guard stroke.accepts(delta) else {
                stroke = Stroke()
                return
            }
            let distance = (delta.dx * delta.dx + delta.dy * delta.dy).squareRoot()
            stroke.distance += distance
            stroke.speed += (delta.speed - stroke.speed) * (distance / stroke.distance)
            stroke.dx += delta.dx
            stroke.dy += delta.dy
        }
        stroke.actualX += end.x - start.x
        stroke.actualY += end.y - start.y
        // Four counts are enough for one observation. Waiting longer
        // discards many short slow strokes just before a reversal.
        guard stroke.dx * stroke.dx + stroke.dy * stroke.dy >= 16 else { return }
        if gain == nil { gain = CursorGain() }
        gain?.observe(dx: stroke.dx, dy: stroke.dy, actualX: stroke.actualX, actualY: stroke.actualY, speed: stroke.speed)
        stroke = Stroke()
    }

    private mutating func suspend(through motion: UInt64, keepLearning: Bool = false) {
        held = nil
        if keepLearning {
            clicks.removeAll(keepingCapacity: true)
            projection = nil
            restingPoint = nil
            previousSend = nil
            previousInputNs = nil
            needsBaseline = true
            subpixel = .zero
            stroke = Stroke()
        } else {
            clearLearning()
        }
        host = nil
        minimumMotion = motion
        pending.removeAll(keepingCapacity: true)
    }

    private mutating func expire(now: UInt64) {
        let limit = timeoutNs
        if let held, now < held.since || now - held.since >= limit &* 2 { self.held = nil }
        guard let first = pending.first, let last = pending.last else { return }
        // Repeated reports of the same ID must not extend the deadline.
        if now < first.sent || now - first.sent >= limit {
            let frozen = restingPoint ?? projection?.displayed
            suspend(through: last.motion, keepLearning: true)
            if let frozen, now >= first.sent, now - first.sent < limit &* 2 {
                held = (frozen, first.sent)
            }
        }
    }

    private var projectionOrigin: Anchor? {
        guard var base = host else { return nil }
        if hostCurve != nil, !base.nearEdge {
            base.x = min(base.width - 1, max(0, base.x + subpixel.x))
            base.y = min(base.height - 1, max(0, base.y + subpixel.y))
        }
        return base
    }

    mutating func confirm(x: Float, y: Float, visible: Bool, motion: UInt64?,
                          width: Int, height: Int, now: UInt64) {
        guard visible, let motion, width > 0, height > 0,
              (0...1).contains(x), (0...1).contains(y) else {
            suspend(through: max(minimumMotion, motion ?? 0))
            return
        }
        expire(now: now)
        if let held, held.point.width != Float(width) || held.point.height != Float(height) {
            self.held = nil
        }
        guard motion >= minimumMotion else { return }
        held = nil
        minimumMotion = motion
        let w = Float(width), h = Float(height)
        let next = Anchor(x: min(x * w, w - 1), y: min(y * h, h - 1), width: w, height: h)
        if let start = host, start.width == w, start.height == h {
            var expected = projectionOrigin ?? start
            // Compare against only the acknowledged prefix. Fast real movement
            // can span a large distance between two consecutive host samples.
            var count = 0
            for delta in pending {
                guard delta.motion <= motion else { break }
                expected.apply(delta)
                count += 1
            }
            if expected.isJump(dx: next.x - expected.x, dy: next.y - expected.y) {
                clearLearning()
                pending.removeAll(keepingCapacity: true)
            } else {
                if count > 0, pending[count - 1].motion == motion {
                    evaluate(pending[count - 1], at: next, now: now)
                } else if count == 0, start.x != next.x || start.y != next.y {
                    // The desktop moved independently of an acknowledged
                    // delta. Outstanding guesses no longer share its origin.
                    for i in pending.indices { pending[i].estimate = nil }
                    clicks.removeAll(keepingCapacity: true)
                    needsBaseline = true
                    subpixel = .zero
                }
                learn(from: start, to: next, count: count, motion: motion)
                if hostCurve != nil, count > 0, !next.nearEdge,
                   abs(expected.x - next.x) < 1.0, abs(expected.y - next.y) < 1.0 {
                    subpixel = SIMD2(min(0.99, max(-0.99, expected.x - next.x)),
                                     min(0.99, max(-0.99, expected.y - next.y)))
                } else if count > 0 || next.nearEdge {
                    subpixel = .zero
                }
                pending.removeFirst(count)
            }
        } else {
            if lastSize?.width != w || lastSize?.height != h {
                clearLearning()
            }
            pending.removeAll(keepingCapacity: true)
        }
        host = next
        lastSize = (w, h)
        let previous = restingPoint ?? projection?.displayed
        var updated = Projection(projectionOrigin ?? next)
        for delta in pending {
            updated.project(delta)
            updated.display(delta)
        }
        projection = updated
        restingPoint = nil
        if let previous, let last = pending.last, now >= last.sent, now - last.sent >= 4_000_000,
           hypot(previous.x - updated.displayed.x, previous.y - updated.displayed.y) <= 1 {
            restingPoint = previous
        }
    }

    private mutating func mergeOldestPending() {
        guard pending.count >= 2 else { return }
        let a = pending[0]
        let b = pending[1]
        let dx = a.dx + b.dx
        let dy = a.dy + b.dy
        let ma = hypot(a.dx, a.dy)
        let mb = hypot(b.dx, b.dy)
        let mSum = ma + mb
        let scale = mSum > 0 ? (a.scale * ma + b.scale * mb) / mSum : b.scale
        let displayFixed = a.displayFixed && b.displayFixed
        let merged = Delta(
            motion: b.motion,
            sent: a.sent,
            dx: dx,
            dy: dy,
            speed: 0,
            scale: scale,
            displayFixed: displayFixed,
            correction: 0,
            estimate: nil,
            clicked: a.clicked || b.clicked
        )
        pending.removeFirst(2)
        pending.insert(merged, at: 0)
        if a.scale != b.scale || a.displayFixed != b.displayFixed || a.correction != 0 || b.correction != 0,
           let origin = projectionOrigin {
            var updated = Projection(origin)
            for step in pending {
                updated.project(step)
                updated.display(step)
            }
            projection = updated
        }
    }

    mutating func move(dx: Float, dy: Float, motion: UInt64, now: UInt64, source: Source = .raw, inputNs: UInt64? = nil) {
        expire(now: now)
        guard let host, motion > (pending.last?.motion ?? minimumMotion) else { return }
        guard dx.isFinite, dy.isFinite, !host.isJump(dx: dx, dy: dy) else {
            suspend(through: motion)
            return
        }
        var speed: Float = 0
        if self.source != source {
            clearLearning()
            self.source = source
            // Acknowledgements for the previous input source can still arrive.
            for i in pending.indices {
                pending[i].speed = 0
                pending[i].estimate = nil
            }
        }
        let elapsed: UInt64?
        if let inputNs, let prevIn = previousInputNs, inputNs > prevIn {
            elapsed = inputNs - prevIn
        } else if let last = previousSend, now > last {
            elapsed = now - last
        } else {
            elapsed = nil
        }
        if let elapsed, elapsed <= 20_000_000 {
            let dt = max(elapsed, 500_000)
            speed = (dx * dx + dy * dy).squareRoot() * 1_000_000 / Float(dt)
        }
        previousSend = now
        previousInputNs = inputNs
        let byEvent: Bool
        let scale: Float
        if source == .raw, let curve = hostCurve {
            let base = curve.scale(dx: dx, dy: dy)
            scale = curve.isLinear ? base : min(8.0, max(0.03, base * Float(curveTrim)))
            byEvent = true
        } else {
            // Only use a calibrated event curve when at least six of the last
            // eight reports cover one move. Fractional input keeps the stroke model.
            byEvent = isolated.nonzeroBitCount >= 6 && dx.rounded() == dx && dy.rounded() == dy
                && eventGain?.calibrated == true
            let querySpeed = speed > 0 ? speed : hypot(dx, dy)
            scale = (byEvent ? eventGain?.scale(speed: hypot(dx, dy)) : gain?.scale(speed: querySpeed)) ?? 1
        }
        guard !host.isJump(dx: dx * scale, dy: dy * scale) else {
            suspend(through: motion)
            return
        }
        var delta = Delta(motion: motion, sent: now, dx: dx, dy: dy, speed: speed, scale: scale)
        // Continue from the visible point so a tiny first step after a pause
        // cannot be reversed by a previously suppressed rounding adjustment.
        if let restingPoint { projection?.displayed = restingPoint }
        restingPoint = nil
        if choices.isEmpty {
            choices = Array(repeating: Choice(), count: CursorGain.bandCount)
            choices.append(Choice(motion: CursorQuality(prefersFixed: true)))
        }
        if projection == nil {
            var previous = Projection(projectionOrigin ?? host)
            for step in pending {
                previous.project(step)
                previous.display(step)
            }
            projection = previous
        }
        projection?.project(delta)
        if let projection, !projection.nearEdge {
            let pair = projection.estimate(speed: speed)
            if !needsBaseline && speed > 0 { delta.estimate = pair }
            delta.displayFixed = hostCurve == nil && choices[pair.context].fixed(for: pair, at: now)
            if !byEvent { delta.correction = projection.correction(for: delta) }
        }
        projection?.display(delta)
        pending.append(delta)
        if pending.count > 256 {
            mergeOldestPending()
        }
    }

    /// nil selects the caller's confirmed host position.
    mutating func position(now: UInt64) -> (x: Float, y: Float)? {
        expire(now: now)
        if let p = held?.point { return (p.x / p.width, p.y / p.height) }
        guard !pending.isEmpty, let point = restingPoint ?? projection?.displayed else { return nil }
        return (point.x / point.width, point.y / point.height)
    }
}
