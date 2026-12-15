// Compile with the same shared Swift sources as cursor-adaptive.
import Foundation

private typealias Point = SIMD2<Double>
private func length(_ p: Point) -> Double { hypot(p.x, p.y) }
private func pixels(_ p: Point) -> Point { Point(p.x.rounded(), p.y.rounded()) }

private enum Host: String, CaseIterable {
    case identity, constant, curve

    func gain(_ counts: Double) -> Double {
        switch self {
        case .identity: return 1
        case .constant: return 1.5
        case .curve: return 0.6 + 1.4 * counts / (counts + 9)
        }
    }
}

// Each run starts cold and retains its learning and fractional pixels across clicks.
private let paths: [(travel: Point, stop: Int, correction: Point)] = [
    (Point(340, 125), 88, Point(-6, -2)),
    (Point(-175, 120), 60, Point(-3, 1)),
    (Point(220, -540), 120, Point(-2, 9)),
    (Point(-425, 210), 94, Point(-8, 4)),
    (Point(105, 290), 76, Point(-1, -4)),
    (Point(-180, -235), 105, Point(-6, -8))
]

private func input(_ index: Int) -> [Int: Point] {
    let (travel, stop, correction) = paths[index]
    let bend = Point(-travel.y, travel.x) * (index.isMultiple(of: 2) ? 0.06 : -0.08)
    let intervals = [1, 2, 1, 3, 2, 2, 1]
    var ms = 0, i = index, previous = Point.zero
    var events = [stop: correction]
    // Sample a curved, easing trajectory, then make a separate fine adjustment.
    while ms < stop - 7 {
        ms = min(stop - 7, ms + intervals[i % intervals.count])
        i += 1
        let t = Double(ms) / Double(stop - 7)
        let u = t * t * (3 - 2 * t)
        let point = pixels(travel * u + bend * (4 * u * (1 - u)))
        if point != previous { events[ms] = point - previous }
        previous = point
    }
    precondition(previous == travel && (3...10).contains(length(correction)))
    return events
}

private let metrics = ["idle_step_px", "opposing_step_px", "after_stop_path_px",
                       "settle_ms", "last30_p95_px", "last30_max_px"]

private func run(host: Host, delay: Int, gap: Bool, adaptive: Bool) -> [[Double]] {
    let side = 4096
    var cursor = CursorPrediction(adaptive: adaptive, qualityControl: adaptive)
    cursor.confirm(x: 0.5, y: 0.5, visible: true, motion: 0, width: side, height: side, now: 0)
    var exact = Point(repeating: Double(side / 2))
    var confirmed = exact, shown = exact
    var motion: UInt64 = 0
    var start = 0, sent = 0
    var rows: [[Double]] = []
    for (index, path) in paths.enumerated() {
        let events = input(index), stop = path.stop, click = stop + 150
        var feedback: [Int: (id: UInt64, point: Point)] = [:]
        var idle = 0.0, opposing = 0.0, drift = 0.0, settled = 0
        var errors: [Double] = []
        for ms in 1...click {
            let now = UInt64(start + ms) * 1_000_000
            func display() -> Point {
                guard let p = cursor.position(now: now) else { return confirmed }
                precondition((0..<1).contains(p.x) && (0..<1).contains(p.y))
                return Point(Double(p.x), Double(p.y)) * Double(side)
            }

            // Isolate confirmations and timeouts even when input shares this tick.
            if let report = feedback[ms] {
                confirmed = report.point
                let p = confirmed / Double(side)
                cursor.confirm(x: Float(p.x), y: Float(p.y), visible: true, motion: report.id,
                               width: side, height: side, now: now)
            }
            let before = display()
            let step = length(before - shown)
            idle = max(idle, step)
            if ms > stop { drift += step }
            shown = before

            if let delta = events[ms] {
                motion += 1
                sent += 1
                cursor.move(dx: Float(delta.x), dy: Float(delta.y), motion: motion, now: now)
                exact += delta * host.gain(length(delta)) // Keep the unrounded remainder.
                let target = pixels(exact)
                precondition(min(target.x, target.y) > 0 && max(target.x, target.y) < Double(side - 1))
                // Lose one report in fifty. Coalesce the blackout into a guaranteed final sample.
                var due = ms + delay
                if gap && due >= stop - 20 { due = stop + 80 }
                if ms == stop || sent % 50 != 17 { feedback[due] = (motion, target) }
                shown = display()
                let change = shown - before
                if change.x * delta.x + change.y * delta.y < 0 {
                    opposing = max(opposing, length(change))
                }
            }
            let error = length(shown - pixels(exact))
            if ms > stop - 30 && ms <= stop { errors.append(error) }
            if ms >= stop && error > 1 { settled = ms - stop + 1 }
        }
        // Button down/up consume IDs after the final position has been sampled.
        precondition(confirmed == pixels(exact) && shown == confirmed && errors.count == 30)
        motion += 2
        start += click
        errors.sort()
        let p95 = Int(ceil(Double(errors.count) * 0.95)) - 1
        rows.append([idle, opposing, drift, Double(settled), errors[p95], errors.last!])
    }
    return rows
}

print("host,delay_ms,gap_ms,sweep,mode," + metrics.joined(separator: ",") + ",regressions_vs_1to1")
for host in Host.allCases {
    for (delay, gap) in [(8, false), (16, false), (30, false), (16, true)] {
        let fixed = run(host: host, delay: delay, gap: gap, adaptive: false)
        let auto = run(host: host, delay: delay, gap: gap, adaptive: true)
        for i in paths.indices {
            // Neither delayed feedback nor switching predictors should turn
            // these inputs around. Keep the finer comparisons in the CSV.
            if ProcessInfo.processInfo.environment["RM_CHECK_STABLE"] == "1" {
                precondition(auto[i][1] == 0 && auto[i][0] <= fixed[i][0])
                precondition(auto[i][2] <= fixed[i][2] + 1)
                if host == .identity { precondition(auto[i].allSatisfy { $0 == 0 }) }
            }
            for (mode, row) in [("1:1", fixed[i]), ("auto", auto[i])] {
                let worse = metrics.indices.filter { row[$0] > fixed[i][$0] }.map { metrics[$0] }
                let values = row.map { String($0) }.joined(separator: ",")
                let flags = worse.isEmpty ? "none" : worse.joined(separator: "|")
                print("\(host.rawValue),\(delay),\(gap ? 100 : 0),\(i + 1),\(mode),\(values),\(flags)")
            }
        }
    }
}
