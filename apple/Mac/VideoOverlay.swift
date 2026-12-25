// AppKit bridge between GPUI's transparent NSView and ViewerView's Metal video & input surface.
//
// During a streaming session:
// - `VideoHostView` (containing `ViewerView` + Finder file drop support) sits directly `.below`
//   `gpuiView` inside `window.contentView`.
// - `gpuiView` renders the floating GPUI session pill, menus, figures strip, and notices on top.
// - A surgical runtime hook on `GPUIView`'s `hitTest:` and `resetCursorRects` passes all pointer,
//   scroll, gesture, drag-and-drop, and cursor events outside the interactive GPUI pill/menus
//   straight through to `ViewerView` underneath.
// - Outside a session (launcher, settings, dialogs), `GPUIView` behaves 100% normally.
import AppKit
import ObjectiveC.runtime
import RemotemanCore

private struct OverlayQuery {
    var session = false
    var capturesAll = true
    var visibleUi = true
    var pill = NSRect.zero

    static func current() -> OverlayQuery {
        var session = false
        var capturesAll = true
        var x = 0.0, y = 0.0, w = 0.0, h = 0.0
        rm_viewer_window_overlay_state(&session, &capturesAll, &x, &y, &w, &h)
        let visibleUi = rm_viewer_window_overlay_visible()
        return OverlayQuery(
            session: session,
            capturesAll: capturesAll,
            visibleUi: visibleUi,
            pill: w > 0 && h > 0 ? NSRect(x: x, y: y, width: w, height: h) : .zero
        )
    }
}

/// Hosts `ViewerView` underneath GPUI and accepts files dropped from Finder onto the picture.
final class VideoHostView: NSView {
    let viewerView: ViewerView
    override var acceptsFirstResponder: Bool { true }
    override var mouseDownCanMoveWindow: Bool { false }
    var onFilesDropped: (([URL]) -> Bool)?
    var onSizeChanged: ((CGSize) -> Void)?

    @objc(_opaqueRectForWindowMoveWhenInTitlebar)
    func _opaqueRectForWindowMoveWhenInTitlebar() -> NSRect {
        bounds
    }

    init(session: ViewerSession) {
        self.viewerView = ViewerView(session: session, index: 0)
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = NSColor.black.cgColor
        layer?.isOpaque = true
        autoresizingMask = [.width, .height]
        viewerView.frame = bounds
        viewerView.autoresizingMask = [.width, .height]
        addSubview(viewerView)
        registerForDraggedTypes([.fileURL])
    }

    required init?(coder: NSCoder) { fatalError("no archived view") }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        onSizeChanged?(newSize)
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard sender.draggingPasteboard.canReadObject(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) else {
            return []
        }
        return .copy
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard let urls = sender.draggingPasteboard.readObjects(
            forClasses: [NSURL.self],
            options: [.urlReadingFileURLsOnly: true]
        ) as? [URL], !urls.isEmpty else {
            return false
        }
        return onFilesDropped?(urls) ?? false
    }
}

/// Manages the native `ViewerView` layer, window chrome, fullscreen presentation options, cursor
/// passthrough, and local event monitoring for the single GPUI viewer window.
final class VideoOverlay {
    private(set) weak var gpuiView: NSView?
    private(set) weak var window: NSWindow?
    private(set) var videoHost: VideoHostView?
    private var refreshProbe: RefreshProbeView?
    private var statistics: MetalStats?
    private(set) var metalStatsVisible = false
    var onStatsChanged: (() -> Void)?

    private var observers: [NSObjectProtocol] = []
    private var eventMonitor: Any?
    private var syncTimer: Timer?
    private var sessionActive = false
    private var bareChrome = false
    private var lastOverlayCapturesAll = true
    private var lastHoverNear = false
    private var opaqueForDirectScanout = false
    private var savedHasShadow: Bool?
    private var savedContentLayerOpaque: Bool?

    private func setDirectScanoutWindow(_ on: Bool) {
        guard on != opaqueForDirectScanout else { return }
        opaqueForDirectScanout = on
        refreshProbe?.isHidden = on
        if let window {
            window.isOpaque = on
            window.backgroundColor = on ? .black : NSColor(srgbRed: 0, green: 0, blue: 0, alpha: 0.0001)
            if on {
                if savedHasShadow == nil { savedHasShadow = window.hasShadow }
                window.hasShadow = false
            } else if let prev = savedHasShadow {
                window.hasShadow = prev
                savedHasShadow = nil
            }
        }
        if let contentLayer = gpuiView?.superview?.layer {
            if on {
                if savedContentLayerOpaque == nil { savedContentLayerOpaque = contentLayer.isOpaque }
                contentLayer.isOpaque = true
            } else if let prev = savedContentLayerOpaque {
                contentLayer.isOpaque = prev
                savedContentLayerOpaque = nil
            }
        }
    }

    var capturesAll: Bool { OverlayQuery.current().capturesAll }
    var isGpuiHidden: Bool { gpuiView?.isHidden == true }

    var onSizeChanged: ((CGSize) -> Void)?
    var onSync: (() -> Void)?
    var onWillExitFullScreen: (() -> Void)?
    var onFullScreenChanged: ((Bool) -> Void)?
    var onToggleFigures: (() -> Void)?
    var onToggleFullScreen: (() -> Void)?
    var onFilesDropped: (([URL]) -> Bool)?
    var isAutomated: () -> Bool = { false }
    var isHoverMode: () -> Bool = { false }

    private static var hookInstalled = false
    private static weak var hookedView: NSView?
    private static var originalHitTest: IMP?
    private static var originalResetCursorRects: IMP?

    private static let noMenuBar: NSApplication.PresentationOptions = [.fullScreen, .hideDock, .hideMenuBar]
    private static let fullScreenAsUsual: NSApplication.PresentationOptions = [.fullScreen, .autoHideDock, .autoHideMenuBar]

    func attach(to gpuiView: NSView, session: ViewerSession) {
        self.gpuiView = gpuiView
        self.window = gpuiView.window
        Self.installHookIfNeeded(on: gpuiView)

        guard let parent = gpuiView.superview, let window = gpuiView.window else { return }

        // Invisible 1x1 RefreshProbeView measures the screen's actual display-link rate.
        let probe = RefreshProbeView(meter: session.refreshMeter)
        probe.frame = NSRect(x: 0, y: 0, width: 1, height: 1)
        probe.isHidden = false
        probe.alphaValue = 0
        parent.addSubview(probe, positioned: .below, relativeTo: gpuiView)
        self.refreshProbe = probe

        // VideoHostView holds ViewerView directly underneath GPUIView.
        let host = VideoHostView(session: session)
        host.frame = gpuiView.frame
        host.isHidden = true
        host.onSizeChanged = { [weak self] size in self?.onSizeChanged?(size) }
        host.onFilesDropped = { [weak self] urls in self?.onFilesDropped?(urls) ?? false }
        parent.addSubview(host, positioned: .below, relativeTo: gpuiView)
        self.videoHost = host
        host.viewerView.setDisplayLinkPaused(true)
        if !sessionActive {
            window.makeFirstResponder(gpuiView)
        }
        if !isAutomated(), let renderer = session.renderer {
            MainActor.assumeIsolated {
                statistics = MetalStats(session: session, renderer: renderer, view: host.viewerView) { [weak self] visible in
                    self?.metalStatsVisible = visible
                    DispatchQueue.main.async { [weak self] in self?.onStatsChanged?() }
                }
            }
        }

        watchWindow(window)
        installEventMonitor()
    }

    var pictureSize: CGSize {
        if let host = videoHost, host.bounds.width > 0, host.bounds.height > 0 {
            return host.bounds.size
        }
        return gpuiView?.bounds.size ?? CGSize(width: 1180, height: 760)
    }

    var isFullScreen: Bool {
        window?.styleMask.contains(.fullScreen) == true
    }

    func setSessionVisible(_ visible: Bool, bare: Bool) {
        let changed = (visible != sessionActive) || (bare != bareChrome)
        sessionActive = visible
        bareChrome = bare

        if let host = videoHost {
            if host.isHidden == visible {
                host.isHidden = !visible
            }
            host.viewerView.setDisplayLinkPaused(!visible)
            if visible, let gpuiView {
                host.frame = gpuiView.frame
            }
        }

        MainActor.assumeIsolated { statistics?.setActive(visible) }
        if changed {
            applyChrome()
            if visible {
                startSyncTimer()
                syncOverlayFocus()
                if let viewerView = videoHost?.viewerView, window?.firstResponder !== viewerView {
                    window?.makeFirstResponder(viewerView)
                }
            } else {
                stopSyncTimer()
                lastOverlayCapturesAll = true
                setDirectScanoutWindow(false)
                gpuiView?.isHidden = false
                videoHost?.viewerView.releaseInput()
                lastHoverNear = false
                rm_viewer_window_set_hover(false)
                if let gpuiView {
                    window?.makeFirstResponder(gpuiView)
                }
            }
            invalidateCursors()
        }
    }

    private func startSyncTimer() {
        syncTimer?.invalidate()
        syncTimer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in
            self?.syncOverlayFocus()
            self?.onSync?()
        }
    }

    private func stopSyncTimer() {
        syncTimer?.invalidate()
        syncTimer = nil
    }

    /// Keeps firstResponder, GPUI overlay visibility, and cursor rects in sync during a live session.
    /// When GPUI has no visible elements (pill hidden, no figures/menus/dialogs/notices), hiding
    /// `gpuiView` lets `ViewerView`'s opaque `CAMetalLayer` take macOS's direct-to-display scanout
    /// path instead of compositing every 4K/120 Hz frame through WindowServer.
    func syncOverlayFocus() {
        guard sessionActive, let window else {
            setDirectScanoutWindow(false)
            gpuiView?.isHidden = false
            if let window, window.isKeyWindow, let gpuiView,
               window.firstResponder === videoHost?.viewerView || window.firstResponder === videoHost {
                window.makeFirstResponder(gpuiView)
            }
            return
        }
        let q = OverlayQuery.current()
        let hideGpui = q.session && !q.capturesAll && !q.visibleUi
        if let gpuiView, gpuiView.isHidden != hideGpui {
            gpuiView.isHidden = hideGpui
        }
        setDirectScanoutWindow(hideGpui && isFullScreen)
        if q.capturesAll != lastOverlayCapturesAll {
            lastOverlayCapturesAll = q.capturesAll
            if q.capturesAll {
                MainActor.assumeIsolated { statistics?.cancelInteraction() }
                videoHost?.viewerView.releaseInput()
                if let gpuiView { window.makeFirstResponder(gpuiView) }
            } else if let viewerView = videoHost?.viewerView {
                window.makeFirstResponder(viewerView)
            }
            invalidateCursors()
        }
    }

    func invalidateCursors() {
        guard let window else { return }
        if let gpuiView { window.invalidateCursorRects(for: gpuiView) }
        if let viewerView = videoHost?.viewerView { window.invalidateCursorRects(for: viewerView) }
    }

    func applyChrome(leavingFullScreen: Bool = false) {
        if leavingFullScreen { setDirectScanoutWindow(false) }
        guard let window else { return }
        let automated = isAutomated()
        let hideButtons = bareChrome && !automated
        for kind: NSWindow.ButtonType in [.closeButton, .miniaturizeButton, .zoomButton] {
            window.standardWindowButton(kind)?.isHidden = hideButtons
        }
        guard !automated else { return }
        let inFullScreen = window.styleMask.contains(.fullScreen)
        let wantNoMenuBar = bareChrome && inFullScreen && !leavingFullScreen
        let now = NSApp.presentationOptions
        if wantNoMenuBar {
            if now != Self.noMenuBar { NSApp.presentationOptions = Self.noMenuBar }
        } else if now.contains(.hideMenuBar) {
            NSApp.presentationOptions = inFullScreen ? Self.fullScreenAsUsual : []
        }
    }

    func teardown() {
        stopSyncTimer()
        setDirectScanoutWindow(false)
        MainActor.assumeIsolated {
            statistics?.setActive(false)
            statistics = nil
        }
        applyChrome(leavingFullScreen: true)
        videoHost?.viewerView.setDisplayLinkPaused(true)
        videoHost?.viewerView.releaseInput()
        if let monitor = eventMonitor {
            NSEvent.removeMonitor(monitor)
            eventMonitor = nil
        }
        observers.forEach(NotificationCenter.default.removeObserver)
        observers = []
    }

    private func watchWindow(_ window: NSWindow) {
        observers.forEach(NotificationCenter.default.removeObserver)
        observers = []
        let center = NotificationCenter.default
        observers.append(
            center.addObserver(forName: NSWindow.didEnterFullScreenNotification, object: window, queue: .main) { [weak self] _ in
                self?.lastHoverNear = false
                rm_viewer_window_set_hover(false)
                if let gpuiView = self?.gpuiView { self?.videoHost?.frame = gpuiView.frame }
                MainActor.assumeIsolated { self?.statistics?.refreshDisplay() }
                self?.applyChrome()
                self?.onFullScreenChanged?(true)
            }
        )
        observers.append(
            center.addObserver(forName: NSWindow.didExitFullScreenNotification, object: window, queue: .main) { [weak self] _ in
                self?.lastHoverNear = false
                rm_viewer_window_set_hover(false)
                if let gpuiView = self?.gpuiView { self?.videoHost?.frame = gpuiView.frame }
                MainActor.assumeIsolated { self?.statistics?.refreshDisplay() }
                self?.applyChrome()
                self?.onFullScreenChanged?(false)
            }
        )
        observers.append(
            center.addObserver(forName: NSWindow.willExitFullScreenNotification, object: window, queue: .main) { [weak self] _ in
                self?.onWillExitFullScreen?()
                self?.applyChrome(leavingFullScreen: true)
            }
        )
        observers.append(
            center.addObserver(forName: NSWindow.willCloseNotification, object: window, queue: .main) { [weak self] _ in
                self?.applyChrome(leavingFullScreen: true)
            }
        )
        observers.append(
            center.addObserver(forName: NSWindow.didResizeNotification, object: window, queue: .main) { [weak self] _ in
                guard let self, let gpuiView = self.gpuiView else { return }
                self.videoHost?.frame = gpuiView.frame
                self.onSizeChanged?(self.pictureSize)
            }
        )
        observers.append(
            center.addObserver(forName: NSWindow.didBecomeKeyNotification, object: window, queue: .main) { [weak self] _ in
                guard let self else { return }
                if !self.sessionActive {
                    if let gpuiView = self.gpuiView,
                       window.firstResponder === self.videoHost?.viewerView || window.firstResponder === self.videoHost {
                        window.makeFirstResponder(gpuiView)
                    }
                    return
                }
                let q = OverlayQuery.current()
                if !q.capturesAll, let viewerView = self.videoHost?.viewerView {
                    window.makeFirstResponder(viewerView)
                } else if q.capturesAll, let gpuiView = self.gpuiView {
                    window.makeFirstResponder(gpuiView)
                }
            }
        )
    }

    private func installEventMonitor() {
        let events: NSEvent.EventTypeMask = [
            .mouseMoved, .leftMouseDown, .leftMouseDragged, .leftMouseUp,
            .rightMouseDown, .rightMouseDragged, .rightMouseUp,
            .otherMouseDown, .otherMouseDragged, .otherMouseUp,
            .scrollWheel, .magnify, .keyDown, .keyUp,
        ]
        eventMonitor = NSEvent.addLocalMonitorForEvents(matching: events) { [weak self] e in
            guard let self else { return e }
            return self.intercept(e)
        }
    }

    private func intercept(_ e: NSEvent) -> NSEvent? {
        guard !isAutomated(), sessionActive, let window, e.window === window else { return e }
        let overlay = OverlayQuery.current()

        if let statistics, let view = videoHost?.viewerView {
            let consumed = MainActor.assumeIsolated {
                let point = view.convert(e.locationInWindow, from: nil)
                let pill = !overlay.pill.isEmpty && overlay.pill.insetBy(dx: -4, dy: -4).contains(point)
                let allow = overlay.session && !overlay.capturesAll && (view.capturing || !pill || e.type == .keyDown)
                return statistics.route(e, captured: view.capturing, allowStart: allow)
            }
            if consumed { return nil }
        }

        // AppKit never hands a view the keyUp of a key pressed with ⌘ held: forward it so keys
        // like right ⌘Q (AltGr) or Alt+F4 don't stay stuck on the remote computer.
        if e.type == .keyUp {
            if !overlay.capturesAll, e.modifierFlags.contains(.command), let r = window.firstResponder as? ViewerView {
                r.keyUp(with: e)
                return nil
            }
            return e
        }

        if e.type == .keyDown {
            let mods = e.modifierFlags.intersection([.command, .option, .control, .shift])
            if mods == [.command, .option], e.keyCode == 34 { // ⌥⌘I
                onToggleFigures?()
                return nil
            }
            if mods == [.command, .control], e.keyCode == 3 { // ⌃⌘F
                onToggleFullScreen?()
                return nil
            }
            return e
        }

        guard e.type == .mouseMoved || e.type == .leftMouseDragged else { return e }

        // Top-edge hover reveal for the floating pill (when hidden in hover mode or fullscreen).
        if bareChrome, isHoverMode() || isFullScreen, videoHost?.viewerView.capturing != true, let content = window.contentView {
            let insideX = e.locationInWindow.x >= 0 && e.locationInWindow.x <= content.bounds.width
            let fromTop = content.bounds.height - e.locationInWindow.y
            let want: Bool
            if !lastHoverNear {
                want = insideX && fromTop <= 4 && fromTop >= 0
            } else {
                want = insideX && fromTop >= 0 && fromTop <= (isFullScreen ? 92 : 84)
            }
            if want != lastHoverNear {
                lastHoverNear = want
                if want {
                    setDirectScanoutWindow(false)
                    gpuiView?.isHidden = false
                }
                rm_viewer_window_set_hover(want)
                invalidateCursors()
            }
        }
        return e
    }

    // MARK: Surgical GPUIView hitTest: and resetCursorRects passthrough

    private static func installHookIfNeeded(on view: NSView) {
        hookedView = view
        guard !hookInstalled else { return }
        hookInstalled = true

        guard let cls: AnyClass = object_getClass(view) else { return }

        // 1. hitTest:
        let hitSel = #selector(NSView.hitTest(_:))
        if let hitMethod = class_getInstanceMethod(cls, hitSel) {
            let origImp = method_getImplementation(hitMethod)
            originalHitTest = origImp
            let hitBlock: @convention(block) (NSView, NSPoint) -> NSView? = { this, point in
                typealias HitFn = @convention(c) (AnyObject, Selector, NSPoint) -> NSView?
                let orig = unsafeBitCast(origImp, to: HitFn.self)
                guard this === Self.hookedView else { return orig(this, hitSel, point) }

                let q = OverlayQuery.current()
                guard q.session, !q.capturesAll else {
                    return orig(this, hitSel, point)
                }
                guard q.pill.width > 0, q.pill.height > 0 else {
                    return nil
                }
                // `point` is in `this.superview` coordinates. Convert to `this` bounds, then
                // convert from AppKit bottom-left origin to GPUI top-left origin.
                let local = this.convert(point, from: this.superview)
                let topLeft = NSPoint(x: local.x, y: this.bounds.height - local.y)
                if q.pill.insetBy(dx: -4, dy: -4).contains(topLeft) {
                    return orig(this, hitSel, point)
                }
                return nil
            }
            let newImp = imp_implementationWithBlock(hitBlock)
            if !class_addMethod(cls, hitSel, newImp, method_getTypeEncoding(hitMethod)) {
                method_setImplementation(hitMethod, newImp)
            }
        }

        // 2. resetCursorRects
        let curSel = #selector(NSView.resetCursorRects)
        if let curMethod = class_getInstanceMethod(cls, curSel) {
            let origImp = method_getImplementation(curMethod)
            originalResetCursorRects = origImp
            let curBlock: @convention(block) (NSView) -> Void = { this in
                typealias CurFn = @convention(c) (AnyObject, Selector) -> Void
                let orig = unsafeBitCast(origImp, to: CurFn.self)
                guard this === Self.hookedView else {
                    orig(this, curSel)
                    return
                }

                let q = OverlayQuery.current()
                guard q.session, !q.capturesAll else {
                    orig(this, curSel)
                    return
                }
                // During a live streaming session, GPUI only claims the cursor over the pill;
                // ViewerView underneath owns the remote/hidden cursor everywhere else.
                if q.pill.width > 0, q.pill.height > 0 {
                    let appKitRect = NSRect(
                        x: q.pill.origin.x,
                        y: this.bounds.height - q.pill.origin.y - q.pill.height,
                        width: q.pill.width,
                        height: q.pill.height
                    )
                    this.addCursorRect(appKitRect, cursor: .arrow)
                }
            }
            let newImp = imp_implementationWithBlock(curBlock)
            if !class_addMethod(cls, curSel, newImp, method_getTypeEncoding(curMethod)) {
                method_setImplementation(curMethod, newImp)
            }
        }
    }
}
