import Foundation

/// One sample per viewer statistics tick. Keep collecting when the card is hidden.
struct ConnectionHistory {
    static let duration: TimeInterval = 30

    struct Sample {
        let time: TimeInterval
        let fps: Double
        let bitrate: Double
        let rtt: Double
        let lost: UInt32
    }

    enum Warning {
        case none, elevated, high

        static func latency(_ ms: Double) -> Self {
            guard ms.isFinite else { return .none }
            return ms >= 100 ? .high : ms >= 50 ? .elevated : .none
        }
    }

    private(set) var samples: [Sample] = []

    mutating func append(_ sample: Sample) {
        samples.removeAll { sample.time - $0.time > Self.duration }
        samples.append(sample)
    }

    // The total is cumulative. Only flag new losses, and clear the warning
    // once the connection has been clean for two seconds.
    var lossWarning: Warning {
        guard let last = samples.last else { return .none }
        let first = samples.last { $0.time <= last.time - 2 } ?? samples[0]
        guard last.lost > first.lost else { return .none }
        return last.lost - first.lost >= 3 ? .high : .elevated
    }
}
