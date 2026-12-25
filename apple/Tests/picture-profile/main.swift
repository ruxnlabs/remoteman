// The tests of apple/Shared/PictureProfile.swift, as a program (the Xcode project has no test target):
//
//     swiftc apple/Shared/PictureProfile.swift apple/Tests/picture-profile/main.swift -o /tmp/picture-profile && /tmp/picture-profile
import Foundation

var failures = 0
func check(_ ok: Bool, _ what: String, line: Int = #line) {
    if !ok {
        failures += 1
        print("FAIL line \(line): \(what)")
    }
}

let mac = ["av1", "hevc444", "hevc"]

// Canonical raw values and backwards-compatible migration from legacy profiles.
check(PictureProfile.allCases == [.auto, .av1, .hevc, .hevc444], "allCases order")
check(PictureProfile.auto.rawValue == "auto", "auto rawValue")
check(PictureProfile.av1.rawValue == "av1", "av1 rawValue")
check(PictureProfile.hevc.rawValue == "hevc", "hevc rawValue")
check(PictureProfile.hevc444.rawValue == "sharp", "hevc444 rawValue")

check(PictureProfile(rawValue: "auto") == .auto, "auto migrates to .auto")
check(PictureProfile(rawValue: "games") == .auto, "legacy games migrates to .auto")
check(PictureProfile(rawValue: "av1") == .av1, "av1 migrates to .av1")
check(PictureProfile(rawValue: "hevc") == .hevc, "hevc migrates to .hevc")
check(PictureProfile(rawValue: "sharp") == .hevc444, "sharp migrates to .hevc444")
check(PictureProfile(rawValue: "best") == .hevc444, "legacy best migrates to .hevc444")
check(PictureProfile(rawValue: "unknown") == nil, "unknown returns nil")

// Explicit labels.
check(PictureProfile.auto.label == "Auto", "Auto label")
check(PictureProfile.av1.label == "AV1 4:2:0", "AV1 4:2:0 label")
check(PictureProfile.hevc.label == "HEVC 4:2:0", "HEVC 4:2:0 label")
check(PictureProfile.hevc444.label == "HEVC 4:4:4", "HEVC 4:4:4 label")

// The order of the decoders.
check(PictureProfile.auto.order(mac) == mac, "Auto keeps the device's hardware order")
check(PictureProfile.av1.order(mac) == ["av1", "hevc", "hevc444"], "AV1 4:2:0 puts AV1 then HEVC 4:2:0 then 4:4:4")
check(PictureProfile.hevc.order(mac) == ["hevc", "av1", "hevc444"], "HEVC 4:2:0 puts HEVC 4:2:0 then AV1 then 4:4:4")
check(PictureProfile.hevc444.order(mac) == ["hevc444", "av1", "hevc"], "HEVC 4:4:4 puts 4:4:4 first")

check(PictureProfile.av1.order(["hevc444", "hevc"]) == ["hevc", "hevc444"], "AV1 without AV1 falls back to HEVC 4:2:0 then 4:4:4")
check(PictureProfile.hevc.order(["hevc444", "hevc"]) == ["hevc", "hevc444"], "HEVC puts HEVC 4:2:0 before 4:4:4")
check(PictureProfile.hevc.order(["av1", "hevc"]) == ["hevc", "av1"], "HEVC without 4:4:4 puts HEVC before AV1")
check(PictureProfile.av1.order(["av1", "hevc"]) == ["av1", "hevc"], "AV1 without 4:4:4 keeps AV1 before HEVC")
check(PictureProfile.hevc444.order(["av1", "hevc"]) == ["av1", "hevc"], "HEVC 4:4:4 without 4:4:4 leaves list unchanged")
for p in PictureProfile.allCases {
    check(p.order([]) == [], "\(p): empty list stays empty")
}

if failures > 0 {
    print("\(failures) failed")
    exit(1)
}
print("all passed")
