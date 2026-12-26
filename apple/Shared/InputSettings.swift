// How this device's keyboard, pointer and scrolling reach the computer. The choices are kept in
// the app's defaults under these names; the settings screens bind to the same names.
import Foundation

enum InputSettings {
    static let commandKey = "input.commandSends"  // "super" (as it is) or "ctrl"
    static let controlKey = "input.controlSends"  // "ctrl" (as it is) or "super"
    static let rightCommandKey = "input.rightCommandAltGr"  // right ⌘ is AltGr, where a PC keyboard has it
    /// Per computer ("keyboard.windows.host:port"): the keys as on a PC keyboard (see `map`).
    static func windowsKeyboardKey(_ target: String) -> String { "keyboard.windows.\(target)" }
    /// Some computer has the PC keyboard: the keys need catching in full screen.
    static var anyWindowsKeyboard: Bool {
        d.dictionaryRepresentation().contains { $0.key.hasPrefix("keyboard.windows.") && ($0.value as? Bool ?? false) }
    }
    static let naturalScrollKey = "input.naturalScroll"  // true: as on this device
    static let scrollSpeedKey = "input.scrollSpeed"  // 0…1, 0.5 is as it comes
    static let pinchZoomsKey = "input.pinchZooms"
    static let localPointerKey = "input.localPointer"  // the Mac draws the pointer itself
    static let capturedKey = "input.pointerCaptured"
    #if os(macOS)
    static let absoluteDesktopKey = "input.absoluteDesktop"
    static let desktopSensitivityKey = "input.desktopSensitivity"
    static let desktopSensitivities: [Double] = [0.5, 0.75, 1, 1.5, 2]
    #endif
    static let viewZoomKey = "input.viewZoom"  // a pinch magnifies this device's view
    static let touchModeKey = "input.touchMode"  // "direct" or "trackpad"
    static let tapToClickKey = "input.tapToClick"
    static let twoFingerRightKey = "input.twoFingerRight"
    static let pointerSpeedKey = "input.pointerSpeed"  // "slow", "medium", "fast"

    private static var d: UserDefaults { .standard }
    private static func flag(_ key: String, default value: Bool) -> Bool { d.object(forKey: key) as? Bool ?? value }

    static var commandSendsCtrl: Bool { d.string(forKey: commandKey) == "ctrl" }
    static var controlSendsSuper: Bool { d.string(forKey: controlKey) == "super" }
    static var rightCommandAltGr: Bool { flag(rightCommandKey, default: false) }
    /// Right ⌘ goes to this computer as AltGr (right Alt): only to a PC, never to a Mac.
    static func rightCommandIsAltGr(hostOS: String, pc: Bool = false) -> Bool { hostOS != "macos" && (pc || rightCommandAltGr) }
    static var naturalScroll: Bool { flag(naturalScrollKey, default: true) }
    static var pinchZooms: Bool { flag(pinchZoomsKey, default: true) }
    static var localPointer: Bool { flag(localPointerKey, default: true) }
    static var captured: Bool { flag(capturedKey, default: false) }
    #if os(macOS)
    static var absoluteDesktop: Bool { flag(absoluteDesktopKey, default: true) }
    static var desktopSensitivity: Double { desktopSensitivity(for: d.object(forKey: desktopSensitivityKey)) }

    // Keep the menu selection and the multiplier in sync even for hand-edited defaults.
    static func desktopSensitivity(for value: Any?) -> Double {
        guard let speed = value as? Double, speed.isFinite else { return 1 }
        let bounded = min(2, max(0.5, speed))
        return desktopSensitivities.min { abs($0 - bounded) < abs($1 - bounded) } ?? 1
    }
    #endif
    static var trackpadTouch: Bool { (d.string(forKey: touchModeKey) ?? "trackpad") == "trackpad" }
    static var viewZoom: Bool { flag(viewZoomKey, default: true) }
    static var tapToClick: Bool { flag(tapToClickKey, default: true) }
    static var twoFingerRight: Bool { flag(twoFingerRightKey, default: true) }
    /// 0.25× at the slow end, 4× at the fast end.
    static var scrollFactor: Float {
        let v = d.object(forKey: scrollSpeedKey) as? Double ?? 0.5
        return Float(pow(4, (min(max(v, 0), 1) - 0.5) * 2))
    }
    static var pointerFactor: CGFloat {
        switch d.string(forKey: pointerSpeedKey) {
        case "slow": return 0.7
        case "fast": return 2.0
        default: return 1.25
        }
    }

    /// The key that goes to the computer for a key pressed here. A Mac gets the keys unchanged;
    /// elsewhere Command and Control are sent as chosen (left stays left, right stays right),
    /// and right Command may be AltGr: @, €, { and \ on a German layout, as on a PC keyboard.
    /// With `pc` (a computer set to the PC keyboard) the bottom row is sent as a PC keyboard has
    /// it in the same places: ⌃ Ctrl, ⌥ Win, ⌘ Alt, right ⌘ AltGr, right ⌥ right Ctrl.
    static func map(_ usage: UInt16, hostOS: String, pc: Bool = false) -> UInt16 {
        guard hostOS != "macos" else { return usage }
        if pc {
            switch usage {
            case 0xE3: return 0xE2
            case 0xE7: return 0xE6
            case 0xE2: return 0xE3
            case 0xE6: return 0xE4
            default: return usage
            }
        }
        switch usage {
        case 0xE7 where rightCommandAltGr: return 0xE6
        case 0xE3 where commandSendsCtrl: return 0xE0
        case 0xE7 where commandSendsCtrl: return 0xE4
        case 0xE0 where controlSendsSuper: return 0xE3
        case 0xE4 where controlSendsSuper: return 0xE7
        default: return usage
        }
    }
}

/// What a session starts with, and what guards starting one.
enum ViewerPrefs {
    static let qualityKey = "picture.quality"  // a PictureProfile's raw value ("auto", "av1", "hevc", "sharp"; legacy "best", "games" migrate)
    static let fullRefreshKey = "picture.fullRefresh"  // the Mac: ask for the display's own rate, not 60
    static let soundDefaultKey = "sound.default"  // for a computer where it was never chosen
    static let clipboardDefaultKey = "clipboard.default"
    static let rememberMediaKey = "media.remember"  // microphone and camera come back on as they were left
    static let saveDataKey = "mobile.saveData"
    static let requireAuthKey = "security.requireAuth"
    static let askCameraKey = "camera.ask"
    /// What the picture may use on mobile data when data is being saved.
    static let mobileLimit = 5_000_000

    private static var d: UserDefaults { .standard }
    /// The video format for a computer that has none of its own.
    static var profile: PictureProfile { PictureProfile(rawValue: d.string(forKey: qualityKey) ?? "") ?? .auto }
    /// The profile chosen for one computer (as sessions know its address), if any.
    static func ownProfile(for host: String) -> PictureProfile? { d.string(forKey: "picture.profile." + host).flatMap(PictureProfile.init) }
    /// The profile a session with this computer uses.
    static func profile(for host: String) -> PictureProfile { ownProfile(for: host) ?? profile }
    /// nil: as for the other computers.
    static func saveProfile(_ p: PictureProfile?, for host: String) {
        if let p { d.set(p.rawValue, forKey: "picture.profile." + host) } else { d.removeObject(forKey: "picture.profile." + host) }
    }
    static var fullRefresh: Bool { d.object(forKey: fullRefreshKey) as? Bool ?? true }
    static var soundDefault: Bool { d.bool(forKey: soundDefaultKey) }
    static var clipboardDefault: Bool { d.bool(forKey: clipboardDefaultKey) }
    static var rememberMedia: Bool { d.bool(forKey: rememberMediaKey) }
    static var saveData: Bool { d.object(forKey: saveDataKey) as? Bool ?? true }
    static var requireAuth: Bool { d.bool(forKey: requireAuthKey) }
    /// Ask a computer for HDR when this screen can show it (on unless switched off).
    static let hdrKey = "picture.hdr"
    static var hdr: Bool { d.object(forKey: hdrKey) as? Bool ?? true }
    /// MetalFX spatial upscaling when the stream is smaller than the display (off by default).
    static let metalFXKey = "video.metalFX"
    static var metalFX: Bool { d.object(forKey: metalFXKey) as? Bool ?? false }
}
