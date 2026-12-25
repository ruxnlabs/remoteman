import Foundation

/// One per stream. Metal's completion and presentation callbacks can race each
/// other, a statistics read, and the start of the next session.
final class PresentationDiagnostics: @unchecked Sendable {
    struct Ticket: Sendable {
        fileprivate let stream: ObjectIdentifier
        fileprivate let generation: UInt64
        fileprivate let number: Int
    }

    struct Snapshot: Sendable {
        let maximumMs: Double?
        let rollingP50Ms: Double?
        let rollingP95Ms: Double?
        let rollingMaxMs: Double?
        let rollingCount: Int
        let over10Ms: Int
        let count: Int
        let gridRuns: Int?
        let refreshHz: Double?
    }

    private struct Frame {
        var gpuNs: Int64 = 0
        var shownNs: Int64 = 0
    }

    private struct RollingSample {
        let shownNs: Int64
        let delayNs: Int64
    }

    private struct Grid {
        var lastNs: Int64 = 0
        var gaps = 0
        var runs = 0

        mutating func add(_ time: Int64, periodNs: Double) {
            defer { lastNs = time }
            guard lastNs > 0 else { return }
            let gap = Double(time - lastNs)
            let periods = (gap / periodNs).rounded()
            if periods > 0 && abs(gap - periods * periodNs) <= 5_000 {
                gaps += 1
                if gaps == 30 { runs += 1 }
            } else {
                gaps = 0
            }
        }
    }

    // Keep only timestamps, never drawables or video buffers. A missing
    // callback expires when the corresponding ring slot is reused.
    private static let capacity = 64
    private static let rollingWindowNs: Int64 = 10_000_000_000
    private static let maxRollingSamples = 4096
    private let lock = NSLock()
    private var session: UInt64 = 0
    private var next = 0
    private var frames = Array(repeating: Frame(), count: capacity)
    private var maximumNs: Int64 = 0
    private var over10Ms = 0
    private var count = 0
    private var latestShownNs: Int64 = 0
    private var rollingSamples: [RollingSample] = []
    private var displayID: UInt32?
    private var periodNs: Double?
    private var firstOnDisplay = 0
    private var grid = Grid()
    private var recent = [Int64]()

    init() {
        recent.reserveCapacity(Self.capacity)
        rollingSamples.reserveCapacity(256)
    }

    func reset() {
        lock.withLock {
            session &+= 1
            next = 0
            maximumNs = 0
            over10Ms = 0
            count = 0
            latestShownNs = 0
            rollingSamples.removeAll(keepingCapacity: true)
            resetGrid()
        }
    }

    private func pruneRollingLocked() {
        let cutoff = latestShownNs - Self.rollingWindowNs
        if cutoff > 0 {
            rollingSamples.removeAll { $0.shownNs < cutoff }
        }
        if rollingSamples.count > Self.maxRollingSamples {
            rollingSamples.removeFirst(rollingSamples.count - Self.maxRollingSamples)
        }
    }

    func configureDisplay(id: UInt32?, minimumRefreshInterval: Double, maximumRefreshInterval: Double,
                          fallbackRefreshInterval: Double = 0) {
        let rawInterval: Double
        if minimumRefreshInterval > 0 && minimumRefreshInterval == maximumRefreshInterval {
            rawInterval = minimumRefreshInterval
        } else if fallbackRefreshInterval > 0 {
            rawInterval = fallbackRefreshInterval
        } else {
            rawInterval = 0
        }
        let interval = rawInterval * 1e9
        let period = (id ?? 0) != 0 && interval.isFinite && interval > 0 ? interval : nil
        lock.withLock {
            guard displayID != id || periodNs != period else { return }
            displayID = id
            periodNs = period
            resetGrid()
        }
    }

    private func resetGrid() {
        firstOnDisplay = next
        grid = Grid()
        recent.removeAll(keepingCapacity: true)
    }

    /// Reserve a slot at dequeue, before waiting for a drawable. A stream
    /// reset invalidates that wait as well as both in-flight callbacks.
    func beginFrame() -> Ticket {
        lock.withLock {
            let ticket = Ticket(stream: ObjectIdentifier(self), generation: session, number: next)
            frames[next % Self.capacity] = Frame()
            next += 1
            return ticket
        }
    }

    func gpuEnded(_ ticket: Ticket, at time: Double) {
        record(ticket, time: time, presented: false)
    }

    func presented(_ ticket: Ticket, at time: Double) {
        record(ticket, time: time, presented: true)
    }

    private func record(_ ticket: Ticket, time: Double, presented: Bool) {
        guard let ns = Int64(exactly: (time * 1e9).rounded()), ns > 0 else { return }
        lock.withLock {
            guard ticket.stream == ObjectIdentifier(self), ticket.generation == session,
                  ticket.number >= next - Self.capacity else { return }
            let slot = ticket.number % Self.capacity
            if presented {
                guard frames[slot].shownNs == 0 else { return }
                frames[slot].shownNs = ns
                if ticket.number >= firstOnDisplay, let periodNs {
                    // Track actual presentation order even if notifications
                    // arrive out of order. Only the recent tail can change.
                    if recent.count == Self.capacity {
                        grid.add(recent.removeFirst(), periodNs: periodNs)
                    }
                    var i = recent.count
                    while i > 0 && recent[i - 1] > ns { i -= 1 }
                    recent.insert(ns, at: i)
                }
            } else {
                guard frames[slot].gpuNs == 0 else { return }
                frames[slot].gpuNs = ns
            }
            let frame = frames[slot]
            guard frame.gpuNs > 0, frame.shownNs >= frame.gpuNs else { return }
            let delay = frame.shownNs - frame.gpuNs
            count += 1
            maximumNs = max(maximumNs, delay)
            if delay > 10_000_000 { over10Ms += 1 }
            if frame.shownNs > latestShownNs { latestShownNs = frame.shownNs }
            rollingSamples.append(RollingSample(shownNs: frame.shownNs, delayNs: delay))
            pruneRollingLocked()
        }
    }

    func snapshot() -> Snapshot {
        lock.withLock {
            var current = grid
            if let periodNs {
                for time in recent { current.add(time, periodNs: periodNs) }
            }
            pruneRollingLocked()
            let rollingP50Ms: Double?
            let rollingP95Ms: Double?
            let rollingMaxMs: Double?
            if rollingSamples.isEmpty {
                rollingP50Ms = nil
                rollingP95Ms = nil
                rollingMaxMs = nil
            } else {
                let sorted = rollingSamples.map(\.delayNs).sorted()
                rollingP50Ms = Double(sorted[sorted.count / 2]) / 1e6
                let p95Idx = max(0, min(sorted.count - 1, (sorted.count * 95 - 1) / 100))
                rollingP95Ms = Double(sorted[p95Idx]) / 1e6
                rollingMaxMs = Double(sorted[sorted.count - 1]) / 1e6
            }
            return Snapshot(maximumMs: count == 0 ? nil : Double(maximumNs) / 1e6,
                            rollingP50Ms: rollingP50Ms,
                            rollingP95Ms: rollingP95Ms,
                            rollingMaxMs: rollingMaxMs,
                            rollingCount: rollingSamples.count,
                            over10Ms: over10Ms, count: count,
                            gridRuns: periodNs == nil ? nil : current.runs,
                            refreshHz: periodNs.map { 1e9 / $0 })
        }
    }
}
