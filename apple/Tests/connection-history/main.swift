// swiftc crates/remoteman-mac-replay/ConnectionHistory.swift apple/Tests/connection-history/main.swift -o /tmp/test-history && /tmp/test-history
import Foundation

typealias Warning = ConnectionHistory.Warning
precondition(Warning.latency(.nan) == .none)
precondition(Warning.latency(49.9) == .none)
precondition(Warning.latency(50) == .elevated)
precondition(Warning.latency(99.9) == .elevated)
precondition(Warning.latency(100) == .high)

var history = ConnectionHistory()
func tick(_ time: Double, _ lost: UInt32) {
    history.append(.init(time: time, fps: 60, bitrate: 8, rtt: 12, lost: lost))
}
tick(0, 5)
precondition(history.lossWarning == .none)
tick(0.5, 6)
precondition(history.lossWarning == .elevated)
tick(1, 8)
precondition(history.lossWarning == .high)
tick(2.5, 8)
precondition(history.lossWarning == .elevated)
tick(3, 8)
precondition(history.lossWarning == .none)
tick(30, 8)
precondition(history.samples.first?.time == 0)
tick(30.5, 8)
precondition(history.samples.first?.time == 0.5)
tick(65, 8)
precondition(history.samples.count == 1)
print("PASS: latency thresholds, loss warning recovery and 30-second history")
