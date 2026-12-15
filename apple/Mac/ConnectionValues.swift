import Foundation

// Keep the plotted series and the card on the same clock, including in
// builds with only local presentation measurements.
extension ViewerSession.Snapshot {
    #if REMOTEMAN_FRAME_TIMING
    var cardPing: Double { latestRoundTripMs.isFinite ? latestRoundTripMs : roundTripMs }
    var cardLatency: Double { frameLatency?.medianMs ?? .nan }
    static let latencyLabel = "Video latency"
    #else
    var cardPing: Double { roundTripMs }
    var cardLatency: Double { onScreenMedianMs }
    static let latencyLabel = "Mac latency"
    #endif
}

struct ConnectionValues {
    struct Metric {
        let target: StatsTarget
        let label, value, unit: String
        let field: KeyPath<ConnectionHistory.Sample, Double>
    }

    struct Row {
        let label, value: String
        let target: StatsTarget?
        init(_ label: String, _ value: String, _ target: StatsTarget? = nil) {
            self.label = label
            self.value = value
            self.target = target
        }
    }

    let metrics: [Metric]
    let status, format, screen: String
    let warning: ConnectionHistory.Warning
    let waiting, loss, ping: Bool
    var rows: [Row] = []

    init(_ s: ViewerSession.Snapshot, _ history: ConnectionHistory, hdr: Bool, details: Bool,
         diagnostics: PresentationDiagnostics.Snapshot?) {
        func number(_ value: Double?, digits: Int = 1, unit: String = " ms") -> String {
            guard let value, value.isFinite else { return "—" }
            return String(format: "%.\(digits)f", value) + unit
        }
        let count = history.recentLosses
        let rtt = s.cardPing
        let level = ConnectionHistory.Warning.latency(rtt)
        loss = count > 0
        ping = level != .none
        waiting = history.samples.isEmpty || (!rtt.isFinite && !loss)
        warning = level == .high || history.lossWarning == .high ? .high : loss || ping ? .elevated : .none
        if loss {
            status = "\(count) frame\(count == 1 ? "" : "s") lost" + (history.hasFullWindow ? " in 30 s" : "")
        } else if ping {
            status = "High ping to host"
        } else if waiting {
            status = "Waiting for measurements"
        } else {
            status = history.hasFullWindow ? "No lost frames in 30 s" : "No new frame losses"
        }
        metrics = [
            Metric(target: .fps, label: "Frame rate",
                   value: history.samples.isEmpty ? "—" : number(s.shownFps, digits: 0, unit: ""), unit: "FPS", field: \.fps),
            Metric(target: .rtt, label: "Ping", value: number(rtt, digits: rtt < 10 ? 1 : 0, unit: ""),
                   unit: "ms", field: \.rtt),
            Metric(target: .latency, label: ViewerSession.Snapshot.latencyLabel, value: number(s.cardLatency, unit: ""),
                   unit: "ms", field: \.latency),
        ]
        screen = s.size
        format = [s.codec, s.chroma, hdr ? "HDR" : ""].filter { !$0.isEmpty }.joined(separator: " · ")
        guard details else { return }
        if let d = diagnostics {
            rows = [
                Row("Arrival to display · P95", number(s.onScreenP95Ms)),
                Row("Decode · max", number(s.decodeMaxMs)),
                Row("GPU to display · max", number(d.maximumMs), .presentation),
                Row("Over 10 ms / measured frames", "\(d.over10Ms) / \(d.count)"),
                Row("Fixed refresh rate", number(d.refreshHz, unit: " Hz")),
                Row("Runs aligned to refresh", d.gridRuns.map(String.init) ?? "—", .cadence),
            ]
            return
        }
        #if REMOTEMAN_FRAME_TIMING
        if let frame = s.frameLatency?.median {
            let stages = frame.host.stages
            rows = [
                Row("Capture to encode", number(stages?.beforeEncodeMs)),
                Row("Encode", number(stages?.encodeMs)),
                Row("Encode to send", number(stages?.afterEncodeMs)),
                frame.transportMs.isFinite ? Row("Network estimate", number(frame.transportMs))
                    : Row("Host and network", number(frame.hostAndNetworkMs)),
                Row("Prepare and decode", number(frame.preparationMs + frame.decodeMs)),
                Row("Decode to display", number(frame.displayMs)),
            ]
            return
        }
        #endif
        rows = [
            Row("Arrival to display · median", number(s.onScreenMedianMs)),
            Row("Host processing", number(s.hostMs)),
            Row("Network estimate", number(s.networkMs)),
            Row("Decode · median", number(s.decodeMedianMs)),
            Row("Bitrate", number(s.megabitsPerSecond, unit: " Mbit/s")),
            Row("Lost frames this session", String(s.lost)),
        ]
    }

    var summary: String {
        ([screen] + metrics.map { $0.label + " " + $0.value + ($0.value == "—" ? "" : " " + $0.unit) }
            + [status] + rows.map { $0.label + " " + $0.value } + [format]).joined(separator: ", ")
    }
}
