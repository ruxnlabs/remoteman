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

// What was saved before keeps its meaning.
check(PictureProfile(rawValue: "auto") == .balanced, "auto is Balanced")
check(PictureProfile(rawValue: "sharp") == .sharpText, "sharp is Sharp Text")

// The order of the decoders.
check(PictureProfile.balanced.order(mac) == mac, "Balanced keeps the device's order")
check(PictureProfile.sharpText.order(mac) == ["hevc444", "av1", "hevc"], "Sharp Text puts 4:4:4 first")
check(PictureProfile.best.order(mac) == ["hevc444", "av1", "hevc"], "Best Picture puts 4:4:4 first")
check(PictureProfile.games.order(mac) == ["av1", "hevc", "hevc444"], "Games puts 4:4:4 last")
check(PictureProfile.games.order(["hevc444", "hevc"]) == ["hevc", "hevc444"], "Games: HEVC 4:2:0 before 4:4:4")
for p in PictureProfile.allCases {
    check(p.order(["av1", "hevc"]) == ["av1", "hevc"], "\(p): without 4:4:4 nothing moves")
    check(p.order([]) == [], "\(p): nothing to order")
}

// The refresh rate.
check(PictureProfile.games.refreshCap == nil, "Games: uses the display's full rate")
check(PictureProfile.balanced.refreshCap == nil && PictureProfile.best.refreshCap == nil, "others: the display's")

// The ceiling.
func mbit(_ p: PictureProfile, _ w: Int, _ h: Int, _ hz: Int) -> Int { p.ceiling(width: w, height: h, refresh: hz) / 1_000_000 }
check(mbit(.balanced, 1920, 1080, 60) == 0, "Balanced leaves it to the computer")
check(mbit(.sharpText, 3840, 2160, 120) == 0, "Sharp Text leaves it to the computer")
check(mbit(.best, 1920, 1080, 60) == 300, "Best Picture: 300")
check(mbit(.games, 1920, 1080, 60) == 35, "Games 1080p60: 35, got \(mbit(.games, 1920, 1080, 60))")
check(mbit(.games, 1920, 1080, 120) == 49, "Games 1080p120: 49, got \(mbit(.games, 1920, 1080, 120))")
check(mbit(.games, 1920, 1080, 240) == 70, "Games 1080p240: 70, got \(mbit(.games, 1920, 1080, 240))")
check(mbit(.games, 2560, 1440, 120) == 88, "Games 1440p120: 88, got \(mbit(.games, 2560, 1440, 120))")
check(mbit(.games, 2560, 1440, 240) == 124, "Games 1440p240: 124, got \(mbit(.games, 2560, 1440, 240))")
check(mbit(.games, 3840, 2160, 60) == 140, "Games 2160p60: 140, got \(mbit(.games, 3840, 2160, 60))")
check(mbit(.games, 3840, 2160, 240) == 150, "Games 2160p240: capped at 150, got \(mbit(.games, 3840, 2160, 240))")
check(mbit(.games, 1280, 800, 120) == 24, "Games 1280x800 at 120: 24, got \(mbit(.games, 1280, 800, 120))")
check(mbit(.games, 1280, 720, 60) == 20, "Games 1280x720 at 60: the floor, got \(mbit(.games, 1280, 720, 60))")
check(mbit(.games, 7680, 4320, 240) == 150, "Games: at most 150")
check(mbit(.games, 0, 0, 0) == 20, "Games: nothing known, the floor")

if failures > 0 {
    print("\(failures) failed")
    exit(1)
}
print("all passed")
