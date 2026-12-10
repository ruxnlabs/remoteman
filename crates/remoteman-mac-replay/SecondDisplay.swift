import AppKit
import Combine

/// The additional window shares the primary connection. Only display 1 is returned on close.
final class SecondDisplay: NSObject, NSWindowDelegate {
    let window: NSWindow
    private let session: ViewerSession
    let picture: ViewerView
    private let didClose: () -> Void
    private var resize: DispatchWorkItem?
    private var subscription: AnyCancellable?
    private var changingFullScreen = false
    private var finished = false

    init?(session: ViewerSession, primary: NSWindow, name: String, didClose: @escaping () -> Void) {
        guard case .streaming = session.state, session.has("displays"), let renderer = session.renderer2 else { return nil }
        self.session = session
        self.didClose = didClose
        let screen = NSScreen.screens.first { $0 != primary.screen } ?? primary.screen
        let area = screen?.visibleFrame ?? primary.frame
        let size = NSSize(width: min(1280, (area.width * 0.8).rounded()), height: min(800, (area.height * 0.8).rounded()))
        let rect = NSRect(x: area.midX - size.width / 2, y: area.midY - size.height / 2, width: size.width, height: size.height)
        window = NSWindow(contentRect: rect, styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
        renderer.layer.maximumDrawableCount = 2
        picture = ViewerView(session: session, index: 1)
        super.init()
        window.isReleasedWhenClosed = false
        window.isRestorable = false
        window.tabbingMode = .disallowed
        window.collectionBehavior = [.fullScreenPrimary]
        updateTitle(name: name)
        window.backgroundColor = .black
        window.contentMinSize = NSSize(width: 320, height: 180)
        window.contentView = picture
        window.delegate = self
    }

    func updateTitle(name: String) {
        window.title = viewerText("\(name) · Second display", "\(name) · Zweiter Bildschirm")
    }

    func show() {
        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(picture)
        requestSize(opening: true)
        subscription = session.$secondOn.removeDuplicates().sink { [weak self] on in
            // @Published announces before assigning. A late callback must not close a reopened display.
            guard !on else { return }
            DispatchQueue.main.async { [weak self] in
                guard let self, !self.finished, !self.session.secondOn else { return }
                self.close()
            }
        }
    }

    func requestSize(opening: Bool = false) {
        guard !finished, opening || session.secondOn, !changingFullScreen, !window.inLiveResize, !window.isMiniaturized,
              case .streaming = session.state, session.has("displays"), !picture.bounds.isEmpty else { return }
        let screen = window.screen
        var display = DeviceDisplay.current(for: picture.bounds.size, on: screen, displayScale: DeviceDisplay.panelScale(of: screen), measured: nil)
        display.width = max(640, display.width)
        display.height = max(360, display.height)
        display.refresh = min(ViewerPrefs.fullRefresh ? 240 : 60, display.refresh)
        if let cap = session.activeProfile.refreshCap { display.refresh = min(display.refresh, cap) }
        if display != session.secondDisplay { session.setSecondDisplay(display) }
    }

    private func sizeChanged() {
        resize?.cancel()
        guard !finished, !changingFullScreen, !window.inLiveResize else { return }
        let work = DispatchWorkItem { [weak self] in self?.requestSize() }
        resize = work
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(250), execute: work)
    }

    func windowDidResize(_ notification: Notification) { sizeChanged() }
    func windowDidEndLiveResize(_ notification: Notification) { sizeChanged() }
    func windowDidChangeScreen(_ notification: Notification) { sizeChanged() }
    func windowDidChangeBackingProperties(_ notification: Notification) { sizeChanged() }
    func windowDidDeminiaturize(_ notification: Notification) { sizeChanged() }
    func windowWillEnterFullScreen(_ notification: Notification) { changingFullScreen = true }
    func windowWillExitFullScreen(_ notification: Notification) { changingFullScreen = true }
    func windowDidEnterFullScreen(_ notification: Notification) { fullScreenSettled() }
    func windowDidExitFullScreen(_ notification: Notification) { fullScreenSettled() }
    func windowDidFailToEnterFullScreen(_ window: NSWindow) { fullScreenSettled() }
    func windowDidFailToExitFullScreen(_ window: NSWindow) { fullScreenSettled() }

    private func fullScreenSettled() {
        changingFullScreen = false
        sizeChanged()
    }

    func close() {
        guard !finished else { return }
        finish()
        window.close()
    }

    func windowWillClose(_ notification: Notification) { finish() }

    private func finish() {
        guard !finished else { return }
        finished = true
        resize?.cancel()
        subscription = nil
        window.delegate = nil
        window.makeFirstResponder(nil)
        window.contentView = nil
        if session.secondOn { session.setSecondDisplay(nil) }
        didClose()
    }
}
