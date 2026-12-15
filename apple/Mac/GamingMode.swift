import Foundation

/// The primary stream and the original hello of one connection. A nil ceiling
/// releases the temporary limit, preserving any later choice in the Picture menu.
protocol GamingSession: AnyObject {
    var initialDecoders: [String] { get }
    var primaryChroma: Int? { get }
    var hostBitrate: Int { get }
    var bitrateLimit: Int { get }
    func configurePicture(decoders: [[String: Any]]?, temporaryLimit: Int?) -> Bool
}

/// A live override, independent of the saved Games profile. Driven on the
/// main thread by the viewer's existing overlay timer and bitrate reports.
struct GamingMode {
    enum State: String { case off, turningOn, on, turningOff, restoreFailed }
    private(set) var state = State.off
    static let ceiling = 80_000_000
    private static let timeout = 10.0
    private var deadline = 0.0
    private var pictureSince: TimeInterval?
    private var overLimitSince: TimeInterval?
    private var reported = false

    // The host may reject a restore even after accepting its configure.
    // Keep the 4:2:0 offer until a 4:4:4 stream actually returns. A later
    // switch can retry the original hello even after a timeout.
    private(set) var pendingRestore = false

    private static func modes(_ names: [String]) -> [[String: Any]]? {
        guard !names.isEmpty, names.allSatisfy({ ["av1", "hevc444", "hevc"].contains($0) }) else { return nil }
        return names.map {
            ["codec": $0 == "av1" ? "av1" : "hevc", "chroma": $0 == "hevc444" ? "444" : "420", "depth": 10]
        }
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
        var decoders: [[String: Any]]?
        if chroma == 444 {
            // Keep HEVC first when only the chroma needs to change.
            var names = session.initialDecoders.filter { $0 != "hevc444" }
            if let i = names.firstIndex(of: "hevc") { names.insert(names.remove(at: i), at: 0) }
            guard let modes = Self.modes(names) else { return "No 4:2:0 decoder is available." }
            decoders = modes
        }
        guard session.configurePicture(decoders: decoders, temporaryLimit: Self.ceiling) else {
            return "Could not request Gaming Mode."
        }
        if decoders != nil { pendingRestore = true }
        state = .turningOn
        deadline = now + Self.timeout
        pictureSince = chroma == 420 ? now : nil
        overLimitSince = nil
        reported = false
        return nil
    }

    private mutating func restore(_ session: GamingSession, now: TimeInterval) -> String? {
        let decoders = pendingRestore ? Self.modes(session.initialDecoders) : nil
        guard session.configurePicture(decoders: decoders, temporaryLimit: nil) else {
            return "Could not restore the previous picture settings. Try again."
        }
        if session.primaryChroma == 444 { pendingRestore = false }
        state = pendingRestore ? .turningOff : .off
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
            if chroma == 444 { pendingRestore = false }
            if !pendingRestore {
                state = .off
            } else if state == .turningOff && now >= deadline {
                state = .off
                return "The host kept 4:2:0. Reconnect to restore the picture profile."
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
                guard above else { overLimitSince = nil; return nil }
                if overLimitSince == nil { overLimitSince = now }
                guard let since = overLimitSince, now - since >= Self.timeout else { return nil }
            }
        }
        if let failure = restore(session, now: now) {
            state = .restoreFailed
            return failure
        }
        return chroma != 420 ? "Gaming Mode needs a 4:2:0 picture. The host kept a different format."
            : "Gaming Mode stopped because the host exceeded the bitrate limit."
    }
}
