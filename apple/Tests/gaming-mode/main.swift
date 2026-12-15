// The tests of GamingMode in apple/Shared/PictureProfile.swift, as a program (the Xcode project has no test target):
//
//     swiftc apple/Shared/PictureProfile.swift apple/Tests/gaming-mode/main.swift -o /tmp/gaming-mode && /tmp/gaming-mode
import Foundation

var failures = 0
func check(_ ok: Bool, _ what: String, line: Int = #line) {
    if !ok {
        failures += 1
        print("FAIL line \(line): \(what)")
    }
}

// What is offered instead of a 4:4:4 picture: no 4:4:4, and HEVC first so that the codec stays.
check(GamingMode.plan(offered: ["hevc444", "av1", "hevc"], chroma: 444) == .ask(["hevc", "av1"]), "Desktop & Code on a Mac with AV1")
check(GamingMode.plan(offered: ["av1", "hevc444", "hevc"], chroma: 444) == .ask(["hevc", "av1"]), "Balanced on a host that chose 4:4:4")
check(GamingMode.plan(offered: ["hevc444", "hevc"], chroma: 444) == .ask(["hevc"]), "no AV1 decoder")
check(GamingMode.plan(offered: ["hevc444", "av1"], chroma: 444) == .ask(["av1"]), "without HEVC 4:2:0 the rest is offered")
check(GamingMode.plan(offered: ["hevc444"], chroma: 444) == .unavailable, "4:4:4 alone: nothing to offer")
check(GamingMode.plan(offered: [], chroma: 444) == .unavailable, "nothing offered")

// A 4:2:0 picture keeps its decoders, so no new picture is started for it.
for offered in [["hevc", "av1"], ["av1", "hevc", "hevc444"], ["hevc444", "av1", "hevc"], []] {
    check(GamingMode.plan(offered: offered, chroma: 420) == .keep, "4:2:0 already, offered \(offered)")
}

// Every profile's order on this Mac leads to a list without 4:4:4.
for p in PictureProfile.allCases {
    let offered = p.order(["av1", "hevc444", "hevc"])
    check(GamingMode.plan(offered: offered, chroma: 444) == .ask(["hevc", "av1"]), "\(p)")
}

// The decoders as a `configure` carries them (docs/PROTOCOL.md, client_hello).
func json(_ names: [String]) -> String? {
    guard let modes = GamingMode.modes(names),
          let data = try? JSONSerialization.data(withJSONObject: modes, options: [.sortedKeys]) else { return nil }
    return String(decoding: data, as: UTF8.self)
}
check(json(["hevc", "av1"]) == #"[{"chroma":"420","codec":"hevc","depth":10},{"chroma":"420","codec":"av1","depth":10}]"#, "4:2:0 list: \(json(["hevc", "av1"]) ?? "nil")")
check(json(["hevc444"]) == #"[{"chroma":"444","codec":"hevc","depth":10}]"#, "4:4:4 for putting back")
check(GamingMode.modes(["hevc", "h264"]) == nil, "an unknown name sends nothing")
check(GamingMode.modes([]) == nil, "an empty list sends nothing")

// The ceiling.
check(GamingMode.ceiling == 80_000_000, "80 Mbit/s")

// On only when the picture is 4:2:0 and the host is within the ceiling, as far as it says.
let c = GamingMode.ceiling
func v(_ picture: Int, _ host: Int, reported: Bool = true, settled: Bool = false, late: Bool = false, ceiling: Int = c) -> GamingMode.Verdict {
    GamingMode.verdict(wanted: 420, picture: picture, hostBitrate: host, ceiling: ceiling, reported: reported, settled: settled, late: late)
}
check(v(420, 80_000_000) == .done, "4:2:0 and a new report at the ceiling")
check(v(420, 31_000_000) == .done, "4:2:0 and a new report below it (the host follows the network)")
check(v(420, 31_000_000, reported: false) == .waiting, "an old report within the ceiling: the host has a moment to send a new one")
check(v(420, 31_000_000, reported: false, settled: true) == .done, "none came: nothing changed there")
check(v(420, 0, reported: false) == .waiting, "a host that hasn't said its rate has that moment too")
check(v(420, 0, reported: false, settled: true) == .done, "a host that never says its rate: the picture decides")
check(v(420, 0, reported: false, late: true) == .done, "the same when the time is up")
check(v(444, 80_000_000) == .waiting, "still 4:4:4: wait for the new picture")
check(v(444, 80_000_000, settled: true) == .waiting, "still 4:4:4, whatever else")
check(v(444, 80_000_000, late: true) == .wrongChroma, "still 4:4:4 when the time is up (a host that ignores decoders)")
check(v(420, 150_000_000) == .waiting, "a report above the ceiling: the host has until its time is up")
check(v(420, 150_000_000, reported: false, settled: true) == .waiting, "an old report above it is not settled by silence")
check(v(420, 150_000_000, late: true) == .bitrateAbove, "above the ceiling when the time is up")
check(v(444, 150_000_000, late: true) == .wrongChroma, "the chroma is named first")
check(v(420, 150_000_000, late: true, ceiling: 150_000_000) == .done, "a ceiling chosen by hand meanwhile counts")
check(v(420, 150_000_000, ceiling: 0) == .done, "the ceiling given back to the host")
check(v(0, 0, late: true) == .wrongChroma, "no picture")
check(GamingMode.settle < GamingMode.patience, "the moment is shorter than the host's time")

// What is put back.
var before = GamingMode.Before(decoders: ["hevc444", "av1", "hevc"], chroma: 444, bitrateLimit: 0, manualBitrate: false)
check(!before.bitrateChosenSince, "nothing chosen yet")
before.bitrateChosenSince = true
check(before.decoders == ["hevc444", "av1", "hevc"] && before.chroma == 444, "the decoders are put back whatever became of the ceiling")

print(failures == 0 ? "gaming-mode: all passed" : "gaming-mode: \(failures) failed")
exit(failures == 0 ? 0 : 1)
