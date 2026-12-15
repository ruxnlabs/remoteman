import Foundation

/// Display only. The caller serializes access and resets on capture or session changes.
struct CursorPrediction {
    enum Source { case raw, appKit }

    private var primary: CursorModel
    private var shadow: CursorModel?

    init(adaptive: Bool = true, qualityControl: Bool = true, stable: Bool = true, shadow: Bool = false) {
        #if CURSOR_ANALYSIS && CURSOR_BLOCK_TRIAL
        let trial = true
        #else
        let trial = false
        #endif
        primary = CursorModel(adaptive: adaptive, qualityControl: qualityControl, stable: stable, fitBlocks: trial)
        // The comparison always runs full W7 with its own pending moves, votes
        // and deadlines, even when the viewer uses an older display mode.
        self.shadow = shadow ? CursorModel(adaptive: true, qualityControl: true, stable: true, fitBlocks: true) : nil
    }

    var anchored: Bool { primary.anchored }
    var displayedInputNs: UInt64? { primary.displayedInputNs }
    var displayedMotion: UInt64? { primary.displayedMotion }
    var pendingCount: Int { primary.pendingCount }
    var oldestPendingNs: UInt64? { primary.oldestPendingNs }
    var modelGapPx: Float? { primary.modelGapPx }
    var evaluatedClicks: Int { primary.evaluatedClicks }
    var markedClicks: Int { primary.markedClicks }
    var evaluatedMoves: Int { primary.evaluatedMoves }
    var usingFixed: Bool { primary.usingFixed }

    /// Includes the confirmed point when no movement is outstanding.
    var shadowPosition: (x: Float, y: Float)? {
        guard let motion = primary.displayedMotion, shadow?.displayedMotion == motion else { return nil }
        return shadow?.stablePosition
    }

    mutating func reset() {
        primary.reset()
        shadow?.reset()
    }

    mutating func move(dx: Float, dy: Float, motion: UInt64, now: UInt64, source: Source = .raw,
                       inputNs: UInt64? = nil) {
        primary.move(dx: dx, dy: dy, motion: motion, now: now, source: source, inputNs: inputNs)
        shadow?.move(dx: dx, dy: dy, motion: motion, now: now, source: source, inputNs: inputNs)
    }

    mutating func confirm(x: Float, y: Float, visible: Bool, motion: UInt64?,
                          width: Int, height: Int, now: UInt64) {
        primary.confirm(x: x, y: y, visible: visible, motion: motion, width: width, height: height, now: now)
        shadow?.confirm(x: x, y: y, visible: visible, motion: motion, width: width, height: height, now: now)
    }

    mutating func markClick() {
        primary.markClick()
        shadow?.markClick()
    }

    mutating func markClick(id: UInt64) {
        primary.markClick(id: id)
        shadow?.markClick(id: id)
    }

    mutating func confirmClick(id: UInt64, motion: UInt64, x: Float, y: Float, now: UInt64) {
        primary.confirmClick(id: id, motion: motion, x: x, y: y, now: now)
        shadow?.confirmClick(id: id, motion: motion, x: x, y: y, now: now)
    }

    /// nil selects the caller's confirmed host position.
    mutating func position(now: UInt64) -> (x: Float, y: Float)? {
        let point = primary.position(now: now)
        shadow?.expire(now: now)
        return point
    }
}

private struct CursorModel {
    typealias Source = CursorPrediction.Source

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
        var inputNs: UInt64?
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
    private var pending: [Delta] = []
    // While suspended, wait for a report covering the discarded input.
    private var minimumMotion: UInt64 = 0

    private let adaptive: Bool
    private let qualityControl: Bool
    private let stable: Bool
    // On a feedback gap stop predicting at 80 ms. Keep the final point briefly
    // so late feedback can replace it without first showing the pre-sweep point.
    private var held: (point: Anchor, since: UInt64)?
    // Keep quantization noise from several partial reports from walking a
    // stationary cursor. Always show the final acknowledgement immediately.
    private var restingPoint: Anchor?
    var displayedInputNs: UInt64? { pending.last?.inputNs }
    var pendingCount: Int { pending.count }
    var oldestPendingNs: UInt64? { pending.first?.sent }
    var modelGapPx: Float? {
        guard let projection else { return nil }
        return hypot(projection.fixed.x - projection.learned.x, projection.fixed.y - projection.learned.y)
    }
    var displayedMotion: UInt64? {
        // Suspension records the last projected ID in minimumMotion when
        // freezing a point. Without a point it is only a recovery threshold.
        guard host != nil || held != nil else { return nil }
        return pending.last?.motion ?? minimumMotion
    }

    var stablePosition: (x: Float, y: Float)? {
        guard let p = held?.point ?? restingPoint ?? projection?.displayed ?? host else { return nil }
        return (p.x / p.width, p.y / p.height)
    }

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
            return min(2.5 - scale, limit, max(0.5 - scale, -limit, along / count - scale))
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
    private(set) var evaluatedClicks = 0
    private(set) var markedClicks = 0
    private(set) var evaluatedMoves = 0
    private(set) var usingFixed = false

    // An acknowledgement can span several speed ranges. Its endpoint
    // supplies up to two equations for the same curve.
    private struct BlockFit {
        private static let knots: [Double] = [0.1875, 0.375, 0.75, 1.5, 3, 6, 12, 24]
        typealias Row = SIMD8<Double>
        private var gains = Row(repeating: 1)
        private var infoInverse: [Row] = (0..<8).map { i in
            var row = Row.zero
            row[i] = 1
            return row
        }
        private var samples = 0

        private func basis(_ speed: Float) -> Row {
            var v = Row.zero
            let s = Double(speed), knots = Self.knots
            if s <= knots[0] { v[0] = 1; return v }
            for j in 1..<8 where s <= knots[j] {
                v[j] = (s - knots[j-1]) / (knots[j] - knots[j-1])
                v[j-1] = 1 - v[j]
                return v
            }
            v[7] = 1
            return v
        }

        private func product(_ v: Row) -> Row {
            var result = Row.zero
            for i in 0..<8 { result[i] = (infoInverse[i] * v).sum() }
            return result
        }

        private mutating func update(_ v: Row, _ y: Double) {
            guard (v * v).sum() > 0 else { return }
            let p = product(v)
            let den = 16 + (p * v).sum()
            gains += p * ((y - (gains * v).sum()) / den)
            for i in 0..<8 { infoInverse[i] -= p * (p[i] / den) }
        }

        mutating func observe(_ moves: ArraySlice<Delta>, dx: Float, dy: Float) {
            guard moves.count > 1, let first = moves.first else { return }
            var x = Row.zero, y = Row.zero
            var a: Float = 0, b: Float = 0
            for d in moves {
                guard d.speed > 0, d.speed.isFinite, d.dx * first.dx + d.dy * first.dy > 0 else { return }
                let v = basis(d.speed)
                x += v * Double(d.dx)
                y += v * Double(d.dy)
                a += d.dx
                b += d.dy
            }
            let n = hypot(a, b)
            guard n >= 4 else { return }
            let along = (a * dx + b * dy) / n
            let cross = abs(a * dy - b * dx) / n
            guard along >= 0.5 * n - 1, along <= 2.5 * n + 1,
                  cross <= max(1.5, 0.12 * along), cross <= 0.3 * along else { return }
            update(x, Double(dx))
            update(y, Double(dy))
            samples += 1
        }

        func scale(_ speed: Float) -> Float? {
            guard samples >= 4, speed > 0, speed.isFinite else { return nil }
            let v = basis(speed)
            guard (v * product(v)).sum() < 0.5 * (v * v).sum() else { return nil }
            return Float(min(2.5, max(0.5, (v * gains).sum())))
        }
    }

    private var blockFit: BlockFit?
    private var gain: CursorGain?
    // On individually acknowledged raw events, learn by event size as well.
    // A short timer or click flush changes counts/ms without changing the
    // relative event the OS actually receives.
    private var eventGain: CursorGain?
    private var isolated: UInt8 = 0
    private var source: Source?
    private var previousSend: UInt64?
    private var needsBaseline = true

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

    init(adaptive: Bool, qualityControl: Bool, stable: Bool, fitBlocks: Bool) {
        self.adaptive = adaptive
        self.qualityControl = adaptive && qualityControl
        self.stable = stable && self.qualityControl
        blockFit = fitBlocks ? BlockFit() : nil
    }

    var anchored: Bool { host != nil }

    mutating func reset() {
        self = CursorModel(adaptive: adaptive, qualityControl: qualityControl, stable: stable, fitBlocks: blockFit != nil)
    }

    private mutating func clearLearning() {
        clicks.removeAll(keepingCapacity: true)
        projection = nil
        restingPoint = nil
        choices.removeAll(keepingCapacity: true)
        usingFixed = false
        gain = nil
        if blockFit != nil { blockFit = BlockFit() }
        eventGain = nil
        isolated = 0
        previousSend = nil
        needsBaseline = true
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
            evaluatedClicks += 1
            if numbered {
                choices[pair.context].bands[pair.clickBand].observe(fixedError: fixedError, adaptiveError: adaptiveError, now: now)
            } else {
                choices[pair.context].legacy.observe(fixedError: fixedError, adaptiveError: adaptiveError, now: now)
            }
        } else {
            evaluatedMoves += 1
            choices[pair.context].motion.observe(fixedError: fixedError, adaptiveError: adaptiveError)
        }
    }

    mutating func markClick(id: UInt64) {
        guard qualityControl, let last = pending.last, id > last.motion, id > lastClickID else { return }
        lastClickID = id
        markedClicks += 1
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
        guard click.motion == motion, now >= click.sent, now - click.sent < 80_000_000,
              (0..<1).contains(x), (0..<1).contains(y), var point = host else { return }
        point.x = x * point.width
        point.y = y * point.height
        // Score the frozen pair only. A late click cannot rebase the live cursor.
        evaluate(click.estimate, clicked: true, at: point, now: now, numbered: true)
    }

    mutating func markClick() {
        guard qualityControl, let last = pending.last, !last.clicked else { return }
        markedClicks += 1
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
        if stable, source == .raw {
            blockFit?.observe(pending.prefix(count), dx: end.x - start.x, dy: end.y - start.y)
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

    private mutating func suspend(through motion: UInt64) {
        held = nil
        clearLearning()
        host = nil
        minimumMotion = motion
        pending.removeAll(keepingCapacity: true)
    }

    mutating func expire(now: UInt64) {
        if let held, now < held.since || now - held.since >= 160_000_000 { self.held = nil }
        guard let first = pending.first, let last = pending.last else { return }
        // Repeated reports of the same ID must not extend the 80 ms deadline.
        if now < first.sent || now - first.sent >= 80_000_000 {
            let frozen = restingPoint ?? projection?.displayed
            suspend(through: last.motion)
            if stable, let frozen, now >= first.sent, now - first.sent < 160_000_000 {
                held = (frozen, first.sent)
            }
        }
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
            var expected = start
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
                if qualityControl, count > 0, pending[count - 1].motion == motion {
                    evaluate(pending[count - 1], at: next, now: now)
                } else if qualityControl, count == 0, start.x != next.x || start.y != next.y {
                    // The desktop moved independently of an acknowledged
                    // delta. Outstanding guesses no longer share its origin.
                    for i in pending.indices { pending[i].estimate = nil }
                    clicks.removeAll(keepingCapacity: true)
                    needsBaseline = true
                }
                if adaptive { learn(from: start, to: next, count: count, motion: motion) }
                pending.removeFirst(count)
            }
        } else {
            clearLearning()
            pending.removeAll(keepingCapacity: true)
        }
        host = next
        if qualityControl {
            let previous = restingPoint ?? projection?.displayed
            var updated = Projection(next)
            for delta in pending {
                updated.project(delta)
                updated.display(delta)
            }
            projection = updated
            restingPoint = nil
            if stable, let previous, let last = pending.last, now >= last.sent, now - last.sent >= 4_000_000,
               hypot(previous.x - updated.displayed.x, previous.y - updated.displayed.y) <= 1 {
                restingPoint = previous
            }
        }
    }

    mutating func move(dx: Float, dy: Float, motion: UInt64, now: UInt64, source: Source,
                       inputNs: UInt64?) {
        expire(now: now)
        guard let host, motion > (pending.last?.motion ?? minimumMotion) else { return }
        guard dx.isFinite, dy.isFinite, !host.isJump(dx: dx, dy: dy), pending.count < 256 else {
            suspend(through: motion)
            return
        }
        var speed: Float = 0
        if adaptive {
            if self.source != source {
                clearLearning()
                self.source = source
                // Acknowledgements for the previous input source can still arrive.
                for i in pending.indices {
                    pending[i].speed = 0
                    pending[i].estimate = nil
                }
            }
            if let last = previousSend, now > last, (500_000...20_000_000).contains(now - last) {
                speed = (dx * dx + dy * dy).squareRoot() * 1_000_000 / Float(now - last)
            }
            previousSend = now
        }
        // Only use a calibrated event curve when at least six of the last
        // eight reports cover one move. Fractional input keeps the stroke model.
        let byEvent = isolated.nonzeroBitCount >= 6 && dx.rounded() == dx && dy.rounded() == dy
            && eventGain?.calibrated == true
        let fitted = stable && source == .raw && !byEvent ? blockFit?.scale(speed) : nil
        let scale = fitted ?? (byEvent ? eventGain?.scale(speed: hypot(dx, dy)) : gain?.scale(speed: speed)) ?? 1
        guard !host.isJump(dx: dx * scale, dy: dy * scale) else {
            suspend(through: motion)
            return
        }
        var delta = Delta(motion: motion, sent: now, dx: dx, dy: dy, speed: speed, scale: scale)
        // Continue from the visible point so a tiny first step after a pause
        // cannot be reversed by a previously suppressed rounding adjustment.
        if let restingPoint { projection?.displayed = restingPoint }
        restingPoint = nil
        delta.inputNs = inputNs
        if qualityControl {
            if choices.isEmpty {
                choices = Array(repeating: Choice(), count: CursorGain.bandCount)
                choices.append(Choice(motion: CursorQuality(prefersFixed: true)))
            }
            if projection == nil {
                var previous = Projection(host)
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
                if stable {
                    delta.displayFixed = choices[pair.context].fixed(for: pair, at: now)
                    if !byEvent { delta.correction = projection.correction(for: delta) }
                }
            }
            projection?.display(delta)
        }
        pending.append(delta)
    }

    /// nil selects the caller's confirmed host position.
    mutating func position(now: UInt64) -> (x: Float, y: Float)? {
        expire(now: now)
        usingFixed = false
        if let p = held?.point { return (p.x / p.width, p.y / p.height) }
        guard var point = host, !pending.isEmpty else { return nil }
        if qualityControl, let projection, let last = pending.last, !choices.isEmpty {
            if stable {
                usingFixed = last.displayFixed
                let p = restingPoint ?? projection.displayed
                return (p.x / point.width, p.y / point.height)
            }
            let pair = projection.estimate(speed: last.speed)
            usingFixed = !projection.nearEdge && choices[pair.context].fixed(for: pair, at: now)
            let p = usingFixed ? pair.fixed : pair.learned
            return (p.x / point.width, p.y / point.height)
        }
        for delta in pending { point.apply(delta) }
        return (point.x / point.width, point.y / point.height)
    }
}
