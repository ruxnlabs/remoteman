// swiftc apple/Shared/{Bitstream,VideoDecoder,VisiblePicture,Renderer}.swift apple/Tests/frame-latency/main.swift -o /tmp/test-latency && /tmp/test-latency
import Foundation

func close(_ value: Double, _ expected: Double) {
    precondition(abs(value - expected) < 0.00001)
}

let host = HostFrameTiming(stages: .init(captureUs: 11000, encodeStartUs: 12000, encodeEndUs: 15500, sendUs: 16000),
                           syncRTTUs: 1800)
func sample(_ age: Int64, _ timing: HostFrameTiming = host, _ display: Double = 1.005) -> FrameLatency {
    FrameLatency(ageUs: age, receivedNs: 1_000_000_000, decodeStartNs: 1_000_250_000,
                 decodedNs: 1_001_750_000, presentedTime: display, host: timing)!
}
let frame = sample(17500)
close(frame.host.stages!.beforeEncodeMs, 1)
close(frame.host.stages!.encodeMs, 3.5)
close(frame.host.stages!.afterEncodeMs, 0.5)
close(frame.transportMs, 12.5)
close(frame.preparationMs, 0.25)
close(frame.decodeMs, 1.5)
close(frame.displayMs, 3.25)
close(frame.localMs, 5)
close(frame.encodedToDisplayMs, 18)
close(frame.totalMs, 22.5)

let old = sample(2500, .init())
close(old.totalMs, 7.5)
precondition(old.encodedToDisplayMs.isNaN && old.transportMs.isNaN)
let early = sample(-1)
close(early.localMs, 5)
precondition(FrameLatency.summary([early]) == nil)
precondition(sample(4800).transportMs.isNaN && sample(4800).encodedToDisplayMs.isNaN)
precondition(HostFrameTiming.Stages(captureUs: 100, encodeStartUs: 101, encodeEndUs: 99, sendUs: 105) == nil)
precondition(FrameLatency(ageUs: 1500, receivedNs: 3, decodeStartNs: 2, decodedNs: 4, presentedTime: 1) == nil)
precondition(FrameLatency(ageUs: 1500, receivedNs: 1, decodeStartNs: 2, decodedNs: 4, presentedTime: .nan) == nil)
precondition(FrameLatency(ageUs: 1500, receivedNs: 1, decodeStartNs: 2, decodedNs: 4, presentedTime: 0) == nil)
precondition(FrameLatency(ageUs: 0, receivedNs: 0, decodeStartNs: 0, decodedNs: 0, presentedTime: 0) == nil)
precondition(FrameLatency(ageUs: 0, receivedNs: 1, decodeStartNs: 4, decodedNs: 3, presentedTime: 1) == nil)
precondition(FrameLatency(ageUs: 0, receivedNs: 1, decodeStartNs: 2, decodedNs: 4, presentedTime: 3e-9) == nil)
let summary = FrameLatency.summary([sample(6000, host, 1.04), early, frame, old, sample(6100)])!
precondition(summary.fromEncoder && !FrameLatency.summary([old])!.fromEncoder)
close(summary.medianMs, 18)
close(summary.median.totalMs, 22.5)
close(summary.median.transportMs, 12.5)
close(summary.p95Ms, 41.5)
close(FrameLatency.summary((1...20).map { sample(Int64($0) * 1000, .init()) })!.p95Ms, 24)
print("PASS: frame timestamps, clock uncertainty, missing timings, median frame and 95th percentile")
let capture = FrameLatency.summary([old, frame, sample(6_000)], fromCapture: true)!
precondition(!capture.fromEncoder)
close(capture.medianMs, 11)
close(capture.p95Ms, 22.5)
print("PASS: capture to display stays consistent with partial encoder timings")
