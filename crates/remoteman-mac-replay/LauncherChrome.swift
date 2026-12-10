import AppKit

// Extend the library and sidebar beneath the native traffic lights.
func configureLauncherChrome(_ window: NSWindow) {
    window.styleMask.insert(.fullSizeContentView)
    window.titleVisibility = .hidden
    window.titlebarAppearsTransparent = true
    window.titlebarSeparatorStyle = .none
}
