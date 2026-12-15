// swiftc apple/Shared/{CursorGain,CursorQuality,CursorPrediction}.swift apple/Tests/cursor-prediction/main.swift -o /tmp/cursor-prediction
import Foundation

// Test inputs and assertions use Windows pixels and synthetic milliseconds.
private extension CursorPrediction {
    mutating func report(_ id: UInt64?, _ x: Float, _ y: Float, at ms: UInt64,
                         visible: Bool = true, width: Int = 1000, height: Int = 500) {
        confirm(x: x / Float(max(1, width)), y: y / Float(max(1, height)), visible: visible,
                motion: id, width: width, height: height, now: ms * 1_000_000)
    }

    mutating func send(_ id: UInt64, _ dx: Float, _ dy: Float, at ms: UInt64) {
        move(dx: dx, dy: dy, motion: id, now: ms * 1_000_000)
    }

    mutating func expect(_ x: Float, _ y: Float, at ms: UInt64, width: Int = 1000, line: UInt = #line) {
        let p = position(now: ms * 1_000_000)
        guard let p, abs(p.x * Float(width) - x) < 0.001, abs(p.y * 500 - y) < 0.001 else {
            fatalError("line \(line): expected (\(x), \(y)) pixels, got \(String(describing: p)) normalized")
        }
    }

    mutating func expectHost(at ms: UInt64, line: UInt = #line) {
        precondition(position(now: ms * 1_000_000) == nil, "line \(line): expected host fallback")
    }
}

do {
    var cursor = CursorPrediction()
    cursor.report(0, 100, 200, at: 0)
    // One delta every 4 ms. Host reports lag by three deltas. The synthetic
    // click only samples the display. It never submits motion to the model.
    var click: (x: Float, y: Float)?
    let ids: [UInt64] = [0, 1, 2, 3, 4, 6, 7, 8, 9]
    let path: [(Float, Float)] = [(100, 200), (110, 198), (120, 196), (130, 194), (140, 192),
                                  (130, 194), (120, 196), (110, 198), (100, 200)]
    for i in 1...11 {
        let ms = UInt64(i * 4)
        if i < path.count {
            cursor.send(ids[i], path[i].0 - path[i - 1].0, path[i].1 - path[i - 1].1, at: ms)
        }
        if i >= 3 {
            let j = i - 3
            cursor.report(ids[j], path[j].0, path[j].1, at: ms)
            if j == 4 {
                guard let click else { fatalError("missing click sample") }
                precondition(abs(click.x * 1000 - path[j].0) < 0.001)
                precondition(abs(click.y * 500 - path[j].1) < 0.001)
            }
        }
        if i == 11 {
            cursor.expectHost(at: ms)
        } else {
            let point = path[min(i, path.count - 1)]
            cursor.expect(point.0, point.1, at: ms)
        }
        if i == 4 {
            click = cursor.position(now: (ms + 1) * 1_000_000) // button down
            cursor.expect(140, 192, at: ms + 3) // button up
        }
    }
    print("PASS 1:1 motion with 12 ms feedback delay, click at reversal, final acknowledgement")
}

do {
    var cursor = CursorPrediction()
    cursor.report(0, 300, 100, at: 0)
    cursor.send(1, 10, 4, at: 1)
    cursor.send(7, -3, 1, at: 2)
    cursor.report(1, 320, 108, at: 3) // Windows moved twice as far.
    cursor.expect(317, 109, at: 3)
    cursor.send(7, -3, 1, at: 4)
    cursor.report(1, 320, 108, at: 5)
    cursor.report(0, 300, 100, at: 6)
    cursor.expect(317, 109, at: 6)
    cursor.report(7, 314, 110, at: 7)
    cursor.send(7, -3, 1, at: 8)
    cursor.expectHost(at: 8)
    cursor.send(10, 0.5, -0.5, at: 9)
    cursor.expect(314.5, 109.5, at: 10)
    print("PASS host speed correction, sparse IDs, duplicate and stale feedback, fractional deltas")
}

do {
    var cursor = CursorPrediction()
    cursor.report(0, 996, 3, at: 0)
    cursor.send(1, 20, -20, at: 1)
    cursor.expect(999, 0, at: 1)
    cursor.send(2, -2, 2, at: 2)
    cursor.expect(997, 2, at: 2)
    cursor.report(1, 999, 0, at: 3)
    cursor.expect(997, 2, at: 3)
    cursor.report(2, 1, 498, at: 4)
    cursor.send(3, -20, 20, at: 5)
    cursor.send(4, 2, -2, at: 6)
    cursor.expect(2, 497, at: 6)
    print("PASS clipping and immediate reversal on all four edges")
}

do {
    var cursor = CursorPrediction()
    cursor.report(nil, 100, 100, at: 0)
    cursor.send(1, 1, 1, at: 1)
    cursor.expectHost(at: 1)
    cursor.report(1, 100, 100, at: 2)
    cursor.send(2, 1, 1, at: 3)
    cursor.report(2, 101, 101, at: 4, visible: false)
    cursor.report(1, 100, 100, at: 5) // A stale report cannot undo the hide.
    cursor.send(3, 5, 5, at: 5)
    cursor.expectHost(at: 5)
    cursor.report(3, 50, 50, at: 6)
    cursor.send(4, 1, 1, at: 7)
    cursor.expect(51, 51, at: 7)
    cursor.report(3, 100, 50, at: 8, width: 2000)
    cursor.expectHost(at: 8)
    cursor.send(5, 4, 0, at: 9)
    cursor.expect(104, 50, at: 9, width: 2000)
    cursor.reset()
    cursor.send(6, 4, 0, at: 10)
    cursor.expectHost(at: 10)
    cursor.report(0, 100, 100, at: 11)
    cursor.send(1, 3, 0, at: 12)
    cursor.expect(103, 100, at: 12)
    print("PASS legacy host, hide, redisplay, resize, cancellation and restart with fresh IDs")
}

do {
    var cursor = CursorPrediction()
    cursor.report(0, 100, 100, at: 0)
    cursor.send(1, 150, 0, at: 1)
    cursor.send(2, 150, 0, at: 2)
    cursor.send(3, 10, 0, at: 3)
    cursor.report(2, 400, 100, at: 4)
    cursor.expect(410, 100, at: 4)
    cursor.report(2, 900, 100, at: 5)
    cursor.expectHost(at: 5)
    cursor.send(4, 1, 0, at: 6)
    cursor.expect(901, 100, at: 6)
    cursor.send(5, -800, 0, at: 7)
    cursor.expectHost(at: 7)
    cursor.report(5, 101, 100, at: 8)
    cursor.send(6, .infinity, 0, at: 9)
    cursor.expectHost(at: 9)
    for x: Float in [.nan, -1, 1001] {
        cursor.report(6, 100, 100, at: 10)
        cursor.send(7, 1, 1, at: 10)
        cursor.report(6, x, 100, at: 10)
        cursor.expectHost(at: 10)
    }
    cursor.report(7, 0, 100, at: 11, width: 0)
    cursor.send(8, 1, 1, at: 12)
    cursor.expectHost(at: 12)
    print("PASS fast acknowledged movement, warp, large delta and invalid values")
}

do {
    var cursor = CursorPrediction()
    cursor.report(0, 100, 100, at: 0)
    cursor.send(1, 2, 3, at: 1000) // An idle host sends no updates.
    cursor.send(2, 4, 5, at: 1070)
    cursor.report(0, 100, 100, at: 1079)
    cursor.expect(106, 108, at: 1079)
    cursor.expect(106, 108, at: 1080)
    precondition(!cursor.anchored)
    var outage = cursor
    outage.expect(106, 108, at: 1159)
    outage.expectHost(at: 1160)
    var hidden = cursor
    hidden.report(2, 106, 108, at: 1081, visible: false)
    hidden.expectHost(at: 1081)
    cursor.report(1, 102, 103, at: 1081)
    cursor.send(3, 1, 1, at: 1082)
    cursor.expect(106, 108, at: 1082)
    cursor.report(2, 106, 108, at: 1083)
    cursor.send(4, 1, 2, at: 1084)
    cursor.expect(107, 110, at: 1084)
    cursor.report(2, 106, 108, at: 1200)
    cursor.expect(107, 110, at: 1200)
    cursor.report(4, 108, 111, at: 1201)
    for id: UInt64 in 5...261 { cursor.send(id, 1, 0, at: 1202) }
    cursor.expectHost(at: 1202)
    cursor.report(261, 365, 111, at: 1203)
    cursor.send(262, 1, 0, at: 1204)
    cursor.expect(366, 111, at: 1204)
    print("PASS idle start, 80 ms timeout, late feedback, 256-entry limit and recovery")
}

do {
    var gain = CursorGain()
    func observe(_ x: Float, y: Float = 0) {
        gain.observe(dx: 10, dy: 0, actualX: x, actualY: y, speed: 10)
    }
    for _ in 0..<3 { observe(20) }
    precondition(gain.scale(speed: 10) == 1)
    observe(20)
    precondition(gain.scale(speed: 10) == 2 && gain.scale(speed: 2) == 1)
    for _ in 0..<8 {
        observe(-10)
        observe(10, y: 7)
        observe(100)
        observe(.nan)
    }
    observe(5)
    precondition(gain.scale(speed: 10) == 2)
    for _ in 0..<4 { observe(10) }
    precondition(gain.scale(speed: 10) == 1)
    for _ in 0..<4 { observe(5) }
    precondition(gain.scale(speed: 10) == 0.5)
    for _ in 0..<3 { observe(20); observe(10) }
    precondition(gain.scale(speed: 10) == 1)
    print("PASS unknown band, four-sample warmup, outliers, relearning and contradictory evidence")
}

do {
    var cursor = CursorPrediction()
    cursor.report(0, 100, 100, at: 0)
    for i: UInt64 in 1...4 {
        cursor.send(i, 10, 0, at: i)
        cursor.report(i, 100 + Float(i) * 20, 100, at: i)
    }
    cursor.send(5, 10, 0, at: 5)
    cursor.expect(190, 100, at: 5) // First report was only a baseline.
    cursor.send(6, 10, 0, at: 6)
    cursor.report(5, 200, 100, at: 6)
    cursor.expect(210, 100, at: 6) // Do not change the estimate of step 6 retroactively.
    cursor.send(7, 0, 10, at: 7)
    cursor.expect(210, 120, at: 7)
    var alternate = cursor
    alternate.move(dx: 10, dy: 0, motion: 8, now: 8_000_000, source: .appKit)
    alternate.expect(220, 120, at: 8)
    alternate.report(8, 230, 120, at: 9)
    alternate.move(dx: 10, dy: 0, motion: 9, now: 9_000_000, source: .appKit)
    alternate.expect(240, 120, at: 9)
    cursor.report(7, 220, 120, at: 8)
    for mode in ["hide", "timeout", "warp", "resize", "reset"] {
        var c = cursor
        switch mode {
        case "hide": c.report(7, 220, 120, at: 9, visible: false)
        case "timeout":
            c.send(8, 10, 0, at: 9)
            let p = c.position(now: 9_000_000)!
            let held = c.position(now: 89_000_000)!
            precondition(!c.anchored && p == held)
        case "warp": c.report(7, 700, 120, at: 9)
        case "resize": c.report(7, 220, 120, at: 9, width: 2000)
        default: c.reset()
        }
        c.report(8, 220, 120, at: 90)
        c.send(9, 10, 0, at: 91)
        c.send(10, 10, 0, at: 92)
        c.expect(240, 120, at: 92)
    }
    print("PASS fresh capture baseline, frozen pending steps, source switch and learned-state resets")
}

do {
    var cursor = CursorPrediction()
    cursor.report(0, 250, 250, at: 0)
    for i: UInt64 in 1...70 {
        cursor.send(i, 0.5, 0, at: i)
        cursor.report(i, 250 + Float(i / 4), 250, at: i)
    }
    cursor.send(71, 0.5, 0, at: 71)
    cursor.expect(267.25, 250, at: 71)
    print("PASS subpixel accumulation with quantized single-movement feedback")
}

do {
    var gain = CursorGain()
    for _ in 0..<4 {
        gain.observe(dx: 6, dy: 8, actualX: 3, actualY: 4, speed: 2)
        gain.observe(dx: -6, dy: -8, actualX: -12, actualY: -16, speed: 8)
    }
    precondition(gain.scale(speed: 5) == 1.25)
    precondition(gain.scale(speed: 0.1) == 1 && gain.scale(speed: 25) == 1)
    print("PASS diagonal projection and interpolation between two known speeds")
}

do {
    // A turn hidden inside a coalesced report must never be treated as
    // evidence of a stable higher gain on the net movement.
    var cursor = CursorPrediction()
    cursor.report(0, 100, 100, at: 0)
    for i: UInt64 in 0..<10 {
        let id = i * 3 + 1
        cursor.send(id, 8, 0, at: id)
        cursor.send(id + 1, -8, 0, at: id + 1)
        cursor.send(id + 2, 8, 0, at: id + 2)
        cursor.report(id + 2, 100 + Float(i + 1) * 16, 100, at: id + 2)
    }
    cursor.send(31, 8, 0, at: 31)
    cursor.expect(268, 100, at: 31)
    print("PASS a coalesced reversal never trains a spurious gain")
}

do {
    var quality = CursorQuality()
    quality.observe(fixedError: 0, adaptiveError: .greatestFiniteMagnitude)
    for _ in 0..<10 {
        quality.observe(fixedError: 0, adaptiveError: 0.1)
        quality.observe(fixedError: 0, adaptiveError: 1)
        quality.observe(fixedError: 1, adaptiveError: 0)
    }
    precondition(!quality.prefersFixed)
    quality = CursorQuality()
    for i in 1...5 {
        quality.observe(fixedError: 0.25, adaptiveError: i == 3 ? 0 : 0.5)
        quality.observe(fixedError: -1, adaptiveError: 2)
        quality.observe(fixedError: .nan, adaptiveError: 0)
        precondition(quality.prefersFixed == (i == 5))
    }
    for i in 1...4 {
        quality.observe(fixedError: 0.8, adaptiveError: 0)
        precondition(quality.prefersFixed == (i != 4))
    }
    print("PASS four of five, invalid and alternating samples, small margins and symmetric recovery")
}

private func warmed(stable: Bool = true) -> CursorPrediction {
    var cursor = CursorPrediction(stable: stable)
    cursor.report(0, 100, 100, at: 0)
    for i: UInt64 in 1...6 {
        cursor.send(i, 8, 0, at: i)
        cursor.report(i, 100 + Float(i) * 16, 100, at: i)
    }
    return cursor
}

for clicks in [false, true] {
    var cursor = warmed()
    var x: Float = 196, y: Float = 100
    for i: UInt64 in 7...15 {
        cursor.send(i, 8, 0, at: i)
        let fallback = (11...14).contains(i)
        cursor.expect(x + (fallback ? 8 : 16), y, at: i)
        precondition(cursor.usingFixed == fallback)
        if clicks {
            cursor.markClick()
            cursor.markClick() // A second button on the same ID is not a second vote.
            cursor.expect(x + (fallback ? 8 : 16), y, at: i)
        }
        // A sideways disturbance makes these observations unsuitable for
        // gain fitting. The quality comparison must still reject the old gain.
        x += i <= 10 ? 8 : 16
        if i <= 10 { y += 3 }
        cursor.report(i, x, y, at: i)
        cursor.report(i, x, y, at: i)
        if i == 10 {
            var other = cursor
            other.send(11, 2, 0, at: 11)
            other.expect(x + 2, y, at: 11)
            precondition(!other.usingFixed)
            if clicks {
                var aged = cursor
                aged.send(11, 8, 0, at: 4000)
                aged.report(11, x + 16, y, at: 4000)
                aged.send(12, 8, 0, at: 4001)
                aged.expect(x + 32, y, at: 4001)
                precondition(!aged.usingFixed)
            }
        }
    }
    precondition(cursor.markedClicks == (clicks ? 9 : 0) && cursor.evaluatedClicks == cursor.markedClicks)
    print("PASS fallback and recovery in " + (clicks ? "clicks, including stale veto expiry" : "motion"))
}

do {
    var cursor = warmed()
    let before = cursor.evaluatedMoves
    cursor.send(8, 8, 0, at: 7)
    cursor.markClick()
    cursor.send(10, 8, 0, at: 8)
    cursor.report(10, 228, 100, at: 9)
    cursor.report(8, 212, 100, at: 10)
    cursor.report(10, 228, 100, at: 11)
    cursor.markClick()
    precondition(cursor.markedClicks == 1 && cursor.evaluatedClicks == 0)
    precondition(cursor.evaluatedMoves == before + 1)
    cursor.send(11, 8, 0, at: 12)
    cursor.markClick()
    cursor.move(dx: 2, dy: 0, motion: 12, now: 13_000_000, source: .appKit)
    cursor.report(11, 244, 100, at: 14)
    precondition(cursor.evaluatedClicks == 0)
    cursor.report(12, 246, 100, at: 15)
    cursor.send(13, 8, 0, at: 16)
    cursor.markClick()
    cursor.report(13, 260, 100, at: 100)
    precondition(cursor.evaluatedClicks == 0)
    print("PASS no votes for skipped IDs, duplicate reports, source changes or expired clicks")
}

do {
    var cursor = warmed()
    let before = cursor.evaluatedMoves
    cursor.send(7, 8, 0, at: 7)
    cursor.markClick(id: 8)
    cursor.markClick(id: 8)
    cursor.markClick(id: 10)
    cursor.report(7, 212, 100, at: 8)
    precondition(cursor.evaluatedMoves == before && cursor.evaluatedClicks == 0)
    cursor.send(12, -8, 0, at: 8)
    cursor.report(12, 196, 100, at: 9)
    cursor.send(13, -8, 0, at: 9)
    for id: UInt64 in [10, 8, 8, 99] {
        cursor.confirmClick(id: id, motion: 7, x: 0.212, y: 0.2, now: 10_000_000)
        cursor.expect(180, 100, at: 10)
    }
    precondition(cursor.markedClicks == 2 && cursor.evaluatedClicks == 2)
    print("PASS distinct numbered presses sharing a motion, reversal, no duplicate votes or cursor jumps")
}

do {
    var marked = warmed()
    marked.send(7, 8, 0, at: 7)
    marked.markClick(id: 8)
    for condition in 0...8 {
        var cursor = marked
        switch condition {
        case 0: cursor.report(7, 212, 100, at: 8, visible: false)
        case 1: cursor.report(7, 212, 100, at: 8, width: 900)
        case 2: cursor.move(dx: 4, dy: 0, motion: 9, now: 8_000_000, source: .appKit)
        case 3: cursor.reset()
        case 4: cursor.report(7, 720, 100, at: 8)
        default: break
        }
        cursor.confirmClick(id: 8, motion: condition == 5 ? 9 : 7, x: condition == 6 ? .nan : 0.212,
                            y: 0.2, now: condition == 7 ? 87_000_000 : (condition == 8 ? 6_000_000 : 10_000_000))
        precondition(cursor.evaluatedClicks == 0)
    }
    print("PASS hide, resize, source change, reset, jump, wrong motion, invalid coordinates and stale receipts")
}

do {
    // A transverse disturbance changes the quality vote, not the learned 2x gain.
    // Slow down with three unconfirmed fast moves. A new speed band must not
    // reprice those moves, including after a partial acknowledgement.
    for stable in [false, true] {
        var cursor = warmed(stable: stable)
        for i: UInt64 in 7...10 {
            cursor.send(i, 8, 0, at: i)
            cursor.report(i, 196 + Float(i - 6) * 8, 100 + Float(i - 6) * 3, at: i)
        }
        for i: UInt64 in 11...13 { cursor.send(i, 8, 0, at: i) }
        cursor.expect(252, 112, at: 13)
        cursor.move(dx: 1, dy: 0, motion: 14, now: 14_000_000, inputNs: 13_900_000)
        cursor.expect(stable ? 253 : 277, 112, at: 14)
        precondition(cursor.displayedInputNs == 13_900_000)
        cursor.report(12, 244, 112, at: 15)
        cursor.expect(stable ? 253 : 261, 112, at: 15)
        cursor.report(14, 253, 112, at: 16)
        precondition(cursor.displayedInputNs == nil)
        cursor.expectHost(at: 16)
    }
    print("PASS a one-count correction after a fast sweep moves 25 px in legacy mode and 1 px in stable mode")
}

do {
    var cursor = CursorPrediction()
    cursor.report(0, 100, 100, at: 0)
    var t: UInt64 = 0
    for i: UInt64 in 1...8 {
        t += i.isMultiple(of: 2) ? 1 : 4
        cursor.send(i, 8, 0, at: t)
        cursor.report(i, 100 + Float(i) * 16, 100, at: t)
    }
    cursor.send(9, 8, 0, at: t + 10)
    cursor.expect(244, 100, at: t + 10)
    cursor.reset()
    cursor.report(9, 244, 100, at: t + 11)
    cursor.send(10, 8, 0, at: t + 12)
    cursor.expect(252, 100, at: t + 12)
    print("PASS isolated raw events learn across timer intervals and forget calibration on reset")
}

do {
    var cursor = CursorPrediction(stable: true)
    cursor.report(0, 100, 100, at: 0)
    cursor.send(1, 49, 12, at: 1)
    cursor.markClick(id: 2)
    cursor.expect(149, 112, at: 2)
    precondition(cursor.displayedMotion == 1 && cursor.oldestPendingNs == 1_000_000)
    precondition(cursor.pendingCount == 1 && cursor.modelGapPx == 0)
    // Same motion ID, but the simulated OS query still has the old point.
    cursor.confirmClick(id: 2, motion: 1, x: 0.1, y: 0.2, now: 3_000_000)
    cursor.expect(149, 112, at: 3)
    precondition(cursor.pendingCount == 1)
    cursor.report(1, 149, 112, at: 4)
    precondition(cursor.pendingCount == 0 && cursor.oldestPendingNs == nil && cursor.displayedMotion == 1)
    cursor.expectHost(at: 4)
    var calibrated = warmed()
    calibrated.send(7, 8, 0, at: 7)
    precondition(abs(calibrated.modelGapPx! - 8) < 0.001)
    calibrated.reset()
    precondition(calibrated.modelGapPx == nil)
    print("PASS same-ID click discrepancy does not rebase prediction, pending count and model separation")
}
