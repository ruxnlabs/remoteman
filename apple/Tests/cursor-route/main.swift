// swiftc -O apple/Shared/{CursorGain,CursorQuality,CursorPrediction}.swift apple/Tests/cursor-route/main.swift -o /tmp/cursor-route
// /tmp/cursor-route --w10 [pause-ms]  (default 40, 0 disables the pause)
import Foundation
import Dispatch

private func percentiles(_ ns: [UInt64], maximum: Bool = false) -> String {
    guard !ns.isEmpty else { return "n/a" }
    let sorted = ns.sorted()
    return (maximum ? [50, 95, 99, 100] : [50, 95, 99]).map { p in
        let value = sorted[(p * sorted.count - 1) / 100]
        return String(format: "%.3f", Double(value) / 1e6)
    }.joined(separator: "/")
}

private enum Load: String, CaseIterable { case free, main, present }

private struct Sample {
    let id: Int
    let point: SIMD2<Float>
    let callback: UInt64
}

private final class Trial: @unchecked Sendable {
    static let count = 160
    private let viaMain: Bool
    private let load: Load?
    private let pauseMs: Int
    // Written only by the selected load queue, drained before reading.
    private var stalls: [(start: UInt64, end: UInt64)] = []
    private let raw = DispatchSource.makeTimerSource(flags: .strict, queue:
        DispatchQueue(label: "cursor.raw", qos: .userInteractive))
    private let present = DispatchQueue(label: "cursor.present", qos: .userInteractive)
    private let done = DispatchSemaphore(value: 0)
    private var cursor = CursorPrediction(stable: true) // Raw queue only.

    // Both slots keep the latest point while a single consumer is queued.
    private let lock = NSLock()
    private var samples: [Sample] = []
    private var mainPending = false
    private var ready: Sample?
    private var forwarded = 0

    // Present queue only until the final pickup signals done.
    private var previous = 0
    private var pickups: [(id: Int, ns: UInt64)] = []

    init(viaMain: Bool, load: Load? = nil, pauseMs: Int = 0) {
        self.load = load
        self.pauseMs = pauseMs
        self.viaMain = viaMain
        samples.reserveCapacity(Self.count)
        pickups.reserveCapacity(Self.count)
        stalls.reserveCapacity(Self.count / 16)
        cursor.confirm(x: 0.25, y: 0.5, visible: true, motion: 0, width: 2048, height: 1024, now: 0)
    }

    private var loadQueue: DispatchQueue? {
        switch load {
        case .main: return .main
        case .present: return present
        default: return nil
        }
    }

    private func move() {
        let callback = DispatchTime.now().uptimeNanoseconds
        let id = samples.count + 1
        // Fixed model clock and four-step host delay, independent of timer jitter.
        let now = UInt64(id) * 1_000_000
        if id > 4 {
            let ack = id - 4
            cursor.confirm(x: Float(512 + 6 * ack) / 2048, y: 0.5, visible: true,
                           motion: UInt64(ack), width: 2048, height: 1024, now: now)
        }
        cursor.move(dx: 4, dy: 0, motion: UInt64(id), now: now, source: .raw, inputNs: callback)
        let p = cursor.position(now: now)!
        precondition(cursor.displayedInputNs == callback)
        let sample = Sample(id: id, point: SIMD2(p.x, p.y), callback: callback)
        if id == Self.count { raw.cancel() }
        // Pause the source only. Keep the W7 clock and feedback identical
        // across all runs, including the no-pause control.
        if pauseMs > 0 && id == Self.count / 2 {
            raw.schedule(deadline: .now() + .milliseconds(1 + pauseMs), repeating: .milliseconds(1))
        }
        // Enqueue ahead of this motion, always on the same IDs. No sleeps
        // on the input queue and no wall-clock load phase drift after a gap.
        if id % 16 == 3 {
            loadQueue?.async { [self] in
                let start = DispatchTime.now().uptimeNanoseconds
                Thread.sleep(forTimeInterval: 0.005)
                stalls.append((start, DispatchTime.now().uptimeNanoseconds))
            }
        }
        lock.withLock {
            samples.append(sample)
            if !viaMain {
                forward(sample)
                return
            }
            guard !mainPending else { return }
            mainPending = true
            DispatchQueue.main.async { [self] in
                lock.withLock {
                    mainPending = false
                    forward(samples.last!)
                }
            }
        }
    }

    // Caller holds lock. A later raw callback on route A must first cross main.
    private func forward(_ sample: Sample) {
        forwarded += 1
        let enqueue = ready == nil
        ready = sample
        if enqueue { present.async { [self] in pickup() } }
    }

    private func pickup() {
        lock.withLock {
            let sample = ready!
            let now = DispatchTime.now().uptimeNanoseconds
            ready = nil
            precondition(sample.id > previous && sample.point == samples[sample.id - 1].point)
            pickups.append((sample.id, now))
            previous = sample.id
        }
        if previous == Self.count { done.signal() }
    }

    func run(loaded: Bool = false) -> [SIMD2<Float>] {
        let start = DispatchTime.now() + .milliseconds(5)
        let timer = DispatchSource.makeTimerSource(flags: .strict, queue: .main)
        timer.setEventHandler { Thread.sleep(forTimeInterval: 0.005) }
        let firstPause: DispatchTime = loaded ? start + .microseconds(2500) : .distantFuture
        timer.schedule(deadline: firstPause, repeating: .milliseconds(16))
        timer.resume()
        raw.setEventHandler { [self] in move() }
        raw.schedule(deadline: start, repeating: .milliseconds(1))
        raw.resume()
        guard done.wait(timeout: .now() + .seconds(3)) == .success else {
            print("FAIL cursor-route timeout")
            exit(1)
        }
        timer.cancel()
        loadQueue?.sync {}
        var oldest: [UInt64] = [], newest: [UInt64] = []
        var prior = 0
        for pickup in pickups {
            oldest.append(pickup.ns - samples[prior].callback)
            newest.append(pickup.ns - samples[pickup.id - 1].callback)
            prior = pickup.id
        }
        if let load {
            precondition(!viaMain && samples.count == Self.count && forwarded == Self.count)
            precondition(stalls.count == (load == .free ? 0 : Self.count / 16))
            report(load, oldest: oldest, newest: newest)
            return samples.map(\.point)
        }
        let span = Double(samples.last!.callback - samples[0].callback) / 1e6
        print(loaded ? "main=5/16ms" : "main=free", viaMain ? "A" : "B",
              "sent=\(samples.count)", String(format: "span_ms=%.2f", span),
              "pickups=\(newest.count) coalesced=\(samples.count - newest.count)",
              "at_main=\(samples.count - forwarded) at_present=\(forwarded - newest.count)",
              "oldest_ms=\(percentiles(oldest)) newest_ms=\(percentiles(newest))")
        return samples.map(\.point)
    }

    private func report(_ load: Load, oldest: [UInt64], newest: [UInt64]) {
        let start = samples[0].callback
        let gaps = zip(samples, samples.dropFirst()).map { $1.callback - $0.callback }
        let pauseIndex = Self.count / 2 - 1
        var input = gaps
        let hand = pauseMs > 0 ? input.remove(at: pauseIndex) : 0
        let limit: UInt64 = 2_000_000
        var continuous: [UInt64] = []
        var interrupted = 0, paused = 0, maxBatch = 0
        var prior = 0
        for (i, pickup) in pickups.enumerated() {
            maxBatch = max(maxBatch, pickup.id - prior)
            defer { prior = pickup.id }
            guard i > 0 else { continue }
            // Examine every adjacent input pair from the previous pickup's
            // last ID to this one's. Do not infer a hand pause from latency.
            let span = (prior - 1)..<(pickup.id - 1)
            if pauseMs > 0 && span.contains(pauseIndex) {
                paused += 1
            } else if gaps[span].contains(where: { $0 > limit }) {
                interrupted += 1
            } else {
                continuous.append(pickup.ns - pickups[i - 1].ns)
            }
        }
        precondition(continuous.count + interrupted + paused == pickups.count - 1)
        func stats(_ ns: [UInt64]) -> String { percentiles(ns, maximum: true) }
        print("load=\(load.rawValue) sent=\(samples.count) pickups=\(pickups.count)",
              "coalesced=\(samples.count - pickups.count) max_batch=\(maxBatch)",
              "oldest_ms=\(stats(oldest)) newest_ms=\(stats(newest))",
              "stalls=\(stalls.count) stall_ms=\(stats(stalls.map { $0.end - $0.start }))")
        print("hand_gap_ns=\(hand) input_gap_ms=\(stats(input)) input_gt2ms=\(input.filter { $0 > limit }.count)",
              "pickup_gaps_paused=\(paused) interrupted=\(interrupted) continuous=\(continuous.count)",
              "continuous_ms=\(stats(continuous)) gt_240hz=\(continuous.filter { $0 > 1_000_000_000 / 240 }.count)")
        // Relative timestamps allow checking each summary offline.
        print("callback_ns", samples.map { String($0.callback - start) }.joined(separator: ","))
        print("lastID:pickup_ns", pickups.map { "\($0.id):\($0.ns - start)" }.joined(separator: ","))
        print("stall_start:end_ns", stalls.map { "\($0.start - start):\($0.end - start)" }.joined(separator: ","))
    }
}

private func runDirect(pauseMs: Int) {
    print("W10 direct only | W7 1 kHz target | 5 ms stall before IDs 3,19,... | extra pause after ID 80=\(pauseMs) ms | p50/p95/p99/max")
    var reference: [SIMD2<Float>]?
    let loads = Load.allCases
    for round in loads.indices {
        print("round=\(round + 1)")
        for i in loads.indices {
            let load = loads[(i + round) % loads.count]
            let points = Trial(viaMain: false, load: load, pauseMs: pauseMs).run()
            if reference == nil { reference = points }
            precondition(points.count == Trial.count && points == reference!)
        }
    }
    print("PASS direct only, identical W7 points for every motion ID")
}

DispatchQueue.global(qos: .userInitiated).async {
    let args = CommandLine.arguments
    if args.count > 1 {
        guard args[1] == "--w10", args.count <= 3,
              let pause = Int(args.count == 3 ? args[2] : "40"), (0...1000).contains(pause) else {
            print("Usage: cursor-route [--w10 [pause-ms 0...1000]]")
            exit(2)
        }
        runDirect(pauseMs: pause)
        exit(0)
    }
    print("W7 1 kHz target | A raw-main-present | B raw-present | callback to queue pickup p50/p95/p99")
    var reference: [SIMD2<Float>]?
    for loaded in [false, true] {
        for viaMain in [true, false, false, true] {
            let points = Trial(viaMain: viaMain).run(loaded: loaded)
            if reference == nil { reference = points }
            precondition(points.count == Trial.count && points == reference!)
        }
    }
    print("PASS identical W7 points for every motion ID")
    exit(0)
}
dispatchMain()
