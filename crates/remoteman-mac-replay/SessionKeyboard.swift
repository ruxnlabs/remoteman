import AppKit
import Combine

/// One event tap belongs to the video view receiving keyboard input, including display 1.
final class SessionKeyboard: NSObject {
    private let session: ViewerSession
    private let keys = SystemKeys()
    private weak var owner: ViewerView?
    private var subscriptions = Set<AnyCancellable>()
    private var menuDepth = 0
    private var ended = false

    init(_ session: ViewerSession) {
        self.session = session
        super.init()
        keys.active = { [weak self] in
            guard let self, let owner = self.owner else { return false }
            return self.fullscreenPicture === owner
        }
        keys.everyKey = { [weak self] in self?.pcKeyboard == true }
        keys.staysLocal = { event in
            guard let key = NSEvent(cgEvent: event) else { return false }
            return Self.localShortcut(key) != nil
        }
        keys.send = { [weak self] usage, down in
            guard let self, let owner = self.owner else { return }
            self.session.aim(owner.index)
            self.session.hardKey(usage, down: down)
        }
        let nc = NotificationCenter.default
        for name in [NSWindow.didBecomeKeyNotification, NSWindow.didEnterFullScreenNotification,
                     NSWindow.didEndSheetNotification, NSApplication.didBecomeActiveNotification] {
            nc.addObserver(self, selector: #selector(focusChanged(_:)), name: name, object: nil)
        }
        for name in [NSWindow.didResignKeyNotification, NSWindow.willBeginSheetNotification,
                     NSWindow.willExitFullScreenNotification, NSWindow.willCloseNotification,
                     NSApplication.willResignActiveNotification] {
            nc.addObserver(self, selector: #selector(windowLeaving(_:)), name: name, object: nil)
        }
        nc.addObserver(self, selector: #selector(menuOpened(_:)), name: NSMenu.didBeginTrackingNotification, object: nil)
        nc.addObserver(self, selector: #selector(menuClosed(_:)), name: NSMenu.didEndTrackingNotification, object: nil)
        // Published sends before assignment, so releases still use the previous input permission.
        Publishers.CombineLatest3(session.$features, session.$viewOnly, session.$interactionActive)
            .map { $0.contains("input") && !$1 && $2 }.removeDuplicates()
            .sink { [weak self] allowed in
                if allowed { self?.refreshSoon() } else { self?.releaseFocusedInput() }
            }.store(in: &subscriptions)
        session.$secondOn.removeDuplicates().sink { [weak self] on in
            if on { self?.refreshSoon() }
            else if self?.focusedPicture?.index == 1 { self?.releaseFocusedInput() }
        }.store(in: &subscriptions)
    }

    enum LocalShortcut { case settings, fullscreen }

    static func localShortcut(_ event: NSEvent) -> LocalShortcut? {
        let mods = event.modifierFlags.intersection([.command, .option, .control, .shift])
        if mods == .command, event.charactersIgnoringModifiers == "," { return .settings }
        if mods == [.control, .command], event.charactersIgnoringModifiers?.lowercased() == "f" || event.keyCode == 3 {
            return .fullscreen
        }
        return nil
    }

    private var pcKeyboard: Bool {
        guard let input = session.input else { return false }
        return input.host.os != "macos" && session.pcKeyboard
    }

    private var focusedPicture: ViewerView? {
        guard let view = NSApp.keyWindow?.firstResponder as? ViewerView, view.session === session else { return nil }
        return view
    }

    private var fullscreenPicture: ViewerView? {
        guard !ended, NSApp.isActive, allowsLocalShortcutRouting,
              case .streaming = session.state, session.input != nil,
              let view = focusedPicture, !view.isHiddenOrHasHiddenAncestor,
              let window = view.window, window.isKeyWindow, window.attachedSheet == nil,
              window.styleMask.contains(.fullScreen), view.index == 0 || session.secondOn else { return nil }
        return view
    }

    var allowsLocalShortcutRouting: Bool {
        NSApp.modalWindow == nil && menuDepth == 0 && RunLoop.main.currentMode != .eventTracking
    }

    func attach(_ view: ViewerView) {
        view.keyboardFocusChanged = { [weak self, weak view] focused in
            guard let self else { return }
            if focused { self.refreshSoon() }
            else if let view, self.owner === view { self.suspend() }
        }
    }

    private func refreshSoon() {
        DispatchQueue.main.async { [weak self] in self?.refresh() }
    }

    func refresh() {
        let view = fullscreenPicture
        if owner !== view { suspend() }
        guard let view, SystemKeys.wanted || pcKeyboard else { suspend(); return }
        owner = view
        keys.refresh(eligible: true)
    }

    func suspend() {
        keys.stop()
        owner = nil
    }

    private func releaseFocusedInput() {
        suspend()
        focusedPicture?.releaseInput()
    }

    @objc private func focusChanged(_ note: Notification) { refreshSoon() }

    @objc private func windowLeaving(_ note: Notification) {
        if note.name == NSApplication.willResignActiveNotification { releaseFocusedInput() }
        else if let window = note.object as? NSWindow, owner?.window === window { suspend() }
    }

    @objc private func menuOpened(_ note: Notification) {
        menuDepth += 1
        releaseFocusedInput()
    }

    @objc private func menuClosed(_ note: Notification) {
        menuDepth = max(0, menuDepth - 1)
        refreshSoon()
    }

    func end() {
        ended = true
        releaseFocusedInput()
        subscriptions.removeAll()
        NotificationCenter.default.removeObserver(self)
    }
}
