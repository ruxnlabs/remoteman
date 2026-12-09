// GPUI owns the window and session navigation. All functions below run on the AppKit thread.
import AppKit
import Combine
import LocalAuthentication
import SwiftUI

private var store: ComputerStore!
private var live: LiveWindow?

private func view(_ raw: UnsafeRawPointer) -> NSView { Unmanaged<NSView>.fromOpaque(raw).takeUnretainedValue() }
private func json<T: Encodable>(_ value: T) -> UnsafeMutablePointer<CChar>? {
    guard let data = try? JSONEncoder().encode(value) else { return nil }
    return strdup(String(decoding: data, as: UTF8.self))
}

@_cdecl("rm_library_init")
public func libraryInit(_ state: UnsafePointer<CChar>?) {
    if let state { ViewerSession.stateOverride = String(cString: state) }
    else { UserDefaults.standard.addSuite(named: "com.xnixy.remoteman.viewer") }
    settingsInit()
    store = ComputerStore()
}

@_cdecl("rm_prefer_420")
public func prefer420() -> Bool { globalPictureProfile() == .latency }
@_cdecl("rm_set_420")
public func set420(_ lowLatency: Bool) {
    if let error = settingsWrite(MacPictureProfile.key, lowLatency ? "latency" : "desktop") { free(error) }
}

private struct SessionStatus: Encodable {
    var phase: String
    var message: String
    var name: String? = nil
    var pairingCode: String? = nil
    var secondFactor: Int? = nil
    var problem: String? = nil
    var pairedFingerprint: String? = nil
    var disconnectRequested: Bool = false
}

private final class FiguresLabel: NSTextField {
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

private final class SessionMenuItem: NSMenuItem {
    private var perform: (() -> Void)?

    convenience init(_ title: String, enabled: Bool = true, checked: Bool? = nil, perform: @escaping () -> Void) {
        self.init(title: title, action: #selector(selected), keyEquivalent: "")
        self.perform = perform
        target = self
        isEnabled = enabled
        if let checked { state = checked ? .on : .off }
    }

    @objc private func selected() { perform?() }
}

private extension NSMenu {
    func choices(_ title: String, enabled: Bool) -> NSMenu {
        let item = addItem(withTitle: title, action: nil, keyEquivalent: "")
        let menu = NSMenu()
        menu.autoenablesItems = false
        item.submenu = menu
        item.isEnabled = enabled
        return menu
    }
}

private struct LiveCapsule: View {
    weak var owner: LiveWindow?
    let name: String
    let caption: String
    let fullScreen: Bool

    var body: some View {
        SessionCapsule(window: owner?.picture.window, fullScreen: fullScreen, name: name,
                       caption: caption, nameWidth: 140) {
            menu("Anzeige", "display", 0)
            menu("Bild", "circle.lefthalf.filled", 1)
            menu("Eingabe", "keyboard", 2)
            if let session = owner?.session {
                CapsuleMicrophone(session: session)
                CapsuleSoundButton(session: session) { [weak owner] anchor in owner?.showVolume(under: anchor) }
            }
            menu("Teilen", "square.and.arrow.up", 3)
            BarDivider()
            ControlButton(symbol: "power", name: "Trennen", kind: .capsule) { _ in
                owner?.disconnectRequested = true
            }
        }
        .fixedSize()
    }

    private func menu(_ label: String, _ symbol: String, _ category: Int32) -> some View {
        ControlButton(symbol: symbol, name: label, word: label, kind: .capsule) { anchor in
            // Leave the button handler before entering AppKit's nested menu loop.
            RunLoop.main.perform(inModes: [.default]) { [weak owner, weak anchor] in
                guard let anchor else { return }
                owner?.options(category, under: anchor)
            }
        }
    }
}

private struct CapsuleMicrophone: View {
    @ObservedObject var session: ViewerSession

    var body: some View {
        let enabled = session.has("mic")
        let label = enabled ? (session.micOn ? "Mikrofon ausschalten" : "Mikrofon einschalten")
                            : "Mikrofon vom Host nicht freigegeben"
        ControlButton(symbol: session.micOn ? "mic.fill" : "mic.slash", name: label, kind: .capsule,
                      on: session.micOn, enabled: enabled, unavailableHint: label) { _ in session.setMic(!session.micOn) }
            .accessibilityValue(session.micOn ? "Ein" : "Aus")
    }
}

private struct CapsuleSoundButton: View {
    @ObservedObject var session: ViewerSession
    let open: (NSView) -> Void

    var body: some View {
        let volume = session.volumeMuted ? 0 : session.volumeLevel
        let symbol = volume == 0 ? "speaker.slash" : volume < 0.34 ? "speaker.wave.1" : volume < 0.67 ? "speaker.wave.2" : "speaker.wave.3"
        ControlButton(symbol: symbol, name: session.usesLocalVolume ? "Wiedergabelautstärke" : "Systemlautstärke", kind: .capsule, enabled: session.volumeAvailable,
                      unavailableHint: session.has("output_volume") ? "Systemlautstärke zurzeit nicht verfügbar." : "Die Systemlautstärke benötigt einen aktualisierten Host mit Ton- und Eingabefreigabe.") { anchor in
            if let anchor { open(anchor) }
        }
        .accessibilityValue(Text(volume, format: .percent.precision(.fractionLength(0))))
    }
}

private struct SessionVolumeControls: View {
    @ObservedObject var session: ViewerSession

    var body: some View {
        HStack(spacing: 8) {
            Button(action: session.togglePlaybackMute) {
                Label(session.volumeMuted ? "Ton einschalten" : "Stummschalten",
                      systemImage: session.volumeMuted ? "speaker.wave.2.fill" : "speaker.slash.fill")
                    .labelStyle(.iconOnly)
                    .frame(width: 26, height: 26)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            Slider(value: Binding(get: { min(session.volumeMaximum, session.volumeLevel) }, set: session.setPlaybackVolume), in: 0...session.volumeMaximum)
                .frame(width: 108)
                .accessibilityLabel(session.usesLocalVolume ? "Wiedergabelautstärke" : "Systemlautstärke")
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 4)
        .fixedSize()
        .disabled(!session.volumeAvailable)
    }
}

private final class CapsuleHost: NSHostingView<LiveCapsule> {
    var interactive = false

    func containsControl(at windowPoint: NSPoint) -> Bool {
        guard interactive else { return false }
        let radius = bounds.height / 2
        return NSBezierPath(roundedRect: bounds, xRadius: radius, yRadius: radius).contains(convert(windowPoint, from: nil))
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        guard let parent = superview, containsControl(at: parent.convert(point, to: nil)) else { return nil }
        return super.hitTest(point)
    }

    override func resetCursorRects() { addCursorRect(bounds, cursor: .arrow) }
}

private struct SessionChrome {
    let transparent: Bool
    let visibility: NSWindow.TitleVisibility
    let fullSize: Bool
    let buttons: [(NSWindow.ButtonType, Bool)]

    init(_ window: NSWindow) {
        transparent = window.titlebarAppearsTransparent
        visibility = window.titleVisibility
        fullSize = window.styleMask.contains(.fullSizeContentView)
        buttons = [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton].compactMap { type in
            window.standardWindowButton(type).map { (type, $0.isHidden) }
        }
    }

    func apply(to window: NSWindow, session: Bool) {
        let needsFullSize = session || fullSize
        if window.styleMask.contains(.fullSizeContentView) != needsFullSize {
            if needsFullSize { window.styleMask.insert(.fullSizeContentView) }
            else { window.styleMask.remove(.fullSizeContentView) }
        }
        window.titleVisibility = session ? .hidden : visibility
        window.titlebarAppearsTransparent = session || transparent
        for (type, hidden) in buttons { window.standardWindowButton(type)?.isHidden = session || hidden }
    }
}

private final class LiveWindow: NSObject, NSPopoverDelegate {
    let session = ViewerSession()
    let picture: ViewerView
    let keyboard: SessionKeyboard
    let computer: SavedComputer
    private var displayName: String { store[computer.id]?.name ?? computer.name }
    var profile: MacPictureProfile
    var profileRevision: UInt64
    let clip = VideoClip()
    let figures = FiguresLabel(labelWithString: "")
    let transferLabel = FiguresLabel(labelWithString: "")
    private lazy var fileQueue = SessionFileQueue(session)
    private weak var filePanel: NSOpenPanel?
    private var lastTransfer: Transfer?
    private var transferChangedAt = Date.distantPast
    private lazy var capsule = CapsuleHost(rootView: LiveCapsule(owner: self, name: displayName, caption: "", fullScreen: false))
    private var capsuleTop: NSLayoutConstraint!
    private var dwell: Timer?
    private var chrome: SessionChrome?
    private var savedPresentation: NSApplication.PresentationOptions?
    private var leavingFullScreen = false
    private var controlsVisible = false
    private var controlsFocused = false
    fileprivate var disconnectRequested = false
    var eventMonitor: Any?
    var edgeTracking: NSTrackingArea?
    weak var activeMenu: NSMenu?
    private var volumePopover: NSPopover?
    var localShortcutCodes: Set<UInt16> = []
    weak var hostView: NSView?
    var failure: String?
    var started: Date?
    var stateObserver: AnyCancellable?
    private var pairingObserver: AnyCancellable?
    private var sawPairingChallenge = false
    private var pairedFingerprint: String?
    var secondDisplay: SecondDisplay?
    var appliedPictureSize = ViewerSession.PictureSize.window
    var pendingSize: ViewerSession.Display?
    var pendingSince = Date()
    var prompt: NSAlert?
    private var unlockAuthorization: LAContext?
    private var unlockPeer: HostUnlockKey?
    var ended = false

    init(view: NSView, computer: SavedComputer) throws {
        guard let parent = view.superview, let window = view.window, let renderer = session.renderer else {
            throw BitstreamError("GPUI-Fenster oder Metal-Gerät nicht verfügbar.")
        }
        self.computer = computer
        profile = computerProfile(computer) ?? globalPictureProfile()
        profileRevision = readSettingsRevision()
        hostView = view
        renderer.layer.maximumDrawableCount = 2
        picture = ViewerView(session: session)
        keyboard = SessionKeyboard(session)
        super.init()
        keyboard.attach(picture)
        clip.files = fileQueue
        clip.translatesAutoresizingMaskIntoConstraints = false
        clip.wantsLayer = true
        clip.layer?.masksToBounds = true
        clip.clipsToBounds = true
        clip.isHidden = true
        parent.addSubview(clip, positioned: .above, relativeTo: view)
        picture.translatesAutoresizingMaskIntoConstraints = false
        clip.addSubview(picture)
        for label in [figures, transferLabel] {
            label.translatesAutoresizingMaskIntoConstraints = false
            label.textColor = .white
            label.drawsBackground = true
            label.backgroundColor = NSColor.black.withAlphaComponent(0.78)
            label.lineBreakMode = .byTruncatingMiddle
            label.maximumNumberOfLines = 1
            label.isHidden = true
            clip.addSubview(label, positioned: .above, relativeTo: picture)
        }
        figures.font = .monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        transferLabel.font = .systemFont(ofSize: 13, weight: .medium)
        session.showStats = UserDefaults.standard.bool(forKey: "showFiguresAtStart")
        capsule.safeAreaRegions = []
        capsule.translatesAutoresizingMaskIntoConstraints = false
        capsule.isHidden = true
        clip.addSubview(capsule, positioned: .above, relativeTo: nil)
        capsuleTop = capsule.topAnchor.constraint(equalTo: clip.topAnchor, constant: 10)
        NSLayoutConstraint.activate([
            capsuleTop, capsule.centerXAnchor.constraint(equalTo: clip.centerXAnchor),
            clip.topAnchor.constraint(equalTo: parent.topAnchor),
            picture.topAnchor.constraint(equalTo: clip.topAnchor),
            clip.bottomAnchor.constraint(equalTo: parent.bottomAnchor),
            clip.leadingAnchor.constraint(equalTo: parent.leadingAnchor),
            clip.trailingAnchor.constraint(equalTo: parent.trailingAnchor),
            picture.bottomAnchor.constraint(equalTo: clip.bottomAnchor),
            picture.leadingAnchor.constraint(equalTo: clip.leadingAnchor),
            picture.trailingAnchor.constraint(equalTo: clip.trailingAnchor),
            figures.leadingAnchor.constraint(equalTo: clip.leadingAnchor, constant: 12),
            figures.topAnchor.constraint(equalTo: clip.topAnchor, constant: 10),
            figures.trailingAnchor.constraint(lessThanOrEqualTo: clip.trailingAnchor, constant: -12),
            transferLabel.centerXAnchor.constraint(equalTo: clip.centerXAnchor),
            transferLabel.bottomAnchor.constraint(equalTo: clip.bottomAnchor, constant: -12),
            transferLabel.widthAnchor.constraint(lessThanOrEqualTo: clip.widthAnchor, constant: -24),
        ])
        let tracking = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                      owner: self, userInfo: nil)
        view.addTrackingArea(tracking)
        edgeTracking = tracking
        NotificationCenter.default.addObserver(self, selector: #selector(windowResigned(_:)),
                                               name: NSWindow.didResignKeyNotification, object: window)
        for name in [NSWindow.didEnterFullScreenNotification, NSWindow.didExitFullScreenNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(modeChanged), name: name, object: window)
        }
        for name in [NSWindow.willExitFullScreenNotification, NSWindow.willCloseNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(windowLeavingFullScreen), name: name, object: window)
        }
        let events: NSEvent.EventTypeMask = [.mouseMoved, .leftMouseDown, .leftMouseDragged, .leftMouseUp,
            .rightMouseDown, .rightMouseDragged, .rightMouseUp, .otherMouseDown, .otherMouseDragged, .otherMouseUp,
            .scrollWheel, .keyDown, .keyUp]
        eventMonitor = NSEvent.addLocalMonitorForEvents(matching: events) { [weak self] event in
            guard let self else { return event }; return self.route(event)
        }
        if !computer.screen.isEmpty, !window.styleMask.contains(.fullScreen),
           let screen = NSScreen.screens.first(where: { $0.localizedName == computer.screen }), screen != window.screen {
            let frame = screen.visibleFrame
            window.setFrameOrigin(NSPoint(x: frame.midX - window.frame.width / 2, y: frame.midY - window.frame.height / 2))
        }
        parent.layoutSubtreeIfNeeded()
        window.makeFirstResponder(view)
        stateObserver = session.$state.sink { [weak self] state in self?.stateChanged(state) }
        pairingObserver = session.$pairingCode.sink { [weak self] code in
            if code?.isEmpty == false { self?.sawPairingChallenge = true }
        }
        DispatchQueue.main.async { [weak self] in
            guard let self, !self.ended else { return }
            if computer.auth == "always" || (computer.auth.isEmpty && ViewerPrefs.requireAuth) {
                Gate.pass(for: computer.name) { [weak self] ok in
                    guard let self, !self.ended else { return }
                    if ok { self.connect() } else { self.failure = "Lokale Anmeldung abgebrochen." }
                }
            } else { self.connect() }
        }
    }

    var panelDisplay: ViewerSession.Display {
        let screen = picture.window?.screen
        return DeviceDisplay.current(for: picture.bounds.size, on: screen, displayScale: DeviceDisplay.panelScale(of: screen), measured: nil)
    }

    var display: ViewerSession.Display {
        var d = panelDisplay
        if !ViewerPrefs.fullRefresh { d.refresh = min(60, d.refresh) }
        return d
    }

    var pictureSize: ViewerSession.PictureSize { .saved(for: ViewerSession.key(for: computer.address)) }

    // A mirror takes its size from the host monitor. Some hosts only provide that mode.
    var canSizeDisplay: Bool {
        session.has("configure") && session.placement != .mirror && (!session.has("mirror") || session.has("placement"))
    }

    func applyDisplay(_ d: ViewerSession.Display) {
        let failure = "Die Anzeigeänderung konnte nicht gesendet werden."
        guard session.reconfigure(display: d) else {
            session.notice = failure
            return
        }
        if session.notice == failure { session.notice = nil }
        appliedPictureSize = pictureSize
    }

    func applyPictureSetting(_ error: UnsafeMutablePointer<CChar>?) -> Bool {
        guard let error else { return true }
        session.notice = String(cString: error)
        free(error)
        return false
    }

    func updateDisplay() {
        guard canSizeDisplay, picture.window?.inLiveResize == false, let last = session.display else { return }
        let d = display
        if d != pendingSize { pendingSize = d; pendingSince = Date() }
        if pictureSize != appliedPictureSize {
            applyDisplay(d)
        } else if pictureSize == .window {
            if d != last, Date().timeIntervalSince(pendingSince) >= 1 { applyDisplay(d) }
        } else if d.refresh != last.refresh {
            var fixed = last
            fixed.refresh = d.refresh
            applyDisplay(fixed)
        }
    }

    func connect(password: String? = nil, unlockKey: HostUnlockKey? = nil, wake: Bool = true) {
        guard !ended else { return }
        if password == nil { session.letIn = nil }
        profile = computerProfile(computer) ?? globalPictureProfile()
        profileRevision = readSettingsRevision()
        let order = profile.decoders(ViewerSession.hardwareDecoders)
        guard !order.isEmpty else { failure = "Kein geeigneter Hardwaredecoder verfügbar."; return }
        let c = store[computer.id] ?? computer
        let currentKey = HostUnlockKey.confirmed(computer)
        if password != nil {
            guard let unlockKey, unlockKey == currentKey,
                  ViewerSession.key(for: c.address) == unlockKey.endpoint else {
                session.letIn = nil
                failure = "Die Rechnerzuordnung hat sich geändert. Bitte erneut verbinden."
                return
            }
        }
        // Bind a later locked-host prompt to the peer of this attempt, even if the
        // saved pin is replaced between the host's refusal and the user's click.
        unlockPeer = currentKey
        if wake, password == nil, c.wake, !c.macs.isEmpty { Wake.send(macs: c.macs, lastAddress: c.address) }
        appliedPictureSize = pictureSize
        sawPairingChallenge = false
        session.connect(host: c.address, pair: c.pairOnConnect, name: DeviceDisplay.name, display: display,
                        decoders: order.joined(separator: ","), placement: c.place, unlock: password,
                        unlockPin: unlockPeer?.fingerprint, attachOnly: c.wayIn == "attach",
                        pictureProfile: profile.policy)
    }

    @discardableResult
    func reconnectForProfileChange() -> Bool {
        profileRevision = readSettingsRevision()
        guard (computerProfile(computer) ?? globalPictureProfile()) != profile else { return false }
        finishDuration()
        hidePicture()
        session.disconnect()
        connect(wake: false)
        return true
    }

    func updateRecord(_ change: (inout SavedComputer) -> Void) {
        let fresh = ComputerStore()
        guard fresh.storageError == nil, fresh[computer.id]?.address == computer.address else { return }
        fresh.update(computer.id, change)
        store = fresh
    }

    func needsPairing(_ reason: String) -> Bool {
        session.mustPairAgain || reason.contains("isn't paired yet") || reason.localizedCaseInsensitiveContains("this device isn't paired")
    }

    func stateChanged(_ state: ViewerSession.State) {
        guard !ended else { return }
        switch state {
        case .connecting:
            if !clip.isHidden { hidePicture() }
        case .streaming:
            guard started == nil else { return }
            started = Date()
            let host = session.client?.host
            if let key = HostUnlockKey.confirmed(computer), key.fingerprint == host?.fingerprint { unlockPeer = key }
            if sawPairingChallenge, let fingerprint = host?.fingerprint, !fingerprint.isEmpty {
                pairedFingerprint = machineFingerprint(fingerprint)
            }
            updateRecord { c in
                c.pairOnConnect = false
                c.paired = c.paired ?? Date()
                c.lastUsed = Date()
                c.lastDuration = nil
                if let host {
                    if !host.os.isEmpty { c.os = host.os }
                    if !host.fingerprint.isEmpty { c.fingerprint = host.fingerprint }
                    if c.name == c.address, !host.name.isEmpty { c.name = host.name }
                }
            }
        case .failed(let reason):
            pairedFingerprint = nil
            dismissPrompt()
            hidePicture()
            finishDuration()
            if needsPairing(reason) { updateRecord { $0.pairOnConnect = true } }
        default: break
        }
    }

    func finishDuration() {
        if let started {
            updateRecord { $0.lastDuration = Date().timeIntervalSince(started) }
            self.started = nil
        }
    }

    func hidePicture() {
        keyboard.suspend()
        secondDisplay?.close()
        activeMenu?.cancelTracking()
        volumePopover?.close()
        filePanel?.cancel(nil)
        if !clip.isHidden { hostView?.window?.makeFirstResponder(hostView); clip.isHidden = true }
        resetHover()
        restorePresentation()
        if let chrome, let window = picture.window { chrome.apply(to: window, session: false) }
        chrome = nil
        controlsFocused = false
    }

    func askUnlock(message: String? = nil) {
        guard let details = session.lockedAsk, prompt == nil, unlockAuthorization == nil, !ended,
              let window = picture.window, window.attachedSheet == nil else { return }
        guard let key = unlockPeer, key == HostUnlockKey.confirmed(computer) else {
            failure = "Die Rechneridentität muss vor dem Entsperren erneut bestätigt werden. Bitte neu verbinden."
            return
        }
        let vault = HostUnlockVault.current
        let a = NSAlert()
        prompt = a
        a.messageText = "Rechner entsperren"
        a.informativeText = [message, details].compactMap { $0 }.joined(separator: "\n\n")
        let field = NSSecureTextField(frame: NSRect(x: 0, y: 0, width: 285, height: 24))
        field.placeholderString = "Kennwort des Rechners"
        let keep = NSButton(checkboxWithTitle: "Nach erfolgreichem Entsperren im Schlüsselbund sichern", target: nil, action: nil)
        keep.state = .off
        keep.isEnabled = LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: nil)
        let stack = NSStackView(views: [field, keep])
        stack.orientation = .vertical
        stack.alignment = .leading
        field.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
        stack.frame.size = stack.fittingSize
        a.accessoryView = stack
        a.window.initialFirstResponder = field
        a.addButton(withTitle: "Entsperren")
        a.addButton(withTitle: "Abbrechen").keyEquivalent = "\u{1b}"
        if vault.has(key) {
            a.addButton(withTitle: "Gespeichertes Kennwort verwenden")
            a.addButton(withTitle: "Gespeichertes Kennwort entfernen")
        }
        a.beginSheetModal(for: window) { [weak self] answer in
            defer { field.stringValue = "" }
            guard let self, !self.ended, self.prompt === a else { return }
            self.prompt = nil
            guard self.session.lockedAsk == details, HostUnlockKey.confirmed(self.computer) == key else { return }
            switch answer {
            case .alertFirstButtonReturn:
                let password = field.stringValue
                guard !password.isEmpty else { return self.askUnlock(message: "Bitte das Kennwort eingeben.") }
                if keep.state == .on {
                    vault.rememberAfterUnlock(password, key: key, session: self.session) { [weak self] in
                        guard let self else { return false }
                        return !self.ended && HostUnlockKey.confirmed(self.computer) == key
                    }
                }
                self.connect(password: password, unlockKey: key)
            case .alertThirdButtonReturn:
                let context = LAContext()
                self.unlockAuthorization = context
                vault.unlock(key, computer: self.displayName, context: context, stillRequested: { [weak self] in
                    guard let self else { return false }
                    return !self.ended && self.unlockAuthorization === context && self.session.lockedAsk == details
                        && HostUnlockKey.confirmed(self.computer) == key
                }) { [weak self] password in
                    guard let self, self.unlockAuthorization === context else { return }
                    self.unlockAuthorization = nil
                    if let password { self.connect(password: password, unlockKey: key) }
                    else { self.askUnlock(message: "Gespeichertes Kennwort wurde nicht verwendet.") }
                }
            case NSApplication.ModalResponse(rawValue: NSApplication.ModalResponse.alertThirdButtonReturn.rawValue + 1):
                let cleared = vault.forget(key.id)
                self.askUnlock(message: cleared ? "Gespeichertes Kennwort entfernt." : "Kennwort konnte nicht entfernt werden.")
            default: break
            }
        }
    }

    private func showLatestTransfer() {
        let moving = session.transfers.lazy.filter { $0.state == .moving }
        let transfer = moving.last(where: { !$0.awaitingReceipt }) ?? moving.last ?? session.transfers.last
        if transfer != lastTransfer {
            lastTransfer = transfer
            transferChangedAt = Date()
        }
        guard let transfer, transfer.state == .moving || Date().timeIntervalSince(transferChangedAt) < 6 else {
            transferLabel.isHidden = true
            if !session.transfers.isEmpty { session.clearFinishedTransfers() }
            return
        }
        let text: String
        switch transfer.state {
        case .moving:
            if transfer.awaitingReceipt {
                text = "Warte auf Empfangsbestätigung · " + transfer.name
            } else {
                let percent = transfer.size > 0 ? " · \(Int(min(100.0, 100.0 * Double(transfer.moved) / Double(transfer.size)))) %" : ""
                text = (transfer.incoming ? "Empfange " : "Sende ") + transfer.name + percent
            }
        case .done(let place):
            text = transfer.incoming ? "Gespeichert: " + place : "Übertragen: " + transfer.name
        case .failed(let reason):
            text = transfer.name + " · " + reason
        }
        transferLabel.stringValue = fileQueue.waitingCount > 0 ? text + " · \(fileQueue.waitingCount) wartend" : text
        transferLabel.isHidden = false
    }

    func status() -> SessionStatus {
        if let failure { return SessionStatus(phase: "failed", message: failure) }
        if let ask = session.secondFactor {
            hidePicture()
            return SessionStatus(phase: "connecting", message: "Authentifizierungscode erforderlich", secondFactor: ask.left)
        }
        switch session.state {
        case .idle: return SessionStatus(phase: "connecting", message: "Lokale Anmeldung …")
        case .connecting:
            if let code = session.pairingCode {
                return SessionStatus(phase: "connecting", message: "Kopplung am entfernten Rechner bestätigen.", pairingCode: code)
            }
            let stages = ["Adresse wird aufgelöst …", "Identität wird geprüft …", "Sitzung wird ausgehandelt …", "Bildschirm wird vorbereitet …"]
            return SessionStatus(phase: "connecting", message: session.loggingIn ? "Anmeldung am Rechner läuft …" : stages[min(max(session.stage, 0), 3)])
        case .failed(let reason):
            if let locked = session.lockedAsk {
                return SessionStatus(phase: "failed", message: locked, problem: "native-unlock")
            }
            let problem: String?
            if needsPairing(reason) {
                problem = "not-paired"
            } else if reason.contains("isn't the host that was paired") {
                problem = "changed"
            } else if session.stage <= 1, session.pairingCode == nil, (
                reason.hasPrefix("look up ") || reason.contains("no such host") ||
                reason.contains("timed out") || reason.contains("Network is unreachable") ||
                reason.contains("No route to host") || reason.contains("Connection refused")
            ) {
                problem = "unreachable"
            } else {
                problem = nil
            }
            return SessionStatus(phase: "failed", message: reason, problem: problem)
        case .streaming:
            if profileRevision != readSettingsRevision(), reconnectForProfileChange() {
                return SessionStatus(phase: "connecting", message: "Bildprofil wird ausgehandelt …")
            }
            if clip.isHidden, let window = picture.window {
                chrome = SessionChrome(window)
                clip.isHidden = false
                modeChanged()
                window.makeFirstResponder(picture)
            }
            session.refreshOutputVolume()
            if !session.volumeAvailable { volumePopover?.close() }
            syncPresentation()
            if let window = picture.window, window.isKeyWindow, activeMenu == nil, NSEvent.pressedMouseButtons == 0 {
                updateHover(at: window.mouseLocationOutsideOfEventStream)
            }
            keyboard.refresh()
            updateDisplay()
            let s = session.stats
            showLatestTransfer()
            figures.isHidden = !session.showStats
            if session.showStats {
                var numbers = [String(format: "%.0f fps", s.shownFps)]
                if s.roundTripMs.isFinite { numbers.append(String(format: "RTT %.1f ms", s.roundTripMs)) }
                if s.decodeMedianMs.isFinite { numbers.append(String(format: "Decoder %.1f ms", s.decodeMedianMs)) }
                if s.megabitsPerSecond.isFinite { numbers.append(String(format: "%.1f Mbit/s", s.megabitsPerSecond)) }
                numbers.append("Verluste " + String(s.lost))
                figures.stringValue = numbers.joined(separator: "  ·  ")
            }
            var parts = [s.size, s.codec, s.chroma].filter { !$0.isEmpty }
            if session.streamHDR { parts.append("HDR") }
            parts.append("\(Int(s.shownFps.rounded())) fps")
            if !session.has("input") || session.viewOnly { parts.append("Nur ansehen") }
            if let notice = session.notice, notice != ViewerSession.viewOnlyNotice { parts.append(notice) }
            let detail = parts.joined(separator: " · ")
            let caption = [s.size, (!session.has("input") || session.viewOnly) ? "Nur ansehen" : "\(Int(s.shownFps.rounded())) fps"]
                .filter { !$0.isEmpty }.joined(separator: " · ")
            if capsule.toolTip != detail { capsule.toolTip = detail }
            let fullScreen = picture.window?.styleMask.contains(.fullScreen) == true
            if capsule.rootView.caption != caption || capsule.rootView.fullScreen != fullScreen || capsule.rootView.name != displayName {
                capsule.rootView = LiveCapsule(owner: self, name: displayName, caption: caption, fullScreen: fullScreen)
            }
            return SessionStatus(phase: "streaming", message: detail, name: displayName,
                                 pairedFingerprint: pairedFingerprint, disconnectRequested: disconnectRequested)
        }
    }

    func dismissPrompt() {
        session.letIn = nil
        unlockAuthorization?.invalidate()
        unlockAuthorization = nil
        guard let a = prompt else { return }
        prompt = nil
        picture.window?.endSheet(a.window, returnCode: .abort)
    }

    func end() {
        guard !ended else { return }
        ended = true
        if UserDefaults.standard.bool(forKey: "gpui.previewOnDisconnect"), case .streaming = session.state,
           let image = session.renderer?.snapshot() {
            _ = saveMachineThumbnail(image, for: computer)
        }
        fileQueue.stop()
        keyboard.end()
        stateObserver = nil
        pairingObserver = nil
        if let eventMonitor { NSEvent.removeMonitor(eventMonitor); self.eventMonitor = nil }
        if let edgeTracking { hostView?.removeTrackingArea(edgeTracking); self.edgeTracking = nil }
        NotificationCenter.default.removeObserver(self)
        dismissPrompt()
        hidePicture()
        clip.removeFromSuperview()
        session.disconnect()
        finishDuration()
        hostView?.window?.makeFirstResponder(hostView)
    }

    @objc private func modeChanged() {
        guard let chrome, let window = picture.window, !clip.isHidden else { return }
        volumePopover?.close()
        resetHover()
        leavingFullScreen = false
        chrome.apply(to: window, session: true)
        syncPresentation()
    }

    private func syncPresentation() {
        guard let window = picture.window, !clip.isHidden, !leavingFullScreen else { return }
        if window.styleMask.contains(.fullScreen) && (window.isKeyWindow || volumePopover?.contentViewController?.view.window?.isKeyWindow == true) {
            let options: NSApplication.PresentationOptions = [.fullScreen, .hideDock, .hideMenuBar]
            guard NSApp.presentationOptions != options else { return }
            if savedPresentation == nil { savedPresentation = NSApp.presentationOptions }
            NSApp.presentationOptions = options
        } else { restorePresentation() }
    }

    @objc private func windowLeavingFullScreen() {
        leavingFullScreen = true
        restorePresentation()
    }

    private func restorePresentation() {
        guard let savedPresentation else { return }
        NSApp.presentationOptions = savedPresentation
        self.savedPresentation = nil
    }

    private func resetHover() {
        dwell?.invalidate()
        dwell = nil
        setControls(false, animated: false)
    }

    private func setControls(_ visible: Bool, animated: Bool = true) {
        guard visible != controlsVisible || !animated else { return }
        controlsVisible = visible
        capsule.interactive = visible
        if visible { capsule.isHidden = false }
        let duration = animated && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion ? 0.18 : 0
        NSAnimationContext.runAnimationGroup { context in
            context.duration = duration
            context.timingFunction = CAMediaTimingFunction(name: .easeOut)
            capsule.animator().alphaValue = visible ? 1 : 0
            capsuleTop.animator().constant = visible ? 10 : -10
        } completionHandler: { [weak self] in
            guard let self, !self.controlsVisible else { return }
            self.capsule.isHidden = true
        }
    }

    @objc(mouseEntered:) func entered(_ e: NSEvent) { updateHover(at: e.locationInWindow) }
    @objc(mouseExited:) func exited(_ e: NSEvent) { updateHover(at: e.locationInWindow) }
    @objc func windowResigned(_ notification: Notification) {
        if activeMenu == nil && volumePopover == nil { resetHover() }
    }

    private func inRevealArea(_ point: NSPoint, keeping: Bool) -> Bool {
        let p = clip.convert(point, from: nil)
        let fromTop = clip.bounds.maxY - p.y
        guard abs(p.x - clip.bounds.midX) <= capsule.bounds.width / 2 + (keeping ? 40 : 16),
              fromTop <= (keeping ? 96 : 72) else { return false }
        if clip.bounds.contains(p) { return true }
        // A notched display can leave a strip between the fullscreen window and
        // the physical top edge. Keep the same hover target across that strip.
        guard fromTop <= 0, let window = clip.window, window.styleMask.contains(.fullScreen),
              let screen = window.screen else { return false }
        let screenPoint = window.convertPoint(toScreen: point)
        return screenPoint.y <= screen.frame.maxY && screenPoint.y >= screen.frame.minY
    }

    private func updateHover(at point: NSPoint) {
        guard !clip.isHidden, activeMenu == nil, volumePopover == nil, let window = picture.window, window.isKeyWindow else { return }
        let available = !picture.capturing && window.attachedSheet == nil
        let pinned = !window.styleMask.contains(.fullScreen) && !gpuiSlideInControls()
        if available && pinned {
            setControls(true)
        } else if !available || !inRevealArea(point, keeping: controlsVisible) {
            dwell?.invalidate()
            dwell = nil
            setControls(false)
        } else if !controlsVisible, dwell == nil, NSEvent.pressedMouseButtons == 0 {
            dwell = Timer.scheduledTimer(withTimeInterval: 0.30, repeats: false) { [weak self] _ in
                guard let self else { return }
                self.dwell = nil
                guard !self.clip.isHidden, window.isKeyWindow, window.attachedSheet == nil, !self.picture.capturing,
                      NSEvent.pressedMouseButtons == 0, self.inRevealArea(window.mouseLocationOutsideOfEventStream, keeping: false) else { return }
                self.setControls(true)
                self.updateHover(at: window.mouseLocationOutsideOfEventStream)
            }
        }
        let overControls = capsule.containsControl(at: point)
        if overControls != controlsFocused {
            controlsFocused = overControls
            window.makeFirstResponder(overControls ? hostView : picture)
        }
    }

    func route(_ e: NSEvent) -> NSEvent? {
        if e.type == .keyDown, e.keyCode == 53, let popover = volumePopover,
           e.window === picture.window || e.window === popover.contentViewController?.view.window {
            localShortcutCodes.insert(e.keyCode)
            popover.close()
            return nil
        }
        guard let window = picture.window, let source = e.window,
              source === window || source === secondDisplay?.window, !ended, !clip.isHidden,
              source.attachedSheet == nil, activeMenu == nil, volumePopover == nil else { return e }
        if e.type == .keyDown || e.type == .keyUp {
            guard keyboard.allowsLocalShortcutRouting else { return e }
            if e.type == .keyUp, localShortcutCodes.remove(e.keyCode) != nil {
                return nil
            }
            if e.type == .keyDown {
                if e.isARepeat, localShortcutCodes.contains(e.keyCode) { return nil }
                localShortcutCodes.remove(e.keyCode)
                switch SessionKeyboard.localShortcut(e) {
                case .settings:
                    if NSApp.mainMenu?.performKeyEquivalent(with: e) == true {
                        localShortcutCodes.insert(e.keyCode)
                        return nil
                    }
                case .fullscreen:
                    localShortcutCodes.insert(e.keyCode)
                    if !e.isARepeat { source.toggleFullScreen(nil) }
                    return nil
                case nil: break
                }
            }
            return e
        }
        if source === window, e.type == .mouseMoved { updateHover(at: e.locationInWindow) }
        return e
    }

    fileprivate func showVolume(under anchor: NSView) {
        if let volumePopover { volumePopover.close(); return }
        guard !ended, !clip.isHidden, let window = picture.window, anchor.window === window,
              window.attachedSheet == nil, session.volumeAvailable, case .streaming = session.state else { return }
        let popover = NSPopover()
        popover.behavior = .transient
        popover.appearance = NSAppearance(named: .darkAqua)
        let controller = NSHostingController(rootView: SessionVolumeControls(session: session))
        popover.contentViewController = controller
        popover.contentSize = controller.view.fittingSize
        popover.delegate = self
        volumePopover = popover
        let button = capsule.convert(anchor.bounds, from: anchor)
        let rect = NSRect(x: button.minX, y: capsule.bounds.minY, width: button.width, height: capsule.bounds.height)
        popover.show(relativeTo: rect, of: capsule, preferredEdge: capsule.isFlipped ? .maxY : .minY)
    }

    func popoverDidClose(_ notification: Notification) {
        guard let closed = notification.object as? NSPopover, closed === volumePopover else { return }
        volumePopover = nil
        guard !ended, !clip.isHidden, let window = picture.window else { return }
        if window.isKeyWindow { updateHover(at: window.mouseLocationOutsideOfEventStream) }
        else { resetHover() }
    }

    fileprivate func options(_ category: Int32, under anchor: NSView) {
        guard !ended, let window = picture.window, anchor.window === window, !clip.isHidden, window.attachedSheet == nil,
              case .streaming = session.state else { return }
        let menu = NSMenu()
        menu.autoenablesItems = false
        func item(_ title: String, enabled: Bool = true, checked: Bool? = nil, _ action: @escaping () -> Void) {
            menu.addItem(SessionMenuItem(title, enabled: enabled, checked: checked, perform: action))
        }
        switch category {
        case 0:
            let current = session.placement
            let placements: [(ViewerSession.Placement, String)] = [
                (.extend, "Zusatzbildschirm"), (.main, "Hauptbildschirm"),
                (.only, "Einziger Bildschirm"), (.mirror, "Hauptmonitor spiegeln"),
            ]
            for (p, label) in placements {
                let feature = p == .mirror ? "mirror" : "placement"
                item(label, enabled: session.has("configure") && session.has(feature), checked: p == current) { [self] in
                    guard session.has(feature), session.reconfigure(placement: p) else { return }
                    updateRecord { $0.place = p }
                }
            }
            menu.addItem(.separator())
            item(secondDisplay == nil ? "Zweiten Bildschirm öffnen" : "Zweiten Bildschirm schließen",
                 enabled: session.has("displays") && session.renderer2 != nil, checked: secondDisplay != nil) { [self] in
                if let secondDisplay { secondDisplay.close(); return }
                guard !ended, let second = SecondDisplay(session: session, primary: window, name: displayName, didClose: { [weak self] in
                    self?.secondDisplay = nil
                }) else { return }
                secondDisplay = second
                keyboard.attach(second.picture)
                second.show()
            }
            menu.addItem(.separator())
            item("Fenster an Videobild anpassen", enabled: !window.styleMask.contains(.fullScreen) && session.renderer?.videoSize != nil) { [self] in
                fitWindowToPicture()
            }
            item(window.styleMask.contains(.fullScreen) ? "Vollbild verlassen" : "Vollbild öffnen") {
                window.toggleFullScreen(nil)
            }
            menu.addItem(.separator())
            item("Vorschaubild speichern", enabled: session.renderer?.videoSize != nil) { [self] in
                guard !ended, case .streaming = session.state, let image = session.renderer?.snapshot() else {
                    session.notice = "Es ist noch kein Bild für die Vorschau verfügbar."
                    return
                }
                session.notice = saveMachineThumbnail(image, for: computer) ?? "Vorschaubild gespeichert."
            }
        case 1:
            menu.addItem(.sectionHeader(title: "Bildprofil · Wechsel verbindet neu"))
            let own = computerProfile(computer)
            for choice in [nil] + MacPictureProfile.allCases.map(Optional.some) {
                let label = choice?.title ?? "Globale Vorgabe · " + globalPictureProfile().title
                item(label, checked: own == choice) { [self] in
                    guard own != choice,
                          applyPictureSetting(settingsComputerWrite(computer.id.uuidString, "quality", choice?.rawValue ?? "default")) else { return }
                    reconnectForProfileChange()
                }
            }
            menu.addItem(.separator())
            let sizes = menu.choices("Auflösung", enabled: canSizeDisplay)
            let choices: [(ViewerSession.PictureSize, String)] = [
                (.window, "Fenstergröße laufend übernehmen"), (.own, "Fenstergröße einmal übernehmen"),
                (.lines1440, "Bis zu 1440 Pixel (kurze Seite)"), (.lines1080, "Bis zu 1080 Pixel (kurze Seite)"),
            ]
            for (size, label) in choices {
                sizes.addItem(SessionMenuItem(label, checked: pictureSize == size) { [self] in
                    guard canSizeDisplay, applyPictureSetting(settingsComputerWrite(computer.id.uuidString, "size", String(size.rawValue))) else { return }
                    applyDisplay(display)
                })
            }
            let native = panelDisplay.refresh
            let cap = profile.policy.refreshCap ?? native
            let full = min(native, cap)
            let refresh = menu.choices("Bildwiederholrate", enabled: canSizeDisplay && full > 60)
            for (useFull, label) in [(true, "Bildschirmrate · bis zu \(full) Hz"), (false, "Auf 60 Hz begrenzen")] {
                refresh.addItem(SessionMenuItem(label, checked: useFull == (ViewerPrefs.fullRefresh || full <= 60)) { [self] in
                    guard canSizeDisplay, applyPictureSetting(settingsWrite(ViewerPrefs.fullRefreshKey, String(useFull))) else { return }
                    let current = display
                    var d = pictureSize == .window ? current : (session.display ?? current)
                    d.refresh = current.refresh
                    applyDisplay(d)
                    secondDisplay?.requestSize()
                })
            }
            let canHDR = ViewerSession.screenHeadroom > 1.05 && session.has("hdr") && canSizeDisplay
            item("HDR anfordern", enabled: canHDR, checked: ViewerPrefs.hdr && canHDR) { [self] in
                guard session.has("hdr"), canSizeDisplay, applyPictureSetting(settingsWrite(ViewerPrefs.hdrKey, String(!ViewerPrefs.hdr))) else { return }
                applyDisplay(session.display ?? display)
            }
            let rates = menu.choices("Bitratenlimit", enabled: session.has("configure"))
            let limits = Set(ViewerSession.BitrateCap.choices.map { $0 * 1_000_000 } + [session.bitrateLimit])
            for bits in limits.sorted() {
                let label = bits == 0 ? "Automatisch" : String(format: "%g Mbit/s", Double(bits) / 1_000_000)
                rates.addItem(SessionMenuItem(label,
                                              checked: bits == session.bitrateLimit) { [self] in session.setBitrateLimit(bits) })
            }
            item("Verbindungsstatistik", checked: session.showStats) { [self] in session.showStats.toggle() }
        case 2:
            let input = session.has("input")
            let mac = session.client?.host.os == "macos"
            item("Nur ansehen", enabled: input, checked: session.viewOnly) { [self] in session.viewOnly.toggle() }
            if !mac { item("PC-Tastaturbelegung", enabled: input, checked: session.pcKeyboard) { [self] in session.pcKeyboard.toggle() } }
            item("Maus einfangen (⌃⌥ zum Freigeben)", enabled: input && !session.viewOnly, checked: InputSettings.captured) { [self] in
                if let error = settingsWrite(InputSettings.capturedKey, String(!InputSettings.captured)) {
                    session.notice = String(cString: error)
                    free(error)
                }
            }
            menu.addItem(.separator())
            menu.addItem(.sectionHeader(title: "Tastenkombination senden"))
            let chords: [(String, [UInt16])] = mac
                ? [("App wechseln · ⌘Tab", [0xE3, 0x2B]), ("Spotlight · ⌘Leertaste", [0xE3, 0x2C]),
                   ("Aktive App beenden · ⌘Q", [0xE3, 0x14]),
                   ("Sofort beenden … · ⌥⌘Esc", [0xE2, 0xE3, 0x29]),
                   ("Sperren · ⌃⌘Q", [0xE0, 0xE3, 0x14])]
                : [("Strg–Alt–Entf", [0xE0, 0xE2, 0x4C]), ("Super / Windows", [0xE3]),
                   ("Fenster wechseln · Alt–Tab", [0xE2, 0x2B]),
                   ("Fenster schließen · Alt–F4", [0xE2, 0x3D]),
                   ("Bildschirm sperren · Super–L", [0xE3, 0x0F]), ("Bildschirmfoto · Druck", [0x46])]
            for (label, chord) in chords {
                item(label, enabled: input && !session.viewOnly) { [self] in session.chord(chord) }
            }
        case 3:
            item("Ton übertragen", enabled: session.has("sound"), checked: session.soundOn) { [self] in session.setSound(!session.soundOn) }
            item("Mikrofon teilen", enabled: session.has("mic"), checked: session.micOn) { [self] in session.setMic(!session.micOn) }
            item("Kamera teilen", enabled: session.has("camera"), checked: session.cameraOn) { [self] in session.setCamera(!session.cameraOn) }
            item("Zwischenablage teilen", enabled: session.has("clipboard"), checked: session.clipboardOn) { [self] in session.setClipboard(!session.clipboardOn) }
            item("Dateien senden …", enabled: fileQueue.allowed) { [self] in file() }
            if let current = fileQueue.current, current.canCancel {
                item("Laufenden Versand abbrechen") { current.cancel() }
            }
            if fileQueue.waitingCount > 0 {
                item("Wartende Dateien verwerfen (\(fileQueue.waitingCount))") { [self] in fileQueue.discardWaiting() }
            }
        default: return
        }
        activeMenu = menu
        let y = anchor.isFlipped ? anchor.bounds.maxY + 10 : anchor.bounds.minY - 10
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: y), in: anchor)
        activeMenu = nil
    }

    func fitWindowToPicture() {
        guard let window = picture.window, !window.styleMask.contains(.fullScreen), let screen = window.screen,
              let video = session.renderer?.videoSize, video.width > 0, video.height > 0 else { return }
        let frame = window.frame, available = screen.visibleFrame
        let margin = NSSize(width: frame.width - picture.bounds.width, height: frame.height - picture.bounds.height)
        let width = min(picture.bounds.width, available.width - margin.width,
                        (available.height - margin.height) * video.width / video.height)
        guard width > 0 else { return }
        let height = (width * video.height / video.width).rounded() + margin.height
        let fitted = NSRect(x: frame.minX, y: frame.maxY - height, width: width.rounded() + margin.width, height: height)
        window.setFrame(window.constrainFrameRect(fitted, to: screen), display: true)
    }

    @objc func file() {
        guard fileQueue.allowed, let window = picture.window, window.attachedSheet == nil else { return }
        let panel = NSOpenPanel()
        filePanel = panel
        panel.allowsMultipleSelection = true
        panel.canChooseDirectories = false
        panel.prompt = "Senden"
        panel.message = "Dateien an \(displayName) senden"
        panel.beginSheetModal(for: window) { [weak self] answer in
            guard let self, !self.ended else { return }
            self.filePanel = nil
            guard answer == .OK, self.fileQueue.allowed else { return }
            if !self.fileQueue.enqueue(panel.urls) { self.session.notice = "Bitte reguläre Dateien auswählen." }
        }
    }
}

@_cdecl("rm_live_start")
public func liveStart(_ raw: UnsafeRawPointer, _ selected: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    guard live == nil else { return strdup("Eine Sitzung ist bereits geöffnet.") }
    store = ComputerStore()
    if let error = store.storageError { return strdup(error) }
    guard let id = UUID(uuidString: String(cString: selected)), let c = store[id] else {
        return strdup("Der ausgewählte Rechner ist nicht mehr verfügbar.")
    }
    do {
        live = try LiveWindow(view: view(raw), computer: c)
        return nil
    } catch { return strdup(String(describing: error)) }
}

@_cdecl("rm_live_status")
public func liveStatus() -> UnsafeMutablePointer<CChar>? { live.flatMap { json($0.status()) } }

@_cdecl("rm_live_second_factor")
public func liveSecondFactor(_ raw: UnsafePointer<CChar>, _ remember: Bool) {
    guard let live, live.session.secondFactor != nil else { return }
    live.session.answerSecondFactor(code: String(cString: raw), remember: remember)
}

@_cdecl("rm_live_unlock_prompt")
public func liveUnlockPrompt() {
    DispatchQueue.main.async { [weak live] in live?.askUnlock() }
}

@_cdecl("rm_live_end")
public func liveEnd() { live?.end(); live = nil }
