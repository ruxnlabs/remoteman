import Foundation

/// One sample per viewer statistics tick. Keep collecting when the card is hidden.
struct ConnectionHistory {
    static let duration: TimeInterval = 30

    struct Sample {
        let time: TimeInterval
        let fps: Double
        var latency: Double = .nan
        let rtt: Double
        let lost: UInt32
    }

    enum Warning {
        case none, elevated, high

        /// Normal Internet WAN links run at 20-65 ms RTT; only warn amber at >= 80 ms
        /// (and red at >= 150 ms) so healthy WAN links don't show permanent false warnings.
        static func latency(_ ms: Double) -> Self {
            guard ms.isFinite else { return .none }
            return ms >= 150 ? .high : ms >= 80 ? .elevated : .none
        }

        /// Elevated WAN RTT jitter (ms) flags queuing or route instability even when
        /// median RTT looks acceptable.
        static func jitter(_ ms: Double) -> Self {
            guard ms.isFinite, ms > 0 else { return .none }
            return ms >= 30 ? .high : ms >= 15 ? .elevated : .none
        }
    }

    private(set) var samples: [Sample] = []

    mutating func append(_ sample: Sample) {
        if let last = samples.last, last.lost > sample.lost || last.time >= sample.time {
            samples.removeAll(keepingCapacity: true)
            baseline = nil
        }
        let cutoff = sample.time - Self.duration
        if let prior = samples.last(where: { $0.time < cutoff }) { baseline = prior }
        if let prior = baseline, cutoff - prior.time >= 1.5 { baseline = nil }
        samples.removeAll { $0.time < cutoff }
        samples.append(sample)
    }

    // Retain one point before the graph for a monotonic counter crossing its left edge.
    private var baseline: Sample?
    var recentLosses: UInt32 {
        guard let last = samples.last, let first = samples.first else { return 0 }
        let start = last.time - Self.duration
        if first.time > start, let baseline, start - baseline.time < 1.5 {
            return last.lost - baseline.lost
        }
        return last.lost - first.lost
    }
    var hasFullWindow: Bool {
        guard let last = samples.last, let first = baseline ?? samples.first else { return false }
        return last.time - first.time >= Self.duration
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
