import AppKit
import Combine

enum StatsTarget: Hashable {
    case fps, rtt, latency, details, close, expert, loss, transport, presentation, click, cursor
    static let metrics: [Self] = [.fps, .rtt, .latency]
    static let buttons: [Self] = metrics + [.details, .expert, .close]
    var explanation: [String] {
        switch self {
        case .fps:
            return [viewerText("Video frames displayed on this Mac each second.", "So viele Videobilder zeigt der Mac pro Sekunde."),
                    viewerText("A still desktop can give a lower reading.", "Bei ruhendem Desktop sind niedrige Werte normal.")]
        case .rtt:
            return [viewerText("The latest round trip to the host and back.", "Zeit für eine Nachricht zum Rechner und zurück."),
                    viewerText("Video processing is measured separately.", "Die Videoverarbeitung wird separat gemessen.")]
        case .latency:
            return [viewerText("Estimated median from capture to display.", "Geschätzter Median von Aufnahme bis Anzeige."),
                    viewerText("Excludes input and the app’s response time.", "Eingabe und App-Reaktion sind nicht enthalten.")]
        default: return []
        }
    }
}

final class StatsLayout {
    private(set) var frames: [StatsTarget: CGRect] = [:]
    func record(_ key: StatsTarget, _ rect: CGRect) { frames[key] = rect }
    var buttons: [StatsTarget] { StatsTarget.buttons.filter { frames[$0] != nil } }
    func scale(by factor: CGFloat) {
        if factor != 1 { frames = frames.mapValues { $0.applying(.init(scaleX: factor, y: factor)) } }
    }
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
    private var summary = ""
    private var viewport = CGSize.zero
    private var positioned = false
    private(set) var explanation: StatsTarget?
    private(set) var expert = false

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
        session.pointerCaptured = { [weak self] _ in
            guard let self, self.visible else { return }
            self.drag = nil
            self.update(self.latest, history: self.history)
            self.renderer.setNeedsRedraw()
        }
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
        if expert { renderer.measureInputs(true) }
        update(stats, history: history)
        renderer.setNeedsRedraw()
    }

    func hide() {
        guard visible else { return }
        visible = false
        renderer.measureInputs(false)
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
        if frame.isEmpty || renderedScale != scale || view.bounds.size != viewport {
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
        viewport = view.bounds.size
        var input = VideoRenderer.InputReadings()
        var context = ConnectionValues.InputContext()
        if expert {
            input = renderer.inputReadings()
            context = .init(captured: view.capturing, captureEnabled: InputSettings.captured,
                            interactive: session.input != nil, local: session.pointerHere,
                            hidden: session.hostCursorAt?.visible == false ||
                                (view.capturing && renderer.capturedCursorPoint(in: viewport) == nil),
                            motion: session.has("cursor_motion_v1"), receipts: session.has("cursor_click_v1"))
        }
        let data = ConnectionValues(latest, history, hdr: renderer.hdr, details: details, expert: expert, input: input,
                                    context: context, diagnostics: expert ? renderer.presentationDiagnostics.snapshot() : nil)
        summary = data.summary
        guard let image = fastCard.render(data: data, history: history, details: details, expert: expert,
            explanation: explanation, scale: scale, layout: next, focus: focus, hdr: renderer.hdr, available: cardArea.size)
        else { return fail() }
        publish(image, layout: next, scale: scale)
    }

    private func publish(_ image: CGImage, layout next: StatsLayout, scale: CGFloat) {
        let size = CGSize(width: CGFloat(image.width) / scale, height: CGFloat(image.height) / scale)
        let bounds = CGRect(origin: .zero, size: size)
        guard StatsTarget.buttons.filter({ $0 != .expert || details }).allSatisfy({ key in
            guard let rect = next.frames[key] else { return false }
            return !rect.isEmpty && bounds.contains(rect)
        }) else { return fail() }
        let previous = frame
        let start = positioned ? frame.origin : CGPoint(x: view.bounds.width - size.width - 17, y: 73)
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
        var names: [StatsTarget: String] = [
            .close: viewerText("Close statistics", "Statistik schließen"),
            .details: details ? viewerText("Hide details", "Details ausblenden") : viewerText("Show details", "Details anzeigen"),
            .expert: expert ? viewerText("Back to details", "Zurück zu Details") : viewerText("Advanced statistics", "Expertenwerte"),
            .loss: viewerText("New losses over the last 30 seconds or since connecting.", "Neue Bildverluste in den letzten 30 Sekunden oder seit Verbindung."),
            .click: viewerText("Last mouse-down in the picture on the Mac until confirmation from Windows.",
                               "Vom Drücken der Maustaste im Bild am Mac bis zur Bestätigung durch Windows."),
            .cursor: viewerText("Last active interval. Mouse or trackpad input until the captured pointer visibly moves on the Mac.",
                                "Letzter aktiver Zeitraum. Vom Maus- oder Trackpadsignal bis zur sichtbaren Bewegung des eingefangenen Zeigers am Mac."),
            .presentation: viewerText("Longest time from GPU completion to display in this session.",
                                      "Längste Zeit von GPU-Ende bis Anzeige in dieser Sitzung."),
            .transport: viewerText("Includes queueing and reassembly on the Mac.", "Einschließlich Warteschlangen und Zusammensetzen am Mac.")
        ]
        for key in StatsTarget.metrics { names[key] = key.explanation.joined(separator: " ") }
        return names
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
        accessibility.update(labels: names, frames: rects, summary: summary, card: frame, focused: focus)
    }

    // Captured motion cannot enter the black bars around the picture.
    private var cardArea: CGRect {
        guard view.capturing else { return view.bounds }
        return view.bounds.intersection(renderer.videoRect(in: view.bounds.size))
    }

    private func clamp(_ point: CGPoint) -> CGPoint {
        let area = cardArea
        let right = area.maxX - frame.width - 8
        let bottom = area.maxY - frame.height - 8
        return CGPoint(x: max(ceil(area.minX) + 8, min(floor(right), point.x.rounded())),
                       y: max(64, ceil(area.minY) + 8, min(floor(bottom), point.y.rounded())))
    }

    private func move(to point: CGPoint) {
        let dest = clamp(point)
        guard frame.origin != dest else { return }
        positioned = true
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

    func route(_ event: NSEvent, captured: Bool) -> Bool {
        guard visible else { return false }
        func position() -> CGPoint? {
            captured ? renderer.capturedCursorPoint(in: view.bounds.size) : view.convert(event.locationInWindow, from: nil)
        }
        switch event.type {
        case .leftMouseDown, .rightMouseDown, .otherMouseDown:
            let button = event.buttonNumber
            localButtons.remove(button)
            guard let point = position(), frame.contains(point) else {
                if event.type == .leftMouseDown, !captured { releaseFocus() }
                return false
            }
            localButtons.insert(button)
            if event.type == .leftMouseDown {
                // Changing the first responder would release the captured mouse.
                if !captured { view.window?.makeFirstResponder(view.superview) }
                pointer(event.type, point)
            }
            return true
        case .leftMouseDragged, .rightMouseDragged, .otherMouseDragged, .leftMouseUp, .rightMouseUp, .otherMouseUp:
            // Ownership follows the down, even past the card edge or a cursor hide.
            guard localButtons.contains(event.buttonNumber) else { return false }
            let up = event.type == .leftMouseUp || event.type == .rightMouseUp || event.type == .otherMouseUp
            if up { localButtons.remove(event.buttonNumber) }
            // GCMouse moves independently. A trackpad needs the AppKit deltas
            // to keep moving the captured cursor during a local drag.
            if captured && !up { view.mouseDragged(with: event) }
            if event.type == .leftMouseDragged || event.type == .leftMouseUp {
                if let point = position() { pointer(event.type, point) }
                else { drag = nil }
            }
            return true
        case .scrollWheel, .magnify:
            return position().map { frame.contains($0) } ?? false
        case .keyDown:
            guard !captured, focused, event.modifierFlags.intersection([.command, .control, .option]).isEmpty else { return false }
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
        case .details:
            details.toggle()
            if !details { expert = false }
        case .expert:
            guard details else { return }
            expert.toggle()
        case .fps, .rtt, .latency:
            explanation = explanation == key ? nil : key
        default: return
        }
        renderer.measureInputs(expert)
        clearTips()
        refresh()
        renderer.setNeedsRedraw()
    }

    private func hit(_ p: CGPoint) -> StatsTarget? {
        let local = CGPoint(x: p.x - frame.minX, y: p.y - frame.minY)
        return layout.buttons.first { layout.frames[$0]?.contains(local) == true }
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
            let list = layout.buttons
            guard !list.isEmpty else { return false }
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
