import Foundation

/// What a session asks a computer for, in one choice: the order of the decoders (so the codec,
/// and whether 4:4:4), the most frames a second, and the bitrate ceiling. Each is something the
/// hello or a `configure` already carries, so a computer needs nothing new for it.
///
/// The single settings still win: the display's full refresh rate turned off, "Bitrate, at most"
/// chosen for a computer, and the ceiling chosen in a session's menu.
enum PictureProfile: String, CaseIterable, Identifiable {
    /// The best stream both sides handle, as Automatic always did. The raw value is Automatic's,
    /// so that what was saved before keeps its meaning.
    case balanced = "auto"
    /// Full colour detail (4:4:4) first, so small text stays sharp; as Sharp Text always did.
    case sharpText = "sharp"
    /// 4:4:4 first, at the display's full rate, with room for up to 300 Mbit/s: for a fast local
    /// network.
    case best
    /// 4:2:0, at most 120 frames a second, and a ceiling that follows the picture's size and rate,
    /// so that a game keeps the card and the network to itself.
    case games

    var id: String { rawValue }

    var label: String {
        switch self {
        case .balanced: return "Balanced"
        case .sharpText: return "Sharp Text"
        case .best: return "Best Picture"
        case .games: return "Games"
        }
    }

    /// What it does, in a few words, for a menu.
    var hint: String {
        switch self {
        case .balanced: return "the best both handle"
        case .sharpText: return "4:4:4, more data"
        case .best: return "4:4:4, up to 300 Mb/s"
        case .games: return "4:2:0, low latency"
        }
    }

    /// The decoders to offer, most wanted first, from those this device has in hardware in its
    /// own order (`av1`, `hevc444`, `hevc`).
    func order(_ decoders: [String]) -> [String] {
        var out = decoders
        guard let i = out.firstIndex(of: "hevc444") else { return out }
        switch self {
        case .balanced:
            break
        case .sharpText, .best:
            out.insert(out.remove(at: i), at: 0)
        case .games:
            // 4:4:4 only if the computer makes nothing else.
            out.append(out.remove(at: i))
        }
        return out
    }

    /// The most frames a second asked for; nil: as many as the display shows.
    var refreshCap: Int? { self == .games ? 120 : nil }

    /// The ceiling asked for a picture this size and rate, in bits a second; 0 leaves it to the
    /// computer.
    func ceiling(width: Int, height: Int, refresh: Int) -> Int {
        switch self {
        case .balanced, .sharpText:
            return 0
        case .best:
            return 300_000_000
        case .games:
            return Self.gamesCeiling(width: width, height: height, refresh: refresh)
        }
    }

    /// 20 Mbit/s for 1920 by 1080 at 60 Hz, in step with the pixels; with the rate in step up to
    /// 60 Hz and by its square root above (twice the frames don't take twice the bits). At least
    /// 20 Mbit/s, at most 150. Close to what Moonlight asks for by default.
    static func gamesCeiling(width: Int, height: Int, refresh: Int) -> Int {
        let pixels = Double(max(0, width) * max(0, height)) / (1920 * 1080)
        let hz = Double(max(1, refresh))
        let rate = hz <= 60 ? hz / 60 : (hz / 60).squareRoot()
        let megabits = (20 * pixels * rate).rounded()
        return Int(min(150, max(20, megabits))) * 1_000_000
    }
}

/// The gaming mode of a running session: the first picture in 4:2:0 and a bitrate ceiling of
/// 80 Mbit/s, below which the computer keeps following the network. Size and refresh rate stay
/// as they are. Everything it asks for travels in a `configure`, so it is switched without
/// leaving the session; what it changed is put back when it is switched off.
enum GamingMode {
    /// The ceiling asked for while it is on, in bits a second.
    static let ceiling = 80_000_000

    /// How long a computer has to show the picture that was asked for, in seconds. A new
    /// picture means a new encoder there, and on some a new display.
    static let patience = 10.0

    /// How long a computer whose picture is right has to say what it encodes at, in seconds,
    /// before its silence is taken as nothing having changed.
    static let settle = 1.5

    enum Plan: Equatable {
        /// The picture is 4:2:0 already: the decoders stay as they were offered.
        case keep
        /// Offer these instead, most wanted first.
        case ask([String])
        /// This device offered nothing that is 4:2:0.
        case unavailable
    }

    /// What to offer a computer whose picture has this chroma (420 or 444), from the decoders
    /// offered so far (`av1`, `hevc444`, `hevc`). A 4:4:4 picture is HEVC, so HEVC goes first:
    /// the codec stays, only the chroma changes.
    static func plan(offered: [String], chroma: Int) -> Plan {
        guard chroma == 444 else { return .keep }
        var list = offered.filter { $0 != "hevc444" }
        if let i = list.firstIndex(of: "hevc") { list.insert(list.remove(at: i), at: 0) }
        return list.isEmpty ? .unavailable : .ask(list)
    }

    /// A decoder's name as a `configure` carries it.
    static func mode(_ name: String) -> [String: Any]? {
        switch name {
        case "av1": return ["codec": "av1", "chroma": "420", "depth": 10]
        case "hevc444": return ["codec": "hevc", "chroma": "444", "depth": 10]
        case "hevc": return ["codec": "hevc", "chroma": "420", "depth": 10]
        default: return nil
        }
    }

    /// The whole list, or nil if a name in it is unknown (nothing is sent then).
    static func modes(_ names: [String]) -> [[String: Any]]? {
        let out = names.compactMap(mode)
        return out.count == names.count && !out.isEmpty ? out : nil
    }

    /// What is put back when the mode is switched off.
    struct Before: Equatable {
        /// The decoders offered before, when others were asked for (nil: they were kept).
        var decoders: [String]?
        /// The picture's chroma before (420 or 444).
        var chroma: Int
        /// The ceiling before, and whether the person had chosen it in this session.
        var bitrateLimit: Int
        var manualBitrate: Bool
        /// The person chose another ceiling while the mode was on: theirs stays.
        var bitrateChosenSince = false
    }

    /// What became of a switch, from what the computer shows.
    enum Verdict: Equatable {
        case waiting, done
        case wrongChroma, bitrateAbove
    }

    /// Whether the computer shows what the mode asks for: the chroma of the picture it sends
    /// now, and what it says it encodes at (0: it never said). `reported`: it said so since it
    /// was asked; `settled`: the picture has been right for `settle`; `late`: its time is up.
    /// A rate above the ceiling may be an old report, so it only counts once the time is up;
    /// one within it counts when it is new, or when the computer had its moment to send another.
    static func verdict(
        wanted chroma: Int, picture: Int, hostBitrate: Int, ceiling: Int, reported: Bool, settled: Bool, late: Bool
    ) -> Verdict {
        if picture != chroma { return late ? .wrongChroma : .waiting }
        if ceiling > 0, hostBitrate > ceiling { return late ? .bitrateAbove : .waiting }
        return reported || settled || late ? .done : .waiting
    }
}
