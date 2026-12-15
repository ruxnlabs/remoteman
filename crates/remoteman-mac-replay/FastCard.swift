import AppKit
import CoreText

/// Rasterize the connection card for the video pass. Keep one instance per viewer
/// so statistics ticks reuse the background and the most recent text runs.
@MainActor
final class FastCard {
    // All coordinates are in points from the top left, including the control hit areas.
    private struct Template: Equatable {
        let scale: CGFloat
        let hdr, german, details: Bool
        var height: CGFloat { details ? 368 : 347 }
        var clicksY: CGFloat { height - 77 }
        var bounds: CGRect { CGRect(x: 0, y: 0, width: 372, height: height) }
        let close = CGRect(x: 332, y: 10, width: 24, height: 24)
        let latency = CGRect(x: 16, y: 44, width: 340, height: 36)
        var reset: CGRect { CGRect(x: 320, y: clicksY + 7, width: 26, height: 26) }

        func bitmap() -> CGContext? {
            guard scale.isFinite, scale > 0, max(bounds.width, height) * scale <= 16384,
                  let space = CGColorSpace(name: hdr ? CGColorSpace.displayP3 : CGColorSpace.sRGB) else { return nil }
            let w = Int(ceil(bounds.width * scale)), h = Int(ceil(height * scale))
            let format = CGBitmapInfo.byteOrder32Big.rawValue | CGImageAlphaInfo.premultipliedLast.rawValue
            guard let c = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8,
                                    bytesPerRow: w * 4, space: space, bitmapInfo: format) else { return nil }
            c.translateBy(x: 0, y: CGFloat(h))
            c.scaleBy(x: scale, y: -scale)
            return c
        }
    }

    private var background: (key: Template, bitmap: CGContext)?
    private let primary = CGColor(gray: 1, alpha: 0.90)
    private let secondary = CGColor(gray: 1, alpha: 0.60)
    private let white = CGColor(gray: 1, alpha: 1)
    private let divider = CGColor(gray: 1, alpha: 0.17)
    private let cyan = NSColor.systemCyan
    private let mint = NSColor.systemMint
    // Keep small warning numbers legible against the dark card.
    private let warningRed = NSColor(srgbRed: 1, green: 0.44, blue: 0.41, alpha: 1)

    private enum Style: Hashable {
        case title, heading, resolution, hint, count, label, caption, percentile, value, total, stage, duration

        var font: NSFont {
            switch self {
            case .title: return .systemFont(ofSize: 14, weight: .bold)
            case .heading: return .systemFont(ofSize: 13, weight: .medium)
            case .resolution: return .monospacedDigitSystemFont(ofSize: 13, weight: .medium)
            case .hint: return .systemFont(ofSize: 10)
            case .count: return .monospacedDigitSystemFont(ofSize: 10, weight: .regular)
            case .label: return .systemFont(ofSize: 11, weight: .medium)
            case .caption: return .systemFont(ofSize: 11)
            case .percentile: return .monospacedDigitSystemFont(ofSize: 11, weight: .medium)
            case .value: return .monospacedDigitSystemFont(ofSize: 14, weight: .semibold)
            case .total: return .monospacedDigitSystemFont(ofSize: 15, weight: .semibold)
            case .stage: return .systemFont(ofSize: 12)
            case .duration: return .monospacedDigitSystemFont(ofSize: 12, weight: .semibold)
            }
        }
    }

    private struct Label: Hashable {
        let text: String
        let style: Style
    }
    private var lines: [Label: (line: CTLine, width: CGFloat)] = [:]

    // Return the occupied width so adjacent labels and tooltips follow the actual digits.
    @discardableResult
    private func text(_ c: CGContext, _ string: String, _ style: Style, _ color: CGColor,
                      _ x: CGFloat, _ baseline: CGFloat, right: Bool = false, limit: CGFloat = 340) -> CGFloat {
        let key = Label(text: string, style: style)
        if lines[key] == nil {
            if lines.count >= 192 { lines.removeAll(keepingCapacity: true) }
            let attributed = NSAttributedString(string: string, attributes: [
                .font: style.font, NSAttributedString.Key(kCTForegroundColorFromContextAttributeName as String): true
            ])
            let line = CTLineCreateWithAttributedString(attributed)
            lines[key] = (line, CGFloat(CTLineGetTypographicBounds(line, nil, nil, nil)))
        }
        guard let (line, width) = lines[key], width > 0, limit > 0 else { return 0 }
        let factor = min(1, limit / width)
        let scale = c.ctm.a
        let used = min(limit, ceil(width * scale) / scale)
        c.setFillColor(color)
        c.textMatrix = CGAffineTransform(scaleX: factor, y: -max(0.8, factor))
        c.textPosition = CGPoint(x: ceil(x * scale) / scale - (right ? used : 0),
                                 y: ceil(baseline * scale) / scale)
        CTLineDraw(line, c)
        return used
    }

    private func symbol(_ c: CGContext, _ name: String, _ size: CGFloat, _ weight: NSFont.Weight,
                        _ color: NSColor, _ x: CGFloat, _ y: CGFloat) {
        let config = NSImage.SymbolConfiguration(pointSize: size, weight: weight)
            .applying(.init(paletteColors: [color])).applying(.preferringMonochrome())
        guard let image = NSImage(systemSymbolName: name, accessibilityDescription: nil)?
                .withSymbolConfiguration(config) else { return }
        let rect = CGRect(x: x - image.size.width / 2, y: y - image.size.height / 2,
                          width: image.size.width, height: image.size.height)
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(cgContext: c, flipped: true)
        image.draw(in: rect, from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
        NSGraphicsContext.restoreGraphicsState()
    }

    private func rounded(_ rect: CGRect, _ radius: CGFloat) -> CGPath {
        CGPath(roundedRect: rect, cornerWidth: radius, cornerHeight: radius, transform: nil)
    }

    private func drawTemplate(_ c: CGContext, _ t: Template) {
        c.clear(t.bounds)
        // Approximate the mean tone of regularMaterial in a dark card.
        c.setFillColor(CGColor(srgbRed: 0.188, green: 0.188, blue: 0.188, alpha: 1))
        c.addPath(rounded(t.bounds, 16))
        c.fillPath()
        c.setStrokeColor(CGColor(gray: 1, alpha: 0.16))
        c.setLineWidth(1)
        c.addPath(rounded(t.bounds.insetBy(dx: 0.5, dy: 0.5), 15.5))
        c.strokePath()
        symbol(c, "chart.bar.fill", 13, .regular, cyan, 26, 22)
        text(c, "Stats", .title, primary, 43.5, 27.5)
        symbol(c, "xmark.circle.fill", 16, .regular, .white.withAlphaComponent(0.60), t.close.midX, t.close.midY)

        c.setFillColor(cyan.withAlphaComponent(0.10).cgColor)
        c.addPath(rounded(t.latency, 8))
        c.fillPath()
        symbol(c, "timer", 13, .medium, cyan, 34, 62)
        text(c, t.german ? "Bildlatenz" : "Video latency", .heading, primary, 48.5, 60.5)
        symbol(c, t.details ? "chevron.up" : "chevron.down", 11, .bold, cyan, 340, 62)

        if t.details {
            text(c, t.german ? "Zeiten des Medianbilds" : "Breakdown of the median frame", .label, secondary, 16, 101)
        } else {
            text(c, t.german ? "Angezeigt" : "Displayed", .label, secondary, 16, 101)
            text(c, "Bitrate", .label, secondary, 16, 143)
            text(c, "Round Trip (RTT)", .label, secondary, 16, 185)
            text(c, t.german ? "Empfangen" : "Received", .label, secondary, 16, 238)
            text(c, "Decoder", .label, secondary, 132, 238)
            text(c, t.german ? "Bildverluste" : "Lost frames", .label, secondary, 248, 238)
            c.setFillColor(CGColor(gray: 1, alpha: 0.10))
            for y in [90, 132, 174] {
                for tick in 0..<6 {
                    c.fill(CGRect(x: 140 + 36 * tick, y: y, width: 1, height: 32))
                }
            }
        }
        c.setFillColor(divider)
        c.fill(CGRect(x: 16, y: t.details ? 242 : 216, width: 340, height: 1))

        let y = t.clicksY
        c.setFillColor(mint.withAlphaComponent(0.08).cgColor)
        c.addPath(rounded(CGRect(x: 16, y: y, width: 340, height: 40), 8))
        c.fillPath()
        c.setFillColor(mint.withAlphaComponent(0.13).cgColor)
        c.fillEllipse(in: t.reset)
        symbol(c, "cursorarrow.click", 13, .regular, mint, 33.5, y + 20)
        symbol(c, "arrow.counterclockwise", 12, .semibold, mint, t.reset.midX, t.reset.midY)
        let period = t.details ? (t.german ? "Video · 0,5 s" : "Video · 0.5 s") :
                                 (t.german ? "Kurven · 30 s" : "Charts · 30 s")
        text(c, period, .label, secondary, 356, y + 61, right: true)
    }

    private func chart(_ c: CGContext, _ samples: [ConnectionHistory.Sample],
                       _ field: KeyPath<ConnectionHistory.Sample, Double>, _ tint: CGColor, _ y: CGFloat) {
        guard let last = samples.last else { return }
        let peak = max(1, samples.lazy.map { $0[keyPath: field] }.filter(\.isFinite).max() ?? 0)
        let line = CGMutablePath(), area = CGMutablePath()
        var previous: CGPoint?
        var time = 0.0
        for sample in samples {
            let value = sample[keyPath: field]
            guard value.isFinite else { previous = nil; continue }
            let x = 216 * (1 - (last.time - sample.time) / ConnectionHistory.duration)
            let point = CGPoint(x: x, y: 3 + 26 * (1 - value / peak))
            if let previous, sample.time - time < 1.5 {
                line.addLine(to: point)
                area.move(to: CGPoint(x: previous.x, y: 32))
                area.addLine(to: previous)
                area.addLine(to: point)
                area.addLine(to: CGPoint(x: x, y: 32))
                area.closeSubpath()
            } else { line.move(to: point) }
            previous = point
            time = sample.time
        }
        c.saveGState()
        c.translateBy(x: 140, y: y)
        if !area.isEmpty, let top = tint.copy(alpha: 0.26), let bottom = tint.copy(alpha: 0.02),
           let gradient = CGGradient(colorsSpace: c.colorSpace, colors: [top, bottom] as CFArray, locations: nil) {
            c.saveGState()
            c.addPath(area)
            c.clip()
            c.drawLinearGradient(gradient, start: .zero, end: CGPoint(x: 0, y: 32), options: [])
            c.restoreGState()
        }
        c.setStrokeColor(tint)
        c.setLineCap(.round)
        c.setLineJoin(.round)
        c.setLineWidth(1.7)
        c.addPath(line)
        c.strokePath()
        if let p = previous {
            c.setFillColor(tint)
            c.fillEllipse(in: CGRect(x: p.x - 2.5, y: p.y - 2.5, width: 5, height: 5))
        }
        c.restoreGState()
    }

    func render(stats: ViewerSession.Snapshot, history: ConnectionHistory, clicks: VideoRenderer.ClickSummary,
                details: Bool, diagnostics: String, scale: CGFloat, layout: StatsLayout,
                focus: StatsTarget?, hdr: Bool) -> CGImage? {
        let t = Template(scale: scale, hdr: hdr, german: viewerUsesGerman(), details: details)
        guard let c = t.bitmap(), let pixels = c.data else { return nil }
        guard let dark = NSAppearance(named: .darkAqua) else { return nil }
        dark.performAsCurrentDrawingAppearance {
            if background?.key != t, let base = t.bitmap() {
                drawTemplate(base, t)
                base.flush()
                background = (t, base)
            }
            if let base = background, base.key == t, let data = base.bitmap.data {
                pixels.copyMemory(from: data, byteCount: c.bytesPerRow * c.height)
            } else { drawTemplate(c, t) }
            drawValues(c, t, layout, stats, history, clicks, diagnostics)
        }
        if let focus, let rect = layout.frames[focus] {
            c.setStrokeColor(cyan.cgColor)
            c.setLineWidth(2)
            c.addPath(rounded(rect.insetBy(dx: -2, dy: -2), 7))
            c.strokePath()
        }
        return c.makeImage()
    }

    private func drawValues(_ c: CGContext, _ t: Template, _ layout: StatsLayout, _ s: ViewerSession.Snapshot,
                            _ history: ConnectionHistory, _ clicks: VideoRenderer.ClickSummary, _ diagnostics: String) {
        let de = t.german
        let locale = Locale(identifier: de ? "de_DE" : "en_US")
        func number(_ value: Double?, _ digits: Int = 1, _ unit: String = "ms") -> String {
            guard let value, value.isFinite else { return "—" }
            return String(format: "%.\(digits)f", locale: locale, value) + " " + unit
        }
        layout.record(.close, t.close)
        layout.record(.details, t.latency)
        layout.record(.reset, t.reset)
        let resolution = s.size.isEmpty ? "—" : s.size
        let hz = s.refreshHz > 0 ? "\(s.refreshHz)" : "—"
        text(c, "\(resolution) · \(hz) Hz", .resolution, secondary, 88.5, 27, limit: 226)
        let frame = s.frameLatency?.median
        let fromEncoder = s.frameLatency?.fromEncoder == true
        let range = fromEncoder
            ? (de ? "Ende der Kodierung → Anzeige" : "End of encoding → display")
            : (de ? "Aufnahme → Anzeige" : "Capture → display")
        let total = s.frameLatency.map { "≈ " + number($0.medianMs) } ?? "—"
        let width = text(c, total, .total, primary, 326.5, 67.5, right: true, limit: 100)
        let medianWidth = text(c, "Median", .caption, secondary, 319.5 - width, 66, right: true)
        text(c, range, .hint, secondary, 48.5, 73.5, limit: 264 - width - medianWidth)

        if t.details {
            let p95 = "P95  " + number(s.frameLatency?.p95Ms)
            let w = text(c, p95, .percentile, secondary, 356, 101, right: true, limit: 143)
            layout.record(.p95, CGRect(x: 356 - w, y: 90, width: w, height: 14))
            func stage(_ label: String, _ ms: Double?, _ color: NSColor, _ y: CGFloat, estimate: Bool = false) {
                c.setFillColor(color.cgColor)
                c.fillEllipse(in: CGRect(x: 16, y: y - 8, width: 7, height: 7))
                let value = (estimate && ms?.isFinite == true ? "≈ " : "") + number(ms, 2)
                let width = text(c, value, .duration, primary, 356, y, right: true, limit: 134)
                text(c, label, .stage, primary, 31, y, limit: 317 - width)
            }
            if let stages = frame?.host.stages {
                stage(de ? "Aufnahme bis Encoder" : "Capture to encoder", stages.beforeEncodeMs, .systemBlue, 120)
                stage(de ? "Kodierung" : "Encoding", stages.encodeMs, cyan, 139)
                stage(de ? "Bis zum Versand" : "Waiting to send", stages.afterEncodeMs, .systemIndigo, 158)
                stage(de ? "Transport zum Mac" : "Transport to Mac", frame?.transportMs, .systemTeal, 177, estimate: true)
                layout.record(.transport, CGRect(x: 16, y: 164, width: 340, height: 17))
            } else {
                stage(de ? "Host inkl. Kodierung + Netzwerk" : "Host incl. encoding + network",
                      frame?.hostAndNetworkMs, cyan, 120, estimate: true)
                let hint = frame == nil
                    ? (de ? "Warte auf ein angezeigtes Bild mit Zeitdaten" : "Waiting for a displayed frame with timing data")
                    : (de ? "Für dieses Bild fehlen separate Encoder-Zeitstempel" : "No separate encoding timestamps for this frame")
                text(c, hint, .caption, secondary, 16, 139)
            }
            stage(de ? "Vorbereitung am Mac" : "Mac preparation", frame?.preparationMs, .systemOrange, 196)
            stage(de ? "Dekodierung" : "Decoding", frame?.decodeMs, mint, 215)
            stage(de ? "Rendern + Warten auf Anzeige" : "Rendering + display wait", frame?.displayMs, .systemPurple, 234)
            if fromEncoder {
                stage(de ? "Aufnahme → Anzeige" : "Capture → display", frame?.totalMs, cyan, 260, estimate: true)
            } else {
                stage(de ? "Mac-Empfang → Anzeige" : "Mac arrival → display", frame?.localMs ?? s.onScreenMedianMs, mint, 260)
            }
            text(c, diagnostics, .caption, primary, 16, 280, limit: 340)
            layout.record(.presentation, CGRect(x: 16, y: 267, width: 340, height: 18))
        } else {
            func metric(_ value: String, _ x: CGFloat, _ y: CGFloat, _ warning: ConnectionHistory.Warning = .none) {
                let color: NSColor = warning == .high ? warningRed : .systemOrange
                let w = text(c, value, .value, warning == .none ? white : color.cgColor,
                             x, y, limit: warning == .none ? 108 : 90)
                if warning != .none {
                    symbol(c, "exclamationmark.triangle.fill", 11, .regular, color, x + w + 11, y - 5)
                }
            }
            let rtt = ConnectionHistory.Warning.latency(s.latestRoundTripMs)
            let color: NSColor = rtt == .high ? warningRed : rtt == .elevated ? .systemOrange : .systemPurple
            metric(number(s.shownFps, 0, "FPS"), 16, 119)
            metric(number(s.megabitsPerSecond, 1, "Mbit/s"), 16, 161)
            metric(number(s.latestRoundTripMs), 16, 203, rtt)
            metric(number(s.receivedFps, 0, "FPS"), 16, 257)
            metric(number(s.decodeMedianMs), 132, 257)
            metric(String(s.lost), 248, 257, history.lossWarning)
            chart(c, history.samples, \.fps, mint.cgColor, 90)
            chart(c, history.samples, \.bitrate, cyan.cgColor, 132)
            chart(c, history.samples, \.rtt, color.cgColor, 174)
            layout.record(.rtt, CGRect(x: 16, y: 174, width: 340, height: 32))
            layout.record(.loss, CGRect(x: 248, y: 227, width: 108, height: 33))
        }

        let y = t.clicksY
        let mean = clicks.meanMs.map { (de ? "Ø " : "Avg ") + number($0) } ?? "—"
        let meanWidth = text(c, mean, .total, primary, 313, y + 25.5, right: true, limit: 123)
        let available = 313 - meanWidth - 14 - 48
        let title = de ? "Klick → Bildänderung" : "Click → picture change"
        var hint = de ? "Automatische Messung" : "Automatic measurement"
        if clicks.total > 0 {
            hint = "\(clicks.matched)" + (de ? " von " : " of ") + "\(clicks.total)" + (de ? " Klick" : " click")
            if clicks.total != 1 { hint += "s" }
            if let last = clicks.lastMs { hint += (de ? " · Zuletzt " : " · Last ") + number(last) }
        }
        let titleWidth = text(c, title, .heading, primary, 48, y + 17.5, limit: available)
        let hintWidth = text(c, hint, .count, secondary, 48, y + 32.5, limit: available)
        layout.record(.clicks, CGRect(x: 48, y: y + 4.5, width: max(titleWidth, hintWidth), height: 31))
        if t.details, let rtt = frame?.host.syncRTTUs, rtt > 0 {
            let estimate = (de ? "Uhrabgleich ±" : "Clock estimate ±") + number(Double(rtt) / 2000, 2)
            let width = text(c, estimate, .label, secondary, 16, y + 61, limit: 256)
            layout.record(.sync, CGRect(x: 16, y: y + 50, width: width, height: 14))
        } else {
            let format = [s.codec, s.chroma, t.hdr ? "HDR" : ""].filter { !$0.isEmpty }.joined(separator: " · ")
            text(c, format.isEmpty ? "—" : format, .label, secondary, 16, y + 61, limit: 256)
        }
    }
}
