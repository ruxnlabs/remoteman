// remoteman-host: the Mac as a remoteman host, a menu-bar app. Opened by hand it shares this
// Mac unless sharing was paused, and its menu-bar item has the rest. To run it by itself:
//   open -n remoteman-host.app --args [--listen 0.0.0.0:7791] [--name NAME] [--pair yes]
//        [--state DIR] [--main yes] [--capture x420|l10r|420v] [--in-flight N] [--bitrate BITS_PER_SECOND]
//        [--test-window yes]
// and read ~/Library/Logs/remoteman-host.log. Every option takes a value. It needs Screen
// Recording (to capture) and Accessibility (to put input in), granted to "remoteman-host" in
// System Settings. `pkill -TERM remoteman-host` (or Ctrl-C when run from a shell) leaves cleanly.
import AppKit
import Foundation
import RemotemanCore

setvbuf(stdout, nil, _IOLBF, 0)

var options = MacHost.Options()
let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
    .appendingPathComponent("remoteman-host", isDirectory: true)
options.stateDir = support.path

// Any of the options below makes this an unattended run: sharing starts at once, the system
// asks for missing permissions, and a failure to start ends the app.
var unattended = false
var installCamera = false
var probeDisplay = false
var testPanel = false
var testPanelDelay = 2.0
var testUnlock = false
var installMicrophone = false
var showSettings: String?
var installLogin: Bool?
var args = Array(CommandLine.arguments.dropFirst())
var cliRelay = RelayConfig()
while !args.isEmpty {
    let a = args.removeFirst()
    func value() -> String { args.isEmpty ? "" : args.removeFirst() }
    func yes() -> Bool { ["yes", "1", "true"].contains(value()) }
    // Asking macOS to install the camera is something the owner does by hand; it starts nothing else.
    if a == "--test-panel" {
        // yes, or a number of seconds to wait first (to show the panel during a session).
        let v = value()
        testPanel = ["yes", "1", "true"].contains(v) || Double(v) != nil
        testPanelDelay = Double(v).map { max($0, 2) } ?? 2
        continue
    }
    if a == "--test-unlock" {
        // Unlock the Mac as for a paired device that connects, without one: the routine can
        // be tried on a locked screen from a shell (`open -n remoteman-host.app --args --test-unlock yes`).
        testUnlock = yes()
        continue
    }
    if a == "--settings" {
        // Open the window at once (the app is otherwise only a menu-bar icon): yes, or the page
        // to open it at (sharing, devices, about).
        let v = value()
        showSettings = ["yes", "1", "true"].contains(v) ? "" : (["sharing", "devices", "about"].contains(v) ? v : nil)
        continue
    }
    if a == "--probe-display" {
        probeDisplay = yes()
        continue
    }
    if a == "--install-microphone" {
        installMicrophone = yes()
        continue
    }
    if a == "--install-login" {
        // "yes" installs the login window agent, "remove" takes it away.
        installLogin = value() != "remove"
        continue
    }
    if a == "--install-camera" {
        installCamera = yes()
        continue
    }
    if a == "--update-check" || a == "--update-install" {
        continue
    }
    if a.hasPrefix("--") { unattended = true }
    switch a {
    case "--listen": options.listen = value()
    case "--relay": cliRelay.addr = value()
    case "--relay-tls": cliRelay.tlsAddr = value()
    case "--relay-tls-fp": cliRelay.tlsCertFp = value()
    case "--relay-token": cliRelay.token = value()
    case "--name": options.name = value()
    case "--state": options.stateDir = value()
    case "--pair": options.pair = yes()
    case "--main": options.makeMain = yes()
    case "--capture": options.capture = value()
    case "--bitrate": options.bitrate = Int(value()) ?? 0
    case "--test-window": options.testWindow = yes()
    case "--keep-last": HostEncoder.keepsLast = yes()
    case "--test-bright": TestWindow.bright = yes()
    case "--test-noise": TestWindow.noise = yes()
    case "--test-bright-level": TestWindow.level = CGFloat(Double(value()) ?? 4)
    case "--test-pen": options.testPen = yes()
    case "--refine": options.refine = yes()
    case "--dump-source": _ = value()
    case "--refine-factor": HostEncoder.refineFactor = Int(value()) ?? 8
    case "--follow-loss": options.followLoss = yes()
    case "--test-bursts":
        // yes: 0.4 s moving in every 1.5 s; a number: that many seconds moving, then as many still.
        let v = value()
        if let n = Double(v), n > 0 {
            TestWindow.bursts = true
            TestWindow.burstOn = n
            TestWindow.burstPeriod = 2 * n
        } else {
            TestWindow.bursts = v == "yes" || v == "true"
        }
    case "--encoder": HostEncoder.testMode = value()
    case "--pace": options.pace = yes()
    case "--adapt": options.adapt = yes()
    // Read in MacHost (a locked Mac is not unlocked for the device); listed so it isn't called unknown.
    case "--no-unlock": _ = value()
    case "--log": _ = value()
    case "--dump": _ = value()
    case "--whole-every": HostEncoder.wholeEvery = Int(value()) ?? 2000
    case "--in-flight": options.inFlight = Int(value()) ?? 2
    // For tests: so many seconds after a device connects, drop it or stop trusting it.
    case "--sound": options.sound = yes()
    case "--keep-speakers": options.silenceSpeakers = !yes()
    // What paired devices may do: --allow clipboard,files
    case "--allow":
        let list = value().split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }
        options.allowClipboard = list.contains("clipboard")
        options.allowFiles = list.contains("files")
    case "--advertise": options.advertise = yes()
    case "--own-screen": options.ownScreen = yes()
    case "--ten-bit": options.tenBit = yes()
    case "--sdr-depth": options.sdrDepth = value() == "10" ? 10 : 8
    case "--hdr": options.hdr = yes()
    case "--login-window":
        // Started by launchd in the login window's session: picture and input only.
        options.loginWindow = yes()
        options.sound = false
        options.allowClipboard = false
        options.allowFiles = false
        options.advertise = false
        options.pair = false
    case "--confirm": options.confirm = yes()
    case "--test-decide": options.testDecide = Double(value())
    case "--test-tone": options.testTone = yes()
    // For tests: so many seconds after a device connects, allow the clipboard and files; 4 s later, take them away.
    case "--test-allow": options.testAllow = Double(value())
    case "--test-drop": options.testDrop = Double(value())
    // What happens when a second device connects while one is on: takeover, watch or control.
    case "--second-device": options.secondDevice = ["takeover": 0, "watch": 1, "control": 2][value()] ?? 0
    case "--second-factor-test": options.secondFactorTest = yes()
    case "--test-view-only": options.testViewOnly = yes()
    case "--log-connections": options.logConnections = yes()
    case "--test-revoke": options.testRevoke = Double(value())
    default:
        // AppKit passes arguments of its own (-NSDocumentRevisionsDebugMode and the like).
        if a.hasPrefix("--") { hostLog("host: unknown option \(a)") }
    }
}
if cliRelay.isConfigured { options.relay = cliRelay.normalized() }
try? FileManager.default.createDirectory(atPath: options.stateDir, withIntermediateDirectories: true)

if options.loginWindow {
    hostLog("host: started for the login window (uid \(getuid())); Screen Recording \(CGPreflightScreenCaptureAccess() ? "granted" : "not reported as granted"), Accessibility \(AXIsProcessTrusted() ? "granted" : "not reported as granted")")
} else if unattended {
    if !CGPreflightScreenCaptureAccess() {
        hostLog("host: no Screen Recording permission yet; clients are refused until it is granted. If macOS doesn't ask, turn on remoteman-host in System Settings > Privacy & Security > Screen & System Audio Recording.")
        CGRequestScreenCaptureAccess()
    } else {
        hostLog("host: Screen Recording permission: granted")
    }
    if AXIsProcessTrusted() { hostLog("host: Accessibility permission: granted") }
    // Asks with the system's own prompt the first time, and points at System Settings after that.
    if !AXIsProcessTrustedWithOptions([kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary) {
        hostLog("host: no Accessibility permission: the picture will work, input will not. Turn on remoteman-host in System Settings > Privacy & Security > Accessibility.")
    }
} else {
    // Opened by hand: the first-run window and Settings say what is missing; nothing is asked unbidden.
    hostLog("host: Screen Recording permission: \(CGPreflightScreenCaptureAccess() ? "granted" : "not granted"), Accessibility permission: \(AXIsProcessTrusted() ? "granted" : "not granted")")
}

// Sharing starts once the app has launched (HostAppDelegate.launched, HostController.launch).
// Nothing before rm_host_window_run below may make the NSApplication: GPUI makes it, its own.
let controller = HostController(options: options, unattended: unattended)
let delegate = HostAppDelegate(controller: controller)
if let page = showSettings { DispatchQueue.main.asyncAfter(deadline: .now() + 1) { HostWindow.show(page.isEmpty ? nil : page) } }
if testPanel { DispatchQueue.main.asyncAfter(deadline: .now() + testPanelDelay) { delegate.testPanel() } }
if probeDisplay { DispatchQueue.main.asyncAfter(deadline: .now() + 1) { DisplayProbe.run() } }
if testUnlock {
    DispatchQueue.global().asyncAfter(deadline: .now() + 2) {
        guard Unattended.screenLocked else { return hostLog("host: test unlock: the screen isn't locked; nothing tried") }
        let began = Date()
        let why = Unattended.submit()
        hostLog("host: test unlock: \(why.map { "couldn't: \($0)" } ?? "unlocked") (\(String(format: "%.1f", Date().timeIntervalSince(began))) s)")
    }
}
if installMicrophone {
    DispatchQueue.main.asyncAfter(deadline: .now() + 1) {
        hostLog("microphone: asking for the password to install remoteman Microphone")
        controller.installMicrophone()
        hostLog("microphone: \(controller.microphoneNote.isEmpty ? "cancelled" : controller.microphoneNote)")
    }
}
if let installLogin {
    DispatchQueue.main.asyncAfter(deadline: .now() + 1) {
        hostLog("host: asking for the password to \(installLogin ? "install" : "remove") the login window agent")
        controller.installLoginWindow(installLogin)
        hostLog("host: login window agent: \(controller.loginNote.isEmpty ? "cancelled" : controller.loginNote)")
    }
}
if installCamera {
    DispatchQueue.main.asyncAfter(deadline: .now() + 1) {
        hostLog("camera: asking macOS to install remoteman Camera")
        controller.installCamera()
    }
}

// Ctrl-C or a kill: take the display away and say goodbye before going.
var signals: [DispatchSourceSignal] = []
for sig in [SIGINT, SIGTERM] {
    signal(sig, SIG_IGN)
    let s = DispatchSource.makeSignalSource(signal: sig, queue: .main)
    s.setEventHandler {
        hostLog("host: stopping")
        controller.shutdown()
        exit(0)
    }
    s.resume()
    signals.append(s)
}

// GPUI runs the app, for the host's window (crates/remoteman-host-mac, HostWindow.swift): an
// accessory app, with no Dock icon. It returns when the app quits.
rm_host_window_run({ _ in delegate.launched() }, nil)
