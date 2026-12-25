// One viewing session: a source of frames (a host through the core, or a recording), the
// decoder, the renderer, and the numbers for the stats overlay.
#if os(macOS)
import AppKit
#else
import UIKit
#endif
import AVFoundation
import Combine
import CoreMedia
import Foundation
import Network
import QuartzCore
import RemotemanCore
import VideoToolbox

final class ViewerSession: ObservableObject {
    /// Device permission and capture startup. Routing and sending always belong to this session.
    struct Capture<Sender> {
        let allowed: (@escaping (Bool) -> Void) -> Void
        let start: (Sender) -> ViewerText?
    }

    private let microphoneCapture: Capture<MicSender>
    private let cameraCapture: Capture<CameraSender>

    init(microphoneCapture: Capture<MicSender> = .init(allowed: MicSender.allowed, start: { $0.start() }),
         cameraCapture: Capture<CameraSender> = .init(allowed: CameraSender.allowed, start: { $0.start() })) {
        self.microphoneCapture = microphoneCapture
        self.cameraCapture = cameraCapture
    }

    enum State: Equatable {
        case idle
        case connecting(String)
        case streaming(String)
        case failed(String)
    }

    struct Display: Equatable {
        var width: Int
        var height: Int
        var scale: Float
        var refresh: Int
    }

    /// Which side of the computer's other displays a second display sits on, chosen per computer.
    enum SecondSide: UInt8, CaseIterable, Identifiable {
        case right = 0, left, above, below
        var id: UInt8 { rawValue }
        var label: String { ["To the right", "To the left", "Above", "Below"][Int(rawValue)] }
        static func saved(for host: String) -> SecondSide {
            SecondSide(rawValue: UInt8(UserDefaults.standard.integer(forKey: "secondSide." + host))) ?? .right
        }
        func save(for host: String) { UserDefaults.standard.set(Int(rawValue), forKey: "secondSide." + host) }
    }

    /// How many pixels to ask a computer for, chosen per computer: this screen's own, or the same
    /// shape with its shorter side held to 1440 or 1080. The scale shrinks by the same factor
    /// (it may fall below 1), so things keep their size on this screen. Fewer pixels are quicker
    /// to encode: a Mac's encoder takes about 16 ms over 3840×2160, twice a 120 Hz frame.
    enum PictureSize: Int, CaseIterable, Identifiable {
        case own = 0, lines1440 = 1440, lines1080 = 1080
        /// The Mac app only: the window's own pixels, asked for again when the window has been
        /// resized and still for a second. (On iPhone and iPad the app's area is always followed.)
        case window = -1
        var id: Int { rawValue }
        /// What this device offers.
        static var choices: [PictureSize] {
            #if os(macOS)
            [.own, .window, .lines1440, .lines1080]
            #else
            [.own, .lines1440, .lines1080]
            #endif
        }
        var label: String {
            #if os(macOS)
            if self == .own { return "The window's size when connecting" }
            #endif
            switch self {
            case .window: return "The window's size, as it changes"
            case .own: return "This screen's own"
            case .lines1440: return "Up to 1440 lines"
            case .lines1080: return "Up to 1080 lines"
            }
        }
        /// The choice remembered for a computer. Where none was made, the Mac's window is
        /// followed (as the Windows viewer does): a window that is resized and keeps its old
        /// picture reads as resizing not working.
        static func saved(for host: String) -> PictureSize {
            #if os(macOS)
            followOnce()
            #endif
            guard let v = UserDefaults.standard.object(forKey: "pictureSize." + host) as? Int else {
                #if os(macOS)
                return .window
                #else
                return .own
                #endif
            }
            return PictureSize(rawValue: v) ?? .own
        }
        func save(for host: String) { UserDefaults.standard.set(rawValue, forKey: "pictureSize." + host) }
        #if os(macOS)
        /// Once: an old saved 0 follows the window now (PictureSizeMigration.swift).
        static func followOnce() { followWindowOnce(UserDefaults.standard) }
        #endif
        func fit(_ d: Display) -> Display {
            let short = min(d.width, d.height)
            guard rawValue > 0, short > rawValue else { return d }
            let f = Double(rawValue) / Double(short)
            func even(_ v: Int) -> Int { max(2, Int((Double(v) * f / 2).rounded()) * 2) }
            return Display(width: even(d.width), height: even(d.height), scale: d.scale * Float(f), refresh: d.refresh)
        }
    }

    /// How many times brighter than SDR white this device's screen can go (1: no HDR), and how
    /// many it shows right now (it changes with the brightness setting and the room).
    static var forcedHeadroom: Float?
    #if os(macOS)
        /// The screen the viewer window is currently on (set by the Mac controller).
        var windowScreen: (() -> NSScreen?)?

        static func screenHeadroom(for screen: NSScreen?) -> Float {
            if let f = forcedHeadroom { return f }
            return Float((screen ?? NSScreen.main)?.maximumPotentialExtendedDynamicRangeColorComponentValue ?? 1)
        }

        static func headroomNow(for screen: NSScreen?) -> Float {
            if let f = forcedHeadroom { return f }
            return Float((screen ?? NSScreen.main)?.maximumExtendedDynamicRangeColorComponentValue ?? 1)
        }
    #endif
    static var screenHeadroom: Float {
        if let f = forcedHeadroom { return f }
        #if os(macOS)
            return Float(NSScreen.main?.maximumPotentialExtendedDynamicRangeColorComponentValue ?? 1)
        #else
            if #available(iOS 16.0, *) { return Float(UIScreen.main.potentialEDRHeadroom) }
            return 1
        #endif
    }
    static var headroomNow: Float {
        if let f = forcedHeadroom { return f }
        #if os(macOS)
            return Float(NSScreen.main?.maximumExtendedDynamicRangeColorComponentValue ?? 1)
        #else
            if #available(iOS 16.0, *) { return Float(UIScreen.main.currentEDRHeadroom) }
            return 1
        #endif
    }
    /// What the hello and configure say about HDR: asked for when the screen can show it and
    /// the person hasn't switched it off.
    static var hdrAsk: Float? {
        if let f = forcedHeadroom { return f > 1.05 ? f : nil }  // a test asking as if it had this headroom
        let h = screenHeadroom
        return ViewerPrefs.hdr && h > 1.05 ? h : nil
    }

    private var currentHDRAsk: Float? {
        if let f = Self.forcedHeadroom { return f > 1.05 ? f : nil }
        #if os(macOS)
            let h = Self.screenHeadroom(for: windowScreen?())
        #else
            let h = Self.screenHeadroom
        #endif
        return ViewerPrefs.hdr && h > 1.05 ? h : nil
    }

    private func currentHeadroomNow() -> Float {
        #if os(macOS)
            return Self.headroomNow(for: windowScreen?())
        #else
            return Self.headroomNow
        #endif
    }

    /// The most a computer's picture may use, chosen per computer, in Mbit/s (0: the computer decides).
    enum BitrateCap {
        static let choices = [0, 20, 50, 100, 150, 300, 500]
        static func label(_ m: Int) -> String { m == 0 ? "Automatic" : "\(m) Mbit/s" }
        static func saved(for host: String) -> Int { UserDefaults.standard.integer(forKey: "bitrateCap." + host) }
        static func save(_ m: Int, for host: String) { UserDefaults.standard.set(m, forKey: "bitrateCap." + host) }
    }

    /// Whether a computer may send a smaller picture while its encoder can't keep up (it scales
    /// the picture down, the display stays as it is), chosen per computer; on unless turned off.
    enum Adapt {
        static func saved(for host: String) -> Bool { UserDefaults.standard.object(forKey: "adapt." + host) as? Bool ?? true }
        static func save(_ on: Bool, for host: String) { UserDefaults.standard.set(on, forKey: "adapt." + host) }
    }

    /// A computer's address as sessions know it (with the port). Handles IPv4, hostnames, and IPv6.
    static func key(for address: String) -> String {
        let trimmed = address.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        if trimmed.hasPrefix("[") {
            if let close = trimmed.firstIndex(of: "]") {
                let after = trimmed.index(after: close)
                if after < trimmed.endIndex, trimmed[after] == ":" { return trimmed }
                return trimmed + ":7791"
            }
            return trimmed
        }
        // Bare IPv6 address (multiple colons, no brackets): bracket it and append default port.
        let colonCount = trimmed.filter { $0 == ":" }.count
        if colonCount > 1 { return "[\(trimmed)]:7791" }
        return colonCount == 1 ? trimmed : trimmed + ":7791"
    }

    /// Where this device's display sits among the host's own.
    enum Placement: String, CaseIterable, Identifiable {
        case extend, main, only
        /// Not a display of this device's at all: the computer's main monitor as it is, at its
        /// own size (a computer that lists "mirror").
        case mirror
        /// The three ways this device's display joins the computer's own.
        static let own: [Placement] = [.extend, .main, .only]
        var id: String { rawValue }
        var label: String {
            switch self {
            case .extend: return "Extra display"
            case .main: return "Main display"
            case .only: return "Only display"
            case .mirror: return "Mirror its main monitor"
            }
        }
        /// The choice remembered for a computer (extend when none was made).
        static func saved(for host: String) -> Placement {
            Placement(rawValue: UserDefaults.standard.string(forKey: "placement." + host) ?? "") ?? .extend
        }
        func save(for host: String) { UserDefaults.standard.set(rawValue, forKey: "placement." + host) }
    }

    @Published private(set) var state: State = .idle
    /// How far connecting has got (CoreClient.onStage); when it fails, the stage that failed.
    @Published private(set) var stage = 0
    /// While the computer waits for its owner to confirm this device: the six digits to compare.
    @Published private(set) var pairingCode: String?
    /// The computer is logging its owner in for this device; connecting is tried again meanwhile.
    @Published private(set) var loggingIn = false
    private var again: (() -> Void)?
    private var loginRetries = 0
    private var retrying = false
    /// The computer is locked and wants its user's password: its words for people. Set as the
    /// session fails; cleared by the next connect.
    @Published private(set) var lockedAsk: String?
    /// The computer has let this device in: it has said what it will send. Its hello comes
    /// before it looks at its lock, so `.streaming` alone doesn't say a password was right.
    var letIn: (() -> Void)?
    /// The computer wants a code from an authenticator app: `left` is -1 the first time, after a
    /// wrong code the tries left. Answer with `answerSecondFactor`, or `disconnect` to give up.
    struct SecondFactorAsk: Identifiable {
        let id = UUID()
        var left: Int
    }
    @Published var secondFactor: SecondFactorAsk?
    /// A code to answer with without asking (--second-factor, for tests).
    static var automaticCode: String?
    /// Why the host ended the last session (CoreClient.closeCode); -1 when it wasn't the host.
    @Published private(set) var closeCode = -1
    /// The computer took this device off its trust list: it has to be paired again.
    var mustPairAgain: Bool { closeCode == 3 }
    @Published private(set) var statsText = ""
    /// The latest half-second of figures, for an app that draws them itself.
    @Published private(set) var stats = Snapshot()
    /// Extended WAN transport, FEC, reorder, RTT percentile, and freeze telemetry.
    @Published var wanStats = CoreClient.WanStats()
    private var _wanRttUs: UInt64 = 0
    /// Current WAN round-trip time estimate in microseconds (thread-safe).
    var wanRttUs: UInt64 {
        get { statsLock.withLock { _wanRttUs } }
        set { statsLock.withLock { _wanRttUs = newValue } }
    }
    /// Active live gaming mode state; suppresses automatic second-display reopen on format restarts.
    var isGamingMode = false
    /// Primary stream dimensions and refresh rate from the latest `on_stream`.
    var primarySize: (width: Int, height: Int, refresh: Int)?
    private var lastVsyncReportTime: CFTimeInterval = 0
    @Published var showStats = true
    /// A text report filling the window instead of the stream (the decode benchmark).
    @Published var report: String?

    let renderer = VideoRenderer()
    /// The second display's picture, on a computer that lists "displays" (a second window on
    /// the Mac, an external monitor on iPad).
    let renderer2 = VideoRenderer()
    @Published private(set) var secondOn = false
    /// What the second display was last asked to be.
    private(set) var secondDisplay: Display?
    private var decoder2: VideoDecoder?
    /// Connection allowed to install a second decoder. Read on the core thread under pipeLock.
    private var secondGeneration: Int?
    private let aimLock = NSLock()
    private var aimed: UInt8 = 0
    /// Which display this device's own screen sends its pointer and touches to: 0 the picture
    /// it shows, 1 the second display (an iPad as the touch surface for its external monitor).
    @Published var touchDisplay: UInt8 = 0

    /// Ask the computer for a second display of this size (again: another size), or give it back.
    func setSecondDisplay(_ d: Display?) {
        guard let client, has("displays") else { return }
        secondDisplay = d
        if let d {
            pipeLock.withLock { secondGeneration = generation }
            client.secondDisplay(on: true, width: d.width, height: d.height, scale: d.scale, refresh: d.refresh, side: SecondSide.saved(for: target).rawValue)
            secondOn = true
        } else {
            client.secondDisplay(on: false)
            endSecond()
        }
        #if os(macOS)
            syncInputViews()
        #endif
    }

    private func endSecond() {
        secondDisplay = nil
        secondOn = false
        touchDisplay = 0
        pipeLock.lock()
        secondGeneration = nil
        let d = decoder2
        decoder2 = nil
        pipeLock.unlock()
        d?.invalidate()
        renderer2?.clear()
        let resetAim: Bool = aimLock.withLock {
            guard aimed != 0 else { return false }
            aimed = 0
            return true
        }
        if resetAim {
            input?.pointerOn(0)
        }
        #if os(macOS)
            syncInputViews()
        #endif
    }

    /// Pointer and touch events after this are on that display (0 the first, 1 the second).
    /// Said to the computer only when it changes.
    func aim(_ index: UInt8) {
        guard index == 0 || secondOn, let c = input else { return }
        aim(index, on: c)
    }

    /// Thread-safe display target switch for high-priority input threads (`FastDesktopInput`).
    /// Only sends `Event::Display` when the target index actually changes.
    func aim(_ index: UInt8, on client: CoreClient) {
        let shouldSend: Bool = aimLock.withLock {
            guard index != aimed else { return false }
            aimed = index
            return true
        }
        if shouldSend { client.pointerOn(index) }
    }

    private func stream2Started(_ info: StreamInfo, generation gen: Int) {
        pipeLock.lock()
        guard secondGeneration == gen else { pipeLock.unlock(); return }
        DispatchQueue.main.async { [weak self] in
            guard let self, generation == gen, secondOn else { return }
            renderer2?.headroom = { ViewerSession.headroomNow }
            renderer2?.setHDR(info.hdr)
            // Recreating the host monitor on resize resets its input target to the first display.
            if self.aimLock.withLock({ self.aimed == 1 }) { self.input?.pointerOn(1) }
        }
        let d = VideoDecoder(
            info: info,
            onFrame: { [weak self] f in
                self?.renderer2?.submit(f)
            },
            // A picture that can't be decoded: ask for a whole one.
            onError: { [weak self] _ in self?.client?.send(["t": "display_keyframe", "index": 1]) })
        let old = decoder2
        decoder2 = d
        pipeLock.unlock()
        old?.invalidate()
    }

    private func frame2(_ data: UnsafeRawBufferPointer, key: Bool, number: UInt32, captureUs: UInt64, ageUs: Int64, generation gen: Int) {
        pipeLock.lock()
        defer { pipeLock.unlock() }
        // A frame or two can still arrive just after the display was given back.
        guard secondGeneration == gen, let decoder2 else { return }
        do { try decoder2.decode(data, key: key, number: number, captureUs: captureUs, ageUs: ageUs) } catch {
            client?.send(["t": "display_keyframe", "index": 1])
        }
    }
    /// The display link's real rate, measured while the connect form is showing.
    let refreshMeter = RefreshMeter()
    private(set) var client: CoreClient?
    private var connectionAttempt: CoreClient.Attempt?
    /// Asked from the picture itself (a three-finger tap, a keyboard shortcut): show or hide the
    /// session's controls, and leave the session. Set by the screen that has the controls.
    var toggleControls: (() -> Void)?
    var leaveRequested: (() -> Void)?

    /// Look, don't touch: with this on, no pointer, key or touch event leaves the app.
    @Published var viewOnly = false {
        didSet {
            syncInputState()
            #if os(macOS)
                syncInputViews()
            #endif
        }
    }
    /// Set while a modifier is latched on the key strip: text typed on the on-screen keyboard
    /// then goes as keys, so that Ctrl held and "c" typed is Ctrl-C rather than the letter c.
    var modifiersLatched = false
    /// Standalone viewers own their devices by default. A multi-window client grants
    /// ownership to one viewer at a time, synchronously on the main thread.
    @Published private(set) var interactionActive = true
    #if os(macOS)
        let inputViews = NSHashTable<ViewerView>.weakObjects()
        private func syncInputViews() {
            for view in inputViews.allObjects { view.syncFastInputIfNeeded() }
        }
    #endif

    private let inputStateLock = NSLock()
    private var cachedInputClient: CoreClient?
    private var cachedHostOS = ""
    private var cachedPcKeyboard = false
    private var cachedCanGamepad = false
    private var flushRawBeforeKey: (() -> Void)?

    private func syncInputState() {
        let activeClient = (interactionActive && !viewOnly && has("input")) ? client : nil
        let hostOS = activeClient?.host.os ?? ""
        let pc = pcKeyboard
        let canPad = interactionActive && has("gamepad") && client != nil
        inputStateLock.withLock {
            cachedInputClient = activeClient
            cachedHostOS = hostOS
            cachedPcKeyboard = pc
            cachedCanGamepad = canPad
        }
    }

    var gamepadAllowed: Bool {
        inputStateLock.withLock { cachedCanGamepad }
    }

    func setFlushRawBeforeKey(_ handler: (() -> Void)?) {
        inputStateLock.withLock { flushRawBeforeKey = handler }
    }

    /// Compute the viewer-side decode + present Vsync margin in microseconds from the live
    /// decode median (`decodeMedianUs + 2_500`, clamped to `3_500..=10_000 µs`; defaults to
    /// `4_500 µs` before decode timings have been observed).
    static func vsyncMarginUs(decodeMedianMs: Double) -> UInt32 {
        guard decodeMedianMs.isFinite, decodeMedianMs > 0 else { return 4_500 }
        let decodeUs = (decodeMedianMs * 1_000.0).rounded()
        return UInt32(min(max(decodeUs + 2_500.0, 3_500.0), 10_000.0))
    }

    /// Report the viewer's next display Vsync target onto the host session clock (~4 Hz) so
    /// the host capture loop can phase-lock to scanout (`vsync_phase_v1`).
    func reportVsyncPhase(targetTimestamp: CFTimeInterval, duration: CFTimeInterval) {
        guard case .streaming = state, let client, has("vsync_phase_v1"),
              targetTimestamp.isFinite, duration.isFinite, duration > 0.001, duration < 0.2 else { return }
        let now = CACurrentMediaTime()
        guard now - lastVsyncReportTime >= 0.25 else { return }
        let (hostNowUs, _) = client.inputClock()
        guard hostNowUs > 0 else { return }
        var deltaSec = targetTimestamp - now
        if deltaSec < 0 {
            let steps = floor((-deltaSec) / duration) + 1
            deltaSec += steps * duration
        }
        guard deltaSec >= 0, deltaSec < 0.5 else { return }
        let nextVsyncHostUs = hostNowUs &+ UInt64((deltaSec * 1_000_000.0).rounded())
        let periodUs = UInt32(min(max((duration * 1_000_000.0).rounded(), 1_000.0), 100_000.0))
        let decodeMedianMs = statsLock.withLock { recentDecodeMedianMs }
        let marginUs = Self.vsyncMarginUs(decodeMedianMs: decodeMedianMs)
        lastVsyncReportTime = now
        client.sendVsyncPhase(nextVsyncHostUs: nextVsyncHostUs, periodUs: periodUs, marginUs: marginUs)
    }

    func setInteractionActive(_ active: Bool) {
        guard active != interactionActive else { return }
        if !active {
            #if os(macOS)
                for view in inputViews.allObjects { view.releaseInput() }
            #endif
            gamepads?.stop()
        }
        interactionActive = active
        syncInputState()
        #if os(macOS)
            syncInputViews()
        #endif
        updateMedia()
        if active { gamepads?.start() }
    }

    var input: CoreClient? { interactionActive && !viewOnly && has("input") ? client : nil }

    /// A refusal as the computer worded it ("the host refused: not_paired: pairing was declined
    /// on the computer" is shown as "Pairing was declined on the computer").
    /// The words of a "locked" refusal, if this is one.
    static func lockedWords(_ reason: String) -> String? {
        for lead in ["the host refused: locked: ", "locked: "] {
            if let r = reason.range(of: lead), lead != "locked: " || r.lowerBound == reason.startIndex || reason[..<r.lowerBound].hasSuffix(": ") {
                var text = String(reason[r.upperBound...])
                // A closing reason carries its code after the words: "... (code 1)".
                if text.hasSuffix(")"), let code = text.range(of: " (code ", options: .backwards) { text = String(text[..<code.lowerBound]) }
                return text.prefix(1).uppercased() + text.dropFirst()
            }
        }
        return nil
    }

    static func plain(_ reason: String) -> String {
        guard let r = reason.range(of: "the host refused: ") else { return reason }
        var text = String(reason[r.upperBound...])
        // The code in front of the words is for programs.
        if let colon = text.range(of: ": "), !text[..<colon.lowerBound].contains(" ") { text = String(text[colon.upperBound...]) }
        return text.prefix(1).uppercased() + text.dropFirst()
    }

    /// A key of this device's own keyboard, sent as the settings say (InputSettings).
    /// Thread-safe: may be called from SystemKeys' dedicated background event-tap thread.
    func hardKey(_ usage: UInt16, down: Bool) {
        let state: (client: CoreClient, hostOS: String, pc: Bool, flush: (() -> Void)?)? = inputStateLock.withLock {
            guard let c = cachedInputClient else { return nil }
            return (c, cachedHostOS, cachedPcKeyboard, flushRawBeforeKey)
        }
        guard let state else { return }
        state.flush?()
        state.client.key(usage: InputSettings.map(usage, hostOS: state.hostOS, pc: state.pc), down: down)
    }

    /// This computer has the keys as on a PC keyboard (and, in full screen, all of them).
    var pcKeyboard: Bool {
        get { !target.isEmpty && UserDefaults.standard.bool(forKey: InputSettings.windowsKeyboardKey(target)) }
        set {
            if !target.isEmpty { UserDefaults.standard.set(newValue, forKey: InputSettings.windowsKeyboardKey(target)) }
            syncInputState()
            #if os(macOS)
                syncInputViews()
            #endif
        }
    }

    /// Keys pressed together and let go: a shortcut this device's own keyboard can't send.
    func chord(_ usages: [UInt16]) {
        guard let c = input else { return }
        for u in usages { c.key(usage: u, down: true) }
        for u in usages.reversed() { c.key(usage: u, down: false) }
    }

    /// Scrolling by this many display pixels as this device gave it, sent in the direction and at
    /// the speed chosen.
    func wheel(dx: Float, dy: Float) {
        let k = InputSettings.scrollFactor * (InputSettings.naturalScroll ? 1 : -1)
        input?.scroll(dx: dx * k, dy: dy * k)
    }

    /// The host's cursor, sent apart from the picture so the view can draw it at the local
    /// pointer with no delay. All on the main thread.
    struct HostCursor {
        let image: CGImage
        let hotX: Int
        let hotY: Int
    }
    /// nil until the host has sent a shape; `.some(nil)` when the host has no cursor to show.
    private(set) var hostCursor: HostCursor??
    /// Who draws the pointer in this session, as the computer was told when it began: this
    /// device (true), or the computer, into the picture. The setting itself may have changed
    /// since ("from the next connection"), and following it mid-session would show two pointers.
    private(set) var pointerHere = true
    private(set) var hostCursorAt: (x: Float, y: Float, visible: Bool)?
    #if os(macOS)
    private(set) var cursorMotion: UInt64?
    private(set) var cursorStreamSize: CGSize?
    private(set) var canPredictCursor = false
    /// White-box Windows OS pointer acceleration curve parameters sent by the host.
    private(set) var pointerCurve: CursorPrediction.PointerCurve?
    var pointerCurveChanged: ((CursorPrediction.PointerCurve?) -> Void)?
    var resetCursorPrediction: (() -> Void)?
    var cursorClicked: ((CursorClick) -> Void)?
    #endif
    var cursorShapeChanged: (() -> Void)?
    var cursorMoved: ((Float, Float, Bool) -> Void)?
    /// The view saying it has taken or let go of the pointer (a captured pointer on the Mac).
    var pointerCaptured: ((Bool) -> Void)?

    // MARK: Features (what the host lists; see docs/PROTOCOL.md, "Features")

    /// What the connected host can do. Empty when not connected.
    @Published private(set) var features: Set<String> = []
    @Published private(set) var soundOn = false
    @Published private(set) var playbackVolume: Float = 1
    private var lastAudibleVolume: Float = 1
    var audibleVolume: Float { soundOn ? playbackVolume : 0 }

    struct OutputLevel: Equatable {
        var percent: Int
        var muted: Bool
    }
    @Published private(set) var hostOutput: OutputLevel?
    private var volumeRequestID: UInt32 = 0
    private var volumeRequestAt: TimeInterval?
    private var queuedLevel: Int?
    private var queuedMute: Bool?
    private var lastVolumePoll = -Double.infinity

    var usesLocalVolume: Bool { client?.host.os == "macos" && !has("output_volume") }
    private var canRequestVolume: Bool { !viewOnly && has("input") && has("sound") && has("output_volume") }
    var volumeAvailable: Bool { usesLocalVolume ? has("sound") : canRequestVolume && hostOutput != nil }
    var volumeMuted: Bool { usesLocalVolume ? audibleVolume == 0 : hostOutput?.muted == true }
    var volumeLevel: Float { usesLocalVolume ? audibleVolume : Float(hostOutput?.percent ?? 0) / 100 }
    @Published private(set) var volumeMaximum: Float = 1

    /// Keep a single mixer request on the wire. A moving slider only needs its latest target.
    func refreshOutputVolume() {
        guard canRequestVolume, let client else { return }
        let now = ProcessInfo.processInfo.systemUptime
        if let sent = volumeRequestAt {
            guard now - sent >= 2 else { return }
            resetOutputVolume()
        }
        let editing = queuedLevel != nil || queuedMute != nil
        guard editing || now - lastVolumePoll >= 0.5 else { return }
        volumeRequestID &+= 1
        var request: [String: Any] = ["t": "output_volume", "id": volumeRequestID]
        if let queuedLevel { request["level"] = queuedLevel }
        if let queuedMute { request["muted"] = queuedMute }
        queuedLevel = nil
        queuedMute = nil
        lastVolumePoll = now
        if client.send(request) { volumeRequestAt = now }
        else { resetOutputVolume() }
    }

    private func resetOutputVolume() {
        volumeRequestAt = nil
        queuedLevel = nil
        queuedMute = nil
        if hostOutput != nil { hostOutput = nil }
    }

    private func applyOutputVolume(id: UInt32, percent: Int?, muted: Bool) {
        guard volumeRequestAt != nil, id == volumeRequestID, canRequestVolume else { return }
        volumeRequestAt = nil
        guard let percent else { resetOutputVolume(); return }
        // Windows loopback is captured before the endpoint's mute/gain. PipeWire applies
        // the sink volume in its graph. Don't attenuate Linux samples twice.
        let streamGain: Float = client?.host.os == "windows" ? min(1, Float(percent) / 100) : 1
        sound.setPlaybackGain(muted ? 0 : streamGain)
        // Keep the thumb's scale stable throughout a drag from an amplified Linux output.
        if percent > 100 && volumeMaximum == 1 { volumeMaximum = 1.5 }
        let next = OutputLevel(percent: queuedLevel ?? percent, muted: queuedMute ?? muted)
        if hostOutput != next { hostOutput = next }
        if queuedLevel != nil || queuedMute != nil { refreshOutputVolume() }
    }

    @Published private(set) var micOn = false
    @Published private(set) var clipboardOn = false
    @Published private(set) var cameraOn = false
    private let micRoute = ViewerMediaRoute()
    private let cameraRoute = ViewerMediaRoute()
    private var camera: CameraSender?
    /// Files on their way to or from the computer, newest last.
    @Published private(set) var transfers: [Transfer] = []
    /// What the host says the picture is encoded at, in bits a second (0: not told).
    @Published private(set) var hostBitrate = 0
    /// How long a frame takes at the computer, from capture to sent, in µs (0: not told).
    @Published private(set) var hostUs = 0
    /// The picture coming in is HDR (the computer said BT.2020 PQ): the session's controls say so.
    @Published private(set) var streamHDR = false
    /// The ceiling this device asked for (0: the host chooses).
    @Published private(set) var bitrateLimit = 0
    private var manualBitrate = false
    @Published private(set) var activeProfile: PictureProfile = .auto
    private static let viewOnlyNotice = ViewerText(
        "View only: this computer shows its screen but takes no input from this device.",
        "Die VM zeigt ihren Bildschirm im Ansichtsmodus und nimmt keine Eingaben von diesem Gerät an."
    )

    static func isViewOnlyNotice(_ text: String?) -> Bool {
        // The user can change languages while a notice is still displayed.
        text == viewOnlyNotice.english || text == viewOnlyNotice.german
    }

    /// Something for the user to read about a feature that didn't work.
    @Published var notice: String? {
        didSet { renderNotice = nil }
    }
    private var renderNotice: (() -> String)?
    var displayedNotice: String? { renderNotice?() ?? notice }

    private func showNotice(_ render: @escaping () -> String) {
        notice = render()
        renderNotice = render
    }

    func showNotice(_ text: ViewerText) {
        showNotice { text.localized }
    }
    /// Full-size input, kept so a changed preference can be applied without resizing the window.
    private(set) var display: Display?
    private var sentDisplay: Display?
    private var sentHeadroom: Float?
    // A close can be queued before CoreClient.connect hands its handle to the main thread.
    private var earlyClose: String?
    private(set) var mirrorAvailableAfterDisplayFailure = false
    private(set) var placement = Placement.extend
    private(set) var target = ""
    /// The connected computer's address as settings are kept under it.
    var hostKey: String { target }
    private let sound = SoundPlayer()
    private var hostOffsetUs: Int64?
    private var soundAges: [Double] = []
    /// Median age of the sound packets when they arrived, ms (nil before any).
    func soundAgeMs() -> Double? {
        statsLock.lock()
        defer { statsLock.unlock() }
        guard !soundAges.isEmpty else { return nil }
        return soundAges.sorted()[soundAges.count / 2]
    }
    private let soundSetup = DispatchQueue(label: "remoteman.sound.setup")
    private var mic: MicSender?
    private var sharing: Sharing?

    /// Live jitter buffer stats from the Rust pull-based audio receiver.
    var soundJitterStats: SoundPlayer.JitterStats { sound.jitterStats() }

    /// For tests: what the sound player has taken since the host announced the format.
    var soundReport: String {
        let t = sound.totals
        let j = sound.jitterStats()
        return sound.running
            ? "\(sound.format): \(t.packets) packets, \(t.bytes) bytes, \(t.starts) starts after a pause, \(j.redRecovered) RED recovered, \(t.concealed) concealed, \(t.dropped) left out, jitter \(String(format: "%.1f", j.jitterMs)) ms, rate \(j.ratePpm) ppm; \(sound.tone)"
            : "no sound_format received (or sound is off)"
    }

    func lookAtClipboardNow() { sharing?.lookNow() }
    var clipboardLog: [String] { (sharing?.log ?? []) + [sharing?.tickReport ?? ""] }

    func has(_ feature: String) -> Bool { features.contains(feature) }

    /// What was chosen for this computer last time; where nothing was, what the settings say.
    private func remembered(_ what: String) -> Bool {
        if let chosen = UserDefaults.standard.object(forKey: "\(what).\(target)") as? Bool { return chosen }
        switch what {
        case "sound": return ViewerPrefs.soundDefault
        case "clipboard": return ViewerPrefs.clipboardDefault
        default: return false
        }
    }

    #if os(iOS)
        /// Whether this device is on mobile data now.
        private static let path: NWPathMonitor = {
            let m = NWPathMonitor()
            m.start(queue: .global(qos: .utility))
            return m
        }()
        static func watchNetwork() { _ = path }
        static var onMobileData: Bool { path.currentPath.usesInterfaceType(.cellular) }
    #endif
    private func remember(_ what: String, _ on: Bool) { UserDefaults.standard.set(on, forKey: "\(what).\(target)") }

    /// Play the computer's sound here. While on, the computer's own speakers are silent.
    func setSound(_ on: Bool) {
        guard client != nil, has("sound") else { return }
        sound.route.wanted = on
        remember("sound", on)
        updateMedia()
    }

    private func updateMedia() {
        // Revoke all old callbacks before waiting for hardware teardown on any one device.
        let eligible = interactionActive && client != nil
        let soundChanged = sound.route.update(eligible: eligible && has("sound"), connection: generation)
        let micChanged = micRoute.update(eligible: eligible && has("mic"), connection: generation)
        let cameraChanged = cameraRoute.update(eligible: eligible && has("camera"), connection: generation)
        if soundChanged { applySoundRoute() }
        if micChanged { applyMicRoute() }
        if cameraChanged { applyCameraRoute() }
    }

    private func applySoundRoute() {
        let on = sound.route.current(for: generation) != nil
        if !on {
            sound.silence()
            soundSetup.async { [sound] in sound.stop() }
        }
        soundOn = on
        guard has("sound") else { return }
        // Ask for 5.1 or 7.1 when this device's output has the speakers for it; the computer
        // sends no more than its own output has, and says so in sound_format.
        let channels = on ? SoundPlayer.outputChannels() : 2
        client?.send(channels > 2 ? ["t": "sound", "on": on, "channels": channels] : ["t": "sound", "on": on])
    }

    /// Use the host mixer when available. Mac hosts still use local playback gain.
    func setPlaybackVolume(_ requested: Float) {
        guard client != nil, has("sound"), requested.isFinite else { return }
        if !usesLocalVolume {
            guard volumeAvailable else { return }
            let percent = Int((min(volumeMaximum, max(0, requested)) * 100).rounded())
            guard percent != hostOutput?.percent else { return }
            hostOutput?.percent = percent
            queuedLevel = percent
            refreshOutputVolume()
            return
        }
        let level = min(1, max(0, requested))
        if level != playbackVolume {
            sound.setPlaybackGain(level)
            playbackVolume = level
        }
        if level > 0 {
            lastAudibleVolume = level
            if !soundOn { setSound(true) }
        }
    }

    func togglePlaybackMute() {
        if usesLocalVolume {
            setPlaybackVolume(audibleVolume == 0 ? lastAudibleVolume : 0)
        } else if volumeAvailable {
            let mute = !volumeMuted
            hostOutput?.muted = mute
            queuedMute = mute
            refreshOutputVolume()
        }
    }

    /// This device's microphone as a microphone on the computer. Never switched on by itself.
    func setMic(_ on: Bool) {
        guard client != nil, has("mic") else { return }
        micRoute.wanted = on
        remember("mic", on)
        updateMedia()
    }

    private func applyMicRoute() {
        let route = micRoute
        guard let grant = route.current(for: generation), let client else {
            mic?.stop()
            micSent = mic?.totals ?? micSent
            mic = nil
            if micOn, has("mic") { self.client?.send(["t": "mic", "on": false]) }
            micOn = false
            return
        }
        route.requestPermission(grant, using: microphoneCapture.allowed) { [weak self, weak client] ok in
            guard let self, let client else { return }
            guard ok else {
                route.wanted = false
                self.updateMedia()
                self.showNotice(ViewerText(
                    "remoteman isn't allowed to use the microphone. Allow it in Settings, under Privacy & Security.",
                    "Remoteman Viewer hat keinen Zugriff auf das Mikrofon. Erlaube den Zugriff in den Systemeinstellungen unter „Datenschutz & Sicherheit“."
                ))
                return
            }
            let m = MicSender()
            m.send = { [weak client] data, start, seq, timeUs in
                route.whileGranted(grant) { client?.sendMic(data, start: start, seq: seq, timeUs: timeUs) }
            }
            client.send(["t": "mic", "on": true, "codec": "opus", "rate": 48000, "channels": 1, "frame_us": 10000])
            if let why = self.microphoneCapture.start(m) {
                client.send(["t": "mic", "on": false])
                route.wanted = false
                self.updateMedia()
                self.showNotice(why)
                return
            }
            self.mic = m
            self.micOn = true
        }
    }

    /// This device's camera as a camera on the computer. Never switched on by itself.
    func setCamera(_ on: Bool) {
        guard client != nil, has("camera") else { return }
        cameraRoute.wanted = on
        remember("camera", on)
        updateMedia()
    }

    private func applyCameraRoute() {
        let route = cameraRoute
        guard let grant = route.current(for: generation), let client else {
            camera?.stop()
            camera = nil
            if cameraOn, has("camera") { self.client?.send(["t": "camera", "on": false]) }
            cameraOn = false
            return
        }
        route.requestPermission(grant, using: cameraCapture.allowed) { [weak self, weak client] ok in
            guard let self, let client else { return }
            guard ok else {
                route.wanted = false
                self.updateMedia()
                self.showNotice(ViewerText(
                    "remoteman isn't allowed to use the camera. Allow it in Settings, under Privacy & Security.",
                    "Remoteman Viewer hat keinen Zugriff auf die Kamera. Erlaube den Zugriff in den Systemeinstellungen unter „Datenschutz & Sicherheit“."
                ))
                return
            }
            let c = CameraSender()
            c.send = { [weak client] data, key, timeUs in
                route.whileGranted(grant) { client?.sendCamera(data, key: key, timeUs: timeUs) }
            }
            client.send(["t": "camera", "on": true, "codec": "h264", "width": 1280, "height": 720, "fps": 30])
            if let why = self.cameraCapture.start(c) {
                client.send(["t": "camera", "on": false])
                route.wanted = false
                self.updateMedia()
                self.showNotice(why)
                return
            }
            self.camera = c
            self.cameraOn = true
        }
    }

    /// For tests: what the microphone has sent. Kept after it goes off, until the next time it is on.
    private var micSent = (packets: 0, bytes: 0)
    var micReport: String {
        let t = mic?.totals ?? micSent
        return "\(t.packets) packets, \(t.bytes) bytes\(mic == nil ? " (the microphone is off)" : "")"
    }

    /// For tests: what the camera has sent.
    var cameraReport: String {
        guard let c = camera else { return "the camera is off" }
        let t = c.totals
        return "\(t.frames) frames, \(t.bytes) bytes, \(t.keyframes) keyframes, last \(t.width)x\(t.height), turned \(Int(c.turned)) degrees to stay upright; forced \(c.forced), holding an IDR picture \(c.idr), the computer asked \(c.asked) times; encoder:\(c.encoderNote)"
    }

    /// Share the clipboard both ways.
    func setClipboard(_ on: Bool) {
        guard let sharing, has("clipboard"), on != clipboardOn else { return }
        clipboardOn = on
        remember("clipboard", on)
        // On a Mac what is on the clipboard now goes along. On iPadOS and iOS reading it makes
        // the system ask each time, so only what is copied from here on is sent.
        #if os(macOS)
            sharing.setClipboard(on, sendCurrent: true)
        #else
            sharing.setClipboard(on, sendCurrent: false)
        #endif
    }

    func send(file url: URL, cancellation: FileSendCancellation? = nil, finishedWriting: (() -> Void)? = nil) {
        guard has("files"), let sharing else {
            if let finishedWriting { DispatchQueue.main.async(execute: finishedWriting) }
            return
        }
        sharing.send(file: url, cancellation: cancellation, finishedWriting: finishedWriting)
    }

    func clearFinishedTransfers() { transfers.removeAll { $0.state != .moving } }

    /// The most the picture may use, in bits a second; 0 gives the choice back to the host.
    func setBitrateLimit(_ bits: Int) {
        guard sendBitrateLimit(bits) else { return }
        manualBitrate = true
        limitBeforeOverride = nil
    }

    @discardableResult private func sendBitrateLimit(_ bits: Int) -> Bool {
        guard let client, has("configure"), client.send(["t": "configure", "bitrate": bits]) else { return false }
        bitrateLimit = bits
        return true
    }

    /// Whether the computer may send a smaller picture while it can't keep up; saved for it, and
    /// told at once where it can be.
    @discardableResult func setAdapt(_ on: Bool) -> Bool {
        Adapt.save(on, for: target)
        guard let client, has("adapt") else { return false }
        return client.send(["t": "configure", "adapt": on])
    }

    private(set) var initialDecoders: [String] = []
    private(set) var primaryChroma: Int?
    private(set) var primaryDepth: Int?
    private(set) var primaryCodec: String?
    /// Whether the active primary stream is HDR (BT.2020 PQ).
    var primaryHdr: Bool { streamHDR }
    var preGamingBitrateLimit: Int? { limitBeforeOverride }
    private var limitBeforeOverride: Int?
    private var displayBeforeOverride: Display?

    /// Change format and ceiling together without touching the display.
    /// Only commit local state once the entire configure has been sent.
    func configurePicture(decoders: [[String: Any]]?, temporaryLimit: Int?) -> Bool {
        configurePicture(decoders: decoders, temporaryLimit: temporaryLimit, gaming: nil, displayOverride: nil)
    }

    /// Change format, ceiling, gaming hint, and optional display override in one configure message.
    /// Saves the original display when `displayOverride` is active and automatically restores it
    /// when `gaming == false` or `temporaryLimit == nil`.
    func configurePicture(
        decoders: [[String: Any]]?,
        temporaryLimit: Int?,
        gaming: Bool?,
        displayOverride: (width: Int, height: Int, scale: Float, refresh: Int)?
    ) -> Bool {
        guard case .streaming = state, has("configure"), let client else { return false }
        var message: [String: Any] = ["t": "configure"]
        if let decoders { message["decoders"] = decoders }
        if let gaming { message["gaming"] = gaming }

        var limit = temporaryLimit
        if temporaryLimit == nil, let previous = limitBeforeOverride {
            limit = previous
            if !manualBitrate, let sentDisplay { limit = preferredBitrate(for: sentDisplay) }
        }

        var nextSentDisplay: Display?
        var nextDisplayBeforeOverride = displayBeforeOverride
        if let ov = displayOverride {
            let overrideDisplay = Display(width: ov.width, height: ov.height, scale: ov.scale, refresh: ov.refresh)
            if nextDisplayBeforeOverride == nil {
                nextDisplayBeforeOverride = sentDisplay ?? display
            }
            var dispMsg: [String: Any] = [
                "width": overrideDisplay.width,
                "height": overrideDisplay.height,
                "scale": Double(overrideDisplay.scale),
                "refresh": overrideDisplay.refresh,
                "placement": placement.rawValue,
            ]
            if let headroom = currentHDRAsk {
                dispMsg["hdr"] = true
                dispMsg["headroom"] = Double(headroom)
            }
            message["display"] = dispMsg
            nextSentDisplay = overrideDisplay
        } else if (gaming == false || temporaryLimit == nil), let saved = displayBeforeOverride {
            var dispMsg: [String: Any] = [
                "width": saved.width,
                "height": saved.height,
                "scale": Double(saved.scale),
                "refresh": saved.refresh,
                "placement": placement.rawValue,
            ]
            if let headroom = currentHDRAsk {
                dispMsg["hdr"] = true
                dispMsg["headroom"] = Double(headroom)
            }
            message["display"] = dispMsg
            nextSentDisplay = saved
            nextDisplayBeforeOverride = nil
            if temporaryLimit == nil, limitBeforeOverride != nil, !manualBitrate {
                limit = preferredBitrate(for: saved)
            }
        }

        if let limit { message["bitrate"] = limit }
        // With no fields to change there is nothing to send or undo.
        guard limit != nil || decoders != nil || gaming != nil || nextSentDisplay != nil else { return true }
        guard client.send(message) else { return false }

        limitBeforeOverride = temporaryLimit == nil ? nil : (limitBeforeOverride ?? bitrateLimit)
        if let limit { bitrateLimit = limit }
        if let gaming { isGamingMode = gaming }
        displayBeforeOverride = nextDisplayBeforeOverride
        if let nextSentDisplay {
            sentDisplay = nextSentDisplay
            sentHeadroom = currentHDRAsk
        }
        return true
    }

    /// Relax a temporary WAN bitrate cap and restore any WAN display downscale back to the
    /// original display while staying in Gaming Mode and keeping `limitBeforeOverride`.
    func relaxWanOverride(toLimit: Int) -> Bool {
        guard case .streaming = state, has("configure"), let client else { return false }
        var message: [String: Any] = ["t": "configure", "gaming": true, "bitrate": toLimit]
        var restoredDisplay: Display?
        if let saved = displayBeforeOverride {
            var dispMsg: [String: Any] = [
                "width": saved.width,
                "height": saved.height,
                "scale": Double(saved.scale),
                "refresh": saved.refresh,
                "placement": placement.rawValue,
            ]
            if let headroom = currentHDRAsk {
                dispMsg["hdr"] = true
                dispMsg["headroom"] = Double(headroom)
            }
            message["display"] = dispMsg
            restoredDisplay = saved
        }
        guard client.send(message) else { return false }
        bitrateLimit = toLimit
        if let restoredDisplay {
            displayBeforeOverride = nil
            sentDisplay = restoredDisplay
            sentHeadroom = currentHDRAsk
        }
        return true
    }

    /// Converts hardware decoder token names into `configure` message mode dictionaries.
    static func decoderModes(for names: [String]) -> [[String: Any]] {
        names.compactMap { name -> [String: Any]? in
            switch name {
            case "av1": return ["codec": "av1", "chroma": "420", "depth": 10]
            case "av1_8": return ["codec": "av1", "chroma": "420", "depth": 8]
            case "hevc444": return ["codec": "hevc", "chroma": "444", "depth": 10]
            case "hevc": return ["codec": "hevc", "chroma": "420", "depth": 10]
            case "hevc_8": return ["codec": "hevc", "chroma": "420", "depth": 8]
            default: return nil
            }
        }
    }

    /// Builds a Gaming-compatible 4:2:0 decoder list ordered by `profile`, keeping 8-bit SDR
    /// ahead of 10-bit fallbacks when not in HDR.
    static func gamingDecoderModes(for profile: PictureProfile, hdr: Bool) -> [[String: Any]] {
        let ordered = profile.order(hardwareDecoders)
        var codecs: [String] = []
        var hasTen: Set<String> = []
        var hasEight: Set<String> = []
        for name in ordered {
            switch name {
            case "av1":
                if !codecs.contains("av1") { codecs.append("av1") }
                hasTen.insert("av1")
            case "av1_8":
                if !codecs.contains("av1") { codecs.append("av1") }
                hasEight.insert("av1")
            case "hevc":
                if !codecs.contains("hevc") { codecs.append("hevc") }
                hasTen.insert("hevc")
            case "hevc_8":
                if !codecs.contains("hevc") { codecs.append("hevc") }
                hasEight.insert("hevc")
            default:
                break
            }
        }
        var out: [[String: Any]] = []
        if !hdr {
            for codec in codecs {
                out.append(["codec": codec, "chroma": "420", "depth": 8])
            }
        }
        for codec in codecs where hasTen.contains(codec) {
            out.append(["codec": codec, "chroma": "420", "depth": 10])
        }
        if out.isEmpty {
            for codec in codecs where hasEight.contains(codec) {
                out.append(["codec": codec, "chroma": "420", "depth": 8])
            }
        }
        return out
    }

    /// Switches the active video format live via `configure` without dropping the session.
    /// When `exitGamingMode` is true (e.g. picking HEVC 4:4:4 while Gaming Mode is active),
    /// atomically clears Gaming Mode, restores any temporary bitrate cap and display override,
    /// and sends the new format's decoders in one message. When Gaming Mode stays active, keeps
    /// bitrate and display overrides intact while updating `initialDecoders` to the new choice.
    @discardableResult
    func applyPictureProfile(_ profile: PictureProfile, exitGamingMode: Bool = false) -> Bool {
        guard case .streaming = state, has("configure"), let client else { return false }
        let ordered = profile.order(Self.hardwareDecoders)
        guard !ordered.isEmpty else { return false }

        if exitGamingMode {
            let modes = Self.decoderModes(for: ordered)
            guard !modes.isEmpty else { return false }
            guard configurePicture(decoders: modes, temporaryLimit: nil, gaming: false, displayOverride: nil) else {
                return false
            }
            activeProfile = profile
            initialDecoders = ordered
            return true
        }

        if isGamingMode {
            let modes = Self.gamingDecoderModes(for: profile, hdr: streamHDR)
            guard !modes.isEmpty else { return false }
            guard client.send(["t": "configure", "decoders": modes, "gaming": true]) else { return false }
            activeProfile = profile
            initialDecoders = ordered
            return true
        }

        let modes = Self.decoderModes(for: ordered)
        guard !modes.isEmpty else { return false }
        guard configurePicture(decoders: modes, temporaryLimit: nil, gaming: nil, displayOverride: nil) else {
            return false
        }
        activeProfile = profile
        initialDecoders = ordered
        return true
    }

    private func preferredBitrate(for d: Display) -> Int {
        let chosen = BitrateCap.saved(for: target) * 1_000_000
        var bits = chosen
        #if os(iOS)
            if Self.onMobileData, ViewerPrefs.saveData, bits == 0 || bits > ViewerPrefs.mobileLimit {
                bits = ViewerPrefs.mobileLimit
                notice = "On mobile data: the picture is kept to \(bits / 1_000_000) Mb/s."
            }
        #endif
        return bits
    }

    private func applyPreferredBitrate(for d: Display) {
        guard !manualBitrate, has("configure") else { return }
        guard limitBeforeOverride == nil else { return }
        let bits = preferredBitrate(for: d)
        if bits != bitrateLimit { sendBitrateLimit(bits) }
    }

    /// Ask for another size, scale, refresh rate or placement without leaving. False if this
    /// host can't (the caller then leaves and connects again).
    @discardableResult
    func reconfigure(display new: Display? = nil, placement newPlacement: Placement? = nil) -> Bool {
        guard let client, has("configure"), case .streaming = state else { return false }
        let d = new ?? display
        let p = newPlacement ?? placement
        guard let d else { return false }
        let ask = Self.asked(d, for: target, profile: activeProfile)
        let headroom = currentHDRAsk
        if ask != sentDisplay || headroom != sentHeadroom || p != placement {
            var message: [String: Any] = ["width": ask.width, "height": ask.height, "scale": Double(ask.scale), "refresh": ask.refresh, "placement": p.rawValue]
            if let headroom {
                message["hdr"] = true
                message["headroom"] = Double(headroom)
            }
            guard client.send(["t": "configure", "display": message]) else { return false }
            sentDisplay = ask
            sentHeadroom = headroom
            placement = p
            displayBeforeOverride = nil
        }
        display = d
        applyPreferredBitrate(for: ask)
        return true
    }

    /// One of the host's feature messages (core thread).
    private func message(_ m: [String: Any], sharing: Sharing, generation gen: Int) {
        switch m["t"] as? String {
        #if os(macOS)
        case "cursor_click":
            guard let click = CursorClick(m) else { return }
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == gen else { return }
                self.cursorClicked?(click)
            }
        case "pointer_curve":
            let curve = CursorPrediction.PointerCurve(m)
            DispatchQueue.main.async { [weak self] in
                guard let self, self.generation == gen else { return }
                self.pointerCurve = curve
                self.pointerCurveChanged?(curve)
            }
        #endif
        case "output_volume_state":
            guard let id = (m["id"] as? NSNumber)?.uint32Value else { return }
            let level = (m["level"] as? NSNumber)?.intValue
            let muted = m["muted"] as? Bool ?? false
            DispatchQueue.main.async { [self] in
                guard generation == gen else { return }
                applyOutputVolume(id: id, percent: level, muted: muted)
            }
        case "sound_format":
            let channels = (m["channels"] as? NSNumber)?.intValue ?? 2
            let frameUs = (m["frame_us"] as? NSNumber)?.intValue ?? 10000
            // Off the core's thread: a sound output that is slow to start (or stuck) must not
            // hold up the picture. Packets that come before it is ready are let go.
            guard let grant = sound.route.current(for: gen) else { return }
            soundSetup.async { [self] in
                let why = (m["codec"] as? String ?? "opus") == "opus"
                    ? sound.start(channels: channels, frameUs: frameUs, grant: grant)
                    : ViewerText("The computer's sound is in a form this device can't play.", "Dieses Gerät kann das Tonformat der VM nicht wiedergeben.")
                if let why {
                    DispatchQueue.main.async {
                        if self.sound.route.current(for: self.generation) == grant { self.showNotice(why) }
                    }
                }
            }
        case "stream_light":
            // Before an HDR stream: where SDR white sits in it (nits).
            let white = (m["sdr_white"] as? NSNumber)?.floatValue ?? 203
            let second = (m["index"] as? NSNumber)?.intValue == 1
            DispatchQueue.main.async { [self] in
                guard generation == gen else { return }
                switch state {
                case .failed, .idle: return
                default: (second ? renderer2 : renderer)?.sdrWhite = white > 0 ? white : 203
                }
            }
        case "status":
            if let b = (m["bitrate"] as? NSNumber)?.intValue {
                DispatchQueue.main.async { if self.generation == gen { self.hostBitrate = b } }
            }
            if let h = (m["host_us"] as? NSNumber)?.intValue {
                DispatchQueue.main.async { if self.generation == gen { self.hostUs = h } }
            }
        case "features":
            // The host changed what it offers while connected: the controls follow, and what
            // was switched off there stops here.
            let list = Set((m["features"] as? [String]) ?? [])
            DispatchQueue.main.async { [self] in
                guard generation == gen, client != nil else { return }
                let canConfigure = has("configure")
                features = list
                syncInputState()
                #if os(macOS)
                    syncInputViews()
                #endif
                if !canRequestVolume && !usesLocalVolume { resetOutputVolume() }
                else if canRequestVolume && hostOutput == nil { refreshOutputVolume() }
                if !canConfigure, let sentDisplay { applyPreferredBitrate(for: sentDisplay) }
                if list.contains("input"), Self.isViewOnlyNotice(notice) { notice = nil }
                if secondOn, !has("displays") { endSecond() }
                if !has("sound") { sound.route.wanted = false }
                if !has("mic") { micRoute.wanted = false }
                if !has("camera") { cameraRoute.wanted = false }
                updateMedia()
                if clipboardOn, !has("clipboard") {
                    clipboardOn = false
                    sharing.setClipboard(false, sendCurrent: false)
                }
            }
        case "camera_keyframe":
            guard let grant = cameraRoute.current(for: gen) else { return }
            DispatchQueue.main.async {
                if self.cameraRoute.current(for: self.generation) == grant { self.camera?.keyframe() }
            }
        case "file_result":
            sharing.fileResult(m)
        case "display":
            // The computer couldn't make the second display, or took it away.
            if (m["index"] as? NSNumber)?.intValue == 1, m["on"] as? Bool == false {
                let why = m["message"] as? String
                DispatchQueue.main.async {
                    guard self.generation == gen else { return }
                    self.endSecond()
                    self.showNotice { Self.secondDisplayNotice(why) }
                }
            }
        default:
            break
        }
    }

    private static func secondDisplayNotice(_ detail: String?) -> String {
        let english = detail.map { "The second display ended: \($0)" } ?? "The second display ended."
        #if REMOTEMAN_GPUI
            guard viewerUsesGerman() else { return english }
            switch detail {
            case nil, "": return "Der zweite Bildschirm wurde beendet."
            case "a login screen has one display": return "Der Anmeldebildschirm unterstützt nur einen Bildschirm."
            case "no second display while the device mirrors the PC's screen": return "Beim Spiegeln des Hauptbildschirms ist kein zweiter Bildschirm verfügbar."
            case "display sizes must be even, from 64 to 8192": return "Breite und Höhe müssen gerade Zahlen zwischen 64 und 8192 Pixeln sein."
            case "this macOS has no virtual displays": return "Diese macOS-Version unterstützt keine virtuellen Bildschirme."
            case "couldn't create a second virtual display": return "Der zweite virtuelle Bildschirm konnte nicht erstellt werden."
            case "the second display didn't appear for capture": return "Der zweite Bildschirm war für die Aufnahme nicht verfügbar."
            case let detail?:
                let refused = "the second display refused "
                if detail.hasPrefix(refused) {
                    let mode = detail.dropFirst(refused.count).replacingOccurrences(of: " at ", with: " bei ")
                    return "Der zweite Bildschirm unterstützt \(mode) nicht."
                }
                let noEncoder = "no hardware encoder for a second picture of "
                if detail.hasPrefix(noEncoder) {
                    return "Kein Hardwareencoder für ein zweites Bild mit \(detail.dropFirst(noEncoder.count))."
                }
                let captureFailed = "capturing the second display failed: "
                if detail.hasPrefix(captureFailed) {
                    return "Der zweite Bildschirm konnte nicht aufgenommen werden. \(detail.dropFirst(captureFailed.count))"
                }
                return "Der zweite Bildschirm wurde beendet. \(detail)"
            }
        #else
            return english
        #endif
    }

    private func transferChanged(_ t: Transfer) {
        if let i = transfers.firstIndex(where: { $0.id == t.id }) { transfers[i] = t } else { transfers.append(t) }
        if case .failed(let why) = t.state {
            showNotice { "\(t.name): \(t.failureMessage(why))" }
        }
    }

    private let pipeLock = NSLock()
    // Checked under pipeLock when installing or using the primary decoder.
    private var primaryGeneration: Int?
    private var decoder: VideoDecoder?
    private var info: StreamInfo?
    private var playing = false
    private var generation = 0

    private let statsLock = NSLock()
    private var received = 0
    private var receivedBytes = 0
    private var decodeTimes: [Double] = []
    /// Most recent measured decode median (ms), preserved across quiet intervals for Vsync margin.
    private var recentDecodeMedianMs = Double.nan
    /// Frames' ages when they arrived (ms), since the last figures.
    private var arrivalAges: [Double] = []
    private var decodeErrors = 0
    private var lastError = ""
    private var lastTick = DispatchTime.now().uptimeNanoseconds
    private var lastPresented = 0
    private var timer: Timer?
    private var gamepads: Gamepads?

    /// The decoders this device has in hardware, most preferred first as the default picture
    /// profile wants them, as the core wants them.
    static var decoders: String { decoderList(for: ViewerPrefs.profile) }

    /// The same, in the order `profile` wants them.
    static func decoderList(for profile: PictureProfile) -> String {
        profile.order(hardwareDecoders).joined(separator: ",")
    }

    static var hardwareDecoders: [String] {
        #if targetEnvironment(simulator)
            return ["hevc"]
        #else
            #if os(macOS)
                VTRegisterSupplementalVideoDecoderIfAvailable(kCMVideoCodecType_AV1)
            #endif
            var list: [String] = []
            if VTIsHardwareDecodeSupported(kCMVideoCodecType_AV1) { list.append("av1") }
            if VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC) { list += ["hevc444", "hevc"] }
            return list
        #endif
    }

    /// What is asked of a computer for this screen: the size chosen for it.
    static func asked(_ display: Display, for target: String, profile: PictureProfile) -> Display {
        let _ = profile
        return PictureSize.saved(for: target).fit(display)
    }

    /// Forget a computer's key, so that it has to be paired again. `host` as given to connect.
    @discardableResult
    static func forget(host: String) -> Bool {
        rm_forget_host(stateDir, Self.key(for: host)) == 1
    }

    static func knows(host: String, stateDir: String = ViewerSession.stateDir) -> Bool {
        rm_knows_host(stateDir, Self.key(for: host)) == 1
    }

    static func hostPin(for host: String, stateDir: String = ViewerSession.stateDir) -> String? {
        var buf = [CChar](repeating: 0, count: 65)
        guard rm_host_pin(stateDir, Self.key(for: host), &buf, buf.count) == 1 else { return nil }
        let fp = String(cString: buf)
        return fp.isEmpty ? nil : fp
    }

    @discardableResult
    static func renameHost(from oldHost: String, to newHost: String, stateDir: String = ViewerSession.stateDir) -> Int32 {
        rm_rename_host(stateDir, Self.key(for: oldHost), Self.key(for: newHost))
    }

    @discardableResult
    static func pinHost(host: String, fingerprint: String, stateDir: String = ViewerSession.stateDir) -> Int32 {
        rm_pin_host(stateDir, Self.key(for: host), fingerprint)
    }

    static func migratePerHostDefaults(from oldHost: String, to newHost: String, removeOld: Bool) {
        let oldKey = Self.key(for: oldHost)
        let newKey = Self.key(for: newHost)
        guard !oldKey.isEmpty, !newKey.isEmpty else { return }
        let d = UserDefaults.standard
        func move(_ fromKey: String, _ toKey: String) {
            guard fromKey != toKey, let value = d.object(forKey: fromKey) else { return }
            if d.object(forKey: toKey) == nil {
                d.set(value, forKey: toKey)
            }
            if removeOld {
                d.removeObject(forKey: fromKey)
            }
        }
        if oldKey != newKey {
            let prefixes = [
                "pictureSize.", "bitrateCap.", "adapt.", "placement.",
                "secondSide.", "picture.profile.", "sound.", "clipboard.",
                "keyboard.windows.",
            ]
            for prefix in prefixes {
                move(prefix + oldKey, prefix + newKey)
            }
        }
        if oldHost != newHost {
            move("moreSpace." + oldHost, "moreSpace." + newHost)
        }
    }

    /// A state directory of its own for a test run (--state), so that it keeps its own paired hosts.
    static var stateOverride: String?
    static var stateDir: String {
        if let o = stateOverride {
            try? FileManager.default.createDirectory(atPath: o, withIntermediateDirectories: true)
            return o
        }
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        let dir = base.appendingPathComponent("remoteman", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.path
    }

    var isActive: Bool {
        switch state {
        case .connecting, .streaming: return true
        default: return false
        }
    }

    // MARK: Sources

    func connect(
        host: String, pair: Bool, name: String, display: Display, decoders: String? = nil,
        placement: Placement = .extend, unlock: String? = nil, unlockPin: String? = nil, attachOnly: Bool = false,
        pictureProfile: PictureProfile? = nil, relay: RelayConfig? = nil, expectFingerprint: String? = nil
    ) {
        guard !isActive || retrying else { return }
        if !retrying { loginRetries = 0 }
        retrying = false
        let retryUnlock = unlockPin == nil ? unlock : nil
        again = { [weak self] in
            self?.connect(host: host, pair: pair, name: name, display: display, decoders: decoders, placement: placement, unlock: retryUnlock, unlockPin: unlockPin, attachOnly: attachOnly, pictureProfile: pictureProfile, relay: relay, expectFingerprint: expectFingerprint)
        }
        lockedAsk = nil
        let target = Self.key(for: host)
        state = .connecting(target)
        generation += 1
        let gen = generation
        pipeLock.withLock { primaryGeneration = gen }
        self.target = target
        stage = 0
        closeCode = -1
        self.display = display
        earlyClose = nil
        mirrorAvailableAfterDisplayFailure = false
        self.placement = placement
        // `self.display` stays this screen's own; what is asked for may be smaller, or slower.
        let profile = pictureProfile ?? ViewerPrefs.profile(for: target)
        activeProfile = profile
        manualBitrate = false
        let display = Self.asked(display, for: target, profile: profile)
        sentDisplay = display
        let headroom = currentHDRAsk
        sentHeadroom = headroom
        // Unless given (a test), in the order this computer's picture profile wants them.
        let decoders = decoders ?? Self.decoderList(for: profile)
        initialDecoders = decoders.split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        let config = CoreClient.Config(
            host: target, stateDir: Self.stateDir, name: name, pair: pair, width: display.width,
            height: display.height, scale: display.scale, refresh: display.refresh, decoders: decoders,
            options: [
                placement == .extend ? nil : "placement=\(placement.rawValue)",
                attachOnly ? "way-in=attach" : nil,
                headroom.map { String(format: "hdr=%.2f", $0) },
                unlock.map { "unlock-hex=" + $0.utf8.map { String(format: "%02x", $0) }.joined() },
                unlockPin.map { "unlock-pin=" + $0 },
            ].compactMap { $0 }.joined(separator: ";"),
            relay: relay, expectFingerprint: expectFingerprint)
        let attempt = CoreClient.Attempt()
        connectionAttempt = attempt
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            do {
                var shared: Sharing?
                let client = try CoreClient.connect(config, attempt: attempt) { c in
                    let sharing = Sharing(client: c)
                    shared = sharing
                    c.onStage = { [weak self] stage in
                        DispatchQueue.main.async {
                            guard let self, self.generation == gen else { return }
                            self.stage = stage
                            // Past the hello the owner has said yes.
                            if stage >= 3 { self.pairingCode = nil }
                        }
                    }
                    c.onPairing = { [weak self] code, _ in
                        DispatchQueue.main.async { if let self, self.generation == gen { self.pairingCode = code } }
                    }
                    c.onMessage = { [weak self] m in self?.message(m, sharing: sharing, generation: gen) }
                    c.onSoundPacket = { [weak self] data, flags, seq, timeUs in
                        guard let self else { return }
                        let arrivedUs = DispatchTime.now().uptimeNanoseconds / 1000
                        // The packet's age on arrival, on the host's clock as the frames give it.
                        self.statsLock.lock()
                        if let off = self.hostOffsetUs {
                            let age = Double(Int64(arrivedUs) + off - Int64(timeUs)) / 1000
                            self.soundAges.append(age)
                            if self.soundAges.count > 400 { self.soundAges.removeFirst(200) }
                        }
                        self.statsLock.unlock()
                        self.sound.packet(data, flags: flags, seq: seq, arrivalUs: arrivedUs, connection: gen)
                    }
                    c.onBlob = { what, id, kind, header, data, complete in
                        sharing.blob(what: what, id: id, kind: kind, header: header, data: data, complete: complete)
                    }
                    #if os(macOS)
                    // Core callbacks are serialized. Capture each inbox by value when draining.
                    var cursorInbox = CursorInbox()
                    #endif
                    c.onStream = { [weak self] info in
                        #if os(macOS)
                        cursorInbox = CursorInbox()
                        #endif
                        self?.streamStarted(info, generation: gen)
                        DispatchQueue.main.async { if let self, self.generation == gen { self.letIn?() } }
                    }
                    c.onStream2 = { [weak self] info in self?.stream2Started(info, generation: gen) }
                    c.onFrame2 = { [weak self] data, flags, number, captureUs, ageUs in
                        self?.frame2(data, key: flags & 1 != 0, number: number, captureUs: captureUs, ageUs: ageUs, generation: gen)
                    }
                    c.onFrame = { [weak self] data, flags, number, captureUs, ageUs in
                        let receivedNs = DispatchTime.now().uptimeNanoseconds
                        var timing = HostFrameTiming()
                        var start: UInt64 = 0, end: UInt64 = 0, sent: UInt64 = 0
                        if rm_current_frame_timing(&start, &end, &sent, &timing.syncRTTUs) == 1 {
                            timing.stages = .init(captureUs: captureUs, encodeStartUs: start, encodeEndUs: end, sendUs: sent)
                        }
                        // The host's clock against this one, from a frame whose age the core knows.
                        if let self, ageUs >= 0 {
                            self.statsLock.lock()
                            self.hostOffsetUs = Int64(captureUs) + ageUs - Int64(receivedNs / 1000)
                            self.statsLock.unlock()
                        }
                        self?.frame(
                            data, key: flags & 1 != 0, recovery: flags & 2 != 0, number: number, captureUs: captureUs,
                            ageUs: ageUs, generation: gen, receivedNs: receivedNs, hostTiming: timing)
                    }
                    // Without this the host draws its cursor into the picture.
                    let here = InputSettings.localPointer
                    DispatchQueue.main.async { [weak self] in if self?.generation == gen { self?.pointerHere = here } }
                    if here {
                    c.onCursorShape = { [weak self] image, hotX, hotY in
                        DispatchQueue.main.async {
                            guard let self, self.generation == gen else { return }
                            self.hostCursor = .some(image.map { HostCursor(image: $0, hotX: hotX, hotY: hotY) })
                            self.cursorShapeChanged?()
                        }
                    }
                    }
                    c.onCursorAt = { [weak self] x, y, visible in
                        #if os(macOS)
                        // The core exposes the motion number only for this callback.
                        let id = rm_current_cursor_motion()
                        let inbox = cursorInbox
                        guard inbox.offer((x, y, visible, id == UInt64.max ? nil : id)) else { return }
                        #endif
                        DispatchQueue.main.async {
                            guard let self, self.generation == gen else { return }
                            #if os(macOS)
                            guard let update = inbox.take() else { return }
                            if update.reset { self.resetCursorPrediction?() }
                            let (x, y, visible, motion) = update.position
                            self.cursorMotion = motion
                            #endif
                            let changedDisplay = self.hostCursorAt?.visible != visible
                            self.hostCursorAt = (x, y, visible)
                            if changedDisplay, self.client?.host.os == "macos" || self.client?.host.os == "windows" { self.cursorShapeChanged?() }
                            self.cursorMoved?(x, y, visible)
                        }
                    }
                    c.onClosed = { [weak self] reason in
                        DispatchQueue.main.async {
                            guard let self, self.generation == gen else { return }
                            if self.client == nil, case .connecting = self.state {
                                self.earlyClose = reason
                            } else {
                                self.closed(reason, generation: gen)
                            }
                        }
                    }
                }
                let hostName = client.host.name
                let features = client.features
                DispatchQueue.main.async {
                    guard let self, self.generation == gen, case .connecting = self.state else {
                        client.close()
                        return
                    }
                    self.client = client
                    #if os(macOS)
                    self.canPredictCursor = self.pointerHere && features.contains("cursor_motion_v1")
                    #endif
                    self.features = features
                    if let reason = self.earlyClose {
                        self.earlyClose = nil
                        self.closed(reason, generation: gen)
                        return
                    }
                    client.onSecondFactor { [weak self, weak client = client] left in
                        DispatchQueue.main.async {
                            guard let self, let client, self.generation == gen else { return }
                            if let code = Self.automaticCode {
                                print("remoteman: second factor asked (\(left) tries left), answering with the given code")
                                Self.automaticCode = left >= 0 ? nil : code
                                client.secondFactor(code: code, remember: false)
                            } else {
                                self.secondFactor = SecondFactorAsk(left: left)
                            }
                        }
                    }
                    // A computer that lets this device watch only: say so once, since nothing it does will reach it.
                    if !features.contains("input") { self.showNotice(Self.viewOnlyNotice) }
                    self.sharing = shared
                    shared?.transferChanged = { [weak self] t in
                        guard let self, self.generation == gen else { return }
                        self.transferChanged(t)
                    }
                    self.pairingCode = nil
                    self.loggingIn = false
                    self.state = .streaming(hostName.isEmpty ? target : hostName)
                    self.syncInputState()
                    #if os(macOS)
                        self.syncInputViews()
                    #endif
                    self.startStats()
                    let pads = Gamepads(wanted: { [weak self] in self?.gamepadAllowed == true }) { [weak self] pad, flags, buttons, lt, rt, lx, ly, rx, ry in
                        self?.client?.gamepad(pad: pad, flags: flags, buttons: buttons, lt: lt, rt: rt, lx: lx, ly: ly, rx: rx, ry: ry) ?? false
                    }
                    pads.setRoundTripUs(self.wanRttUs)
                    self.gamepads?.stop()
                    self.gamepads = pads
                    client.onRumble { [weak pads] pad, large, small in
                        pads?.rumble(pad: pad, large: large, small: small)
                    }
                    if self.interactionActive { pads.start() }
                    // What was on for this computer last time comes back on. The microphone and
                    // camera only for those who asked for that, and only where the system has
                    // already said yes (so that nothing is asked as a session starts).
                    if self.remembered("sound") { self.setSound(true) }
                    if self.remembered("clipboard") { self.setClipboard(true) }
                    if ViewerPrefs.rememberMedia {
                        if self.remembered("mic"), AVCaptureDevice.authorizationStatus(for: .audio) == .authorized { self.setMic(true) }
                        if self.remembered("camera"), AVCaptureDevice.authorizationStatus(for: .video) == .authorized { self.setCamera(true) }
                    }
                    self.applyPreferredBitrate(for: self.sentDisplay ?? display)
                    // A computer lets its picture get smaller unless told not to.
                    if !Adapt.saved(for: self.target) { self.setAdapt(false) }
                    if self.canRequestVolume { self.refreshOutputVolume() }
                }
            } catch {
                DispatchQueue.main.async {
                    guard let self, self.generation == gen else { return }
                    // A computer that is logging its owner in for this device (it was locked,
                    // or nobody was logged in) is tried again until it is ready.
                    if self.comeBack(after: "\(error)", generation: gen) { return }
                    self.loggingIn = false
                    self.lockedAsk = Self.lockedWords("\(error)")
                    self.state = .failed(Self.plain("\(error)"))
                }
            }
        }
    }

    /// For trying the session's controls where there is no picture to show (the simulator has
    /// no hardware decoder): a session with nothing behind it.
    func demo(name: String) {
        guard !isActive else { return }
        generation += 1
        state = .streaming(name)
    }

    /// Play a recording at its own rate, over and over.
    func play(recording url: URL) {
        guard !isActive else { return }
        let rec: Recording
        do { rec = try Recording(url: url) } catch {
            lockedAsk = Self.lockedWords("\(error)")
            state = .failed(Self.plain("\(error)"))
            return
        }
        generation += 1
        let gen = generation
        pipeLock.withLock { primaryGeneration = gen }
        playing = true
        state = .streaming(url.lastPathComponent)
        startStats()
        Thread.detachNewThread { [weak self] in
            let interval = 1.0 / Double(max(rec.info.refresh, 1))
            while let self, self.playing, self.generation == gen {
                self.streamStarted(rec.info, generation: gen)
                let start = DispatchTime.now().uptimeNanoseconds
                for (i, f) in rec.frames.enumerated() {
                    guard self.playing, self.generation == gen else { return }
                    let due = start + UInt64(Double(i) * interval * 1e9)
                    let now = DispatchTime.now().uptimeNanoseconds
                    if due > now { usleep(UInt32((due - now) / 1000)) }
                    rec.data.withUnsafeBytes { raw in
                        self.frame(
                            UnsafeRawBufferPointer(rebasing: raw[f.range]), key: f.key, number: f.number,
                            captureUs: f.captureUs, ageUs: -1, generation: gen)
                    }
                }
            }
        }
    }

    func answerSecondFactor(code: String, remember: Bool) {
        secondFactor = nil
        client?.secondFactor(code: code, remember: remember)
    }

    func disconnect() {
        connectionAttempt?.cancel()
        connectionAttempt = nil
        generation += 1
        secondFactor = nil
        playing = false
        let c = client
        client = nil
        c?.close()
        teardown()
        state = .idle
    }

    /// A computer that says it is logging its owner in for this device is tried again in a few
    /// seconds, some ten times. The words can come as the refusal of the hello or as the reason
    /// the connection was closed. True if another try is on its way.
    private func comeBack(after reason: String, generation gen: Int) -> Bool {
        guard ["logging in:", "logging_in:"].contains(where: { reason.lowercased().contains($0) }), loginRetries < 10, let again else { return false }
        loginRetries += 1
        let c = client
        client = nil
        c?.close()
        // As after any session: what was on (sound, clipboard, microphone) is asked for afresh.
        teardown()
        loggingIn = true
        state = .connecting(target)
        DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in
            guard let self, self.generation == gen else { return }
            self.retrying = true
            again()
        }
        return true
    }

    private func closed(_ reason: String, generation gen: Int) {
        guard gen == generation else { return }
        if comeBack(after: reason, generation: gen) { return }
        // The Windows host reports failure to open the virtual display before it sends its
        // stream. Keep this attempt's mirror capability before teardown clears the hello.
        mirrorAvailableAfterDisplayFailure = placement != .mirror && has("mirror")
            && renderer?.videoSize == nil && reason.contains("the driver's frame channel didn't appear in ")
        closeCode = client?.closeCode ?? -1
        secondFactor = nil
        // On 3 the computer's key is kept: pairing again still checks it is the same computer.
        let c = client
        client = nil
        c?.close()
        teardown()
        lockedAsk = Self.lockedWords(reason)
        state = .failed(Self.plain(reason))
    }

    private func teardown() {
        sound.route.wanted = false
        micRoute.wanted = false
        cameraRoute.wanted = false
        updateMedia()
        gamepads?.stop()
        gamepads = nil
        pairingCode = nil
        streamHDR = false
        loggingIn = false
        timer?.invalidate()
        timer = nil
        pipeLock.lock()
        let d = decoder
        primaryGeneration = nil
        decoder = nil
        info = nil
        pipeLock.unlock()
        d?.invalidate()
        renderer?.clear()
        pipeLock.lock()
        secondGeneration = nil
        let d2 = decoder2
        decoder2 = nil
        pipeLock.unlock()
        d2?.invalidate()
        renderer2?.clear()
        secondOn = false
        secondDisplay = nil
        aimLock.withLock { aimed = 0 }
        sharing?.stop()
        sharing = nil
        features = []
        syncInputState()
        wanRttUs = 0
        statsLock.withLock { recentDecodeMedianMs = .nan }
        wanStats = CoreClient.WanStats()
        isGamingMode = false
        primarySize = nil
        lastVsyncReportTime = 0
        resetOutputVolume()
        lastVolumePoll = -Double.infinity
        volumeMaximum = 1
        sound.setPlaybackGain(1)
        playbackVolume = 1
        lastAudibleVolume = 1
        notice = nil
        soundOn = false
        micOn = false
        clipboardOn = false
        transfers = []
        hostBitrate = 0
        hostUs = 0
        bitrateLimit = 0
        initialDecoders = []
        primaryChroma = nil
        primaryDepth = nil
        primaryCodec = nil
        limitBeforeOverride = nil
        displayBeforeOverride = nil
        #if os(macOS)
            syncInputViews()
        #endif
        hostCursor = nil
        hostCursorAt = nil
        #if os(macOS)
        cursorMotion = nil
        cursorStreamSize = nil
        canPredictCursor = false
        pointerCurve = nil
        pointerCurveChanged?(nil)
        resetCursorPrediction?()
        #endif
        cursorShapeChanged?()
    }

    // MARK: Pipeline (core or playback thread)

    private func streamStarted(_ info: StreamInfo, generation gen: Int) {
        DispatchQueue.main.async { [weak self] in
            guard let self, self.generation == gen, self.isActive else { return }
            #if os(macOS)
            self.cursorMotion = nil
            self.cursorStreamSize = CGSize(width: info.width, height: info.height)
            self.resetCursorPrediction?()
            #endif
            self.renderer?.headroom = { [weak self] in self?.currentHeadroomNow() ?? ViewerSession.headroomNow }
            self.renderer?.setHDR(info.hdr)
            self.streamHDR = info.hdr
            self.primarySize = (width: info.width, height: info.height, refresh: info.refresh)
            // Windows and Linux hosts tear down the second display on a primary format restart.
            // Never auto-reopen the second display while Gaming Mode is active.
            let formatChanged = (self.primaryChroma != nil && self.primaryChroma != info.chroma)
                || (self.primaryDepth != nil && self.primaryDepth != info.depth)
            if !self.isGamingMode,
               formatChanged,
               self.client?.host.os == "windows" || self.client?.host.os == "linux",
               self.secondOn, let second = self.secondDisplay {
                self.setSecondDisplay(second)
            }
            self.primaryChroma = info.chroma
            self.primaryDepth = info.depth
            self.primaryCodec = info.codec == .av1 ? "av1" : "hevc"
        }
        let d = VideoDecoder(
            info: info,
            onFrame: { [weak self] f in
                guard let self else { return }
                self.statsLock.lock()
                self.decodeTimes.append(f.decodeSeconds)
                if self.decodeLog.count < 200_000 {
                    self.decodeLog.append((DispatchTime.now().uptimeNanoseconds, f.decodeSeconds))
                }
                self.statsLock.unlock()
                self.renderer?.submit(f)
            },
            onError: { [weak self] e in self?.note(error: e) })
        pipeLock.lock()
        guard primaryGeneration == gen else { pipeLock.unlock(); return }
        let old = decoder
        decoder = d
        self.info = info
        pipeLock.unlock()
        old?.invalidate()
    }

    private func frame(
        _ data: UnsafeRawBufferPointer, key: Bool, recovery: Bool = false, number: UInt32, captureUs: UInt64, ageUs: Int64,
        generation gen: Int, receivedNs: UInt64 = DispatchTime.now().uptimeNanoseconds, hostTiming: HostFrameTiming = .init()
    ) {
        statsLock.lock()
        received += 1
        receivedBytes += data.count
        let arrived = DispatchTime.now().uptimeNanoseconds
        if receivedLog.count < 200_000 { receivedLog.append(arrived) }
        // A wait of 55 ms or more before this frame: remember when, to spot a rhythm.
        if let last = lastArrival, arrived - last > 55_000_000 {
            pauses.append(arrived)
            if pauses.count > 40 { pauses.removeFirst(pauses.count - 40) }
        }
        lastArrival = arrived
        if ageUs >= 0 { arrivalAges.append(Double(ageUs) / 1000) }
        if key { keyframesReceived += 1 }
        if frameLog.count < 200_000 {
            frameLog.append((number, data.count, key ? 1 : recovery ? 2 : 0, DispatchTime.now().uptimeNanoseconds))
        }
        if recovery { recoveryPoints += 1
        }
        statsLock.unlock()
        pipeLock.lock()
        defer { pipeLock.unlock() }
        guard primaryGeneration == gen, let decoder else { return }
        decoder.enqueue(data, key: key, number: number, captureUs: captureUs, ageUs: ageUs,
                        receivedNs: receivedNs, hostTiming: hostTiming)
    }

    // MARK: Run summary (for unattended measurements)

    private var lastArrival: UInt64?
    private var pauses: [UInt64] = []

    /// Whether frames have been arriving with a pause about every half second (512 Wi-Fi time
    /// units) over the last several seconds: the mark of the device's radio leaving its channel
    /// at regular intervals, which Apple's peer-to-peer Wi-Fi (AirDrop, AirPlay, Continuity) and
    /// background scans do. Nothing is wrong with the stream when this shows; the link is pausing.
    /// Call with `statsLock` held.
    private func rhythmicPauses(now: UInt64) -> Int {
        let recent = pauses.filter { now - $0 < 8_000_000_000 }
        guard recent.count >= 6 else { return 0 }
        let steps = zip(recent.dropFirst(), recent).map { Double($0 - $1) / 1e6 }
        let onBeat = steps.filter { $0 > 470 && $0 < 580 }.count
        return Double(onBeat) >= Double(steps.count) * 0.7 ? recent.count : 0
    }
    private var rhythmSeen = 0
    private var keyframesReceived = 0
    /// Every frame handed over by the core: its number, size, whether a keyframe, and when.
    private var frameLog: [(UInt32, Int, Int, UInt64)] = []
    private var recoveryPoints = 0

    /// The frame log as CSV, and the frames around the longest waits between two frames.
    func frameReport(stalls: Int = 4) -> (csv: String, text: String) {
        statsLock.lock()
        let log = frameLog
        statsLock.unlock()
        guard let t0 = log.first?.3 else { return ("", "no frames") }
        var csv = "number,bytes,flags,ms\n"
        for f in log { csv += "\(f.0),\(f.1),\(f.2),\(String(format: "%.2f", Double(f.3 - t0) / 1e6))\n" }
        let sizes = log.map { $0.1 }.sorted()
        var text = "frames \(log.count), bytes median \(sizes[sizes.count / 2]) p95 \(sizes[sizes.count * 95 / 100]) max \(sizes.last ?? 0)\n"
        // How many numbers each loss skipped, and whether a recovery point followed.
        var skips: [Int: Int] = [:]
        var unflagged = 0
        for i in 1..<max(1, log.count) {
            let skipped = Int(log[i].0) - Int(log[i - 1].0) - 1
            if skipped > 0 {
                skips[min(skipped, 12), default: 0] += 1
                if log[i].2 == 0 { unflagged += 1 }
            }
        }
        text += "recovery points \(recoveryPoints); numbers skipped per loss (12 = 12 or more): "
            + skips.keys.sorted().map { "\($0): \(skips[$0]!)" }.joined(separator: ", ")
            + "; resumed on an unflagged frame \(unflagged) times\n"
        // The longest waits before a frame, after the first three seconds.
        let waits = (1..<log.count).filter { log[$0].3 - t0 > 3_000_000_000 }
            .map { ($0, Double(log[$0].3 - log[$0 - 1].3) / 1e6) }.sorted { $0.1 > $1.1 }.prefix(stalls)
        for (i, ms) in waits.sorted(by: { $0.0 < $1.0 }) {
            text += String(format: "wait of %.1f ms before frame %d (numbers skipped: %d):\n", ms, log[i].0, Int(log[i].0) - Int(log[i - 1].0) - 1)
            for j in max(0, i - 4)...min(log.count - 1, i + 6) {
                let dt = j > 0 ? Double(log[j].3 - log[j - 1].3) / 1e6 : 0
                text += String(format: "  %@ #%d  %6d B  +%.1f ms%@\n", j == i ? ">" : " ", log[j].0, log[j].1, dt, log[j].2 == 1 ? "  KEY" : log[j].2 == 2 ? "  RECOVERY" : "")
            }
        }
        return (csv, text)
    }
    private var receivedLog: [UInt64] = []
    private var decodeLog: [(UInt64, Double)] = []

    /// Figures over the run so far, leaving out the first `skip` seconds after the first frame.
    func summary(skip: Double) -> String {
        let shown = renderer?.takeShownLog() ?? []
        statsLock.lock()
        let received = receivedLog, decodes = decodeLog
        statsLock.unlock()
        guard let first = received.first, let last = received.last else { return "no frames received" }
        let from = first + UInt64(skip * 1e9)
        let seconds = Double(last - min(last, from)) / 1e9
        guard seconds > 0.5 else { return "too short a run to summarise (\(received.count) frames)" }
        func pct(_ v: [Double], _ p: Double) -> String {
            guard !v.isEmpty else { return "–" }
            let s = v.sorted()
            return String(format: "%.2f", s[min(s.count - 1, Int(Double(s.count) * p))])
        }
        let ages = shown.filter { $0.0 >= from && $0.1 >= 0 }.map { Double($0.1) / 1000 }
        let shownCount = shown.filter { $0.0 >= from }.count
        let recv = received.filter { $0 >= from }.count
        let dec = decodes.filter { $0.0 >= from }.map { $0.1 * 1000 }
        // Gaps between frames shown, to see stutter that an average rate hides.
        let times = shown.filter { $0.0 >= from }.map { $0.0 }
        let gaps = zip(times.dropFirst(), times).map { Double($0 - $1) / 1e6 }
        var out = "summary over \(String(format: "%.1f", seconds)) s (first \(skip) s left out): \(info?.label ?? "?")\n"
        out += "  shown \(String(format: "%.1f", Double(shownCount) / seconds)) fps, received \(String(format: "%.1f", Double(recv) / seconds)) fps (\(recv) frames)\n"
        out += "  age at presentation ms: median \(pct(ages, 0.5)) p95 \(pct(ages, 0.95)) p99 \(pct(ages, 0.99)) max \(pct(ages, 1.0)) (\(ages.count) frames with a clock)\n"
        out += "  decode ms: median \(pct(dec, 0.5)) p95 \(pct(dec, 0.95)) p99 \(pct(dec, 0.99)) max \(pct(dec, 1.0))\n"
        out += "  gap between frames shown ms: median \(pct(gaps, 0.5)) p99 \(pct(gaps, 0.99)) max \(pct(gaps, 1.0))\n"
        let onScreen = renderer?.takeOnScreenLog() ?? []
        out += "  arrival to on screen ms: median \(pct(onScreen, 0.5)) p95 \(pct(onScreen, 0.95)) p99 \(pct(onScreen, 0.99)) (\(onScreen.count) frames; drawn \(VideoRenderer.onArrival ? "as they arrive" : "at the display's tick"))\n"
        if let st = renderer?.takeStageLogs(), !st.commit.isEmpty {
            out += "  of that, arrival to handed to the GPU ms: median \(pct(st.commit, 0.5)) p95 \(pct(st.commit, 0.95)); to the GPU done: median \(pct(st.gpu, 0.5)) p95 \(pct(st.gpu, 0.95))\n"
        }
        statsLock.lock()
        let beats = rhythmSeen
        statsLock.unlock()
        out += "  half-second Wi-Fi pause rhythm seen in \(beats) of the half-second checks\n"
        if let c = client {
            let cs = c.stats
            out += "  lost \(cs.lost), loss reports \(cs.keyframeRequests), keyframes received \(keyframesReceived), recovery points \(recoveryPoints) (whole run), round trip \(String(format: "%.2f", Double(cs.roundTripUs) / 1000)) ms, decode errors \(decodeErrors)"
        }
        return out
    }

    private func note(error: String) {
        statsLock.lock()
        decodeErrors += 1
        lastError = error
        statsLock.unlock()
    }

    // MARK: Stats

    #if os(macOS)
        /// The figures (⌥⌘I) kept once a second while a picture is coming, in
        /// ~/Library/Logs/remoteman-viewer.log: what this Mac adds can then be set beside the
        /// computer's own log. Started afresh when it passes 4 MB.
        final class FiguresLog {
            private let url = FileManager.default.urls(for: .libraryDirectory, in: .userDomainMask)[0].appendingPathComponent("Logs/remoteman-viewer.log")
            private var handle: FileHandle?
            private var half = false
            private var mouse = RawMouse.Counts()
            private var pendingPresentation = VideoRenderer.PresentationTelemetry()
            private let stamp: ISO8601DateFormatter = {
                let f = ISO8601DateFormatter()
                f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
                return f
            }()

            func add(_ s: Snapshot, streaming: Bool) {
                // Every other half second, and nothing while there is no stream.
                half.toggle()
                if streaming {
                    pendingPresentation.append(s.presentation)
                } else {
                    pendingPresentation = .init()
                }
                // (A captured mouse's reports and what was sent of them, over the second.)
                if half { mouse = RawMouse.takeCounts() }
                guard streaming, half, s.receivedFps > 0 || s.shownFps > 0 else { return }
                let pres = pendingPresentation
                pendingPresentation = .init()
                func f(_ x: Double, _ digits: Int = 1) -> String { x.isNaN ? "-" : String(format: "%.\(digits)f", x) }
                func pct(_ values: [Double], _ p: Double) -> Double {
                    guard !values.isEmpty else { return .nan }
                    let sorted = values.sorted()
                    if p <= 0.5 { return sorted[sorted.count / 2] }
                    let idx = max(0, min(sorted.count - 1, (sorted.count * Int((p * 100).rounded()) - 1) / 100))
                    return sorted[idx]
                }
                let pendingP50 = pct(pres.pendingMs, 0.5)
                let pendingP95 = pct(pres.pendingMs, 0.95)
                let gpuP50 = pct(pres.gpuMs, 0.5)
                let gpuP95 = pct(pres.gpuMs, 0.95)
                let gpuToDispP50 = pct(pres.gpuToDispMs, 0.5)
                let gpuToDispP95 = pct(pres.gpuToDispMs, 0.95)
                let gapP99 = pct(pres.presentedGapsMs, 0.99)
                let gapMax = pres.presentedGapsMs.max() ?? .nan
                let cbLagP50 = pct(pres.presentCbLagMs, 0.5)
                let inflightSorted = pres.inFlightAtCommit.sorted()
                let inflightP50 = inflightSorted.isEmpty ? "-" : "\(inflightSorted[inflightSorted.count / 2])"
                let inflightMax = inflightSorted.last.map(String.init) ?? "-"
                let gridStr = pres.gridRuns.map(String.init) ?? "-"
                let timing = s.frameLatency.map { summary in
                    let frame = summary.median
                    return " capture_to_display_est=\(f(frame.totalMs, 2))ms encode=\(f(frame.host.stages?.encodeMs ?? .nan, 2))ms"
                        + " transport_est=\(f(frame.transportMs, 2))ms encoded_to_display_est=\(f(frame.encodedToDisplayMs, 2))ms"
                        + " sync_rtt=\(f(Double(frame.host.syncRTTUs) / 1000, 2))ms"
                } ?? ""
                let line =
                    "\(stamp.string(from: Date())) \(s.size.replacingOccurrences(of: " × ", with: "x")) \(s.codec.replacingOccurrences(of: " ", with: "-")) \(s.chroma)"
                    + " received=\(f(s.receivedFps, 0))fps shown=\(f(s.shownFps, 0))fps mbit=\(f(s.megabitsPerSecond))"
                    + " host_target=\(s.hostBitrate / 1_000_000) decode_median=\(f(s.decodeMedianMs, 2))ms decode_max=\(f(s.decodeMaxMs, 2))ms"
                    + " age_at_present=\(f(s.ageMs))ms arrival_age=\(f(s.arrivalMs))ms host=\(f(s.hostMs))ms network=\(f(s.networkMs))ms round_trip=\(f(s.roundTripMs, 2))ms lost=\(s.lost) loss_reports=\(s.keyframeRequests)"
                    + " replaced_unseen=\(s.replaced) decode_errors=\(s.decodeErrors)"
                    + " arrival_to_screen_median=\(f(s.onScreenMedianMs))ms arrival_to_screen_p95=\(f(s.onScreenP95Ms))ms"
                    + " pending_ms=\(f(pendingP50, 2))/\(f(pendingP95, 2)) gpu_ms=\(f(gpuP50, 2))/\(f(gpuP95, 2))"
                    + " gpu_to_disp_p50=\(f(gpuToDispP50, 2))ms gpu_to_disp_p95=\(f(gpuToDispP95, 2))ms"
                    + " gap_p99=\(f(gapP99, 2))ms gap_max=\(f(gapMax, 2))ms grid_runs=\(gridStr)"
                    + " metalfx=\(pres.metalFX ? 1 : 0) inflight_max=\(pres.inFlightLimit)"
                    + " inflight_cur=\(inflightP50)/\(inflightMax) cb_lag_p50=\(f(cbLagP50, 2))ms"
                    + timing
                    + " mouse_said=\(mouse.said) mouse_sent=\(mouse.sent) mouse_hid=\(mouse.hid) mouse_gc=\(mouse.gc) mouse_fps=\(mouse.fps) mouse_tracked=\(mouse.tracked)\n"
                if handle == nil {
                    let size = (try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? Int) ?? 0
                    if size > 4_000_000 { try? FileManager.default.removeItem(at: url) }
                    if !FileManager.default.fileExists(atPath: url.path) { FileManager.default.createFile(atPath: url.path, contents: nil) }
                    handle = try? FileHandle(forWritingTo: url)
                    _ = try? handle?.seekToEnd()
                }
                try? handle?.write(contentsOf: Data(line.utf8))
            }
        }
        private let figuresLog = FiguresLog()
    #endif

    struct Snapshot {
        var label = ""
        var connectionPath: ConnectionPath = .unknown
        var shownFps = 0.0
        var receivedFps = 0.0
        var decodeMedianMs = Double.nan
        var decodeMaxMs = Double.nan
        var ageMs = Double.nan
        var lost: UInt32 = 0
        var keyframeRequests: UInt32 = 0
        var roundTripMs = Double.nan
        var latestRoundTripMs = Double.nan
        /// Capture to display for primary frames that actually reached the screen.
        var frameLatency: FrameLatency.Summary?
        var replaced = 0
        var decodeErrors = 0
        var lastError = ""
        var wifiPausing = false
        var megabitsPerSecond = Double.nan
        /// From a picture's coming here to the screen showing it (the window server says when).
        var onScreenMedianMs = Double.nan
        var onScreenP95Ms = Double.nan
        /// Per-interval presentation and Metal stage samples for telemetry logging.
        var presentation = VideoRenderer.PresentationTelemetry()
        /// "AV1 10-bit" and "4:2:0", once the stream is known.
        var codec = ""
        var chroma = ""
        /// The picture's size, "2752 × 2064", and what the host encodes it at (0: not told).
        var size = ""
        var hostBitrate = 0
        /// Median age on arrival, and of that, the computer's share (it says) and the network's.
        var arrivalMs = Double.nan
        var hostMs = Double.nan
        var networkMs = Double.nan
        /// Sound, while it plays: live jitter buffer telemetry and recovery counts.
        var soundOn = false
        var soundBufferMs = 0.0
        var soundConcealed = 0
        var soundRedRecovered = 0
        var soundDropped = 0
        var soundJitterMs = 0.0
        var soundRatePpm: Int32 = 0

        var text: String {
            func f(_ x: Double, _ digits: Int = 1) -> String { x.isNaN ? "–" : String(format: "%.\(digits)f", x) }
            var s = "\(label)\n"
            s += "shown \(f(shownFps, 0)) fps · received \(f(receivedFps, 0)) fps · replaced unseen \(replaced)\n"
            if !hostMs.isNaN { s += "computer \(f(hostMs)) ms · network \(f(networkMs)) ms\n" }
            s += "decode \(f(decodeMedianMs, 2)) ms (max \(f(decodeMaxMs, 2))) · age \(f(ageMs)) ms\n"
            s += "lost \(lost) · loss reports \(keyframeRequests) · round trip \(f(roundTripMs, 2)) ms"
            if soundOn {
                s += "\nsound buffer \(f(soundBufferMs, 0)) ms · jitter \(f(soundJitterMs, 1)) ms · RED \(soundRedRecovered) · concealed \(soundConcealed) · left out \(soundDropped)"
                #if os(iOS)
                    // What the device itself adds after the buffer, and where the sound goes.
                    let a = AVAudioSession.sharedInstance()
                    let route = a.currentRoute.outputs.map { $0.portType.rawValue }.joined(separator: ",")
                    s += "\nsound out \(route) · output \(f(a.outputLatency * 1000, 0)) ms · I/O \(f(a.ioBufferDuration * 1000, 1)) ms"
                #endif
            }
            if decodeErrors > 0 { s += "\ndecode errors \(decodeErrors): \(lastError)" }
            if wifiPausing { s += "\nWi-Fi is pausing about twice a second (not the stream)" }
            return s
        }
    }

    /// The numbers since the last call.
    func takeStats() -> Snapshot {
        var s = Snapshot()
        let now = DispatchTime.now().uptimeNanoseconds
        let counters = renderer?.counters() ?? (0, 0, -1)
        statsLock.lock()
        let dt = max(Double(now - lastTick) / 1e9, 0.001)
        lastTick = now
        s.receivedFps = Double(received) / dt
        received = 0
        s.megabitsPerSecond = Double(receivedBytes) * 8 / dt / 1_000_000
        receivedBytes = 0
        let times = decodeTimes.sorted()
        decodeTimes.removeAll(keepingCapacity: true)
        let ages = arrivalAges.sorted()
        arrivalAges.removeAll(keepingCapacity: true)
        s.decodeErrors = decodeErrors
        s.lastError = lastError
        s.wifiPausing = rhythmicPauses(now: now) > 0
        if s.wifiPausing { rhythmSeen += 1 }
        s.shownFps = Double(counters.0 - lastPresented) / dt
        lastPresented = counters.0
        statsLock.unlock()
        if !times.isEmpty {
            s.decodeMedianMs = times[times.count / 2] * 1000
            s.decodeMaxMs = times[times.count - 1] * 1000
            statsLock.withLock { recentDecodeMedianMs = s.decodeMedianMs }
        }
        s.replaced = counters.1
        if counters.2 >= 0 { s.ageMs = Double(counters.2) / 1000 }
        if let frames = renderer?.takeOnScreenRecent(), !frames.isEmpty {
            let shown = frames.map(\.localMs).sorted()
            s.onScreenMedianMs = shown[shown.count / 2]
            s.onScreenP95Ms = shown[min(shown.count - 1, shown.count * 95 / 100)]
            // One consistent interval for the headline, graph and breakdown.
            s.frameLatency = FrameLatency.summary(frames, fromCapture: true)
        }
        if let pres = renderer?.takePresentationTelemetry() {
            s.presentation = pres
        }
        pipeLock.lock()
        s.label = info?.label ?? "waiting for the stream"
        if let info {
            s.codec = "\(info.codec == .av1 ? "AV1" : "HEVC") \(info.depth)-bit"
            s.chroma = info.chroma == 444 ? "4:4:4" : "4:2:0"
            s.size = "\(info.width) × \(info.height)"
        }
        pipeLock.unlock()
        if let c = client {
            let cs = c.stats
            let ws = c.wanStats()
            wanStats = ws
            let minUs = ws.rttMinUs > 0 ? ws.rttMinUs : UInt64(cs.roundTripUs)
            let latestUs = UInt64(cs.latestRoundTripUs)
            let rttUs = GamingMode.effectiveRttUs(minUs: minUs, p50Us: ws.rttP50Us, latestUs: latestUs)
            wanRttUs = rttUs
            gamepads?.setRoundTripUs(rttUs)
            #if os(macOS)
                for view in inputViews.allObjects { view.updateWanRttUs(rttUs) }
            #endif
            s.lost = cs.lost; s.connectionPath = c.connectionPath
            s.keyframeRequests = cs.keyframeRequests
            if cs.roundTripUs > 0 { s.roundTripMs = Double(cs.roundTripUs) / 1000 }
            if cs.latestRoundTripUs > 0 { s.latestRoundTripMs = Double(cs.latestRoundTripUs) / 1000 }
        }
        s.hostBitrate = hostBitrate
        // Where a frame's time goes before it arrives: at the computer (it says), and the rest on the way.
        if !ages.isEmpty { s.arrivalMs = ages[ages.count / 2] }
        if hostUs > 0 {
            s.hostMs = Double(hostUs) / 1000
            if !s.arrivalMs.isNaN { s.networkMs = max(0, s.arrivalMs - s.hostMs) }
        }
        s.soundOn = soundOn
        if soundOn {
            let c = sound.takeCounters()
            s.soundBufferMs = c.bufferMs
            s.soundConcealed = c.concealed
            s.soundRedRecovered = c.redRecovered
            s.soundDropped = c.dropped
            s.soundJitterMs = c.jitterMs
            s.soundRatePpm = c.ratePpm
        }
        return s
    }

    private func startStats() {
        timer?.invalidate()
        _ = takeStats()
        timer = Timer.scheduledTimer(withTimeInterval: 0.5, repeats: true) { [weak self] _ in
            guard let self else { return }
            let snapshot = self.takeStats()
            self.stats = snapshot
            self.statsText = snapshot.text
            if self.canRequestVolume, self.hostOutput == nil || ProcessInfo.processInfo.systemUptime - self.lastVolumePoll >= 2.0 {
                self.refreshOutputVolume()
            }
            #if os(macOS)
                self.figuresLog.add(snapshot, streaming: { if case .streaming = self.state { true } else { false } }())
            #endif
        }
    }
}
