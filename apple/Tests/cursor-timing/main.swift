// swiftc apple/Shared/{Bitstream,VideoDecoder,Renderer}.swift apple/Tests/cursor-timing/main.swift -o /tmp/cursor-timing && /tmp/cursor-timing
import Foundation

typealias Timing = VideoRenderer.CursorTiming
var timing = Timing()
let first: UInt64 = 1_000_000_000
let second = first + 5_000_000
let third = second + 5_000_000

func update(_ ns: UInt64?, moved: Bool = true, previous: UInt64? = nil) -> UInt64? {
    timing.update(inputNs: ns, moved: moved, previous: previous, now: third)
}

func present(_ time: Double, input: UInt64? = nil, motion: UInt64? = nil, received: UInt64? = nil) {
    timing.presented(at: time, generation: timing.generation, inputNs: input,
                     motionNs: motion ?? input, receivedNs: received)
}

precondition(update(0) == nil && update(third + 1) == nil)
let encoded = update(first)
precondition(encoded == first && update(first, moved: false, previous: encoded) == first)
precondition(update(second) == second)
precondition(update(first, previous: second) == nil)
// The first drawable was already encoded when the second motion arrived.
for bad in [0.0, -1, .nan, .infinity, 0.999] {
    present(bad, input: encoded, received: first)
}
present(1.007, input: encoded) // cursor only
present(1.012, input: encoded, received: first) // repeated overlay, fresh video
present(1.011, input: second, received: first) // late callback
present(1.015, input: second)
present(1.020, input: encoded)
precondition(update(nil, previous: second) == nil)
precondition(update(second) == nil) // hiding invalidated the overlay
precondition(update(third, moved: false) == nil) // clipped at an edge
precondition(update(third) == nil)
present(1.110, motion: third, received: 1_100_000_000)
present(1.111, motion: third, received: 1_100_000_000)
present(1.300, input: third) // stale
let old = timing.generation
timing.newStream(now: 1_400_000_000)
precondition(timing.motionNs == nil && update(third) == nil)
timing.presented(at: 1.500, generation: old, inputNs: nil, motionNs: nil, receivedNs: first)
present(1.510, received: 1_520_000_000)
let samples = timing.finish()
precondition(samples.stale == 1)
precondition(samples.cursor.summary == "n=2 p50=6.00 p95=7.00 p99=7.00")
precondition(samples.moving.summary == "n=3 p50=11.00 p95=12.00 p99=12.00")
precondition(samples.idle.summary == "n=1 p50=11.00 p95=11.00 p99=11.00")
precondition(timing.finish().cursor.count == 0)

var series = Timing.Series()
for i in 1...100 { series.add(Double(i)) }
precondition(series.summary == "n=100 p50=50.00 p95=95.00 p99=99.00")
for _ in 0..<Timing.Series.capacity { series.add(8) }
precondition(series.summary == "n=\(Timing.Series.capacity) p50=8.00 p95=8.00 p99=8.00")
print("PASS: cursor redraw, stale and repeated input, stream reset, video activity and bounded percentiles")

var batches = Timing()
for _ in 1...2 {
    batches.presented(at: 1.020, generation: batches.generation, inputNs: second,
                      motionNs: second, receivedNs: nil, firstNs: first)
}
let result = batches.finish()
precondition(result.displayed == 1 && result.first.summary == "n=1 p50=20.00 p95=20.00 p99=20.00")
precondition(result.cursor.summary == "n=1 p50=15.00 p95=15.00 p99=15.00")
print("PASS: first and last callback of the same visible batch")

func sweep(_ order: [Int]) -> Timing.Samples {
    var timing = Timing()
    for i in order {
        let input: UInt64? = i == 0 ? nil : (i == 1 ? first : second)
        timing.presented(at: [0.999, 1.004, 1.009, 1.018][i], generation: timing.generation,
                         inputNs: input, motionNs: input, receivedNs: input, firstNs: input,
                         hotspot: SIMD2<Float>(i == 1 ? 0.6 : 0.5, 0.5), epoch: 1, width: 100, height: 100)
    }
    return timing.finish()
}
let ordered = sweep([0, 1, 2, 3])
let reversed = sweep([3, 2, 1, 0])
precondition(ordered.displayed == 2 && reversed.displayed == 2)
precondition(ordered.cursor.summary == reversed.cursor.summary && ordered.moving.summary == reversed.moving.summary)
precondition(sweep([0, 2, 3]).displayed == 0)
precondition(sweep([3, 0, 2]).displayed == 0)
print("PASS: presentation order and a coalesced return to the same visible hotspot")

// Run past the reorder window. The first frame after each capture or
// size change establishes a baseline even if it carries an input stamp.
var longRun = Timing()
for i in 0..<96 {
    let ns = UInt64(1_000_000_000 + i * 1_000_000)
    longRun.presented(at: Double(ns + 2_000_000) / 1e9, generation: longRun.generation,
                      inputNs: ns, motionNs: ns, receivedNs: ns, firstNs: ns,
                      hotspot: SIMD2(Float(i) / 96, 0.5), epoch: i < 65 ? 0 : 1,
                      width: i < 34 ? 128 : 256, height: 64)
}
let complete = longRun.finish()
precondition(complete.displayed == 93 && complete.moving.count == 96)
precondition(complete.cursor.summary == "n=93 p50=2.00 p95=2.00 p99=2.00")
print("PASS: bounded presentation reordering, capture and resize baselines")

func ns(_ ms: Int) -> UInt64 { first + UInt64(ms) * 1_000_000 }

func picture(_ t: inout Timing, _ ms: Int, _ pixel: Int?, id: UInt64? = nil,
             input: Int? = nil, epoch: UInt64 = 1, width: Int = 128, video: Bool = true) {
    let p = pixel.map { SIMD2(Float($0) / Float(width), 0.5) }
    t.presented(at: Double(ns(ms)) / 1e9, generation: t.generation, inputNs: input.map(ns),
                motionNs: input.map(ns), receivedNs: video ? ns(ms - 1) : nil, hotspot: p,
                epoch: epoch, width: width, height: 64, motionID: id)
}

// Identical output timestamps. Change only the offered raw history. The
// unchanged frame and the callback that arrives last must not split the gap.
func sequence(_ raw: [Int], late: Bool) -> Timing.Samples {
    var t = Timing()
    for ms in raw { t.probes.input.offer(ns(ms)) }
    picture(&t, 1, 0)
    picture(&t, 4, 1, id: 1, input: 3)
    if !late { picture(&t, 12, 1, id: 1, video: false) }
    picture(&t, 44, 2, id: 2, input: 43)
    picture(&t, 64, 3, id: 3, input: 63)
    if late { picture(&t, 12, 1, id: 1, video: false) }
    picture(&t, 44, 2, id: 2, input: 43)
    t.probes.drawable.offer(.init(start: ns(12), end: ns(41), failed: false), generation: 0)
    t.probes.drawable.offer(.init(start: ns(60), end: ns(61), failed: true), generation: 0)
    return t.finish()
}

let continuous = Array(stride(from: 3, through: 63, by: 4))
let jam = sequence(continuous, late: true)
let busy = Timing.Cadence(jam)
let inOrder = Timing.Cadence(sequence(continuous, late: false))
precondition(busy.frame.count == 4 && busy.frame.maximum == 32 && busy.frame.peakNs == ns(44))
precondition(busy.video.count == 3 && busy.video.maximum == 40)
precondition(busy.active.count == 2 && busy.active.maximum == 40 && busy.pause.count == 0)
precondition(busy.stalls.count == 1 && busy.stalls[0].start == ns(4) && busy.stalls[0].end == ns(64))
precondition(busy.stalls[0].steps == 2 && busy.stalls[0].batches == 15)
precondition(busy.stalls[0].frameNs == 32_000_000 && busy.stalls[0].waitNs == 29_000_000)
precondition(busy.duration.maximum == 60 && busy.duration.peakNs == ns(64))
precondition(busy.active.summary == inOrder.active.summary && busy.frame.summary == inOrder.frame.summary)
precondition(busy.drawable.count == 2 && busy.failed == 1 && busy.drawable.maximum == 29)
precondition(busy.drawable.summary.contains("p95=29.00 p99=29.00 max=29.00 peak_s=1.041000"))
precondition(Timing.Cadence(jam, offered: continuous.count + 1).unknown == 2)
jam.report()
print("PASS: continuous raw through two stalls, late presentation, video versus redraw, timed drawable failure")

for raw in [[3, 42, 43, 63], [3, 5, 6, 43, 63], [3, 5, 8, 39, 43, 63], [3, 65, 66]] {
    let rest = Timing.Cadence(sequence(raw, late: true))
    precondition(rest.pause.count == 2 && rest.pause.maximum == 40 && rest.active.count == 0)
    precondition(rest.stalls.isEmpty)
}
let sparse = Timing.Cadence(sequence([3, 43, 54], late: false))
precondition(sparse.sparse.count == 1 && sparse.pause.count == 1 && sparse.stalls.isEmpty)
let broken = Timing.Cadence(sequence([3, 7, 18, 30, 55, 60], late: false))
precondition(broken.active.count == 2 && broken.stalls.count == 2)
precondition(broken.stalls[0].waitNs == 29_000_000 && broken.stalls[1].waitNs == 1_000_000)
print("PASS: hand pause at either edge or inside the gap, future input and isolated batch")

// A 7 ms gap is shorter than the stall threshold. Pair it with its own
// input, video and wait, even if a longer wait ended during an earlier pause.
var short = Timing()
for ms in [920, 980, 984, 986, 989, 991, 996, 1002, 1005] { short.probes.input.offer(ns(ms)) }
picture(&short, 900, 0)
picture(&short, 921, 1)
picture(&short, 981, 2)
picture(&short, 985, 3)
picture(&short, 988, 3, video: false)
picture(&short, 992, 4)
picture(&short, 1000, 5)
picture(&short, 1009, 6)
short.probes.drawable.offer(.init(start: ns(924), end: ns(980), failed: false))
short.probes.drawable.offer(.init(start: ns(984), end: ns(985), failed: false))
short.probes.drawable.offer(.init(start: ns(986), end: ns(991), failed: true))
short.probes.drawable.offer(.init(start: ns(993), end: ns(999), failed: false))
let brief = Timing.Cadence(short.finish())
precondition(brief.stalls.isEmpty && brief.pause.count == 1 && brief.seconds.count == 2)
let early = brief.seconds[0], late = brief.seconds[1]
precondition(early.second == 1 && early.steps == 2 && early.over240 == 1 && early.over120 == 0)
precondition(early.gapNs == 7_000_000 && early.peakNs == ns(992) && early.batches == 3)
precondition(early.oldestNs == 6_000_000 && early.frameNs == 4_000_000 && early.waitNs == 5_000_000)
precondition(late.second == 2 && late.steps == 2 && late.over240 == 2 && late.over120 == 1)
precondition(late.peakNs == ns(1009) && late.gapNs == 9_000_000 && late.waitNs == nil)
precondition(Timing.Cadence(jam, offered: 0).seconds.isEmpty)
print("PASS: per-second active peaks, sub-16 ms gaps, oldest raw batch and waits confined to the peak interval")

var settle = Timing()
for ms in [3, 7, 101] { settle.probes.input.offer(ns(ms)) }
picture(&settle, 1, 0, id: 1)
picture(&settle, 4, 1, id: 2, input: 3)
picture(&settle, 8, 2, id: 3, input: 7)
picture(&settle, 52, 8, id: 3) // same ID even though the prediction stamp is gone
picture(&settle, 12, 4, id: 3)
picture(&settle, 53, 8, id: 3)
picture(&settle, 54, nil)
picture(&settle, 55, 18, id: 3)
picture(&settle, 56, 20, id: 3, width: 256)
picture(&settle, 57, 22, id: 3, epoch: 2)
picture(&settle, 58, 24, epoch: 2)
picture(&settle, 59, 26, epoch: 2)
let corrected = settle.finish()
let drift = Timing.Cadence(corrected)
precondition(drift.correction.count == 2 && drift.correction.maximum == 4)
precondition(drift.tail.count == 1 && drift.tail.maximum == 4 && drift.tailAge.maximum == 45)
precondition(drift.tailAge.peakNs == ns(52) && drift.active.count == 1 && drift.sparse.count == 2)
precondition(drift.pause.count == 1 && drift.stalls.isEmpty)
corrected.report()
print("PASS: same-ID corrections during motion and at rest, missing IDs, visibility, size and capture resets")

var boundaries = Timing()
boundaries.probes.input.offer(ns(2))
picture(&boundaries, 3, 0, id: 1, input: 2)
picture(&boundaries, 34, 1, id: 1)
boundaries.newStream(now: ns(40))
picture(&boundaries, 39, 2, id: 1)
picture(&boundaries, 50, 3, id: 1)
picture(&boundaries, 70, 4, id: 1)
let beforeReset = Timing.Cadence(boundaries.finish())
precondition(beforeReset.correction.count == 2 && beforeReset.tail.count == 1)
precondition(beforeReset.frame.count == 2 && beforeReset.pause.count == 0)
boundaries.probes.drawable.offer(.init(start: ns(45), end: ns(80), failed: false), generation: 1)
let afterReset = boundaries.finish()
precondition(afterReset.raw.total == 0 && afterReset.waits.total == 0 && afterReset.frames.total == 0)

var wrapped = jam
wrapped.raw = VideoRenderer.CursorRing(6)
for ms in continuous { wrapped.raw.add(ns(ms)) }
let partial = Timing.Cadence(wrapped)
precondition(partial.unknown == 1 && partial.active.count == 1 && partial.pause.count == 0)
precondition(wrapped.raw.ordered == continuous.suffix(6).map(ns))
print("PASS: stream and report boundaries, late drawable, truncated history is not a hand pause")

var metric = Timing.Metric()
metric.add(500, at: ns(1))
for i in 1...Timing.Series.capacity { metric.add(Double(i % 100), at: ns(i + 1)) }
precondition(metric.count == Timing.Series.capacity && metric.maximum == 99)
precondition(metric.summary.contains("p95=94.00 p99=98.00 max=99.00 peak_s=1.100000"))
var beyond = Timing()
for i in 1...40 { picture(&beyond, i * 2, i, id: UInt64(i)) }
picture(&beyond, 3, 0, id: 1) // older than the committed presentation window
picture(&beyond, 80, 5, id: 40) // same presentation time
let finalCadence = Timing.Cadence(beyond.finish())
precondition(finalCadence.frame.count == 39 && finalCadence.frame.maximum == 2)
precondition(finalCadence.correction.count == 0)
print("PASS: maximum and percentiles roll over together, expired and duplicate presentations ignored")
