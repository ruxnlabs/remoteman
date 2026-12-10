// A user's choice lasts for the session. Each actual activation gets its own grant,
// so a delayed permission reply or encoded frame cannot use a later activation.
import Foundation

final class ViewerMediaRoute {
    struct Grant: Equatable {
        let connection: Int
        fileprivate let id = UUID()
    }

    // Only the viewer's main thread chooses or refreshes a route.
    var wanted = false
    private let lock = NSLock()
    private var grant: Grant?

    @discardableResult
    func update(eligible: Bool, connection: Int) -> Bool {
        lock.withLock {
            if wanted && eligible {
                guard grant?.connection != connection else { return false }
                grant = Grant(connection: connection)
            } else {
                guard grant != nil else { return false }
                grant = nil
            }
            return true
        }
    }

    func current(for connection: Int) -> Grant? {
        lock.withLock { grant?.connection == connection ? grant : nil }
    }

    /// Both the permission request and its answer run on the main thread. The window
    /// can lose and regain focus while a system permission panel is open.
    func requestPermission(_ candidate: Grant, using ask: (@escaping (Bool) -> Void) -> Void,
                           completion: @escaping (Bool) -> Void) {
        guard current(for: candidate.connection) == candidate else { return }
        ask { [weak self] allowed in
            guard self?.current(for: candidate.connection) == candidate else { return }
            completion(allowed)
        }
    }

    // Revocation waits for a send already entering the core. Once update returns
    // even a frame encoded before revocation can no longer be sent.
    func whileGranted(_ candidate: Grant, _ work: () -> Void) {
        lock.withLock {
            if grant == candidate { work() }
        }
    }
}
