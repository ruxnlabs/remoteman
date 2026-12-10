import AppKit

// Keep a normal menu action for keyboard navigation and a separate hit target for each control.
private final class WindowMenuItem: NSMenuItem {
    weak var targetWindow: NSWindow?
    private let nameButton = NSButton()
    private let closeButton = NSButton()
    private let minimizeButton = NSButton()
    private let fullScreenButton = NSButton()
    private enum AfterFullScreen { case focus, minimize }
    private var afterFullScreen: AfterFullScreen?
    private var changingFullScreen = false

    init(window: NSWindow, name: String) {
        self.targetWindow = window
        super.init(title: name, action: nil, keyEquivalent: "")
        target = self
        action = #selector(raiseWindow)

        let row = NSView(frame: NSRect(x: 0, y: 0, width: 312, height: 32))
        row.autoresizingMask = [.width]
        let buttons = NSStackView()
        buttons.translatesAutoresizingMaskIntoConstraints = false
        buttons.distribution = .fill
        buttons.spacing = 2
        row.addSubview(buttons)
        NSLayoutConstraint.activate([
            buttons.leadingAnchor.constraint(equalTo: row.leadingAnchor, constant: 7),
            buttons.trailingAnchor.constraint(equalTo: row.trailingAnchor, constant: -7),
            buttons.centerYAnchor.constraint(equalTo: row.centerYAnchor),
        ])
        for button in [nameButton, minimizeButton, fullScreenButton, closeButton] {
            button.bezelStyle = .accessoryBarAction
            button.showsBorderOnlyWhileMouseInside = true
            button.target = self
            buttons.addArrangedSubview(button)
            button.heightAnchor.constraint(equalToConstant: 27).isActive = true
            if button !== nameButton {
                button.imagePosition = .imageOnly
                button.contentTintColor = .labelColor
                button.widthAnchor.constraint(equalToConstant: 28).isActive = true
            }
        }
        nameButton.alignment = .left
        nameButton.font = NSFont.menuFont(ofSize: 0)
        nameButton.lineBreakMode = .byTruncatingTail
        nameButton.setContentHuggingPriority(.defaultLow, for: .horizontal)
        nameButton.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        nameButton.action = #selector(raiseWindow)
        closeButton.action = #selector(closeWindow)
        minimizeButton.action = #selector(minimizeWindow)
        fullScreenButton.action = #selector(toggleFullScreen)
        view = row
        refresh()
        for name in [NSWindow.willEnterFullScreenNotification, NSWindow.willExitFullScreenNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(startedFullScreenTransition), name: name, object: window)
        }
        for notification in [NSWindow.didEnterFullScreenNotification, NSWindow.didExitFullScreenNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(finishedFullScreenTransition),
                                                   name: notification, object: window)
        }
    }

    required init(coder: NSCoder) { fatalError("WindowMenuItem is created in code") }

    func refresh() {
        guard let window = targetWindow else { return }
        let full = window.styleMask.contains(.fullScreen)
        nameButton.title = title
        nameButton.setAccessibilityLabel(title)
        func icon(_ button: NSButton, _ symbol: String, _ label: String) {
            button.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)
            button.setAccessibilityLabel(label)
            button.toolTip = label
        }
        icon(closeButton, "xmark.circle", viewerText("Close \(title)", "\(title) schließen"))
        icon(minimizeButton, "minus.circle", viewerText("Minimize \(title)", "\(title) minimieren"))
        icon(fullScreenButton, full ? "arrow.down.right.and.arrow.up.left.circle" : "arrow.up.left.and.arrow.down.right.circle",
             full ? viewerText("Exit Full Screen for \(title)", "\(title): Vollbild verlassen")
                  : viewerText("Enter Full Screen for \(title)", "\(title): Vollbild öffnen"))
        minimizeButton.isEnabled = !window.isMiniaturized
    }

    private func perform(_ action: @escaping (NSWindow) -> Void) {
        menu?.cancelTracking()
        DispatchQueue.main.async { [weak window = targetWindow] in
            if let window { action(window) }
        }
    }

    @objc private func raiseWindow() { perform { ViewerWindows.shared.show($0) } }

    @objc private func closeWindow() {
        perform { $0.performClose(nil) }
    }

    @objc private func minimizeWindow() {
        perform { _ in self.requestMinimize() }
    }

    func requestMinimize() {
        guard let window = targetWindow, !window.isMiniaturized else { return }
        afterFullScreen = .minimize
        guard !changingFullScreen else { return }
        if window.styleMask.contains(.fullScreen) {
            window.toggleFullScreen(nil)
        } else {
            afterFullScreen = nil
            window.miniaturize(nil)
        }
    }

    @objc private func startedFullScreenTransition() { changingFullScreen = true }

    @objc private func finishedFullScreenTransition() {
        changingFullScreen = false
        guard let action = afterFullScreen else { return }
        afterFullScreen = nil
        DispatchQueue.main.async { [weak window = targetWindow] in
            guard let window else { return }
            switch action {
            case .focus:
                // AppKit can leave the library key on the Space we just left.
                let key = NSApp.keyWindow
                if NSApp.isActive && window.isOnActiveSpace &&
                    (key?.isOnActiveSpace != true || (window.styleMask.contains(.fullScreen) && key === ViewerWindows.shared.launcher)) {
                    window.makeKeyAndOrderFront(nil)
                }
            case .minimize:
                self.requestMinimize()
            }
        }
    }

    @objc private func toggleFullScreen() {
        perform { _ in self.requestToggleFullScreen() }
    }

    func requestToggleFullScreen() {
        guard let window = targetWindow, !changingFullScreen else { return }
        afterFullScreen = .focus
        ViewerWindows.shared.show(window)
        window.toggleFullScreen(nil)
    }
}

// GPUI owns each window. AppKit keeps weak references for menu actions, including
// while the library is ordered out or a session is minimized in another Space.
private final class ViewerWindows: NSObject, NSMenuDelegate {
    static let shared = ViewerWindows()
    weak var launcher: NSWindow?
    private var sessions: [UnsafeRawPointer: WindowMenuItem] = [:]
    private weak var settingsOrigin: NSWindow?
    private var statusItem: NSStatusItem?
    private let menu = NSMenu()
    private var launcherItem: WindowMenuItem?

    func install(launcher: NSWindow) {
        if self.launcher !== launcher {
            let center = NotificationCenter.default
            if let previous = self.launcher { center.removeObserver(self, name: nil, object: previous) }
            for name in [NSWindow.didBecomeMainNotification, NSWindow.didResignMainNotification,
                         NSWindow.didExitFullScreenNotification, NSWindow.didEndSheetNotification] {
                center.addObserver(self, selector: #selector(launcherStateChanged(_:)), name: name, object: launcher)
            }
            if let launcherItem { menu.removeItem(launcherItem) }
            let item = WindowMenuItem(window: launcher, name: "Remoteman")
            menu.insertItem(item, at: sessions.count)
            launcherItem = item
        }
        self.launcher = launcher
        configureLauncherChrome(launcher)
        launcher.tabbingMode = .disallowed
        configureLauncherMinimize(launcher)
        guard statusItem == nil else { return }
        let status = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        statusItem = status
        status.button?.image = Self.icon()
        status.button?.setAccessibilityLabel("Remoteman Viewer")
        menu.addItem(.separator())
        let closeAll = menu.addItem(withTitle: viewerText("Close All", "Alle schließen"), action: #selector(NSApplication.terminate(_:)), keyEquivalent: "")
        closeAll.target = NSApp
        menu.delegate = self
        status.menu = menu
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.items.last?.title = viewerText("Close All", "Alle schließen")
        for case let item as WindowMenuItem in menu.items { item.refresh() }
    }

    @objc private func launcherStateChanged(_ note: Notification) {
        guard let window = note.object as? NSWindow else { return }
        configureLauncherMinimize(window)
    }

    private func configureLauncherMinimize(_ window: NSWindow) {
        guard window.styleMask.contains(.miniaturizable), !window.styleMask.contains(.fullScreen),
              window.attachedSheet == nil, let button = window.standardWindowButton(.miniaturizeButton) else { return }
        // Keep the AppKit control pointed at its own window while a session is main.
        button.target = window
        button.action = #selector(NSWindow.miniaturize(_:))
        button.isEnabled = true
    }

    func setSession(_ handle: UnsafeRawPointer, window: NSWindow, name: String) {
        if let item = sessions[handle] {
            item.title = name
            return
        }
        let item = WindowMenuItem(window: window, name: name)
        window.tabbingMode = .disallowed
        menu.insertItem(item, at: sessions.count)
        sessions[handle] = item
    }

    fileprivate func item(for window: NSWindow) -> WindowMenuItem? {
        sessions.values.first { $0.targetWindow === window }
    }

    func removeSession(_ handle: UnsafeRawPointer) {
        guard let item = sessions.removeValue(forKey: handle) else { return }
        menu.removeItem(item)
        if settingsOrigin === item.targetWindow { settingsOrigin = nil }
        if sessions.isEmpty, NSApp.isActive, item.targetWindow?.isKeyWindow == true {
            showLauncher()
        }
    }

    private func owns(_ window: NSWindow) -> Bool {
        sessions.values.contains { $0.targetWindow === window } || isLiveSessionWindow(window)
    }

    func openSettings() {
        guard let launcher else { return }
        if let source = NSApp.keyWindow, source !== launcher {
            settingsOrigin = owns(source) ? source : nil
        }
        show(launcher)
    }

    func closeSettings() {
        let origin = settingsOrigin
        settingsOrigin = nil
        if let origin, owns(origin) { show(origin) }
    }

    @objc func showLauncher() { show(launcher) }

    func showSession(_ handle: UnsafeRawPointer) { show(sessions[handle]?.targetWindow) }

    fileprivate func show(_ window: NSWindow?) {
        guard let window else { return }
        NSApp.activate(ignoringOtherApps: true)
        if window.isMiniaturized { window.deminiaturize(nil) }
        window.makeKeyAndOrderFront(nil)
    }

    // The leaning monitor and stand from the Remoteman app icon.
    private static func icon() -> NSImage {
        let image = NSImage(size: NSSize(width: 20, height: 18), flipped: false) { canvas in
            NSColor.black.setStroke()
            let mark = NSBezierPath(roundedRect: NSRect(x: 0, y: 3.5, width: 14, height: 9.5), xRadius: 2.2, yRadius: 2.2)
            mark.move(to: NSPoint(x: 3.5, y: 0))
            mark.line(to: NSPoint(x: 9.5, y: 0))
            mark.transform(using: AffineTransform(m11: 1, m12: 0, m21: tan(14 * .pi / 180), m22: 1, tX: 0, tY: 0))
            mark.lineWidth = 1.5
            mark.lineCapStyle = .round
            // Center the visible, tilted path, including the stroke, inside the template.
            let ink = mark.bounds.insetBy(dx: -mark.lineWidth / 2, dy: -mark.lineWidth / 2)
            mark.transform(using: AffineTransform(translationByX: canvas.midX - ink.midX, byY: canvas.midY - ink.midY))
            mark.stroke()
            return true
        }
        image.isTemplate = true
        return image
    }
}

func minimizeSessionWindow(_ window: NSWindow) { ViewerWindows.shared.item(for: window)?.requestMinimize() }

func toggleSessionFullScreen(_ window: NSWindow) { ViewerWindows.shared.item(for: window)?.requestToggleFullScreen() }

@_cdecl("rm_launcher_window")
public func registerLauncherWindow(_ raw: UnsafeRawPointer) {
    if let window = Unmanaged<NSView>.fromOpaque(raw).takeUnretainedValue().window {
        ViewerWindows.shared.install(launcher: window)
    }
}

@_cdecl("rm_session_window")
public func registerSessionWindow(_ raw: UnsafeRawPointer, _ name: UnsafePointer<CChar>) {
    if let window = Unmanaged<NSView>.fromOpaque(raw).takeUnretainedValue().window {
        ViewerWindows.shared.setSession(raw, window: window, name: String(cString: name))
    }
}

@_cdecl("rm_enter_session_fullscreen")
public func enterSessionFullScreen(_ raw: UnsafeRawPointer) {
    guard let window = Unmanaged<NSView>.fromOpaque(raw).takeUnretainedValue().window,
          !window.styleMask.contains(.fullScreen) else { return }
    toggleSessionFullScreen(window)
}

@_cdecl("rm_remove_session_window")
public func removeSessionWindow(_ handle: UnsafeRawPointer) { ViewerWindows.shared.removeSession(handle) }

@_cdecl("rm_show_launcher")
public func showLauncherWindow() { ViewerWindows.shared.showLauncher() }

@_cdecl("rm_hide_launcher")
public func hideLauncherWindow() { ViewerWindows.shared.launcher?.orderOut(nil) }

@_cdecl("rm_show_session")
public func showSessionWindow(_ handle: UnsafeRawPointer) { ViewerWindows.shared.showSession(handle) }

@_cdecl("rm_open_settings_window")
public func openSettingsWindow() { ViewerWindows.shared.openSettings() }

@_cdecl("rm_back_from_settings")
public func backFromSettings() { ViewerWindows.shared.closeSettings() }
