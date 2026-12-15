import AppKit
import Combine

enum StatsTarget: Hashable {
    case details, close, reset, loss, rtt, clicks, p95, sync, transport, presentation
    static let buttons: [Self] = [.details, .reset, .close]
}

final class StatsLayout {
    private(set) var frames: [StatsTarget: CGRect] = [:]
    func record(_ key: StatsTarget, _ rect: CGRect) { frames[key] = rect }
}

/// Statistics share the video render pass. Geometry, tools and accessibility use
/// the same top-left point coordinates as ViewerView.
@MainActor
final class MetalStats {
    private let session: ViewerSession
    private let renderer: VideoRenderer
    private let view: ViewerView
    private let onFailure: @MainActor () -> Void
    private lazy var fastCard = FastCard()
    private var readings = Set<AnyCancellable>()
    private var renderedScale: CGFloat = 0
    private var failed = false
    private var history = ConnectionHistory()
    private var latest = ViewerSession.Snapshot()
    private var diagnosticText = ""
    private(set) var layout = StatsLayout()
    private(set) var frame = CGRect.zero
    private(set) var visible = false
    private(set) var details = false
    private var focus: StatsTarget?
    private var localButtons = Set<Int>()
    private var drag: (start: CGPoint, origin: CGPoint, target: StatsTarget?, moved: Bool)?
    private var tooltipTags: [NSView.ToolTipTag] = []
    private var tooltipValues: [NSString] = []
    private lazy var accessibility = StatsAccessibility(view: view) { [weak self] key in self?.press(key) }

    init(session: ViewerSession, renderer: VideoRenderer, view: ViewerView, onFailure: @escaping @MainActor () -> Void) {
        self.session = session
        self.renderer = renderer
        self.view = view
        self.onFailure = onFailure
        let center = NotificationCenter.default
        view.postsFrameChangedNotifications = true
        center.publisher(for: NSView.frameDidChangeNotification, object: view)
            .sink { [weak self] _ in self?.geometryChanged() }.store(in: &readings)
        for name in [NSWindow.didChangeScreenNotification, NSWindow.didChangeBackingPropertiesNotification] {
            center.publisher(for: name, object: view.window)
                .sink { [weak self] _ in self?.screenChanged() }.store(in: &readings)
        }
        center.publisher(for: NSApplication.didChangeScreenParametersNotification)
            .sink { [weak self] _ in self?.screenChanged() }.store(in: &readings)
        center.publisher(for: NSWindow.didResignKeyNotification, object: view.window)
            .sink { [weak self] _ in self?.releaseFocus() }.store(in: &readings)
        session.$streamHDR.removeDuplicates().dropFirst().sink { [weak self] _ in
            guard let self, self.visible else { return }
            self.refresh()
            self.renderer.setNeedsRedraw()
        }.store(in: &readings)
        screenChanged()
    }

    private func screenChanged() {
        let screen = view.window?.screen
        let number = screen?.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber
        renderer.presentationDiagnostics.configureDisplay(id: number?.uint32Value,
            minimumRefreshInterval: screen?.minimumRefreshInterval ?? 0,
            maximumRefreshInterval: screen?.maximumRefreshInterval ?? 0)
        geometryChanged()
    }

    func update(_ stats: ViewerSession.Snapshot, history: ConnectionHistory) {
        guard visible else { return }
        latest = stats
        self.history = history
        refresh()
    }

    func show(_ stats: ViewerSession.Snapshot, history: ConnectionHistory) {
        guard !failed else { return }
        visible = true
        update(stats, history: history)
        renderer.setNeedsRedraw()
    }

    func hide() {
        guard visible else { return }
        visible = false
        releaseFocus()
        view.statisticsRect = .zero
        renderer.hideStats()
        clearTips()
        accessibility.hide()
        history = ConnectionHistory()
    }

    func languageChanged() {
        clearTips()
        if visible { refresh(); renderer.setNeedsRedraw() }
    }

    private func fail() {
        guard !failed else { return }
        failed = true
        hide()
        onFailure()
    }

    private func geometryChanged() {
        guard visible, !failed, !view.bounds.isEmpty else { return }
        drag = nil
        if frame.isEmpty || renderedScale != scale {
            refresh()
        } else {
            let origin = clamp(frame.origin)
            guard origin != frame.origin else { return }
            frame.origin = origin
            renderer.moveStats(to: pixels)
            updateControls(geometry: true)
        }
        renderer.setNeedsRedraw()
    }

    private var scale: CGFloat { view.window?.backingScaleFactor ?? 1 }
    private var pixels: CGPoint { CGPoint(x: (frame.minX * scale).rounded(), y: (frame.minY * scale).rounded()) }

    private func refresh() {
        guard visible, !failed, !view.bounds.isEmpty else { return }
        let next = StatsLayout()
        if details {
            let d = renderer.presentationDiagnostics.snapshot()
            let maximum = d.maximumMs.map { String(format: "%.2f ms", locale: Locale(identifier: viewerUsesGerman() ? "de_DE" : "en_US"), $0) } ?? "—"
            let grid = d.gridRuns.map(String.init) ?? "—"
            diagnosticText = "GPU → " + viewerText("display", "Anzeige") + " max \(maximum)   >10 ms  \(d.over10Ms)   "
                + viewerText("Grid", "Raster") + "  \(grid)"
        }
        guard let image = fastCard.render(stats: latest, history: history, clicks: renderer.clickSummary,
            details: details, diagnostics: diagnosticText, scale: scale, layout: next, focus: focus, hdr: renderer.hdr)
        else { return fail() }
        publish(image, layout: next, scale: scale)
    }

    private func publish(_ image: CGImage, layout next: StatsLayout, scale: CGFloat) {
        let size = CGSize(width: CGFloat(image.width) / scale, height: CGFloat(image.height) / scale)
        let bounds = CGRect(origin: .zero, size: size)
        guard StatsTarget.buttons.allSatisfy({ key in
            guard let rect = next.frames[key] else { return false }
            return !rect.isEmpty && bounds.contains(rect)
        }) else { return fail() }
        let previous = frame
        let start = frame.isEmpty ? CGPoint(x: floor((view.bounds.width - size.width) / 2), y: 68) : frame.origin
        frame.size = size
        frame.origin = clamp(start)
        guard renderer.uploadStats(image, at: pixels, shaderFailure: { [weak self] in self?.fail() })
        else { return fail() }
        let changed = previous != frame || renderedScale != scale || layout.frames != next.frames
        renderedScale = scale
        layout = next
        updateControls(geometry: changed)
        // Most uploads ride the next video frame. Refresh a paused stream only if the
        // current revision is still missing after several normal 120 Hz intervals.
        let revision = renderer.statsRevisions.uploaded
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.035) { [weak self] in
            guard let self, self.visible, !self.failed else { return }
            let state = self.renderer.statsRevisions
            if state.uploaded == revision && state.displayed < revision { self.renderer.setNeedsRedraw() }
        }
    }

    private var labels: [StatsTarget: String] {
        [.close: viewerText("Close statistics", "Statistik schließen"),
         .details: details ? viewerText("Show graphs", "Kurven anzeigen") :
                             viewerText("Show video latency by stage", "Bildlatenz aufschlüsseln"),
         .reset: viewerText("Reset click statistics", "Klickstatistik zurücksetzen"),
         .loss: viewerText("New losses in the last two seconds", "Neue Verluste der letzten zwei Sekunden"),
         .rtt: viewerText("Round trip from Mac to host and back", "Vom Mac zum Host und zurück"),
         .clicks: viewerText("Changes near a click within 1.5 s, including motion", "Änderungen nahe dem Klick innerhalb von 1,5 s, auch durch Bewegung"),
         .presentation: viewerText(
            "GPU end to presentation, session maximum and frames over 10 ms. Grid counts runs of 30 or more refresh-aligned intervals on a fixed-rate display.",
            "GPU-Ende bis Anzeige, Sitzungsmaximum und Bilder über 10 ms. Raster zählt Folgen ab 30 taktsynchronen Abständen bei fester Bildwiederholrate."),
         .sync: viewerText("Clock alignment uncertainty from half the round trip", "Unsicherheit des Uhrabgleichs aus der halben Umlaufzeit"),
         .transport: viewerText("Includes queueing and reassembly on the Mac", "Einschließlich Warteschlangen und Zusammensetzen auf dem Mac"),
         .p95: viewerText("95% of presented frames took this long or less.",
                          "95 % der angezeigten Bilder waren so schnell oder schneller.")]
    }

    private func clearTips() {
        for tag in tooltipTags { view.removeToolTip(tag) }
        tooltipTags.removeAll()
        tooltipValues.removeAll()
    }

    private func updateControls(geometry: Bool) {
        view.statisticsRect = frame
        let rects = layout.frames.mapValues { $0.offsetBy(dx: frame.minX, dy: frame.minY) }
        let names = labels
        if geometry || tooltipTags.isEmpty {
            clearTips()
            for (key, rect) in rects {
                guard let help = names[key] else { continue }
                let value = help as NSString
                tooltipValues.append(value)
                tooltipTags.append(view.addToolTip(rect, owner: value, userData: nil))
            }
        }
        let fps = String(format: "%.0f FPS", latest.shownFps)
        var summary = "Stats, \(latest.size), \(fps)"
        if let times = latest.frameLatency {
            summary += String(format: ", Median %.2f ms, P95 %.2f ms", times.medianMs, times.p95Ms)
            if details {
                summary += viewerText(", Mac preparation, decoding, rendering and display wait",
                                      ", Vorbereitung, Dekodierung, Rendern und Warten auf Anzeige")
                summary += String(format: " %.2f ms, %.2f ms, %.2f ms", times.median.preparationMs,
                                  times.median.decodeMs, times.median.displayMs)
            }
        }
        if details, !diagnosticText.isEmpty { summary += ", " + diagnosticText }
        accessibility.update(labels: names, frames: rects, summary: summary, card: frame, focused: focus)
    }

    private func clamp(_ point: CGPoint) -> CGPoint {
        let right = view.bounds.width - frame.width - 8
        let bottom = view.bounds.height - frame.height - 8
        return CGPoint(x: max(8, min(right, point.x.rounded())), y: max(64, min(bottom, point.y.rounded())))
    }

    private func move(to point: CGPoint) {
        let dest = clamp(point)
        guard frame.origin != dest else { return }
        frame.origin = dest
        renderer.moveStats(to: pixels)
        updateControls(geometry: true)
    }

    private var focused: Bool {
        guard let clip = view.superview else { return false }
        return view.window?.firstResponder === clip
    }

    func releaseFocus() {
        localButtons.removeAll()
        drag = nil
        if focused { view.window?.makeFirstResponder(view) }
        guard focus != nil else { return }
        focus = nil
        if visible { refresh(); renderer.setNeedsRedraw() }
    }

    func route(_ event: NSEvent) -> Bool {
        guard visible, !view.capturing else { return false }
        switch event.type {
        case .leftMouseDown, .leftMouseDragged, .leftMouseUp:
            let point = view.convert(event.locationInWindow, from: nil)
            if event.type == .leftMouseDown {
                guard frame.contains(point) else { releaseFocus(); return false }
                view.window?.makeFirstResponder(view.superview)
            }
            return pointer(event.type, point)
        case .rightMouseDown, .otherMouseDown:
            let local = frame.contains(view.convert(event.locationInWindow, from: nil))
            if local { localButtons.insert(event.buttonNumber) }
            else { localButtons.remove(event.buttonNumber) }
            return local
        case .rightMouseDragged, .otherMouseDragged:
            return localButtons.contains(event.buttonNumber)
        case .rightMouseUp, .otherMouseUp:
            return localButtons.remove(event.buttonNumber) != nil
        case .scrollWheel, .magnify:
            return frame.contains(view.convert(event.locationInWindow, from: nil))
        case .keyDown:
            guard focused, event.modifierFlags.intersection([.command, .control, .option]).isEmpty else { return false }
            if event.keyCode == 53 { releaseFocus(); return true }
            if event.isARepeat && !(123...126).contains(event.keyCode) {
                return [36, 48, 49, 76].contains(event.keyCode)
            }
            return key(event.keyCode, reverse: event.modifierFlags.contains(.shift))
        default: return false
        }
    }

    func press(_ key: StatsTarget) {
        guard visible else { return }
        switch key {
        case .close: session.showStats = false; return
        case .details: details.toggle()
        case .reset: renderer.resetClickSummary()
        default: return
        }
        refresh()
        renderer.setNeedsRedraw()
    }

    private func hit(_ p: CGPoint) -> StatsTarget? {
        let local = CGPoint(x: p.x - frame.minX, y: p.y - frame.minY)
        return StatsTarget.buttons.first { key in
            guard let box = layout.frames[key], box.contains(local) else { return false }
            return key != .reset || hypot(local.x - box.midX, local.y - box.midY) <= box.width / 2
        }
    }

    // Only a gesture that began inside the card belongs to it, through release.
    @discardableResult
    func pointer(_ type: NSEvent.EventType, _ point: CGPoint) -> Bool {
        guard visible else { return false }
        if type == .leftMouseDown {
            guard frame.contains(point) else { return false }
            drag = (point, frame.origin, hit(point), false)
            return true
        }
        guard let start = drag else { return false }
        let dx = point.x - start.start.x, dy = point.y - start.start.y
        let moved = start.moved || hypot(dx, dy) >= 4
        if moved {
            drag?.moved = true
            move(to: CGPoint(x: start.origin.x + dx, y: start.origin.y + dy))
        }
        if type == .leftMouseUp {
            drag = nil
            if !moved, let target = start.target, target == hit(point) {
                if focused { focus = target }
                press(target)
            }
        }
        return true
    }

    @discardableResult
    func key(_ code: UInt16, reverse: Bool = false) -> Bool {
        guard visible else { return false }
        switch code {
        case 48:
            let list = StatsTarget.buttons
            let current = focus.flatMap { list.firstIndex(of: $0) } ?? (reverse ? 0 : -1)
            focus = list[(current + (reverse ? -1 : 1) + list.count) % list.count]
            refresh()
            renderer.setNeedsRedraw()
        case 36, 49, 76: press(focus ?? .details)
        case 123...126:
            let step: CGFloat = reverse ? 1 : 12
            move(to: CGPoint(x: frame.minX + (code == 123 ? -step : code == 124 ? step : 0),
                             y: frame.minY + (code == 126 ? -step : code == 125 ? step : 0)))
        default: return false
        }
        return true
    }
}
