// The macOS viewer's state machine and bridge between the shared GPUI interface
// (crates/remoteman-viewer-app, crates/remoteman-viewer-mac) and the native Apple engine
// (ViewerSession, VideoOverlay, ComputerStore, Nearby, Updater, Unlocker, SystemKeys).
import AppKit
import Combine
import Foundation
import RemotemanCore

/// Formats a key fingerprint in groups of four hex digits (first 16 digits).
private func formattedFingerprint(_ raw: String) -> String {
    guard !raw.isEmpty else { return "Shown after the first connection" }
    let hex = raw.uppercased().filter { $0.isHexDigit }
    guard hex.count >= 16, hex.count == raw.filter({ !$0.isWhitespace && $0 != ":" }).count else { return raw }
    let groups = stride(from: 0, to: 16, by: 4).map { i -> String in
        let s = hex.index(hex.startIndex, offsetBy: i)
        return String(hex[s..<hex.index(s, offsetBy: 4)])
    }
    return groups.joined(separator: " ")
}

/// Normalizes a user-typed host address (trimming whitespace, adding `:7791` when no port, IPv6-safe).
private func normalizeAddress(_ raw: String) -> String {
    ViewerSession.key(for: raw)
}

private func shortAddress(_ address: String) -> String {
    let trimmed = address.hasSuffix(":7791") ? String(address.dropLast(5)) : address
    if trimmed.hasPrefix("["), trimmed.hasSuffix("]"), !trimmed.dropFirst().dropLast().contains("]") {
        return String(trimmed.dropFirst().dropLast())
    }
    return trimmed
}

private func defaultNameForAddress(_ address: String) -> String {
    let host: String
    if address.hasPrefix("["), let close = address.firstIndex(of: "]") {
        host = String(address[address.index(after: address.startIndex)..<close])
    } else if address.filter({ $0 == ":" }).count == 1, let colon = address.lastIndex(of: ":") {
        host = String(address[..<colon])
    } else {
        host = address
    }
    return host.hasSuffix(".local") ? String(host.dropLast(6)) : host
}

/// Tells the controller when the second display's window changes size, screen, or closes.
final class SecondWindowWatcher: NSObject, NSWindowDelegate {
    var changed: (() -> Void)?
    var closed: (() -> Void)?
    func windowDidEndLiveResize(_ n: Notification) { changed?() }
    func windowDidChangeBackingProperties(_ n: Notification) { changed?() }
    func windowDidEnterFullScreen(_ n: Notification) { changed?() }
    func windowDidExitFullScreen(_ n: Notification) { changed?() }
    func windowWillClose(_ n: Notification) { closed?() }
}

extension ViewerSession: GamingSession {}

final class ViewerController {
    // MARK: Settings keys (matching existing Mac viewer UserDefaults keys)

    private enum Keys {
        static let windowControls = "windowControls" // "titleBar" (always pill) | "slideIn" (hover)
        static let windowControlsPinned = "windowControls.pinned"
        static let startFullscreen = "session.startFullscreen"
        static let showFigures = "showFiguresAtStart"
        static let lookTheme = "look.theme"
        static let lookBackdrop = "look.backdrop"
        static let lookAccent = "look.accent"
        static let soundForHostPrefix = "sound."
        static let clipboardForHostPrefix = "clipboard."
    }

    private enum ScreenKind {
        case computers
        case settings
        case computer(String) // address
        case session
        case problem(address: String, name: String, kind: String, said: String)
    }

    private enum DialogKind {
        case pair(address: String, waiting: String, problem: String)
        case paired(name: String, address: String, key: String)
        case forget(name: String, address: String)
        case address(oldAddress: String, name: String, problem: String)
        case about
    }

    let store = ComputerStore()
    let session = ViewerSession()
    let updater = Updater()
    let unlocker = Unlocker()
    let systemKeys = SystemKeys()
    let overlay = VideoOverlay()

    private var automated: Bool
    private var screen: ScreenKind = .computers
    private var dialog: DialogKind?
    private var toast: String?
    private var toastTimer: Timer?
    private var effects: [[String: Any]] = []

    /// Active connection / session tracking.
    private var activeId: SavedComputer.ID?
    private var hasPicture = false
    private var started: Date?
    private var pairedNow = false
    private var reconnecting = false
    private var savedFrame: NSRect?
    private var requested: ViewerSession.Display?
    private var pictureTimer: Timer?
    private var noticeTimer: Timer?
    private var transferClearTimer: Timer?
    private var activeFileCancellations: [FileSendCancellation] = []
    private var authenticating = false
    private var pendingWakeTimer: Timer?
    private var pendingWakeAddress: String?
    private var pendingWakeMessage: String?
    private var fullScreen = false
    private var resizeCount = 0
    private var leavingFullScreen = false
    private var fittingWindow = false
    private var windowFit: WindowFit?
    private var gaming = GamingMode()
    private var gamingActivity: NSObjectProtocol?
    private var shortcutsNote = ""
    private var inputMonitoringNote = ""
    private var askedAccessForPC = false
    private var automationStarted = false

    /// Second display window.
    private var secondWindow: NSWindow?
    private var secondWatcher: SecondWindowWatcher?
    private var secondSink: AnyCancellable?
    private var secondShown = false

    private var sinks: Set<AnyCancellable> = []
    private var appObservers: [NSObjectProtocol] = []

    init(automated: Bool) {
        self.automated = automated
        if automated {
            screen = .session
        }
        let defaults = UserDefaults.standard
        defaults.register(defaults: [
            Keys.windowControls: "titleBar",
            Keys.lookTheme: "system",
            Keys.lookBackdrop: "frosted-glass",
            Keys.lookAccent: "blue",
        ])
        if defaults.string(forKey: Keys.lookBackdrop) == "frosted" {
            defaults.set("frosted-glass", forKey: Keys.lookBackdrop)
        }
    }

    deinit {
        endGamingActivity()
    }

    // MARK: Lifecycle

    func launched() {
        session.windowScreen = { [weak self] in self?.overlay.window?.screen }
        setupBindings()
        if let err = store.storageError {
            showToast(err)
        }
        updater.automated = Launch.automated
        updater.idle = { [weak self] in self?.activeId == nil && self?.automated == false }
        updater.askedInstall = { [weak self] in self?.installUpdate() }
        updater.start(automatic: !automated)

        if Nearby.wanted, !automated {
            Nearby.shared.look()
        }

        if !automated {
            systemKeys.refresh()
        }

        overlay.isAutomated = { [weak self] in self?.automated == true }
        overlay.isHoverMode = { [weak self] in self?.effectiveHoverBar() == true }
        overlay.onSizeChanged = { [weak self] _ in self?.windowResized() }
        overlay.onSync = { [weak self] in self?.updatePictureSettings() }
        overlay.onWillExitFullScreen = { [weak self] in
            self?.leavingFullScreen = true
            self?.resizeCount += 1
        }
        overlay.onFullScreenChanged = { [weak self] on in self?.fullScreenChanged(on) }
        overlay.onToggleFigures = { [weak self] in
            self?.session.showStats.toggle()
            self?.notifyChanged()
        }
        overlay.onToggleFullScreen = { [weak self] in
            self?.toggleFullScreen()
        }
        overlay.onStatsChanged = { [weak self] in self?.notifyChanged() }
        overlay.onFilesDropped = { [weak self] urls in
            self?.sendFiles(urls) ?? false
        }
    }

    func windowShown(gpuiView: NSView) {
        overlay.attach(to: gpuiView, session: session)
        fullScreen = overlay.isFullScreen
        if automated {
            overlay.setSessionVisible(true, bare: false)
        }
        notifyChanged()

        if !automationStarted {
            automationStarted = true
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [weak self] in
                guard let self else { return }
                if CommandLine.arguments.contains("--follow-test") {
                    self.followTest()
                    return
                }
                if self.automated {
                    let size = self.overlay.pictureSize
                    let screen = self.overlay.window?.screen
                    Automation.run(
                        session: self.session,
                        display: DeviceDisplay.current(
                            for: size,
                            on: screen,
                            displayScale: DeviceDisplay.panelScale(of: screen),
                            measured: self.session.refreshMeter.rate
                        )
                    )
                }
            }
        }
    }

    func windowClosing() -> Int32 {
        shutdown()
        return 0
    }

    func shutdown() {
        endGamingActivity()
        session.isGamingMode = false
        pendingWakeTimer?.invalidate()
        pictureTimer?.invalidate()
        noticeTimer?.invalidate()
        transferClearTimer?.invalidate()
        toastTimer?.invalidate()
        systemKeys.stop()
        closeSecondDisplay()
        if activeId != nil {
            keepThumbnail()
        }
        session.disconnect()
        overlay.teardown()
        appObservers.forEach(NotificationCenter.default.removeObserver)
        appObservers = []
    }

    private func notifyChanged() {
        rm_viewer_window_changed()
    }

    private func endGamingActivity() {
        if let token = gamingActivity {
            ProcessInfo.processInfo.endActivity(token)
            gamingActivity = nil
        }
    }

    private func syncGamingModeState() {
        let active = hasPicture && session.isActive && gaming.isActive
        session.isGamingMode = active
        if active {
            if gamingActivity == nil {
                gamingActivity = ProcessInfo.processInfo.beginActivity(
                    options: [.userInitiated, .latencyCritical, .idleDisplaySleepDisabled],
                    reason: "RemoteMan Gaming Mode"
                )
            }
        } else {
            endGamingActivity()
        }
    }

    private func updatePictureSettings() {
        guard self.hasPicture, case .streaming = self.session.state else { return }
        if self.gaming.state != .off || self.gaming.pendingRestore {
            let previous = self.gaming.state
            if let problem = self.gaming.update(self.session, now: ProcessInfo.processInfo.systemUptime) {
                self.session.notice = problem
            }
            if previous != self.gaming.state {
                self.syncGamingModeState()
                self.notifyChanged()
            }
        }
        // The first frame at the fullscreen resolution can arrive after the animation.
        if !self.gaming.isActive, let fit = self.windowFit, let video = self.session.renderer?.videoSize, video != fit.video,
           self.overlay.pictureSize == fit.picture, self.overlay.window?.inLiveResize == false {
            self.fitWindowToPicture(video)
        }
    }

    private func setupBindings() {
        store.objectWillChange.sink { [weak self] _ in
            DispatchQueue.main.async { self?.notifyChanged() }
        }.store(in: &sinks)

        session.$state.sink { [weak self] state in
            DispatchQueue.main.async { self?.stateChanged(state) }
        }.store(in: &sinks)

        // UI-relevant session properties always refresh GPUI; stats ticks skip work while GPUI is hidden.
        let uiSessionChanges: [AnyPublisher<Void, Never>] = [
            session.$stage.map { _ in () }.eraseToAnyPublisher(),
            session.$pairingCode.map { _ in () }.eraseToAnyPublisher(),
            session.$loggingIn.map { _ in () }.eraseToAnyPublisher(),
            session.$secondFactor.map { _ in () }.eraseToAnyPublisher(),
            session.$showStats.map { _ in () }.eraseToAnyPublisher(),
            session.$report.map { _ in () }.eraseToAnyPublisher(),
            session.$secondOn.map { _ in () }.eraseToAnyPublisher(),
            session.$features.map { _ in () }.eraseToAnyPublisher(),
            session.$soundOn.map { _ in () }.eraseToAnyPublisher(),
            session.$playbackVolume.map { _ in () }.eraseToAnyPublisher(),
            session.$hostOutput.map { _ in () }.eraseToAnyPublisher(),
            session.$micOn.map { _ in () }.eraseToAnyPublisher(),
            session.$clipboardOn.map { _ in () }.eraseToAnyPublisher(),
            session.$cameraOn.map { _ in () }.eraseToAnyPublisher(),
            session.$streamHDR.map { _ in () }.eraseToAnyPublisher(),
            session.$bitrateLimit.map { _ in () }.eraseToAnyPublisher(),
            session.$hostBitrate.map { _ in () }.eraseToAnyPublisher(),
        ]
        Publishers.MergeMany(uiSessionChanges).sink { [weak self] _ in
            DispatchQueue.main.async { self?.notifyChanged() }
        }.store(in: &sinks)

        session.$stats.sink { [weak self] _ in
            DispatchQueue.main.async {
                guard let self, !self.overlay.isGpuiHidden else { return }
                self.notifyChanged()
            }
        }.store(in: &sinks)

        session.$hostBitrate.dropFirst().sink { [weak self] _ in
            self?.gaming.bitrateReported()
        }.store(in: &sinks)

        session.$notice.sink { [weak self] notice in
            DispatchQueue.main.async {
                self?.noticeTimer?.invalidate()
                if notice != nil {
                    self?.noticeTimer = Timer.scheduledTimer(withTimeInterval: 6.0, repeats: false) { [weak self] _ in
                        self?.session.notice = nil
                        self?.notifyChanged()
                    }
                }
                self?.notifyChanged()
            }
        }.store(in: &sinks)

        session.$transfers.sink { [weak self] transfers in
            DispatchQueue.main.async {
                self?.transferClearTimer?.invalidate()
                if let last = transfers.last, last.state != .moving {
                    self?.transferClearTimer = Timer.scheduledTimer(withTimeInterval: 5.0, repeats: false) { [weak self] _ in
                        self?.session.clearFinishedTransfers()
                        self?.notifyChanged()
                    }
                }
                self?.notifyChanged()
            }
        }.store(in: &sinks)

        session.letIn = { [weak self] in self?.unlocker.connected() }

        unlocker.$asking.sink { [weak self] _ in
            DispatchQueue.main.async { self?.notifyChanged() }
        }.store(in: &sinks)

        unlocker.$checkingKept.sink { [weak self] _ in
            DispatchQueue.main.async { self?.notifyChanged() }
        }.store(in: &sinks)

        updater.objectWillChange.sink { [weak self] _ in
            DispatchQueue.main.async { self?.notifyChanged() }
        }.store(in: &sinks)

        Nearby.shared.$found.sink { [weak self] found in
            DispatchQueue.main.async {
                self?.noteNearby(found)
                self?.notifyChanged()
            }
        }.store(in: &sinks)

        Nearby.shared.objectWillChange.sink { [weak self] _ in
            DispatchQueue.main.async { self?.notifyChanged() }
        }.store(in: &sinks)

        systemKeys.active = { [weak self] in
            guard let self, let w = self.overlay.window else { return false }
            return self.activeId != nil && self.hasPicture && self.fullScreen && w.isKeyWindow && NSApp.isActive && !self.overlay.capturesAll
        }
        systemKeys.send = { [weak self] usage, down in self?.session.hardKey(usage, down: down) }
        systemKeys.everyKey = { [weak self] in
            guard let self, let c = self.session.input else { return false }
            return c.host.os != "macos" && self.session.pcKeyboard
        }

        for name in [NSApplication.didBecomeActiveNotification, NSApplication.didResignActiveNotification] {
            appObservers.append(
                NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                    guard let self, !self.automated else { return }
                    self.systemKeys.refresh()
                    if RawHidMouse.hasListenPermission {
                        self.inputMonitoringNote = ""
                    }
                    self.notifyChanged()
                }
            )
        }
        appObservers.append(
            NotificationCenter.default.addObserver(forName: NSApplication.willTerminateNotification, object: nil, queue: .main) { [weak self] _ in
                self?.shutdown()
            }
        )
    }

    private func showToast(_ text: String) {
        toast = text
        toastTimer?.invalidate()
        toastTimer = Timer.scheduledTimer(withTimeInterval: 6.0, repeats: false) { [weak self] _ in
            self?.toast = nil
            self?.notifyChanged()
        }
        notifyChanged()
    }

    private func noteNearby(_ found: [Nearby.Found]) {
        for c in store.computers {
            guard let f = Nearby.shared.seen(fingerprint: c.fingerprint), !f.macs.isEmpty, f.macs != c.macs else { continue }
            store.update(c.id) { $0.macs = f.macs }
        }
    }

    private var activeComputer: SavedComputer? { store[activeId] }

    private func computer(byAddress address: String) -> SavedComputer? {
        store.computers.first { $0.address == address || ViewerSession.key(for: $0.address) == ViewerSession.key(for: address) }
    }

    private func isHoverBarEnabled() -> Bool {
        UserDefaults.standard.string(forKey: Keys.windowControls) == "slideIn"
    }

    private func effectiveHoverBar() -> Bool {
        if isHoverBarEnabled() { return true }
        return hasPicture && gaming.isActive && !UserDefaults.standard.bool(forKey: Keys.windowControlsPinned)
    }

    private func catchKeysForPC() {
        guard !automated, let c = session.input, c.host.os != "macos", session.pcKeyboard else { return }
        if !AXIsProcessTrusted(), !askedAccessForPC {
            askedAccessForPC = true
            _ = SystemKeys.askForAccess()
        }
        systemKeys.refresh()
    }

    // MARK: Connecting & Session lifecycle

    private func connect(computer c: SavedComputer, mirrorOnce: Bool = false) {
        guard !session.isActive, activeId == nil, !authenticating else { return }
        cancelPendingWake()
        unlocker.cancel()
        let ask = c.auth == "always" || (c.auth.isEmpty && ViewerPrefs.requireAuth)
        guard ask, !automated else {
            connectNow(c, unlock: nil, mirrorOnce: mirrorOnce)
            return
        }
        authenticating = true
        Gate.pass(for: c.name) { [weak self] ok in
            guard let self else { return }
            self.authenticating = false
            if ok {
                self.connectNow(c, unlock: nil, mirrorOnce: mirrorOnce)
            } else {
                self.showToast("Authentication cancelled.")
            }
        }
    }

    private func connectNow(_ c: SavedComputer, unlock: String? = nil, mirrorOnce: Bool = false) {
        guard !session.isActive, activeId == nil else { return }
        // Move to the chosen display before computing display dimensions.
        if !c.screen.isEmpty, let w = overlay.window, !w.styleMask.contains(.fullScreen),
           let targetScreen = NSScreen.screens.first(where: { $0.localizedName == c.screen }),
           w.screen != targetScreen
        {
            let v = targetScreen.visibleFrame
            w.setFrameOrigin(NSPoint(x: v.midX - w.frame.width / 2, y: v.midY - w.frame.height / 2))
        }

        activeId = c.id
        hasPicture = false
        started = nil
        pairedNow = false
        reconnecting = false
        dialog = nil
        screen = .session

        let display = sessionDisplay()
        requested = display
        session.showStats = UserDefaults.standard.bool(forKey: Keys.showFigures)

        if c.wake, !c.macs.isEmpty, Nearby.shared.seen(fingerprint: c.fingerprint) == nil {
            Wake.send(macs: c.macs, lastAddress: c.address)
        }

        if !c.pairOnConnect, c.paired != nil, !c.fingerprint.isEmpty, !ViewerSession.knows(host: c.address) {
            _ = ViewerSession.pinHost(host: c.address, fingerprint: c.fingerprint)
        }

        session.connect(host: c.address, pair: c.pairOnConnect, name: DeviceDisplay.name, display: display, placement: mirrorOnce ? .mirror : c.place, unlock: unlock, attachOnly: c.wayIn == "attach", relay: ViewerRelay.effective(for: c), expectFingerprint: c.expect)
        effects.append(["do": "title", "text": "\(c.name) · remoteman"])
        watchForPicture()
        notifyChanged()
    }

    private func wakeAndConnect(_ c: SavedComputer) {
        guard !c.macs.isEmpty else {
            connect(computer: c)
            return
        }
        cancelPendingWake()
        _ = Wake.send(macs: c.macs, lastAddress: c.address)
        pendingWakeAddress = c.address
        pendingWakeMessage = "Wake signal sent. Connecting in 10 seconds…"
        screen = .session
        notifyChanged()

        let id = c.id
        pendingWakeTimer = Timer.scheduledTimer(withTimeInterval: 10.0, repeats: false) { [weak self] _ in
            guard let self else { return }
            self.pendingWakeTimer = nil
            self.pendingWakeAddress = nil
            self.pendingWakeMessage = nil
            if let current = self.store[id] {
                self.connect(computer: current)
            } else {
                self.screen = .computers
                self.notifyChanged()
            }
        }
    }

    private func cancelPendingWake() {
        pendingWakeTimer?.invalidate()
        pendingWakeTimer = nil
        pendingWakeAddress = nil
        pendingWakeMessage = nil
    }

    private func disconnect() {
        endGamingActivity()
        session.isGamingMode = false
        cancelPendingWake()
        reconnecting = false
        if activeId != nil {
            keepThumbnail()
        }
        session.disconnect()
        if activeId == nil && !automated {
            screen = .computers
            overlay.setSessionVisible(false, bare: false)
            effects.append(["do": "title", "text": "remoteman"])
            notifyChanged()
        }
    }

    private func keepThumbnail() {
        guard !automated, let id = activeId, hasPicture, let image = session.renderer?.snapshot() else { return }
        store.saveThumbnail(image, for: id)
    }

    private func capped(_ d: ViewerSession.Display) -> ViewerSession.Display {
        var d = d
        if !ViewerPrefs.fullRefresh { d.refresh = min(d.refresh, 60) }
        return d
    }

    private func sessionDisplay() -> ViewerSession.Display {
        var size = CGSize(width: 1280, height: 800)
        if let w = overlay.window {
            if w.styleMask.contains(.fullScreen) {
                size = w.frame.size
            } else {
                let current = w.contentView?.bounds.size ?? w.frame.size
                let visible = (w.screen ?? NSScreen.main)?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
                if current.width < 1280 || current.height < 800 {
                    savedFrame = w.frame
                    let target = NSSize(
                        width: min(max(current.width, 1280), visible.width),
                        height: min(max(current.height, 800), visible.height)
                    )
                    size = target
                    var f = w.frame
                    f.origin.x = max(visible.minX, min(f.midX - target.width / 2, visible.maxX - target.width))
                    f.origin.y = max(visible.minY, min(f.maxY - target.height, visible.maxY - target.height))
                    f.size = target
                    w.setFrame(f, display: true, animate: true)
                } else {
                    savedFrame = nil
                    size = current
                }
            }
        }
        let screen = overlay.window?.screen
        return capped(DeviceDisplay.current(
            for: size,
            on: screen,
            displayScale: DeviceDisplay.panelScale(of: screen),
            measured: session.refreshMeter.rate
        ))
    }

    private func reconnect(placement: ViewerSession.Placement? = nil, rejoin: Bool = false) {
        guard let id = activeId, case .streaming = session.state else { return }
        windowFit = nil
        if let placement { store.update(id) { $0.place = placement } }
        guard let c = store[id] else { return }
        let size = overlay.pictureSize
        let effective = size.width > 0 ? size : CGSize(width: 1280, height: 800)
        let screen = overlay.window?.screen
        let display = capped(DeviceDisplay.current(
            for: effective,
            on: screen,
            displayScale: DeviceDisplay.panelScale(of: screen),
            measured: session.refreshMeter.rate
        ))
        if !rejoin, session.reconfigure(display: display, placement: c.place) {
            requested = display
            notifyChanged()
            return
        }
        reconnecting = true
        hasPicture = false
        overlay.setSessionVisible(false, bare: false)
        session.disconnect()
        requested = display
        session.connect(
            host: c.address,
            pair: false,
            name: DeviceDisplay.name,
            display: display,
            placement: c.place,
            attachOnly: c.wayIn == "attach"
        )
        watchForPicture()
        notifyChanged()
    }

    private func watchForPicture() {
        pictureTimer?.invalidate()
        pictureTimer = Timer.scheduledTimer(withTimeInterval: 0.08, repeats: true) { [weak self] t in
            guard let self, self.activeId != nil else {
                t.invalidate()
                return
            }
            guard case .streaming = self.session.state, self.session.renderer?.videoSize != nil else { return }
            t.invalidate()
            self.hasPicture = true
            self.overlay.setSessionVisible(true, bare: !self.automated)
            self.catchKeysForPC()
            if UserDefaults.standard.bool(forKey: Keys.startFullscreen), !self.fullScreen, !self.automated {
                self.toggleFullScreen()
            }
            self.notifyChanged()
        }
    }

    private var followsWindow: Bool {
        guard let c = activeComputer, hasPicture, !automated, c.place != .mirror else { return false }
        return ViewerSession.PictureSize.saved(for: ViewerSession.key(for: c.address)) != .own
    }

    private func fitted(_ d: ViewerSession.Display, for c: SavedComputer) -> ViewerSession.Display {
        ViewerSession.PictureSize.saved(for: ViewerSession.key(for: c.address)).fit(d)
    }

    private func fitWindowToPicture(_ video: CGSize) {
        guard let window = overlay.window, !overlay.isFullScreen, let screen = window.screen else { return }
        let minimum = window.frameRect(forContentRect: CGRect(origin: .zero, size: window.contentMinSize)).size
        guard let frame = WindowFit.frame(window: window.frame, picture: overlay.pictureSize, video: video,
                                          visible: screen.visibleFrame,
                                          minimum: CGSize(width: max(minimum.width, window.minSize.width),
                                                          height: max(minimum.height, window.minSize.height))) else { return }
        fittingWindow = true
        defer { fittingWindow = false }
        if frame != window.frame {
            window.setFrame(frame, display: true)
            window.contentView?.layoutSubtreeIfNeeded()
        }
        windowFit = WindowFit(picture: overlay.pictureSize, video: video)
    }

    private func windowResized() {
        resizeCount += 1
        let count = resizeCount
        guard !leavingFullScreen, !fittingWindow else { return }
        if activeId != nil && hasPicture {
            savedFrame = nil
        }
        guard let id = activeId, followsWindow else { return }
        if let fit = windowFit {
            guard fit.picture != overlay.pictureSize else { return }
            windowFit = nil
            notifyChanged()
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [weak self] in
            guard let self, count == self.resizeCount, self.activeId == id, self.hasPicture,
                  !self.reconnecting, !self.leavingFullScreen, self.windowFit == nil,
                  self.followsWindow, self.session.has("configure"),
                  let c = self.store[id]
            else { return }
            let size = self.overlay.pictureSize
            guard size.width > 0, size.height > 0 else { return }
            let screen = self.overlay.window?.screen
            let d = self.capped(DeviceDisplay.current(
                for: size,
                on: screen,
                displayScale: DeviceDisplay.panelScale(of: screen),
                measured: self.session.refreshMeter.rate
            ))
            if let r = self.requested {
                let prev = self.fitted(r, for: c)
                let next = self.fitted(d, for: c)
                if abs(prev.width - next.width) < 8, abs(prev.height - next.height) < 8 { return }
            }
            self.reconnect()
        }
    }

    private func fullScreenChanged(_ on: Bool) {
        fullScreen = on
        leavingFullScreen = false
        resizeCount += 1
        windowFit = nil
        defer { notifyChanged() }
        guard let id = activeId, followsWindow else { return }
        if !on, session.has("configure"), let last = requested,
           let video = session.renderer?.videoSize,
           let c = store[id] {
            overlay.window?.contentView?.layoutSubtreeIfNeeded()
            let current = capped(DeviceDisplay.current(for: overlay.pictureSize, on: overlay.window?.screen,
                                                displayScale: DeviceDisplay.panelScale(of: overlay.window?.screen),
                                                measured: session.refreshMeter.rate))
            let prev = fitted(last, for: c)
            let next = fitted(current, for: c)
            if WindowFit.shouldPreserve(width: prev.width, height: prev.height,
                                        windowWidth: next.width, windowHeight: next.height) {
                fitWindowToPicture(video)
                if windowFit != nil { return }
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.6) { [weak self] in
            guard let self, self.activeId == id, self.fullScreen == on, self.followsWindow,
                  !self.leavingFullScreen, self.windowFit == nil,
                  let c = self.store[id] else { return }
            let size = self.overlay.pictureSize
            guard size.width > 0, size.height > 0 else { return }
            let screen = self.overlay.window?.screen
            let d = self.capped(DeviceDisplay.current(
                for: size,
                on: screen,
                displayScale: DeviceDisplay.panelScale(of: screen),
                measured: self.session.refreshMeter.rate
            ))
            if let r = self.requested {
                let prev = self.fitted(r, for: c)
                let next = self.fitted(d, for: c)
                if abs(prev.width - next.width) < 8, abs(prev.height - next.height) < 8 { return }
            }
            self.reconnect()
        }
    }

    private func toggleFullScreen() {
        DispatchQueue.main.async { [weak self] in
            self?.overlay.window?.toggleFullScreen(nil)
        }
    }

    private func stateChanged(_ s: ViewerSession.State) {
        if automated {
            overlay.setSessionVisible(session.isActive && session.report == nil, bare: false)
            notifyChanged()
            return
        }
        guard let id = activeId else { return }
        switch s {
        case .connecting:
            gaming = GamingMode()
            syncGamingModeState()
            windowFit = nil
            leavingFullScreen = false
            resizeCount += 1
            notifyChanged()
        case .streaming:
            reconnecting = false
            guard started == nil else { return }
            started = Date()
            let host = session.client?.host
            store.update(id) { c in
                c.lastUsed = Date()
                c.lastDuration = nil
                if let host {
                    if !host.os.isEmpty { c.os = host.os }
                    if !host.fingerprint.isEmpty { c.fingerprint = host.fingerprint }
                    if c.name == c.address || c.name == defaultNameForAddress(c.address), !host.name.isEmpty {
                        c.name = host.name
                    }
                }
                if c.pairOnConnect { pairedNow = true }
                c.pairOnConnect = false
                if c.paired == nil { c.paired = Date() }
            }
            if let c = store[id] {
                effects.append(["do": "title", "text": "\(c.name) · remoteman"])
                if pairedNow {
                    session.notice = "Paired with \(c.name)."
                }
            }
            notifyChanged()
        case .idle:
            if reconnecting { return }
            finish(id, reason: nil, problemKind: nil)
        case .failed(let reason):
            if session.mustPairAgain {
                store.update(id) { $0.pairOnConnect = true }
                finish(id, reason: "This Mac was taken off its list of trusted devices. Turn pairing on there, then pair again.", problemKind: "not-paired")
                return
            }
            let locked = session.lockedAsk
            let computer = store[id]
            let wasPairedNow = pairedNow
            let kind = classifyProblem(reason: reason, locked: locked)
            finish(id, reason: locked ?? reason, problemKind: kind)
            if let locked, let c = computer {
                unlocker.locked(words: locked, key: c.fingerprint.isEmpty ? c.address : c.fingerprint, name: c.name) { [weak self] password in
                    guard let self else { return }
                    self.connectNow(c, unlock: password)
                    self.pairedNow = wasPairedNow
                }
            }
        }
    }

    private func classifyProblem(reason: String, locked: String?) -> String {
        if locked != nil { return "locked" }
        let lower = reason.lowercased()
        if lower.contains("isn't the host that was paired") || lower.contains("different key") {
            return "changed"
        }
        if lower.contains("not paired") || lower.contains("isn't paired") {
            return "not-paired"
        }
        if lower.contains("timed out") || lower.contains("unreachable") || lower.contains("no route")
            || lower.contains("connection refused") || lower.hasPrefix("look up ") || lower.contains("no such host")
        {
            return "unreachable"
        }
        if lower.contains("refused") || lower.contains("declined") || lower.contains("closed by peer") {
            return "refused"
        }
        return "ended"
    }

    private func finish(_ id: SavedComputer.ID, reason: String?, problemKind: String?) {
        let computer = store[id]
        if let started {
            store.update(id) { $0.lastDuration = Date().timeIntervalSince(started) }
        }
        let hadPicture = hasPicture
        reconnecting = false
        closeSecondDisplay()
        started = nil
        activeId = nil
        hasPicture = false
        requested = nil
        gaming = GamingMode()
        syncGamingModeState()
        windowFit = nil
        leavingFullScreen = false
        resizeCount += 1
        pictureTimer?.invalidate()
        pictureTimer = nil
        overlay.setSessionVisible(false, bare: false)

        if let w = overlay.window, let f = savedFrame, !w.styleMask.contains(.fullScreen) {
            w.setFrame(f, display: true, animate: true)
        }
        savedFrame = nil
        effects.append(["do": "title", "text": "remoteman"])

        if let reason, let c = computer {
            screen = .problem(address: c.address, name: c.name, kind: problemKind ?? "ended", said: reason)
        } else {
            screen = .computers
            if pairedNow, !hadPicture, let c = computer {
                dialog = .paired(name: c.name, address: c.address, key: formattedFingerprint(c.fingerprint))
            }
        }
        pairedNow = false
        notifyChanged()
        DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in self?.updater.sessionEnded() }
    }

    // MARK: Second Display

    private func toggleSecondDisplay() {
        if secondWindow != nil {
            closeSecondDisplay()
            return
        }
        guard session.has("displays"), case .streaming = session.state else { return }
        let targetScreen = NSScreen.screens.first { $0 != overlay.window?.screen } ?? overlay.window?.screen ?? NSScreen.main
        let v = targetScreen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let size = NSSize(width: min(1280, (v.width * 0.8).rounded()), height: min(800, (v.height * 0.8).rounded()))
        let w = NSWindow(
            contentRect: NSRect(x: v.midX - size.width / 2, y: v.midY - size.height / 2, width: size.width, height: size.height),
            styleMask: [.titled, .closable, .resizable, .miniaturizable],
            backing: .buffered,
            defer: false
        )
        w.title = "\(activeComputer?.name ?? "Computer"): second display"
        w.isReleasedWhenClosed = false
        w.backgroundColor = .black
        let view = ViewerView(session: session, index: 1)
        w.contentView = view
        let watcher = SecondWindowWatcher()
        watcher.changed = { [weak self] in self?.askForSecondDisplay() }
        watcher.closed = { [weak self] in self?.secondClosed() }
        w.delegate = watcher
        secondWatcher = watcher
        secondWindow = w
        secondShown = true
        w.makeKeyAndOrderFront(nil)
        w.makeFirstResponder(view)
        askForSecondDisplay()
        secondSink = session.$secondOn.dropFirst().sink { [weak self] on in
            DispatchQueue.main.async { if !on { self?.closeSecondDisplay() } }
        }
        notifyChanged()
    }

    private func askForSecondDisplay() {
        guard let w = secondWindow, let view = w.contentView, view.bounds.width > 50 else { return }
        let scale = DeviceDisplay.panelScale(of: w.screen)
        let d = ViewerSession.Display(
            width: max(640, Int((view.bounds.width * scale).rounded()) & ~1),
            height: max(360, Int((view.bounds.height * scale).rounded()) & ~1),
            scale: Float(scale),
            refresh: min(ViewerPrefs.fullRefresh ? 240 : 60, w.screen?.maximumFramesPerSecond ?? 60)
        )
        if d != session.secondDisplay { session.setSecondDisplay(d) }
    }

    private func closeSecondDisplay() {
        guard let w = secondWindow else { return }
        secondWindow = nil
        secondSink = nil
        w.delegate = nil
        w.close()
        secondClosed()
    }

    private func secondClosed() {
        secondWindow = nil
        secondWatcher = nil
        secondSink = nil
        secondShown = false
        if session.secondOn { session.setSecondDisplay(nil) }
        notifyChanged()
    }

    // MARK: File sending & Updates

    @discardableResult
    private func sendFiles(_ urls: [URL]) -> Bool {
        guard Features.fileTransfer, session.has("files") else { return false }
        for url in urls {
            let cancel = FileSendCancellation()
            activeFileCancellations.append(cancel)
            session.send(file: url, cancellation: cancel) { [weak self] in
                self?.activeFileCancellations.removeAll { $0 === cancel }
                self?.notifyChanged()
            }
        }
        notifyChanged()
        return true
    }

    private func openFilePanel() {
        guard Features.fileTransfer, session.has("files") else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let panel = NSOpenPanel()
            panel.allowsMultipleSelection = true
            panel.canChooseDirectories = false
            panel.prompt = "Send"
            panel.message = "Choose files to send to \(self.activeComputer?.name ?? "the computer")"
            if panel.runModal() == .OK {
                self.sendFiles(panel.urls)
            }
        }
    }

    private func installUpdate() {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            guard let c = self.activeComputer else {
                self.updater.requestInstall()
                self.notifyChanged()
                return
            }
            let a = NSAlert()
            a.messageText = "Install remoteman \(self.updater.state.newer?.description ?? "") now?"
            a.informativeText = "You are connected to \(c.name). Installing ends the session, and remoteman quits and opens again."
            a.addButton(withTitle: "Disconnect and Install")
            a.addButton(withTitle: "Not Now")
            guard a.runModal() == .alertFirstButtonReturn else { return }
            self.updater.requestInstall()
            self.disconnect()
        }
    }

    // MARK: Follow-window test (--follow-test)

    private func followTest() {
        let args = CommandLine.arguments
        if let h = args.firstIndex(of: "--hdr").flatMap({ $0 + 1 < args.count ? Float(args[$0 + 1]) : nil }) {
            ViewerSession.forcedHeadroom = h
        }
        let address = args.firstIndex(of: "--follow-test").flatMap { $0 + 1 < args.count ? args[$0 + 1] : nil } ?? ""
        var made: SavedComputer.ID?
        if !address.isEmpty {
            var new = SavedComputer(name: "remoteman-test-follow", address: address)
            new.pairOnConnect = true
            store.add(new)
            made = new.id
        }
        guard let c = made.flatMap({ store[$0] }) ?? store.computers.first else {
            print("follow-test: no saved computer")
            exit(1)
        }
        let key = ViewerSession.key(for: c.address)
        let before = ViewerSession.PictureSize.saved(for: key)
        ViewerSession.PictureSize.window.save(for: key)
        func say(_ what: String) {
            let r = requested.map { "\($0.width)x\($0.height)@\($0.refresh)" } ?? "none"
            let f = overlay.window?.frame ?? .zero
            let p = overlay.pictureSize
            print("follow-test: \(what): window \(Int(f.width))x\(Int(f.height)), picture area \(Int(p.width))x\(Int(p.height)), asked \(r), picture \(hasPicture), \(session.statsText.split(separator: "\n").first ?? "")")
        }
        func resize(_ w: CGFloat, _ h: CGFloat) {
            guard let win = overlay.window else { return }
            var f = win.frame
            f.origin.y += f.height - h
            f.size = NSSize(width: w, height: h)
            win.setFrame(f, display: true)
        }
        connectNow(c)
        let steps: [(Double, () -> Void)] = [
            (6, { say("connected") }),
            (6.1, { resize(1000, 700) }),
            (10, { say("after 1000x700") }),
            (10.1, { resize(1500, 900) }),
            (14, { say("after 1500x900") }),
            (14.1, { resize(1100, 760) }),
            (14.5, { resize(1180, 800) }),
            (19, { say("after two quick resizes ending 1180x800") }),
            (24, { say("five seconds later, nothing touched") }),
            (24.1, { [self] in
                disconnect()
                before.save(for: key)
                if let made { store.remove(made) }
                print("follow-test: done")
                exit(0)
            }),
        ]
        for (t, f) in steps { DispatchQueue.main.asyncAfter(deadline: .now() + t, execute: f) }
    }

    // MARK: JSON State Snapshot for GPUI (remoteman-viewer-app + session_view)

    func snapshotCString() -> UnsafeMutablePointer<CChar>? {
        let dict = buildSnapshot()
        guard let data = try? JSONSerialization.data(withJSONObject: dict),
              let text = String(data: data, encoding: .utf8)
        else { return nil }
        return strdup(text)
    }

    private func buildSnapshot() -> [String: Any] {
        var root: [String: Any] = [:]

        if !effects.isEmpty {
            root["effects"] = effects
            effects.removeAll()
        }

        // Computers
        let computersList: [[String: Any]] = store.computers.map { c in
            let hostKey = ViewerSession.key(for: c.address)
            let nearbySeen = Nearby.shared.seen(fingerprint: c.fingerprint)
            let reach: String
            if activeId == c.id {
                reach = "online"
            } else if nearbySeen != nil {
                reach = "online"
            } else {
                reach = ""
            }
            let thumbPath = store.thumbnailURL(c.id).flatMap {
                FileManager.default.fileExists(atPath: $0.path) ? $0.path : nil
            } ?? ""
            let soundOn = UserDefaults.standard.object(forKey: Keys.soundForHostPrefix + hostKey) as? Bool ?? ViewerPrefs.soundDefault
            let clipOn = UserDefaults.standard.object(forKey: Keys.clipboardForHostPrefix + hostKey) as? Bool ?? ViewerPrefs.clipboardDefault
            return [
                "id": c.id.uuidString,
                "name": c.name,
                "address": c.address,
                "short": shortAddress(c.address),
                "os": c.os,
                "os_name": c.osLabel.isEmpty ? "Computer" : c.osLabel,
                "reach": reach,
                "connected": activeId == c.id && hasPicture,
                "pairing": c.pairOnConnect,
                "paired": c.paired.map { Wording.day($0) } ?? "not yet",
                "last": c.lastUsed.map { Wording.moment($0) } ?? "",
                "key": formattedFingerprint(c.fingerprint), "full_key": c.fingerprint, "relay": (c.relay ?? RelayConfig()).jsonDict(includeToken: false),
                "placement": c.placement,
                "wake": c.wake,
                "wakeable": !c.macs.isEmpty,
                "wake_note": c.macs.isEmpty
                    ? "Its network card's address isn't known yet. It is learned when the computer is seen on this network."
                    : "Sends the wake signal on this network first, to \(c.macs.joined(separator: ", ")).",
                "sound": soundOn,
                "clipboard": clipOn,
                "thumbnail": thumbPath,
            ]
        }
        root["computers"] = computersList

        // Nearby (unpaired computers on local network)
        let strangers = Nearby.shared.found.filter { f in
            !store.computers.contains { !f.fp.isEmpty && $0.fingerprint.lowercased().hasPrefix(f.fp) }
        }
        root["nearby"] = strangers.compactMap { f -> [String: Any]? in
            guard let address = f.address else { return nil }
            return [
                "name": f.name,
                "address": address,
                "os": f.os,
                "os_name": SavedComputer.osLabel(for: f.os),
                "fp": f.fp,
                "macs": f.macs,
            ]
        }

        if Nearby.shared.refused {
            root["discovery"] = "denied"
        } else if Nearby.shared.searchState == .unavailable {
            root["discovery"] = "unavailable"
        } else if !Nearby.shared.looking && !Nearby.wanted {
            root["discovery"] = "prompt"
        } else {
            root["discovery"] = "ready"
        }

        // Screen
        root["screen"] = buildScreen()

        // Dialog (second-factor takes precedence when active)
        if let sf = session.secondFactor {
            var d: [String: Any] = [
                "kind": "second-factor",
                "name": activeComputer?.name ?? "this computer",
            ]
            if sf.left >= 0 {
                d["problem"] = "That code didn't work (\(sf.left) \(sf.left == 1 ? "try" : "tries") left)."
            }
            root["dialog"] = d
        } else if let dialog {
            root["dialog"] = buildDialog(dialog)
        } else {
            root["dialog"] = NSNull()
        }

        // Computer-specific dropdown options when viewing one computer's settings
        if case .computer(let addr) = screen, let c = computer(byAddress: addr) {
            root["computer"] = buildComputerOptions(c)
        }

        // Global settings & feature flags
        root["settings"] = buildSettings()
        root["features"] = buildFeatures()
        root["fullscreen"] = fullScreen
        root["remember"] = unlocker.asking?.canKeep ?? true

        // Session state
        if case .session = screen {
            root["session"] = buildSessionState()
        }

        if let toast {
            root["toast"] = toast
        }

        return root
    }

    private func buildScreen() -> [String: Any] {
        if let pendingAddr = pendingWakeAddress, let c = computer(byAddress: pendingAddr) {
            return [
                "kind": "connecting",
                "name": c.name,
                "address": c.address,
                "message": pendingWakeMessage ?? "Waking computer…",
            ]
        }
        switch screen {
        case .computers:
            return ["kind": "computers"]
        case .settings:
            return ["kind": "settings"]
        case .computer(let address):
            return ["kind": "computer", "address": address]
        case .session:
            return ["kind": "session"]
        case .problem(let address, let name, let kind, let said):
            if unlocker.checkingKept {
                return [
                    "kind": "connecting",
                    "name": name,
                    "address": address,
                    "message": "Waiting for \(Gate.name)…",
                ]
            }
            return [
                "kind": "problem",
                "address": address,
                "name": name,
                "canRetryMirror": session.mirrorAvailableAfterDisplayFailure,
                "problem": [
                    "kind": unlocker.asking != nil ? "locked" : kind,
                    "said": unlocker.asking?.words ?? said,
                ],
            ]
        }
    }

    private func buildDialog(_ d: DialogKind) -> [String: Any] {
        switch d {
        case .pair(let address, let waiting, let problem):
            return ["kind": "pair", "address": address, "waiting": waiting, "problem": problem]
        case .paired(let name, let address, let key):
            return ["kind": "paired", "name": name, "address": address, "key": key]
        case .forget(let name, let address):
            return ["kind": "forget", "name": name, "address": address]
        case .address(let oldAddress, let name, let problem):
            return ["kind": "address", "address": oldAddress, "name": name, "problem": problem]
        case .about:
            let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0.1"
            return ["kind": "about", "version": version]
        }
    }

    private func buildFeatures() -> [String: Any] {
        [
            "mac_settings": false,
            "refresh_choice": Features.refreshRateChoice,
            "hdr": ViewerSession.screenHeadroom(for: overlay.window?.screen) > 1.05,
            "system_shortcuts": Features.systemShortcuts,
            "release_shortcut": false,
            "ctrl_as_command": false,
            "key_mapping": false,
            "pointer_capture": Features.pointerOptions,
            "scroll_direction": Features.scrollOptions,
            "gamepad": false,
            "touch": false,
            "sound": Features.sound,
            "microphone": false,
            "camera": false,
            "clipboard": Features.clipboard,
            "files": Features.fileTransfer,
            "folder_choice": false,
            "wake": Features.wake,
            "way_in": true,
            "follow_window": true,
            "second_display": Features.secondDisplay,
        ]
    }

    private func buildSettings() -> [String: Any] {
        let d = UserDefaults.standard
        let themeRaw = d.string(forKey: Keys.lookTheme) ?? "system"
        let storedBackdrop = d.string(forKey: Keys.lookBackdrop) ?? "frosted-glass"
        let backdropRaw = storedBackdrop == "frosted" ? "frosted-glass" : storedBackdrop
        let accentRaw = d.string(forKey: Keys.lookAccent) ?? "blue"

        let themes = ["system", "light", "dark"]
        let themeLabels = ["Same as the desktop", "Light", "Dark"]
        let backdrops = ["frosted-glass", "subtle", "solid"]
        let backdropLabels = ["Frosted Glass", "Subtle", "Solid"]
        let accents = ["blue", "mauve", "lavender"]
        let accentLabels = ["Blue", "Mauve", "Lavender"]

        let controlsIdx = isHoverBarEnabled() ? 1 : 0
        let profileIdx = PictureProfile.allCases.firstIndex(of: ViewerPrefs.profile) ?? 0
        let cmdIdx = InputSettings.commandSendsCtrl ? 0 : 1
        let ctrlIdx = InputSettings.controlSendsSuper ? 1 : 0
        let scrollSpeedVal = d.object(forKey: InputSettings.scrollSpeedKey) as? Double ?? 0.5
        let scrollSpeedSteps = [0.0, 0.25, 0.5, 0.75, 1.0]
        let scrollSpeedIdx = scrollSpeedSteps.enumerated().min(by: { abs($0.element - scrollSpeedVal) < abs($1.element - scrollSpeedVal) })?.offset ?? 2

        var settings: [String: Any] = [
            "look": [
                "theme": themeRaw,
                "backdrop": backdropRaw,
                "accent": accentRaw,
            ],
            "theme": choiceDict(themeLabels, at: themes.firstIndex(of: themeRaw) ?? 0),
            "backdrop": choiceDict(backdropLabels, at: backdrops.firstIndex(of: backdropRaw) ?? 0),
            "accent": choiceDict(accentLabels, at: accents.firstIndex(of: accentRaw) ?? 0),
            "controls": choiceDict([
                "Always show, as a pill over the picture",
                "Show when the pointer is at the top",
            ], at: controlsIdx),
            "hover_bar": effectiveHoverBar(),
            "fullscreen": d.bool(forKey: Keys.startFullscreen),
            "show_figures": d.bool(forKey: Keys.showFigures),
            "default_quality": choiceDict(PictureProfile.allCases.map(\.label), at: profileIdx),
            "match_refresh": ViewerPrefs.fullRefresh,
            "hdr": ViewerPrefs.hdr,
            "shortcuts": d.bool(forKey: SystemKeys.settingKey),
            "shortcuts_note": shortcutsNote.isEmpty
                ? "In full screen, ⌘Tab, ⌘Space, ⌘Q and ⌘` go to the computer instead of this Mac. macOS asks once for Accessibility."
                : shortcutsNote,
            "mac_command": choiceDict(["Ctrl", "Super"], at: cmdIdx),
            "mac_control": choiceDict(["Ctrl", "Super"], at: ctrlIdx),
            "right_altgr": InputSettings.rightCommandAltGr,
            "pointer": choiceDict(["Normal", "Captured (⌃⌥ to release)"], at: InputSettings.captured ? 1 : 0),
            "local_pointer": InputSettings.localPointer,
            "input_monitoring": RawHidMouse.hasListenPermission,
            "input_monitoring_note": RawHidMouse.hasListenPermission
                ? "Enabled — high-polling USB mice (1000 Hz+) and keys bypass macOS WindowServer for lowest input latency."
                : (inputMonitoringNote.isEmpty
                    ? "Reads high-polling USB mice (1000 Hz+) and keys directly from macOS, bypassing WindowServer lag for smoother gaming aim. Requires Input Monitoring permission."
                    : inputMonitoringNote),
            "scroll": choiceDict(["Natural, as on this Mac", "Reversed"], at: InputSettings.naturalScroll ? 0 : 1),
            "scroll_speed": choiceDict(["Slow", "Medium-slow", "Normal", "Medium-fast", "Fast"], at: scrollSpeedIdx),
            "pinch_zooms": InputSettings.pinchZooms,
            "sound": ViewerPrefs.soundDefault,
            "remember_media": ViewerPrefs.rememberMedia,
            "clipboard": ViewerPrefs.clipboardDefault,
            "folder": "Downloads",
            "require_auth": ViewerPrefs.requireAuth, "relay": ViewerRelay.global().jsonDict(includeToken: true),
            "updates": buildUpdatesState(),
        ]
        if session.renderer?.supportsMetalFX == true {
            settings["metalfx"] = VideoRenderer.metalFXEnabled
        }
        return settings
    }

    private func buildUpdatesState() -> [String: Any] {
        let newer = updater.state.newer ?? (updater.installFailed ? updater.offered : nil)
        let showSidebar: Bool = {
            guard let v = newer else { return false }
            if updater.putAway == v.description, !updater.state.busy, !updater.installFailed { return false }
            return true
        }()
        var words = updater.state.words(this: updater.this)
        if case .notYet = updater.state, let from = updater.updatedFrom {
            words = "Updated from \(from.description) to \(updater.this.description)."
        }
        if let when = updater.lastLooked {
            words += " Looked " + when.formatted(date: .omitted, time: .shortened) + "."
        }
        let downloading: Bool
        let installing: Bool
        let failed: Bool
        switch updater.state {
        case .downloading: (downloading, installing, failed) = (true, false, false)
        case .installing: (downloading, installing, failed) = (false, true, false)
        case .failed: (downloading, installing, failed) = (false, false, true)
        default: (downloading, installing, failed) = (false, false, updater.installFailed)
        }
        let why = updater.whyCantInstall ?? ""
        return [
            "mac": true,
            "version": updater.this.description,
            "newer": newer?.description ?? "",
            "ready": "",
            "downloading": downloading,
            "installing": installing,
            "failed": failed,
            "busy": updater.state.busy,
            "can": why.isEmpty,
            "why": why,
            "words": words,
            "mode": Updater.looks ? "auto" : "off",
            "look": Updater.looks,
            "auto": UserDefaults.standard.bool(forKey: Updater.installKey),
            "live": activeId != nil,
            "sidebar_notice": showSidebar,
        ]
    }

    private func buildComputerOptions(_ c: SavedComputer) -> [String: Any] {
        let hostKey = ViewerSession.key(for: c.address)
        let placements = ViewerSession.Placement.allCases
        let placeIdx = placements.firstIndex(of: c.place) ?? 0
        let sizes = ViewerSession.PictureSize.choices
        let sizeIdx = sizes.firstIndex(of: .saved(for: hostKey)) ?? 0
        let sides = ViewerSession.SecondSide.allCases
        let sideIdx = sides.firstIndex(of: .saved(for: hostKey)) ?? 0

        let qualityItems = ["As in Settings (\(ViewerPrefs.profile.label))"] + PictureProfile.allCases.map(\.label)
        let ownProf = ViewerPrefs.ownProfile(for: hostKey)
        let qualityIdx = ownProf.flatMap { PictureProfile.allCases.firstIndex(of: $0).map { $0 + 1 } } ?? 0

        let bitrates = ViewerSession.BitrateCap.choices
        let bitrateIdx = bitrates.firstIndex(of: ViewerSession.BitrateCap.saved(for: hostKey)) ?? 0

        let screenNames = ["Wherever the window is"] + NSScreen.screens.map(\.localizedName)
        let screenIdx = c.screen.isEmpty ? 0 : (screenNames.firstIndex(of: c.screen) ?? 0)

        let touchChoices = ["Use the default (\(ViewerPrefs.requireAuth ? "on" : "off"))", "Always", "Never"]
        let touchIdx = c.auth == "always" ? 1 : (c.auth == "never" ? 2 : 0)

        var dict: [String: Any] = [
            "way_in": choiceDict(["Automatic", "Only a session that is already running"], at: c.wayIn == "attach" ? 1 : 0),
            "placement": choiceDict(placements.map(\.label), at: placeIdx),
            "size": choiceDict(sizes.map(\.label), at: sizeIdx),
            "side": choiceDict(sides.map(\.label), at: sideIdx),
            "quality": choiceDict(qualityItems, at: qualityIdx),
            "bitrate": choiceDict(bitrates.map { ViewerSession.BitrateCap.label($0) }, at: bitrateIdx),
            "mac_screen": choiceDict(screenNames, at: screenIdx),
            "touch_id": choiceDict(touchChoices, at: touchIdx),
        ]
        if c.os.lowercased() != "macos" {
            dict["pc_keyboard"] = UserDefaults.standard.bool(forKey: InputSettings.windowsKeyboardKey(hostKey))
        }
        return dict
    }

    private func buildSessionState() -> [String: Any] {
        if automated {
            let errText: String
            if case .failed(let why) = session.state { errText = why } else { errText = "" }
            return [
                "automated": true,
                "active": session.isActive,
                "report": session.report ?? "",
                "error": errText,
                "show_stats": session.showStats,
                "stats_text": session.statsText,
            ]
        }

        let c = activeComputer
        let name = c?.name ?? "Computer"
        let address = c?.address ?? ""
        let hostKey = address.isEmpty ? "" : ViewerSession.key(for: address)
        let answered: Bool = { if case .streaming = session.state { return true } else { return false } }()
        let stage = answered ? 4 : session.stage

        // Build stream format caption & single-line figures strip.
        let snap = session.stats
        let caption: String = {
            if !snap.size.isEmpty {
                let fps = snap.shownFps > 0 ? " at \(Int(snap.shownFps.rounded())) fps" : ""
                let hdr = session.streamHDR ? " · HDR" : ""
                return "\(snap.size)\(fps)\(hdr)"
            }
            if let d = requested {
                return "\(d.width) × \(d.height) at \(d.refresh) Hz"
            }
            return ""
        }()

        let figuresLine: String = {
            func f(_ x: Double, _ digits: Int = 1) -> String { x.isNaN ? "–" : String(format: "%.\(digits)f", x) }
            let codec = snap.codec.isEmpty ? snap.label : "\(snap.codec) \(snap.chroma)".trimmingCharacters(in: .whitespaces)
            let hdr = session.streamHDR ? " HDR" : ""
            let rate = requested?.refresh ?? (overlay.window?.screen?.maximumFramesPerSecond ?? 60)
            let timing: String
            if !snap.hostMs.isNaN {
                timing = "computer \(f(snap.hostMs)) ms · network \(f(snap.networkMs)) ms · "
            } else {
                timing = "\(f(snap.ageMs)) ms old · "
            }
            let mbps = snap.megabitsPerSecond.isNaN ? "–" : String(format: "%.1f", snap.megabitsPerSecond)
            let pathPrefix = snap.connectionPath.isRelayed ? "\(snap.connectionPath.label) · " : ""
            return "\(pathPrefix)\(codec)\(hdr) · \(f(snap.shownFps, 0)) fps of \(rate) Hz · \(timing)decode \(f(snap.decodeMedianMs)) ms · \(mbps) Mb/s · rtt \(f(snap.roundTripMs)) ms · \(snap.lost) lost"
        }()

        // Bitrate menu choices
        var ceilings = [0, 500_000_000, 300_000_000, 200_000_000, 150_000_000, 80_000_000, 40_000_000, 20_000_000, 10_000_000, 5_000_000]
        if session.bitrateLimit > 0, !ceilings.contains(session.bitrateLimit) {
            ceilings.insert(session.bitrateLimit, at: ceilings.firstIndex { $0 > 0 && $0 < session.bitrateLimit } ?? ceilings.count)
        }
        let bitrateChoices: [[String: Any]] = ceilings.map { bits in
            let text: String
            if bits == 0 {
                let now = session.hostBitrate > 0 ? String(format: " (%.0f Mb/s now)", Double(session.hostBitrate) / 1_000_000) : ""
                text = "Automatic\(now)"
            } else {
                text = "Up to \(bits / 1_000_000) Mb/s"
            }
            return ["bits": bits, "text": text]
        }

        // Picture size menu choices
        let sizes = ViewerSession.PictureSize.choices
        let sizeNow = hostKey.isEmpty ? ViewerSession.PictureSize.window : ViewerSession.PictureSize.saved(for: hostKey)
        let sizeIdx = sizes.firstIndex(of: sizeNow) ?? 0

        // Active transfer status line (prefer the currently moving transfer over queued/finished ones)
        var transferText = ""
        var transferMoving = false
        var transferFailed = false
        if let t = session.transfers.first(where: { $0.state == .moving }) ?? session.transfers.last {
            switch t.state {
            case .moving:
                let part = t.size > 0 ? " · \(min(100, t.moved * 100 / t.size))%" : ""
                transferText = (t.incoming ? "Receiving " : "Sending ") + t.name + part
                transferMoving = !t.incoming
            case .done(let place):
                transferText = t.incoming
                    ? "Saved \((place as NSString).lastPathComponent) in Downloads"
                    : "\(t.name) is on the computer: \(place)"
            case .failed(let why):
                transferText = "\(t.name): \(why)"
                transferFailed = true
            }
        }

        let place = c?.place ?? .extend
        let joinsAs: String = {
            switch place {
            case .extend: return "This Mac joins as an extra display, beside \(name)'s own screens."
            case .main: return "This Mac joins as the main display, and \(name)'s own screens stay on."
            case .only: return "This Mac joins as the only display, so \(name)'s own screens stay off while you're connected."
            case .mirror: return "This Mac shows \(name)'s main monitor as it is."
            }
        }()

        let profile = hasPicture ? session.activeProfile : (hostKey.isEmpty ? ViewerPrefs.profile : ViewerPrefs.profile(for: hostKey))
        let adaptOn = hostKey.isEmpty ? true : ViewerSession.Adapt.saved(for: hostKey)
        let maxHz = overlay.window?.screen?.maximumFramesPerSecond ?? NSScreen.main?.maximumFramesPerSecond ?? 60

        return [
            "automated": false,
            "shown": hasPicture,
            "name": name,
            "address": address,
            "stage": stage,
            "pairing": c?.pairOnConnect ?? false,
            "logging_in": session.loggingIn,
            "pairing_code": session.pairingCode ?? "",
            "joins_as": joinsAs,
            "caption": caption,
            "host_os": session.client?.host.os ?? c?.os ?? "",
            "pc_keyboard": session.pcKeyboard,
            "placement": place.rawValue,
            "has_mirror": session.has("mirror"),
            "has_displays": session.has("displays"),
            "second_shown": secondShown,
            "profile": profile.rawValue,
            "gaming_mode": gaming.state.rawValue,
            "window_fitted": windowFit != nil,
            "sizes": sizes.map { ["text": $0.label] },
            "size": sizeIdx,
            "adapt_can": session.has("adapt"),
            "adapt": adaptOn,
            "can_hdr": ViewerSession.screenHeadroom(for: overlay.window?.screen) > 1.05,
            "hdr_pref": ViewerPrefs.hdr,
            "stream_hdr": session.streamHDR,
            "can_metalfx": session.renderer?.supportsMetalFX ?? false,
            "metalfx": VideoRenderer.metalFXEnabled,
            "max_hz": maxHz,
            "full_refresh": ViewerPrefs.fullRefresh,
            "has_configure": session.has("configure"),
            "bitrate_limit": session.bitrateLimit,
            "bitrates": bitrateChoices,
            "pointer_captured": InputSettings.captured,
            "cursor_prediction": session.canPredictCursor && session.input != nil,
            "local_pointer": InputSettings.localPointer,
            "has_sound": Features.sound && session.has("sound"),
            "sound": session.soundOn,
            "volume_available": session.volumeAvailable,
            "volume_muted": session.volumeMuted,
            "volume_level": Double(session.volumeLevel),
            "uses_local_volume": session.usesLocalVolume,
            "has_mic": Features.microphone && session.has("mic"),
            "mic": session.micOn,
            "has_camera": Features.camera && session.has("camera"),
            "camera": session.cameraOn,
            "has_clipboard": Features.clipboard && session.has("clipboard"),
            "clipboard": session.clipboardOn,
            "has_files": Features.fileTransfer && session.has("files"),
            "show_stats": session.showStats,
            "metal_stats": overlay.metalStatsVisible,
            "figures_line": figuresLine,
            "transfer": transferText,
            "transfer_moving": transferMoving,
            "transfer_failed": transferFailed,
            "notice": session.notice ?? "",
        ]
    }

    private func choiceDict(_ items: [String], at index: Int) -> [String: Any] {
        [
            "items": items.map { ["text": $0] },
            "at": max(0, min(index, max(0, items.count - 1))),
        ]
    }

    // MARK: Command Handling from GPUI

    func handleCommand(_ raw: String) {
        guard let data = raw.data(using: .utf8),
              let cmd = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let action = cmd["do"] as? String
        else { return }

        let d = UserDefaults.standard
        switch action {
        case "dark":
            break // Appearance handled natively via GPUI Palette

        // ---- Navigation ----
        case "computers":
            if activeId == nil {
                cancelPendingWake()
                screen = .computers
                dialog = nil
            }
        case "settings":
            if activeId == nil {
                cancelPendingWake()
                screen = .settings
                dialog = nil
            }
        case "computer":
            if let address = cmd["address"] as? String, activeId == nil {
                cancelPendingWake()
                screen = .computer(address)
                dialog = nil
            }
        case "back":
            if activeId == nil {
                cancelPendingWake()
                unlocker.cancel()
                screen = .computers
                dialog = nil
            }
        case "about":
            dialog = .about
        case "cancel":
            if session.secondFactor != nil {
                session.disconnect()
            } else {
                dialog = nil
            }
        case "ok":
            handleDialogOk()

        // ---- Nearby & Pairing ----
        case "nearby-look":
            Nearby.shared.look()
        case "pair":
            let prefill = (cmd["address"] as? String) ?? ""
            dialog = .pair(address: prefill, waiting: "", problem: "")
        case "set-relay": ViewerRelay.saveGlobal(RelayConfig.fromJson(cmd))
        case "set-computer-relay": if let a = cmd["address"] as? String, let c = computer(byAddress: a) { let r = RelayConfig.fromJson(cmd); store.update(c.id) { $0.relay = r.isConfigured ? r : nil } }
        case "pair-go", "pair-save":
            handlePairSubmit(address: (cmd["address"] as? String) ?? "", name: (cmd["name"] as? String) ?? "", fingerprint: cmd["fingerprint"] as? String, connectImmediately: action == "pair-go")

        // ---- Connection & Wake ----
        case "connect":
            if let address = cmd["address"] as? String, let c = computer(byAddress: address) {
                connect(computer: c)
            }
        case "retry-mirror":
            if let address = cmd["address"] as? String, let c = computer(byAddress: address) {
                connect(computer: c, mirrorOnce: true)
            }
        case "wake":
            if let address = cmd["address"] as? String, let c = computer(byAddress: address) {
                wakeAndConnect(c)
            }
        case "wake-only":
            if let address = cmd["address"] as? String, let c = computer(byAddress: address), !c.macs.isEmpty {
                let sent = Wake.send(macs: c.macs, lastAddress: c.address)
                showToast(sent > 0 ? "Wake signal sent to \(c.name)." : "Could not send wake signal to \(c.name).")
            }
        case "cancel-connect", "disconnect":
            disconnect()
        case "exit-automated":
            automated = false
            screen = .computers
            overlay.setSessionVisible(false, bare: false)

        // ---- Locked & Second factor ----
        case "unlock":
            let password = (cmd["password"] as? String) ?? ""
            let remember = (cmd["remember"] as? Bool) ?? true
            if !password.isEmpty {
                unlocker.submit(password, keep: remember)
            }
        case "second-factor-go":
            let code = ((cmd["code"] as? String) ?? "").filter(\.isNumber)
            let remember = (cmd["remember"] as? Bool) ?? false
            if code.count == 6 {
                session.answerSecondFactor(code: code, remember: remember)
            }

        // ---- Computer management ----
        case "rename":
            if let address = cmd["address"] as? String,
               let newName = (cmd["name"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines),
               !newName.isEmpty,
               let c = computer(byAddress: address)
            {
                store.update(c.id) { $0.name = newName }
            }
        case "edit-address":
            if let address = cmd["address"] as? String, let c = computer(byAddress: address) {
                dialog = .address(oldAddress: c.address, name: c.name, problem: "")
            }
        case "address-go":
            if case .address(let oldAddress, let name, _) = dialog {
                let normalized = normalizeAddress((cmd["address"] as? String) ?? "")
                if normalized.isEmpty {
                    dialog = .address(oldAddress: oldAddress, name: name, problem: "Enter a hostname or IP address.")
                } else if let c = computer(byAddress: oldAddress) {
                    if let other = computer(byAddress: normalized), other.id != c.id {
                        dialog = .address(oldAddress: oldAddress, name: name, problem: "\(other.name) already uses that address.")
                    } else {
                        store.updateAddress(c.id) { $0.address = normalized }
                        if let err = store.storageError {
                            dialog = .address(oldAddress: oldAddress, name: name, problem: err)
                        } else {
                            if case .computer(let cur) = screen, cur == oldAddress {
                                screen = .computer(normalized)
                            } else if case .problem(let cur, let pName, let kind, let said) = screen, cur == oldAddress {
                                screen = .problem(address: normalized, name: pName, kind: kind, said: said)
                            }
                            dialog = nil
                        }
                    }
                }
            }
        case "forget":
            if let address = cmd["address"] as? String, let c = computer(byAddress: address) {
                dialog = .forget(name: c.name, address: c.address)
            }

        // ---- Global & per-computer Settings ----
        case "start-fullscreen":
            d.set(!d.bool(forKey: Keys.startFullscreen), forKey: Keys.startFullscreen)
        case "choose":
            handleChoice(
                choice: (cmd["choice"] as? String) ?? "",
                index: (cmd["index"] as? Int) ?? 0,
                address: cmd["address"] as? String
            )
        case "toggle":
            handleToggle(flag: (cmd["flag"] as? String) ?? "", address: cmd["address"] as? String)
        case "request-input-monitoring":
            let granted = RawHidMouse.requestListenPermission() || RawHidMouse.hasListenPermission
            if granted {
                inputMonitoringNote = ""
            } else {
                inputMonitoringNote = "Allow remoteman under System Settings → Privacy & Security → Input Monitoring, then reopen remoteman."
                if let u = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent") {
                    NSWorkspace.shared.open(u)
                }
            }
        case "set":
            handleSet(what: (cmd["what"] as? String) ?? "", address: cmd["address"] as? String)

        // ---- Updates ----
        case "update-check":
            updater.check()
        case "update-check-menu":
            DispatchQueue.main.async { [weak self] in self?.updater.checkFromMenu() }
        case "update-install":
            installUpdate()
        case "update-later":
            updater.putAwayNotice()
        case "update-look":
            d.set(!Updater.looks, forKey: Updater.lookKey)
            updater.lookingChanged()
        case "update-auto":
            d.set(!d.bool(forKey: Updater.installKey), forKey: Updater.installKey)

        // ---- In-session actions ----
        case "fullscreen":
            toggleFullScreen()
        case "figures":
            session.showStats.toggle()
        case "place":
            if let rawPlace = cmd["placement"] as? String,
               let placement = ViewerSession.Placement(rawValue: rawPlace),
               placement != activeComputer?.place
            {
                reconnect(placement: placement)
            }
        case "second-display":
            toggleSecondDisplay()
        case "save-thumbnail":
            keepThumbnail()
            session.notice = "Thumbnail saved."
        case "pick":
            if let rawQuality = cmd["quality"] as? String,
               let profile = PictureProfile(rawValue: rawQuality),
               let c = activeComputer
            {
                let hostKey = ViewerSession.key(for: c.address)
                let prev = hasPicture ? session.activeProfile : ViewerPrefs.profile(for: hostKey)
                let gamingActive = gaming.state != .off || gaming.pendingRestore
                let exitGaming = profile == .hevc444 && gamingActive
                if profile != prev || exitGaming {
                    if hasPicture && session.has("configure") {
                        if session.applyPictureProfile(profile, exitGamingMode: exitGaming) {
                            ViewerPrefs.saveProfile(profile, for: hostKey)
                            if exitGaming {
                                gaming = GamingMode()
                                syncGamingModeState()
                                session.notice = "Gaming Mode turned off for HEVC 4:4:4."
                            }
                        } else if !exitGaming {
                            ViewerPrefs.saveProfile(profile, for: hostKey)
                            reconnect(rejoin: true)
                        } else {
                            session.notice = "Could not switch to HEVC 4:4:4."
                        }
                    } else {
                        ViewerPrefs.saveProfile(profile, for: hostKey)
                        reconnect(rejoin: true)
                    }
                }
            }
        case "gaming-mode":
            if hasPicture, session.has("configure") {
                if let problem = gaming.toggle(session, now: ProcessInfo.processInfo.systemUptime) {
                    session.notice = problem
                }
                syncGamingModeState()
            }
        case "match-window":
            if windowFit != nil, followsWindow { reconnect() }
        case "picture-size":
            if let n = cmd["n"] as? Int,
               let c = activeComputer,
               n >= 0, n < ViewerSession.PictureSize.choices.count
            {
                let hostKey = ViewerSession.key(for: c.address)
                let picked = ViewerSession.PictureSize.choices[n]
                if windowFit != nil || picked != ViewerSession.PictureSize.saved(for: hostKey) {
                    picked.save(for: hostKey)
                    reconnect()
                }
            }
        case "adapt":
            if let c = activeComputer {
                let hostKey = ViewerSession.key(for: c.address)
                let next = !ViewerSession.Adapt.saved(for: hostKey)
                session.setAdapt(next)
            }
        case "session-hdr":
            d.set(!ViewerPrefs.hdr, forKey: ViewerPrefs.hdrKey)
        case "session-metalfx":
            VideoRenderer.setMetalFXEnabled(!ViewerPrefs.metalFX)
            session.renderer?.setNeedsRedraw()
            session.renderer2?.setNeedsRedraw()
        case "session-refresh":
            if let full = cmd["full"] as? Bool, full != ViewerPrefs.fullRefresh {
                d.set(full, forKey: ViewerPrefs.fullRefreshKey)
                if windowFit != nil, var display = requested {
                    let screen = overlay.window?.screen
                    display.refresh = capped(DeviceDisplay.current(for: overlay.pictureSize, on: screen,
                        displayScale: DeviceDisplay.panelScale(of: screen), measured: session.refreshMeter.rate)).refresh
                    if session.reconfigure(display: display) {
                        requested = display
                    } else {
                        session.notice = "Could not change the refresh rate."
                    }
                } else {
                    reconnect()
                }
            }
        case "session-bitrate":
            if let bits = cmd["bits"] as? Int {
                session.setBitrateLimit(bits)
            }
        case "session-pointer":
            if let captured = cmd["captured"] as? Bool {
                d.set(captured, forKey: InputSettings.capturedKey)
            }
        case "session-local-pointer":
            d.set(!InputSettings.localPointer, forKey: InputSettings.localPointerKey)
        case "session-pc-keyboard":
            let next = !session.pcKeyboard
            session.pcKeyboard = next
            if next { _ = SystemKeys.askForAccess() }
            systemKeys.refresh()
        case "keys":
            if let keyId = cmd["keys"] as? String {
                sendKeyChord(keyId)
            }
        case "sound":
            session.setSound(!session.soundOn)
        case "volume-mute":
            session.togglePlaybackMute()
        case "volume-set":
            if let level = cmd["level"] as? Double {
                session.setPlaybackVolume(Float(level))
            }
        case "mic":
            session.setMic(!session.micOn)
        case "camera":
            session.setCamera(!session.cameraOn)
        case "clipboard":
            session.setClipboard(!session.clipboardOn)
        case "send-file":
            openFilePanel()
        case "cancel-transfer":
            activeFileCancellations.forEach { $0.cancel() }

        default:
            break
        }

        notifyChanged()
    }

    private func handleDialogOk() {
        guard let current = dialog else { return }
        switch current {
        case .forget(_, let address):
            if let c = computer(byAddress: address), activeId != c.id {
                UnlockStore.forget(c.fingerprint.isEmpty ? c.address : c.fingerprint)
                store.remove(c.id)
                if case .computer(let cur) = screen, cur == c.address {
                    screen = .computers
                }
            }
            dialog = nil
        case .paired(_, let address, _):
            dialog = nil
            if let c = computer(byAddress: address) {
                connect(computer: c)
            }
        default:
            dialog = nil
        }
    }

    private func handlePairSubmit(address rawAddress: String, name rawName: String, fingerprint rawFp: String?, connectImmediately: Bool) {
        let parsed: (address: String, name: String?, fingerprint: String?, relay: RelayConfig?)
        switch ViewerRelay.parsePair(rawAddress: rawAddress, rawFingerprint: rawFp) {
        case .success(let p): parsed = p
        case .failure(let err): dialog = .pair(address: rawAddress, waiting: "", problem: err.message); return
        }
        let normalized = parsed.address.hasPrefix("relay:") ? parsed.address : normalizeAddress(parsed.address)
        let trimmedName = rawName.trimmingCharacters(in: .whitespacesAndNewlines)
        let nearby = Nearby.shared.found.first { $0.address == normalized || $0.address == rawAddress }
        if let existing = computer(byAddress: normalized) {
            store.update(existing.id) { c in
                c.pairOnConnect = true
                if !trimmedName.isEmpty { c.name = trimmedName } else if let n = parsed.name { c.name = n }
                if let f = parsed.fingerprint { c.expect = f }
                if let r = parsed.relay { c.relay = r }
                if let nearby { if !nearby.os.isEmpty { c.os = nearby.os }; if !nearby.macs.isEmpty { c.macs = nearby.macs } }
            }
            dialog = nil
            if connectImmediately, let updated = store[existing.id] { connect(computer: updated) }
            return
        }
        var c = SavedComputer(name: !trimmedName.isEmpty ? trimmedName : (parsed.name ?? nearby?.name ?? defaultNameForAddress(normalized)), address: normalized)
        c.pairOnConnect = true; c.expect = parsed.fingerprint; c.relay = parsed.relay
        if let nearby {
            c.os = nearby.os
            c.macs = nearby.macs
        }
        store.add(c)
        if let err = store.storageError {
            dialog = .pair(address: rawAddress, waiting: "", problem: err)
            return
        }
        dialog = nil
        if connectImmediately {
            connect(computer: c)
        } else {
            showToast("Saved \(c.name).")
        }
    }

    private func handleChoice(choice: String, index: Int, address: String?) {
        let d = UserDefaults.standard
        switch choice {
        case "theme":
            let vals = ["system", "light", "dark"]
            if vals.indices.contains(index) { d.set(vals[index], forKey: Keys.lookTheme) }
        case "backdrop":
            let vals = ["frosted-glass", "subtle", "solid"]
            if vals.indices.contains(index) { d.set(vals[index], forKey: Keys.lookBackdrop) }
        case "accent":
            let vals = ["blue", "mauve", "lavender"]
            if vals.indices.contains(index) { d.set(vals[index], forKey: Keys.lookAccent) }
        case "controls":
            d.set(index == 1 ? "slideIn" : "titleBar", forKey: Keys.windowControls)
            d.set(index == 0, forKey: Keys.windowControlsPinned)
        case "default-quality":
            if PictureProfile.allCases.indices.contains(index) {
                d.set(PictureProfile.allCases[index].rawValue, forKey: ViewerPrefs.qualityKey)
            }
        case "mac-command":
            d.set(index == 0 ? "ctrl" : "super", forKey: InputSettings.commandKey)
        case "mac-control":
            d.set(index == 1 ? "super" : "ctrl", forKey: InputSettings.controlKey)
        case "pointer":
            d.set(index == 1, forKey: InputSettings.capturedKey)
        case "scroll":
            d.set(index == 0, forKey: InputSettings.naturalScrollKey)
        case "scroll-speed":
            let steps = [0.0, 0.25, 0.5, 0.75, 1.0]
            if steps.indices.contains(index) { d.set(steps[index], forKey: InputSettings.scrollSpeedKey) }

        // Per-computer choices
        case "way-in":
            if let address, let c = computer(byAddress: address) {
                store.update(c.id) { $0.wayIn = index == 1 ? "attach" : "" }
            }
        case "placement":
            if let address, let c = computer(byAddress: address), ViewerSession.Placement.allCases.indices.contains(index) {
                store.update(c.id) { $0.place = ViewerSession.Placement.allCases[index] }
            }
        case "size":
            if let address, ViewerSession.PictureSize.choices.indices.contains(index) {
                ViewerSession.PictureSize.choices[index].save(for: ViewerSession.key(for: address))
            }
        case "side":
            if let address, ViewerSession.SecondSide.allCases.indices.contains(index) {
                ViewerSession.SecondSide.allCases[index].save(for: ViewerSession.key(for: address))
            }
        case "quality":
            if let address {
                let hostKey = ViewerSession.key(for: address)
                if index == 0 {
                    ViewerPrefs.saveProfile(nil, for: hostKey)
                } else if PictureProfile.allCases.indices.contains(index - 1) {
                    ViewerPrefs.saveProfile(PictureProfile.allCases[index - 1], for: hostKey)
                }
            }
        case "bitrate":
            if let address, ViewerSession.BitrateCap.choices.indices.contains(index) {
                ViewerSession.BitrateCap.save(ViewerSession.BitrateCap.choices[index], for: ViewerSession.key(for: address))
            }
        case "mac-screen":
            if let address, let c = computer(byAddress: address) {
                let screens = NSScreen.screens.map(\.localizedName)
                let chosen = index > 0 && index - 1 < screens.count ? screens[index - 1] : ""
                store.update(c.id) { $0.screen = chosen }
            }
        case "touch-id":
            if let address, let c = computer(byAddress: address) {
                let vals = ["", "always", "never"]
                if vals.indices.contains(index) {
                    store.update(c.id) { $0.auth = vals[index] }
                }
            }
        default:
            break
        }
    }

    private func handleToggle(flag: String, address: String?) {
        let d = UserDefaults.standard
        if let address, !address.isEmpty {
            let hostKey = ViewerSession.key(for: address)
            switch flag {
            case "sound":
                let cur = d.object(forKey: Keys.soundForHostPrefix + hostKey) as? Bool ?? ViewerPrefs.soundDefault
                d.set(!cur, forKey: Keys.soundForHostPrefix + hostKey)
            case "clipboard":
                let cur = d.object(forKey: Keys.clipboardForHostPrefix + hostKey) as? Bool ?? ViewerPrefs.clipboardDefault
                d.set(!cur, forKey: Keys.clipboardForHostPrefix + hostKey)
            default:
                break
            }
            return
        }
        switch flag {
        case "show-figures":
            d.set(!d.bool(forKey: Keys.showFigures), forKey: Keys.showFigures)
        case "match-refresh":
            d.set(!ViewerPrefs.fullRefresh, forKey: ViewerPrefs.fullRefreshKey)
        case "hdr":
            d.set(!ViewerPrefs.hdr, forKey: ViewerPrefs.hdrKey)
        case "metalfx":
            VideoRenderer.setMetalFXEnabled(!ViewerPrefs.metalFX)
            session.renderer?.setNeedsRedraw()
            session.renderer2?.setNeedsRedraw()
        case "shortcuts":
            let next = !d.bool(forKey: SystemKeys.settingKey)
            let granted = next && SystemKeys.askForAccess()
            d.set(granted, forKey: SystemKeys.settingKey)
            shortcutsNote = (next && !granted)
                ? "Allow remoteman under System Settings, Privacy & Security, Accessibility, then turn this on again."
                : ""
            systemKeys.refresh()
        case "right-altgr":
            d.set(!InputSettings.rightCommandAltGr, forKey: InputSettings.rightCommandKey)
        case "local-pointer":
            d.set(!InputSettings.localPointer, forKey: InputSettings.localPointerKey)
        case "pinch-zooms":
            d.set(!InputSettings.pinchZooms, forKey: InputSettings.pinchZoomsKey)
        case "sound":
            d.set(!ViewerPrefs.soundDefault, forKey: ViewerPrefs.soundDefaultKey)
        case "remember-media":
            d.set(!ViewerPrefs.rememberMedia, forKey: ViewerPrefs.rememberMediaKey)
        case "clipboard":
            d.set(!ViewerPrefs.clipboardDefault, forKey: ViewerPrefs.clipboardDefaultKey)
        case "require-auth":
            d.set(!ViewerPrefs.requireAuth, forKey: ViewerPrefs.requireAuthKey)
        default:
            break
        }
    }

    private func handleSet(what: String, address: String?) {
        guard let address, let c = computer(byAddress: address) else { return }
        switch what {
        case "wake":
            if !c.macs.isEmpty {
                store.update(c.id) { $0.wake.toggle() }
            }
        case "pc-keyboard":
            let key = InputSettings.windowsKeyboardKey(ViewerSession.key(for: c.address))
            let next = !UserDefaults.standard.bool(forKey: key)
            UserDefaults.standard.set(next, forKey: key)
            if next { _ = SystemKeys.askForAccess() }
            systemKeys.refresh()
        default:
            break
        }
    }

    private func sendKeyChord(_ id: String) {
        let chords: [String: [UInt16]] = [
            "mac-tab": [0xE3, 0x2B],
            "mac-spotlight": [0xE3, 0x2C],
            "mac-quit": [0xE3, 0x14],
            "mac-force-quit": [0xE2, 0xE3, 0x29],
            "mac-lock": [0xE0, 0xE3, 0x14],
            "ctrl-alt-del": [0xE0, 0xE2, 0x4C],
            "win": [0xE3],
            "alt-tab": [0xE2, 0x2B],
            "alt-f4": [0xE2, 0x3D],
            "win-l": [0xE3, 0x0F],
            "print": [0x46],
        ]
        if let usages = chords[id] {
            session.chord(usages)
        }
    }
}
