import AppKit
import Combine

enum StatsTarget: Hashable {
    case fps, rtt, latency, details, close, expert, loss, presentation, cadence, wan
    static let metrics: [Self] = [.fps, .rtt, .latency]
    static let buttons: [Self] = metrics + [.details, .expert, .close]
    var explanation: [String] {
        switch self {
        case .fps:
            return ["Video frames drawn on this Mac each second.",
                    "A still desktop can give a lower reading."]
        #if REMOTEMAN_FRAME_TIMING
        case .rtt:
            return ["Latest round trip to the host and back.",
                    "Falls back to the shortest sample when idle."]
        case .latency:
            return ["Median time from capture to display.",
                    "Network time depends on clock alignment."]
        #else
        case .rtt:
            return ["Shortest round trip to the host and back.",
                    "Video processing is measured separately."]
        case .latency:
            return ["Median time from arrival on this Mac to display.",
                    "Excludes host processing and network time."]
        #endif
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
    private let visibilityChanged: (Bool) -> Void
    private var windowReadings = Set<AnyCancellable>()
    private var active = false
    private var requested = false
    private lazy var fastCard = FastCard()
    private var readings = Set<AnyCancellable>()
    private var renderedScale: CGFloat = 0
    private var history = ConnectionHistory()
    private var latest = ViewerSession.Snapshot()
    private var summary = ""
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

    init(session: ViewerSession, renderer: VideoRenderer, view: ViewerView, visibilityChanged: @escaping (Bool) -> Void) {
        self.session = session
        self.renderer = renderer
        self.view = view
        self.visibilityChanged = visibilityChanged
        view.statistics = self
        view.postsFrameChangedNotifications = true
        let center = NotificationCenter.default
        center.publisher(for: NSView.frameDidChangeNotification, object: view)
            .sink { [weak self] _ in self?.geometryChanged() }.store(in: &readings)
        center.publisher(for: NSApplication.didChangeScreenParametersNotification)
            .sink { [weak self] _ in self?.screenChanged() }.store(in: &readings)
        session.$streamHDR.removeDuplicates().dropFirst().sink { [weak self] _ in
            self?.refresh()
        }.store(in: &readings)
        session.$stats.dropFirst().sink { [weak self] stats in
            guard let self, self.active else { return }
            self.latest = stats
            self.history.append(.init(time: ProcessInfo.processInfo.systemUptime, fps: stats.shownFps,
                                      latency: stats.cardLatency, rtt: stats.cardPing, lost: stats.lost))
            self.refresh()
        }.store(in: &readings)
        session.$showStats.removeDuplicates().sink { [weak self] show in
            self?.requested = show
            self?.refresh()
        }.store(in: &readings)
        windowChanged()
    }

    func setActive(_ on: Bool) {
        guard on != active else { return }
        active = on
        if !active {
            latest = ViewerSession.Snapshot()
            history = ConnectionHistory()
            localButtons.removeAll()
        }
        refresh()
    }

    func windowChanged() {
        windowReadings.removeAll()
        cancelInteraction()
        if let window = view.window {
            let center = NotificationCenter.default
            for name in [NSWindow.didChangeScreenNotification, NSWindow.didChangeBackingPropertiesNotification] {
                center.publisher(for: name, object: window)
                    .sink { [weak self] _ in self?.screenChanged() }.store(in: &windowReadings)
            }
            center.publisher(for: NSWindow.didResignKeyNotification, object: window)
                .sink { [weak self] _ in self?.cancelInteraction() }.store(in: &windowReadings)
        }
        screenChanged()
    }

    func refreshDisplay() {
        screenChanged()
    }

    private static func displayRefreshConfig(for screen: NSScreen?) -> (id: UInt32?, min: Double, max: Double, fallback: Double) {
        let number = screen?.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber
        let id = number?.uint32Value
        let minInterval = screen?.minimumRefreshInterval ?? 0
        let maxInterval = screen?.maximumRefreshInterval ?? 0
        let fallback: Double
        if minInterval > 0 && minInterval == maxInterval {
            fallback = 0
        } else if let id, id != 0,
                  let rate = CGDisplayCopyDisplayMode(id)?.refreshRate,
                  rate.isFinite, rate > 0 {
            let modeInterval = 1.0 / rate
            // Prefer NSScreen's exact hardware minimum interval when it agrees with
            // CGDisplayMode.refreshRate (e.g. XG32UCWMG reports min=0.004166375s matching
            // 99993/24_000_000 while CGDisplayMode reports 240.0 Hz).
            if minInterval > 0 && abs(minInterval - modeInterval) / modeInterval <= 0.01 {
                fallback = minInterval
            } else {
                fallback = modeInterval
            }
        } else if minInterval == 0 && maxInterval == 0, let maxFPS = screen?.maximumFramesPerSecond, maxFPS > 0 {
            fallback = 1.0 / Double(maxFPS)
        } else {
            fallback = 0
        }
        return (id, minInterval, maxInterval, fallback)
    }

    private func screenChanged() {
        let cfg = Self.displayRefreshConfig(for: view.window?.screen)
        renderer.presentationDiagnostics.configureDisplay(
            id: cfg.id,
            minimumRefreshInterval: cfg.min,
            maximumRefreshInterval: cfg.max,
            fallbackRefreshInterval: cfg.fallback)
        geometryChanged()
    }

    func captureChanged() {
        cancelInteraction()
        refresh()
    }

    func cancelInteraction() {
        localButtons.removeAll()
        releaseFocus()
        endLocalMotion()
    }

    // Keep the requested state. A transient failure falls back to the GPUI
    // strip until a later statistics tick or geometry change succeeds.
    private func hide() {
        guard visible else { return }
        visible = false
        releaseFocus()
        endLocalMotion()
        view.statisticsRect = .zero
        renderer.statsTexture.hide()
        renderer.setNeedsRedraw()
        clearTips()
        accessibility.hide()
        visibilityChanged(false)
    }

    private func geometryChanged() {
        drag = nil
        refresh()
    }

    private var scale: CGFloat { view.window?.backingScaleFactor ?? 1 }
    private var pixels: CGPoint { CGPoint(x: (frame.minX * scale).rounded(), y: (frame.minY * scale).rounded()) }

    private func refresh() {
        guard active, requested, view.window != nil else { return hide() }
        let area = cardArea
        guard area.width > 16, area.height > 72 else { return hide() }
        let next = StatsLayout()
        let data = ConnectionValues(latest, history, hdr: renderer.hdr, details: details,
                                    diagnostics: expert ? renderer.presentationDiagnostics.snapshot() : nil,
                                    wan: session.wanStats)
        summary = data.summary
        guard let image = fastCard.render(data: data, history: history, details: details, expert: expert,
            explanation: explanation, scale: scale, layout: next, focus: focus, hdr: renderer.hdr, available: area.size)
        else { return hide() }
        publish(image, layout: next, scale: scale)
    }

    private func publish(_ image: CGImage, layout next: StatsLayout, scale: CGFloat) {
        let size = CGSize(width: CGFloat(image.width) / scale, height: CGFloat(image.height) / scale)
        let bounds = CGRect(origin: .zero, size: size)
        guard StatsTarget.buttons.filter({ $0 != .expert || details }).allSatisfy({ key in
            guard let rect = next.frames[key] else { return false }
            return !rect.isEmpty && bounds.contains(rect)
        }) else { return hide() }
        let previous = frame
        let start = positioned ? frame.origin : CGPoint(x: view.bounds.width - size.width - 17, y: 73)
        frame.size = size
        frame.origin = clamp(start)
        guard renderer.statsTexture.upload(image, at: pixels, device: renderer.device, onFailure: { [weak self] in self?.hide() })
        else { return hide() }
        if !visible {
            visible = true
            visibilityChanged(true)
            renderer.setNeedsRedraw()
        }
        let changed = previous != frame || renderedScale != scale || layout.frames != next.frames
        renderedScale = scale
        layout = next
        updateControls(geometry: changed)
        // Most uploads ride the next video frame. Refresh a paused stream only if the
        // current revision is still missing after several normal 120 Hz intervals.
        let revision = renderer.statsTexture.revisions.uploaded
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.035) { [weak self] in
            guard let self, self.visible else { return }
            let state = self.renderer.statsTexture.revisions
            if state.uploaded == revision && state.completed < revision { self.renderer.setNeedsRedraw() }
        }
    }

    private var labels: [StatsTarget: String] {
        var names: [StatsTarget: String] = [
            .close: "Close statistics",
            .details: details ? "Hide details" : "Show details",
            .expert: expert ? "Back to details" : "Advanced statistics",
            .loss: "New losses over the last 30 seconds or since connecting.",
            .presentation: "GPU completion to display over the last 10 seconds (P50 / P95 / max) and session maximum.",
            .cadence: "Runs of at least 30 presentation intervals aligned to a fixed display refresh rate.",
            .wan: "WAN transport telemetry: RTT P95, jitter, MTU, FEC repaired packets, reordered packets, and total freeze time.",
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
        renderer.statsTexture.move(to: pixels)
        renderer.setNeedsRedraw()
        updateControls(geometry: true)
    }

    private var focused: Bool {
        guard let clip = view.superview else { return false }
        return view.window?.firstResponder === clip
    }

    func releaseFocus() {
        drag = nil
        if focused { view.window?.makeFirstResponder(view) }
        guard focus != nil else { return }
        focus = nil
        if visible { refresh(); renderer.setNeedsRedraw() }
    }

    // While captured, AppKit's location is stationary. Enter using the host
    // cursor, then integrate only local deltas until the gesture leaves the card.
    private var localPoint: CGPoint?
    private var awaitingHost = false

    func hostMoved() { awaitingHost = false }

    func cursorHidden() {
        if localButtons.isEmpty { endLocalMotion() }
    }

    func capturedPoint(_ host: CGPoint, remoteDrag: Bool) -> CGPoint? {
        guard visible, !remoteDrag else { return nil }
        if let localPoint, localButtons.isEmpty, !frame.contains(localPoint) { endLocalMotion() }
        if localPoint == nil, !awaitingHost, frame.contains(host) {
            localPoint = host
            view.routeRawMouseLocally(true)
        }
        return localPoint
    }

    private func endLocalMotion() {
        awaitingHost = false
        guard localPoint != nil else { return }
        localPoint = nil
        view.routeRawMouseLocally(false)
    }

    @discardableResult
    private func leaveIfOutside() -> Bool {
        guard let point = localPoint, localButtons.isEmpty, !frame.contains(point) else { return false }
        endLocalMotion()
        let rect = renderer.videoRect(in: view.bounds.size)
        guard rect.width > 0, rect.height > 0 else { return true }
        // Re-anchor once outside the card. Ignore the old host position until
        // another cursor report arrives.
        awaitingHost = true
        session.input?.pointerTo(x: Float((point.x - rect.minX) / rect.width),
                                 y: Float((point.y - rect.minY) / rect.height))
        return true
    }

    func route(_ event: NSEvent, captured: Bool, allowStart: Bool) -> Bool {
        func position() -> CGPoint? {
            captured ? localPoint : view.convert(event.locationInWindow, from: nil)
        }
        switch event.type {
        case .mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged:
            let moving = event.type == .mouseMoved
            if !moving, !localButtons.contains(event.buttonNumber) { return false }
            if captured, let point = localPoint {
                let area = cardArea
                localPoint = CGPoint(x: min(area.maxX, max(area.minX, point.x + event.deltaX)),
                                     y: min(area.maxY, max(area.minY, point.y + event.deltaY)))
                if event.type == .leftMouseDragged, let localPoint { pointer(event.type, localPoint) }
                if !leaveIfOutside() { view.placeCapturedCursor() }
                return true
            }
            if moving { return allowStart && visible && position().map(frame.contains) == true }
            if event.type == .leftMouseDragged, let point = position() { pointer(event.type, point) }
            return true
        case .leftMouseUp, .rightMouseUp, .otherMouseUp:
            guard localButtons.remove(event.buttonNumber) != nil else { return false }
            if event.type == .leftMouseUp {
                if visible, let point = position() { pointer(event.type, point) }
                drag = nil
            }
            leaveIfOutside()
            return true
        default: break
        }
        guard visible, allowStart else { return false }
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
        guard visible, layout.buttons.contains(key) else { return }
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
