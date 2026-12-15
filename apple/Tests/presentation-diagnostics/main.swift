// swiftc -swift-version 6 crates/remoteman-mac-replay/PresentationDiagnostics.swift apple/Tests/presentation-diagnostics/main.swift -o /tmp/test-presentation && /tmp/test-presentation
import Foundation

let stream = PresentationDiagnostics()
let second = PresentationDiagnostics()
precondition(stream.snapshot().maximumMs == nil && stream.snapshot().gridRuns == nil)
let a = stream.beginFrame(), b = stream.beginFrame()
let other = second.beginFrame()
stream.gpuEnded(a, at: 5)
stream.presented(b, at: 5.030000001)
stream.gpuEnded(b, at: 5.020)
stream.presented(a, at: 5.010)
stream.presented(a, at: 6)
stream.gpuEnded(b, at: 1)
second.gpuEnded(other, at: 1)
second.presented(a, at: 2)
precondition(second.snapshot().count == 0)
second.presented(other, at: 1)
precondition(second.snapshot().maximumMs == 0)

for time in [0, -1, .nan, .infinity, Double.greatestFiniteMagnitude, 4] {
    let ticket = stream.beginFrame()
    stream.gpuEnded(ticket, at: 5)
    stream.presented(ticket, at: time)
}
let summary = stream.snapshot()
precondition(summary.count == 2 && summary.over10Ms == 1 && summary.maximumMs == 10.000001)

let old = stream.generation
stream.reset()
let expired = stream.beginFrame()
stream.reset()
let fresh = stream.beginFrame()
stream.gpuEnded(fresh, at: 9)
for ticket in [expired, stream.beginFrame(generation: old)] {
    stream.gpuEnded(ticket, at: 1)
    stream.presented(ticket, at: 10)
}
precondition(stream.snapshot().count == 0 && stream.snapshot().maximumMs == nil)
stream.presented(fresh, at: 9.001)
precondition(stream.snapshot().maximumMs == 1 && stream.snapshot().over10Ms == 0)

func configure(_ id: UInt32?, _ hz: Double) {
    stream.configureDisplay(id: id, minimumRefreshInterval: 1 / hz, maximumRefreshInterval: 1 / hz)
}

// The grid depends on presentedTime only. GPU timing may be unavailable.
func shown(_ time: Double) {
    stream.presented(stream.beginFrame(), at: time)
}

configure(nil, 240)
precondition(stream.snapshot().gridRuns == nil)
configure(0, 240)
precondition(stream.snapshot().gridRuns == nil)
stream.configureDisplay(id: 1, minimumRefreshInterval: 0, maximumRefreshInterval: 0)
precondition(stream.snapshot().gridRuns == nil)
stream.configureDisplay(id: 1, minimumRefreshInterval: 1 / 120, maximumRefreshInterval: 1 / 60)
for i in 0...40 { shown(10 + Double(i) / 60) }
precondition(stream.snapshot().gridRuns == nil && stream.snapshot().refreshHz == nil)
let beforeSwitch = stream.beginFrame()
configure(1, 240)
precondition(stream.snapshot().gridRuns == 0 && stream.snapshot().refreshHz == 240)
stream.presented(beforeSwitch, at: 20 - 1 / 240)
let tickets = (0...30).map { _ in stream.beginFrame() }
for i in (0..<30).reversed() { stream.presented(tickets[i], at: 20 + Double(i) / 240) }
precondition(stream.snapshot().gridRuns == 0)
stream.presented(tickets[30], at: 20 + 30 / 240)
configure(1, 240)
precondition(stream.snapshot().gridRuns == 1)
for i in 31...500 { shown(20 + Double(i) / 240) }
precondition(stream.snapshot().gridRuns == 1 && stream.snapshot().count == 1)
configure(2, 240)
precondition(stream.snapshot().gridRuns == 0 && stream.snapshot().count == 1)

// Three periods at 240 Hz. Both tolerance endpoints count, one ns
// outside the tolerance and a zero interval each break a run.
var now = 30.0
shown(now)
for delta in [0.012505, 0.012495] {
    for _ in 1...15 { now += delta; shown(now) }
}
precondition(stream.snapshot().gridRuns == 1)
now += 0.012505001
shown(now)
for _ in 1...29 { now += 0.0125; shown(now) }
precondition(stream.snapshot().gridRuns == 1)
now += 0.0125
shown(now)
precondition(stream.snapshot().gridRuns == 2)
shown(now)
now += 0.0125
shown(now)
precondition(stream.snapshot().gridRuns == 2)
for _ in 1...29 { now += 0.0125; shown(now) }
precondition(stream.snapshot().gridRuns == 3)

configure(2, 60)
for i in 0...30 { shown(50 + Double(i) / 60) }
precondition(stream.snapshot().gridRuns == 1)
stream.reset()
precondition(stream.snapshot().gridRuns == 0 && stream.snapshot().refreshHz == 60)
let lost = stream.beginFrame()
for _ in 1...1024 { _ = stream.beginFrame() }
stream.gpuEnded(lost, at: 1)
stream.presented(lost, at: 2)
precondition(stream.snapshot().count == 0)

let batch = (0..<48).map { _ in stream.beginFrame() }
DispatchQueue.concurrentPerform(iterations: 96) { index in
    let i = index / 2
    let time = 100 + Double(i) / 60
    if index.isMultiple(of: 2) {
        stream.presented(batch[i], at: time)
    } else {
        stream.gpuEnded(batch[i], at: time - 0.011)
    }
    _ = stream.snapshot()
}
let result = stream.snapshot()
precondition(result.count == 48 && result.over10Ms == 48 && result.maximumMs == 11 && result.gridRuns == 1)
print("PASS: presentation pairing, session isolation, bounded reordering, display cadence and concurrent callbacks")
