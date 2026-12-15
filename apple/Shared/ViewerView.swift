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
        @objc private func tick(_ l: CADisplayLink) { meter.tick(l.timestamp) }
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
        private var lastNs: UInt64 = 0
        private var connected: NSObjectProtocol?
        private var on = false
        private var captureID: UUID?
        private var prediction = CursorPrediction(
            adaptive: ProcessInfo.processInfo.environment["RM_CURSOR_ADAPT"] != "0",
            qualityControl: ProcessInfo.processInfo.environment["RM_CURSOR_QUALITY"] != "0",
            stable: ProcessInfo.processInfo.environment["RM_CURSOR_STABLE"] == "1",
            shadow: ProcessInfo.processInfo.environment["RM_CURSOR_SHADOW"] == "1")
        private let baselineDirect = ProcessInfo.processInfo.environment["RM_CURSOR_DIRECT"] == "1"
        private let crossover = ProcessInfo.processInfo.environment["RM_CURSOR_ABBA"] == "1"
        private var block: Int?
        private var warmup = 0
        private var direct: Bool {
            guard let block else { return baselineDirect }
            return block == 1 || block == 2
        }
        private weak var output: VideoRenderer?
        private var size = CGSize.zero
        private var confirmed: SIMD2<Float>?
        private var sequence: UInt64 = 0
        private var firstNs: UInt64?
        private var lastBatch: (first: UInt64, last: UInt64)?
        private var appKitMove: (motion: UInt64, ns: UInt64)?
        private var context = VideoRenderer.CursorPresentation.Context()
        private var previousStep: (delta: SIMD2<Float>, ns: UInt64)?

        private func resetLocked() {
            prediction.reset()
            lastBatch = nil
            appKitMove = nil
            confirmed = nil
            size = .zero
            context = .init()
            previousStep = nil
        }
        private var redraw: (() -> Void)?
        private var redrawPending = false

        /// Main thread. `client` again whenever it may have changed (a session started anew).
        func start(_ client: CoreClient?, redraw: (() -> Void)?, output: VideoRenderer?) {
            aim(client)
            guard !on else { return }
            on = true
            lock.withLock {
                captureID = UUID()
                self.output = output
                self.redraw = redraw
            }
        }

        // Keep device callbacks separate from session setup. A synthetic
        // input stream must never subscribe to the user's physical mouse.
        func attachDevices() {
            guard on, connected == nil else { return }
            GCMouse.mice().forEach(attach)
            connected = NotificationCenter.default.addObserver(forName: .GCMouseDidConnect, object: nil, queue: .main) { [weak self] n in
                if let m = n.object as? GCMouse, self?.on == true { self?.attach(m) }
            }
        }

        func aim(_ client: CoreClient?) {
            lock.lock()
            if self.client !== client {
                resetLocked()
                firstNs = nil
                sum = (0, 0)
                dueNs = nil
                sentNs = 0
            }
            self.client = client
            lock.unlock()
        }

        func stop() {
            guard on else { return }
            on = false
            if let observer = connected {
                NotificationCenter.default.removeObserver(observer)
                GCMouse.mice().forEach { $0.mouseInput?.mouseMovedHandler = nil }
                connected = nil
            }
            lock.withLock {
                captureID = nil
                block = nil
                warmup = 0
                client = nil
                output = nil
                firstNs = nil
                redraw = nil
                redrawPending = false
                resetLocked()
                lastNs = 0
                sum = (0, 0)
                dueNs = nil
                sentNs = 0
            }
        }

        /// Whether a mouse is saying its own movement just now: AppKit's events for the same
        /// movement are then left out.
        var speaking: Bool {
            lock.lock()
            defer { lock.unlock() }
            return lastNs != 0 && DispatchTime.now().uptimeNanoseconds - lastNs < 250_000_000
        }

        /// Movement not sent yet, when the last went, and whether a send is already due.
        private var sum: (Float, Float) = (0, 0)
        private var sentNs: UInt64 = 0
        private var dueNs: UInt64?
        /// What the mice said and what was sent, since last asked (the figures log, each second).
        private static let countLock = NSLock()
        private static var counts = (said: 0, sent: 0)
        static func takeCounts() -> (said: Int, sent: Int) {
            countLock.lock()
            defer { countLock.unlock() }
            let c = counts
            counts = (0, 0)
            return c
        }

        private func attach(_ mouse: GCMouse) {
            guard let captureID = lock.withLock({ self.captureID }) else { return }
            mouse.handlerQueue = queue
            mouse.mouseInput?.mouseMovedHandler = { [weak self] _, dx, dy in
                guard let self, dx != 0 || dy != 0 else { return }
                let now = DispatchTime.now().uptimeNanoseconds
                Self.countLock.lock()
                Self.counts.said += 1
                Self.countLock.unlock()
                self.lock.lock()
                guard self.captureID == captureID else { self.lock.unlock(); return }
                self.lastNs = now
                if self.firstNs == nil { self.firstNs = now }
                // Up is positive here; down is on the computer.
                self.sum.0 += dx
                self.sum.1 -= dy
                // One a millisecond at most, the movement between added up: a mouse may speak
                // 8000 times a second, and messages sent that fast wait in line for seconds.
                let deadline = self.sentNs &+ 1_000_000
                let schedule = deadline > now && self.dueNs == nil
                if schedule { self.dueNs = deadline }
                self.lock.unlock()
                if deadline <= now {
                    self.flush(captureID: captureID)
                } else if schedule {
                    self.queue.asyncAfter(deadline: DispatchTime(uptimeNanoseconds: deadline)) { [weak self] in
                        self?.flush(captureID: captureID, deadline: deadline)
                    }
                }
            }
        }

        /// Send what has added up. Also before a click or a key, so that it lands after the move.
        func flush(captureID expected: UUID? = nil, deadline: UInt64? = nil, displayTick: Bool = false) {
            lock.lock()
            defer { lock.unlock() }
            guard let captureID, expected == nil || captureID == expected else { return }
            // A click or key may have flushed this timer's batch already.
            if let deadline, dueNs != deadline { return }
            flushLocked(displayTick: displayTick)
        }

        private func flushLocked(displayTick: Bool = false) {
            let (dx, dy) = sum
            let first = firstNs
            firstNs = nil
            sum = (0, 0)
            dueNs = nil
            guard dx != 0 || dy != 0 else { return }
            lastBatch = (first ?? lastNs, lastNs)
            sentNs = DispatchTime.now().uptimeNanoseconds
            Self.countLock.lock()
            Self.counts.sent += 1
            Self.countLock.unlock()
            send(dx: dx, dy: dy, source: .raw, now: sentNs, displayTick: displayTick)
        }

        // Keep a raw mouse callback from slipping a later move between
        // the endpoint recorded for this click and the actual button.
        func button(_ button: UInt8, down: Bool, to target: CoreClient, at time: Double) {
            // Return a value snapshot before releasing the raw lock. The
            // diagnostic history is inspected only after sending and unlocking.
            typealias Sample = (VideoRenderer, UInt64, UInt64?, SIMD2<Float>?, SIMD2<Float>?, CGSize,
                                VideoRenderer.CursorPresentation.Context)
            var buttonStamp: (VideoRenderer, UInt64)?
            let sample: Sample? = lock.withLock {
                if client === target {
                    flushLocked()
                    if down, redraw != nil,
                       prediction.anchored || output?.scoresCursor == true || output?.measuringInputs == true {
                        let sendNs = DispatchTime.now().uptimeNanoseconds
                        let id = target.trackedButton(button)
                        if prediction.anchored {
                            if id == 0 { prediction.markClick() }
                            else { prediction.markClick(id: id) }
                        }
                        guard id != 0, let output else { return nil }
                        buttonStamp = (output, id)
                        guard output.scoresCursor else { return nil }
                        var snapshot = prediction
                        let point = snapshot.position(now: sendNs)
                        let predicted = point.map { SIMD2($0.x, $0.y) } ?? (snapshot.anchored ? confirmed : nil)
                        let shadow = snapshot.shadowPosition.map { SIMD2($0.x, $0.y) }
                        var timing = context
                        timing.sentNs = sendNs
                        if !snapshot.anchored { timing.anchorNs = nil }
                        timing.pending = snapshot.anchored ? snapshot.pendingCount : nil
                        timing.oldestNs = snapshot.oldestPendingNs
                        timing.modelGapPx = snapshot.modelGapPx
                        return (output, id, snapshot.anchored ? snapshot.displayedMotion : nil, predicted, shadow, size, timing)
                    }
                }
                target.button(button, down: down)
                return nil
            }
            if let (renderer, id) = buttonStamp { renderer.noteButton(id, at: time) }
            if let (renderer, id, motion, predicted, shadow, size, timing) = sample {
                renderer.cursorPress(id: id, at: time, motion: motion, predicted: predicted, shadow: shadow,
                                     width: Int(size.width), height: Int(size.height), context: timing)
            }
        }

        func confirmClick(id: UInt64, motion: UInt64, x: Float, y: Float) {
            lock.withLock {
                prediction.confirmClick(id: id, motion: motion, x: x, y: y, now: DispatchTime.now().uptimeNanoseconds)
            }
        }

        func fallback(dx: Float, dy: Float) {
            lock.withLock { send(dx: dx, dy: dy, source: .appKit, now: DispatchTime.now().uptimeNanoseconds) }
        }

        // Called with lock held. The same movement goes to the game exactly
        // once. Only the overlay sees the provisional position.
        private func send(dx: Float, dy: Float, source: CursorPrediction.Source, now: UInt64,
                          displayTick: Bool = false) {
            guard let client else { return }
            var route: VideoRenderer.CursorRoute?
            defer {
                if let batches = output?.cursorBatches {
                    let raw = source == .raw
                    let switched = context.raw.map { $0 != raw } ?? false
                    let delta = SIMD2(dx, dy)
                    let reversed = !switched && previousStep.map {
                        now >= $0.ns && now - $0.ns <= 16_000_000 && ($0.delta * delta).sum() < 0
                    } == true
                    previousStep = (delta, now)
                    context.raw = raw
                    if switched { context.switchedNs = now }
                    if reversed { context.reversedNs = now }
                    batches.sent(route, at: now, raw: raw, anchorNs: context.anchorNs,
                                 switched: switched, reversed: reversed)
                }
            }
            guard let captureID, let redraw, prediction.anchored else {
                client.pointerBy(dx: dx, dy: dy)
                // Losing the host anchor must not look like the hand stopped.
                if source == .raw { output?.cursorInput(at: lastNs) }
                return
            }
            let id = client.trackedPointerBy(dx: dx, dy: dy)
            if source == .raw { output?.cursorInput(at: lastNs) }
            guard id != 0 else { resetLocked(); return }
            if source == .appKit { appKitMove = (id, now) }
            prediction.move(dx: dx, dy: dy, motion: id, now: now, source: source,
                            inputNs: source == .raw ? lastNs : nil)
            if source == .raw, let output {
                if crossover, output.cursorBatches != nil, block == nil {
                    warmup += 1
                    if warmup == 32 {
                        DispatchQueue.main.async { [weak self] in self?.advanceBlock(captureID, to: 0) }
                    }
                }
                // A display tick can drain the batch before the raw timer fires.
                // Keep pre-button/key flushes short and the comparison unchanged.
                let attempt = direct && (!Thread.isMainThread || (displayTick && !crossover))
                route = attempt ? .prediction : .main
                if attempt, let point = prediction.position(now: now), let stamp = stamp(), stamp.inputNs == lastNs {
                    route = output.moveCapturedCursor(x: point.x, y: point.y, stamp: stamp)
                    if route == .direct { return }
                }
            }
            guard !redrawPending else { return }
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

        // One uninterrupted capture, four equally long blocks. The clock
        // starts only after numbered raw movements have actually arrived.
        private func advanceBlock(_ capture: UUID, to next: Int) {
            lock.lock()
            guard capture == captureID, let output else { lock.unlock(); return }
            let previous = block
            let route = direct
            let report = output.endCursorBlock()
            block = next < 4 ? next : nil
            lock.unlock()
            if let previous {
                print("remoteman: ABBA result \(previous + 1)")
                report?(route)
            }
            if next < 4 {
                print("remoteman: ABBA start \(next + 1) seconds=7")
                DispatchQueue.main.asyncAfter(deadline: .now() + 7) { [weak self] in
                    self?.advanceBlock(capture, to: next + 1)
                }
            } else {
                print("remoteman: ABBA complete")
            }
            fflush(stdout)
        }

        func resetPrediction() {
            lock.withLock { resetLocked() }
        }

        private func stamp() -> VideoRenderer.CursorStamp? {
            guard let captureID, let motion = prediction.displayedMotion else { return nil }
            sequence &+= 1
            let ns = prediction.displayedInputNs
            return VideoRenderer.CursorStamp(capture: captureID, sequence: sequence, motion: motion,
                inputNs: ns, firstNs: ns == lastBatch?.last ? lastBatch?.first : nil,
                width: Int(size.width), height: Int(size.height),
                appKitNs: motion == appKitMove?.motion && prediction.pendingCount > 0 ? appKitMove?.ns : nil)
        }

        func cursor(x: Float, y: Float, motion: UInt64?, receivedNs: UInt64?, size: CGSize,
                    confirm: Bool) -> (x: Float, y: Float, stamp: VideoRenderer.CursorStamp?) {
            lock.withLock {
                guard redraw != nil else { return (x, y, nil) }
                let now = DispatchTime.now().uptimeNanoseconds
                if confirm {
                    self.size = size
                    confirmed = SIMD2(x, y)
                    prediction.confirm(x: x, y: y, visible: true, motion: motion,
                                       width: Int(size.width), height: Int(size.height), now: now)
                    context.anchorNs = prediction.anchored ? receivedNs : nil
                }
                let p = prediction.position(now: now)
                return (p?.x ?? x, p?.y ?? y, stamp())
            }
        }
    }

    final class ViewerView: NSView {
        let session: ViewerSession
        private var link: CADisplayLink?
        private var pendingPointer: (Float, Float)?
        private var modifiersDown: Set<UInt16> = []
        var keyboardFocusChanged: ((Bool) -> Void)?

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
            session.cursorPredictionReset = { [weak self] in self?.rawMouse.resetPrediction() }
            session.cursorClicked = { [weak self] sample in
                guard let self else { return }
                if self.capturing {
                    self.rawMouse.confirmClick(id: sample.id, motion: sample.motion, x: sample.point.x, y: sample.point.y)
                }
                // A receipt can also belong to an ordinary desktop click or
                // arrive just after the user released the pointer.
                self.renderer?.cursorReceipt(id: sample.id, motion: sample.motion, point: sample.point,
                                             before: sample.before, receivedNs: sample.receivedNs)
            }
            session.cursorMoved = { [weak self] _, _, _ in
                guard let self, self.capturing else { return }
                self.placeCapturedCursor(confirm: true)
            }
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
            } else if let known = session.hostCursor {
                if let c = known, let r = renderer, let v = r.videoSize, v.width > 0 {
                    // The image is in the host display's pixels; draw it at the size it has there.
                    let k = r.videoRect(in: bounds.size).width / v.width
                    let size = NSSize(width: CGFloat(c.image.width) * k, height: CGFloat(c.image.height) * k)
                    hostCursor = NSCursor(
                        image: NSImage(cgImage: c.image, size: size),
                        hotSpot: NSPoint(x: CGFloat(c.hotX) * k, y: CGFloat(c.hotY) * k))
                } else {
                    hostCursor = Self.noCursor
                }
            }
            window?.invalidateCursorRects(for: self)
        }

        #if REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
        var statisticsRect = CGRect.zero {
            didSet { if oldValue != statisticsRect { window?.invalidateCursorRects(for: self) } }
        }
        #endif

        override func resetCursorRects() {
            // With the pointer drawn by the computer (in the picture) there is none of this Mac's.
            if index != 0 { return addCursorRect(bounds, cursor: Self.noCursor) }
            let cursor = hostCursor ?? (session.pointerHere || session.input == nil ? .arrow : Self.noCursor)
            #if REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
            // Keep local controls usable even when the host hides its pointer.
            let card = bounds.intersection(statisticsRect)
            if !card.isEmpty {
                addCursorRect(card, cursor: .arrow)
                var rest = bounds
                for (edge, amount) in [(CGRectEdge.minYEdge, card.minY - bounds.minY),
                                       (.maxYEdge, bounds.maxY - card.maxY),
                                       (.minXEdge, card.minX - bounds.minX),
                                       (.maxXEdge, bounds.maxX - card.maxX)] where amount > 0 {
                    let split = rest.divided(atDistance: amount, from: edge)
                    addCursorRect(split.slice, cursor: cursor)
                    rest = split.remainder
                }
                return
            }
            #endif
            addCursorRect(bounds, cursor: cursor)
        }

        required init?(coder: NSCoder) { fatalError() }

        override func makeBackingLayer() -> CALayer { renderer?.layer ?? CALayer() }
        override var isFlipped: Bool { true }
        // The picture extends under the transparent title bar. Drags here belong
        // to the remote desktop. The session capsule has its own window drag handle.
        override var mouseDownCanMoveWindow: Bool { false }
        override var acceptsFirstResponder: Bool { true }
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool {
            #if REMOTEMAN_GPUI && !MAC_GPUI_REPLAY
            if !capturing, let event, statisticsRect.contains(convert(event.locationInWindow, from: nil)) {
                return false
            }
            #endif
            return true
        }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            link?.invalidate()
            link = nil
            NotificationCenter.default.removeObserver(self, name: NSWindow.didResignKeyNotification, object: nil)
            guard let window else {
                releaseInput()
                return
            }
            NotificationCenter.default.addObserver(self, selector: #selector(lostKey), name: NSWindow.didResignKeyNotification, object: window)
            let l = displayLink(target: self, selector: #selector(tick))
            l.add(to: .main, forMode: .common)
            link = l
            window.acceptsMouseMovedEvents = true
            window.makeFirstResponder(self)
            resize()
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
            let scale = window?.backingScaleFactor ?? 2
            r.layer.contentsScale = scale
            r.drawableSize = CGSize(width: bounds.width * scale, height: bounds.height * scale)
            r.setNeedsRedraw()
            updateCursor()
        }

        private var cursorVideoSize: CGSize?

        @objc private func tick() {
            flushPointer(displayTick: true)
            renderer?.tick()
            // The cursor's size follows the picture's, which is known once a frame is in.
            let v = renderer?.videoSize
            let resized = v != cursorVideoSize
            if resized {
                cursorVideoSize = v
                updateCursor()
            }
            if capturing {
                guard session.input != nil else { capture(false); return }
                rawMouse.aim(session.input)
                placeCapturedCursor(confirm: resized)
            }
        }

        // MARK: A captured pointer (raw movement, for 3D apps and games)

        /// While captured this Mac's pointer is hidden and held still, and its movement goes to
        /// the computer as movement. A click in the picture captures; Control-Option, the window
        /// losing the keyboard or the session ending lets go.
        private(set) var capturing = false
        private let rawMouse = RawMouse()

        private func capture(_ on: Bool) {
            guard on != capturing else { return }
            capturing = on
            CGAssociateMouseAndMouseCursorPosition(on ? 0 : 1)
            if on { NSCursor.hide() } else { NSCursor.unhide() }
            // Every move its own event while captured (for a trackpad, and a mouse that isn't
            // heard from directly).
            NSEvent.isMouseCoalescingEnabled = !on
            if index == 0 { renderer?.resetCursorCapture(releasing: !on) }
            if on {
                session.aim(index)
                let client = session.input
                let predict = index == 0 && session.pointerHere && ProcessInfo.processInfo.environment["RM_CURSOR_PREDICT"] == "1"
                    && client?.host.os == "windows" && client?.features.contains("cursor_motion_v1") == true
                let env = ProcessInfo.processInfo.environment
                if env["RM_CURSOR_TIMING"] == "1" {
                    let stable = env["RM_CURSOR_STABLE"] == "1" && env["RM_CURSOR_ADAPT"] != "0" && env["RM_CURSOR_QUALITY"] != "0"
                    print("remoteman: capture prediction=\(predict) mice=\(GCMouse.mice().count) click=\(client?.features.contains("cursor_click_v1") == true)"
                          + " local=\(session.pointerHere) captured=\(capturing) direct=\(env["RM_CURSOR_DIRECT"] == "1")"
                          + " abba=\(env["RM_CURSOR_ABBA"] == "1") stable=\(stable) shadow=\(env["RM_CURSOR_SHADOW"] == "1")"
                          + String(format: " t_s=%.6f", CACurrentMediaTime()))
                    fflush(stdout)
                }
                let redraw: () -> Void = { [weak self] in
                    guard let self, self.capturing else { return }
                    self.placeCapturedCursor()
                }
                rawMouse.start(client, redraw: predict ? redraw : nil, output: predict ? renderer : nil)
                rawMouse.attachDevices()
                placeCapturedCursor(confirm: true)
            } else {
                rawMouse.stop()
                renderer?.setCapturedCursor(image: nil, hotX: 0, hotY: 0, x: 0, y: 0, visible: false)
            }
            pendingPointer = nil
            session.pointerCaptured?(on)
        }

        /// The window is no longer the one typed into (⌘Tab to another app): what is held is let go
        /// on the computer too, or the ⌘ of ⌘Tab stays down there as Ctrl.
        @objc private func lostKey() {
            releaseInput()
        }

        func releaseInput() {
            pendingPointer = nil
            swallowedDown = false
            if !pressedButtons.isEmpty, index == 0 || session.secondOn {
                session.aim(index)
                for button in pressedButtons { session.input?.button(button, down: false) }
            }
            pressedButtons.removeAll()
            letGoOfKeys()
            capture(false)
        }

        private func letGoOfModifiers() {
            // A PC opens its Start menu (Win) or a window's menu (Alt) for one pressed and let go
            // with nothing between, as ⌘ of ⌘Tab would be: a Ctrl tap in between keeps it quiet.
            if !modifiersDown.isEmpty, let c = session.input, c.host.os != "macos" {
                c.key(usage: 0xE0, down: true)
                c.key(usage: 0xE0, down: false)
            }
            for code in modifiersDown {
                if let u = hidUsage(forMacKeyCode: code) { session.hardKey(u, down: false) }
            }
            modifiersDown.removeAll()
        }

        /// The reported position plus any local movements still awaiting feedback.
        /// Drawn in Metal inside `VideoRenderer` so fullscreen direct-to-display scanout stays
        /// intact and no `NSImage` is allocated per tick.
        private func placeCapturedCursor(confirm: Bool = false) {
            guard index == 0, let known = session.hostCursor, let c = known, let at = session.hostCursorAt, at.visible, let r = renderer,
                let v = r.videoSize, v.width > 0, v.height > 0
            else {
                rawMouse.resetPrediction()
                renderer?.setCapturedCursor(image: nil, hotX: 0, hotY: 0, x: 0, y: 0, visible: false)
                return
            }
            let motion = session.cursorMatchesStream(v) ? session.hostCursorMotion : nil
            let point = rawMouse.cursor(x: at.x, y: at.y, motion: motion, receivedNs: session.hostCursorReceivedNs,
                                        size: v, confirm: confirm)
            r.setCapturedCursor(image: c.image, hotX: c.hotX, hotY: c.hotY, x: point.x, y: point.y,
                                visible: true, stamp: point.stamp)
        }

        // MARK: Pointer

        private func flushPointer(displayTick: Bool = false) {
            if capturing { rawMouse.flush(displayTick: displayTick) }
            guard let p = pendingPointer else { return }
            pendingPointer = nil
            pointerSentAt = CACurrentMediaTime()
            session.aim(index)
            session.input?.pointerTo(x: p.0, y: p.1)
        }

        /// When the last pointer place went to the computer.
        private var pointerSentAt: CFTimeInterval = 0

        /// A pointer move goes at once, and no more often than once a millisecond (as the Windows
        /// viewer paces them); one that came sooner waits for the next move or the next refresh,
        /// and is sent ahead of any click or key. (Held for the refresh, a move waited up to 7 ms
        /// on a 144 Hz screen before it left.)
        private func moved(_ e: NSEvent) {
            guard session.input != nil, let r = renderer else { return }
            let p = convert(e.locationInWindow, from: nil)
            let rect = r.videoRect(in: bounds.size)
            guard rect.width > 0, rect.height > 0 else { return }
            if capturing {
                // A mouse's own counts have gone already (RawMouse).
                if rawMouse.speaking { return }
                // Points moved here, as the computer's pixels.
                let k = (r.videoSize?.width ?? rect.width) / rect.width
                if e.deltaX != 0 || e.deltaY != 0 { rawMouse.fallback(dx: Float(e.deltaX * k), dy: Float(e.deltaY * k)) }
                return
            }
            let x = min(max((p.x - rect.minX) / rect.width, 0), 1)
            let y = min(max((p.y - rect.minY) / rect.height, 0), 1)
            pendingPointer = (Float(x), Float(y))
            let now = CACurrentMediaTime()
            if now - pointerSentAt >= 0.001 { flushPointer() }
        }

        private var pressedButtons: Set<UInt8> = []

        private func button(_ e: NSEvent, _ b: UInt8, down: Bool) {
            guard let client = session.input else { return }
            if down { pressedButtons.insert(b) }
            else if pressedButtons.remove(b) == nil { return }
            moved(e)
            if capturing {
                session.aim(index)
                rawMouse.button(b, down: down, to: client, at: e.timestamp)
            } else {
                flushPointer()
                session.aim(index)
                if down, index == 0, let renderer, renderer.measuringInputs {
                    // trackedButton sends the down once, including on legacy hosts.
                    let id = client.trackedButton(b)
                    renderer.noteButton(id, at: e.timestamp)
                } else {
                    client.button(b, down: down)
                }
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
            guard let r = renderer, let v = r.videoSize else { return }
            let rect = r.videoRect(in: bounds.size)
            // View points to display pixels; a wheel click without precise deltas is a few lines.
            let k = (rect.width > 0 ? v.width / rect.width : 1) * (e.hasPreciseScrollingDeltas ? 1 : 10)
            flushPointer()
            session.aim(index)
            session.wheel(dx: Float(-e.scrollingDeltaX * k), dy: Float(-e.scrollingDeltaY * k))
        }

        // MARK: Keys

        // A menu or sheet may consume the press and return focus before release.
        // Match ordinary releases to presses the picture actually forwarded.
        private var pressedKeys: Set<UInt16> = []

        private func key(_ e: NSEvent, down: Bool) {
            guard session.input != nil, let usage = hidUsage(forMacKeyCode: e.keyCode) else { return }
            if down {
                if e.isARepeat, !pressedKeys.contains(usage) { return }
                pressedKeys.insert(usage)
            } else if pressedKeys.remove(usage) == nil { return }
            flushPointer()
            session.aim(index)
            session.hardKey(usage, down: down)
        }

        private func letGoOfKeys() {
            for usage in pressedKeys { session.hardKey(usage, down: false) }
            pressedKeys.removeAll()
            letGoOfModifiers()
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
            guard session.input != nil, let usage = hidUsage(forMacKeyCode: e.keyCode) else { return }
            flushPointer()
            session.aim(index)
            if e.keyCode == 57 {  // caps lock reports a change of state, not a press
                session.input?.key(usage: usage, down: true)
                session.input?.key(usage: usage, down: false)
                return
            }
            let masks: [UInt16: UInt] = [
                59: 0x1, 56: 0x2, 60: 0x4, 55: 0x8, 54: 0x10, 58: 0x20, 61: 0x40, 62: 0x2000,
            ]
            guard let mask = masks[e.keyCode] else { return }
            let down = e.modifierFlags.rawValue & mask != 0
            if down == modifiersDown.contains(e.keyCode) { return }
            if down { modifiersDown.insert(e.keyCode) } else { modifiersDown.remove(e.keyCode) }
            session.hardKey(usage, down: down)
            // Control and Option together, and nothing else: the captured pointer is let go.
            let held = e.modifierFlags.intersection([.control, .option, .command, .shift])
            if capturing, down, held == [.control, .option] { capture(false) }
        }

        override func becomeFirstResponder() -> Bool {
            let accepted = super.becomeFirstResponder()
            if accepted { keyboardFocusChanged?(true) }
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
        private var pointerAt: CGPoint?
        private var lastLocalMove: CFTimeInterval = 0

        private func updateCursorShape() {
            guard let known = session.hostCursor, let c = known, let r = session.renderer, let v = r.videoSize,
                v.width > 0
            else {
                cursorView.image = nil
                cursorView.isHidden = true
                return
            }
            let k = r.videoRect(in: bounds.size).width / v.width
            cursorView.image = UIImage(cgImage: c.image)
            cursorView.bounds = CGRect(x: 0, y: 0, width: CGFloat(c.image.width) * k, height: CGFloat(c.image.height) * k)
            cursorHot = CGPoint(x: CGFloat(c.hotX) * k, y: CGFloat(c.hotY) * k)
            placeCursor()
        }

        private func placeCursor() {
            guard let p = pointerAt, cursorView.image != nil else {
                cursorView.isHidden = true
                return
            }
            let size = cursorView.bounds.size
            cursorView.center = CGPoint(x: p.x - cursorHot.x + size.width / 2, y: p.y - cursorHot.y + size.height / 2)
            cursorView.isHidden = false
        }

        private func localPointer(at p: CGPoint?) {
            pointerAt = p
            lastLocalMove = CACurrentMediaTime()
            placeCursor()
        }

        /// The host's own report of where its cursor is. It echoes our moves a pipeline's delay
        /// later, so it only counts when the local pointer has been still (the host moved it).
        private func hostMovedCursor(x: Float, y: Float, visible: Bool) {
            guard CACurrentMediaTime() - lastLocalMove > 0.3, let r = session.renderer else { return }
            if !visible {
                pointerAt = nil
            } else {
                let rect = r.videoRect(in: bounds.size)
                pointerAt = CGPoint(x: rect.minX + CGFloat(x) * rect.width, y: rect.minY + CGFloat(y) * rect.height)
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
            let l = CADisplayLink(target: self, selector: #selector(tick))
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
            r.drawableSize = CGSize(width: bounds.width * scale, height: bounds.height * scale)
            CATransaction.commit()
            r.setNeedsRedraw()
            updateCursorShape()
        }

        private var cursorVideoSize: CGSize?

        @objc private func tick() {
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
            guard g.state == .began || g.state == .changed, let r = session.renderer, let v = r.videoSize else { return }
            let rect = r.videoRect(in: bounds.size)
            let k = rect.width > 0 ? v.width / rect.width : 1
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
            let rect = r.videoRect(in: bounds.size)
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
                    let k = (r.videoSize?.width ?? rect.width) / rect.width
                    session.wheel(dx: Float(-d.x * k), dy: Float(-d.y * k))
                } else {
                    let speed = InputSettings.pointerFactor
                    var p = pointerAt ?? CGPoint(x: rect.midX, y: rect.midY)
                    p.x = min(max(p.x + d.x * speed, rect.minX), rect.maxX)
                    p.y = min(max(p.y + d.y * speed, rect.minY), rect.maxY)
                    localPointer(at: p)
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
                    if let p = pointerAt, let f = fraction(p) { c.pointerTo(x: f.0, y: f.1) }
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
