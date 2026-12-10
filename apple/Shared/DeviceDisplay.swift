#if os(macOS)
    import AppKit
#else
    import UIKit
#endif

/// What this device asks the host for: its panel's pixels, scale and the refresh rate its
/// display link really delivers.
enum DeviceDisplay {
    static func current(for size: CGSize, displayScale: CGFloat, measured: Int?) -> ViewerSession.Display {
        #if os(macOS)
            return current(for: size, on: NSScreen.main, displayScale: displayScale, measured: measured)
        #else
            // What iPadOS composes at: with "More Space" that is more than the panel has.
            return display(for: size, scale: UIScreen.main.nativeScale, nominal: UIScreen.main.maximumFramesPerSecond, measured: measured)
        #endif
    }

    #if os(macOS)
        static func current(for size: CGSize, on screen: NSScreen?, displayScale: CGFloat, measured: Int?) -> ViewerSession.Display {
            // A screen that varies its refresh shows a picture when it comes, up to its
            // fastest: that is asked for, and a display link's rate (which on such a screen
            // follows what is drawn) isn't taken for the screen's.
            let variable = (screen?.minimumRefreshInterval ?? 0) > 0 && (screen?.minimumRefreshInterval ?? 0) < (screen?.maximumRefreshInterval ?? 0)
            let nominal = variable ? Int((1 / (screen?.minimumRefreshInterval ?? 1 / 60)).rounded()) : (screen?.maximumFramesPerSecond ?? 60)
            return display(for: size, scale: displayScale, nominal: nominal, measured: variable ? nil : measured)
        }
    #endif

    private static func display(for size: CGSize, scale: CGFloat, nominal: Int, measured: Int?) -> ViewerSession.Display {
        let refresh = measured.map { $0 >= 24 && $0 <= nominal ? $0 : nominal } ?? nominal
        // Encoders want even sizes.
        let w = Int((size.width * scale).rounded()) & ~1
        let h = Int((size.height * scale).rounded()) & ~1
        return ViewerSession.Display(width: max(w, 320), height: max(h, 240), scale: Float(scale), refresh: refresh)
    }

    #if os(macOS)
        /// The panel's own pixels to a point on this screen. In a scaled mode macOS draws at
        /// twice the points and shrinks that onto the panel: a 3840×2160 monitor set to "looks
        /// like 3200×1800" has a 6400×3600 backing store, 2.8 times the pixels it can show.
        /// A picture asked for at the backing size costs the computer all of that to draw and
        /// encode, and is then shrunk here. So 1.2 for that monitor, not 2.
        /// Never more than the backing scale: in a low-resolution mode macOS draws no finer.
        static func panelScale(of screen: NSScreen?) -> CGFloat {
            guard let screen = screen ?? NSScreen.main else { return 2 }
            let backing = screen.backingScaleFactor
            guard let id = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? CGDirectDisplayID,
                screen.frame.width > 0
            else { return backing }
            let all = [kCGDisplayShowDuplicateLowResolutionModes: true] as CFDictionary
            let modes = (CGDisplayCopyAllDisplayModes(id, all) as? [CGDisplayMode]) ?? []
            // The mode the display calls its own; failing that the largest drawn one to one
            // (the largest of all would be a scaled mode's backing store).
            let native =
                modes.filter { $0.ioFlags & UInt32(kDisplayModeNativeFlag) != 0 }.map(\.pixelWidth).max()
                ?? modes.filter { $0.pixelWidth == $0.width }.map(\.pixelWidth).max()
            guard let native, native > 0 else { return backing }
            return min(backing, max(1, CGFloat(native) / screen.frame.width))
        }
    #endif

    static var name: String {
        #if os(macOS)
            Host.current().localizedName ?? "Mac"
        #else
            UIDevice.current.name
        #endif
    }
}
