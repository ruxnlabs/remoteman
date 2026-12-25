// Verifies Desktop Variant A (FastDesktopInput), White-Box Windows PointerCurve,
// CursorPrediction bugfixes (speed!=0 on bursts, wide gain range, subpixel remainder,
// adaptive RTT timeout preserving learned curves) and Metal VSync-deadline coalescing.
import CoreGraphics
import Foundation
import simd

// MARK: 1. FastDesktopInput geometry & deduplication (Desktop Variant A)

do {
    let frame = CGRect(x: 100, y: 200, width: 1000, height: 500)
    let video = CGSize(width: 2000, height: 1000)
    let stats = CGRect(x: 900, y: 200, width: 200, height: 100)

    // Top-left pixel (0, 0) -> cell center (0.5/2000, 0.5/1000).
    let tl = FastDesktopInput.pixelWire(at: CGPoint(x: 100, y: 200), in: frame, videoSize: video, excluded: [stats])!
    precondition(abs(tl.x - Float(0.5 / 2000.0)) < 1e-6 && abs(tl.y - Float(0.5 / 1000.0)) < 1e-6)

    // Midpoint (500/1000, 250/500) -> pixel (1000, 500) -> cell center (1000.5/2000, 500.5/1000).
    let mid = FastDesktopInput.pixelWire(at: CGPoint(x: 600, y: 450), in: frame, videoSize: video, excluded: [stats])!
    precondition(abs(mid.x - Float(1000.5 / 2000.0)) < 1e-6 && abs(mid.y - Float(500.5 / 1000.0)) < 1e-6)

    // Excluded local statistics card rejects non-clamped moves/clicks.
    precondition(FastDesktopInput.pixelWire(at: CGPoint(x: 950, y: 220), in: frame, videoSize: video, excluded: [stats]) == nil)
    // Clamped drag outside the frame lands on the exact edge pixel cell center.
    let edge = FastDesktopInput.pixelWire(at: CGPoint(x: 1500, y: 900), in: frame, videoSize: video, clamp: true)!
    precondition(abs(edge.x - Float(1999.5 / 2000.0)) < 1e-6 && abs(edge.y - Float(999.5 / 1000.0)) < 1e-6)

    // End-to-end chronological ordering of Shift + Move + Click + Drag + Release on the fast path.
    let fast = FastDesktopInput()
    var log: [String] = []
    fast.update { snap in
        snap.active = true
        snap.capturing = false
        snap.captureOnClick = false
        snap.canSendPointer = true
        snap.canSendKeys = true
        snap.supportsTrackedAbsolute = true
        snap.supportsButtonAt = true
        snap.displayIndex = 0
        snap.hostOS = "windows"
        snap.videoCGFrame = frame
        snap.videoSize = video
        snap.excludedCGFrames = [stats]
        snap.sendMove = { wire, _, tracked in
            log.append("move:\(Int(floor(Double(wire.x) * 2000))),\(Int(floor(Double(wire.y) * 1000))):\(tracked ? 1 : 0)")
        }
        snap.sendButtonAt = { wire, btn, down, _, atomic in
            log.append("btn:\(btn):\(down ? "d" : "u"):\(Int(floor(Double(wire.x) * 2000))),\(Int(floor(Double(wire.y) * 1000))):\(atomic ? 1 : 0)")
        }
        snap.sendKey = { usage, down, _ in
            log.append("key:\(String(format: "0x%02X", usage)):\(down ? "d" : "u")")
        }
    }

    // Left Shift down (mac keyCode 56 -> HID 0xE1, mask 0x2)
    fast.handleFlags(code: 56, flags: 0x2, timestampNs: 1_000_000_000)
    // Move to (600, 450) -> host pixel (1000, 500)
    fast.handleMove(location: CGPoint(x: 600, y: 450), timestampNs: 1_001_000_000)
    // Duplicate move on the same host pixel must not emit redundant traffic.
    fast.handleMove(location: CGPoint(x: 600.1, y: 450.1), timestampNs: 1_001_500_000)
    // Atomic left button down at (600, 450)
    fast.handleButton(0, down: true, location: CGPoint(x: 600, y: 450), timestampNs: 1_002_000_000)
    // Drag outside video frame still clamps and emits move + release
    fast.handleMove(location: CGPoint(x: 1500, y: 450), timestampNs: 1_003_000_000)
    fast.handleButton(0, down: false, location: CGPoint(x: 1500, y: 450), timestampNs: 1_004_000_000)
    // Left Shift up
    fast.handleFlags(code: 56, flags: 0x0, timestampNs: 1_005_000_000)

    let expected = [
        "key:0xE1:d",
        "move:1000,500:1",
        "btn:0:d:1000,500:1",
        "move:1999,500:1",
        "btn:0:u:1999,500:1",
        "key:0xE1:u",
    ]
    precondition(log == expected, "unexpected fast input order: \(log)")
    // AppKit fallback sees the same timestamps as already handled (deduplicated).
    precondition(fast.wasMoveHandled(at: 1.003))
    precondition(fast.consumeHandledButton(0, down: true, at: 1.002))
    precondition(!fast.consumeHandledButton(0, down: true, at: 1.002))
    precondition(fast.consumeHandledKey(usage: 0xE1, down: true, at: 1.000))

    // Held keys/buttons are cleanly released on focus loss.
    fast.handleKey(code: 0, down: true, isRepeat: false, flags: 0, timestampNs: 2_000_000_000) // 'A' = 0x04
    fast.handleButton(1, down: true, location: CGPoint(x: 600, y: 450), timestampNs: 2_001_000_000)
    var releasedButtons: [UInt8] = []
    var releasedKeys: [UInt16] = []
    fast.releaseHeld(sendButton: { releasedButtons.append($0) }, sendKey: { releasedKeys.append($0) })
    precondition(releasedButtons == [1] && releasedKeys == [0x04])

    // Linux hosts get the exact same DirectWire absolute/buttonAt and PC key mapping path.
    var linuxLog: [String] = []
    let linuxFast = FastDesktopInput()
    linuxFast.update { snap in
        snap.active = true
        snap.capturing = false
        snap.captureOnClick = false
        snap.canSendPointer = true
        snap.canSendKeys = true
        snap.supportsTrackedAbsolute = true
        snap.supportsButtonAt = true
        snap.displayIndex = 0
        snap.hostOS = "linux"
        snap.commandSendsCtrl = true
        snap.videoCGFrame = frame
        snap.videoSize = video
        snap.excludedCGFrames = [stats]
        snap.sendMove = { wire, _, tracked in
            linuxLog.append("move:\(Int(floor(Double(wire.x) * 2000))),\(Int(floor(Double(wire.y) * 1000))):\(tracked ? 1 : 0)")
        }
        snap.sendButtonAt = { wire, btn, down, _, atomic in
            linuxLog.append("btn:\(btn):\(down ? "d" : "u"):\(Int(floor(Double(wire.x) * 2000))),\(Int(floor(Double(wire.y) * 1000))):\(atomic ? 1 : 0)")
        }
        snap.sendKey = { usage, down, _ in
            linuxLog.append("key:\(String(format: "0x%02X", usage)):\(down ? "d" : "u")")
        }
    }
    // Left Command (keyCode 55, mask 0x8) maps to Left Ctrl (0xE0) on Linux when commandSendsCtrl is set.
    linuxFast.handleFlags(code: 55, flags: 0x8, timestampNs: 3_000_000_000)
    linuxFast.handleMove(location: CGPoint(x: 600, y: 450), timestampNs: 3_001_000_000)
    linuxFast.handleButton(0, down: true, location: CGPoint(x: 600, y: 450), timestampNs: 3_002_000_000)
    linuxFast.handleButton(0, down: false, location: CGPoint(x: 600, y: 450), timestampNs: 3_003_000_000)
    linuxFast.handleFlags(code: 55, flags: 0x0, timestampNs: 3_004_000_000)
    let linuxExpected = [
        "key:0xE0:d",
        "move:1000,500:1",
        "btn:0:d:1000,500:1",
        "btn:0:u:1000,500:1",
        "key:0xE0:u",
    ]
    precondition(linuxLog == linuxExpected, "unexpected linux fast input log: \(linuxLog)")
    print("PASS FastDesktopInput geometry, ordering, deduplication and cleanup")
}

// MARK: 2. White-Box Windows PointerCurve (zero cold start, wide gains, EPP + trim, subpixel remainder)

do {
    // 2a. Linear slider 20/20 = 3.5x (outside old [0.5, 2.5] clamp): exact from move #1!
    let curve35 = CursorPrediction.PointerCurve(speed: 20, accel: 0)
    precondition(abs(curve35.linearSensitivity - 3.5) < 1e-5)
    var pred = CursorPrediction()
    pred.setPointerCurve(curve35)
    let w = 4000, h = 2000
    pred.confirm(x: 0.5, y: 0.5, visible: true, motion: 0, width: w, height: h, now: 0)
    pred.move(dx: 10, dy: -4, motion: 1, now: 1_000_000, source: .raw, inputNs: 1_000_000)
    let p = pred.position(now: 1_000_000)!
    let px = p.x * Float(w), py = p.y * Float(h)
    precondition(abs(px - 2035.0) < 0.05 && abs(py - 986.0) < 0.05, "expected (2035, 986), got (\(px), \(py))")

    // 2b. Linear slow precision slider 4/20 = 0.25x (outside old [0.5, 2.5] clamp) + subpixel remainder!
    let curve025 = CursorPrediction.PointerCurve(speed: 4, accel: 0)
    precondition(abs(curve025.linearSensitivity - 0.25) < 1e-5)
    var slow = CursorPrediction()
    slow.setPointerCurve(curve025)
    slow.confirm(x: 0.5, y: 0.5, visible: true, motion: 0, width: w, height: h, now: 0)
    var winX: Double = 2000.0
    var winRem: Double = 0.0
    for i in 1...16 {
        let t = UInt64(i) * 1_000_000
        slow.move(dx: 1, dy: 0, motion: UInt64(i), now: t, source: .raw, inputNs: t)
        winRem += 0.25
        let step = floor(winRem)
        winX += step
        winRem -= step
        let cur = slow.position(now: t)!
        let err = abs(Double(cur.x * Float(w)) - (winX + winRem))
        precondition(err < 0.51, "subpixel error too large at step \(i): \(err)")
        slow.confirm(x: Float(winX / Double(w)), y: 0.5, visible: true, motion: UInt64(i), width: w, height: h, now: t)
    }

    // 2c. Windows EPP SmoothMouseX/YCurve parsed from JSON message + residual trim convergence.
    let msg: [String: Any] = [
        "t": "pointer_curve",
        "speed": 10,
        "threshold1": 6,
        "threshold2": 10,
        "accel": 1,
        "dpi": 144,
        "refresh": 240,
        "smooth_x": [0.0, 0.43, 1.25, 3.86, 40.0],
        "smooth_y": [0.0, 1.37, 5.30, 24.30, 568.0],
    ]
    let epp = CursorPrediction.PointerCurve(msg)!
    let sSlow = epp.scale(dx: 1, dy: 0)
    let sFast = epp.scale(dx: 30, dy: 0)
    precondition(sFast > sSlow * 2.0, "EPP curve must accelerate with count size (slow=\(sSlow), fast=\(sFast))")

    // 2d. Stale linear PointerCurve (reports 1.0x while host moves at 2.25x) converges via curveTrim.
    var stale = CursorPrediction()
    stale.setPointerCurve(CursorPrediction.PointerCurve(speed: 10, accel: 0))
    stale.confirm(x: 0.5, y: 0.5, visible: true, motion: 0, width: w, height: h, now: 0)
    var staleHostX: Double = 2000.0
    for i in 1...12 {
        let t = UInt64(i) * 1_000_000
        stale.move(dx: 10, dy: 0, motion: UInt64(i), now: t, source: .raw, inputNs: t)
        staleHostX += 22.5
        stale.confirm(x: Float(staleHostX / Double(w)), y: 0.5, visible: true, motion: UInt64(i), width: w, height: h, now: t)
    }
    let tFinal: UInt64 = 13_000_000
    stale.move(dx: 10, dy: 0, motion: 13, now: tFinal, source: .raw, inputNs: tFinal)
    let stalePredDx = Double(stale.position(now: tFinal)!.x) * Double(w) - staleHostX
    precondition(abs(stalePredDx - 22.5) <= 22.5 * 0.15, "stale linear curveTrim should converge near 22.5 px, got \(stalePredDx)")
    print("PASS White-Box PointerCurve linear 0.25x/3.5x, subpixel remainder, stale trim and EPP curve")
}

// MARK: 3. CursorPrediction bugfix regressions (burst speed, adaptive RTT timeout, no amnesia)

do {
    var pred = CursorPrediction()
    let w = 4000, h = 2000
    pred.confirm(x: 0.5, y: 0.5, visible: true, motion: 0, width: w, height: h, now: 0)
    // Simulate a 4x desktop (previously rejected by [0.5, 2.5] clamp) using black-box learning only.
    var hostX: Float = 2000
    var t: UInt64 = 0
    for i in 1...40 {
        t += 1_000_000
        let dx: Float = 6
        pred.move(dx: dx, dy: 0, motion: UInt64(i), now: t, source: .raw, inputNs: t)
        hostX += dx * 4.0
        if i % 2 == 0 {
            pred.confirm(x: hostX / Float(w), y: 0.5, visible: true, motion: UInt64(i), width: w, height: h, now: t)
        }
    }
    // Now deliver a burst with 50 us spacing (like edge.following after a click fence):
    // speed must NOT collapse to 0!
    t += 50_000
    pred.move(dx: 6, dy: 0, motion: 41, now: t, source: .raw, inputNs: t)
    let pBurst = pred.position(now: t)!
    let deltaPx = pBurst.x * Float(w) - hostX
    precondition(deltaPx > 18.0 && deltaPx < 28.0, "expected ~24 px (4x learned gain) during burst, got \(deltaPx)")

    // Adaptive RTT timeout: on a 120 ms RTT link, 150 ms without ACK must NOT expire!
    pred.setRoundTripNs(120_000_000)
    let pMid = pred.position(now: t + 150_000_000)
    precondition(pMid != nil && pred.anchored, "150 ms must not expire with 120 ms RTT")

    // After genuine timeout (500 ms), tracking pauses but calibrated curves MUST survive re-anchor!
    _ = pred.position(now: t + 600_000_000)
    precondition(!pred.anchored)
    let resumeT = t + 700_000_000
    pred.confirm(x: hostX / Float(w), y: 0.5, visible: true, motion: 41, width: w, height: h, now: resumeT)
    pred.move(dx: 6, dy: 0, motion: 42, now: resumeT + 1_000_000, source: .raw, inputNs: resumeT + 1_000_000)
    let pAfter = pred.position(now: resumeT + 1_000_000)!
    let deltaAfter = pAfter.x * Float(w) - hostX
    precondition(deltaAfter > 18.0 && deltaAfter < 28.0, "calibrated 4x gain lost after timeout: got \(deltaAfter)")
    print("PASS CursorPrediction 4x wide gain, burst speed retention and adaptive timeout without amnesia")
}

// MARK: 4. WAN RTT-adaptive mouse coalescing, zero-wait click/key flush, click-receipt RTT scaling & 256+ merge

do {
    // 4a. Coalescing interval tiers match LAN / moderate WAN / higher WAN spec.
    precondition(FastDesktopInput.moveCoalesceNs(forRttUs: 0) == 0)
    precondition(FastDesktopInput.moveCoalesceNs(forRttUs: 7_999) == 0)
    precondition(FastDesktopInput.moveCoalesceNs(forRttUs: 8_000) == 2_000_000)
    precondition(FastDesktopInput.moveCoalesceNs(forRttUs: 19_999) == 2_000_000)
    precondition(FastDesktopInput.moveCoalesceNs(forRttUs: 20_000) == 4_000_000)
    precondition(FastDesktopInput.moveCoalesceNs(forRttUs: 32_000) == 4_000_000)

    let frame = CGRect(x: 0, y: 0, width: 1000, height: 500)
    let video = CGSize(width: 2000, height: 1000)
    let wanFast = FastDesktopInput()
    var log: [String] = []
    wanFast.update { snap in
        snap.active = true
        snap.capturing = false
        snap.captureOnClick = false
        snap.canSendPointer = true
        snap.canSendKeys = true
        snap.supportsTrackedAbsolute = true
        snap.supportsButtonAt = true
        snap.displayIndex = 0
        snap.rttUs = 32_000 // 32 ms WAN -> 4 ms coalescing
        snap.hostOS = "windows"
        snap.videoCGFrame = frame
        snap.videoSize = video
        snap.sendMove = { wire, _, _ in
            log.append("move:\(Int(floor(Double(wire.x) * 2000))),\(Int(floor(Double(wire.y) * 1000)))")
        }
        snap.sendButtonAt = { wire, btn, down, _, _ in
            log.append("btn:\(btn):\(down ? "d" : "u"):\(Int(floor(Double(wire.x) * 2000))),\(Int(floor(Double(wire.y) * 1000)))")
        }
        snap.sendKey = { usage, down, _ in
            log.append("key:\(String(format: "0x%02X", usage)):\(down ? "d" : "u")")
        }
    }

    // First move goes immediately; intermediate moves inside 4 ms coalesce; key flushes immediately before key!
    wanFast.handleMove(location: CGPoint(x: 100, y: 100), timestampNs: 10_000_000_000)
    wanFast.handleMove(location: CGPoint(x: 150, y: 100), timestampNs: 10_001_000_000) // coalesced
    wanFast.handleMove(location: CGPoint(x: 200, y: 100), timestampNs: 10_002_000_000) // replaces pending
    precondition(log == ["move:200,200"], "moves inside 4 ms window must coalesce: \(log)")

    // Key press at +2.5 ms must flush pending move (400, 200) IMMEDIATELY before sending the key.
    wanFast.handleKey(code: 12, down: true, isRepeat: false, flags: 0, timestampNs: 10_002_500_000) // 'Q' = 0x14
    precondition(log == ["move:200,200", "move:400,200", "key:0x14:d"], "key must flush coalesced move first: \(log)")

    // Another coalesced move followed immediately by an atomic click sends buttonAt with 0 us wait.
    wanFast.handleMove(location: CGPoint(x: 250, y: 100), timestampNs: 10_003_500_000) // coalesced
    wanFast.handleButton(0, down: true, location: CGPoint(x: 250, y: 100), timestampNs: 10_004_000_000)
    precondition(log.last == "btn:0:d:500,200", "buttonAt must deliver latest position with 0 wait: \(log)")
    wanFast.stop()

    // 4b. CursorPrediction: confirmClick honors RTT-scaled timeoutNs instead of hardcoded 80 ms.
    var lanPred = CursorPrediction()
    lanPred.confirm(x: 0.1, y: 0.2, visible: true, motion: 0, width: 1000, height: 500, now: 0)
    for i: UInt64 in 1...6 {
        lanPred.move(dx: 8, dy: 0, motion: i, now: i * 1_000_000)
        lanPred.confirm(x: (100 + Float(i) * 16) / 1000, y: 0.2, visible: true, motion: i, width: 1000, height: 500, now: i * 1_000_000)
    }
    var wanPred = lanPred
    wanPred.setRoundTripNs(40_000_000) // 40 ms RTT -> timeoutNs = 160 ms
    // Submit 4 bad-prediction clicks whose receipts arrive 120 ms later (> 80 ms LAN, < 160 ms WAN).
    // Space moves 1 ms apart (<= 20 ms) with strictly monotonic timestamps.
    var xHost: Float = 196
    var clickHosts: [Float] = []
    for k: UInt64 in 0..<4 {
        let m = 7 + 2 * k
        let sentMs = 7 + k
        xHost += 16
        clickHosts.append(xHost)
        lanPred.move(dx: 8, dy: 0, motion: m, now: sentMs * 1_000_000)
        lanPred.markClick(id: m + 1)
        lanPred.confirm(x: xHost / 1000, y: 0.2, visible: true, motion: m, width: 1000, height: 500, now: sentMs * 1_000_000)

        wanPred.move(dx: 8, dy: 0, motion: m, now: sentMs * 1_000_000)
        wanPred.markClick(id: m + 1)
        wanPred.confirm(x: xHost / 1000, y: 0.2, visible: true, motion: m, width: 1000, height: 500, now: sentMs * 1_000_000)
    }
    for k: UInt64 in 0..<4 {
        let m = 7 + 2 * k
        let receiptMs = 7 + k + 120
        let cx = clickHosts[Int(k)]
        lanPred.confirmClick(id: m + 1, motion: m, x: (cx - 8) / 1000, y: 0.2, now: receiptMs * 1_000_000)
        wanPred.confirmClick(id: m + 1, motion: m, x: (cx - 8) / 1000, y: 0.2, now: receiptMs * 1_000_000)
    }
    // WAN accepted the 120 ms click receipts and fell back to 1x fixed (+8 px); LAN discarded them (+16 px).
    // Give a 1 ms lead-in move so instantaneous speed is in the same band (~8 px/ms).
    let leadMs: UInt64 = 135
    let probeMs: UInt64 = 136
    lanPred.move(dx: 8, dy: 0, motion: 19, now: leadMs * 1_000_000)
    lanPred.confirm(x: (xHost + 16) / 1000, y: 0.2, visible: true, motion: 19, width: 1000, height: 500, now: leadMs * 1_000_000)
    lanPred.move(dx: 8, dy: 0, motion: 20, now: probeMs * 1_000_000)

    wanPred.move(dx: 8, dy: 0, motion: 19, now: leadMs * 1_000_000)
    wanPred.confirm(x: (xHost + 16) / 1000, y: 0.2, visible: true, motion: 19, width: 1000, height: 500, now: leadMs * 1_000_000)
    wanPred.move(dx: 8, dy: 0, motion: 20, now: probeMs * 1_000_000)

    let lanX = lanPred.position(now: probeMs * 1_000_000)!.x * 1000
    let wanX = wanPred.position(now: probeMs * 1_000_000)!.x * 1000
    precondition(abs(lanX - (xHost + 16 + 16)) < 0.1, "LAN should discard 120 ms stale click receipts, got \(lanX)")
    precondition(abs(wanX - (xHost + 16 + 8)) < 0.1, "WAN (40 ms RTT) should accept 120 ms click receipts, got \(wanX)")

    // 4c. CursorPrediction: 300 pending moves under WAN jitter merge without suspending or snapping back.
    var burst = CursorPrediction()
    burst.setRoundTripNs(40_000_000)
    burst.confirm(x: 0.1, y: 0.5, visible: true, motion: 0, width: 2000, height: 1000, now: 0)
    for id: UInt64 in 1...300 {
        burst.move(dx: 2, dy: 0, motion: id, now: id * 100_000)
    }
    precondition(burst.anchored, "300 pending moves must coalesce oldest entries without suspending")
    let bp = burst.position(now: 30_000_000)!
    precondition(abs(bp.x * 2000 - 800.0) < 0.1, "expected 200 + 300*2 = 800 px, got \(bp.x * 2000)")
    burst.confirm(x: 800.0 / 2000.0, y: 0.5, visible: true, motion: 300, width: 2000, height: 1000, now: 35_000_000)
    precondition(burst.position(now: 35_000_000) == nil && burst.anchored)
    print("PASS WAN coalescing, zero-wait click/key flush, RTT-scaled click receipts and 300-move merge")
}
