import AppKit
import CoreText

/// Rasterize the connection card for the video pass. Keep one instance per viewer
/// so statistics ticks reuse the background and the most recent text runs.
@MainActor
final class FastCard {
    // All coordinates are in points from the top left, including the control hit areas.
    private struct Template: Equatable {
        let scale: CGFloat
        let hdr, details, expert: Bool
        let explanation: StatsTarget?
        var extra: CGFloat { explanation == nil ? 0 : 52 }
        var height: CGFloat { (details ? 374 : 196) + extra }
        var bounds: CGRect { CGRect(x: 0, y: 0, width: 360, height: height) }
        let close = CGRect(x: 315, y: 6, width: 32, height: 32)
        var footer: CGFloat { 152 + extra }
        var expand: CGRect { CGRect(x: 266, y: footer + 5, width: 82, height: 34) }
        var more: CGRect { CGRect(x: 211, y: height - 33, width: 137, height: 28) }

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
    private let primary = CGColor(srgbRed: 0xf4 / 255, green: 0xf4 / 255, blue: 0xf6 / 255, alpha: 1)
    private let secondary = CGColor(srgbRed: 0xa3 / 255, green: 0xa3 / 255, blue: 0xab / 255, alpha: 1)
    private let divider = CGColor(gray: 1, alpha: 0.10)
    private let blue = NSColor(srgbRed: 0x89 / 255, green: 0xb4 / 255, blue: 0xfa / 255, alpha: 1)
    private let green = NSColor(srgbRed: 0xa6 / 255, green: 0xe3 / 255, blue: 0xa1 / 255, alpha: 1)
    private let lavender = NSColor(srgbRed: 0xb4 / 255, green: 0xbe / 255, blue: 0xfe / 255, alpha: 1)
    private let amber = NSColor(srgbRed: 0xf9 / 255, green: 0xe2 / 255, blue: 0xaf / 255, alpha: 1)
    private let red = NSColor(srgbRed: 0xf5 / 255, green: 0x8f / 255, blue: 0xab / 255, alpha: 1)

    private enum Style: Hashable {
        case title, label, caption, value, stage, duration
        var font: NSFont {
            switch self {
            case .title: return .systemFont(ofSize: 14, weight: .semibold)
            case .label: return .systemFont(ofSize: 12, weight: .medium)
            case .caption: return .systemFont(ofSize: 11)
            case .value: return .monospacedDigitSystemFont(ofSize: 23, weight: .semibold)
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
        c.saveGState()
        c.addPath(rounded(t.bounds, 16))
        c.clip()
        let top = CGColor(srgbRed: 0x0e / 255, green: 0x0e / 255, blue: 0x11 / 255, alpha: 0.88)
        let bottom = CGColor(srgbRed: 0x0a / 255, green: 0x0a / 255, blue: 0x0d / 255, alpha: 0.90)
        if let gradient = CGGradient(colorsSpace: c.colorSpace, colors: [top, bottom] as CFArray, locations: nil) {
            c.drawLinearGradient(gradient, start: .zero, end: CGPoint(x: 360, y: t.height), options: [])
        }
        c.restoreGState()
        c.setStrokeColor(CGColor(gray: 1, alpha: 0.16))
        c.setLineWidth(1)
        c.addPath(rounded(t.bounds.insetBy(dx: 0.5, dy: 0.5), 15.5))
        c.strokePath()
        symbol(c, "waveform.path.ecg", 14, .medium, blue, 25, 22)
        text(c, "Connection", .title, primary, 41, 27)
        symbol(c, "xmark.circle.fill", 17, .regular, .white.withAlphaComponent(0.7), t.close.midX, t.close.midY)
        c.setFillColor(divider)
        c.fill(CGRect(x: 16, y: 44, width: 328, height: 1))
        for x: CGFloat in [125, 234] { c.fill(CGRect(x: x, y: 59, width: 1, height: 80)) }
        c.fill(CGRect(x: 16, y: t.footer, width: 328, height: 1))
        text(c, "Details", .duration, blue.cgColor, 324, t.footer + 26, right: true)
        symbol(c, t.details ? "chevron.up" : "chevron.down", 10, .semibold, blue, 337, t.footer + 22)
        if let help = t.explanation {
            c.setFillColor(CGColor(gray: 1, alpha: 0.075))
            c.addPath(rounded(CGRect(x: 16, y: 149, width: 328, height: 45), 9))
            c.fillPath()
            for (i, line) in help.explanation.enumerated() {
                text(c, line, .stage, primary, 26, 168 + CGFloat(i) * 15, limit: 308)
            }
        }
        if t.details {
            c.setFillColor(divider)
            for y in [t.footer + 44, t.footer + 144] { c.fill(CGRect(x: 16, y: y, width: 328, height: 1)) }
            let more = t.expert ? "Back" : "Advanced"
            text(c, more, .label, blue.cgColor, 327, t.more.midY + 4, right: true)
            symbol(c, t.expert ? "chevron.left" : "chevron.right", 9, .semibold, blue, 338, t.more.midY)
        }
    }

    private func chart(_ c: CGContext, _ samples: [ConnectionHistory.Sample],
                       _ field: KeyPath<ConnectionHistory.Sample, Double>, _ tint: CGColor, x: CGFloat, width: CGFloat) {
        guard let last = samples.last else { return }
        let peak = max(1, samples.lazy.map { $0[keyPath: field] }.filter(\.isFinite).max() ?? 0)
        let line = CGMutablePath(), area = CGMutablePath()
        var previous: CGPoint?
        var time = 0.0
        for sample in samples {
            let value = sample[keyPath: field]
            guard value.isFinite else { previous = nil; continue }
            let x = width * (1 - (last.time - sample.time) / ConnectionHistory.duration)
            let point = CGPoint(x: x, y: 4 + 17 * (1 - max(0, value) / peak))
            if let previous, sample.time - time < 1.5 {
                line.addLine(to: point)
                area.move(to: CGPoint(x: previous.x, y: 25))
                area.addLine(to: previous)
                area.addLine(to: point)
                area.addLine(to: CGPoint(x: x, y: 25))
                area.closeSubpath()
            } else { line.move(to: point) }
            previous = point
            time = sample.time
        }
        c.saveGState()
        c.translateBy(x: x, y: 114)
        if !area.isEmpty, let top = tint.copy(alpha: 0.26), let bottom = tint.copy(alpha: 0.02),
           let gradient = CGGradient(colorsSpace: c.colorSpace, colors: [top, bottom] as CFArray, locations: nil) {
            c.saveGState()
            c.addPath(area)
            c.clip()
            c.drawLinearGradient(gradient, start: .zero, end: CGPoint(x: 0, y: 25), options: [])
            c.restoreGState()
        }
        c.setStrokeColor(tint)
        c.setLineCap(.round)
        c.setLineJoin(.round)
        c.setLineWidth(1.45)
        c.addPath(line)
        c.strokePath()
        if let p = previous {
            c.setFillColor(tint)
            c.fillEllipse(in: CGRect(x: p.x - 1.65, y: p.y - 1.65, width: 3.3, height: 3.3))
        }
        c.restoreGState()
    }

    func render(data: ConnectionValues, history: ConnectionHistory, details: Bool, expert: Bool,
                explanation: StatsTarget?, scale: CGFloat, layout: StatsLayout, focus: StatsTarget?, hdr: Bool,
                available: CGSize) -> CGImage? {
        let height: CGFloat = (details ? 374 : 196) + (explanation == nil ? 0 : 52)
        let fit = min(1, max(1, available.width - 16) / 360, max(1, available.height - 72) / height)
        let t = Template(scale: scale * fit, hdr: hdr, details: details,
                         expert: expert, explanation: explanation)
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
            drawValues(c, t, layout, data, history)
        }
        if let focus, let rect = layout.frames[focus] {
            c.setStrokeColor(blue.cgColor)
            c.setLineWidth(2)
            c.addPath(rounded(rect.insetBy(dx: -2, dy: -2), 7))
            c.strokePath()
        }
        layout.scale(by: fit)
        return c.makeImage()
    }

    private func drawValues(_ c: CGContext, _ t: Template, _ layout: StatsLayout,
                            _ data: ConnectionValues, _ history: ConnectionHistory) {
        layout.record(.close, t.close)
        layout.record(.details, t.expand)
        layout.record(.loss, CGRect(x: 16, y: t.footer + 5, width: 244, height: 34))
        text(c, data.screen, .stage, secondary, 131, 27, limit: 178)
        let colors = [green.cgColor, lavender.cgColor, blue.cgColor]
        let alert = data.warning == .high ? red : amber
        for (i, metric) in data.metrics.enumerated() {
            let left: CGFloat = [16, 138, 247][i]
            let width: CGFloat = [96, 83, 97][i]
            let rect = CGRect(x: 10 + CGFloat(i) * 112, y: 51, width: 110, height: 94)
            layout.record(metric.target, rect)
            let warn = (i == 0 && data.loss) || (i == 1 && data.ping)
            text(c, metric.label, .label, secondary, left, 72, limit: width)
            let unit = metric.value == "—" ? "" : metric.unit
            let used = text(c, metric.value, .value, warn ? alert.cgColor : primary, left, 100,
                            limit: width - (i == 0 ? 27 : 21))
            text(c, unit, .caption, secondary, left + used + 4, 100)
            chart(c, history.samples, metric.field, colors[i], x: left, width: width)
        }
        let icon = data.waiting ? "clock" : data.warning == .none ? "checkmark.circle" : "exclamationmark.circle"
        symbol(c, icon, 13, .medium, data.waiting ? .lightGray : data.warning == .none ? green : alert, 24, t.footer + 22)
        text(c, data.status, .stage, primary, 38, t.footer + 26, limit: 225)
        guard t.details else { return }
        layout.record(.expert, t.more)
        for (i, row) in data.rows.enumerated() {
            let y = t.footer + 67 + CGFloat(i) * 21 + (i > 3 ? 13 : 0)
            let width = text(c, row.value, .duration, primary, 344, y, right: true, limit: 124)
            let dot = !t.expert && (1...3).contains(i)
            if dot {
                c.setFillColor(colors[i - 1])
                c.fillEllipse(in: CGRect(x: 16, y: y - 7.5, width: 7, height: 7))
            }
            let x: CGFloat = dot ? 30 : 16
            text(c, row.label, i == 0 ? .duration : .stage, primary, x, y, limit: 336 - x - width)
            if let key = row.target {
                layout.record(key, CGRect(x: 16, y: y - 15, width: 328, height: 20))
            }
        }
        text(c, data.format,
             .caption, secondary, 16, t.more.midY + 4, limit: 190)
    }
}
