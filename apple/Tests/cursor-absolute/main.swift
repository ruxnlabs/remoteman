// swiftc -O apple/Shared/AbsoluteCursor.swift apple/Tests/cursor-absolute/main.swift -o /tmp/cursor-absolute
import Foundation

private let size = CGSize(width: 640, height: 480)
private func start(_ tracked: Bool = true) -> AbsoluteCursor {
    AbsoluteCursor(size: size, host: SIMD2(0.5, 0.5), motion: 7, receivedNs: 1, tracked: tracked)!
}
private func move(_ cursor: inout AbsoluteCursor, _ steps: SIMD2<Double>...) {
    var travel = AbsoluteCursor.Travel(cursor)
    for step in steps { travel.add(step) }
    cursor.move(travel)
}

for invalid: SIMD2<Float> in [SIMD2(-1, 0), SIMD2(.nan, 0), SIMD2(0, .infinity), SIMD2(0, 1)] {
    precondition(AbsoluteCursor(size: size, host: invalid, motion: nil, receivedNs: nil, tracked: false) == nil)
}
precondition(AbsoluteCursor(size: CGSize(width: 0, height: 0), host: .zero, motion: nil, receivedNs: nil, tracked: false) == nil)
for width in [1, 2, 640, 1920, 2232, 3440, 3840, 4096, 7680] {
    let size = CGSize(width: Double(width), height: Double(width))
    for x in 0..<width {
        let pixel = SIMD2(x, width - x - 1)
        let host = SIMD2<Float>(pixel) / Float(width)
        let c = AbsoluteCursor(size: size, host: host, motion: nil, receivedNs: nil, tracked: false)!
        precondition(c.target.display == host && c.target(at: c.target.display) == c.target)
        precondition(SIMD2<Int>(c.target.wire * Float(width)) == pixel)
    }
}
precondition(Int(Float(63.0 / 1920.0) * 1920) == 62)
print("PASS invalid anchors and both axes of every pixel in nine resolutions, including pixel 63 of 1920")

var cursor = start()
let capture = cursor.presentation
let firstAnchor = cursor.anchor
for id: UInt64 in 8...11 {
    move(&cursor, SIMD2(0.75, -0.5))
    cursor.sent(id, at: id * 2)
    cursor.select(cursor.target)
    cursor.confirm(cursor.target.display, motion: id, receivedNs: id * 2 + 1)
}
precondition(cursor.target.pixel == SIMD2(323, 238) && cursor.presentation == capture)
move(&cursor, SIMD2(5000, -5000), SIMD2(-2, 3))
precondition(cursor.target.pixel == SIMD2(637, 3))
move(&cursor, SIMD2(-5000, 5000), SIMD2(1, -1))
precondition(cursor.target.pixel == SIMD2(1, 478))
move(&cursor, SIMD2(-42, 42), SIMD2(42, -42))
precondition(cursor.target.pixel == SIMD2(42, 437))
cursor.select(cursor.target(at: SIMD2(0.5, 0.5))!)
move(&cursor, SIMD2(1, -1))
precondition(cursor.target.pixel == SIMD2(321, 239))
print("PASS subpixels through matching receipts and clicks, clipped reversals within one batch and drag from the chosen pixel")

do {
    let c = start()
    for width: CGFloat in [320, 480, 640, 960, 1280] {
        for sensitivity in [0.5, 0.75, 1, 1.5, 2, 3] {
            var mouse = c
            let gain = mouse.rawPixelsPerCount(pictureWidth: width, sensitivity: sensitivity)
            for _ in 0..<48 { move(&mouse, SIMD2(1, -0.5) * gain) }
            let delta = (mouse.target.pixel - c.target.pixel) * (Double(width) / 640)
            precondition(delta == SIMD2(48, -24) * sensitivity)
        }
    }
    for width: CGFloat? in [nil, 0, -.infinity, .nan] {
        precondition(c.rawPixelsPerCount(pictureWidth: width, sensitivity: 1.5) == 1.5)
    }
    print("PASS constant raw travel in view points across five picture scales, both axes and fractional gain")
}

do {
    var mouse = start()
    let presented = mouse.target
    let frame = (point: presented.display, time: 1.125)
    move(&mouse, SIMD2(18.25, -5))
    let edge = mouse.target
    for logical in [false, true] {
        var pair = mouse
        let expected = logical ? edge : presented
        for _ in 0..<2 {
            let down = pair.buttonTarget(down: true, edge: nil, frame: frame, logicalMode: logical)
            precondition(down.chosen == expected)
            pair.select(down.chosen)
            let up = pair.buttonTarget(down: false, edge: nil, frame: frame, logicalMode: logical)
            precondition(up.chosen == expected && up.shown == nil)
        }
        move(&pair, SIMD2(0.25, 0))
        precondition(pair.target.pixel.x == (logical ? 339 : 320))
    }

    move(&mouse, SIMD2(7, 2))
    let release = mouse.target
    move(&mouse, SIMD2(-3, 0))
    let down = mouse.buttonTarget(down: true, edge: edge, frame: frame, logicalMode: false)
    let compare = mouse.buttonTarget(down: true, edge: edge, frame: frame, logicalMode: true)
    precondition(down.chosen == presented && compare.chosen == edge && compare.shown == presented)
    for logical in [false, true] {
        let up = mouse.buttonTarget(down: false, edge: release, frame: frame, logicalMode: logical)
        precondition(up.chosen == release && up.chosen != mouse.target)
    }
    let row = AbsoluteCursor.PressTiming(event: 1.25, sentNs: 1_262_000_000, click: .max,
        motion: .max - 1, aim: down, raw: true,
        route: .init(path: .early, monitorNs: 1_260_000_001, routeNs: 1_261_000_002),
        rawNs: 1_250_100_000, lockNs: 1_261_000_003, coreEndNs: 1_262_000_004)
    precondition(row.line == "remoteman: cursor absolute event_ns=1250000000 send_ns=1262000000 event_send_ns=12000000"
        + " click=18446744073709551615 motion=18446744073709551614 shown_x=320 shown_y=240"
        + " logical_x=338 logical_y=235 target_x=320 target_y=240 width=640 height=480"
        + " frame_age_ns=125000000 source=raw late=1 mode=presented origin=presented"
        + " raw_ns=1250100000 monitor_ns=1260000001 route_ns=1261000002"
        + " lock_ns=1261000003 core_end_ns=1262000004 path=early")
    let comparison = AbsoluteCursor.PressTiming(event: 1.25, sentNs: 1_262_000_000, click: 2,
                                                motion: 1, aim: compare, raw: false)
    precondition(comparison.line.contains("logical_x=338 logical_y=235 target_x=338 target_y=235"))
    precondition(comparison.line.contains("frame_age_ns=125000000 source=appkit late=1 mode=logical origin=logical"))
    let fallback = mouse.buttonTarget(down: true, edge: nil, frame: nil, logicalMode: false)
    let legacy = AbsoluteCursor.PressTiming(event: 1.25, sentNs: 1_250_000_000, click: 0,
                                            motion: 0, aim: fallback, raw: nil)
    precondition(fallback.chosen == mouse.target && legacy.line.contains("click=0 motion=0 shown_x=na shown_y=na"))
    precondition(legacy.line.hasSuffix("frame_age_ns=na source=na late=0 mode=presented origin=logical"
        + " raw_ns=na monitor_ns=na route_ns=na lock_ns=na core_end_ns=na path=standard"))
    print("PASS presented and logical double click, subpixels, delayed press/release, decimal IDs and timing without feedback")
}

do {
    var same = cursor
    var total = AbsoluteCursor.Travel(cursor)
    for step: SIMD2<Double> in [SIMD2(900, -20), SIMD2(-10, -400), SIMD2(-2, 3.5)] {
        var part = AbsoluteCursor.Travel(cursor)
        part.add(step)
        total.append(part)
        same.move(part)
    }
    var late = start()
    late.replay(from: cursor.target, following: total)
    precondition(late.target == same.target && late.target.pixel == SIMD2(627, 4))
}

cursor.sent(20, at: 100)
cursor.confirm(.zero, motion: 19, receivedNs: 101)
cursor.confirm(.zero, motion: 20, receivedNs: 99)
precondition(cursor.target.pixel == SIMD2(321, 239) && cursor.motion == 20)
cursor.confirm(cursor.target.display, motion: 20, receivedNs: 102)
precondition(cursor.presentation == capture && cursor.anchor == firstAnchor)
cursor.confirm(.zero, motion: 20, receivedNs: 103)
precondition(cursor.target.pixel == .zero && cursor.presentation == capture && cursor.anchor != firstAnchor)
cursor.sent(21, at: 200)
cursor.confirm(SIMD2(0.5, 0.5), motion: nil, receivedNs: 195)
precondition(cursor.target.pixel == .zero)
cursor.confirm(SIMD2(0.5, 0.5), motion: nil, receivedNs: 201)
precondition(cursor.target.pixel == SIMD2(320, 240))
precondition(start().presentation != capture)
print("PASS stale motion IDs, receipt order, external relocation, injection refusal and new capture")

do {
    // The host can publish a motion ID as soon as HID accepts its report.
    // Model GetCursorInfo still seeing the previous pixel at each such wake.
    var mouse = start()
    let capture = mouse.presentation
    let anchor = mouse.anchor
    var previous = mouse.target
    var rewinds = 0
    for i: UInt64 in 1...32 {
        let now = i * 8_000_000
        move(&mouse, SIMD2(3.25, -0.5))
        mouse.sent(7 + i, at: now)
        let sent = mouse.target
        mouse.confirm(previous.display, motion: 7 + i, receivedNs: now + 1_000_000)
        mouse.settle(at: now + 7_000_000)
        if mouse.target != sent { rewinds += 1 }
        previous = sent
    }
    print("HID 125 Hz, 32 moves, one report behind: \(rewinds) rewinds, last target \(previous.pixel), expected (424, 224)")
    guard rewinds == 0, previous.pixel == SIMD2(424, 224), mouse.presentation == capture else { exit(1) }
    mouse.confirm(previous.display, motion: 39, receivedNs: 265_000_000)
    mouse.settle(at: 400_000_000)
    precondition(mouse.target == previous && mouse.presentation == capture)

    // A real clamp or relocation still wins once movement stops.
    move(&mouse, SIMD2(2, 0))
    mouse.sent(40, at: 410_000_000)
    mouse.confirm(.zero, motion: 40, receivedNs: 411_000_000)
    mouse.settle(at: 489_999_999)
    precondition(mouse.target.pixel == SIMD2(426, 224) && mouse.anchor == anchor)
    mouse.settle(at: 490_000_000)
    precondition(mouse.target.pixel == .zero && mouse.presentation == capture && mouse.anchor != anchor)
    print("PASS current ID with delayed HID position, matching final receipt and relocation after rest")
}

do {
    // At a high RTT the first sample of the new motion may already be
    // older than the local settling interval when it reaches the viewer.
    var mouse = start()
    let origin = mouse.target
    move(&mouse, SIMD2(18, -5))
    let sent = mouse.target
    mouse.sent(8, at: 1_000_000)
    mouse.confirm(origin.display, motion: 8, receivedNs: 101_000_000)
    mouse.settle(at: 104_000_000)
    print("HID 100 ms round trip, before next poll: target \(sent.pixel), displayed \(mouse.target.pixel)")
    guard mouse.target == sent else { exit(1) }
    mouse.confirm(sent.display, motion: 8, receivedNs: 105_000_000)
    mouse.settle(at: 300_000_000)
    precondition(mouse.target == sent)
    mouse.confirm(origin.display, motion: 8, receivedNs: 301_000_000)
    precondition(mouse.target == origin)
    print("PASS late first echo, matching follow-up and immediate external relocation after confirmation")
}

do {
    var mouse = start()
    let origin = mouse.target
    move(&mouse, SIMD2(18, -5))
    let sent = mouse.target
    mouse.sent(8, at: 1_000_000)
    mouse.confirm(origin.display, motion: 8, receivedNs: 101_000_000)
    // Drop the correction at 105 ms and its first repeat at 113 ms.
    mouse.settle(at: 136_999_999)
    precondition(mouse.target == sent)
    mouse.confirm(sent.display, motion: 8, receivedNs: 137_000_000)
    mouse.settle(at: 200_000_000)
    precondition(mouse.target == sent)
    // A real clamp must still settle, even if more samples arrive.
    move(&mouse, SIMD2(1, 0))
    mouse.sent(9, at: 201_000_000)
    mouse.confirm(origin.display, motion: 9, receivedNs: 301_000_000)
    mouse.confirm(.zero, motion: 9, receivedNs: 335_000_000)
    mouse.settle(at: 340_999_999)
    precondition(mouse.target.pixel == SIMD2(339, 235))
    mouse.settle(at: 341_000_000)
    precondition(mouse.target.pixel == .zero)
    print("PASS 100 ms round trip with two lost corrections and a bounded wait for an actual clamp")
}

var legacy = start(false)
let origin = legacy.target
move(&legacy, SIMD2(18, 0))
legacy.sent(1, at: 20)
let a = legacy.target
move(&legacy, SIMD2(4, 0))
legacy.sent(2, at: 30)
let b = legacy.target
legacy.confirm(b.display, motion: 7, receivedNs: 40)
legacy.confirm(a.display, motion: 7, receivedNs: 50)
legacy.confirm(origin.display, motion: nil, receivedNs: 60)
legacy.settle(at: 80_000_030)
precondition(legacy.target == b && legacy.motion == nil)
legacy.sent(3, at: 100_000_000)
legacy.confirm(.zero, motion: nil, receivedNs: 100_000_001)
legacy.settle(at: 179_999_999)
precondition(legacy.target == b)
legacy.settle(at: 180_000_000)
precondition(legacy.target.pixel == .zero)
legacy.sent(4, at: 200_000_000)
legacy.confirm(a.display, motion: nil, receivedNs: 200_000_001)
move(&legacy, SIMD2(5, 6))
legacy.sent(5, at: 200_000_002)
legacy.settle(at: 300_000_000)
precondition(legacy.target.pixel == SIMD2(5, 6))
print("PASS legacy echoed targets, delayed initial anchor, quiet interval and cancellation by newer movement")
