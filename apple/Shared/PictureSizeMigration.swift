import Foundation

/// Once: a computer whose picture size was saved as 0 before the Mac followed its window by
/// default (from 2026-11-28; chosen or not) follows the window now (-1), as a new one does.
/// Its old meaning on the Mac, the window's size when connecting, never changes with a resize,
/// which reads as resizing not working. The window's size when connecting chosen from now on
/// stays chosen. Takes the defaults to work on, so that it can be tried on a scratch domain.
func followWindowOnce(_ d: UserDefaults) {
    let done = "pictureSizeFollowsWindow"
    guard !d.bool(forKey: done) else { return }
    for (k, v) in d.dictionaryRepresentation() where k.hasPrefix("pictureSize.") && (v as? Int) == 0 {
        d.set(-1, forKey: k)
    }
    d.set(true, forKey: done)
}
