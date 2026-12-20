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
        ceiling(width: width, height: height, refresh: refresh, wan: false)
    }

    /// WAN-aware ceiling: on Internet links (`wan == true`), Games caps bursts by resolution
    /// and frame rate so UDP fragmentation and encoder spikes stay within WAN headroom.
    func ceiling(width: Int, height: Int, refresh: Int, wan: Bool) -> Int {
        switch self {
        case .balanced, .sharpText:
            return 0
        case .best:
            return 300_000_000
        case .games:
            return wan
                ? Self.wanGamesCeiling(width: width, height: height, refresh: refresh)
                : Self.gamesCeiling(width: width, height: height, refresh: refresh)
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

    /// Resolution- and refresh-aware WAN gaming ceiling, in bits a second:
    /// 25 Mb/s for <=1080p60, 35 Mb/s for <=1200p60 or <=1080p120, 50 Mb/s for 1440p60+.
    static func wanGamesCeiling(width: Int, height: Int, refresh: Int) -> Int {
        guard width > 0, height > 0 else { return 25_000_000 }
        let pixels = width * height
        let hz = max(1, refresh)
        if pixels <= 1920 * 1080 && hz <= 60 { return 25_000_000 }
        if (pixels <= 1920 * 1200 && hz <= 60) || (pixels <= 1920 * 1080 && hz <= 120) { return 35_000_000 }
        return 50_000_000
    }
}
