// Run from the repository root with tools/test-macos-gaming.sh.
import Foundation

private final class Session: GamingSession {
    var initialDecoders = ["hevc444", "av1", "hevc"]
    var primaryChroma: Int? = 444
    var hostBitrate = 0
    var bitrateLimit = 0
    var accepts = true
    var requests: [(decoders: [[String: Any]]?, limit: Int?)] = []

    func configurePicture(decoders: [[String: Any]]?, temporaryLimit: Int?) -> Bool {
        guard accepts else { return false }
        requests.append((decoders, temporaryLimit))
        bitrateLimit = temporaryLimit ?? 0
        return true
    }

    var modes: [String]? {
        requests.last?.decoders?.map {
            let codec = $0["codec"] as? String ?? ""
            let chroma = $0["chroma"] as? String ?? ""
            let depth = $0["depth"] as? Int ?? 0
            return "\(codec)/\(chroma)/\(depth)"
        }
    }
}

private var checks = 0
private func check(_ ok: Bool, _ why: String, line: Int = #line) {
    guard ok else { fatalError("line \(line): \(why)") }
    checks += 1
}

let original = ["hevc/444/10", "av1/420/10", "hevc/420/10"]
do {
    let host = Session()
    var mode = GamingMode()
    check(mode.toggle(host, now: 0) == nil && mode.state == .turningOn, "wait for the host")
    check(host.modes == ["hevc/420/10", "av1/420/10"] && host.requests.last?.limit == 80_000_000, "HEVC first")
    host.hostBitrate = 75_000_000
    mode.bitrateReported()
    check(mode.update(host, now: 0.1) == nil && mode.state == .turningOn, "bitrate alone is insufficient")
    host.primaryChroma = 420
    check(mode.update(host, now: 1) == nil && mode.state == .on, "format and rate confirmed")
    host.accepts = false
    check(mode.toggle(host, now: 2) != nil && mode.state == .on, "failed send keeps the mode on")
    host.accepts = true
    check(mode.toggle(host, now: 3) == nil && mode.state == .turningOff, "restore requested")
    check(host.modes == original && host.requests.last?.limit == nil, "restore the exact hello order")
    check(mode.update(host, now: 13) != nil && mode.state == .off && mode.pendingRestore, "timeout keeps the unconfirmed restore")
    check(mode.toggle(host, now: 14) == nil && host.modes == nil, "still 4:2:0, no unnecessary restart")
    check(mode.update(host, now: 16) == nil && mode.state == .on, "silent host")
    check(mode.toggle(host, now: 17) == nil && host.modes == original, "retry the original offer after timeout")
    host.primaryChroma = 444
    check(mode.update(host, now: 18) == nil && mode.state == .off && !mode.pendingRestore, "restored on confirmation")
}

do {
    let host = Session()
    var mode = GamingMode()
    host.primaryChroma = 420
    check(mode.toggle(host, now: 0) == nil && host.modes == nil, "already 4:2:0")
    check(mode.update(host, now: 1) == nil && mode.state == .turningOn, "allow a fresh status")
    check(mode.update(host, now: 1.5) == nil && mode.state == .on, "silence after settling")
    host.hostBitrate = 150_000_000
    check(mode.update(host, now: 2) == nil && mode.state == .on, "allow a transient high report")
    host.hostBitrate = 60_000_000
    check(mode.update(host, now: 3) == nil && mode.state == .on, "recovered")
    host.hostBitrate = 90_000_000
    check(mode.update(host, now: 12) == nil && mode.state == .on, "new grace period")
    check(mode.update(host, now: 22) != nil && mode.state == .off, "persistent excess ends mode")
    check(host.requests.count == 2 && host.modes == nil && host.requests.last?.limit == nil, "release only the ceiling")
}

do {
    let host = Session()
    var mode = GamingMode()
    host.initialDecoders = ["hevc444"]
    check(mode.toggle(host, now: 0) != nil && host.requests.isEmpty, "no suitable decoder")
    host.initialDecoders = ["hevc444", "av1", "hevc"]
    check(mode.toggle(host, now: 1) == nil, "start")
    check(mode.update(host, now: 11) != nil && mode.state == .off && host.modes == original, "ignored format rolls back")
    check(mode.toggle(host, now: 12) == nil, "start again")
    host.primaryChroma = 420
    host.hostBitrate = 100_000_000
    host.accepts = false
    check(mode.update(host, now: 22) != nil && mode.state == .restoreFailed, "retry failed rollback explicitly")
    host.accepts = true
    check(mode.toggle(host, now: 23) == nil && host.modes == original, "retry rollback")
    check(mode.update(host, now: 33) != nil && mode.pendingRestore, "unconfirmed restore")
    host.primaryChroma = 444
    check(mode.update(host, now: 34) == nil && !mode.pendingRestore, "late confirmation")
}

do {
    check(WindowFit.shouldPreserve(width: 3440, height: 1440, windowWidth: 2560, windowHeight: 1600), "preserve a wider desktop")
    check(!WindowFit.shouldPreserve(width: 1920, height: 1080, windowWidth: 1920, windowHeight: 1200), "allow growth")
    let available = CGRect(x: -1600, y: 40, width: 1600, height: 900)
    let window = CGRect(x: -700, y: 300, width: 640, height: 632)
    func fit(_ video: CGSize) -> CGRect? {
        WindowFit.frame(window: window, picture: CGSize(width: 640, height: 600), video: video,
                        visible: available, minimum: CGSize(width: 480, height: 432))
    }
    check(fit(.zero) == nil, "missing picture")
    check(fit(CGSize(width: 2400, height: 1000)) == CGRect(x: -960, y: 500, width: 960, height: 432),
          "wide desktop honors chrome, minimum height and right edge")
    check(fit(CGSize(width: 1000, height: 2000)) == CGRect(x: -700, y: 40, width: 480, height: 900),
          "tall desktop stays inside the visible frame")
}
print("Gaming Mode and fullscreen exit: \(checks) checks passed")
