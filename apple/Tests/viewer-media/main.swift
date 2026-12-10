// swiftc apple/Shared/{ViewerMediaRoute,ViewerText,Sound}.swift apple/Tests/viewer-media/main.swift -o /tmp/viewer-media && /tmp/viewer-media
// Exercises permissions and packet delivery without opening a microphone, camera, or speaker.
import Foundation

func check(_ value: Bool, _ why: String, line: Int = #line) {
    if !value { fatalError("line \(line): \(why)") }
}

// A, B and C have independent microphone/camera selections. A has a pending
// permission reply when focus leaves. The same grant is captured by the encoder.
let a = ViewerMediaRoute(), b = ViewerMediaRoute(), c = ViewerMediaRoute()
let routes = [a, b, c]
var foreground: ViewerMediaRoute?
func focus(_ next: ViewerMediaRoute?) {
    foreground?.update(eligible: false, connection: 1)
    foreground = next
    next?.update(eligible: true, connection: 1)
    check(routes.filter { $0.current(for: 1) != nil }.count <= 1, "at most one grant")
}
a.wanted = true
b.wanted = true
a.update(eligible: false, connection: 1)
check(a.current(for: 1) == nil, "background request cannot open a permission prompt")
focus(a)
let oldA = a.current(for: 1)!
var latePermission: ((Bool) -> Void)?
var captureStarts = 0
a.requestPermission(oldA, using: { latePermission = $0 }) { _ in captureStarts += 1 }
check(latePermission != nil, "focused route can request device permission")
focus(b)
a.requestPermission(oldA, using: { _ in fatalError("stale activation opened permission prompt") }) { _ in
    fatalError("stale activation started capture")
}
let oldB = b.current(for: 1)!
func checkRevoked(_ route: ViewerMediaRoute, _ old: ViewerMediaRoute.Grant) {
    check(route.current(for: old.connection) != old, "late permission completion must be ignored")
    route.whileGranted(old) { fatalError("revoked encoded sample was sent") }
}
checkRevoked(a, oldA)
focus(c)
check(c.current(for: 1) == nil, "focusing a device never enabled must keep it off")
focus(nil)
check(routes.allSatisfy { $0.current(for: 1) == nil }, "library/app deactivation has no owner")
focus(a)
let newA = a.current(for: 1)!
check(newA != oldA && a.wanted, "return to A restores only its choice, with a fresh grant")
checkRevoked(a, oldA)
checkRevoked(b, oldB)
latePermission?(true)
check(captureStarts == 0, "delayed TCC approval cannot start the previous activation")
a.requestPermission(newA, using: { reply in reply(true) }) { ok in
    if ok { captureStarts += 1 }
}
check(captureStarts == 1, "fresh activation can use granted permission")
var sends = 0
a.whileGranted(newA) { sends += 1 }
check(sends == 1, "current encoder can send")
a.wanted = false
a.update(eligible: true, connection: 1)
focus(b)
focus(a)
check(a.current(for: 1) == nil, "explicit off survives focus changes")
checkRevoked(a, newA)
focus(b)
let beforeReconnect = b.current(for: 1)!
b.update(eligible: true, connection: 2)
check(b.current(for: 2) != nil, "fresh connection gets its own grant")
checkRevoked(b, beforeReconnect)

// A send already inside the core finishes before ownership can be handed over.
let entered = DispatchSemaphore(value: 0), finishSend = DispatchSemaphore(value: 0)
let revoking = DispatchSemaphore(value: 0), revoked = DispatchSemaphore(value: 0)
let inFlight = b.current(for: 2)!
DispatchQueue.global().async {
    b.whileGranted(inFlight) {
        entered.signal()
        finishSend.wait()
    }
}
check(entered.wait(timeout: .now() + 2) == .success, "encoder entered send")
DispatchQueue.global().async {
    revoking.signal()
    b.update(eligible: false, connection: 2)
    revoked.signal()
}
check(revoking.wait(timeout: .now() + 2) == .success, "revocation started")
check(revoked.wait(timeout: .now() + 0.05) == .timedOut, "revocation waits for the send")
finishSend.signal()
check(revoked.wait(timeout: .now() + 2) == .success, "revocation finished")
checkRevoked(b, inFlight)

// The real packet receiver and format setup. Silent mode instantiates the Opus
// decoder and counters while keeping the hardware audio output closed.
SoundPlayer.silent = true
let sound = SoundPlayer()
sound.route.wanted = true
sound.route.update(eligible: true, connection: 3)
let first = sound.route.current(for: 3)!
check(sound.start(channels: 1, frameUs: 10000, grant: first) == nil && sound.running, "start focused receiver")
let opusSilence: [UInt8] = [0xF0, 0xFF, 0xFE]
func packet(_ connection: Int) {
    opusSilence.withUnsafeBytes { sound.packet($0, start: true, seq: 1, connection: connection) }
}
packet(3)
check(sound.totals.packets == 1, "current connection accepts packets")
sound.route.update(eligible: false, connection: 3)
sound.silence()
packet(3)
check(sound.totals.packets == 1, "inactive receiver drops packets before asynchronous stop")
sound.stop()
sound.route.update(eligible: true, connection: 4)
let second = sound.route.current(for: 4)!
_ = sound.start(channels: 1, frameUs: 10000, grant: first)
check(!sound.running, "stale format cannot restart receiver")
_ = sound.start(channels: 1, frameUs: 10000, grant: second)
packet(3)
check(sound.totals.packets == 0, "old connection packets dropped")
packet(4)
check(sound.totals.packets == 1, "fresh connection plays")
_ = sound.start(channels: 1, frameUs: 10000, grant: first)
check(sound.totals.packets == 1, "late format cannot reset current receiver")
sound.stop()
print("Viewer media focus regressions passed")
