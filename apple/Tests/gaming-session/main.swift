// The session's gaming mode against the core's own host on loopback, without a window: what a
// `configure` carries when it is switched on and off, that it only reads "on" once the host
// shows 4:2:0 within the ceiling, and what happens with a host that ignores other decoders (as
// the Mac host does), one that encodes above the ceiling, and a ceiling chosen by hand.
// Separate state folders under the temporary directory; no saved computers are read.
//
// From the repo root, with the Mac core built (apple/build-core.sh mac), compile the sources
// crates/remoteman-mac-replay/build.rs lists for the live viewer together with this file:
//
//     core=apple/build/RemotemanCore.xcframework/macos-arm64
//     xcrun --sdk macosx swiftc -target arm64-apple-macosx14.0 -O -D REMOTEMAN_GPUI -module-name GamingSession \
//       -framework SystemConfiguration -framework Security -I $core/Headers $core/libremoteman_core.a \
//       SOURCES... apple/Tests/gaming-session/main.swift -o /tmp/gaming-session && /tmp/gaming-session
//
// Takes about 45 s: three cases wait out the ten seconds a host is given.
import Foundation
import RemotemanCore

var failures = 0
func check(_ ok: Bool, _ what: String, line: Int = #line) {
    if ok { print("  ok    \(what)") } else {
        failures += 1
        print("  FAIL  line \(line): \(what)")
    }
}

// MARK: The host

enum Behaviour {
    /// Other decoders start the picture afresh, and the rate is said: the Windows host, the Linux agent.
    case follows
    /// A ceiling is taken and said, other decoders are not looked at: the Mac host.
    case ignoresDecoders
    /// Follows, but says it encodes at 150 Mbit/s whatever was asked.
    case aboveCeiling
    /// Follows and never says its rate.
    case silent
}

let hostLock = NSLock()
var behaviour = Behaviour.follows
var offered = ""
var configures: [[String: Any]] = []
var secondRequests: [NSDictionary] = []
var wantedChroma: UInt16 = 444
var streamChroma: UInt16 = 444
var displayAsked = false
var statusDue = false
var ceiling = 0
var connected = false
var restarts = 0

func startHost(_ features: String, state: String) -> (OpaquePointer, String) {
    var callbacks = rm_host_callbacks()
    callbacks.on_client = { _, client, accept in
        let list = String(cString: client!.pointee.decoders)
        let chroma: UInt16 = list.hasPrefix("hevc444") ? 444 : 420
        hostLock.withLock {
            offered = list
            configures = []
            secondRequests = []
            wantedChroma = chroma
            streamChroma = chroma
            displayAsked = false
            statusDue = false
            ceiling = 0
            restarts = 0
            connected = true
        }
        accept!.pointee.codec = 0
        accept!.pointee.depth = 10
        accept!.pointee.chroma = chroma
        accept!.pointee.width = 640
        accept!.pointee.height = 360
        accept!.pointee.refresh = 30
        return 1
    }
    callbacks.on_client_left = { _ in hostLock.withLock { connected = false } }
    callbacks.on_message = { _, json in
        guard let json, let m = CoreClient.object(String(cString: json)) else { return }
        if m["t"] as? String == "display", m["index"] as? Int == 1, m["on"] as? Bool == true {
            hostLock.withLock { secondRequests.append(m as NSDictionary) }
        }
        guard m["t"] as? String == "configure" else { return }
        print("  host  \(String(cString: json))")
        hostLock.withLock {
            configures.append(m)
            if let b = (m["bitrate"] as? NSNumber)?.intValue {
                ceiling = b
                statusDue = behaviour != .silent
            }
            if let first = (m["decoders"] as? [[String: Any]])?.first, behaviour != .ignoresDecoders {
                wantedChroma = first["chroma"] as? String == "444" ? 444 : 420
            }
            if m["display"] != nil { displayAsked = true }
        }
    }
    var error = [CChar](repeating: 0, count: 512)
    guard let host = rm_host_start("127.0.0.1:0", state, "Gaming mode test", "windows", features, 1, callbacks, &error, error.count) else {
        print("host: \(String(cString: error))")
        exit(2)
    }
    var info = [CChar](repeating: 0, count: 256)
    rm_host_info(host, &info, info.count)
    return (host, String(String(cString: info).split(separator: "\t")[0]))
}

/// What a host does between frames: the picture afresh when another was asked for, and its rate.
func serve(_ host: OpaquePointer) {
    var restart = false, status = false, chroma: UInt16 = 0, rate = 0
    hostLock.withLock {
        guard connected else { return }
        if streamChroma != wantedChroma || displayAsked {
            streamChroma = wantedChroma
            displayAsked = false
            restart = true
            restarts += 1
            statusDue = behaviour != .silent
        }
        status = statusDue
        statusDue = false
        chroma = streamChroma
        rate = behaviour == .aboveCeiling ? 150_000_000 : ceiling > 0 ? ceiling : 30_000_000
    }
    if restart {
        var accept = rm_accept()
        accept.codec = 0
        accept.depth = 10
        accept.chroma = chroma
        accept.width = 640
        accept.height = 360
        accept.refresh = 30
        if rm_host_restart(host, &accept) == 0 { print("  host  the picture didn't start afresh") }
    }
    if status { _ = rm_host_send_message(host, "{\"t\":\"status\",\"bitrate\":\(rate)}") }
}

// MARK: The viewer

let scratch = FileManager.default.temporaryDirectory.appendingPathComponent("gaming-session-" + UUID().uuidString).path
try! FileManager.default.createDirectory(atPath: scratch + "/viewer", withIntermediateDirectories: true)
libraryInit(scratch + "/viewer")
ViewerSession.forcedHeadroom = 1

let (host, address) = startHost("video,configure,input,displays", state: scratch + "/host")
let (plainHost, plainAddress) = startHost("video,input", state: scratch + "/plain-host")
let service = Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { _ in
    serve(host)
    serve(plainHost)
}

func pump(_ seconds: Double) { RunLoop.main.run(until: Date().addingTimeInterval(seconds)) }
@discardableResult
func wait(_ timeout: Double = 4, _ done: () -> Bool) -> Bool {
    let end = Date().addingTimeInterval(timeout)
    while !done() {
        if Date() > end { return false }
        pump(0.02)
    }
    return true
}
func asked() -> [[String: Any]] { hostLock.withLock { configures } }
func names(_ m: [String: Any]) -> String? {
    (m["decoders"] as? [[String: Any]])?.map { ($0["codec"] as? String ?? "?") + ($0["chroma"] as? String == "444" ? "444" : "") }.joined(separator: ",")
}
func rate(_ m: [String: Any]) -> Int? { (m["bitrate"] as? NSNumber)?.intValue }
let mbit = 1_000_000

func session(_ title: String, to address: String = address, decoders: String = "hevc444,av1,hevc", as how: Behaviour = .follows) -> ViewerSession {
    print("\n\(title)")
    hostLock.withLock { behaviour = how }
    let s = ViewerSession()
    s.connect(host: address, pair: true, name: "Gaming mode test", display: .init(width: 640, height: 360, scale: 1, refresh: 30),
              decoders: decoders, pictureProfile: .sharpText)
    let streaming = wait(8) { if case .streaming = s.state { return !s.stats.chroma.isEmpty } else { return false } }
    check(streaming, "connected, the picture is \(s.stats.chroma)")
    if !streaming { print("        state \(s.state)") }
    return s
}
func leave(_ s: ViewerSession) {
    s.disconnect()
    wait { hostLock.withLock { !connected } }
}

// A host that follows: one configure each way, on only after the 4:2:0 picture, the display untouched.
do {
    let s = session("A host that starts the picture afresh for other decoders")
    check(s.stats.chroma == "4:4:4" && s.gamingState == .off && asked().isEmpty, "4:4:4 and off, nothing asked yet")
    s.setSecondDisplay(.init(width: 1280, height: 720, scale: 1, refresh: 60))
    check(wait { hostLock.withLock { secondRequests.count == 1 } }, "second display requested")
    s.setGamingMode(true)
    check(s.gamingState == .turningOn, "asked: not on before the host shows it")
    s.setGamingMode(true)
    s.setGamingMode(false)
    check(s.gamingState == .turningOn && asked().count <= 1, "pressed again meanwhile: nothing more is asked")
    check(wait { s.gamingState == .on }, "on")
    wait { asked().count == 1 }
    let on = asked()
    check(on.count == 1 && rate(on[0]) == 80 * mbit && names(on[0]) == "hevc,av1" && on[0]["display"] == nil,
          "one configure: 80 Mbit/s, hevc and av1 in 4:2:0, no display")
    check(s.bitrateLimit == 80 * mbit && wait { s.hostBitrate == 80 * mbit } && s.gamingProblem == nil, "the limit and the host's rate read 80 Mbit/s")
    check(wait { s.stats.chroma == "4:2:0" }, "the picture is 4:2:0")
    check(wait { hostLock.withLock { secondRequests.count == 2 } }, "second display requested again for 4:2:0")
    let before = hostLock.withLock { restarts }
    check(s.reconfigure(display: .init(width: 800, height: 450, scale: 1, refresh: 30)), "another size asked while on")
    wait { hostLock.withLock { restarts } > before }
    pump(0.5)
    let sized = asked()
    check(sized.count == 2 && sized[1]["display"] != nil && rate(sized[1]) == nil && names(sized[1]) == nil,
          "the size change carries the display alone")
    check(s.gamingState == .on && s.bitrateLimit == 80 * mbit && s.stats.chroma == "4:2:0", "still on, 80 Mbit/s and 4:2:0 after it")
    s.setGamingMode(false)
    check(s.gamingState == .turningOff, "asked to leave: not off before the host shows it")
    check(wait { s.gamingState == .off }, "off")
    wait { asked().count == 3 }
    let off = asked()
    check(off.count == 3 && names(off[2]) == hostLock.withLock({ offered }) && rate(off[2]) == 0 && off[2]["display"] == nil,
          "one configure back: the decoders as first offered, the ceiling given back, no display")
    check(wait { s.stats.chroma == "4:4:4" } && s.bitrateLimit == 0 && s.gamingProblem == nil, "the picture is 4:4:4 again")
    check(wait { hostLock.withLock { secondRequests.count == 3 && secondRequests.allSatisfy { $0 == secondRequests.first } } },
          "same second display restored on both switches")
    leave(s)
}

// A ceiling chosen by hand while the mode is on stays when it goes.
do {
    let s = session("A ceiling chosen by hand while it is on")
    s.setGamingMode(true)
    check(wait { s.gamingState == .on }, "on")
    s.setBitrateLimit(150 * mbit)
    pump(0.3)
    check(s.gamingState == .on && s.bitrateLimit == 150 * mbit, "still on, at the chosen 150 Mbit/s")
    s.setGamingMode(false)
    check(wait { s.gamingState == .off }, "off")
    wait { asked().count == 3 }
    let all = asked()
    check(all.count == 3 && names(all[2]) == "hevc444,av1,hevc" && rate(all[2]) == nil, "back: the decoders, and no ceiling")
    check(s.bitrateLimit == 150 * mbit, "150 Mbit/s stays")
    leave(s)
}

// A ceiling chosen by hand before comes back.
do {
    let s = session("A ceiling chosen by hand before")
    s.setBitrateLimit(50 * mbit)
    s.setGamingMode(true)
    check(wait { s.gamingState == .on } && s.bitrateLimit == 80 * mbit, "on at 80 Mbit/s")
    s.setGamingMode(false)
    check(wait { s.gamingState == .off }, "off")
    check(wait { asked().count == 3 } && rate(asked().last ?? [:]) == 50 * mbit && s.bitrateLimit == 50 * mbit, "50 Mbit/s is back")
    _ = s.reconfigure(display: .init(width: 800, height: 450, scale: 1, refresh: 30))
    pump(0.5)
    check(asked().count == 4 && rate(asked().last ?? [:]) == nil && s.bitrateLimit == 50 * mbit, "and still counts as chosen: a new size leaves it")
    leave(s)
}

// A picture that is 4:2:0 already: the ceiling alone, no new picture.
do {
    let s = session("A picture that is 4:2:0 already", decoders: "hevc,av1")
    check(s.stats.chroma == "4:2:0", "4:2:0 from the start")
    s.setGamingMode(true)
    check(s.gamingState == .turningOn, "asked: not on before the host says its rate")
    check(wait { s.gamingState == .on } && s.hostBitrate == 80 * mbit, "on once it says 80 Mbit/s")
    check(wait { asked().count == 1 } && rate(asked()[0]) == 80 * mbit && names(asked()[0]) == nil, "the ceiling alone is asked")
    s.setGamingMode(false)
    check(s.gamingState == .off, "off at once")
    check(wait { asked().count == 2 } && rate(asked()[1]) == 0 && names(asked()[1]) == nil && hostLock.withLock({ restarts }) == 0,
          "the ceiling alone is given back, the picture never started afresh")
    leave(s)
}

// A host that never says its rate: the picture decides.
do {
    let s = session("A host that never says its rate", as: .silent)
    s.setGamingMode(true)
    check(wait { s.stats.chroma == "4:2:0" } && s.gamingState == .turningOn, "the picture is 4:2:0; the host has a moment to say its rate")
    check(wait { s.gamingState == .on } && s.hostBitrate == 0, "on after that moment; its rate is unknown")
    s.disconnect()
    check(s.gamingState == .off && s.gamingProblem == nil, "leaving the session ends the mode")
    wait { hostLock.withLock { !connected } }
}

// A host without `configure`.
do {
    let s = session("A host that doesn't list configure", to: plainAddress)
    s.setGamingMode(true)
    check(s.gamingState == .off && s.gamingProblem != nil && asked().isEmpty, "stays off, says why, sends nothing")
    print("        \(s.gamingProblem?.english ?? "")")
    leave(s)
}

// A host that ignores other decoders (the Mac host): never on, and what was asked is taken back.
do {
    let s = session("A host that ignores other decoders", as: .ignoresDecoders)
    s.setGamingMode(true)
    pump(3)
    check(s.gamingState == .turningOn, "after 3 s: still waiting, not on")
    var sawOn = false
    let ended = wait(GamingMode.patience) {
        if s.gamingState == .on { sawOn = true }
        return s.gamingState == .off
    }
    check(ended && !sawOn, "off after the host's time is up, never on")
    check(s.gamingProblem != nil && s.displayedNotice == s.gamingProblem?.localized, "says why, in the notice too")
    print("        \(s.gamingProblem?.english ?? "")")
    wait { asked().count == 2 }
    let all = asked()
    check(all.count == 2 && rate(all[1]) == 0 && names(all[1]) == "hevc444,av1,hevc" && s.bitrateLimit == 0,
          "the ceiling is given back and the first decoders are offered again")
    check(s.stats.chroma == "4:4:4", "the picture stayed 4:4:4")
    leave(s)
}

// A host that encodes above the ceiling.
do {
    let s = session("A host that encodes above the ceiling", as: .aboveCeiling)
    s.setGamingMode(true)
    check(wait { s.stats.chroma == "4:2:0" }, "the picture is 4:2:0")
    pump(GamingMode.settle + 1)
    check(s.gamingState == .turningOn && s.hostBitrate == 150 * mbit, "the host says 150 Mbit/s: not on")
    var sawOn = false
    let ended = wait(GamingMode.patience + 1) {
        if s.gamingState == .on { sawOn = true }
        return s.gamingState == .off
    }
    check(ended && !sawOn && s.gamingProblem != nil, "off when its time is up, never on, says why")
    print("        \(s.gamingProblem?.english ?? "")")
    check(wait { names(asked().last ?? [:]) == "hevc444,av1,hevc" } && wait { s.stats.chroma == "4:4:4" }, "the first decoders are offered again, 4:4:4 is back")
    leave(s)
}

// A host that leaves the ceiling while the mode is on.
do {
    let s = session("A host that goes above the ceiling while it is on")
    s.setGamingMode(true)
    check(wait { s.gamingState == .on } && s.hostBitrate == 80 * mbit, "on at 80 Mbit/s")
    hostLock.withLock {
        behaviour = .aboveCeiling
        statusDue = true
    }
    check(wait { s.hostBitrate == 150 * mbit } && s.gamingState == .on, "it says 150 Mbit/s: it has its time")
    check(wait(GamingMode.patience + 1) { s.gamingState == .off } && s.gamingProblem != nil, "off when that is up, says why")
    print("        \(s.gamingProblem?.english ?? "")")
    check(wait { names(asked().last ?? [:]) == "hevc444,av1,hevc" } && rate(asked().last ?? [:]) == 0, "what was there before is asked for again")
    leave(s)
}

service.invalidate()
rm_host_stop(host)
rm_host_stop(plainHost)
try? FileManager.default.removeItem(atPath: scratch)
print(failures == 0 ? "\ngaming-session: all passed" : "\ngaming-session: \(failures) failed")
exit(failures == 0 ? 0 : 1)
