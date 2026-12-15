// swiftc apple/Shared/{Bitstream,VideoDecoder,Renderer}.swift apple/Tests/cursor-presentation/main.swift -o /tmp/cursor-presentation && /tmp/cursor-presentation
import Foundation

typealias Presentation = VideoRenderer.CursorPresentation
typealias Point = SIMD2<Float>
var trace = Presentation()

// Binary fractions keep both pixel distances and the strict >2 threshold exact.
func frame(_ time: Double, _ motion: UInt64? = 7, visible: Bool = true,
           x: Float = 0.5, y: Float = 0.5, width: Int = 128) {
    trace.presented(at: time, motion: motion, visible: visible, x: x, y: y,
                    hotX: 9, hotY: 3, width: width, height: 64)
}

func down(_ id: UInt64, _ time: Double, motion: UInt64? = 9,
          predicted: Point? = nil, shadow: Point? = nil) {
    trace.press(id: id, at: time, motion: motion, predicted: predicted, shadow: shadow,
                width: 128, height: 64)
}

func receipt(_ id: UInt64, motion: UInt64 = 9, x: Float = 0.5) {
    trace.receipt(id: id, motion: motion, x: x, y: 0.5)
}

// A newer drawing can already be on screen when the event is delivered.
frame(1.05)
frame(1.11, 9)
down(10, 1.10, predicted: Point(66, 32) / Point(128, 64), shadow: Point(0.5, 0.5))
down(10, 1.12)
down(11, 1.12)
receipt(11)
receipt(10)
receipt(10, x: 0)
frame(1.10, 9) // exactly simultaneous is not before the down
frame(1.09, 6, x: 67.0 / 128, y: 36.0 / 64)
frame(1.09, 6, x: 67.0 / 128, y: 36.0 / 64)
frame(1.08, visible: false)
let late = trace.finish()
precondition(late.downs == 2 && late.matched == 2)
precondition(late.rows[0].shown == 5 && late.rows[0].gap == 3)
precondition(late.rows[0].predicted == 2 && late.rows[0].shadow == 0)
precondition(late.rows[1].shown == 0 && late.rows[1].gap == 0)
precondition(late.summary.contains("motion_id_gap[known=2 unknown=0 behind=1 p95=3 max=3]"))
precondition(trace.finish().downs == 0)

// No prediction anchor after the 80 ms limit. A still-visible held
// position and its Windows query can nevertheless be compared.
frame(1.50, 9)
down(10, 1.59, motion: nil)
receipt(10)
let held = trace.finish()
precondition(held.downs == 1 && held.matched == 1)
precondition(held.rows[0].shown == 0 && held.rows[0].predicted == nil && held.rows[0].gap == 0)

// The most recent frame wins even when unusable. Never revive the earlier point.
frame(2)
down(10, 2.10, predicted: Point(0.5, 0.5))
receipt(10)
frame(2.09, nil, visible: false)
frame(2.11, width: 256)
down(11, 2.12)
frame(2.13, 10)
down(12, 2.14)
frame(2.15, x: .nan)
down(13, 2.16)
frame(2.17)
frame(2.17, visible: false)
down(14, 2.18)
frame(2.19)
down(15, 2.50)
for id: UInt64 in 11...15 { receipt(id) }
let skipped = trace.finish()
precondition(skipped.matched == 6 && skipped.rows.allSatisfy { $0.shown == nil })
precondition(skipped.rows[0].predicted == 0)
precondition(skipped.hidden == 1 && skipped.resized == 1 && skipped.ahead == 1)
precondition(skipped.invalidFrame == 1 && skipped.ambiguous == 1 && skipped.stale == 1)

// An unknown motion has no measured gap. Zero is a valid pre-movement ID.
frame(3, nil)
down(10, 3.01, motion: nil)
receipt(10, motion: 0)
frame(3.02, 0)
down(11, 3.03, motion: 0)
receipt(11, motion: 0)
down(12, 3.04)
receipt(12, motion: 8)
down(13, 3.05, motion: 13)
receipt(13, motion: 13)
down(14, 3.06)
receipt(14, x: 1)
down(15, 3.07)
trace.reset()
receipt(15)
frame(.nan)
frame(0)
down(10, 3.08)
receipt(10)
let streams = trace.finish()
precondition(streams.downs == 7 && streams.matched == 3 && streams.unanswered == 1)
precondition(streams.invalid == 1 && streams.mismatch == 2 && streams.noFrame == 1)
precondition(streams.rows[0].shown == 0 && streams.rows[0].gap == nil)
precondition(streams.rows[1].shown == 0 && streams.rows[1].gap == 0)
precondition(streams.rows[2].shown == nil)

// Neither model gets to improve its paired result by skipping hard cases.
down(10, 4, predicted: Point(0, 0.5))
down(11, 4.1, predicted: Point(.nan, 0), shadow: Point(0, 0))
down(12, 4.2, predicted: Point(0.5, 0.5), shadow: Point(0.5, 35.0 / 64))
for id: UInt64 in 10...12 { receipt(id) }
let comparison = trace.finish().summary
precondition(comparison.contains("predicted[n=2") && comparison.contains("shadow[n=2"))
precondition(comparison.contains("paired_predicted[n=1 p95=0.00 max=0.00 >2px=0.00%]"))
precondition(comparison.contains("paired_shadow[n=1 p95=3.00 max=3.00 >2px=100.00%]"))
precondition(Presentation.Samples.summary((1...20).map { Double($0) }) ==
             "n=20 p95=19.00 max=20.00 >2px=90.00%")

// A lost hide blocks fallback for delayed events. An already selected frame
// survives history wrap while waiting for its receipt.
frame(5.09, visible: false)
frame(5.08)
down(10, 5.1)
for i in 1...127 { frame(5.2 + Double(i) / 1000) }
down(11, 5.1)
receipt(10)
receipt(11)
let wrapped = trace.finish()
precondition(wrapped.hidden == 1 && wrapped.noFrame == 1)

for i in 0...Presentation.Samples.capacity {
    let id = UInt64(i + 10)
    down(id, 6 + Double(i), predicted: Point(i == 0 ? 0 : 0.5, 0.5))
    receipt(id)
}
let bounded = trace.finish()
precondition(bounded.matched == Presentation.Samples.capacity + 1)
precondition(bounded.rows.count == Presentation.Samples.capacity)
precondition(bounded.rows.allSatisfy { $0.predicted == 0 })
print("PASS: cursor presentation order, receipts, stream boundaries, paired host pixel errors and bounded history")

// Two different click histories can produce the same W9 summary. This is
// a constructed distance, not a reconstruction of anyone's coordinates.
func sixClicks(split: Bool) -> Presentation.Samples {
    var session = Presentation()
    let size = Point(1100, 720)
    let query = Point(0.5, 0.5)
    let far = query + Point(49, 12) / size
    for i in 0..<6 {
        let time = 20 + Double(i) / 10
        let motion = UInt64(3 * i + 1)
        let shown = i == 0 ? far : query
        let predicted = i == (split ? 1 : 0) ? far : query
        session.presented(at: time - 0.004, motion: motion, visible: true, x: shown.x, y: shown.y,
                          hotX: 0, hotY: 0, width: 1100, height: 720)
        session.press(id: motion + 1, at: time, motion: motion, predicted: predicted, shadow: nil,
                      width: 1100, height: 720)
        session.receipt(id: motion + 1, motion: motion, x: query.x, y: query.y)
    }
    return session.finish()
}
let together = sixClicks(split: false), apart = sixClicks(split: true)
precondition(together.summary == apart.summary)
precondition(together.summary.contains("shown[n=6 p95=50.45 max=50.45 >2px=16.67%]"))
precondition(together.summary.contains("predicted[n=6 p95=50.45 max=50.45 >2px=16.67%]"))
precondition(together.rows.allSatisfy { $0.gap == 0 })
print("PASS synthetic same-ID example, coincident and separate maxima yield identical W9 statistics")
print(together.summary)
precondition(together.rows[0].detail.contains("gap=0 shown_px=50.45 predicted_px=50.45"))
precondition(apart.rows[0].detail.contains("gap=0 shown_px=50.45 predicted_px=0.00"))
precondition(apart.rows[1].detail.contains("gap=0 shown_px=0.00 predicted_px=50.45"))
precondition(together.rows[0].detail.contains("host_change_px=na"))

// Hold both errors constant. Vary only the OS point immediately before down
// and the first subsequent datagram, plus a late Metal callback.
let near = Point(0.5, 0.5), far = near + Point(49, 12) / Point(128, 64)
let context = Presentation.Context(sentNs: 31_001_000_000, anchorNs: 30_995_000_000,
                                   oldestNs: 30_997_000_000, switchedNs: 30_900_000_000, reversedNs: nil,
                                   pending: 2, modelGapPx: 1.5, raw: true)
for i in 0...2 {
    let id = UInt64(10 + i)
    trace.press(id: id, at: 31, motion: 9, predicted: far, shadow: nil, width: 128, height: 64, context: context)
    trace.receipt(id: id, motion: 9, x: near.x, y: near.y, before: i == 0 ? far : near, receivedNs: 31_005_000_000)
    trace.followup(id: id, point: far, receivedNs: 31_004_000_000)
    if i == 1 { trace.followup(id: id, point: far, receivedNs: 31_008_000_000) }
}
trace.followup(id: 10, point: far, receivedNs: 31_009_000_000) // newer down intervened
frame(30.997, 9, x: far.x, y: far.y)
let cases = trace.finish()
let detail = cases.rows.map(\.detail)
precondition(detail[0].contains("shown_before_px=0.00 predicted_before_px=0.00 host_change_px=50.45"))
precondition(detail[1].contains("shown_before_px=50.45 predicted_before_px=50.45 host_change_px=0.00"))
precondition(detail[1].contains("next_rx_ms=3.00 next_rx_change_px=50.45"))
precondition(detail[0].contains("next_rx_ms=na") && detail[2].contains("next_rx_ms=na"))
precondition(detail[2].contains("model_gap_px=1.50 frame_ms=3.00 event_send_ms=1.00 anchor_ms=6.00 pending=2 oldest_ms=4.00 reply_ms=4.00"))
precondition(detail[2].contains("source=raw switch_ms=101.00 turn_ms=na"))
print("PASS synthetic before/after, delayed same-motion report, late frame and missing data")
cases.report()
