// swiftc apple/Shared/{CursorGain,CursorQuality,CursorPrediction}.swift apple/Tests/cursor-shadow/main.swift -o /tmp/cursor-shadow

private func compare(stable: Bool) {
    var plain = CursorPrediction(stable: stable)
    var paired = CursorPrediction(stable: stable, shadow: true)
    func check(_ now: UInt64, _ event: (inout CursorPrediction) -> Void) {
        event(&plain)
        event(&paired)
        let a = plain.position(now: now)
        let b = paired.position(now: now)
        precondition(a?.x.bitPattern == b?.x.bitPattern && a?.y.bitPattern == b?.y.bitPattern)
        precondition(plain.shadowPosition == nil)
        precondition(plain.anchored == paired.anchored && plain.usingFixed == paired.usingFixed)
        precondition(plain.displayedMotion == paired.displayedMotion)
        precondition(plain.displayedInputNs == paired.displayedInputNs)
        precondition(plain.markedClicks == paired.markedClicks)
        precondition(plain.evaluatedClicks == paired.evaluatedClicks)
        precondition(plain.evaluatedMoves == paired.evaluatedMoves)
    }

    var x: Float = 512
    check(0) { $0.confirm(x: x / 2048, y: 0.5, visible: true, motion: 0, width: 2048, height: 1024, now: 0) }
    precondition(paired.displayedMotion == 0 && paired.shadowPosition?.x == x / 2048)
    // Each report spans two different speed bands. Only the block fit can
    // learn from these reports. The first pair establishes the baseline.
    for i: UInt64 in 0..<9 {
        let id = i * 3 + 1
        let t = (i * 2 + 1) * 1_000_000
        check(t) { $0.move(dx: 12, dy: 0, motion: id, now: t, inputNs: t - 100) }
        precondition(paired.displayedMotion == id && paired.displayedInputNs == t - 100)
        let alternative = paired.shadowPosition!
        if i >= 5 {
            precondition(alternative.x * 2048 > x + 24 && alternative.y == 0.5)
            let point = paired.position(now: t)!
            #if CURSOR_ANALYSIS && CURSOR_BLOCK_TRIAL
            precondition(point.x == (stable ? alternative.x : (x + 12) / 2048))
            #else
            precondition(point.x == (x + 12) / 2048)
            #endif
        }
        let end = t + 1_000_000
        check(end) { $0.move(dx: 3, dy: 0, motion: id + 1, now: end) }
        let click = !i.isMultiple(of: 2)
        if click { check(end) { $0.markClick(id: id + 2) } }
        x += 30
        check(end) {
            $0.confirm(x: x / 2048, y: 0.5, visible: true, motion: id + 1, width: 2048, height: 1024, now: end)
        }
        if click {
            check(end) { $0.confirmClick(id: id + 2, motion: id + 1, x: x / 2048, y: 0.5, now: end) }
        }
        precondition(paired.displayedMotion == id + 1 && paired.shadowPosition?.x == x / 2048)
    }
    precondition(paired.evaluatedMoves == 4 && paired.evaluatedClicks == 4)

    // The fitted gain alone turns this step into a jump. Its suspension
    // must not discard the primary's pending motion or its input time.
    check(30_000_000) { $0.move(dx: 144, dy: 0, motion: 28, now: 30_000_000, inputNs: 29_000_000) }
    precondition(paired.shadowPosition == nil)
    #if CURSOR_ANALYSIS && CURSOR_BLOCK_TRIAL
    if stable { return }
    #endif
    precondition(paired.anchored && paired.displayedMotion == 28 && paired.displayedInputNs == 29_000_000)
}

compare(stable: false)
compare(stable: true)
print("PASS identical primary output, timing and votes with an independent fitted shadow")

do {
    var cursor = CursorPrediction(shadow: true)
    cursor.confirm(x: 0.5, y: 0.5, visible: true, motion: 0, width: 1024, height: 512, now: 0)
    cursor.move(dx: 3, dy: 0, motion: 1, now: 1_000_000)
    cursor.move(dx: 7, dy: 0, motion: 3, now: 2_000_000)
    cursor.confirm(x: 516.0 / 1024, y: 0.5, visible: true, motion: 1, width: 1024, height: 512, now: 6_000_000)
    // The one-pixel adjustment waits at rest, then the point is held.
    for now: UInt64 in [6_000_000, 82_000_000, 161_999_999] {
        let p = cursor.position(now: now)!
        precondition(p.x * 1024 == 522 && cursor.shadowPosition?.x == p.x && cursor.displayedMotion == 3)
    }
    precondition(cursor.position(now: 162_000_000) == nil)
    precondition(cursor.displayedMotion == nil && cursor.shadowPosition == nil)
    cursor.confirm(x: 0.5, y: 0.5, visible: true, motion: 3, width: 1024, height: 512, now: 163_000_000)
    cursor.reset()
    precondition(cursor.displayedMotion == nil && cursor.shadowPosition == nil)
    cursor.confirm(x: 0.5, y: 0.5, visible: true, motion: 0, width: 1024, height: 512, now: 0)
    precondition(cursor.displayedMotion == 0 && cursor.shadowPosition?.x == 0.5)
    cursor.confirm(x: 0.5, y: 0.5, visible: false, motion: 0, width: 1024, height: 512, now: 1)
    precondition(cursor.displayedMotion == nil && cursor.shadowPosition == nil)
    print("PASS resting, held, expired and reset positions retain only valid motion IDs")
}
