// GPUI owns the window and session navigation. All functions below run on the AppKit thread.
import AppKit
import Combine
import LocalAuthentication
import SwiftUI

// The GPUI host view is the instance key across the FFI for its window's lifetime.
// All registration, key-window transitions and teardown happen on the AppKit thread.
private final class LiveSessions: NSObject {
    static let shared = LiveSessions()
    var windows: [UnsafeRawPointer: LiveWindow] = [:]
    private weak var owner: LiveWindow?
    private weak var keyDisplay: NSWindow?
    private var resigning = false

    override init() {
        super.init()
        let center = NotificationCenter.default
        for name in [NSWindow.didBecomeKeyNotification, NSWindow.didEndSheetNotification,
                     NSApplication.didBecomeActiveNotification] {
            center.addObserver(self, selector: #selector(gained(_:)), name: name, object: nil)
        }
        for name in [NSWindow.didResignKeyNotification, NSWindow.willBeginSheetNotification,
                     NSWindow.willMiniaturizeNotification, NSWindow.willCloseNotification,
                     NSApplication.willResignActiveNotification] {
            center.addObserver(self, selector: #selector(lost(_:)), name: name, object: nil)
        }
    }

    func session(for window: NSWindow) -> LiveWindow? {
        windows.values.first { $0.hostView?.window === window || $0.secondDisplay?.window === window }
    }

    func updateFocus(_ window: NSWindow?) {
        guard !resigning, NSApp.isActive, let window, window.isKeyWindow,
              !window.isMiniaturized, window.attachedSheet == nil,
              let next = session(for: window), !next.ended else {
            revokeFocus()
            return
        }
        if owner !== next {
            revokeFocus()
            owner = next
            keyDisplay = window
            next.focusChanged(true)
        } else {
            keyDisplay = window
        }
    }

    private func revokeFocus() {
        let previous = owner
        owner = nil
        keyDisplay = nil
        previous?.focusChanged(false)
    }

    @objc private func gained(_ note: Notification) {
        if note.name == NSApplication.didBecomeActiveNotification { resigning = false }
        updateFocus(note.name == NSWindow.didBecomeKeyNotification ? note.object as? NSWindow : NSApp.keyWindow)
    }

    @objc private func lost(_ note: Notification) {
        if note.name == NSApplication.willResignActiveNotification {
            resigning = true
            revokeFocus()
        } else if let window = note.object as? NSWindow, window === keyDisplay {
            revokeFocus()
        }
    }

    func end(_ handle: UnsafeRawPointer) {
        guard let live = windows.removeValue(forKey: handle) else { return }
        if live === owner { revokeFocus() }
        live.end()
    }
}

func isLiveSessionWindow(_ window: NSWindow) -> Bool { LiveSessions.shared.session(for: window) != nil }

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
    InputSettings.prepareCursorTest(ProcessInfo.processInfo.environment)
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
    var canRetryMirror: Bool = false
}

// The host and the transport also send free-form diagnostics. Localize recognized messages
// at the UI boundary so identity, retry and pairing decisions still see the original reason.
private func sessionDiagnostic(_ reason: String) -> String {
    guard viewerUsesGerman() else { return reason }
    let lower = reason.lowercased()
    if let peer = reason.range(of: "closed by peer: ", options: .backwards) {
        var detail = String(reason[peer.upperBound...])
        if detail.hasSuffix(")"), let code = detail.range(of: " (code ", options: .backwards) {
            detail = String(detail[..<code.lowerBound])
        }
        let translated = sessionDiagnostic(detail)
        return translated == detail ? "Der Computer hat die Verbindung beendet: " + detail : translated
    }
    switch lower {
    case "that password is not right.": return "Das Kennwort ist falsch."
    case "too many wrong codes. try again in 10 minutes.": return "Zu viele falsche Codes. Versuche es in 10 Minuten erneut."
    case "this computer asks for a code from an authenticator app; update remoteman":
        return "Für diesen Computer ist ein Code aus einer Authenticator-App erforderlich. Aktualisiere remoteman."
    case "pairing was declined on the computer": return "Die Kopplung wurde auf dem Computer abgelehnt."
    case "nobody is signed in on this pc to accept the device": return "Auf dem Computer ist niemand angemeldet, um die Kopplung zu bestätigen."
    case "nobody confirmed the pairing on the computer in time": return "Die Kopplung wurde auf dem Computer nicht rechtzeitig bestätigt."
    case "the device went away before the pairing was confirmed": return "Die Verbindung wurde vor der Kopplungsbestätigung getrennt."
    case "the host closed the connection", "the host stopped", "bye", "done": return "Der Computer hat die Verbindung beendet."
    case "another device took over": return "Ein anderes Gerät hat die Sitzung übernommen."
    case "connection cancelled": return "Verbindung abgebrochen."
    case "this computer is locked, and it is set not to be unlocked by devices":
        return "Der Computer ist gesperrt und erlaubt kein Entsperren durch andere Geräte."
    case "this host sends hevc 4:2:0 and the client doesn't decode it":
        return "Der Computer sendet HEVC 4:2:0. Dieser Viewer kann das Format nicht decodieren."
    case "this macos has no virtual displays": return "Diese macOS-Version unterstützt keine virtuellen Bildschirme."
    case "the mac host needs screen recording permission (system settings, privacy & security)":
        return "Erlaube dem Mac-Host die Bildschirmaufnahme in den Systemeinstellungen unter Datenschutz & Sicherheit."
    default: break
    }
    if lower.hasPrefix("this computer is locked. enter the password") || lower.hasPrefix("this computer was locked. enter the password") {
        let pin = reason.contains("password or PIN")
        let prefix = pin ? "password or PIN of " : "password of "
        if let start = reason.range(of: prefix), let end = reason.range(of: " on it", options: .backwards),
           start.upperBound < end.lowerBound {
            let user = reason[start.upperBound..<end.lowerBound]
            return pin ? "Der Computer ist gesperrt. Gib das Kennwort oder die PIN von \(user) ein." : "Der Computer ist gesperrt. Gib das Kennwort von \(user) ein."
        }
    }
    if lower.contains("the driver's frame channel didn't appear in ") {
        let phrases = [
            ("this computer's displays were asleep (no input for ", "Die Bildschirme des Computers waren im Ruhezustand (keine Eingabe seit "),
            (" min) and didn't wake to draw the picture: ", " min) und wurden nicht für die Bildausgabe aktiviert: "),
            ("the driver's frame channel didn't appear in ", "Der Bildkanal des Treibers war nach "),
            (" s: no frame was shown on its monitor", " s noch nicht verfügbar. Auf dem Monitor wurde kein Bild angezeigt."),
            (" (is the monitor part of the desktop, and is this process in the desktop's session?)",
             " Gehört der Monitor zum Desktop und läuft dieser Prozess in der Desktopsitzung?"),
        ]
        return phrases.reduce(reason) { text, pair in text.replacingOccurrences(of: pair.0, with: pair.1, options: .caseInsensitive) }
    }
    if lower.hasSuffix(" isn't paired yet") || lower.contains("this device isn't paired") { return "Dieses Gerät ist noch nicht mit dem Computer gekoppelt." }
    if lower.contains("isn't the host that was paired") { return "Die Identität des Computers stimmt nicht mit dem gekoppelten Computer überein." }
    if lower.hasPrefix("look up ") || lower.contains("no such host") { return "Die Adresse des Computers konnte nicht aufgelöst werden." }
    if lower.contains("timed out") { return "Zeitüberschreitung beim Warten auf den Computer." }
    if lower.contains("network is unreachable") { return "Das Netzwerk ist nicht erreichbar." }
    if lower.contains("no route to host") { return "Es gibt keine Netzwerkroute zum Computer." }
    if lower.contains("connection refused") { return "Der Computer hat die Verbindung abgelehnt." }
    return reason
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
    func updateTitles(from other: NSMenu) {
        guard items.count == other.items.count else { cancelTracking(); return }
        for (item, replacement) in zip(items, other.items) {
            item.title = replacement.title
            if let submenu = replacement.submenu { item.submenu?.updateTitles(from: submenu) }
        }
    }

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
    var rate: CapsuleFrameRate? = nil
    let fullScreen: Bool
    let german = viewerUsesGerman()

    var body: some View {
        ViewThatFits(in: .horizontal) {
            bar(compact: false)
            bar(compact: true)
            ScrollView(.horizontal) {
                bar(compact: true).fixedSize()
            }
            .frame(height: 48)
        }
        .id(german)
    }

    private func bar(compact: Bool) -> some View {
        SessionCapsule(window: owner?.picture.window, fullScreen: fullScreen, name: name,
                       caption: caption, rate: rate, minimize: { [weak owner] in
                           if let window = owner?.picture.window { minimizeSessionWindow(window) }
                       }, toggleFullScreen: { [weak owner] in
                           if let window = owner?.picture.window { toggleSessionFullScreen(window) }
                       }, nameWidth: compact ? 80 : 140, fillWidth: true, localize: { viewerText($0, $1) }) {
            menu(viewerText("Display", "Anzeige"), "display", 0, compact: compact)
            menu(viewerText("Picture", "Bild"), "circle.lefthalf.filled", 1, compact: compact)
            menu(viewerText("Input", "Eingabe"), "keyboard", 2, compact: compact)
            if let session = owner?.session {
                CapsuleGamingMode(session: session)
                CapsuleStatistics(session: session)
                CapsuleMicrophone(session: session)
                CapsuleCamera(session: session)
                CapsuleSoundButton(session: session) { [weak owner] anchor in owner?.showVolume(under: anchor) }
            }
            menu(viewerText("Share", "Teilen"), "square.and.arrow.up", 3, compact: compact)
            BarDivider()
            ControlButton(symbol: "power", name: viewerText("Disconnect", "Trennen"), kind: .capsule) { _ in
                owner?.disconnectRequested = true
            }
        }
    }

    private func menu(_ label: String, _ symbol: String, _ category: Int32, compact: Bool) -> some View {
        ControlButton(symbol: symbol, name: label, word: compact ? nil : label, kind: .capsule) { anchor in
            // Leave the button handler before entering AppKit's nested menu loop.
            RunLoop.main.perform(inModes: [.default]) { [weak owner, weak anchor] in
                guard let anchor else { return }
                owner?.options(category, under: anchor)
            }
        }
    }
}

// Drawn on only once the host sends 4:2:0 and encodes within the limit; the tooltip names what applies.
private struct CapsuleGamingMode: View {
    @ObservedObject var session: ViewerSession

    private var on: Bool { session.gamingState == .on }
    private var switching: Bool { session.gamingState == .turningOn || session.gamingState == .turningOff }

    private func megabits(_ bits: Int) -> String { String(format: "%g Mbit/s", Double(bits) / 1_000_000) }

    private var label: String {
        // A limit chosen in the Picture menu while the mode is on replaces the mode's own.
        let limit = on && session.bitrateLimit != GamingMode.ceiling
            ? (session.bitrateLimit == 0 ? viewerText("automatic bitrate", "automatische Bitrate")
                                         : viewerText("at most ", "höchstens ") + megabits(session.bitrateLimit))
            : viewerText("at most ", "höchstens ") + megabits(GamingMode.ceiling)
        var text = (on ? viewerText("Turn off gaming mode", "Gaming-Modus ausschalten")
                       : viewerText("Turn on gaming mode", "Gaming-Modus einschalten")) + " · 4:2:0, " + limit
        if on, session.hostBitrate > 0 {
            text += viewerText(" · host encodes at ", " · Host codiert mit ") + megabits(session.hostBitrate)
        } else if !on, let problem = session.gamingProblem {
            text += " · " + problem.localized
        }
        return text
    }

    var body: some View {
        let hint = switching ? viewerText("Gaming mode is switching…", "Gaming-Modus wird umgeschaltet …")
                             : viewerText("Gaming mode: the host does not take picture changes during a session",
                                          "Gaming-Modus: Der Host nimmt während der Sitzung keine Bildänderungen an")
        ControlButton(symbol: on ? "gamecontroller.fill" : "gamecontroller", name: label, kind: .capsule,
                      on: on, enabled: session.has("configure") && !switching, unavailableHint: hint) { _ in session.setGamingMode(!on) }
            .accessibilityValue(on ? viewerText("On", "Ein") : switching ? viewerText("Switching", "Wird umgeschaltet") : viewerText("Off", "Aus"))
    }
}

private struct CapsuleMicrophone: View {
    @ObservedObject var session: ViewerSession

    var body: some View {
        let enabled = session.has("mic")
        let label = enabled ? (session.micOn ? viewerText("Turn off microphone", "Mikrofon ausschalten") : viewerText("Turn on microphone", "Mikrofon einschalten"))
                            : viewerText("The host does not allow microphone sharing", "Mikrofon vom Host nicht freigegeben")
        ControlButton(symbol: session.micOn ? "mic.fill" : "mic.slash", name: label, kind: .capsule,
                      on: session.micOn, enabled: enabled, unavailableHint: label) { _ in session.setMic(!session.micOn) }
            .accessibilityValue(session.micOn ? viewerText("On", "Ein") : viewerText("Off", "Aus"))
    }
}

private struct CapsuleCamera: View {
    @ObservedObject var session: ViewerSession

    var body: some View {
        let enabled = session.has("camera")
        let label = enabled ? (session.cameraOn ? viewerText("Turn off camera", "Kamera ausschalten") : viewerText("Turn on camera", "Kamera einschalten"))
                            : viewerText("The host does not allow camera sharing", "Kamera vom Host nicht freigegeben")
        ControlButton(symbol: session.cameraOn ? "video.fill" : "video.slash", name: label, kind: .capsule,
                      on: session.cameraOn, enabled: enabled, unavailableHint: label) { _ in session.setCamera(!session.cameraOn) }
            .accessibilityValue(session.cameraOn ? viewerText("On", "Ein") : viewerText("Off", "Aus"))
    }
}

private struct CapsuleSoundButton: View {
    @ObservedObject var session: ViewerSession
    let open: (NSView) -> Void

    var body: some View {
        let volume = session.volumeMuted ? 0 : session.volumeLevel
        let symbol = volume == 0 ? "speaker.slash" : volume < 0.34 ? "speaker.wave.1" : volume < 0.67 ? "speaker.wave.2" : "speaker.wave.3"
        ControlButton(symbol: symbol, name: session.usesLocalVolume ? viewerText("Playback volume", "Wiedergabelautstärke") : viewerText("System volume", "Systemlautstärke"), kind: .capsule, enabled: session.volumeAvailable,
                      unavailableHint: session.has("output_volume") ? viewerText("System volume is currently unavailable.", "Systemlautstärke zurzeit nicht verfügbar.") : viewerText("System volume requires an updated host with sound and input permissions.", "Die Systemlautstärke benötigt einen aktualisierten Host mit Ton- und Eingabefreigabe.")) { anchor in
            if let anchor { open(anchor) }
        }
        .accessibilityValue(Text(volume, format: .percent.precision(.fractionLength(0))))
    }
}

private struct SessionVolumeControls: View {
    @ObservedObject var session: ViewerSession
    let german = viewerUsesGerman()

    var body: some View {
        HStack(spacing: 8) {
            Button(action: session.togglePlaybackMute) {
                Label(session.volumeMuted ? viewerText("Unmute", "Ton einschalten") : viewerText("Mute", "Stummschalten"),
                      systemImage: session.volumeMuted ? "speaker.wave.2.fill" : "speaker.slash.fill")
                    .labelStyle(.iconOnly)
                    .frame(width: 26, height: 26)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            Slider(value: Binding(get: { min(session.volumeMaximum, session.volumeLevel) }, set: session.setPlaybackVolume), in: 0...session.volumeMaximum)
                .frame(width: 108)
                .accessibilityLabel(session.usesLocalVolume ? viewerText("Playback volume", "Wiedergabelautstärke") : viewerText("System volume", "Systemlautstärke"))
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 4)
        .fixedSize()
        .disabled(!session.volumeAvailable)
        .id(german)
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
    private(set) var displayName: String
    private var libraryRevision: UInt64?
    var profile: MacPictureProfile
    var profileRevision: UInt64
    let clip = VideoClip()
    private var statistics: ConnectionCard?
    let frameRate = CapsuleFrameRate()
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
    var failure: ViewerText?
    private var waitingForPictureSince: TimeInterval?
    var started: Date?
    var stateObserver: AnyCancellable?
    private var pairingObserver: AnyCancellable?
    private var sawPairingChallenge = false
    private var pairedFingerprint: String?
    var secondDisplay: SecondDisplay?
    var appliedPictureSize = ViewerSession.PictureSize.window
    // On leaving full screen, fit the existing desktop locally until the
    // window is resized again. A smaller host mode can displace open windows.
    private var fittedWindowSize: NSSize?
    private var fittedVideoSize: CGSize?
    var pendingSize: ViewerSession.Display?
    var pendingSince = Date()
    var prompt: NSAlert?
    private var refreshPrompt: (() -> Void)?
    private var refreshMenu: (() -> Void)?
    private var unlockAuthorization: LAContext?
    private var unlockPeer: HostUnlockKey?
    var ended = false

    init(view: NSView, computer: SavedComputer, mirrorOnce: Bool) throws {
        guard let parent = view.superview, let window = view.window, let renderer = session.renderer else {
            throw BitstreamError(viewerText("The viewer window or Metal device is unavailable.", "GPUI-Fenster oder Metal-Gerät nicht verfügbar."))
        }
        self.computer = computer
        displayName = computer.name
        profile = computerProfile(computer) ?? globalPictureProfile()
        profileRevision = readSettingsRevision()
        hostView = view
        renderer.layer.maximumDrawableCount = 2
        picture = ViewerView(session: session)
        keyboard = SessionKeyboard(session)
        super.init()
        session.setInteractionActive(false)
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
        transferLabel.translatesAutoresizingMaskIntoConstraints = false
        transferLabel.textColor = .white
        transferLabel.drawsBackground = true
        transferLabel.backgroundColor = NSColor.black.withAlphaComponent(0.78)
        transferLabel.lineBreakMode = .byTruncatingMiddle
        transferLabel.maximumNumberOfLines = 1
        transferLabel.isHidden = true
        transferLabel.font = .systemFont(ofSize: 13, weight: .medium)
        clip.addSubview(transferLabel, positioned: .above, relativeTo: picture)
        session.showStats = UserDefaults.standard.bool(forKey: "showFiguresAtStart")
        renderer.adaptivePresentation = UserDefaults.standard.bool(forKey: "adaptivePresentation")
        statistics = ConnectionCard(session: session, in: clip, picture: picture)
        capsule.safeAreaRegions = []
        capsule.translatesAutoresizingMaskIntoConstraints = false
        capsule.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        capsule.isHidden = true
        clip.addSubview(capsule, positioned: .above, relativeTo: nil)
        capsuleTop = capsule.topAnchor.constraint(equalTo: clip.topAnchor, constant: 10)
        NSLayoutConstraint.activate([
            capsuleTop, capsule.centerXAnchor.constraint(equalTo: clip.centerXAnchor),
            capsule.widthAnchor.constraint(lessThanOrEqualTo: clip.widthAnchor, constant: -16),
            clip.topAnchor.constraint(equalTo: parent.topAnchor),
            picture.topAnchor.constraint(equalTo: clip.topAnchor),
            clip.bottomAnchor.constraint(equalTo: parent.bottomAnchor),
            clip.leadingAnchor.constraint(equalTo: parent.leadingAnchor),
            clip.trailingAnchor.constraint(equalTo: parent.trailingAnchor),
            picture.bottomAnchor.constraint(equalTo: clip.bottomAnchor),
            picture.leadingAnchor.constraint(equalTo: clip.leadingAnchor),
            picture.trailingAnchor.constraint(equalTo: clip.trailingAnchor),
            transferLabel.centerXAnchor.constraint(equalTo: clip.centerXAnchor),
            transferLabel.bottomAnchor.constraint(equalTo: clip.bottomAnchor, constant: -12),
            transferLabel.widthAnchor.constraint(lessThanOrEqualTo: clip.widthAnchor, constant: -24),
        ])
        let tracking = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                      owner: self, userInfo: nil)
        view.addTrackingArea(tracking)
        edgeTracking = tracking
        NotificationCenter.default.addObserver(self, selector: #selector(languageChanged), name: .viewerLanguageDidChange, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(windowResigned(_:)),
                                               name: NSWindow.didResignKeyNotification, object: window)
        for name in [NSWindow.didEnterFullScreenNotification, NSWindow.didExitFullScreenNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(fullScreenSettled(_:)), name: name, object: window)
        }
        NotificationCenter.default.addObserver(self, selector: #selector(fullScreenResized), name: NSWindow.didResizeNotification, object: window)
        for name in [NSWindow.willExitFullScreenNotification, NSWindow.willCloseNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(windowLeavingFullScreen), name: name, object: window)
        }
        let events: NSEvent.EventTypeMask = [.mouseMoved, .leftMouseDown, .leftMouseDragged, .leftMouseUp,
            .rightMouseDown, .rightMouseDragged, .rightMouseUp, .otherMouseDown, .otherMouseDragged, .otherMouseUp,
            .scrollWheel, .magnify, .keyDown, .keyUp]
        eventMonitor = NSEvent.addLocalMonitorForEvents(matching: events) { [weak self] event in
            guard let self else { return event }
            return MainActor.assumeIsolated { self.route(event) != nil } ? event : nil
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
                Gate.pass(for: computer.name, reason: viewerText("Connect to \(computer.name)", "Mit \(computer.name) verbinden")) { [weak self] ok in
                    guard let self, !self.ended else { return }
                    if ok { self.connect(placement: mirrorOnce ? .mirror : nil) } else { self.failure = ViewerText("Local authentication was canceled.", "Lokale Anmeldung abgebrochen.") }
                }
            } else { self.connect(placement: mirrorOnce ? .mirror : nil) }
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
        let failure = ViewerText("The display change could not be sent.", "Die Anzeigeänderung konnte nicht gesendet werden.")
        guard session.reconfigure(display: d) else {
            session.showNotice(failure)
            return
        }
        if session.displayedNotice == failure.localized { session.notice = nil }
        appliedPictureSize = pictureSize
    }

    func applyPictureSetting(_ error: UnsafeMutablePointer<CChar>?) -> Bool {
        guard let error else { return true }
        session.notice = String(cString: error)
        free(error)
        return false
    }

    func updateDisplay(finalFullScreenSize: Bool = false) {
        guard canSizeDisplay, !leavingFullScreen, finalFullScreenSize || picture.window?.inLiveResize == false,
              let last = session.display else { return }
        if pictureSize != appliedPictureSize || picture.bounds.size != fittedWindowSize {
            fittedWindowSize = nil
        } else if fittedWindowSize != nil, session.renderer?.videoSize != fittedVideoSize {
            // A new full-screen frame can arrive after the exit animation.
            fitWindowToPicture()
        }
        let d = display
        if d != pendingSize { pendingSize = d; pendingSince = Date() }
        if pictureSize != appliedPictureSize {
            applyDisplay(d)
        } else if pictureSize == .window && fittedWindowSize == nil {
            if d != last, finalFullScreenSize || Date().timeIntervalSince(pendingSince) >= 1 { applyDisplay(d) }
        } else if d.refresh != last.refresh {
            var fixed = last
            fixed.refresh = d.refresh
            applyDisplay(fixed)
        }
    }

    func connect(password: String? = nil, unlockKey: HostUnlockKey? = nil, placement: ViewerSession.Placement? = nil, wake: Bool = true) {
        guard !ended else { return }
        if password == nil { session.letIn = nil }
        profile = computerProfile(computer) ?? globalPictureProfile()
        profileRevision = readSettingsRevision()
        let order = profile.decoders(ViewerSession.hardwareDecoders)
        guard !order.isEmpty else { failure = ViewerText("No compatible hardware decoder is available.", "Kein geeigneter Hardwaredecoder verfügbar."); return }
        let c = ComputerStore()[computer.id] ?? computer
        guard c.address == computer.address else {
            failure = ViewerText("The computer address has changed. Select the computer again.", "Die Computeradresse wurde geändert. Bitte wähle den Computer erneut aus.")
            return
        }
        let currentKey = HostUnlockKey.confirmed(computer)
        if password != nil {
            guard let unlockKey, unlockKey == currentKey,
                  ViewerSession.key(for: c.address) == unlockKey.endpoint else {
                session.letIn = nil
                failure = ViewerText("The computer identity has changed. Reconnect to verify it.", "Die Computerzuordnung hat sich geändert. Bitte erneut verbinden.")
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
                        decoders: order.joined(separator: ","), placement: placement ?? c.place, unlock: password,
                        unlockPin: unlockPeer?.fingerprint, attachOnly: c.wayIn == "attach",
                        pictureProfile: profile.policy)
    }

    @discardableResult
    func reconnectForProfileChange() -> Bool {
        profileRevision = readSettingsRevision()
        guard (computerProfile(computer) ?? globalPictureProfile()) != profile else { return false }
        let placement = session.placement
        finishDuration()
        hidePicture()
        session.disconnect()
        connect(placement: placement, wake: false)
        return true
    }

    func updateRecord(_ change: (inout SavedComputer) -> Void) {
        let fresh = ComputerStore()
        guard fresh.storageError == nil, fresh[computer.id]?.address == computer.address else { return }
        fresh.update(computer.id, change)
    }

    func needsPairing(_ reason: String) -> Bool {
        session.mustPairAgain || reason.contains("isn't paired yet") || reason.localizedCaseInsensitiveContains("this device isn't paired")
    }

    func stateChanged(_ state: ViewerSession.State) {
        guard !ended else { return }
        switch state {
        case .connecting:
            waitingForPictureSince = nil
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
        secondDisplay?.close()
        filePanel?.cancel(nil)
        hidePrimaryPicture()
    }

    private func hidePrimaryPicture() {
        fittedWindowSize = nil
        keyboard.suspend()
        activeMenu?.cancelTracking()
        volumePopover?.close()
        if !clip.isHidden { hostView?.window?.makeFirstResponder(hostView); clip.isHidden = true }
        resetHover()
        restorePresentation()
        if let chrome, let window = picture.window { chrome.apply(to: window, session: false) }
        chrome = nil
        controlsFocused = false
    }

    func askUnlock(message: ViewerText? = nil) {
        guard let details = session.lockedAsk, prompt == nil, unlockAuthorization == nil, !ended,
              let window = picture.window, window.attachedSheet == nil else { return }
        guard let key = unlockPeer, key == HostUnlockKey.confirmed(computer) else {
            failure = ViewerText("Reconnect to verify the computer’s identity before unlocking it.", "Bestätige die Identität des Computers erneut, bevor du ihn entsperrst. Bitte neu verbinden.")
            return
        }
        let vault = HostUnlockVault.current
        let a = NSAlert()
        prompt = a
        let field = NSSecureTextField(frame: NSRect(x: 0, y: 0, width: 285, height: 24))
        let keep = NSButton(checkboxWithTitle: "", target: nil, action: nil)
        keep.state = .off
        keep.isEnabled = LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: nil)
        let stack = NSStackView(views: [field, keep])
        stack.orientation = .vertical
        stack.alignment = .leading
        field.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
        a.accessoryView = stack
        a.window.initialFirstResponder = field
        let unlock = a.addButton(withTitle: "")
        let cancel = a.addButton(withTitle: "")
        cancel.keyEquivalent = "\u{1b}"
        let hasSaved = vault.has(key)
        let useSaved = hasSaved ? a.addButton(withTitle: "") : nil
        let removeSaved = hasSaved ? a.addButton(withTitle: "") : nil
        refreshPrompt = {
            a.messageText = viewerText("Unlock computer", "Computer entsperren")
            a.informativeText = [message?.localized, sessionDiagnostic(details)].compactMap { $0 }.joined(separator: "\n\n")
            field.placeholderString = viewerText("Computer password", "Kennwort des Computers")
            keep.title = viewerText("Save in Keychain after unlocking", "Nach erfolgreichem Entsperren im Schlüsselbund sichern")
            unlock.title = viewerText("Unlock", "Entsperren")
            cancel.title = viewerText("Cancel", "Abbrechen")
            useSaved?.title = viewerText("Use saved password", "Gespeichertes Kennwort verwenden")
            removeSaved?.title = viewerText("Remove saved password", "Gespeichertes Kennwort entfernen")
            stack.frame.size = stack.fittingSize
            a.layout()
        }
        refreshPrompt?()
        a.beginSheetModal(for: window) { [weak self] answer in
            defer { field.stringValue = "" }
            guard let self, !self.ended, self.prompt === a else { return }
            self.prompt = nil
            self.refreshPrompt = nil
            guard self.session.lockedAsk == details, HostUnlockKey.confirmed(self.computer) == key else { return }
            switch answer {
            case .alertFirstButtonReturn:
                let password = field.stringValue
                guard !password.isEmpty else { return self.askUnlock(message: ViewerText("Enter the password.", "Bitte das Kennwort eingeben.")) }
                if keep.state == .on {
                    vault.rememberAfterUnlock(password, key: key, session: self.session) { [weak self] in
                        guard let self else { return false }
                        return !self.ended && HostUnlockKey.confirmed(self.computer) == key
                    }
                }
                self.connect(password: password, unlockKey: key, placement: self.session.placement)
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
                    if let password { self.connect(password: password, unlockKey: key, placement: self.session.placement) }
                    else { self.askUnlock(message: ViewerText("The saved password was not used.", "Gespeichertes Kennwort wurde nicht verwendet.")) }
                }
            case NSApplication.ModalResponse(rawValue: NSApplication.ModalResponse.alertThirdButtonReturn.rawValue + 1):
                let cleared = vault.forget(key.id)
                self.askUnlock(message: cleared ? ViewerText("Saved password removed.", "Gespeichertes Kennwort entfernt.")
                    : ViewerText("The password could not be removed.", "Kennwort konnte nicht entfernt werden."))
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
                text = viewerText("Waiting for receipt · ", "Warte auf Empfangsbestätigung · ") + transfer.name
            } else {
                let percent = transfer.size > 0 ? " · \(Int(min(100.0, 100.0 * Double(transfer.moved) / Double(transfer.size)))) %" : ""
                text = (transfer.incoming ? viewerText("Receiving ", "Empfange ") : viewerText("Sending ", "Sende ")) + transfer.name + percent
            }
        case .done(let place):
            text = transfer.incoming ? viewerText("Saved: ", "Gespeichert: ") + place : viewerText("Sent: ", "Übertragen: ") + transfer.name
        case .failed(let reason):
            text = transfer.name + " · " + transfer.failureMessage(reason)
        }
        transferLabel.stringValue = fileQueue.waitingCount > 0 ? text + viewerText(" · \(fileQueue.waitingCount) queued", " · \(fileQueue.waitingCount) wartend") : text
        transferLabel.isHidden = false
    }

    var canRetryMirror: Bool {
        guard !ended, failure == nil, session.secondFactor == nil else { return false }
        switch session.state {
        case .failed:
            return session.mirrorAvailableAfterDisplayFailure
        case .streaming:
            guard session.placement != .mirror, session.has("mirror"), session.has("placement"),
                  session.renderer?.videoSize == nil, let waitingForPictureSince else { return false }
            return ProcessInfo.processInfo.systemUptime - waitingForPictureSince >= 12
        default:
            return false
        }
    }

    func status() -> SessionStatus {
        let revision = machinesRevision()
        if libraryRevision != revision {
            libraryRevision = revision
            if let saved = ComputerStore()[computer.id], saved.address == computer.address { displayName = saved.name }
        }
        if let failure { return SessionStatus(phase: "failed", message: failure.localized) }
        if let ask = session.secondFactor {
            waitingForPictureSince = nil
            hidePicture()
            return SessionStatus(phase: "connecting", message: viewerText("Authentication code required", "Authentifizierungscode erforderlich"), secondFactor: ask.left)
        }
        switch session.state {
        case .idle: return SessionStatus(phase: "connecting", message: viewerText("Authenticating locally…", "Lokale Anmeldung …"))
        case .connecting:
            if let code = session.pairingCode {
                return SessionStatus(phase: "connecting", message: viewerText("Confirm pairing on the computer.", "Kopplung auf dem Computer bestätigen."), pairingCode: code)
            }
            let stages = [
                viewerText("Resolving address…", "Adresse wird aufgelöst …"),
                viewerText("Checking identity…", "Identität wird geprüft …"),
                viewerText("Negotiating session…", "Sitzung wird ausgehandelt …"),
                viewerText("Preparing display…", "Bildschirm wird vorbereitet …"),
            ]
            return SessionStatus(phase: "connecting", message: session.loggingIn ? viewerText("Signing in to the computer…", "Anmeldung auf dem Computer läuft …") : stages[min(max(session.stage, 0), 3)])
        case .failed(let reason):
            if let locked = session.lockedAsk {
                return SessionStatus(phase: "failed", message: sessionDiagnostic(locked), problem: "native-unlock")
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
            return SessionStatus(phase: "failed", message: sessionDiagnostic(reason), problem: problem, canRetryMirror: canRetryMirror)
        case .streaming:
            if profileRevision != readSettingsRevision(), reconnectForProfileChange() {
                return SessionStatus(phase: "connecting", message: viewerText("Negotiating picture profile…", "Bildprofil wird ausgehandelt …"))
            }
            if session.renderer?.videoSize == nil {
                if waitingForPictureSince == nil { waitingForPictureSince = ProcessInfo.processInfo.systemUptime }
                return SessionStatus(phase: "connecting", message: viewerText("Waiting for the first frame from \(displayName)…", "Warte auf das erste Bild von \(displayName) …"),
                                     canRetryMirror: canRetryMirror)
            }
            waitingForPictureSince = nil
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
            var parts = [s.size, s.codec, s.chroma].filter { !$0.isEmpty }
            if session.streamHDR { parts.append("HDR") }
            let fps = Int(s.shownFps.rounded())
            let viewOnly = !session.has("input") || session.viewOnly
            let viewOnlyLabel = viewerText("View only", "Nur ansehen")
            parts.append("\(fps) fps")
            if viewOnly { parts.append(viewOnlyLabel) }
            if let notice = session.displayedNotice, !ViewerSession.isViewOnlyNotice(notice) { parts.append(notice) }
            let detail = parts.joined(separator: " · ")
            let caption = [s.size, viewOnly ? viewOnlyLabel : ""]
                .filter { !$0.isEmpty }.joined(separator: " · ")
            if capsule.toolTip != detail { capsule.toolTip = detail }
            let fullScreen = picture.window?.styleMask.contains(.fullScreen) == true
            let rate = viewOnly ? nil : frameRate
            if frameRate.value != fps { frameRate.value = fps }
            if capsule.rootView.caption != caption || capsule.rootView.rate !== rate
                || capsule.rootView.fullScreen != fullScreen || capsule.rootView.name != displayName {
                capsule.rootView = LiveCapsule(owner: self, name: displayName, caption: caption, rate: rate, fullScreen: fullScreen)
            }
            return SessionStatus(phase: "streaming", message: detail,
                                 pairedFingerprint: pairedFingerprint, disconnectRequested: disconnectRequested)
        }
    }

    func dismissPrompt() {
        session.letIn = nil
        unlockAuthorization?.invalidate()
        unlockAuthorization = nil
        refreshPrompt = nil
        guard let a = prompt else { return }
        prompt = nil
        picture.window?.endSheet(a.window, returnCode: .abort)
    }

    func focusChanged(_ active: Bool) {
        if !active {
            keyboard.suspend()
            localShortcutCodes.removeAll()
            restorePresentation()
        }
        session.setInteractionActive(active)
        if active { syncPresentation() }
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

    @objc private func fullScreenResized() {
        guard !clip.isHidden, let window = picture.window,
              window.styleMask.contains(.fullScreen), let screen = window.screen,
              window.frame == screen.frame else { return }
        window.contentView?.layoutSubtreeIfNeeded()
        guard picture.bounds.size == window.contentView?.bounds.size else { return }
        updateDisplay(finalFullScreenSize: true)
    }

    @objc private func fullScreenSettled(_ event: Notification) {
        modeChanged()
        guard !clip.isHidden else { return }
        picture.window?.contentView?.layoutSubtreeIfNeeded()
        fittedWindowSize = nil
        if event.name == NSWindow.didExitFullScreenNotification, canSizeDisplay,
           pictureSize == .window, let last = session.display {
            let current = display
            if current.width < last.width || current.height < last.height {
                fittedWindowSize = picture.bounds.size
                fitWindowToPicture()
            }
        }
        updateDisplay(finalFullScreenSize: true)
    }

    private func modeChanged() {
        guard let chrome, let window = picture.window, !clip.isHidden else { return }
        volumePopover?.close()
        resetHover()
        leavingFullScreen = false
        chrome.apply(to: window, session: true)
        syncPresentation()
    }

    private func syncPresentation() {
        guard session.interactionActive, let window = picture.window, !clip.isHidden, !leavingFullScreen else { return }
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

    private func inRevealArea(_ point: NSPoint, in window: NSWindow, keeping: Bool) -> Bool {
        let frame = window.frame
        let cursor = window.convertPoint(toScreen: point)
        let left = frame.minX + frame.width / 3
        let right = frame.maxX - frame.width / 3
        let fullScreen = window.styleMask.contains(.fullScreen)
        let screenTop = fullScreen ? window.screen?.frame.maxY : nil

        if keeping {
            let controls = window.convertToScreen(capsule.convert(capsule.bounds, to: nil))
            let padding: CGFloat = 12
            // The approach spans the reveal strip and the entire capsule, even when either is wider.
            return cursor.x >= max(frame.minX, min(left, controls.minX - padding))
                && cursor.x <= min(frame.maxX, max(right, controls.maxX + padding))
                && cursor.y >= max(frame.minY, controls.minY - padding)
                && cursor.y <= max(frame.maxY, screenTop ?? frame.maxY)
        }

        guard (left...right).contains(cursor.x) else { return false }
        func atTop(_ edge: CGFloat) -> Bool { (edge - 4...edge).contains(cursor.y) }
        if atTop(frame.maxY) { return true }
        guard fullScreen else { return false }
        // Fullscreen content can start below a notch. Both edges can receive the pointer.
        let drawableTop = window.convertToScreen(clip.convert(clip.bounds, to: nil)).maxY
        return atTop(drawableTop) || screenTop.map(atTop) == true
    }

    private func updateHover(at point: NSPoint) {
        guard !clip.isHidden, activeMenu == nil, volumePopover == nil, let window = picture.window, window.isKeyWindow else { return }
        let available = !picture.capturing && window.attachedSheet == nil
        let pinned = !window.styleMask.contains(.fullScreen) && !gpuiSlideInControls()
        if available && pinned {
            setControls(true)
        } else if !available || !inRevealArea(point, in: window, keeping: controlsVisible) {
            dwell?.invalidate()
            dwell = nil
            setControls(false)
        } else if !controlsVisible, dwell == nil, NSEvent.pressedMouseButtons == 0 {
            dwell = Timer.scheduledTimer(withTimeInterval: 0.30, repeats: false) { [weak self] _ in
                guard let self else { return }
                self.dwell = nil
                guard !self.clip.isHidden, window.isKeyWindow, window.attachedSheet == nil, !self.picture.capturing,
                      NSEvent.pressedMouseButtons == 0,
                      self.inRevealArea(window.mouseLocationOutsideOfEventStream, in: window, keeping: false) else { return }
                self.setControls(true)
                self.updateHover(at: window.mouseLocationOutsideOfEventStream)
            }
        }
        let overControls = capsule.containsControl(at: point)
        if window.firstResponder === clip { return }
        if overControls != controlsFocused {
            controlsFocused = overControls
            window.makeFirstResponder(overControls ? hostView : picture)
        }
    }

    @MainActor private func route(_ e: NSEvent) -> NSEvent? {
        if e.type == .keyDown, e.keyCode == 53, let popover = volumePopover,
           e.window === picture.window || e.window === popover.contentViewController?.view.window {
            localShortcutCodes.insert(e.keyCode)
            popover.close()
            return nil
        }
        guard session.interactionActive, let window = picture.window, let source = e.window, source.isKeyWindow,
              (source === window && !clip.isHidden) || source === secondDisplay?.window, !ended,
              source.attachedSheet == nil, activeMenu == nil, volumePopover == nil else { return e }
        if e.type == .keyDown && !keyboard.allowsLocalShortcutRouting { return e }
        if source === window, let stats = statistics?.metal, stats.visible,
           (picture.capturing || e.type != .leftMouseDown || !capsule.containsControl(at: e.locationInWindow)),
           stats.route(e, captured: picture.capturing) {
            if e.type == .keyDown { localShortcutCodes.insert(e.keyCode) }
            return nil
        }
        if e.type == .keyDown || e.type == .keyUp {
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

    @objc private func languageChanged() {
        let old = capsule.rootView
        capsule.rootView = LiveCapsule(owner: self, name: displayName, caption: old.caption, rate: old.rate, fullScreen: old.fullScreen)
        refreshMenu?()
        refreshPrompt?()
        secondDisplay?.updateTitle(name: displayName)
        if let filePanel { localizeFilePanel(filePanel) }
        if let controller = volumePopover?.contentViewController as? NSHostingController<SessionVolumeControls> {
            controller.rootView = SessionVolumeControls(session: session)
        }
        _ = status()
    }

    private func localizeFilePanel(_ panel: NSOpenPanel) {
        panel.prompt = viewerText("Send", "Senden")
        panel.message = viewerText("Send files to \(displayName)", "Dateien an \(displayName) senden")
    }

    fileprivate func options(_ category: Int32, under anchor: NSView) {
        guard !ended, let window = picture.window, anchor.window === window, !clip.isHidden, window.attachedSheet == nil,
              case .streaming = session.state else { return }
        guard let menu = makeMenu(category, window: window) else { return }
        refreshMenu = { [weak self, weak menu, weak window] in
            guard let self, let menu, let window, let fresh = self.makeMenu(category, window: window) else { return }
            menu.updateTitles(from: fresh)
        }
        activeMenu = menu
        let y = anchor.isFlipped ? anchor.bounds.maxY + 10 : anchor.bounds.minY - 10
        menu.popUp(positioning: nil, at: NSPoint(x: 0, y: y), in: anchor)
        refreshMenu = nil
        activeMenu = nil
    }

    private func makeMenu(_ category: Int32, window: NSWindow) -> NSMenu? {
        let menu = NSMenu()
        menu.autoenablesItems = false
        func item(_ title: String, enabled: Bool = true, checked: Bool? = nil, _ action: @escaping () -> Void) {
            menu.addItem(SessionMenuItem(title, enabled: enabled, checked: checked, perform: action))
        }
        switch category {
        case 0:
            let current = session.placement
            let placements: [(ViewerSession.Placement, String)] = [
                (.extend, viewerText("Additional display", "Zusatzbildschirm")), (.main, viewerText("Main display", "Hauptbildschirm")),
                (.only, viewerText("Only display", "Einziger Bildschirm")), (.mirror, viewerText("Mirror the main monitor", "Hauptmonitor spiegeln")),
            ]
            for (p, label) in placements {
                let feature = p == .mirror ? "mirror" : "placement"
                item(label, enabled: session.has("configure") && session.has(feature), checked: p == current) { [self] in
                    guard session.has(feature), session.reconfigure(placement: p) else { return }
                    updateRecord { $0.place = p }
                }
            }
            menu.addItem(.separator())
            item(secondDisplay == nil ? viewerText("Open second display", "Zweiten Bildschirm öffnen") : viewerText("Close second display", "Zweiten Bildschirm schließen"),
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
            item(viewerText("Fit window to video", "Fenster an Videobild anpassen"), enabled: !window.styleMask.contains(.fullScreen) && session.renderer?.videoSize != nil) { [self] in
                fitWindowToPicture()
            }
            item(window.styleMask.contains(.fullScreen) ? viewerText("Exit full screen", "Vollbild verlassen") : viewerText("Enter full screen", "Vollbild öffnen")) {
                window.toggleFullScreen(nil)
            }
            menu.addItem(.separator())
            item(viewerText("Save preview image", "Vorschaubild speichern"), enabled: session.renderer?.videoSize != nil) { [self] in
                guard !ended, case .streaming = session.state, let image = session.renderer?.snapshot() else {
                    session.showNotice(ViewerText("No frame is available for the preview yet.", "Es ist noch kein Bild für die Vorschau verfügbar."))
                    return
                }
                if let error = saveMachineThumbnail(image, for: computer) { session.notice = error }
                else { session.showNotice(ViewerText("Preview image saved.", "Vorschaubild gespeichert.")) }
            }
        case 1:
            menu.addItem(.sectionHeader(title: viewerText("Picture profile · changing reconnects", "Bildprofil · Wechsel verbindet neu")))
            let own = computerProfile(computer)
            for choice in [nil] + MacPictureProfile.allCases.map(Optional.some) {
                let label = choice?.title ?? viewerText("Global default · ", "Globale Vorgabe · ") + globalPictureProfile().title
                item(label, checked: own == choice) { [self] in
                    guard own != choice,
                          applyPictureSetting(settingsComputerWrite(computer.id.uuidString, "quality", choice?.rawValue ?? "default")) else { return }
                    reconnectForProfileChange()
                }
            }
            menu.addItem(.separator())
            let sizes = menu.choices(viewerText("Resolution", "Auflösung"), enabled: canSizeDisplay)
            if fittedWindowSize != nil {
                sizes.addItem(SessionMenuItem(viewerText("Match window size now", "Jetzt an Fenstergröße anpassen")) { [self] in
                    fittedWindowSize = nil
                    updateDisplay(finalFullScreenSize: true)
                })
                sizes.addItem(.separator())
            }
            let choices: [(ViewerSession.PictureSize, String)] = [
                (.window, viewerText("Follow window size", "Fenstergröße laufend übernehmen")), (.own, viewerText("Use window size once", "Fenstergröße einmal übernehmen")),
                (.lines1440, viewerText("Up to 1440 pixels (short edge)", "Bis zu 1440 Pixel (kurze Seite)")), (.lines1080, viewerText("Up to 1080 pixels (short edge)", "Bis zu 1080 Pixel (kurze Seite)")),
            ]
            for (size, label) in choices {
                sizes.addItem(SessionMenuItem(label, checked: pictureSize == size) { [self] in
                    guard canSizeDisplay, applyPictureSetting(settingsComputerWrite(computer.id.uuidString, "size", String(size.rawValue))) else { return }
                    fittedWindowSize = nil
                    applyDisplay(display)
                })
            }
            let native = panelDisplay.refresh
            let cap = profile.policy.refreshCap ?? native
            let full = min(native, cap)
            let refresh = menu.choices(viewerText("Refresh rate", "Bildwiederholrate"), enabled: canSizeDisplay && full > 60)
            for (useFull, label) in [(true, viewerText("Display refresh rate · up to \(full) Hz", "Bildschirmrate · bis zu \(full) Hz")), (false, viewerText("Limit to 60 Hz", "Auf 60 Hz begrenzen"))] {
                refresh.addItem(SessionMenuItem(label, checked: useFull == (ViewerPrefs.fullRefresh || full <= 60)) { [self] in
                    guard canSizeDisplay, applyPictureSetting(settingsWrite(ViewerPrefs.fullRefreshKey, String(useFull))) else { return }
                    let current = display
                    var d = pictureSize == .window && fittedWindowSize == nil ? current : (session.display ?? current)
                    d.refresh = current.refresh
                    applyDisplay(d)
                    secondDisplay?.requestSize()
                })
            }
            let canHDR = ViewerSession.screenHeadroom > 1.05 && session.has("hdr") && canSizeDisplay
            item(viewerText("Request HDR", "HDR anfordern"), enabled: canHDR, checked: ViewerPrefs.hdr && canHDR) { [self] in
                guard session.has("hdr"), canSizeDisplay, applyPictureSetting(settingsWrite(ViewerPrefs.hdrKey, String(!ViewerPrefs.hdr))) else { return }
                applyDisplay(session.display ?? display)
            }
            let rates = menu.choices(viewerText("Bitrate limit", "Bitratenlimit"), enabled: session.has("configure"))
            let limits = Set(ViewerSession.BitrateCap.choices.map { $0 * 1_000_000 } + [session.bitrateLimit])
            for bits in limits.sorted() {
                let label = bits == 0 ? viewerText("Automatic", "Automatisch") : String(format: "%g Mbit/s", Double(bits) / 1_000_000)
                rates.addItem(SessionMenuItem(label,
                                              checked: bits == session.bitrateLimit) { [self] in session.setBitrateLimit(bits) })
            }
            if let renderer = session.renderer {
                item(viewerText("Prefer newest frame when delayed (experimental)", "Bei Rückstau neuestes Bild bevorzugen (experimentell)"),
                     checked: renderer.adaptivePresentation) {
                    renderer.adaptivePresentation.toggle()
                    UserDefaults.standard.set(renderer.adaptivePresentation, forKey: "adaptivePresentation")
                }
            }
            item(viewerText("Connection statistics", "Verbindungsstatistik"), checked: session.showStats) { [self] in session.showStats.toggle() }
        case 2:
            let input = session.has("input")
            let mac = session.client?.host.os == "macos"
            item(viewerText("View only", "Nur ansehen"), enabled: input, checked: session.viewOnly) { [self] in session.viewOnly.toggle() }
            if !mac { item(viewerText("PC keyboard layout", "PC-Tastaturbelegung"), enabled: input, checked: session.pcKeyboard) { [self] in session.pcKeyboard.toggle() } }
            item(viewerText("Capture mouse (⌃⌥ to release)", "Maus einfangen (⌃⌥ zum Freigeben)"), enabled: input && !session.viewOnly, checked: InputSettings.captured) { [self] in
                if let error = settingsWrite(InputSettings.capturedKey, String(!InputSettings.captured)) {
                    session.notice = String(cString: error)
                    free(error)
                }
            }
            menu.addItem(.separator())
            menu.addItem(.sectionHeader(title: viewerText("Send keyboard shortcut", "Tastenkombination senden")))
            let chords: [(String, [UInt16])] = mac
                ? [(viewerText("Switch apps · ⌘Tab", "App wechseln · ⌘Tab"), [0xE3, 0x2B]), (viewerText("Spotlight · ⌘Space", "Spotlight · ⌘Leertaste"), [0xE3, 0x2C]),
                   (viewerText("Quit active app · ⌘Q", "Aktive App beenden · ⌘Q"), [0xE3, 0x14]),
                   (viewerText("Force Quit… · ⌥⌘Esc", "Sofort beenden … · ⌥⌘Esc"), [0xE2, 0xE3, 0x29]),
                   (viewerText("Lock · ⌃⌘Q", "Sperren · ⌃⌘Q"), [0xE0, 0xE3, 0x14])]
                : [(viewerText("Ctrl–Alt–Delete", "Strg–Alt–Entf"), [0xE0, 0xE2, 0x4C]), ("Super / Windows", [0xE3]),
                   (viewerText("Switch windows · Alt–Tab", "Fenster wechseln · Alt–Tab"), [0xE2, 0x2B]),
                   (viewerText("Close window · Alt–F4", "Fenster schließen · Alt–F4"), [0xE2, 0x3D]),
                   (viewerText("Lock screen · Super–L", "Bildschirm sperren · Super–L"), [0xE3, 0x0F]), (viewerText("Screenshot · Print Screen", "Bildschirmfoto · Druck"), [0x46])]
            for (label, chord) in chords {
                item(label, enabled: input && !session.viewOnly) { [self] in session.chord(chord) }
            }
        case 3:
            item(viewerText("Stream audio", "Ton übertragen"), enabled: session.has("sound"), checked: session.soundOn) { [self] in session.setSound(!session.soundOn) }
            item(viewerText("Share microphone", "Mikrofon teilen"), enabled: session.has("mic"), checked: session.micOn) { [self] in session.setMic(!session.micOn) }
            item(viewerText("Share camera", "Kamera teilen"), enabled: session.has("camera"), checked: session.cameraOn) { [self] in session.setCamera(!session.cameraOn) }
            item(viewerText("Share clipboard", "Zwischenablage teilen"), enabled: session.has("clipboard"), checked: session.clipboardOn) { [self] in session.setClipboard(!session.clipboardOn) }
            item(viewerText("Send files…", "Dateien senden …"), enabled: fileQueue.allowed) { [self] in file() }
            if let current = fileQueue.current, current.canCancel {
                item(viewerText("Cancel current transfer", "Laufenden Versand abbrechen")) { current.cancel() }
            }
            if fileQueue.waitingCount > 0 {
                item(viewerText("Discard queued files (\(fileQueue.waitingCount))", "Wartende Dateien verwerfen (\(fileQueue.waitingCount))")) { [self] in fileQueue.discardWaiting() }
            }
        default: return nil
        }
        return menu
    }

    func fitWindowToPicture() {
        guard let window = picture.window, !window.styleMask.contains(.fullScreen), let screen = window.screen,
              let video = session.renderer?.videoSize, video.width > 0, video.height > 0 else { return }
        let frame = window.frame, available = screen.visibleFrame
        let margin = NSSize(width: frame.width - picture.bounds.width, height: frame.height - picture.bounds.height)
        // A wide desktop may need more width to satisfy the window's minimum
        // height. Letting AppKit clamp only the height would leave black bars.
        let aspect = video.width / video.height
        let minimum = window.contentMinSize
        let preferred = max(picture.bounds.width, minimum.width, minimum.height * aspect)
        let width = min(preferred, available.width - margin.width, (available.height - margin.height) * aspect)
        guard width > 0 else { return }
        let height = (width / aspect).rounded() + margin.height
        let fittedWidth = width.rounded() + margin.width
        let x = min(frame.minX, available.maxX - fittedWidth)
        let fitted = NSRect(x: max(available.minX, x), y: frame.maxY - height, width: fittedWidth, height: height)
        if fitted != frame {
            window.setFrame(window.constrainFrameRect(fitted, to: screen), display: true)
            window.contentView?.layoutSubtreeIfNeeded()
        }
        if fittedWindowSize != nil {
            fittedWindowSize = picture.bounds.size
            fittedVideoSize = video
        }
    }

    @objc func file() {
        guard fileQueue.allowed, let window = picture.window, window.attachedSheet == nil else { return }
        let panel = NSOpenPanel()
        filePanel = panel
        panel.allowsMultipleSelection = true
        panel.canChooseDirectories = false
        localizeFilePanel(panel)
        panel.beginSheetModal(for: window) { [weak self] answer in
            guard let self, !self.ended else { return }
            self.filePanel = nil
            guard answer == .OK, self.fileQueue.allowed else { return }
            if !self.fileQueue.enqueue(panel.urls) {
                self.session.showNotice(ViewerText("Select regular files.", "Bitte reguläre Dateien auswählen."))
            }
        }
    }
}

@_cdecl("rm_live_start")
public func liveStart(_ raw: UnsafeRawPointer, _ selected: UnsafePointer<CChar>, _ mirrorAddress: UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>? {
    let sessions = LiveSessions.shared
    guard sessions.windows[raw] == nil else { return strdup(viewerText("This window already has a session.", "Dieses Fenster hat bereits eine Sitzung.")) }
    let store = ComputerStore()
    if let error = store.storageError { return strdup(error) }
    guard let id = UUID(uuidString: String(cString: selected)), let c = store[id] else {
        return strdup(viewerText("The selected computer is no longer available.", "Der ausgewählte Computer ist nicht mehr verfügbar."))
    }
    guard !sessions.windows.values.contains(where: { $0.computer.id == id }) else {
        return strdup(viewerText("A session is already open for this computer.", "Für diesen Computer ist bereits eine Sitzung geöffnet."))
    }
    if let mirrorAddress, c.address != String(cString: mirrorAddress) {
        return strdup(viewerText("The computer address has changed. Select the computer again.", "Die Computeradresse wurde geändert. Bitte wähle den Computer erneut aus."))
    }
    do {
        sessions.windows[raw] = try LiveWindow(view: view(raw), computer: c, mirrorOnce: mirrorAddress != nil)
        sessions.updateFocus(NSApp.keyWindow)
        return nil
    } catch { return strdup(String(describing: error)) }
}

@_cdecl("rm_live_can_retry_mirror")
public func liveCanRetryMirror(_ handle: UnsafeRawPointer) -> Bool {
    LiveSessions.shared.windows[handle]?.canRetryMirror == true
}

@_cdecl("rm_live_status")
public func liveStatus(_ handle: UnsafeRawPointer) -> UnsafeMutablePointer<CChar>? {
    guard let live = LiveSessions.shared.windows[handle] else { return nil }
    var status = live.status()
    status.name = live.displayName
    return json(status)
}

@_cdecl("rm_live_second_factor")
public func liveSecondFactor(_ handle: UnsafeRawPointer, _ raw: UnsafePointer<CChar>, _ remember: Bool) {
    guard let live = LiveSessions.shared.windows[handle], live.session.secondFactor != nil else { return }
    live.session.answerSecondFactor(code: String(cString: raw), remember: remember)
}

@_cdecl("rm_live_unlock_prompt")
public func liveUnlockPrompt(_ handle: UnsafeRawPointer) {
    let live = LiveSessions.shared.windows[handle]
    DispatchQueue.main.async { [weak live] in live?.askUnlock() }
}

@_cdecl("rm_live_end")
public func liveEnd(_ handle: UnsafeRawPointer) { LiveSessions.shared.end(handle) }

@_cdecl("rm_live_end_all")
public func liveEndAll() {
    let sessions = LiveSessions.shared
    for handle in Array(sessions.windows.keys) { sessions.end(handle) }
}
