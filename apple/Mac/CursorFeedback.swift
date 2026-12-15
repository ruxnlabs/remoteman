import Foundation

/// A button receipt scores an estimate. It never replaces the live position.
struct CursorClick {
    let id, motion: UInt64
    let x, y: Float

    init?(_ message: [String: Any]) {
        guard let id = message["click"] as? UInt64, let motion = message["motion"] as? UInt64,
              id > motion, let x = message["x"] as? NSNumber, let y = message["y"] as? NSNumber,
              (0..<1).contains(x.floatValue), (0..<1).contains(y.floatValue) else { return nil }
        self.id = id
        self.motion = motion
        self.x = x.floatValue
        self.y = y.floatValue
    }
}

/// One mailbox per primary stream. Never merge across a stream restart.
final class CursorInbox {
    typealias Position = (x: Float, y: Float, visible: Bool, motion: UInt64?)
    private let lock = NSLock()
    private var pending: (position: Position, reset: Bool)?

    /// Only the first outstanding report needs to schedule a main-queue drain.
    func offer(_ position: Position) -> Bool {
        lock.withLock {
            let schedule = pending == nil
            // A hide followed by a show must still discard speculative movement.
            pending = (position, pending?.reset == true || !position.visible || position.motion == nil)
            return schedule
        }
    }

    func take() -> (position: Position, reset: Bool)? {
        lock.withLock {
            defer { pending = nil }
            return pending
        }
    }
}
