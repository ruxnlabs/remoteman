import Foundation

/// What video format a session asks a computer for: the order of the hardware decoders
/// (`av1`, `hevc`, `hevc444`). Bitrate limits are owned by Bitrate Limit and Gaming Mode,
/// never hidden inside the format choice.
enum PictureProfile: CaseIterable, Identifiable, RawRepresentable {
    /// Best hardware format both sides support.
    case auto
    /// AV1 4:2:0 preferred, falling back to HEVC 4:2:0 / HEVC 4:4:4.
    case av1
    /// HEVC 4:2:0 preferred, falling back to AV1 4:2:0 / HEVC 4:4:4.
    case hevc
    /// HEVC 4:4:4 sharp text preferred, falling back to AV1 / HEVC 4:2:0.
    case hevc444

    var rawValue: String {
        switch self {
        case .auto: return "auto"
        case .av1: return "av1"
        case .hevc: return "hevc"
        case .hevc444: return "sharp"
        }
    }

    /// Migrates legacy saved raw values (`"best"` -> `.hevc444`, `"games"` -> `.auto`).
    init?(rawValue: String) {
        switch rawValue {
        case "auto", "games": self = .auto
        case "av1": self = .av1
        case "hevc": self = .hevc
        case "sharp", "best": self = .hevc444
        default: return nil
        }
    }

    var id: String { rawValue }

    var label: String {
        switch self {
        case .auto: return "Auto"
        case .av1: return "AV1 4:2:0"
        case .hevc: return "HEVC 4:2:0"
        case .hevc444: return "HEVC 4:4:4"
        }
    }

    /// What it does, in a few words, for a menu.
    var hint: String {
        switch self {
        case .auto: return "best format both sides support"
        case .av1: return "AV1 4:2:0 preferred, fallback HEVC"
        case .hevc: return "HEVC 4:2:0 preferred, fallback AV1"
        case .hevc444: return "sharp text preferred, fallback 4:2:0"
        }
    }

    /// The decoders to offer, most wanted first, from those this device has in hardware in its
    /// own order (e.g. `["av1", "hevc444", "hevc"]`).
    func order(_ decoders: [String]) -> [String] {
        var out = decoders
        switch self {
        case .auto:
            return out
        case .av1:
            return Self.prioritize(["av1", "hevc", "hevc444"], in: out)
        case .hevc:
            return Self.prioritize(["hevc", "av1", "hevc444"], in: out)
        case .hevc444:
            guard let i = out.firstIndex(of: "hevc444") else { return out }
            out.insert(out.remove(at: i), at: 0)
            return out
        }
    }

    private static func prioritize(_ preferred: [String], in decoders: [String]) -> [String] {
        var out: [String] = []
        var remaining = decoders
        for token in preferred {
            while let i = remaining.firstIndex(of: token) {
                out.append(remaining.remove(at: i))
            }
        }
        out.append(contentsOf: remaining)
        return out
    }
}
