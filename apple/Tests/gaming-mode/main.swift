// Run from the repository root with tools/test-macos-gaming.sh.
import Foundation

private final class Session: GamingSession {
    struct Request {
        let decoders: [[String: Any]]?
        let limit: Int?
        let gaming: Bool?
        let displayOverride: (width: Int, height: Int, scale: Float, refresh: Int)?
    }

    var initialDecoders = ["hevc444", "av1", "hevc"]
    var primaryChroma: Int? = 444
    var primaryCodec: String? = "hevc"
    var primaryDepth: Int? = 10
    var primaryHdr = false
    var hostBitrate = 0
    var bitrateLimit = 0
    var preGamingBitrateLimit: Int? { limitBeforeOverride }
    var wanRttUs: UInt64 = 0
    var primarySize: (width: Int, height: Int, refresh: Int)? = (1920, 1080, 60)
    var isGamingMode = false
    var accepts = true
    var requests: [Request] = []
    private var limitBeforeOverride: Int?
    private var sizeBeforeOverride: (width: Int, height: Int, refresh: Int)?

    func configurePicture(
        decoders: [[String: Any]]?,
        temporaryLimit: Int?,
        gaming: Bool?,
        displayOverride: (width: Int, height: Int, scale: Float, refresh: Int)?
    ) -> Bool {
        guard accepts else { return false }
        requests.append(Request(decoders: decoders, limit: temporaryLimit, gaming: gaming, displayOverride: displayOverride))
        if let temporaryLimit {
            if limitBeforeOverride == nil { limitBeforeOverride = bitrateLimit }
            bitrateLimit = temporaryLimit
        } else if let prev = limitBeforeOverride {
            bitrateLimit = prev
            limitBeforeOverride = nil
        } else {
            bitrateLimit = 0
        }
        if let displayOverride {
            if sizeBeforeOverride == nil { sizeBeforeOverride = primarySize }
            primarySize = (displayOverride.width, displayOverride.height, displayOverride.refresh)
        } else if gaming == false, let prev = sizeBeforeOverride {
            primarySize = prev
            sizeBeforeOverride = nil
        }
        return true
    }

    func relaxWanOverride(toLimit: Int) -> Bool {
        guard accepts else { return false }
        var restored: (width: Int, height: Int, scale: Float, refresh: Int)?
        if let prev = sizeBeforeOverride {
            primarySize = prev
            restored = (prev.width, prev.height, 1.0, prev.refresh)
            sizeBeforeOverride = nil
        }
        requests.append(Request(decoders: nil, limit: toLimit, gaming: true, displayOverride: restored))
        bitrateLimit = toLimit
        return true
    }

    var modes: [String]? {
        requests.last?.decoders?.map {
            let codec = $0["codec"] as? String ?? ""
            let chroma = $0["chroma"] as? String ?? ""
            let depth = $0["depth"] as? Int ?? 0
            return "\(codec)/\(chroma)/\(depth)"
        }
    }
}

private var checks = 0
private func check(_ ok: Bool, _ why: String, line: Int = #line) {
    guard ok else { fatalError("line \(line): \(why)") }
    checks += 1
}

let original = ["hevc/444/10", "av1/420/10", "hevc/420/10"]
let sdrGamingOffer = ["av1/420/8", "hevc/420/8", "av1/420/10", "hevc/420/10"]

// 1. LAN 150 Mbps preservation, SDR 8-bit ahead of 10-bit fallback, gaming hints, and restore lifecycle.
do {
    let host = Session()
    host.wanRttUs = 2_000  // LAN (< 8 ms)
    host.primarySize = (2560, 1664, 60)
    var mode = GamingMode()
    check(mode.toggle(host, now: 0) == nil && mode.state == .turningOn && host.isGamingMode, "wait for the host")
    check(host.modes == sdrGamingOffer, "SDR offers 8-bit AV1/HEVC ahead of 10-bit fallbacks")
    check(mode.pendingRestore, "pendingRestore set when changing chroma/depth")
    check(host.requests.last?.limit == 150_000_000, "LAN preserves 150 Mbps ceiling")
    check(host.requests.last?.gaming == true, "sends gaming: true hint")
    check(host.requests.last?.displayOverride == nil, "LAN does not downscale Retina display")
    host.hostBitrate = 75_000_000
    mode.bitrateReported()
    check(mode.update(host, now: 0.1) == nil && mode.state == .turningOn, "bitrate alone is insufficient")
    host.primaryChroma = 420
    host.primaryCodec = "av1"
    host.primaryDepth = 8
    check(mode.update(host, now: 1) == nil && mode.state == .on, "format and rate confirmed")
    host.accepts = false
    check(mode.toggle(host, now: 2) != nil && mode.state == .on && host.isGamingMode, "failed send keeps the mode on")
    host.accepts = true
    check(mode.toggle(host, now: 3) == nil && mode.state == .turningOff && !host.isGamingMode, "restore requested")
    check(host.modes == original && host.requests.last?.limit == nil && host.requests.last?.gaming == false,
          "restore exact hello order, clear ceiling, send gaming: false")
    check(mode.update(host, now: 13) != nil && mode.state == .off && mode.pendingRestore, "timeout keeps the unconfirmed restore")
    check(mode.toggle(host, now: 14) == nil && host.modes == nil, "still 4:2:0 8-bit AV1, no unnecessary restart")
    check(mode.update(host, now: 16) == nil && mode.state == .on, "silent host")
    check(mode.toggle(host, now: 17) == nil && host.modes == original && host.requests.last?.gaming == false,
          "retry the original offer after timeout")
    host.primaryChroma = 444
    host.primaryDepth = 10
    check(mode.update(host, now: 18) == nil && mode.state == .off && !mode.pendingRestore, "restored on confirmation")
}

// 2. M1/M2 (no AV1): SDR offers 8-bit HEVC ahead of 10-bit HEVC fallback; HDR stays 10-bit only.
do {
    let host = Session()
    host.initialDecoders = ["hevc444", "hevc"]
    var mode = GamingMode()
    check(mode.toggle(host, now: 0) == nil && host.modes == ["hevc/420/8", "hevc/420/10"],
          "M1/M2 SDR offers HEVC 8-bit ahead of 10-bit fallback")
    check(host.requests.last?.gaming == true, "gaming hint sent on M1/M2")

    let hdrHost = Session()
    hdrHost.initialDecoders = ["hevc444", "hevc"]
    hdrHost.primaryHdr = true
    var hdrMode = GamingMode()
    check(hdrMode.toggle(hdrHost, now: 0) == nil && hdrHost.modes == ["hevc/420/10"],
          "M1/M2 HDR stays strictly 10-bit")
}

// 3. HDR stays strictly 10-bit (no depth: 8 offered) and restores original 4:4:4 10-bit cleanly.
do {
    let hdrHost = Session()
    hdrHost.primaryHdr = true
    hdrHost.primaryChroma = 444
    hdrHost.primaryDepth = 10
    var mode = GamingMode()
    check(mode.toggle(hdrHost, now: 0) == nil && mode.state == .turningOn, "HDR Gaming Mode turns on")
    check(hdrHost.modes == ["av1/420/10", "hevc/420/10"], "HDR offers 10-bit AV1/HEVC only, never 8-bit")
    hdrHost.primaryChroma = 420
    hdrHost.primaryCodec = "av1"
    check(mode.update(hdrHost, now: 1) == nil && mode.state == .turningOn, "HDR 4:2:0 starts settling window")
    check(mode.update(hdrHost, now: 2.5) == nil && mode.state == .on, "HDR confirmed on 4:2:0 10-bit")
    check(mode.toggle(hdrHost, now: 3) == nil && mode.state == .turningOff, "HDR restore requested")
    check(hdrHost.modes == original && hdrHost.requests.last?.gaming == false, "HDR restores original 10-bit hello")
    hdrHost.primaryChroma = 444
    check(mode.update(hdrHost, now: 4) == nil && mode.state == .off && !mode.pendingRestore, "HDR restored")
}

// 4. SDR 4:2:0 10-bit switches to 8-bit SDR fast-path and restores 10-bit cleanly (including timeout retry
//    and backward-compatible fallback on older 10-bit-only hosts).
do {
    // 4a. Modern host switches 10-bit -> 8-bit and back to 10-bit.
    let modern = Session()
    modern.initialDecoders = ["av1", "hevc444", "hevc"]
    modern.primaryChroma = 420
    modern.primaryCodec = "av1"
    modern.primaryDepth = 10
    modern.primaryHdr = false
    var mode = GamingMode()
    check(mode.toggle(modern, now: 0) == nil && mode.state == .turningOn, "SDR 10-bit 4:2:0 requests 8-bit")
    check(modern.modes == sdrGamingOffer && mode.pendingRestore, "offers 8-bit ahead of 10-bit and marks pendingRestore")
    modern.primaryDepth = 8
    check(mode.update(modern, now: 2) == nil && mode.state == .on, "confirmed on 8-bit SDR")
    check(mode.toggle(modern, now: 3) == nil && mode.state == .turningOff && mode.pendingRestore,
          "waits for host to return to 10-bit")
    check(modern.modes == ["av1/420/10", "hevc/444/10", "hevc/420/10"], "restores original 10-bit offer")
    check(mode.update(modern, now: 13) != nil && mode.state == .off && mode.pendingRestore,
          "timeout if host kept 8-bit preserves pendingRestore")
    check(mode.toggle(modern, now: 14) == nil && modern.modes == nil, "still 8-bit AV1, no redundant restart")
    check(mode.update(modern, now: 16) == nil && mode.state == .on, "re-entered on")
    check(mode.toggle(modern, now: 17) == nil && modern.modes == ["av1/420/10", "hevc/444/10", "hevc/420/10"],
          "retries restoring 10-bit after timeout")
    modern.primaryDepth = 10
    check(mode.update(modern, now: 18) == nil && mode.state == .off && !mode.pendingRestore, "10-bit restored")

    // 4b. Older 10-bit-only host ignores depth: 8 entries and stays at depth: 10.
    let legacy = Session()
    legacy.initialDecoders = ["av1", "hevc"]
    legacy.primaryChroma = 420
    legacy.primaryCodec = "av1"
    legacy.primaryDepth = 10
    legacy.primaryHdr = false
    var legacyMode = GamingMode()
    check(legacyMode.toggle(legacy, now: 0) == nil && legacy.modes == sdrGamingOffer,
          "offers 8-bit ahead of 10-bit fallback to older host")
    check(legacyMode.update(legacy, now: 2) == nil && legacyMode.state == .on,
          "older 10-bit-only host still confirms Gaming Mode cleanly")
    check(legacyMode.toggle(legacy, now: 3) == nil && legacyMode.state == .off && !legacyMode.pendingRestore,
          "older 10-bit-only host turns off immediately without hanging")
    check(legacy.modes == ["av1/420/10", "hevc/420/10"], "restores original 10-bit offer")
}

// 5. Never raise a lower bitrate cap (both LAN and WAN).
do {
    let lanHost = Session()
    lanHost.wanRttUs = 1_500
    lanHost.primaryChroma = 420
    lanHost.primaryCodec = "av1"
    lanHost.primaryDepth = 8
    lanHost.bitrateLimit = 20_000_000
    var lanMode = GamingMode()
    check(lanMode.toggle(lanHost, now: 0) == nil, "LAN with 20 Mbps cap")
    check(lanHost.requests.last?.limit == 20_000_000, "LAN Gaming Mode never raises 20 Mbps cap to 150 Mbps")

    let wanHost = Session()
    wanHost.wanRttUs = 35_000
    wanHost.primaryChroma = 420
    wanHost.primaryCodec = "av1"
    wanHost.primaryDepth = 8
    wanHost.primarySize = (1920, 1080, 60)
    wanHost.bitrateLimit = 20_000_000
    var wanMode = GamingMode()
    check(wanMode.toggle(wanHost, now: 0) == nil, "WAN with 20 Mbps cap")
    check(wanHost.requests.last?.limit == 20_000_000, "WAN Gaming Mode never raises 20 Mbps cap to 25 Mbps")
    check(wanMode.update(wanHost, now: 2) == nil && wanMode.state == .on, "WAN confirmed")
    check(wanMode.toggle(wanHost, now: 3) == nil && wanHost.bitrateLimit == 20_000_000, "restores prior 20 Mbps cap")

    let wanHighCap = Session()
    wanHighCap.wanRttUs = 35_000
    wanHighCap.primaryChroma = 420
    wanHighCap.primaryCodec = "av1"
    wanHighCap.primaryDepth = 8
    wanHighCap.primarySize = (1920, 1080, 60)
    wanHighCap.bitrateLimit = 100_000_000
    var wanHighMode = GamingMode()
    check(wanHighMode.toggle(wanHighCap, now: 0) == nil, "WAN with 100 Mbps cap")
    check(wanHighCap.requests.last?.limit == 25_000_000, "WAN clamps 100 Mbps cap down to 25 Mbps for 1080p60")
}

// 6. WAN resolution/FPS-smart ceilings.
do {
    check(GamingMode.targetCeiling(rttUs: 35_000, size: (1920, 1080, 60)) == 25_000_000, "WAN 1080p60 -> 25 Mbps")
    check(GamingMode.targetCeiling(rttUs: 35_000, size: (1662, 1080, 60)) == 25_000_000, "WAN MBA downscale 60 -> 25 Mbps")
    check(GamingMode.targetCeiling(rttUs: 35_000, size: (1920, 1200, 60)) == 35_000_000, "WAN 1200p60 -> 35 Mbps")
    check(GamingMode.targetCeiling(rttUs: 35_000, size: (1920, 1080, 120)) == 35_000_000, "WAN 1080p120 -> 35 Mbps")
    check(GamingMode.targetCeiling(rttUs: 35_000, size: (1440, 1080, 120)) == 35_000_000, "WAN iPad Pro downscale 120 -> 35 Mbps")
    check(GamingMode.targetCeiling(rttUs: 35_000, size: (2560, 1440, 60)) == 50_000_000, "WAN 1440p60 -> 50 Mbps")
    check(GamingMode.targetCeiling(rttUs: 35_000, size: (2560, 1440, 120)) == 50_000_000, "WAN 1440p120 -> 50 Mbps")
    check(GamingMode.targetCeiling(rttUs: 7_999, size: (1920, 1080, 60)) == 150_000_000, "LAN (<8ms) -> 150 Mbps")
}

// 7. WAN Retina downscale (13" / 15" MBA and iPad Pro 120 Hz) + automatic restore on turn-off.
do {
    let mba13 = Session()
    mba13.wanRttUs = 40_000
    mba13.primaryChroma = 420
    mba13.primaryCodec = "av1"
    mba13.primaryDepth = 8
    mba13.primarySize = (2560, 1664, 60)
    var mode = GamingMode()
    check(mode.toggle(mba13, now: 0) == nil && mode.pendingDisplayRestore, "13-inch MBA WAN downscale requested")
    let ov13 = mba13.requests.last?.displayOverride
    check(ov13?.width == 1662 && ov13?.height == 1080 && ov13?.scale == 1.0 && ov13?.refresh == 60,
          "13-inch MBA downscales to 1662x1080@60 scale 1.0")
    check(mba13.requests.last?.limit == 25_000_000, "ceiling uses downscaled 1662x1080@60 -> 25 Mbps")
    check(mba13.requests.last?.gaming == true && mba13.isGamingMode, "gaming mode active")
    check(mode.update(mba13, now: 2) == nil && mode.state == .on, "confirmed")
    check(mode.toggle(mba13, now: 3) == nil && mode.state == .off && !mode.pendingDisplayRestore, "turns off cleanly")
    check(mba13.requests.last?.gaming == false && mba13.requests.last?.displayOverride == nil && !mba13.isGamingMode,
          "restore sends gaming: false and nil displayOverride")
    check(mba13.primarySize?.width == 2560 && mba13.primarySize?.height == 1664, "original Retina size restored")

    let ov15 = GamingMode.wanDisplayOverride(rttUs: 40_000, primarySize: (2880, 1864, 60))
    check(ov15?.width == 1668 && ov15?.height == 1080 && ov15?.scale == 1.0 && ov15?.refresh == 60,
          "15-inch MBA downscales to 1668x1080@60 scale 1.0")
    let ovIpad = GamingMode.wanDisplayOverride(rttUs: 40_000, primarySize: (2752, 2064, 120))
    check(ovIpad?.width == 1440 && ovIpad?.height == 1080 && ovIpad?.scale == 1.0 && ovIpad?.refresh == 120,
          "iPad Pro 120 Hz downscales to 1440x1080@120 scale 1.0")
    check(GamingMode.wanDisplayOverride(rttUs: 40_000, primarySize: (1920, 1200, 60)) == nil,
          "<= 2.6 MP display does not downscale")
    check(GamingMode.wanDisplayOverride(rttUs: 4_000, primarySize: (2880, 1864, 60)) == nil,
          "LAN Retina display does not downscale")
}

// 8. WAN already 4:2:0 on HEVC with AV1 available offers AV1 first (10-bit on HDR, 8-bit first on SDR)
//    and restores original decoder list cleanly.
do {
    let hdrHost = Session()
    hdrHost.wanRttUs = 28_000
    hdrHost.initialDecoders = ["hevc", "av1"]
    hdrHost.primaryChroma = 420
    hdrHost.primaryCodec = "hevc"
    hdrHost.primaryDepth = 10
    hdrHost.primaryHdr = true
    hdrHost.primarySize = (1920, 1080, 60)
    var hdrMode = GamingMode()
    check(hdrMode.toggle(hdrHost, now: 0) == nil, "WAN HDR 4:2:0 HEVC with AV1 available")
    check(hdrHost.modes == ["av1/420/10", "hevc/420/10"], "offers 10-bit AV1 first ahead of HEVC on HDR WAN")
    check(hdrMode.pendingRestore, "pendingRestore tracks codec change so restore resends original decoders")
    check(hdrMode.update(hdrHost, now: 2) == nil && hdrMode.state == .on, "confirmed")
    check(hdrMode.toggle(hdrHost, now: 3) == nil && hdrMode.state == .off && !hdrMode.pendingRestore,
          "restores straight to off without hanging for 4:4:4")
    check(hdrHost.modes == ["hevc/420/10", "av1/420/10"] && hdrHost.requests.last?.gaming == false,
          "restores original decoder list")

    let sdrHost = Session()
    sdrHost.wanRttUs = 28_000
    sdrHost.initialDecoders = ["hevc_8", "av1_8"]
    sdrHost.primaryChroma = 420
    sdrHost.primaryCodec = "hevc"
    sdrHost.primaryDepth = 8
    sdrHost.primaryHdr = false
    sdrHost.primarySize = (1920, 1080, 60)
    var sdrMode = GamingMode()
    check(sdrMode.toggle(sdrHost, now: 0) == nil, "WAN SDR 8-bit HEVC with av1_8 available")
    check(sdrHost.modes == ["av1/420/8", "hevc/420/8"], "supports av1_8/hevc_8 tokens in initialDecoders")
    check(sdrMode.update(sdrHost, now: 2) == nil && sdrMode.state == .on, "confirmed")
    check(sdrMode.toggle(sdrHost, now: 3) == nil && sdrMode.state == .off, "restores cleanly")
    check(sdrHost.modes == ["hevc/420/8", "av1/420/8"], "restores original 8-bit decoder order")
}

// 9. Existing 4:2:0 8-bit excess-bitrate auto-stop lifecycle (no unnecessary decoder churn).
do {
    let host = Session()
    var mode = GamingMode()
    host.primaryChroma = 420
    host.primaryCodec = "av1"
    host.primaryDepth = 8
    check(mode.toggle(host, now: 0) == nil && host.modes == nil, "already 4:2:0 8-bit AV1")
    check(mode.update(host, now: 1) == nil && mode.state == .turningOn, "allow a fresh status")
    check(mode.update(host, now: 1.5) == nil && mode.state == .on, "silence after settling")
    host.hostBitrate = 200_000_000
    check(mode.update(host, now: 2) == nil && mode.state == .on, "allow a transient high report")
    host.hostBitrate = 100_000_000
    check(mode.update(host, now: 3) == nil && mode.state == .on, "recovered")
    host.hostBitrate = 180_000_000
    check(mode.update(host, now: 12) == nil && mode.state == .on, "new grace period")
    check(mode.update(host, now: 22) != nil && mode.state == .off && !host.isGamingMode, "persistent excess ends mode")
    check(host.requests.count == 2 && host.modes == nil && host.requests.last?.limit == nil && host.requests.last?.gaming == false,
          "release only the ceiling and gaming hint")
}

// 10. Rollback and failed-restore retry lifecycle.
do {
    let host = Session()
    var mode = GamingMode()
    host.initialDecoders = ["hevc444"]
    check(mode.toggle(host, now: 0) != nil && host.requests.isEmpty, "no suitable decoder")
    host.initialDecoders = ["hevc444", "av1", "hevc"]
    check(mode.toggle(host, now: 1) == nil, "start")
    check(mode.update(host, now: 11) != nil && mode.state == .off && host.modes == original && !host.isGamingMode,
          "ignored format rolls back")
    check(mode.toggle(host, now: 12) == nil, "start again")
    host.primaryChroma = 420
    host.primaryDepth = 8
    host.hostBitrate = 180_000_000
    host.accepts = false
    check(mode.update(host, now: 22) != nil && mode.state == .restoreFailed && !host.isGamingMode,
          "retry failed rollback explicitly")
    host.accepts = true
    check(mode.toggle(host, now: 23) == nil && host.modes == original && host.requests.last?.gaming == false, "retry rollback")
    check(mode.update(host, now: 33) != nil && mode.pendingRestore, "unconfirmed restore")
    host.primaryChroma = 444
    host.primaryDepth = 10
    check(mode.update(host, now: 34) == nil && !mode.pendingRestore, "late confirmation")
}

// 11. WindowFit checks.
do {
    check(WindowFit.shouldPreserve(width: 3440, height: 1440, windowWidth: 2560, windowHeight: 1600), "preserve a wider desktop")
    check(!WindowFit.shouldPreserve(width: 1920, height: 1080, windowWidth: 1920, windowHeight: 1200), "allow growth")
    let available = CGRect(x: -1600, y: 40, width: 1600, height: 900)
    let window = CGRect(x: -700, y: 300, width: 640, height: 632)
    func fit(_ video: CGSize) -> CGRect? {
        WindowFit.frame(window: window, picture: CGSize(width: 640, height: 600), video: video,
                        visible: available, minimum: CGSize(width: 480, height: 432))
    }
    check(fit(.zero) == nil, "missing picture")
    check(fit(CGSize(width: 2400, height: 1000)) == CGRect(x: -960, y: 500, width: 960, height: 432),
          "wide desktop honors chrome, minimum height and right edge")
    check(fit(CGSize(width: 1000, height: 2000)) == CGRect(x: -700, y: 40, width: 480, height: 900),
          "tall desktop stays inside the visible frame")
}
// 12. Transient connect jitter spike classifying LAN as WAN relaxes back to 150 Mbps + native size.
do {
    let host = Session()
    host.wanRttUs = 230_000  // transient connect spike during toggle
    host.primaryChroma = 420
    host.primaryCodec = "av1"
    host.primaryDepth = 8
    host.primarySize = (2560, 1440, 240)
    host.bitrateLimit = 300_000_000
    var mode = GamingMode()
    check(mode.toggle(host, now: 0) == nil && mode.appliedWanCap, "spike triggered temporary WAN cap")
    check(host.requests.last?.limit == 50_000_000, "initial cap was 50 Mbps")
    check(mode.update(host, now: 2) == nil && mode.state == .on, "confirmed on")
    // RTT settles to 0.28 ms LAN; brief jitter does not trigger early relaxation.
    host.wanRttUs = 280
    check(mode.update(host, now: 3) == nil && mode.appliedWanCap && host.bitrateLimit == 50_000_000, "waits for delay")
    host.wanRttUs = 9_000
    check(mode.update(host, now: 4) == nil && mode.appliedWanCap, "RTT bump resets recovery timer")
    host.wanRttUs = 280
    check(mode.update(host, now: 5) == nil && mode.appliedWanCap, "restarted timer")
    check(mode.update(host, now: 7.4) == nil && mode.appliedWanCap, "still below 2.5s delay")
    check(mode.update(host, now: 7.6) == nil && !mode.appliedWanCap && host.bitrateLimit == 300_000_000,
          "relaxed back to original 300 Mbps user limit after sustained <5ms RTT")
    check(mode.toggle(host, now: 8) == nil && host.bitrateLimit == 300_000_000,
          "turning Gaming Mode off still restores original 300 Mbps user limit")

    // On LAN, an explicit user bitrate override above 150 Mbps (e.g. 300 Mbps) is preserved
    // when entering Gaming Mode and stays active while streaming.
    let lanHigh = Session()
    lanHigh.wanRttUs = 300
    lanHigh.primaryChroma = 420
    lanHigh.primaryCodec = "av1"
    lanHigh.primaryDepth = 10
    lanHigh.primaryHdr = true
    lanHigh.primarySize = (2560, 1440, 240)
    lanHigh.bitrateLimit = 300_000_000
    var lanHighMode = GamingMode()
    check(lanHighMode.toggle(lanHigh, now: 0) == nil && !lanHighMode.appliedWanCap,
          "LAN Gaming Mode with 300 Mbps override starts without WAN cap")
    check(lanHigh.bitrateLimit == 300_000_000 && lanHigh.requests.last?.limit == 300_000_000,
          "LAN Gaming Mode preserves explicit 300 Mbps override")
    lanHigh.hostBitrate = 300_000_000
    lanHighMode.bitrateReported()
    check(lanHighMode.update(lanHigh, now: 1) == nil && lanHighMode.state == .on,
          "LAN Gaming Mode stays on at 300 Mbps")
    check(lanHighMode.toggle(lanHigh, now: 2) == nil && lanHigh.bitrateLimit == 300_000_000,
          "turning LAN Gaming Mode off restores 300 Mbps limit")

    // Respects a lower pre-existing user cap when relaxing WAN -> LAN.
    let capped = Session()
    capped.wanRttUs = 50_000
    capped.primaryChroma = 420
    capped.primaryCodec = "av1"
    capped.primaryDepth = 8
    capped.primarySize = (2560, 1664, 60)
    capped.bitrateLimit = 80_000_000
    var cappedMode = GamingMode()
    check(cappedMode.toggle(capped, now: 0) == nil && cappedMode.appliedWanCap && cappedMode.pendingDisplayRestore,
          "WAN downscale + cap applied")
    check(capped.bitrateLimit == 25_000_000, "capped to 25 Mbps for downscaled WAN")
    check(cappedMode.update(capped, now: 2) == nil && cappedMode.state == .on, "confirmed")
    capped.wanRttUs = 300
    check(cappedMode.update(capped, now: 2.5) == nil && cappedMode.appliedWanCap, "timer started")
    check(cappedMode.update(capped, now: 5.1) == nil && !cappedMode.appliedWanCap && !cappedMode.pendingDisplayRestore,
          "relaxed cap and display override")
    check(capped.bitrateLimit == 80_000_000 && capped.primarySize?.width == 2560 && capped.primarySize?.height == 1664,
          "restored 80 Mbps user cap and original 2560x1664 Retina display")

    // effectiveRttUs ignores stale connect-burst spikes in P50 on verified LAN while preserving
    // real WAN RTT and sustained LAN bufferbloat detection.
    check(GamingMode.effectiveRttUs(minUs: 280, p50Us: 230_000, latestUs: 280) == 280,
          "LAN with healthy latest pong ignores connect-spike P50")
    check(GamingMode.effectiveRttUs(minUs: 280, p50Us: 25_000, latestUs: 25_000) == 25_000,
          "sustained LAN bufferbloat still uses P50")
    check(GamingMode.effectiveRttUs(minUs: 22_000, p50Us: 28_000, latestUs: 24_000) == 28_000,
          "real WAN link continues using P50")
    check(GamingMode.effectiveRttUs(minUs: 0, p50Us: 0, latestUs: 320) == 320,
          "falls back to latest when min/p50 are zero")
    check(GamingMode.effectiveRttUs(minUs: 400, p50Us: 0, latestUs: 0) == 400,
          "falls back to min when p50/latest are zero")
}

print("Gaming Mode and fullscreen exit: \(checks) checks passed")
