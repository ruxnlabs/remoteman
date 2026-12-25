import Foundation

/// The primary stream and the original hello of one connection. A nil ceiling
/// releases the temporary limit, preserving any later choice in the Picture menu.
protocol GamingSession: AnyObject {
    var initialDecoders: [String] { get }
    var primaryChroma: Int? { get }
    var primaryCodec: String? { get }
    var primaryDepth: Int? { get }
    var primaryHdr: Bool { get }
    var hostBitrate: Int { get }
    var bitrateLimit: Int { get }
    /// The user/profile bitrate limit saved before Gaming Mode applied a temporary override.
    var preGamingBitrateLimit: Int? { get }
    var wanRttUs: UInt64 { get }
    var primarySize: (width: Int, height: Int, refresh: Int)? { get }
    var isGamingMode: Bool { get set }
    func configurePicture(
        decoders: [[String: Any]]?,
        temporaryLimit: Int?,
        gaming: Bool?,
        displayOverride: (width: Int, height: Int, scale: Float, refresh: Int)?
    ) -> Bool
    /// Lift a temporary WAN cap (and any WAN display downscale) back to a LAN ceiling while
    /// keeping Gaming Mode active and preserving the user's pre-GamingMode bitrate limit.
    func relaxWanOverride(toLimit: Int) -> Bool
}

extension GamingSession {
    var primaryCodec: String? { nil }
    var primaryDepth: Int? { nil }
    var primaryHdr: Bool { false }
    var preGamingBitrateLimit: Int? { nil }
    var wanRttUs: UInt64 { 0 }
    var primarySize: (width: Int, height: Int, refresh: Int)? { nil }
    func relaxWanOverride(toLimit: Int) -> Bool {
        configurePicture(decoders: nil, temporaryLimit: toLimit, gaming: true, displayOverride: nil)
    }
}

/// A live override, independent of the saved Games profile. Driven on the
/// main thread by the viewer's existing overlay timer and bitrate reports.
struct GamingMode {
    enum State: String { case off, turningOn, on, turningOff, restoreFailed }
    typealias DisplayOverride = (width: Int, height: Int, scale: Float, refresh: Int)

    private(set) var state = State.off
    static let ceiling = 150_000_000
    static let wanRttThresholdUs: UInt64 = 8_000
    static let lanRecoveryThresholdUs: UInt64 = 5_000
    static let lanRecoveryDelay: TimeInterval = 2.5
    static let wanDownscaleMaxPixels = 2_600_000
    private static let timeout = 10.0
    private var deadline = 0.0
    private var pictureSince: TimeInterval?
    private var overLimitSince: TimeInterval?
    private var lanSince: TimeInterval?
    private var reported = false
    /// Set when Gaming Mode started under a WAN RTT classification (e.g. from a transient
    /// connect-time jitter spike) so `update` can relax back to LAN once RTT settles.
    private(set) var appliedWanCap = false

    // The host may reject a restore even after accepting its configure.
    // Keep pendingRestore whenever Gaming Mode changed chroma, depth, or codec
    // so turning Gaming Mode off (or retrying after a timeout) restores the original hello.
    private(set) var pendingRestore = false
    private var restoreNeeds444 = false
    private var restoreNeeds10Bit = false
    /// Set when Gaming Mode downscaled a high-DPI Retina display over WAN so callers know a
    /// display restore was requested on exit.
    private(set) var pendingDisplayRestore = false

    var isActive: Bool { state == .on || state == .turningOn }

    static func isWan(rttUs: UInt64) -> Bool {
        rttUs >= wanRttThresholdUs
    }

    /// Effective path RTT for WAN classification (Gaming Mode, RawMouse, FastDesktopInput,
    /// Gamepads). On a verified LAN link (`minUs < 5 ms`) whose latest pong is healthy (`< 8 ms`),
    /// ignore early connect/keyframe burst spikes lingering in the 64-sample P50 ring.
    static func effectiveRttUs(minUs: UInt64, p50Us: UInt64, latestUs: UInt64) -> UInt64 {
        if minUs > 0 && minUs < lanRecoveryThresholdUs
            && latestUs > 0 && latestUs < wanRttThresholdUs {
            return latestUs
        }
        if p50Us > 0 { return p50Us }
        if latestUs > 0 { return latestUs }
        return minUs
    }

    /// LAN stays at 150 Mb/s; WAN scales by effective gaming resolution and frame rate so UDP
    /// bursts stay tight over Internet links.
    static func targetCeiling(rttUs: UInt64, size: (width: Int, height: Int, refresh: Int)?) -> Int {
        guard isWan(rttUs: rttUs) else { return ceiling }
        guard let size, size.width > 0, size.height > 0 else { return 25_000_000 }
        let pixels = size.width * size.height
        let hz = max(1, size.refresh)
        if pixels <= 1920 * 1080 && hz <= 60 { return 25_000_000 }
        if (pixels <= 1920 * 1200 && hz <= 60) || (pixels <= 1920 * 1080 && hz <= 120) { return 35_000_000 }
        return 50_000_000
    }

    /// On WAN with a >2.6 MP Retina panel (e.g. 2560x1664 or 2880x1864 MacBook Air, or iPad Pro),
    /// request an aspect-preserving 1080p-short-side even-dimension stream at scale 1.0 and let
    /// MetalFX Spatial Scaler upscale it back to native Retina sharpness on the viewer GPU.
    static func wanDisplayOverride(
        rttUs: UInt64,
        primarySize: (width: Int, height: Int, refresh: Int)?
    ) -> DisplayOverride? {
        guard isWan(rttUs: rttUs), let size = primarySize, size.width > 0, size.height > 0 else { return nil }
        let pixels = size.width * size.height
        let shortSide = min(size.width, size.height)
        guard pixels > wanDownscaleMaxPixels, shortSide > 1080 else { return nil }
        let factor = 1080.0 / Double(shortSide)
        func even(_ v: Int) -> Int { max(2, Int((Double(v) * factor / 2.0).rounded()) * 2) }
        let width = size.width <= size.height ? 1080 : even(size.width)
        let height = size.height <= size.width ? 1080 : even(size.height)
        return (width: width, height: height, scale: 1.0, refresh: max(1, size.refresh))
    }

    private static func mode(for name: String) -> [String: Any]? {
        switch name {
        case "av1": return ["codec": "av1", "chroma": "420", "depth": 10]
        case "av1_8": return ["codec": "av1", "chroma": "420", "depth": 8]
        case "hevc444": return ["codec": "hevc", "chroma": "444", "depth": 10]
        case "hevc": return ["codec": "hevc", "chroma": "420", "depth": 10]
        case "hevc_8": return ["codec": "hevc", "chroma": "420", "depth": 8]
        default: return nil
        }
    }

    private static func modes(_ names: [String]) -> [[String: Any]]? {
        guard !names.isEmpty else { return nil }
        var out: [[String: Any]] = []
        out.reserveCapacity(names.count)
        for name in names {
            guard let m = mode(for: name) else { return nil }
            out.append(m)
        }
        return out
    }

    private static func hasTenBit(_ names: [String]) -> Bool {
        names.contains { $0 == "av1" || $0 == "hevc444" || $0 == "hevc" }
    }

    /// Build the 4:2:0 decoder offer for Gaming Mode:
    /// - Strips 4:4:4 and keeps AV1 ahead of HEVC on AV1-capable hardware.
    /// - For SDR (`!hdr`), offers `depth: 8` ahead of `depth: 10` to unlock VideoToolbox native
    ///   `420v` decode and half host capture->encode VRAM bandwidth, while keeping 10-bit fallbacks
    ///   for older 10-bit-only hosts.
    /// - For HDR (`hdr`), keeps 10-bit only (HDR10 is never 8-bit).
    static func gamingModes(from initialDecoders: [String], hdr: Bool) -> [[String: Any]]? {
        guard !initialDecoders.isEmpty,
              initialDecoders.allSatisfy({ mode(for: $0) != nil }) else { return nil }
        let hasAv1Ten = initialDecoders.contains("av1")
        let hasAv1Eight = initialDecoders.contains("av1_8")
        let hasHevcTen = initialDecoders.contains("hevc")
        let hasHevcEight = initialDecoders.contains("hevc_8")
        let hasAv1 = hasAv1Ten || hasAv1Eight
        let hasHevc = hasHevcTen || hasHevcEight
        guard hasAv1 || hasHevc else { return nil }

        var out: [[String: Any]] = []
        if !hdr {
            if hasAv1 { out.append(["codec": "av1", "chroma": "420", "depth": 8]) }
            if hasHevc { out.append(["codec": "hevc", "chroma": "420", "depth": 8]) }
        }
        if hasAv1Ten { out.append(["codec": "av1", "chroma": "420", "depth": 10]) }
        if hasHevcTen { out.append(["codec": "hevc", "chroma": "420", "depth": 10]) }
        if out.isEmpty {
            if hasAv1Eight { out.append(["codec": "av1", "chroma": "420", "depth": 8]) }
            if hasHevcEight { out.append(["codec": "hevc", "chroma": "420", "depth": 8]) }
        }
        return out.isEmpty ? nil : out
    }

    mutating func bitrateReported() {
        if state == .turningOn { reported = true }
    }

    mutating func toggle(_ session: GamingSession, now: TimeInterval) -> String? {
        switch state {
        case .turningOn, .turningOff: return nil
        case .on, .restoreFailed: return restore(session, now: now)
        case .off: break
        }
        guard let chroma = session.primaryChroma, chroma == 420 || chroma == 444 else {
            return "Gaming Mode needs a running picture."
        }
        let wan = Self.isWan(rttUs: session.wanRttUs)
        let wantEightBit = !session.primaryHdr && session.primaryDepth != 8
        let wantCodecUpgrade = wan && session.primaryCodec == "hevc"
            && (session.initialDecoders.contains("av1") || session.initialDecoders.contains("av1_8"))
        var decoders: [[String: Any]]?
        if chroma == 444 {
            guard let modes = Self.gamingModes(from: session.initialDecoders, hdr: session.primaryHdr) else {
                return "No 4:2:0 decoder is available."
            }
            decoders = modes
        } else if wantEightBit || wantCodecUpgrade {
            decoders = Self.gamingModes(from: session.initialDecoders, hdr: session.primaryHdr)
        }

        let displayOverride = Self.wanDisplayOverride(rttUs: session.wanRttUs, primarySize: session.primarySize)
        let effectiveSize = displayOverride.map { ($0.width, $0.height, $0.refresh) } ?? session.primarySize
        let targetCeiling = Self.targetCeiling(rttUs: session.wanRttUs, size: effectiveSize)
        // On WAN, enforce the WAN ceiling (never raising a lower user cap).
        // On LAN, preserve any explicit user bitrate choice (including 200/300/500 Mb/s overrides),
        // falling back to the 150 Mb/s default ceiling when Automatic (0) is selected.
        let limit: Int
        if session.bitrateLimit > 0 {
            limit = wan ? min(session.bitrateLimit, targetCeiling) : session.bitrateLimit
        } else {
            limit = targetCeiling
        }

        guard session.configurePicture(
            decoders: decoders,
            temporaryLimit: limit,
            gaming: true,
            displayOverride: displayOverride
        ) else {
            return "Could not request Gaming Mode."
        }
        if decoders != nil {
            pendingRestore = true
            if chroma == 444 { restoreNeeds444 = true }
            if !session.primaryHdr && (session.primaryDepth ?? 10) >= 10 && Self.hasTenBit(session.initialDecoders) {
                restoreNeeds10Bit = true
            }
        }
        if displayOverride != nil { pendingDisplayRestore = true }
        appliedWanCap = wan
        lanSince = nil
        session.isGamingMode = true
        state = .turningOn
        deadline = now + Self.timeout
        pictureSince = chroma == 420 ? now : nil
        overLimitSince = nil
        reported = false
        return nil
    }

    private mutating func restore(_ session: GamingSession, now: TimeInterval) -> String? {
        let decoders = pendingRestore ? Self.modes(session.initialDecoders) : nil
        guard session.configurePicture(
            decoders: decoders,
            temporaryLimit: nil,
            gaming: false,
            displayOverride: nil
        ) else {
            return "Could not restore the previous picture settings. Try again."
        }
        session.isGamingMode = false
        pendingDisplayRestore = false
        appliedWanCap = false
        lanSince = nil
        if session.primaryChroma == 444 { restoreNeeds444 = false }
        if session.primaryDepth != 8 { restoreNeeds10Bit = false }
        let awaitingFormat = restoreNeeds444 || restoreNeeds10Bit
        if !awaitingFormat { pendingRestore = false }
        state = awaitingFormat ? .turningOff : .off
        deadline = now + Self.timeout
        return nil
    }

    mutating func update(_ session: GamingSession, now: TimeInterval) -> String? {
        let chroma = session.primaryChroma
        let above = session.bitrateLimit > 0 && session.hostBitrate > session.bitrateLimit
        switch state {
        case .restoreFailed:
            return nil
        case .off, .turningOff:
            if chroma == 444 { restoreNeeds444 = false }
            if session.primaryDepth != 8 { restoreNeeds10Bit = false }
            if !restoreNeeds444 && !restoreNeeds10Bit {
                pendingRestore = false
                state = .off
            } else if state == .turningOff && now >= deadline {
                state = .off
                return restoreNeeds444
                    ? "The host kept 4:2:0. Reconnect to restore the picture profile."
                    : "The host kept 8-bit. Reconnect to restore the picture profile."
            }
            return nil
        case .turningOn:
            if chroma != 420 { pictureSince = nil }
            else if pictureSince == nil { pictureSince = now }
            // Some hosts don't report bitrate. Allow time for a fresh status
            // before accepting silence, and for stale high reports to clear.
            if let since = pictureSince, !above, reported || now - since >= 1.5 || now >= deadline {
                state = .on
                return nil
            }
            guard now >= deadline else { return nil }
        case .on:
            if chroma == 420 {
                // If a transient connect jitter spike (or moving back to LAN) caused a WAN cap,
                // relax back up to the LAN ceiling once RTT stays cleanly below 5 ms.
                if appliedWanCap {
                    let rtt = session.wanRttUs
                    if rtt > 0 && rtt < Self.lanRecoveryThresholdUs {
                        if lanSince == nil { lanSince = now }
                        if let since = lanSince, now - since >= Self.lanRecoveryDelay {
                            let baseLimit = session.preGamingBitrateLimit ?? 0
                            let relaxedLimit = baseLimit > 0 ? baseLimit : Self.ceiling
                            if session.relaxWanOverride(toLimit: relaxedLimit) {
                                appliedWanCap = false
                                pendingDisplayRestore = false
                                lanSince = nil
                                overLimitSince = nil
                                return nil
                            }
                        }
                    } else {
                        lanSince = nil
                    }
                }
                guard above else { overLimitSince = nil; return nil }
                if overLimitSince == nil { overLimitSince = now }
                guard let since = overLimitSince, now - since >= Self.timeout else { return nil }
            }
        }
        if let failure = restore(session, now: now) {
            session.isGamingMode = false
            state = .restoreFailed
            return failure
        }
        return chroma != 420 ? "Gaming Mode needs a 4:2:0 picture. The host kept a different format."
            : "Gaming Mode stopped because the host exceeded the bitrate limit."
    }
}
