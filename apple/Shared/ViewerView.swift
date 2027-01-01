// The view the stream is drawn in, and the input it sends back. One class per platform with
// the same job: host the Metal layer, drive the renderer from a display link, and turn mouse,
// keyboard and touch events into the core's input calls.
import QuartzCore
import SwiftUI

/// What a display link on this screen really delivers, measured before connecting: a mode's
/// nominal rate can be more than the link ticks at (a virtual display saying 144 Hz and
/// ticking at 120), and frames the host sends beyond that are only thrown away.
final class RefreshMeter {
    private var stamps: [CFTimeInterval] = []
    private(set) var rate: Int?

    func tick(_ t: CFTimeInterval) {
        stamps.append(t)
        if stamps.count > 90 { stamps.removeFirst(stamps.count - 90) }
        guard stamps.count >= 60, let first = stamps.first, let last = stamps.last, last > first else { return }
        let hz = Double(stamps.count - 1) / (last - first)
        // Only a steady link counts: just after a wake or an unlock it runs slow for a moment,
        // and the two halves of the window then disagree.
        let mid = stamps[stamps.count / 2]
        let a = Double(stamps.count / 2) / (mid - first), b = Double(stamps.count - 1 - stamps.count / 2) / (last - mid)
        guard abs(a - b) / hz < 0.02 else { return }
        // Snap to the rate it is evidently aiming for.
        let common = [24, 30, 48, 50, 60, 72, 75, 90, 100, 120, 144, 165, 240]
        let now = common.first { abs(Double($0) - hz) / Double($0) < 0.04 } ?? Int(hz.rounded())
        #if os(macOS)
            // The most seen on this screen. With a picture up the link follows what is drawn
            // (a variable-rate monitor showing a game at 130-odd frames a second ticks at
            // 130-odd), and a rate asked for anew each time is a new display for the computer
            // to make, seconds without a picture. A link never ticks faster than its screen.
            rate = max(rate ?? 0, now)
        #else
            rate = now
        #endif
    }

    /// Another screen, or another mode on this one: measured afresh.
    func reset() {
        stamps.removeAll()
        rate = nil
    }
}

#if os(macOS)
    import AppKit
    import GameController

    /// An invisible view that runs a display link to feed the meter while the connect form is up.
    final class RefreshProbeView: NSView {
        let meter: RefreshMeter
        private var link: CADisplayLink?
        init(meter: RefreshMeter) {
            self.meter = meter
            super.init(frame: .zero)
        }
        required init?(coder: NSCoder) { fatalError() }
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            link?.invalidate()
            link = nil
            NotificationCenter.default.removeObserver(self)
            guard let window else { return }
            let l = displayLink(target: self, selector: #selector(tick(_:)))
            l.add(to: .main, forMode: .common)
            link = l
            NotificationCenter.default.addObserver(
                self, selector: #selector(screenChanged), name: NSWindow.didChangeScreenNotification, object: window)
            NotificationCenter.default.addObserver(
                self, selector: #selector(screenChanged), name: NSApplication.didChangeScreenParametersNotification, object: nil)
            screenChanged()
        }
        @objc private func tick(_ l: CADisplayLink) {
            meter.tick(l.timestamp)
            if meter.rate != nil { link?.isPaused = true }
        }
        /// Which screen, and the rate its mode says. The notifications also come when nothing
        /// of the kind changed (full screen, HDR, the Dock), and a rate measured afresh with a
        /// picture up is the picture's, not the screen's.
        private var measuredOn = ""
        @objc private func screenChanged() {
            guard let screen = window?.screen else { return }
            let now = "\(screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] ?? 0) \(screen.maximumFramesPerSecond)"
            if now != measuredOn {
                if !measuredOn.isEmpty { meter.reset() }
                measuredOn = now
                link?.isPaused = false
            }
        }
    }

    struct RefreshProbe: NSViewRepresentable {
        let meter: RefreshMeter
        func makeNSView(context: Context) -> RefreshProbeView { RefreshProbeView(meter: meter) }
        func updateNSView(_ v: RefreshProbeView, context: Context) {}
    }

    /// A captured mouse's movement as the mouse counted it, taken off the main thread.
    /// AppKit's events are no good for aiming: their movement has this Mac's pointer
    /// acceleration in it (how far the aim turns then depends on how fast the hand went), they
    /// are joined into about one a refresh, and they wait their turn on the main thread behind
    /// the drawing. The computer is sent the counts as they are, one for one, as from a mouse
    /// plugged into it: a game puts its own sensitivity on those.
    /// Only mice: a trackpad isn't one of these, and goes by AppKit's events as before.
    final class RawMouse {
        private let queue = DispatchQueue(label: "remoteman.raw-mouse", qos: .userInteractive)
        private let lock = NSLock()
        private var client: CoreClient?
        private let hidMouse = RawHidMouse()
        private var hidLastNs: UInt64 = 0
        private var lastNs: UInt64 = 0
        private var connected: NSObjectProtocol?
        private var on = false
        private var captureID: UUID?

        private var prediction = CursorPrediction()
        private weak var output: VideoRenderer?
        private var size = CGSize.zero
        private var sequence: UInt64 = 0
        private var redraw: (() -> Void)?
        private var redrawPending = false
        private var hostCursorVisible = false
        private var rttUs: UInt64 = 0

        /// RTT-adaptive mouse coalescing interval in nanoseconds:
        /// LAN (<8 ms): 0 (immediate hardware-order delivery, matching FastDesktopInput);
        /// moderate WAN (8..20 ms): 2 ms (500 Hz); higher WAN (>=20 ms): 4 ms (250 Hz).
        private var coalesceNs: UInt64 {
            if rttUs >= 20_000 { return 4_000_000 }
            if rttUs >= 8_000 { return 2_000_000 }
            return 0
        }

        deinit {
            flushTimer?.cancel()
        }

        /// Only a primary display with negotiated cursor feedback supplies an output.
        func start(_ client: CoreClient?, output: VideoRenderer?, redraw: @escaping () -> Void) {
            guard !on else { return }
            on = true
            let cid: UUID = lock.withLock {
                let id = UUID()
                captureID = id
                self.client = client
                self.output = output
                self.redraw = redraw
                return id
            }
            _ = hidMouse.start { [weak self] dx, dy in
                self?.receiveHid(dx: dx, dy: dy, captureID: cid)
            }
            GCMouse.mice().forEach(attach)
            connected = NotificationCenter.default.addObserver(forName: .GCMouseDidConnect, object: nil, queue: .main) { [weak self] n in
                if let m = n.object as? GCMouse, self?.on == true { self?.attach(m) }
            }
        }

        var hasDirectMouse: Bool {
            hidMouse.hasMatchedMouse || !GCMouse.mice().isEmpty
        }

        func targets(_ client: CoreClient) -> Bool {
            lock.withLock { self.client === client }
        }

        func stop() {
            guard on else { return }
            on = false
            hidMouse.stop()
            if let c = connected { NotificationCenter.default.removeObserver(c) }
            connected = nil
            GCMouse.mice().forEach { mouse in
                guard let input = mouse.mouseInput else { return }
                input.mouseMovedHandler = nil
                input.leftButton.pressedChangedHandler = nil
                input.rightButton?.pressedChangedHandler = nil
                input.middleButton?.pressedChangedHandler = nil
                input.auxiliaryButtons?.forEach { $0.pressedChangedHandler = nil }
            }
            let timer: DispatchSourceTimer? = lock.withLock {
                let t = flushTimer
                flushTimer = nil
                captureID = nil
                client = nil
                output = nil
                redraw = nil
                redrawPending = false
                hostCursorVisible = false
                prediction.reset()
                sentNs = 0
                hidLastNs = 0
                lastNs = 0
                sum = (0, 0)
                dueNs = nil
                return t
            }
            timer?.cancel()
        }

        /// Whether a mouse is saying its own movement just now: AppKit's events for the same
        /// movement are then left out.
        var speaking: Bool {
            lock.lock()
            defer { lock.unlock() }
            return lastNs != 0 && DispatchTime.now().uptimeNanoseconds - lastNs < 250_000_000
        }

        /// Movement not sent yet (in Double for zero sub-pixel drift on high-rate WAN bursts),
        /// when the last went, and whether a send is already due.
        private var sum: (Double, Double) = (0, 0)
        private var sentNs: UInt64 = 0
        private var dueNs: UInt64?
        private var flushTimer: DispatchSourceTimer?
        struct Counts {
            var said = 0
            var sent = 0
            var hid = 0
            var gc = 0
            var fps = 0
            var tracked = 0
        }

        /// What the mice said and what was sent, since last asked (the figures log, each second).
        private static let countLock = NSLock()
        private static var counts = Counts()
        static func takeCounts() -> Counts {
            countLock.lock()
            defer { countLock.unlock() }
            let c = counts
            counts = Counts()
            return c
        }

        private func receiveHid(dx: Int, dy: Int, captureID: UUID) {
            guard dx != 0 || dy != 0 else { return }
            let now = DispatchTime.now().uptimeNanoseconds
            lock.lock()
            guard self.captureID == captureID else { lock.unlock(); return }
            self.hidLastNs = now
            self.lastNs = now
            // USB HID +Y is already down, matching host screen coordinates.
            self.sum.0 += Double(dx)
            self.sum.1 += Double(dy)
            let interval = self.coalesceNs
            if interval == 0 || self.sentNs &+ interval <= now {
                self.flushLocked()
            } else if self.dueNs == nil {
                let deadline = self.sentNs &+ interval
                self.dueNs = deadline
                self.scheduleTimerLocked(deadline: deadline)
            }
            lock.unlock()
            Self.countLock.lock()
            Self.counts.said += 1
            Self.counts.hid += 1
            Self.countLock.unlock()
        }

        private func attach(_ mouse: GCMouse) {
            guard let captureID = lock.withLock({ self.captureID }) else { return }
            mouse.handlerQueue = queue
            let noteButton: GCControllerButtonValueChangedHandler = { [weak self] _, _, _ in
                guard let self else { return }
                let now = DispatchTime.now().uptimeNanoseconds
                self.lock.withLock {
                    if self.captureID == captureID { self.lastNs = now }
                }
            }
            mouse.mouseInput?.leftButton.pressedChangedHandler = noteButton
            mouse.mouseInput?.rightButton?.pressedChangedHandler = noteButton
            mouse.mouseInput?.middleButton?.pressedChangedHandler = noteButton
            mouse.mouseInput?.auxiliaryButtons?.forEach { $0.pressedChangedHandler = noteButton }
            mouse.mouseInput?.mouseMovedHandler = { [weak self] _, dx, dy in
                guard let self, dx != 0 || dy != 0 else { return }
                let now = DispatchTime.now().uptimeNanoseconds
                self.lock.lock()
                guard self.captureID == captureID else { self.lock.unlock(); return }
                // Suppress GCMouse when direct IOHIDManager reports are actively arriving.
                if self.hidLastNs != 0 && now &- self.hidLastNs < 250_000_000 {
                    self.lock.unlock()
                    return
                }
                self.lastNs = now
                // Up is positive here; down is on the computer.
                self.sum.0 += Double(dx)
                self.sum.1 -= Double(dy)
                // Immediate send on LAN (<8 ms RTT); strict 0-leeway timer for WAN coalescing
                // (2 ms moderate WAN, 4 ms higher WAN). Flushed immediately before any button or key edge.
                let interval = self.coalesceNs
                if interval == 0 || self.sentNs &+ interval <= now {
                    self.flushLocked()
                } else if self.dueNs == nil {
                    let deadline = self.sentNs &+ interval
                    self.dueNs = deadline
                    self.scheduleTimerLocked(deadline: deadline)
                }
                self.lock.unlock()
                Self.countLock.lock()
                Self.counts.said += 1
                Self.counts.gc += 1
                Self.countLock.unlock()
            }
        }

        private func scheduleTimerLocked(deadline: UInt64) {
            let timer: DispatchSourceTimer
            if let existing = flushTimer {
                timer = existing
            } else {
                let created = DispatchSource.makeTimerSource(flags: .strict, queue: queue)
                created.setEventHandler { [weak self] in
                    self?.flushFromTimer()
                }
                created.resume()
                flushTimer = created
                timer = created
            }
            timer.schedule(deadline: DispatchTime(uptimeNanoseconds: deadline), repeating: .never, leeway: .nanoseconds(0))
        }

        private func flushFromTimer() {
            lock.withLock {
                guard captureID != nil, dueNs != nil else { return }
                flushLocked()
            }
        }

        func flush(captureID expected: UUID? = nil, deadline: UInt64? = nil) {
            lock.withLock {
                guard let captureID, expected == nil || captureID == expected else { return }
                // A click or key may have flushed this timer's batch already.
                if let deadline, dueNs != deadline { return }
                flushLocked()
            }
        }

        private func flushLocked() {
            let (dx, dy) = sum
            sum = (0, 0)
            if dueNs != nil {
                dueNs = nil
                flushTimer?.schedule(deadline: .distantFuture)
            }
            guard dx != 0 || dy != 0 else { return }
            sentNs = DispatchTime.now().uptimeNanoseconds
            Self.countLock.lock()
            Self.counts.sent += 1
            Self.countLock.unlock()
            send(dx: Float(dx), dy: Float(dy), source: .raw, now: sentNs)
        }

        func fallback(dx: Float, dy: Float) {
            lock.withLock { send(dx: dx, dy: dy, source: .appKit, now: DispatchTime.now().uptimeNanoseconds) }
        }

        // Send each relative move exactly once. Only the overlay sees the estimate.
        private func send(dx: Float, dy: Float, source: CursorPrediction.Source, now: UInt64) {
            guard let client else { return }
            guard let captureID, let output, hostCursorVisible else {
                // Hidden cursor (3D FPS mouselook) or no cursor feedback: send cumulative
                // unreliable PointerBy datagrams (zero HoL blocking, recovers arbitrary lost bursts).
                Self.countLock.lock()
                Self.counts.fps += 1
                Self.countLock.unlock()
                client.pointerByFps(dx, dy)
                return
            }
            Self.countLock.lock()
            Self.counts.tracked += 1
            Self.countLock.unlock()
            let motion = client.trackedPointerBy(dx: dx, dy: dy)
            if motion == 0 {
                prediction.reset()
            } else if prediction.anchored {
                prediction.move(dx: dx, dy: dy, motion: motion, now: now, source: source)
                if let point = prediction.position(now: now), let stamp = stamp(),
                   output.moveCapturedCursor(x: point.x, y: point.y, stamp: stamp) { return }
            } else {
                return
            }
            guard !redrawPending, let redraw else { return }
            redrawPending = true
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                let active = self.lock.withLock {
                    guard self.captureID == captureID else { return false }
                    self.redrawPending = false
                    return true
                }
                if active { redraw() }
            }
        }

        // Keep a raw movement from slipping between the flush and button down.
        func button(_ button: UInt8, down: Bool, to target: CoreClient) {
            lock.withLock {
                if client === target {
                    flushLocked()
                    if down, hostCursorVisible, output != nil {
                        let id = target.trackedButton(button)
                        if prediction.anchored {
                            if id == 0 { prediction.markClick() }
                            else { prediction.markClick(id: id) }
                        }
                        return
                    }
                }
                target.button(button, down: down)
            }
        }

        func confirmClick(_ click: CursorClick) {
            lock.withLock {
                prediction.confirmClick(id: click.id, motion: click.motion, x: click.x, y: click.y,
                                        now: DispatchTime.now().uptimeNanoseconds)
            }
        }

        func resetPrediction() {
            lock.withLock { prediction.reset() }
        }

        func setHostCursorVisible(_ visible: Bool) {
            lock.withLock {
                guard hostCursorVisible != visible else { return }
                hostCursorVisible = visible
                if !visible { prediction.reset() }
            }
        }

        func setPointerCurve(_ curve: CursorPrediction.PointerCurve?) {
            lock.withLock { prediction.setPointerCurve(curve) }
        }

        func setRoundTripUs(_ rttUs: UInt64) {
            lock.withLock {
                self.rttUs = rttUs
                prediction.setRoundTripNs(rttUs &* 1000)
            }
        }

        func setRoundTripNs(_ rttNs: UInt64) {
            lock.withLock {
                self.rttUs = rttNs / 1000
                prediction.setRoundTripNs(rttNs)
            }
        }

        private func stamp() -> VideoRenderer.CursorStamp? {
            guard let captureID, prediction.anchored else { return nil }
            sequence &+= 1
            return .init(capture: captureID, sequence: sequence, size: size)
        }

        func cursor(x: Float, y: Float, motion: UInt64?, size: CGSize,
                    confirm: Bool) -> (x: Float, y: Float, stamp: VideoRenderer.CursorStamp?) {
            lock.withLock {
                hostCursorVisible = true
                guard output != nil, let motion else {
                    if prediction.anchored { prediction.reset() }
                    return (x, y, nil)
                }
                let now = DispatchTime.now().uptimeNanoseconds
                if confirm || self.size != size {
                    self.size = size
                    prediction.confirm(x: x, y: y, visible: true, motion: motion,
                                       width: Int(size.width), height: Int(size.height), now: now)
                }
                let p = prediction.position(now: now)
                return (p?.x ?? x, p?.y ?? y, stamp())
            }
        }
    }

    final class ViewerView: NSView {
        let session: ViewerSession
        private var link: CADisplayLink?
        private var pendingPointer: SIMD2<Float>?
        private var lastFreeWire: SIMD2<Float>?
        private var modifiersDown: Set<UInt16> = []
        private let fastInput = FastDesktopInput()
        private var rttSyncCounter = 0
        private var lastFastInputSync: CFTimeInterval = 0
        private var wanRttUs: UInt64 = 0
        var keyboardFocusChanged: ((Bool) -> Void)?
        #if REMOTEMAN_METAL_STATS
            weak var statistics: MetalStats?
            var statisticsRect = CGRect.zero {
                didSet {
                    guard oldValue != statisticsRect else { return }
                    window?.invalidateCursorRects(for: self)
                    syncFastInput()
                    if capturing { placeCapturedCursor() }
                }
            }
        #endif

        /// Which of the session's displays this view shows and sends its pointer to: 0 the
        /// first, 1 the second (a window of its own; the computer draws its pointer into that picture).
        let index: UInt8
        private var renderer: VideoRenderer? { index == 0 ? session.renderer : session.renderer2 }

        init(session: ViewerSession, index: UInt8 = 0) {
            self.session = session
            self.index = index
            super.init(frame: .zero)
            session.inputViews.add(self)
            guard index == 0 else {
                wantsLayer = true
                layerContentsRedrawPolicy = .never
                return
            }
            wantsLayer = true
            layerContentsRedrawPolicy = .never
            session.cursorShapeChanged = { [weak self] in
                guard let self else { return }
                self.updateCursor()
                if self.capturing { self.placeCapturedCursor(confirm: true) }
            }
            session.resetCursorPrediction = { [weak self] in self?.rawMouse.resetPrediction() }
            session.cursorClicked = { [weak self] click in
                guard let self, self.capturing else { return }
                self.rawMouse.confirmClick(click)
            }
            session.cursorMoved = { [weak self] _, _, _ in
                guard let self, self.capturing else { return }
                #if REMOTEMAN_METAL_STATS
                    self.statistics?.hostMoved()
                #endif
                self.placeCapturedCursor(confirm: true)
            }
            session.pointerCurveChanged = { [weak self] curve in
                self?.rawMouse.setPointerCurve(curve)
            }
            rawMouse.setPointerCurve(session.pointerCurve)
            updateWanRttUs(session.wanRttUs)
        }

        deinit {
            NotificationCenter.default.removeObserver(self)
        }

        // MARK: The host's cursor, as this window's cursor

        private var hostCursor: NSCursor?
        private static let noCursor: NSCursor = {
            let image = NSImage(size: NSSize(width: 16, height: 16))
            return NSCursor(image: image, hotSpot: .zero)
        }()

        private func updateCursor() {
            hostCursor = nil
            // The Mac host samples the system cursor. While it is outside the streamed
            // display that shape belongs to another window (possibly this viewer itself).
            if session.pointerHere, session.client?.host.os == "macos", session.hostCursorAt?.visible != true {
                hostCursor = .arrow
            } else if session.pointerHere, session.input != nil, session.client?.host.os == "windows", session.hostCursorAt?.visible == false {
                hostCursor = Self.noCursor
            } else if let known = session.hostCursor {
                if let c = known, let place = renderer?.place(in: bounds.size) {
                    // The image is in the host display's pixels; draw it at the size it has there.
                    let k = 1 / place.pixelsPerUnit
                    let size = NSSize(width: CGFloat(c.image.width) * k, height: CGFloat(c.image.height) * k)
                    hostCursor = NSCursor(
                        image: NSImage(cgImage: c.image, size: size),
                        hotSpot: NSPoint(x: CGFloat(c.hotX) * k, y: CGFloat(c.hotY) * k))
                } else {
                    hostCursor = Self.noCursor
                }
            }
            window?.invalidateCursorRects(for: self)
            // Apply the updated hardware cursor immediately when the pointer is already inside
            // this view so shape changes do not wait for AppKit's next cursor-rect pass.
            if !capturing, let window, window.isKeyWindow, let cursor = hostCursor {
                let pt = convert(window.mouseLocationOutsideOfEventStream, from: nil)
                var overStats = false
                #if REMOTEMAN_METAL_STATS
                    overStats = statisticsRect.contains(pt)
                #endif
                if visibleRect.contains(pt), !overStats {
                    cursor.set()
                }
            }
        }

        override func resetCursorRects() {
            // With the pointer drawn by the computer (in the picture) there is none of this Mac's.
            if index != 0 { return addCursorRect(bounds, cursor: Self.noCursor) }
            addCursorRect(bounds, cursor: hostCursor ?? (session.pointerHere || session.input == nil ? .arrow : Self.noCursor))
            #if REMOTEMAN_METAL_STATS
                if !statisticsRect.isEmpty { addCursorRect(statisticsRect, cursor: .arrow) }
            #endif
        }

        required init?(coder: NSCoder) { fatalError() }

        override func makeBackingLayer() -> CALayer { renderer?.layer ?? CALayer() }
        override var isFlipped: Bool { true }
        override var acceptsFirstResponder: Bool { true }
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
        override var mouseDownCanMoveWindow: Bool { false }
        @objc(_opaqueRectForWindowMoveWhenInTitlebar)
        func _opaqueRectForWindowMoveWhenInTitlebar() -> NSRect { bounds }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            #if REMOTEMAN_METAL_STATS
                statistics?.windowChanged()
            #endif
            link?.invalidate()
            link = nil
            let center = NotificationCenter.default
            center.removeObserver(self)
            guard let window else {
                releaseInput()
                return
            }
            center.addObserver(self, selector: #selector(lostKey), name: NSWindow.didResignKeyNotification, object: window)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: NSWindow.didBecomeKeyNotification, object: window)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: NSWindow.didBecomeMainNotification, object: window)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: NSWindow.didResignMainNotification, object: window)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: NSWindow.didMoveNotification, object: window)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: NSWindow.willStartLiveResizeNotification, object: window)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: NSWindow.didEndLiveResizeNotification, object: window)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: NSWindow.didEnterFullScreenNotification, object: window)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: NSWindow.didExitFullScreenNotification, object: window)
            center.addObserver(self, selector: #selector(screenChanged), name: NSWindow.didChangeScreenNotification, object: window)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: NSApplication.didBecomeActiveNotification, object: nil)
            center.addObserver(self, selector: #selector(lostKey), name: NSApplication.didResignActiveNotification, object: nil)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: .GCMouseDidConnect, object: nil)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: .GCMouseDidDisconnect, object: nil)
            center.addObserver(self, selector: #selector(windowFocusChanged), name: UserDefaults.didChangeNotification, object: nil)
            let l = displayLink(target: self, selector: #selector(tick(_:)))
            l.isPaused = isHiddenOrHasHiddenAncestor
            l.add(to: .main, forMode: .common)
            link = l
            configureDisplayLinkRate()
            window.acceptsMouseMovedEvents = true
            // Don't steal first responder from the launcher UI when mounted hidden under GPUIView.
            if !isHiddenOrHasHiddenAncestor {
                window.makeFirstResponder(self)
            }
            resize()
            syncFastInput()
        }

        @objc private func windowFocusChanged() {
            syncFastInput()
        }

        @objc private func screenChanged() {
            configureDisplayLinkRate()
            resize()
        }

        private func configureDisplayLinkRate() {
            guard let link else { return }
            let top = Float(max(60, window?.screen?.maximumFramesPerSecond ?? 60))
            link.preferredFrameRateRange = CAFrameRateRange(minimum: min(120, top), maximum: top, preferred: top)
        }

        func syncFastInputIfNeeded() {
            syncFastInput()
        }

        func updateWanRttUs(_ rttUs: UInt64) {
            wanRttUs = rttUs
            if rttUs > 0 {
                rawMouse.setRoundTripUs(rttUs)
            }
            fastInput.setRoundTripUs(rttUs)
        }

        private func ownsInput(_ window: NSWindow) -> Bool {
            guard NSApp.isActive, NSApp.keyWindow === window,
                  window.isKeyWindow, window.firstResponder === self, window.attachedSheet == nil,
                  window.isVisible, !window.isMiniaturized, !window.ignoresMouseEvents,
                  !isHiddenOrHasHiddenAncestor, case .streaming = session.state else { return false }
            return true
        }

        private func cgScreenRect(for viewRect: CGRect, in window: NSWindow) -> CGRect {
            guard !viewRect.isEmpty else { return .zero }
            let inWindow = convert(viewRect, to: nil)
            let cocoaScreen = window.convertToScreen(inWindow)
            let primaryHeight = NSScreen.screens.first?.frame.height ?? 0
            guard primaryHeight > 0 else { return .zero }
            return CGRect(x: cocoaScreen.minX, y: primaryHeight - cocoaScreen.maxY,
                          width: cocoaScreen.width, height: cocoaScreen.height)
        }

        private func updateMouseCoalescing(active: Bool) {
            // Keep AppKit mouse events coalesced whenever a direct source handles them
            // (GCMouse while captured, or FastDesktopInput's CGEventTap on the free desktop).
            // Left uncoalesced, an 8000 Hz mouse sends the window server 8000 events a second
            // that are immediately thrown away, making the pointer feel slow and behind.
            let appKitNeedsRaw = capturing ? !rawMouse.hasDirectMouse : (active && !fastInput.isRunning)
            NSEvent.isMouseCoalescingEnabled = !appKitNeedsRaw
        }

        private func syncFastInput() {
            lastFastInputSync = CACurrentMediaTime()
            let client = session.input
            let active: Bool
            if let window, client != nil, ownsInput(window), window.isMainWindow,
               NSApp.mainWindow === window, !window.inLiveResize, NSApp.modalWindow == nil,
               RunLoop.current.currentMode == .default {
                active = true
            } else {
                active = false
            }

            let place = renderer?.place(in: bounds.size)
            let videoRect = place?.rect ?? .zero
            let videoSize = place?.size ?? .zero
            let videoCG = (active && window != nil) ? cgScreenRect(for: videoRect, in: window!) : .zero
            var excluded: [CGRect] = []
            #if REMOTEMAN_METAL_STATS
            if active, let window, !statisticsRect.isEmpty {
                excluded.append(cgScreenRect(for: statisticsRect, in: window))
            }
            #endif
            let hostOS = client?.host.os ?? ""
            let pc = session.pcKeyboard
            let fullScreen = window?.styleMask.contains(.fullScreen) == true
            let sysWanted = UserDefaults.standard.bool(forKey: "input.systemShortcuts")
            let sysActive = fullScreen && AXIsProcessTrusted() && (sysWanted || pc)
            let sysEveryKey = fullScreen && AXIsProcessTrusted() && pc
            let displayIndex = index
            let supportsTracked = index == 0 && session.has("cursor_absolute_v1")
            let supportsButtonAt = index == 0 && session.has("input_button_at_v1")
            let captureOnClick = InputSettings.captured
            let currentRttUs = wanRttUs
            let raw = rawMouse

            fastInput.update { snap in
                snap.active = active && !videoCG.isEmpty && videoSize.width >= 1 && videoSize.height >= 1
                snap.capturing = capturing
                snap.captureOnClick = captureOnClick
                snap.canSendPointer = client != nil && (index == 0 || session.secondOn)
                snap.canSendKeys = client != nil
                snap.supportsTrackedAbsolute = supportsTracked
                snap.supportsButtonAt = supportsButtonAt
                snap.displayIndex = displayIndex
                snap.rttUs = currentRttUs
                snap.hostOS = hostOS
                snap.pcKeyboard = pc
                snap.rightCommandAltGr = InputSettings.rightCommandAltGr
                snap.commandSendsCtrl = InputSettings.commandSendsCtrl
                snap.controlSendsSuper = InputSettings.controlSendsSuper
                snap.systemShortcutsActive = sysActive
                snap.systemShortcutsEveryKey = sysEveryKey
                snap.videoCGFrame = videoCG
                snap.videoSize = videoSize
                snap.excludedCGFrames = excluded
                if let client {
                    snap.sendMove = { [weak session] wire, idx, tracked in
                        session?.aim(idx, on: client)
                        if tracked {
                            _ = client.trackedPointerTo(wire)
                        } else {
                            client.pointerTo(x: wire.x, y: wire.y)
                        }
                    }
                    snap.sendButtonAt = { [weak session] wire, button, down, idx, atomic in
                        session?.aim(idx, on: client)
                        if atomic {
                            _ = client.buttonAt(wire, button: button, down: down)
                        } else {
                            client.pointerTo(x: wire.x, y: wire.y)
                            client.button(button, down: down)
                        }
                    }
                    snap.sendKey = { usage, down, _ in
                        raw.flush()
                        client.key(usage: usage, down: down)
                    }
                } else {
                    snap.sendMove = nil
                    snap.sendButtonAt = nil
                    snap.sendKey = nil
                }
            }
            updateMouseCoalescing(active: active)
        }

        func setDisplayLinkPaused(_ paused: Bool) {
            link?.isPaused = paused
        }

        override func viewDidHide() {
            super.viewDidHide()
            setDisplayLinkPaused(true)
            syncFastInput()
        }

        override func viewDidUnhide() {
            super.viewDidUnhide()
            setDisplayLinkPaused(false)
            resize()
            renderer?.tick()
        }

        override func updateTrackingAreas() {
            super.updateTrackingAreas()
            trackingAreas.forEach(removeTrackingArea)
            addTrackingArea(
                NSTrackingArea(
                    rect: bounds, options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect], owner: self))
        }

        override func layout() {
            super.layout()
            resize()
        }

        override func viewDidChangeBackingProperties() {
            super.viewDidChangeBackingProperties()
            resize()
        }

        private func resize() {
            guard let r = renderer else { return }
            let scale = DeviceDisplay.panelScale(of: window?.screen)
            r.layer.contentsScale = scale
            let w = bounds.width > 0 ? CGFloat(max(2, Int((bounds.width * scale).rounded()) & ~1)) : 0
            let h = bounds.height > 0 ? CGFloat(max(2, Int((bounds.height * scale).rounded()) & ~1)) : 0
            r.drawableSize = CGSize(width: w, height: h)
            r.syncLayerSize()
            r.setNeedsRedraw()
            updateCursor()
            syncFastInput()
        }

        private var cursorVideoSize: CGSize?

        @objc private func tick(_ displayLink: CADisplayLink) {
            if index == 0 {
                session.reportVsyncPhase(targetTimestamp: displayLink.targetTimestamp, duration: displayLink.duration)
            }
            flushPointer(includeRaw: false)
            // Single lock acquisition in steady state for refresh timing, redraw check, and videoSize.
            let v = renderer?.displayRefreshTick(target: displayLink.targetTimestamp, duration: displayLink.duration)
            let resized = v != cursorVideoSize
            if resized {
                cursorVideoSize = v
                updateCursor()
                syncFastInput()
            } else if CACurrentMediaTime() - lastFastInputSync >= 2.0 {
                // Slow 2 s fallback check (e.g. TCC Accessibility granted while running).
                syncFastInput()
            }
            if capturing {
                #if REMOTEMAN_METAL_STATS
                    let local = rawMouseLocal
                #else
                    let local = false
                #endif
                guard let client = session.input, local || rawMouse.targets(client) else { capture(false); return }
                rttSyncCounter &+= 1
                if rttSyncCounter % 60 == 0 {
                    let rttUs = session.wanRttUs > 0 ? session.wanRttUs : UInt64(client.stats.latestRoundTripUs)
                    if rttUs > 0 { updateWanRttUs(rttUs) }
                }
                if resized || session.hostCursorAt?.visible == true {
                    placeCapturedCursor(confirm: resized)
                }
            }
        }

        // MARK: A captured pointer (raw movement, for 3D apps and games)

        /// While captured this Mac's pointer is hidden and held still, and its movement goes to
        /// the computer as movement. A click in the picture captures; Control-Option, the window
        /// losing the keyboard or the session ending lets go.
        private(set) var capturing = false
        private let rawMouse = RawMouse()
        #if REMOTEMAN_METAL_STATS
            private var rawMouseLocal = false
        #endif

        private func startRawMouse() {
            let predict = index == 0 && session.canPredictCursor
            rawMouse.start(session.input, output: predict ? renderer : nil) { [weak self] in
                guard let self, self.capturing else { return }
                self.placeCapturedCursor()
            }
        }

        private func capture(_ on: Bool) {
            guard on != capturing else { return }
            capturing = on
            CGAssociateMouseAndMouseCursorPosition(on ? 0 : 1)
            if on { NSCursor.hide() } else { NSCursor.unhide() }
            // Every move its own event while captured, but only for a trackpad (or a mouse that
            // isn't heard from directly): a mouse's own counts come from IOHIDManager or GCMouse,
            // and its AppKit events are thrown away. Left uncoalesced, an 8000 Hz mouse sent the
            // window server 8000 of them a second, and the captured pointer felt slow and behind.
            if on {
                session.aim(index)
                if session.has("input_relative_start_v1") {
                    session.input?.pointerBy(dx: 0, dy: 0)
                }
                startRawMouse()
                NSEvent.isMouseCoalescingEnabled = !rawMouse.hasDirectMouse
                if index == 0 {
                    let raw = rawMouse
                    session.setFlushRawBeforeKey { raw.flush() }
                }
                placeCapturedCursor(confirm: true)
            } else {
                NSEvent.isMouseCoalescingEnabled = true
                #if REMOTEMAN_METAL_STATS
                    rawMouseLocal = false
                #endif
                if index == 0 { session.setFlushRawBeforeKey(nil) }
                rawMouse.stop()
                renderer?.setCapturedCursor(image: nil, hotX: 0, hotY: 0, x: 0, y: 0, visible: false)
            }
            pendingPointer = nil
            lastFreeWire = nil
            syncFastInput()
            #if REMOTEMAN_METAL_STATS
                statistics?.captureChanged()
            #endif
            session.pointerCaptured?(on)
        }

        /// The window is no longer the one typed into (⌘Tab to another app): what is held is let go
        /// on the computer too, or the ⌘ of ⌘Tab stays down there as Ctrl.
        @objc private func lostKey() {
            releaseInput()
        }

        func releaseInput() {
            pendingPointer = nil
            lastFreeWire = nil
            swallowedDown = false
            var releasedButtons: Set<UInt8> = []
            var releasedKeys: Set<UInt16> = []
            fastInput.releaseHeld(
                sendButton: { b in
                    releasedButtons.insert(b)
                    session.aim(index)
                    session.input?.button(b, down: false)
                },
                sendKey: { usage in
                    releasedKeys.insert(usage)
                    session.input?.key(usage: usage, down: false)
                }
            )
            fastInput.stop()
            if !pressedButtons.isEmpty, index == 0 || session.secondOn {
                session.aim(index)
                for button in pressedButtons where !releasedButtons.contains(button) {
                    session.input?.button(button, down: false)
                }
            }
            pressedButtons.removeAll()
            letGoOfKeys(skipping: releasedKeys)
            capture(false)
            NSEvent.isMouseCoalescingEnabled = true
        }

        private func letGoOfModifiers(skipping released: Set<UInt16> = []) {
            // A PC opens its Start menu (Win) or a window's menu (Alt) for one pressed and let go
            // with nothing between, as ⌘ of ⌘Tab would be: a Ctrl tap in between keeps it quiet.
            if !modifiersDown.isEmpty, let c = session.input, c.host.os != "macos" {
                c.key(usage: 0xE0, down: true)
                c.key(usage: 0xE0, down: false)
            }
            let hostOS = session.input?.host.os ?? ""
            for code in modifiersDown {
                if let u = hidUsage(forMacKeyCode: code) {
                    let mapped = InputSettings.map(u, hostOS: hostOS, pc: session.pcKeyboard)
                    if !released.contains(mapped) { session.hardKey(u, down: false) }
                }
            }
            modifiersDown.removeAll()
        }

        /// Draw the host position plus any unacknowledged movement in the video pass.
        /// Drawn in Metal inside `VideoRenderer` so fullscreen direct-to-display scanout stays
        /// intact and no `NSImage` is allocated per tick.
        func placeCapturedCursor(confirm: Bool = false) {
            guard index == 0, let known = session.hostCursor, let c = known,
                  let at = session.hostCursorAt, at.visible, let r = renderer,
                  let place = r.place(in: bounds.size) else {
                #if REMOTEMAN_METAL_STATS
                    statistics?.cursorHidden()
                #endif
                rawMouse.setHostCursorVisible(false)
                renderer?.setCapturedCursor(image: nil, hotX: 0, hotY: 0, x: 0, y: 0, visible: false)
                return
            }
            let v = place.size
            let motion = session.cursorStreamSize == v ? session.cursorMotion : nil
            let point = rawMouse.cursor(x: at.x, y: at.y, motion: motion, size: v, confirm: confirm)
            var x = point.x, y = point.y
            var stamp = point.stamp
            #if REMOTEMAN_METAL_STATS
                if !statisticsRect.isEmpty, let statistics {
                    let rect = place.rect
                    let drawn = CGPoint(x: rect.minX + CGFloat(x) * rect.width, y: rect.minY + CGFloat(y) * rect.height)
                    if let local = statistics.capturedPoint(drawn, remoteDrag: !pressedButtons.isEmpty || swallowedDown),
                       rect.width > 0, rect.height > 0 {
                        x = Float((local.x - rect.minX) / rect.width)
                        y = Float((local.y - rect.minY) / rect.height)
                        stamp = nil
                    }
                }
            #endif
            r.setCapturedCursor(image: c.image, hotX: c.hotX, hotY: c.hotY, x: x, y: y,
                                visible: true, stamp: stamp)
        }

        #if REMOTEMAN_METAL_STATS
            // Stopping invalidates queued raw callbacks and drops unsent counts.
            // AppKit deltas alone move the local cursor until it leaves the card.
            func routeRawMouseLocally(_ local: Bool) {
                guard capturing else { return }
                rawMouseLocal = local
                if local { rawMouse.stop() } else { startRawMouse() }
            }
        #endif

        // MARK: Pointer

        private func flushPointer(includeRaw: Bool = true) {
            if includeRaw && capturing { rawMouse.flush() }
            fastInput.flushPendingMove()
            guard let p = pendingPointer else { return }
            pendingPointer = nil
            pointerSentAt = CACurrentMediaTime()
            session.aim(index)
            if index == 0, session.has("cursor_absolute_v1") {
                _ = session.input?.trackedPointerTo(p)
            } else {
                session.input?.pointerTo(x: p.x, y: p.y)
            }
        }

        /// When the last pointer place went to the computer.
        private var pointerSentAt: CFTimeInterval = 0

        private func freeDesktopWire(for e: NSEvent) -> SIMD2<Float>? {
            guard let r = renderer else { return nil }
            let p = convert(e.locationInWindow, from: nil)
            if let place = r.place(in: bounds.size), place.size.width >= 1, place.size.height >= 1 {
                return FastDesktopInput.pixelWire(at: p, in: place.rect, videoSize: place.size, clamp: true)
            }
            let rect = r.videoRect(in: bounds.size)
            guard rect.width > 0, rect.height > 0 else { return nil }
            let x = Float(min(max((p.x - rect.minX) / rect.width, 0), 1))
            let y = Float(min(max((p.y - rect.minY) / rect.height, 0), 1))
            return SIMD2(x, y)
        }

        /// A pointer move goes at once with minimal pacing (250 µs floor to guard against 8000 Hz
        /// floods without adding lag to 1000 Hz mice), quantized to host pixel centers so DirectWire
        /// hardware-cursor input matches Windows HID absolute coordinates with zero drift.
        private func moved(_ e: NSEvent) {
            guard session.input != nil, let r = renderer else { return }
            let place = r.place(in: bounds.size)
            guard bounds.width > 0, bounds.height > 0 else { return }
            if capturing {
                // A mouse's own counts have gone already (RawMouse).
                if rawMouse.speaking { return }
                // Points moved here, as the computer's pixels.
                let k = place?.pixelsPerUnit ?? 1
                if e.deltaX != 0 || e.deltaY != 0 { rawMouse.fallback(dx: Float(e.deltaX * k), dy: Float(e.deltaY * k)) }
                return
            }
            if fastInput.wasMoveHandled(at: e.timestamp) { return }
            guard let wire = freeDesktopWire(for: e) else { return }
            if wire == lastFreeWire { return }
            lastFreeWire = wire
            pendingPointer = wire
            let now = CACurrentMediaTime()
            let pace: CFTimeInterval = wanRttUs >= 20_000 ? 0.004 : (wanRttUs >= 8_000 ? 0.002 : 0)
            if now - pointerSentAt >= pace { flushPointer() }
        }

        private var pressedButtons: Set<UInt8> = []

        private func button(_ e: NSEvent, _ b: UInt8, down: Bool) {
            guard let client = session.input else { return }
            if down { pressedButtons.insert(b) }
            else if pressedButtons.remove(b) == nil { return }
            if capturing {
                moved(e)
                session.aim(index)
                rawMouse.button(b, down: down, to: client)
            } else if fastInput.consumeHandledButton(b, down: down, at: e.timestamp) {
                pendingPointer = nil
            } else if index == 0, session.has("input_button_at_v1"), let wire = freeDesktopWire(for: e) {
                // Atomic position + button in one HID report on Windows (DirectWire).
                pendingPointer = nil
                lastFreeWire = wire
                session.aim(index)
                _ = client.buttonAt(wire, button: b, down: down)
            } else {
                moved(e)
                flushPointer()
                session.aim(index)
                client.button(b, down: down)
            }
        }

        override func mouseMoved(with e: NSEvent) { moved(e) }
        override func mouseDragged(with e: NSEvent) { moved(e) }
        override func rightMouseDragged(with e: NSEvent) { moved(e) }
        override func otherMouseDragged(with e: NSEvent) { moved(e) }
        private var swallowedDown = false
        override func mouseDown(with e: NSEvent) {
            window?.makeFirstResponder(self)
            if InputSettings.captured, !capturing, session.input != nil {
                // The click that captures isn't one for the computer.
                capture(true)
                swallowedDown = true
                return
            }
            button(e, 0, down: true)
        }
        override func mouseUp(with e: NSEvent) {
            if swallowedDown {
                swallowedDown = false
                return
            }
            button(e, 0, down: false)
        }

        /// A pinch on the trackpad zooms on the computer: Control with the wheel.
        override func magnify(with e: NSEvent) {
            guard InputSettings.pinchZooms, let c = session.input, e.magnification != 0 else { return }
            flushPointer()
            session.aim(index)
            c.key(usage: 0xE0, down: true)
            c.scroll(dx: 0, dy: Float(-e.magnification * 600))
            c.key(usage: 0xE0, down: false)
        }
        override func rightMouseDown(with e: NSEvent) { button(e, 1, down: true) }
        override func rightMouseUp(with e: NSEvent) { button(e, 1, down: false) }
        /// The middle button is number 2, the side buttons (back, forward) 3 and 4, as the protocol
        /// has them; a mouse's buttons past those have nothing to stand for on the computer.
        override func otherMouseDown(with e: NSEvent) { if (2...4).contains(e.buttonNumber) { button(e, UInt8(e.buttonNumber), down: true) } }
        override func otherMouseUp(with e: NSEvent) { if (2...4).contains(e.buttonNumber) { button(e, UInt8(e.buttonNumber), down: false) } }

        override func scrollWheel(with e: NSEvent) {
            guard let r = renderer, r.videoSize != nil else { return }
            // View points to display pixels; a wheel click without precise deltas is a few lines.
            let k = (r.place(in: bounds.size)?.pixelsPerUnit ?? 1) * (e.hasPreciseScrollingDeltas ? 1 : 10)
            flushPointer()
            session.aim(index)
            session.wheel(dx: Float(-e.scrollingDeltaX * k), dy: Float(-e.scrollingDeltaY * k))
        }

        // MARK: Keys

        // A menu or sheet may consume the press and return focus before release.
        // Match ordinary releases to presses the picture actually forwarded.
        private var pressedKeys: Set<UInt16> = []

        private func key(_ e: NSEvent, down: Bool) {
            guard let client = session.input, let usage = hidUsage(forMacKeyCode: e.keyCode) else { return }
            let mapped = InputSettings.map(usage, hostOS: client.host.os, pc: session.pcKeyboard)
            let alreadySent = fastInput.consumeHandledKey(usage: mapped, down: down, at: e.timestamp)
            if down {
                if e.isARepeat, !pressedKeys.contains(usage), !alreadySent { return }
                pressedKeys.insert(usage)
            } else if pressedKeys.remove(usage) == nil, !alreadySent { return }
            if alreadySent { return }
            flushPointer()
            session.aim(index)
            session.hardKey(usage, down: down)
        }

        private func letGoOfKeys(skipping released: Set<UInt16> = []) {
            let hostOS = session.input?.host.os ?? ""
            for usage in pressedKeys {
                let mapped = InputSettings.map(usage, hostOS: hostOS, pc: session.pcKeyboard)
                if !released.contains(mapped) { session.hardKey(usage, down: false) }
            }
            pressedKeys.removeAll()
            letGoOfModifiers(skipping: released)
        }

        /// A key held down repeats here, and the repeats are sent, as the Windows and Linux viewers
        /// do: Windows doesn't repeat a key it was sent, so a held ⌫ would delete only once.
        override func keyDown(with e: NSEvent) { key(e, down: true) }
        override func keyUp(with e: NSEvent) { key(e, down: false) }

        /// ⌘ shortcuts go to the host too, except ⌘Q, which stays with this app. Not with right ⌘
        /// alone when it is AltGr on the computer: there it is @ on a German layout.
        override func performKeyEquivalent(with e: NSEvent) -> Bool {
            guard let input = session.input, window?.firstResponder === self, e.type == .keyDown else { return false }
            if e.modifierFlags.contains(.command), e.charactersIgnoringModifiers == "q", !keyIsForComputer(e, hostOS: input.host.os) { return false }
            key(e, down: true)
            return true
        }

        /// ⌘Q is the computer's: with the PC keyboard ⌘ is Alt there; otherwise when right ⌘ is
        /// down as AltGr and left ⌘ isn't (the device bits of the modifier flags).
        private func keyIsForComputer(_ e: NSEvent, hostOS: String) -> Bool {
            if hostOS != "macos", session.pcKeyboard { return true }
            let flags = e.modifierFlags.rawValue
            return InputSettings.rightCommandIsAltGr(hostOS: hostOS) && flags & 0x10 != 0 && flags & 0x8 == 0
        }

        override func flagsChanged(with e: NSEvent) {
            guard let client = session.input, let usage = hidUsage(forMacKeyCode: e.keyCode) else { return }
            if e.keyCode == 57 {  // caps lock reports a change of state, not a press
                flushPointer()
                session.aim(index)
                client.key(usage: usage, down: true)
                client.key(usage: usage, down: false)
                return
            }
            let masks: [UInt16: UInt] = [
                59: 0x1, 56: 0x2, 60: 0x4, 55: 0x8, 54: 0x10, 58: 0x20, 61: 0x40, 62: 0x2000,
            ]
            guard let mask = masks[e.keyCode] else { return }
            let down = e.modifierFlags.rawValue & mask != 0
            let mapped = InputSettings.map(usage, hostOS: client.host.os, pc: session.pcKeyboard)
            let alreadySent = fastInput.consumeHandledKey(usage: mapped, down: down, at: e.timestamp)
            if down == modifiersDown.contains(e.keyCode), !alreadySent { return }
            if down { modifiersDown.insert(e.keyCode) } else { modifiersDown.remove(e.keyCode) }
            if !alreadySent {
                flushPointer()
                session.aim(index)
                session.hardKey(usage, down: down)
            }
            // Control and Option together, and nothing else: the captured pointer is let go.
            let held = e.modifierFlags.intersection([.control, .option, .command, .shift])
            if capturing, down, held == [.control, .option] { releaseInput() }
        }

        override func becomeFirstResponder() -> Bool {
            let accepted = super.becomeFirstResponder()
            if accepted {
                keyboardFocusChanged?(true)
                syncFastInput()
            }
            return accepted
        }

        /// Let go of anything still held when the window loses the keyboard.
        override func resignFirstResponder() -> Bool {
            keyboardFocusChanged?(false)
            releaseInput()
            return super.resignFirstResponder()
        }
    }

    struct ViewerRepresentable: NSViewRepresentable {
        let session: ViewerSession
        var keyboardShown = false
        func makeNSView(context: Context) -> ViewerView { ViewerView(session: session) }
        func updateNSView(_ v: ViewerView, context: Context) {}
    }
#else
    import UIKit

    /// An invisible view that runs a display link to feed the meter while the connect form is up.
    final class RefreshProbeView: UIView {
        let meter: RefreshMeter
        private var link: CADisplayLink?
        init(meter: RefreshMeter) {
            self.meter = meter
            super.init(frame: .zero)
            isUserInteractionEnabled = false
        }
        required init?(coder: NSCoder) { fatalError() }
        override func didMoveToWindow() {
            super.didMoveToWindow()
            link?.invalidate()
            link = nil
            guard let window else { return }
            let l = CADisplayLink(target: self, selector: #selector(tick(_:)))
            let top = Float(window.screen.maximumFramesPerSecond)
            l.preferredFrameRateRange = CAFrameRateRange(minimum: top, maximum: top, preferred: top)
            l.add(to: .main, forMode: .common)
            link = l
        }
        @objc private func tick(_ l: CADisplayLink) { meter.tick(l.timestamp) }
    }

    struct RefreshProbe: UIViewRepresentable {
        let meter: RefreshMeter
        func makeUIView(context: Context) -> RefreshProbeView { RefreshProbeView(meter: meter) }
        func updateUIView(_ v: RefreshProbeView, context: Context) {}
    }

    final class ViewerView: UIView, UIKeyInput, UIPointerInteractionDelegate, UIGestureRecognizerDelegate {
        let session: ViewerSession
        private var link: CADisplayLink?
        private var slots: [UITouch: UInt8] = [:]
        private var pendingPointer: (Float, Float)?
        private var buttonsDown: [UITouch: UInt8] = [:]
        private var lastScroll = CGPoint.zero

        /// Whether the on-screen keyboard is up. The view is always first responder (for a
        /// hardware keyboard); an empty input view stands in for the keyboard while it is hidden.
        var keyboardShown = false {
            didSet { if keyboardShown != oldValue { reloadInputViews() } }
        }
        private let noKeyboard = UIView()
        override var inputView: UIView? { keyboardShown ? nil : noKeyboard }

        init(session: ViewerSession) {
            self.session = session
            super.init(frame: .zero)
            isMultipleTouchEnabled = true
            backgroundColor = .black
            if let l = session.renderer?.layer { layer.addSublayer(l) }
            // A trackpad or mouse: the pointer hovering, and two-finger or wheel scrolling.
            addGestureRecognizer(UIHoverGestureRecognizer(target: self, action: #selector(hover)))
            let scroll = UIPanGestureRecognizer(target: self, action: #selector(scrolled))
            scroll.allowedScrollTypesMask = .all
            scroll.allowedTouchTypes = []
            addGestureRecognizer(scroll)
            // The iPad's own pointer is hidden over the stream; the host's cursor is drawn in
            // its place, at the pointer's position (see below).
            addInteraction(UIPointerInteraction(delegate: self))
            // Three fingers tapped anywhere: the session's controls. One and two fingers belong
            // to the computer; the three that made the tap are taken back from it.
            let three = UITapGestureRecognizer(target: self, action: #selector(threeFingers))
            three.numberOfTouchesRequired = 3
            three.cancelsTouchesInView = true
            addGestureRecognizer(three)
            // A pinch magnifies this device's view of the picture (for those who leave that on);
            // the fingers that made it are taken back from the computer.
            let pinch = UIPinchGestureRecognizer(target: self, action: #selector(pinched))
            pinch.cancelsTouchesInView = true
            pinch.delegate = self
            addGestureRecognizer(pinch)
            cursorView.isHidden = true
            cursorView.isUserInteractionEnabled = false
            addSubview(cursorView)
            session.cursorShapeChanged = { [weak self] in self?.updateCursorShape() }
            session.cursorMoved = { [weak self] x, y, visible in self?.hostMovedCursor(x: x, y: y, visible: visible) }
        }

        // MARK: The host's cursor, drawn here at the local pointer

        private let cursorView = UIImageView()
        private var cursorHot = CGPoint.zero
        private var drawnPointer = PicturePointer()
        private var lastLocalMove: CFTimeInterval = 0

        /// The cursor's shape and size, and its place on the picture: called when any of the cursor,
        /// the picture's size, the view's or its magnification is another.
        private func updateCursorShape() {
            if let r = session.renderer { drawnPointer.follow(r.videoRect(in: bounds.size)) }
            guard let known = session.hostCursor, let c = known, let r = session.renderer, r.videoSize != nil else {
                cursorView.image = nil
                cursorView.isHidden = true
                return
            }
            let k = 1 / (r.place(in: bounds.size)?.pixelsPerUnit ?? 1)
            cursorView.image = UIImage(cgImage: c.image)
            cursorView.bounds = CGRect(x: 0, y: 0, width: CGFloat(c.image.width) * k, height: CGFloat(c.image.height) * k)
            cursorHot = CGPoint(x: CGFloat(c.hotX) * k, y: CGFloat(c.hotY) * k)
            placeCursor()
        }

        private func placeCursor() {
            guard let p = drawnPointer.at, cursorView.image != nil else {
                cursorView.isHidden = true
                return
            }
            let size = cursorView.bounds.size
            cursorView.center = CGPoint(x: p.x - cursorHot.x + size.width / 2, y: p.y - cursorHot.y + size.height / 2)
            cursorView.isHidden = false
        }

        private func localPointer(at p: CGPoint?) {
            drawnPointer.hold(at: p)
            lastLocalMove = CACurrentMediaTime()
            placeCursor()
        }

        /// The host's own report of where its cursor is. It echoes our moves a pipeline's delay
        /// later, so it only counts when the local pointer has been still (the host moved it).
        private func hostMovedCursor(x: Float, y: Float, visible: Bool) {
            guard CACurrentMediaTime() - lastLocalMove > 0.3, let r = session.renderer else { return }
            if !visible {
                drawnPointer.hold(at: nil)
            } else {
                drawnPointer.put(on: CGPoint(x: CGFloat(x), y: CGFloat(y)), of: r.videoRect(in: bounds.size))
            }
            placeCursor()
        }

        func pointerInteraction(_ interaction: UIPointerInteraction, styleFor region: UIPointerRegion) -> UIPointerStyle? {
            .hidden()
        }

        required init?(coder: NSCoder) { fatalError() }

        override var canBecomeFirstResponder: Bool { true }

        @objc private func threeFingers() { session.toggleControls?() }

        // MARK: Magnifying the view

        private var pinchStart: CGFloat = 1
        private var pinchAnchor = CGPoint.zero  // the spot of the picture under the fingers, as fractions

        override func gestureRecognizerShouldBegin(_ g: UIGestureRecognizer) -> Bool {
            g is UIPinchGestureRecognizer ? InputSettings.viewZoom && session.renderer?.videoSize != nil : super.gestureRecognizerShouldBegin(g)
        }

        @objc private func pinched(_ g: UIPinchGestureRecognizer) {
            guard let r = session.renderer, bounds.width > 0, bounds.height > 0 else { return }
            let at = g.location(in: self)
            switch g.state {
            case .began:
                // Any touches of this pinch that reached the computer are over.
                for (_, slot) in slots { session.input?.touch(phase: 2, slot: slot, x: 0, y: 0) }
                slots = [:]
                pad = [:]
                pinchStart = max(1, r.zoom)
                let rect = r.videoRect(in: bounds.size)
                pinchAnchor = CGPoint(x: (at.x - rect.minX) / rect.width, y: (at.y - rect.minY) / rect.height)
            case .changed, .ended:
                let z = min(8, max(1, pinchStart * g.scale))
                let base = r.videoRect(in: bounds.size, zoomed: false)
                // The spot under the fingers stays under them.
                r.zoomOrigin = CGPoint(
                    x: (at.x - pinchAnchor.x * base.width * z) / bounds.width, y: (at.y - pinchAnchor.y * base.height * z) / bounds.height)
                r.zoom = g.state == .ended && z < 1.08 ? 1 : z
                updateCursorShape()
            default: break
            }
        }

        /// The system's own three-finger gestures for text (undo, copy, paste) stay out of it.
        override var editingInteractionConfiguration: UIEditingInteractionConfiguration { .none }

        // MARK: Shortcuts that stay on this device (shown when Command is held)

        /// Control-Option-Command with M shows or hides the controls, with D disconnects: three
        /// modifiers together are nothing a desktop is likely to want, and nothing iPadOS takes.
        private static let localKeys: [UIKeyboardHIDUsage: Int] = [.keyboardM: 0, .keyboardD: 1]
        private var keysDown: Set<UInt16> = []
        private var lastLocal: CFTimeInterval = 0

        override var keyCommands: [UIKeyCommand]? {
            let flags: UIKeyModifierFlags = [.control, .alternate, .command]
            let show = UIKeyCommand(title: "Show or Hide Session Controls", action: #selector(localShortcut(_:)), input: "m", modifierFlags: flags)
            let leave = UIKeyCommand(title: "Disconnect", action: #selector(localShortcut(_:)), input: "d", modifierFlags: flags)
            for c in [show, leave] { c.wantsPriorityOverSystemBehavior = true }
            return [show, leave]
        }

        @objc private func localShortcut(_ command: UIKeyCommand) { runLocal(command.input == "d" ? 1 : 0) }

        private func runLocal(_ which: Int) {
            // The key press and the key command both lead here: once is enough.
            let now = CACurrentMediaTime()
            guard now - lastLocal > 0.3 else { return }
            lastLocal = now
            // The modifiers went to the computer as they were pressed: let them go there.
            for usage in keysDown { session.hardKey(usage, down: false) }
            keysDown = []
            if which == 0 { session.toggleControls?() } else { session.leaveRequested?() }
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            link?.invalidate()
            link = nil
            guard let window else { return }
            let l = CADisplayLink(target: self, selector: #selector(tick(_:)))
            let top = Float(window.screen.maximumFramesPerSecond)
            l.preferredFrameRateRange = CAFrameRateRange(minimum: min(60, top), maximum: top, preferred: top)
            l.add(to: .main, forMode: .common)
            link = l
            becomeFirstResponder()
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            guard let r = session.renderer else { return }
            let scale = window?.screen.nativeScale ?? contentScaleFactor
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            r.layer.frame = bounds
            r.layer.contentsScale = scale
            r.drawableSize = CGSize(width: (bounds.width * scale).rounded(), height: (bounds.height * scale).rounded())
            CATransaction.commit()
            r.setNeedsRedraw()
            updateCursorShape()
        }

        private var cursorVideoSize: CGSize?

        @objc private func tick(_ displayLink: CADisplayLink) {
            session.renderer?.noteDisplayRefresh(target: displayLink.targetTimestamp, duration: displayLink.duration)
            session.reportVsyncPhase(targetTimestamp: displayLink.targetTimestamp, duration: displayLink.duration)
            flushPointer()
            session.renderer?.tick()
            // The cursor's size follows the picture's, which is known once a frame is in.
            let v = session.renderer?.videoSize
            if v != cursorVideoSize {
                cursorVideoSize = v
                updateCursorShape()
            }
        }

        // MARK: Pointer (trackpad or mouse)

        private func fraction(_ p: CGPoint) -> (Float, Float)? {
            guard let r = session.renderer else { return nil }
            let rect = r.videoRect(in: bounds.size)
            guard rect.width > 0, rect.height > 0 else { return nil }
            return (
                Float(min(max((p.x - rect.minX) / rect.width, 0), 1)),
                Float(min(max((p.y - rect.minY) / rect.height, 0), 1))
            )
        }

        /// Pointer moves are kept to one per refresh, and sent ahead of any click or key.
        private func flushPointer() {
            guard let p = pendingPointer else { return }
            pendingPointer = nil
            session.aim(session.touchDisplay)
            session.input?.pointerTo(x: p.0, y: p.1)
        }

        /// Hover events already come at most once per refresh, so they go straight out; waiting
        /// for the next display tick would only add delay to the host's cursor.
        @objc private func hover(_ g: UIHoverGestureRecognizer) {
            let p = g.location(in: self)
            if g.state == .ended || g.state == .cancelled {
                localPointer(at: nil)
                return
            }
            guard let f = fraction(p) else { return }
            localPointer(at: p)
            pendingPointer = nil
            session.aim(session.touchDisplay)
            session.input?.pointerTo(x: f.0, y: f.1)
        }

        @objc private func scrolled(_ g: UIPanGestureRecognizer) {
            let t = g.translation(in: self)
            if g.state == .began { lastScroll = .zero }
            guard g.state == .began || g.state == .changed, let r = session.renderer, r.videoSize != nil else { return }
            let k = r.place(in: bounds.size)?.pixelsPerUnit ?? 1
            flushPointer()
            session.wheel(dx: Float(-(t.x - lastScroll.x) * k), dy: Float(-(t.y - lastScroll.y) * k))
            lastScroll = t
        }

        /// A click or drag with a trackpad or mouse arrives as a touch of its own kind.
        private func pointer(_ t: UITouch, _ event: UIEvent?, phase: UInt8) {
            localPointer(at: t.location(in: self))
            if let f = fraction(t.location(in: self)) { pendingPointer = f }
            flushPointer()
            switch phase {
            case 0:
                let b: UInt8 = event?.buttonMask.contains(.secondary) == true ? 1 : 0
                buttonsDown[t] = b
                session.input?.button(b, down: true)
            case 2:
                if let b = buttonsDown.removeValue(forKey: t) { session.input?.button(b, down: false) }
            default: break
            }
        }

        // MARK: The finger as a trackpad

        /// One finger dragged anywhere moves the pointer; a tap clicks, a tap with two fingers
        /// is the right button, two fingers dragged scroll, and a tap followed at once by a
        /// finger held drags.
        private var pad: [UITouch: CGPoint] = [:]
        private var padBegan: CFTimeInterval = 0
        private var padTravel: CGFloat = 0
        private var padMost = 0
        private var padLastTap: CFTimeInterval = 0
        private var padDragging = false

        private func trackpad(_ touches: Set<UITouch>, phase: UInt8) {
            guard let r = session.renderer, let c = session.input else { return }
            let place = r.place(in: bounds.size)
            let rect = place?.rect ?? CGRect(origin: .zero, size: bounds.size)
            let now = CACurrentMediaTime()
            switch phase {
            case 0:
                if pad.isEmpty {
                    padBegan = now
                    padTravel = 0
                    padMost = 0
                    if now - padLastTap < 0.3 {
                        padDragging = true
                        c.button(0, down: true)
                    }
                }
                for t in touches { pad[t] = t.location(in: self) }
                padMost = max(padMost, pad.count)
            case 1:
                var d = CGPoint.zero
                var n: CGFloat = 0
                for t in touches {
                    guard let was = pad[t] else { continue }
                    let p = t.location(in: self)
                    d.x += p.x - was.x
                    d.y += p.y - was.y
                    n += 1
                    pad[t] = p
                }
                guard n > 0 else { return }
                d.x /= n
                d.y /= n
                padTravel += hypot(d.x, d.y)
                if pad.count >= 2 {
                    let k = place?.pixelsPerUnit ?? 1
                    session.wheel(dx: Float(-d.x * k), dy: Float(-d.y * k))
                } else {
                    let speed = InputSettings.pointerFactor
                    var p = drawnPointer.at ?? CGPoint(x: rect.midX, y: rect.midY)
                    p.x = min(max(p.x + d.x * speed, rect.minX), rect.maxX)
                    p.y = min(max(p.y + d.y * speed, rect.minY), rect.maxY)
                    drawnPointer.push(to: p, over: rect)
                    lastLocalMove = CACurrentMediaTime()
                    placeCursor()
                    if let f = fraction(p) { c.pointerTo(x: f.0, y: f.1) }
                }
            default:
                for t in touches { pad[t] = nil }
                guard pad.isEmpty else { return }
                if padDragging {
                    padDragging = false
                    c.button(0, down: false)
                } else if now - padBegan < 0.3, padTravel < 8 {
                    // Where the pointer is: the tap itself is not a place.
                    if let p = drawnPointer.at, let f = fraction(p) { c.pointerTo(x: f.0, y: f.1) }
                    if padMost == 1, InputSettings.tapToClick {
                        c.button(0, down: true)
                        c.button(0, down: false)
                        padLastTap = now
                        Haptics.key()
                    } else if padMost == 2, InputSettings.twoFingerRight {
                        c.button(1, down: true)
                        c.button(1, down: false)
                        Haptics.key()
                    }
                }
            }
        }

        // MARK: Touch

        private func send(_ touches: Set<UITouch>, _ event: UIEvent?, phase: UInt8) {
            guard let r = session.renderer else { return }
            session.aim(session.touchDisplay)
            let rect = r.videoRect(in: bounds.size)
            guard rect.width > 0, rect.height > 0 else { return }
            // Apple Pencil to a computer that takes a pen: its pressure and tilt go with it, in
            // either touch mode. The pen is out of range again once it lifts.
            var touches = touches
            if session.has("pen") {
                for t in touches where t.type == .pencil {
                    let p = t.location(in: self)
                    let x = Float(min(max((p.x - rect.minX) / rect.width, 0), 1))
                    let y = Float(min(max((p.y - rect.minY) / rect.height, 0), 1))
                    let pressure = phase == 2 ? 0 : Float(t.maximumPossibleForce > 0 ? t.force / t.maximumPossibleForce : 0.5)
                    // Altitude (0 flat, 90° upright) and azimuth to tilt in x and y, in degrees.
                    let alt = max(Double(t.altitudeAngle), 0.01), az = Double(t.azimuthAngle(in: self))
                    let tiltX = Float(atan(cos(az) / tan(alt)) * 180 / .pi), tiltY = Float(atan(sin(az) / tan(alt)) * 180 / .pi)
                    var twist: Float = 0
                    if #available(iOS 17.5, *) { twist = Float((Double(t.rollAngle) * 180 / .pi).truncatingRemainder(dividingBy: 360) + (t.rollAngle < 0 ? 360 : 0)) }
                    session.client?.pen(phase: phase, buttons: 0, x: x, y: y, pressure: pressure, tiltX: tiltX, tiltY: tiltY, twist: twist)
                    if phase == 2 { session.client?.pen(phase: 4, buttons: 0, x: x, y: y, pressure: 0, tiltX: 0, tiltY: 0, twist: 0) }
                }
                touches = touches.filter { $0.type != .pencil }
                if touches.isEmpty { return }
            }
            if InputSettings.trackpadTouch || !pad.isEmpty {
                let fingers = touches.filter { $0.type != .indirectPointer }
                for t in touches where t.type == .indirectPointer { pointer(t, event, phase: phase) }
                if !fingers.isEmpty { trackpad(fingers, phase: phase) }
                return
            }
            for t in touches {
                if t.type == .indirectPointer {
                    pointer(t, event, phase: phase)
                    continue
                }
                var slot = slots[t]
                if slot == nil, phase == 0 {
                    slot = (0..<10).first { s in !slots.values.contains(s) }
                    if let slot { slots[t] = slot }
                }
                guard let slot else { continue }
                let p = t.location(in: self)
                let x = min(max((p.x - rect.minX) / rect.width, 0), 1)
                let y = min(max((p.y - rect.minY) / rect.height, 0), 1)
                session.input?.touch(phase: phase, slot: slot, x: Float(x), y: Float(y))
                if phase == 2 { slots[t] = nil }
            }
        }

        override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) { send(touches, event, phase: 0) }
        override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) { send(touches, event, phase: 1) }
        override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) { send(touches, event, phase: 2) }
        override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) { send(touches, event, phase: 2) }

        // MARK: On-screen keyboard (text goes in as typed; Return and Delete as keys)

        var hasText: Bool { true }
        var autocorrectionType: UITextAutocorrectionType { get { .no } set {} }
        var autocapitalizationType: UITextAutocapitalizationType { get { .none } set {} }
        var spellCheckingType: UITextSpellCheckingType { get { .no } set {} }
        var smartQuotesType: UITextSmartQuotesType { get { .no } set {} }
        var smartDashesType: UITextSmartDashesType { get { .no } set {} }
        var smartInsertDeleteType: UITextSmartInsertDeleteType { get { .no } set {} }
        var keyboardAppearance: UIKeyboardAppearance { get { .dark } set {} }

        private func tap(_ usage: UInt16) {
            session.input?.key(usage: usage, down: true)
            session.input?.key(usage: usage, down: false)
        }

        /// The key for a plain character, by position on a US layout (letters and digits only).
        private func usage(for ch: Character) -> UInt16? {
            guard let a = ch.lowercased().unicodeScalars.first?.value, ch.unicodeScalars.count == 1 else { return nil }
            if a >= 97, a <= 122 { return UInt16(0x04 + a - 97) }
            if a >= 49, a <= 57 { return UInt16(0x1E + a - 49) }
            if a == 48 { return 0x27 }
            if a == 32 { return 0x2C }
            return nil
        }

        func insertText(_ text: String) {
            flushPointer()
            if session.modifiersLatched, text.allSatisfy({ usage(for: $0) != nil }) {
                for ch in text { if let u = usage(for: ch) { tap(u) } }
                return
            }
            // Send runs of plain text as text, and the keys an input method can't express as keys.
            var run = ""
            func flush() {
                if !run.isEmpty { session.input?.text(run) }
                run = ""
            }
            for ch in text {
                switch ch {
                case "\n", "\r": flush(); tap(0x28)
                case "\t": flush(); tap(0x2B)
                default: run.append(ch)
                }
            }
            flush()
        }

        func deleteBackward() {
            flushPointer()
            tap(0x2A)
        }

        // MARK: Hardware keyboard (a UIKey's code is already the USB HID usage)

        private func keys(_ presses: Set<UIPress>, down: Bool) -> Bool {
            var handled = false
            for p in presses {
                guard let k = p.key else { continue }
                // A shortcut of this app's own: it doesn't go to the computer.
                if k.modifierFlags.isSuperset(of: [.control, .alternate, .command]), let which = Self.localKeys[k.keyCode] {
                    if down { runLocal(which) }
                    handled = true
                    continue
                }
                flushPointer()
                let usage = UInt16(k.keyCode.rawValue)
                if down { keysDown.insert(usage) } else if keysDown.remove(usage) == nil { handled = true; continue }
                session.hardKey(usage, down: down)
                handled = true
            }
            return handled
        }

        override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
            if !keys(presses, down: true) { super.pressesBegan(presses, with: event) }
        }
        override func pressesEnded(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
            if !keys(presses, down: false) { super.pressesEnded(presses, with: event) }
        }
        override func pressesCancelled(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
            if !keys(presses, down: false) { super.pressesCancelled(presses, with: event) }
        }
    }

    struct ViewerRepresentable: UIViewRepresentable {
        let session: ViewerSession
        var keyboardShown = false
        func makeUIView(context: Context) -> ViewerView { ViewerView(session: session) }
        func updateUIView(_ v: ViewerView, context: Context) { v.keyboardShown = keyboardShown }
    }
#endif
