// Helper to detect fully-transparent cursors sent by games that hide the pointer via an empty
// bitmap rather than ShowCursor(FALSE).
import Foundation

enum CursorAlpha {
    /// Returns true if at least one pixel in a tightly packed 32-bit RGBA buffer has non-zero alpha.
    static func hasVisiblePixel(_ rgba: UnsafePointer<UInt8>, count: Int) -> Bool {
        var i = 3
        while i < count {
            if rgba[i] != 0 { return true }
            i += 4
        }
        return false
    }
}
