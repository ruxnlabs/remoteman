import AppKit
import Combine
import SwiftUI

struct CapsuleStatistics: View {
    @ObservedObject var session: ViewerSession

    var body: some View {
        ControlButton(symbol: "chart.bar.fill",
                      name: viewerText("Connection statistics", "Verbindungsstatistik"),
                      kind: .capsule, on: session.showStats) { _ in session.showStats.toggle() }
            .accessibilityValue(session.showStats ? viewerText("On", "Ein") : viewerText("Off", "Aus"))
    }
}

/// Shared by the Metal view, accessibility and the fallback if a texture is unavailable.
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
    // Free desktop clicks can be acknowledged too. Only the local pointer
    // duration needs captured motion and a separately drawn, visible cursor.
    struct InputContext {
        var captured = true
        var captureEnabled = true
        var interactive = true
        var local = true
        var hidden = false
        var motion = true
        var receipts = true
    }
    let metrics: [Metric]
    let status, format, screen: String
    let warning: ConnectionHistory.Warning
    let waiting, loss, ping: Bool
    var rows: [Row] = []
    var inputStatus = ""

    init(_ s: ViewerSession.Snapshot, _ history: ConnectionHistory, hdr: Bool, details: Bool,
         expert: Bool = false, input: VideoRenderer.InputReadings = .init(),
         context: InputContext = .init(), diagnostics: PresentationDiagnostics.Snapshot? = nil) {
        let german = viewerUsesGerman()
        let locale = Locale(identifier: german ? "de_DE" : "en_US")
        func text(_ en: String, _ de: String) -> String { german ? de : en }
        func number(_ value: Double?, digits: Int = 1, unit: String = " ms", estimate: Bool = false) -> String {
            guard let value, value.isFinite else { return "—" }
            return (estimate ? "≈ " : "") + String(format: "%.\(digits)f", locale: locale, value) + unit
        }
        let frame = s.frameLatency?.median
        let latency = frame?.totalMs
        let rtt = s.latestRoundTripMs
        let count = history.recentLosses
        let level = ConnectionHistory.Warning.latency(rtt)
        let full = history.hasFullWindow
        loss = count > 0
        ping = level != .none
        waiting = history.samples.isEmpty || (!rtt.isFinite && !loss)
        warning = level == .high || history.lossWarning == .high ? .high : loss || ping ? .elevated : .none
        if loss {
            let item = count == 1 ? text("frame", "Bild") : text("frames", "Bilder")
            let interval = full ? " in 30 s" : ""
            status = text("\(count) \(item) lost\(interval)", "\(count) \(item)\(interval) verloren")
        } else if ping {
            status = text("High ping to host", "Hoher Ping zum Rechner")
        } else if waiting {
            status = text("Waiting for measurements", "Warte auf Messwerte")
        } else if full {
            status = text("No lost frames in 30 s", "Keine Bildverluste in 30 s")
        } else {
            status = text("No new frame losses", "Keine neuen Bildverluste")
        }
        metrics = [
            Metric(target: .fps, label: text("Frame rate", "Bildrate"),
                   value: history.samples.isEmpty ? "—" : number(s.shownFps, digits: 0, unit: ""), unit: "FPS", field: \.fps),
            Metric(target: .rtt, label: "Ping", value: number(rtt, digits: rtt < 10 ? 1 : 0, unit: ""), unit: "ms", field: \.rtt),
            Metric(target: .latency, label: text("Video latency", "Bildlatenz"),
                   value: number(latency, digits: 0, unit: "", estimate: true), unit: "ms", field: \.latency)
        ]
        let size = s.size.isEmpty ? "—" : s.size
        screen = s.refreshHz > 0 ? "\(size) · \(s.refreshHz) Hz" : size
        format = [s.codec, s.chroma, hdr ? "HDR" : ""].filter { !$0.isEmpty }.joined(separator: " · ")
        guard details else { return }
        if expert {
            let unavailable = text("Unsupported", "Nicht unterstützt")
            let cursorHint: String, clickHint: String
            if !context.interactive || !context.local || context.hidden {
                clickHint = text("No receipt", "Keine Bestätigung")
                if !context.interactive {
                    cursorHint = text("View only", "Nur Ansicht")
                    inputStatus = text("Input disabled", "Eingabe deaktiviert")
                } else if !context.local {
                    cursorHint = text("Local pointer off", "Lokaler Zeiger aus")
                    inputStatus = text("Enable local pointer", "Lokalen Zeiger aktivieren")
                } else {
                    cursorHint = text("Pointer hidden", "Zeiger verborgen")
                    inputStatus = text("Measure with pointer visible", "Mit sichtbarem Zeiger messen")
                }
            } else {
                if !context.motion { cursorHint = unavailable }
                else if context.captured { cursorHint = text("Move mouse", "Maus bewegen") }
                else if context.captureEnabled { cursorHint = text("Capture mouse", "Maus einfangen") }
                else { cursorHint = text("Capture off", "Mausfang aus") }
                if !context.receipts { clickHint = unavailable }
                else if input.missingReply { clickHint = text("No reply", "Keine Antwort") }
                else { clickHint = text("Click in picture", "Im Bild klicken") }
                if input.missingReply { inputStatus = text("No reply to recent click", "Klick ohne Bestätigung") }
                else if !context.captured { inputStatus = text("Mouse released", "Maus frei") }
                else { inputStatus = text("Mouse captured", "Maus eingefangen") }
            }
            rows = [
                Row(text("Local pointer · median", "Lokaler Zeiger · Median"),
                    input.cursorMs == nil ? cursorHint : number(input.cursorMs, digits: 2), .cursor),
                Row(text("Last click confirmation", "Letzte Klickbestätigung"),
                    input.clickMs == nil ? clickHint : number(input.clickMs, digits: 2), .click),
                Row(text("Capture to display · P95", "Aufnahme bis Anzeige · P95"), number(s.frameLatency?.p95Ms, estimate: true)),
                Row(text("Encoder", "Kodierung"), number(frame?.host.stages?.encodeMs, digits: 2)),
                Row(text("Decoder", "Dekodierung"), number(frame?.decodeMs, digits: 2)),
                Row(text("GPU to display · max", "GPU bis Anzeige · Max."), number(diagnostics?.maximumMs), .presentation)
            ]
        } else {
            rows.append(Row(text("Capture to display", "Aufnahme bis Anzeige"), number(latency, estimate: true)))
            if let frame, frame.transportMs.isFinite, let stages = frame.host.stages {
                rows.append(Row(text("Capture and encoding", "Aufnahme und Kodierung"), number(stages.captureToSendMs)))
                rows.append(Row(text("Transfer to Mac", "Übertragung zum Mac"), number(frame.transportMs, estimate: true), .transport))
            } else {
                rows.append(Row(text("Host and network", "Rechner und Netzwerk"), number(frame?.hostAndNetworkMs, estimate: true)))
                rows.append(Row(text("Separate timings", "Einzelzeiten"), text("Unavailable", "Nicht verfügbar")))
            }
            rows.append(Row(text("Decode and display", "Dekodierung und Anzeige"), number(frame?.localMs ?? s.onScreenMedianMs)))
            rows.append(Row("Bitrate", number(s.megabitsPerSecond, unit: " Mbit/s")))
            rows.append(Row(text("Lost frames this session", "Bildverluste seit Verbindung"), String(s.lost)))
        }
    }

    var summary: String {
        ([screen] + metrics.map { $0.label + " " + $0.value + ($0.value == "—" ? "" : " " + $0.unit) }
            + [status] + rows.map { $0.label + " " + $0.value } + [inputStatus.isEmpty ? format : inputStatus]).joined(separator: ", ")
    }
}

// Emergency path for unavailable Metal textures or shaders.
private struct ConnectionFigures: View {
    let stats: ViewerSession.Snapshot
    let history: ConnectionHistory
    let hdr: Bool
    let close: () -> Void
    @State private var details = false
    @State private var help: StatsTarget?

    var body: some View {
        let data = ConnectionValues(stats, history, hdr: hdr, details: details)
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Image(systemName: "waveform.path.ecg").foregroundStyle(.cyan)
                Text(viewerText("Connection", "Verbindung")).bold()
                Text(verbatim: data.screen).foregroundStyle(.secondary)
                Spacer()
                Button(action: close) { Image(systemName: "xmark.circle.fill") }
                    .accessibilityLabel(viewerText("Close statistics", "Statistik schließen"))
            }
            Divider()
            HStack {
                ForEach(data.metrics, id: \.target) { metric in
                    Button { help = help == metric.target ? nil : metric.target } label: {
                        VStack(alignment: .leading) {
                            Text(verbatim: metric.label).foregroundStyle(.secondary)
                            Text(verbatim: metric.value + (metric.value == "—" ? "" : " " + metric.unit))
                                .font(.system(size: 17, weight: .semibold)).monospacedDigit().minimumScaleFactor(0.7)
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }
            if let help { Text(verbatim: help.explanation.joined(separator: " ")).lineLimit(3) }
            Divider()
            HStack {
                Text(verbatim: data.status).foregroundStyle(data.warning == .none ? Color.primary : .orange)
                Spacer()
                Button { details.toggle() } label: {
                    Text("Details")
                    Image(systemName: details ? "chevron.up" : "chevron.down")
                }.foregroundStyle(.cyan)
            }
            if details {
                ForEach(data.rows, id: \.label) { row in
                    HStack { Text(verbatim: row.label); Spacer(); Text(verbatim: row.value).monospacedDigit() }
                }
                Text(verbatim: data.format).foregroundStyle(.secondary)
            }
        }
        .buttonStyle(.plain).font(.system(size: 12)).lineLimit(1)
        .padding(16).frame(width: 360)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 18))
        .environment(\.colorScheme, .dark)
    }
}

// Keep the card independent of the auto-hiding capsule and the remote pointer.
final class ConnectionCard: NSView {
    private let session: ViewerSession
    private var readings = Set<AnyCancellable>()
    private var history = ConnectionHistory()
    private var content: NSHostingView<ConnectionFigures>?
    private var horizontal: NSLayoutConstraint!
    private var vertical: NSLayoutConstraint!
    private var dragStart = NSPoint.zero

    private(set) var metal: MetalStats?
    private var latest = ViewerSession.Snapshot()
    private var streaming = false
    private var requested = false

    init(session: ViewerSession, in clip: NSView, picture: ViewerView) {
        self.session = session
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        clip.addSubview(self)
        horizontal = centerXAnchor.constraint(equalTo: clip.centerXAnchor)
        vertical = topAnchor.constraint(equalTo: clip.topAnchor, constant: 68)
        horizontal.priority = .defaultHigh
        vertical.priority = .defaultHigh
        NSLayoutConstraint.activate([
            horizontal, vertical,
            leadingAnchor.constraint(greaterThanOrEqualTo: clip.leadingAnchor, constant: 8),
            trailingAnchor.constraint(lessThanOrEqualTo: clip.trailingAnchor, constant: -8),
            topAnchor.constraint(greaterThanOrEqualTo: clip.topAnchor, constant: 64),
            bottomAnchor.constraint(lessThanOrEqualTo: clip.bottomAnchor, constant: -8),
        ])
        addGestureRecognizer(NSPanGestureRecognizer(target: self, action: #selector(drag(_:))))
        isHidden = true
        if let renderer = session.renderer, !UserDefaults.standard.bool(forKey: "disableMetalStats") {
            metal = MetalStats(session: session, renderer: renderer, view: picture) { [weak self] in
                guard let self else { return }
                self.metal = nil
                self.show(self.requested)
            }
        }
        session.$state.sink { [weak self] state in
            guard let self else { return }
            if case .streaming = state {
                streaming = true
            } else {
                streaming = false
                latest = ViewerSession.Snapshot()
                history = ConnectionHistory()
            }
            show(self.session.showStats)
        }.store(in: &readings)
        session.$stats.dropFirst().sink { [weak self] stats in
            guard let self, streaming else { return }
            latest = stats
            history.append(.init(time: ProcessInfo.processInfo.systemUptime, fps: stats.shownFps,
                                 latency: stats.frameLatency?.median.totalMs ?? .nan,
                                 rtt: stats.latestRoundTripMs, lost: stats.lost))
            metal?.update(stats, history: history)
            if !isHidden { update(stats) }
        }.store(in: &readings)
        session.$showStats.sink { [weak self] visible in
            self?.show(visible)
        }.store(in: &readings)
        NotificationCenter.default.addObserver(self, selector: #selector(languageChanged),
                                               name: .viewerLanguageDidChange, object: nil)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }
    override var mouseDownCanMoveWindow: Bool { false }
    override func resetCursorRects() { addCursorRect(bounds, cursor: .arrow) }

    private func show(_ requested: Bool) {
        // Combine publishes before assignment. A synchronous upload failure
        // must honor the new value even while session.showStats is still old.
        self.requested = requested
        let visible = requested && streaming
        if let metal {
            if visible { metal.show(latest, history: history) }
            else { metal.hide() }
        } else {
            isHidden = !visible
            if visible { update(latest) }
        }
    }

    @objc private func languageChanged() {
        metal?.languageChanged()
        if !isHidden { update(latest) }
    }

    private func update(_ stats: ViewerSession.Snapshot) {
        let card = ConnectionFigures(stats: stats, history: history, hdr: session.streamHDR) { [weak session] in
            session?.showStats = false
        }
        if let content { content.rootView = card; return }
        let host = NSHostingView(rootView: card)
        host.safeAreaRegions = []
        host.translatesAutoresizingMaskIntoConstraints = false
        addSubview(host)
        NSLayoutConstraint.activate([
            host.leadingAnchor.constraint(equalTo: leadingAnchor), host.trailingAnchor.constraint(equalTo: trailingAnchor),
            host.topAnchor.constraint(equalTo: topAnchor), host.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
        content = host
    }

    @objc private func drag(_ gesture: NSPanGestureRecognizer) {
        guard let clip = superview else { return }
        if gesture.state == .began {
            dragStart = NSPoint(x: frame.midX - clip.bounds.midX, y: clip.bounds.maxY - frame.maxY)
        }
        let delta = gesture.translation(in: clip)
        horizontal.constant = (dragStart.x + delta.x).rounded()
        vertical.constant = (dragStart.y - delta.y).rounded()
    }
}
