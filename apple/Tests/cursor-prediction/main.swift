// Run tools/test-macos-cursor.sh on macOS.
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
    // Past 256 pending moves, the two oldest entries merge instead of suspending (no snap-back).
    precondition(cursor.anchored)
    cursor.expect(365, 111, at: 1202)
    cursor.report(261, 365, 111, at: 1203)
    cursor.send(262, 1, 0, at: 1204)
    cursor.expect(366, 111, at: 1204)
    print("PASS idle start, 80 ms timeout, late feedback, 256-entry merge without snap-back and recovery")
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
        if mode == "timeout" {
            // Transient network timeout pauses tracking without wiping calibrated curves.
            let p = c.position(now: 92_000_000)!
            precondition(p.x * 1000 > 245 && abs(p.y * 500 - 120) < 0.1, "timeout must preserve learned gain, got \(p)")
        } else {
            c.expect(240, 120, at: 92)
        }
    }
    print("PASS fresh capture baseline, frozen pending steps, source switch and learned-state resets")
}

private func warmed() -> CursorPrediction {
    var cursor = CursorPrediction()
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
            if clicks {
                var aged = cursor
                aged.send(11, 8, 0, at: 4000)
                aged.report(11, x + 16, y, at: 4000)
                aged.send(12, 8, 0, at: 4001)
                aged.expect(x + 32, y, at: 4001)
            }
        }
    }
    print("PASS fallback and recovery in " + (clicks ? "clicks, including stale veto expiry" : "motion"))
}

do {
    // The control stream can deliver a press after all the movement it covers.
    var cursor = warmed()
    for i: UInt64 in 0..<4 {
        let motion = 7 + 2 * i
        let ms = 7 + i
        cursor.send(motion, 8, 0, at: ms)
        cursor.markClick(id: motion + 1)
        let x = 196 + Float(i + 1) * 16
        cursor.report(motion, x, 100, at: ms)
        for _ in 0..<2 {
            cursor.confirmClick(id: motion + 1, motion: motion, x: (x - 8) / 1000, y: 0.2, now: ms * 1_000_000)
        }
        cursor.expectHost(at: ms)
        var probe = cursor
        probe.send(motion + 2, 8, 0, at: ms + 1)
        probe.expect(x + (i == 3 ? 8 : 16), 100, at: ms + 1)
    }
    print("PASS numbered receipts after motion, duplicate suppression and no repositioning")
}

do {
    let inbox = CursorInbox()
    precondition(inbox.offer((0.2, 0.5, true, 2)))
    precondition(!inbox.offer((0.2, 0.5, false, 3)))
    precondition(!inbox.offer((0.4, 0.5, true, 4)))
    let update = inbox.take()!
    precondition(update.reset && update.position.visible && update.position.motion == 4)
    precondition(inbox.take() == nil && inbox.offer((0.5, 0.5, true, 5)))
    precondition(inbox.take()?.reset == false)
    let json = Data(#"{"click":11,"motion":9,"x":0.4,"y":0.5}"#.utf8)
    let message = try! JSONSerialization.jsonObject(with: json) as! [String: Any]
    let receipt = CursorClick(message)!
    precondition(receipt.id == 11 && receipt.motion == 9 && receipt.x == 0.4 && receipt.y == 0.5)
    precondition(CursorClick(["click": 9 as UInt64, "motion": 9 as UInt64, "x": 0, "y": 0]) == nil)
    print("PASS coalesced visibility transitions and receipt decoding")
}
