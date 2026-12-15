// GPUI edits the same typed preferences that the Mac input, display and session code reads.
import AppKit

extension Notification.Name {
    static let viewerLanguageDidChange = Notification.Name("RemotemanViewerLanguageDidChange")
}

private let viewerLanguageKey = "gpui.language"

func viewerUsesGerman() -> Bool {
    let defaults = UserDefaults.standard
    if defaults.string(forKey: viewerLanguageKey) == "en" { return false }
    let preferred = defaults.stringArray(forKey: "AppleLanguages") ?? Locale.preferredLanguages
    // Regional variants and app-specific preferences follow Apple's language order.
    for tag in preferred {
        switch Locale(identifier: tag).language.languageCode?.identifier {
        case "de": return true
        case "en": return false
        default: continue
        }
    }
    return false
}

func viewerText(_ english: String, _ german: String) -> String {
    viewerUsesGerman() ? german : english
}

@_cdecl("rm_viewer_uses_german")
public func readViewerGerman() -> Bool { viewerUsesGerman() }

private var lastGerman = false
private var languageObservers: [NSObjectProtocol] = []

private func updateViewerLanguage() {
    let german = viewerUsesGerman()
    guard german != lastGerman else { return }
    lastGerman = german
    settingsRevision &+= 1
    NotificationCenter.default.post(name: .viewerLanguageDidChange, object: nil)
}

private func observeViewerLanguage() {
    lastGerman = viewerUsesGerman()
    guard languageObservers.isEmpty else { return }
    for name in [NSLocale.currentLocaleDidChangeNotification, UserDefaults.didChangeNotification,
                 NSApplication.didBecomeActiveNotification] {
        languageObservers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { _ in
            updateViewerLanguage()
        })
    }
}

enum MacPictureProfile: String, CaseIterable {
    case desktop, latency, balanced, best, games
    static let key = "gpui.pictureProfile"

    var title: String {
        switch self {
        case .desktop: return "Desktop & Code · 4:4:4"
        case .latency: return viewerText("Low latency · 4:2:0", "Geringe Latenz · 4:2:0")
        case .balanced: return viewerText("Balanced", "Ausgewogen")
        case .best: return viewerText("Best image quality · up to 300 Mbit/s", "Beste Bildqualität · bis 300 Mbit/s")
        case .games: return viewerText("Games · up to 120 Hz", "Spiele · bis 120 Hz")
        }
    }

    var policy: PictureProfile {
        switch self {
        case .desktop: return .sharpText
        case .latency, .balanced: return .balanced
        case .best: return .best
        case .games: return .games
        }
    }

    func decoders(_ available: [String]) -> [String] {
        if self == .latency { return ["hevc", "av1"].filter(available.contains) }
        return policy.order(available)
    }

    static func saved(_ value: Any?) -> Self? {
        guard let raw = value as? String else { return nil }
        switch raw {
        case "auto": return .balanced
        case "sharp": return .desktop
        default: return Self(rawValue: raw)
        }
    }
}

private enum Preference {
    case flag(Bool)
    case choice(String, [String])
    case scrollSpeed

    var fallback: Any {
        switch self {
        case .flag(let value): return value
        case .choice(let value, _): return value
        case .scrollSpeed: return 0.5
        }
    }

    func parse(_ text: String) -> Any? {
        switch self {
        case .flag: return Bool(text)
        case .choice(_, let choices): return choices.contains(text) ? text : nil
        case .scrollSpeed: return Double(text).flatMap { (0...1).contains($0) ? $0 : nil }
        }
    }

    func text(for value: Any?) -> String {
        switch self {
        case .flag(let fallback): return String(value as? Bool ?? fallback)
        case .choice(let fallback, let choices):
            guard let s = value as? String, choices.contains(s) else { return fallback }
            return s
        case .scrollSpeed: return String(min(1, max(0, value as? Double ?? 0.5)))
        }
    }
}

private let preferences: [String: Preference] = [
    viewerLanguageKey: .choice("system", ["system", "en"]),
    "gpui.startFullscreen": .flag(false),
    "windowControls": .choice("slideIn", ["slideIn", "titleBar"]),
    "showFiguresAtStart": .flag(false),
    "gpui.previewOnDisconnect": .flag(false),
    "gpui.prefer420": .flag(false),
    MacPictureProfile.key: .choice("desktop", MacPictureProfile.allCases.map(\.rawValue)),
    ViewerPrefs.fullRefreshKey: .flag(true),
    ViewerPrefs.hdrKey: .flag(true),
    InputSettings.commandKey: .choice("super", ["super", "ctrl"]),
    InputSettings.controlKey: .choice("ctrl", ["super", "ctrl"]),
    InputSettings.rightCommandKey: .flag(false),
    SystemKeys.settingKey: .flag(false),
    InputSettings.localPointerKey: .flag(true),
    InputSettings.capturedKey: .flag(InputSettings.captureByDefault),
    InputSettings.naturalScrollKey: .flag(true),
    InputSettings.scrollSpeedKey: .scrollSpeed,
    InputSettings.pinchZoomsKey: .flag(true),
    ViewerPrefs.soundDefaultKey: .flag(false),
    ViewerPrefs.clipboardDefaultKey: .flag(false),
    ViewerPrefs.rememberMediaKey: .flag(false),
    ViewerPrefs.requireAuthKey: .flag(false),
    // The launcher's look, as the Windows and Linux viewers keep it.
    "look.theme": .choice("system", ["system", "light", "dark"]),
    "look.backdrop": .choice("frosted", ["frosted", "subtle", "solid"]),
    "look.accent": .choice("blue", ["blue", "mauve", "lavender"]),
]

func gpuiSlideInControls() -> Bool {
    UserDefaults.standard.string(forKey: "windowControls") != "titleBar"
}

private var isolatedFile: URL?
private var isolatedValues: [String: Any]?
private var startupError: String?
private var settingsRevision: UInt64 = 0

@_cdecl("rm_settings_revision")
public func readSettingsRevision() -> UInt64 { settingsRevision }

private func savePreference(_ key: String, _ value: Any) throws {
    if let file = isolatedFile {
        var values = try readIsolated(file)
        values[key] = value
        let data = try PropertyListSerialization.data(fromPropertyList: values, format: .binary, options: 0)
        try data.write(to: file, options: .atomic)
        applyIsolated(values)
        startupError = nil
    } else {
        UserDefaults.standard.set(value, forKey: key)
    }
    settingsRevision &+= 1
    if key == viewerLanguageKey { updateViewerLanguage() }
}

private func profileValue(_ key: String) -> Any? {
    if let isolatedValues { return isolatedValues[key] }
    return UserDefaults.standard.object(forKey: key)
}

func globalPictureProfile() -> MacPictureProfile {
    if let profile = MacPictureProfile.saved(profileValue(MacPictureProfile.key)) { return profile }
    if let legacy = profileValue("gpui.prefer420") as? Bool { return legacy ? .latency : .desktop }
    return MacPictureProfile.saved(profileValue(ViewerPrefs.qualityKey)) ?? .desktop
}

func computerProfile(_ host: SavedComputer) -> MacPictureProfile? {
    let target = ViewerSession.key(for: host.address)
    let raw = profileValue("gpui.profile." + target) ?? profileValue("picture.profile." + target)
    return MacPictureProfile.saved(raw)
}

// --state projects this file into an in-memory defaults domain above the app's normal
// preferences. Thus the original ViewerPrefs and InputSettings readers see test changes too.
private func applyIsolated(_ values: [String: Any]) {
    isolatedValues = values
    let defaults = UserDefaults.standard
    var overlay = defaults.volatileDomain(forName: UserDefaults.argumentDomain)
    for (key, spec) in preferences {
        overlay[key] = spec.parse(spec.text(for: values[key])) ?? spec.fallback
    }
    for (key, value) in values where preferences[key] == nil {
        overlay[key] = value
    }
    defaults.setVolatileDomain(overlay, forName: UserDefaults.argumentDomain)
}

private func readIsolated(_ file: URL) throws -> [String: Any] {
    guard FileManager.default.fileExists(atPath: file.path) else { return [:] }
    let data = try Data(contentsOf: file)
    guard let settings = try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any] else {
        throw BitstreamError(viewerText("Invalid settings file format.", "Das Einstellungsformat ist ungültig."))
    }
    return settings
}

@_cdecl("rm_settings_init")
public func settingsInit() {
    defer { observeViewerLanguage() }
    guard let path = ViewerSession.stateOverride else { return }
    let directory = URL(fileURLWithPath: path, isDirectory: true)
    Sharing.isolatedDirectory = directory
    let file = directory.appendingPathComponent("viewer-settings.plist")
    isolatedFile = file
    do { applyIsolated(try readIsolated(file)) }
    catch {
        applyIsolated([:])
        startupError = viewerText("Could not read settings. ", "Einstellungen konnten nicht gelesen werden. ") + error.localizedDescription
    }
}

private struct HostSettings: Encodable {
    let id: UUID
    let name: String
    let address: String
    let authentication: String
    let attachOnly: Bool
    let wake: Bool
    let canWake: Bool
    let placement: String
    let screen: String
    let side: Int
    let size: Int
    let bitrate: Int
    let quality: String
    let sound: Bool
    let clipboard: Bool

    init(_ host: SavedComputer) {
        id = host.id
        name = host.name
        address = host.address
        authentication = host.auth
        attachOnly = host.wayIn == "attach"
        wake = host.wake
        canWake = !host.macs.isEmpty
        placement = host.placement
        screen = host.screen
        let target = ViewerSession.key(for: host.address)
        side = Int(ViewerSession.SecondSide.saved(for: target).rawValue)
        size = ViewerSession.PictureSize.saved(for: target).rawValue
        bitrate = ViewerSession.BitrateCap.saved(for: target)
        quality = computerProfile(host)?.rawValue ?? "default"
        sound = UserDefaults.standard.object(forKey: "sound." + target) as? Bool ?? ViewerPrefs.soundDefault
        clipboard = UserDefaults.standard.object(forKey: "clipboard." + target) as? Bool ?? ViewerPrefs.clipboardDefault
    }
}

private struct SettingsSnapshot: Encodable {
    let values: [String: String]
    let computers: [HostSettings]
    let error: String?
    let folder: String
    let screens: [String]
}

@_cdecl("rm_settings_read")
public func settingsRead() -> UnsafeMutablePointer<CChar>? {
    var values: [String: String] = [:]
    for (key, spec) in preferences {
        values[key] = spec.text(for: UserDefaults.standard.object(forKey: key))
    }
    values[MacPictureProfile.key] = globalPictureProfile().rawValue
    values["gpui.prefer420"] = String(globalPictureProfile() == .latency)
    let library = ComputerStore()
    let snapshot = SettingsSnapshot(values: values, computers: library.computers.map(HostSettings.init),
                                    error: startupError ?? library.storageError, folder: Sharing.received.path, screens: NSScreen.screens.map(\.localizedName))
    guard let data = try? JSONEncoder().encode(snapshot) else { return nil }
    return strdup(String(decoding: data, as: UTF8.self))
}

// Returns an owned error string on failure.
@_cdecl("rm_settings_write")
public func settingsWrite(_ rawKey: UnsafePointer<CChar>, _ rawValue: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let key = String(cString: rawKey)
    guard let value = preferences[key]?.parse(String(cString: rawValue)) else {
        return strdup(viewerText("Invalid setting value.", "Der Einstellungswert ist ungültig."))
    }
    if key == SystemKeys.settingKey, value as? Bool == true, !SystemKeys.askForAccess() {
        return strdup(viewerText("Allow Remoteman Viewer in System Settings → Privacy & Security → Accessibility, then turn this switch on again.", "Remoteman Viewer unter Systemeinstellungen → Datenschutz & Sicherheit → Bedienungshilfen erlauben und den Schalter erneut aktivieren."))
    }
    do {
        if key == "gpui.prefer420" {
            try savePreference(MacPictureProfile.key, value as? Bool == true ? "latency" : "desktop")
        } else { try savePreference(key, value) }
    }
    catch { return strdup(viewerText("Could not save settings. ", "Einstellungen konnten nicht gespeichert werden. ") + error.localizedDescription) }
    return nil
}

@_cdecl("rm_settings_computer_write")
public func settingsComputerWrite(_ rawID: UnsafePointer<CChar>, _ rawKey: UnsafePointer<CChar>,
                                  _ rawValue: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let library = ComputerStore()
    if let error = library.storageError { return strdup(error) }
    guard let id = UUID(uuidString: String(cString: rawID)), let host = library[id] else {
        return strdup(viewerText("This computer is no longer in the list.", "Dieser Computer ist nicht mehr in der Liste."))
    }
    let value = String(cString: rawValue)
    let key = String(cString: rawKey)
    let target = ViewerSession.key(for: host.address)
    do {
        switch key {
        case "size":
            guard let n = Int(value), ViewerSession.PictureSize.choices.contains(where: { $0.rawValue == n }) else { throw BitstreamError(viewerText("Invalid picture size.", "Ungültige Bildgröße.")) }
            try savePreference("pictureSize." + target, n)
        case "side":
            guard let n = UInt8(value), ViewerSession.SecondSide(rawValue: n) != nil else { throw BitstreamError(viewerText("Invalid arrangement.", "Ungültige Anordnung.")) }
            try savePreference("secondSide." + target, Int(n))
        case "bitrate":
            guard let n = Int(value), ViewerSession.BitrateCap.choices.contains(n) else { throw BitstreamError(viewerText("Invalid bitrate.", "Ungültige Bitrate.")) }
            try savePreference("bitrateCap." + target, n)
        case "quality" where value == "default" || MacPictureProfile(rawValue: value) != nil:
            try savePreference("gpui.profile." + target, value)
        case "sound", "clipboard":
            guard let on = Bool(value) else { throw BitstreamError(viewerText("Invalid value.", "Ungültiger Wert.")) }
            try savePreference(key + "." + target, on)
        case "screen" where value.isEmpty || NSScreen.screens.contains(where: { $0.localizedName == value }):
            library.update(id) { $0.screen = value }
        case "placement" where ViewerSession.Placement(rawValue: value) != nil:
            library.update(id) { $0.placement = value }
        case "auth" where ["", "always", "never"].contains(value):
            library.update(id) { $0.auth = value }
        case "attach" where Bool(value) != nil:
            library.update(id) { $0.wayIn = value == "true" ? "attach" : "" }
        case "wake" where !host.macs.isEmpty && Bool(value) != nil:
            library.update(id) { $0.wake = value == "true" }
        default: return strdup(viewerText("This setting is unavailable for this computer.", "Diese Einstellung ist für den Computer nicht verfügbar."))
        }
    } catch { return strdup(error.localizedDescription) }
    settingsRevision &+= 1
    if let error = library.storageError { return strdup(error) }
    return nil
}
