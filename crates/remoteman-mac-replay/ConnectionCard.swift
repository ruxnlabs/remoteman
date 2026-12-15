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

private struct ConnectionFigures: View {
    let stats: ViewerSession.Snapshot
    let history: ConnectionHistory
    let hdr: Bool
    let clicks: VideoRenderer.ClickSummary
    let resetClicks: () -> Void
    let close: () -> Void
    let german = viewerUsesGerman()
    @State private var showLatency = false

    private func number(_ value: Double, _ digits: Int, _ unit: String) -> String {
        guard value.isFinite else { return "—" }
        let locale = Locale(identifier: german ? "de_DE" : "en_US")
        return String(format: "%.\(digits)f", locale: locale, value) + " " + unit
    }

    private func metric(_ label: String, _ value: String, warning: ConnectionHistory.Warning = .none) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(verbatim: label).font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary)
            HStack(spacing: 4) {
                Text(verbatim: value).monospacedDigit().minimumScaleFactor(0.8)
                if warning != .none {
                    Image(systemName: "exclamationmark.triangle.fill").font(.system(size: 11))
                        .accessibilityLabel(warning == .high ? viewerText("High", "Hoch") : viewerText("Elevated", "Erhöht"))
                }
            }
            .font(.system(size: 14, weight: .semibold))
            .foregroundStyle(warning == .high ? Color.red : warning == .elevated ? .orange : .white)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    private func chart(_ label: String, _ value: String, _ field: KeyPath<ConnectionHistory.Sample, Double>,
                       _ color: Color, warning: ConnectionHistory.Warning = .none) -> some View {
        HStack(spacing: 10) {
            metric(label, value, warning: warning).frame(width: 114)
            Canvas { context, size in
                let samples = history.samples
                let tint = warning == .high ? Color.red : warning == .elevated ? .orange : color
                for tick in 0...6 {
                    let x = size.width * CGFloat(tick) / 6
                    context.fill(Path(CGRect(x: x, y: 0, width: 1, height: size.height)), with: .color(.white.opacity(0.10)))
                }
                guard let last = samples.last else { return }
                let peak = max(1, samples.lazy.map { $0[keyPath: field] }.filter(\.isFinite).max() ?? 0)
                var previous: CGPoint?
                var previousTime = 0.0
                var line = Path()
                var fill = Path()
                for sample in samples {
                    let reading = sample[keyPath: field]
                    guard reading.isFinite else { previous = nil; continue }
                    let x = size.width * (1 - (last.time - sample.time) / ConnectionHistory.duration)
                    let point = CGPoint(x: x, y: 3 + (size.height - 6) * (1 - reading / peak))
                    if let previous, sample.time - previousTime < 1.5 {
                        line.addLine(to: point)
                        fill.move(to: CGPoint(x: previous.x, y: size.height))
                        fill.addLine(to: previous)
                        fill.addLine(to: point)
                        fill.addLine(to: CGPoint(x: x, y: size.height))
                        fill.closeSubpath()
                    } else { line.move(to: point) }
                    previous = point
                    previousTime = sample.time
                }
                context.fill(fill, with: .linearGradient(Gradient(colors: [tint.opacity(0.26), tint.opacity(0.02)]),
                                                         startPoint: .zero, endPoint: CGPoint(x: 0, y: size.height)))
                context.stroke(line, with: .color(tint), style: StrokeStyle(lineWidth: 1.7, lineCap: .round, lineJoin: .round))
                if let p = previous {
                    context.fill(Path(ellipseIn: CGRect(x: p.x - 2.5, y: p.y - 2.5, width: 5, height: 5)), with: .color(tint))
                }
            }
            .frame(height: 32)
            .accessibilityHidden(true)
        }
    }

    private var latencyRange: String {
        stats.frameLatency?.fromEncoder == true
            ? viewerText("End of encoding → display", "Ende der Kodierung → Anzeige")
            : viewerText("Capture → display", "Aufnahme → Anzeige")
    }

    private var latencyButton: some View {
        let label = viewerText("Video latency", "Bildlatenz")
        let total = stats.frameLatency.map { "≈ " + number($0.medianMs, 1, "ms") } ?? "—"
        return Button {
            showLatency.toggle()
        } label: {
            HStack(spacing: 7) {
                Image(systemName: "timer").foregroundStyle(.cyan)
                VStack(alignment: .leading, spacing: 0) {
                    Text(label)
                    Text(latencyRange).font(.system(size: 10)).foregroundStyle(.secondary).minimumScaleFactor(0.8)
                }
                Spacer()
                Text("Median").font(.system(size: 11)).foregroundStyle(.secondary)
                Text(verbatim: total).font(.system(size: 15, weight: .semibold)).monospacedDigit()
                Image(systemName: showLatency ? "chevron.up" : "chevron.down")
                    .font(.system(size: 11, weight: .bold)).foregroundStyle(.cyan)
            }
            .font(.system(size: 13, weight: .medium))
            .padding(.horizontal, 10).frame(height: 36)
            .background(.cyan.opacity(0.10), in: RoundedRectangle(cornerRadius: 8))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).focusable(false)
        .accessibilityLabel(label + ", " + latencyRange).accessibilityValue(total)
        .help(showLatency ? viewerText("Show graphs", "Kurven anzeigen") :
                viewerText("Show video latency by stage", "Bildlatenz aufschlüsseln"))
    }

    private var clickStatistics: some View {
        let label = viewerText("Click → picture change", "Klick → Bildänderung")
        let mean = clicks.meanMs.map { viewerText("Avg ", "Ø ") + number($0, 1, "ms") } ?? "—"
        let count = clicks.total == 1
            ? viewerText("\(clicks.matched) of 1 click", "\(clicks.matched) von 1 Klick")
            : viewerText("\(clicks.matched) of \(clicks.total) clicks", "\(clicks.matched) von \(clicks.total) Klicks")
        let last = clicks.lastMs.map { viewerText(" · Last ", " · Zuletzt ") + number($0, 1, "ms") } ?? ""
        let hint = clicks.total == 0 ? viewerText("Automatic measurement", "Automatische Messung") : count + last
        let reset = viewerText("Reset click statistics", "Klickstatistik zurücksetzen")
        return HStack(spacing: 7) {
            Image(systemName: "cursorarrow.click").foregroundStyle(.mint)
            VStack(alignment: .leading, spacing: 2) {
                Text(label).font(.system(size: 13, weight: .medium))
                Text(verbatim: hint).font(.system(size: 10)).foregroundStyle(.secondary)
                    .monospacedDigit().minimumScaleFactor(0.8)
            }
            Spacer(minLength: 0)
            Text(verbatim: mean).font(.system(size: 15, weight: .semibold)).monospacedDigit()
                .layoutPriority(1)
                .accessibilityLabel(viewerText("Average ", "Durchschnitt ") + mean)
            Button(action: resetClicks) {
                Image(systemName: "arrow.counterclockwise").font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.mint).frame(width: 26, height: 26)
                    .background(.mint.opacity(0.13), in: Circle()).contentShape(Circle())
            }
            .buttonStyle(.plain).focusable(false)
            .accessibilityLabel(reset).help(reset)
        }
        .padding(.horizontal, 10).frame(height: 40)
        .background(.mint.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
        .help(viewerText("Average since connecting or resetting. Only changes near a click within 1.5 s count. Motion can also trigger a reading.",
                         "Durchschnitt seit Verbindung oder Zurücksetzen. Nur Änderungen am Klickpunkt innerhalb von 1,5 s zählen. Auch Bewegung kann eine Messung auslösen."))
    }

    private func stage(_ label: String, _ ms: Double?, _ color: Color, estimate: Bool = false) -> some View {
        let value = number(ms ?? .nan, 2, "ms")
        return HStack(spacing: 8) {
            Circle().fill(color).frame(width: 7, height: 7)
            Text(label)
            Spacer()
            Text(verbatim: (estimate && ms?.isFinite == true ? "≈ " : "") + value).monospacedDigit().fontWeight(.semibold)
        }
        .font(.system(size: 12))
        .accessibilityElement(children: .combine)
    }

    private var latencyDetails: some View {
        let frame = stats.frameLatency?.median
        return VStack(spacing: 5) {
            HStack {
                Text(viewerText("Breakdown of the median frame", "Zeiten des Medianbilds"))
                Spacer()
                Text(verbatim: "P95  " + number(stats.frameLatency?.p95Ms ?? .nan, 1, "ms"))
                    .monospacedDigit()
                    .help(viewerText("95% of presented frames were this fast or faster.", "95 % der angezeigten Bilder waren so schnell oder schneller."))
            }
            .font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary)
            if let stages = frame?.host.stages {
                stage(viewerText("Capture to encoder", "Aufnahme bis Encoder"), stages.beforeEncodeMs, .blue)
                stage(viewerText("Encoding", "Kodierung"), stages.encodeMs, .cyan)
                stage(viewerText("Waiting to send", "Bis zum Versand"), stages.afterEncodeMs, .indigo)
                stage(viewerText("Transport to Mac", "Transport zum Mac"), frame?.transportMs, .teal, estimate: true)
                    .help(viewerText("From sending to the complete frame on the Mac, including queueing and reassembly.",
                                     "Vom Versand bis zum vollständigen Bild auf dem Mac, inklusive Warteschlangen und Zusammensetzen."))
            } else {
                stage(viewerText("Host incl. encoding + network", "Host inkl. Kodierung + Netzwerk"), frame?.hostAndNetworkMs, .cyan, estimate: true)
                Text(frame == nil ? viewerText("Waiting for a displayed frame with timing data", "Warte auf ein angezeigtes Bild mit Zeitdaten") :
                        viewerText("No separate encoding timestamps for this frame", "Für dieses Bild fehlen separate Encoder-Zeitstempel"))
                    .font(.system(size: 11)).foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Spacer(minLength: 0)
            }
            stage(viewerText("Mac preparation", "Vorbereitung am Mac"), frame?.preparationMs, .orange)
            stage(viewerText("Decoding", "Dekodierung"), frame?.decodeMs, .mint)
            stage(viewerText("Rendering + display wait", "Rendern + Warten auf Anzeige"), frame?.displayMs, .purple)
            Divider()
            if stats.frameLatency?.fromEncoder == true {
                stage(viewerText("Capture → display", "Aufnahme → Anzeige"), frame?.totalMs, .cyan, estimate: true)
            } else {
                stage(viewerText("Mac arrival → display", "Mac-Empfang → Anzeige"), frame?.localMs ?? stats.onScreenMedianMs, .mint)
            }
        }
        .frame(height: 171)
    }

    var body: some View {
        let resolution = stats.size.isEmpty ? "—" : stats.size
        let frequency = stats.refreshHz > 0 ? "\(stats.refreshHz) Hz" : "— Hz"
        let format = [stats.codec, stats.chroma, hdr ? "HDR" : ""].filter { !$0.isEmpty }.joined(separator: " · ")
        let dismiss = viewerText("Close statistics", "Statistik schließen")
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: "chart.bar.fill").foregroundStyle(.cyan).accessibilityHidden(true)
                Text("Stats").font(.system(size: 14, weight: .bold))
                Text(verbatim: "\(resolution) · \(frequency)")
                    .font(.system(size: 13, weight: .medium)).monospacedDigit().foregroundStyle(.secondary)
                Spacer()
                Button(action: close) {
                    Image(systemName: "xmark.circle.fill").font(.system(size: 16))
                        .foregroundStyle(.secondary).frame(width: 24, height: 24).contentShape(Rectangle())
                }
                .buttonStyle(.plain).focusable(false).help(dismiss).accessibilityLabel(dismiss)
            }
            latencyButton
            if showLatency {
                latencyDetails
            } else {
                VStack(spacing: 10) {
                    chart(viewerText("Displayed", "Angezeigt"), number(stats.shownFps, 0, "FPS"), \.fps, .mint)
                    chart("Bitrate", number(stats.megabitsPerSecond, 1, "Mbit/s"), \.bitrate, .cyan)
                    chart("Round Trip (RTT)", number(stats.latestRoundTripMs, 1, "ms"), \.rtt, .purple,
                          warning: .latency(stats.latestRoundTripMs))
                        .help(viewerText("Mac to host and back. Orange from 50 ms, red from 100 ms.",
                                         "Vom Mac zum Host und zurück. Orange ab 50 ms, Rot ab 100 ms."))
                }
                .frame(height: 116)
                Divider()
                HStack(spacing: 8) {
                    metric(viewerText("Received", "Empfangen"), number(stats.receivedFps, 0, "FPS"))
                    metric("Decoder", number(stats.decodeMedianMs, 1, "ms"))
                    metric(viewerText("Lost frames", "Bildverluste"), String(stats.lost), warning: history.lossWarning)
                        .help(viewerText("Session total. In the last 2 s, orange from 1 new loss, red from 3.",
                                         "Gesamt seit Verbindung. In den letzten 2 s Orange ab 1 neuem Verlust, Rot ab 3."))
                }
            }
            clickStatistics
            HStack {
                if showLatency, let rtt = stats.frameLatency?.median.host.syncRTTUs, rtt > 0 {
                    Text(verbatim: viewerText("Clock estimate ±", "Uhrabgleich ±") + number(Double(rtt) / 2000, 2, "ms"))
                        .help(viewerText("Half the round trip used for clock alignment. Asymmetric routes and clock drift can affect estimates.",
                                         "Halbe Umlaufzeit beim Uhrabgleich. Unterschiedliche Hin- und Rückwege sowie Uhrendrift beeinflussen Schätzwerte."))
                } else {
                    Text(verbatim: format.isEmpty ? "—" : format)
                }
                Spacer()
                Text(showLatency ? viewerText("Video · 0.5 s", "Video · 0,5 s") : viewerText("Charts · 30 s", "Kurven · 30 s"))
            }
            .font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary)
        }
        .lineLimit(1)
        .padding(.horizontal, 16).padding(.top, 10).padding(.bottom, 13)
        .frame(width: 372)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(.white.opacity(0.16)))
        .environment(\.colorScheme, .dark)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(viewerText("Connection statistics", "Verbindungsstatistik"))
        .id(german)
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
        session.renderer?.enableClickMeasurement()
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
                                 bitrate: stats.megabitsPerSecond, rtt: stats.latestRoundTripMs, lost: stats.lost))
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
        let card = ConnectionFigures(stats: stats, history: history, hdr: session.streamHDR,
                                     clicks: session.renderer?.clickSummary ?? .init(),
                                     resetClicks: { [weak self] in
                                         guard let self else { return }
                                         self.session.renderer?.resetClickSummary()
                                         self.update(self.latest)
                                     }) { [weak session] in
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
