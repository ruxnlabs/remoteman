// swiftc tools/live-check.swift -o ../live-check; live-check mark|window|key CODE [cmd|shift]|run-dialog|move X Y|click X Y|ocr PNG|menu-item TITLE [press]
import AppKit
import Vision

let args = Array(CommandLine.arguments.dropFirst())
if args == ["mark"] {
    print(String(format: "remoteman: cursor mark t_s=%.6f", Double(DispatchTime.now().uptimeNanoseconds) / 1e9))
    exit(0)
}
let computer = ProcessInfo.processInfo.environment["RM_TEST_COMPUTER"]
let viewer = ProcessInfo.processInfo.environment["RM_TEST_VIEWER"] == "viewer"
if args.first == "ocr", args.count == 2 {
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.usesLanguageCorrection = false
    try VNImageRequestHandler(url: URL(fileURLWithPath: args[1])).perform([request])
    let terms = ["ausführen", "cancel", "abbrechen", "open:", "öffnen", "gpuitest", "mouse and keyboard",
                 "connecting", "view only", "disconnect", "access", "failed", "refused",
                 "authenti", "anmelden", "sign in"]
    for row in request.results ?? [] {
        guard let s = row.topCandidates(1).first?.string, viewer || computer.map({ s.localizedCaseInsensitiveContains($0) }) == true || terms.contains(where: s.lowercased().contains) else { continue }
        let box = row.boundingBox
        print(String(format: "%.4f %.4f", box.midX, 1-box.midY), s)
    }
    exit(0)
}

let installed = ProcessInfo.processInfo.environment["RM_TEST_VIEWER"] == "swift"
let expectedPID = ProcessInfo.processInfo.environment["RM_TEST_PID"].flatMap(Int32.init)
let bundle = viewer ? "local.remoteman.gpui.viewer" : installed ? "com.xnixy.remoteman.viewer" : "local.remoteman.gpui.live"
guard viewer || computer != nil else { fputs("Set RM_TEST_COMPUTER to the saved computer name.\n", stderr); exit(2) }
let title = installed ? (computer ?? "") : "\(computer ?? "") · GPUI Live"
guard let app = NSRunningApplication.runningApplications(withBundleIdentifier: bundle).first(where: {
          (!installed || $0.bundleURL?.path == "/Applications/remoteman.app") &&
          (expectedPID == nil || $0.processIdentifier == expectedPID)
      }),
      let list = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as? [[String:Any]],
      let w = list.first(where: { row in
          guard row[kCGWindowOwnerPID as String] as? Int32 == app.processIdentifier,
                let name = row[kCGWindowName as String] as? String else { return false }
          if viewer {
              if let title = ProcessInfo.processInfo.environment["RM_TEST_WINDOW_TITLE"] { return name == title }
              return name.hasSuffix("Remoteman Viewer")
          }
          return name == title || (installed && name.hasPrefix(title + " – Attached"))
      }),
      let r = w[kCGWindowBounds as String] as? NSDictionary,
      let bounds = CGRect(dictionaryRepresentation: r),
      let id = w[kCGWindowNumber as String] as? Int else { exit(2) }

if args == ["window"] { print(id, bounds, "front", app.isActive); exit(0) }
guard app.isActive else { fputs("Test window is not frontmost\n", stderr); exit(3) }
if args == ["menu-open"] || (args.first == "menu-item" && (args.count == 2 || (args.count == 3 && args[2] == "press"))) {
    // AppKit popup menus are separate windows. Restrict lookup and activation to
    // the same viewer instance as the main window, including on other displays.
    let level = Int(CGWindowLevelForKey(.popUpMenuWindow))
    for row in list where row[kCGWindowOwnerPID as String] as? Int32 == app.processIdentifier
        && row[kCGWindowLayer as String] as? Int == level {
        if args == ["menu-open"] { exit(0) }
        guard let b = row[kCGWindowBounds as String] as? NSDictionary,
              let rect = CGRect(dictionaryRepresentation: b) else { continue }
        for y in stride(from: rect.minY + 2, to: rect.maxY, by: 4) {
            var element: AXUIElement?
            var pid: pid_t = -1
            var title: CFTypeRef?
            var role: CFTypeRef?
            guard AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(rect.midX), Float(y), &element) == .success,
                  let element, AXUIElementGetPid(element, &pid) == .success, pid == app.processIdentifier,
                  AXUIElementCopyAttributeValue(element, kAXRoleAttribute as CFString, &role) == .success,
                  role as? String == kAXMenuItemRole,
                  AXUIElementCopyAttributeValue(element, kAXTitleAttribute as CFString, &title) == .success,
                  title as? String == args[1] else { continue }
            if args.count == 3, AXUIElementPerformAction(element, kAXPressAction as CFString) != .success { exit(4) }
            print(args[1])
            exit(0)
        }
    }
    exit(2)
}
func key(_ code: UInt16, _ down: Bool, _ flags: CGEventFlags = []) {
    let e = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down)!
    e.flags = flags
    e.postToPid(app.processIdentifier)
    usleep(65000)
}
if args == ["run-dialog"] {
    // Use the physical key that this Mac's saved layout maps to Windows.
    let prefs = UserDefaults(suiteName: "com.xnixy.remoteman.viewer")!
    let store = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/remoteman/computers.json")
    let hosts = try JSONSerialization.jsonObject(with: Data(contentsOf: store)) as? [[String:Any]]
    guard let computer, var address = hosts?.first(where: { $0["name"] as? String == computer })?["address"] as? String else { exit(4) }
    if !address.contains(":") { address += ":7791" }
    let pc = prefs.bool(forKey: "keyboard.windows." + address)
    let ctrl = prefs.string(forKey: "input.controlSends") == "super"
    guard pc || ctrl || prefs.string(forKey: "input.commandSends") != "ctrl" else { exit(4) }
    let code: UInt16 = pc ? 58 : ctrl ? 59 : 55
    let flags: CGEventFlags = pc ? [.maskAlternate, CGEventFlags(rawValue:0x20)]
        : ctrl ? [.maskControl, CGEventFlags(rawValue:1)] : [.maskCommand, CGEventFlags(rawValue:8)]
    key(code, true, flags); key(15, true, flags); key(15, false, flags); key(code, false)
} else if args == ["select-line"] {
    let shift: CGEventFlags = [.maskShift, CGEventFlags(rawValue: 2)]
    key(56, true, shift); key(115, true, shift); key(115, false, shift); key(56, false)
} else if (args.count == 2 || (args.count == 3 && ["cmd", "shift"].contains(args[2]))), args[0] == "key", let code = UInt16(args[1]) {
    let shift = args.last == "shift"
    let flags: CGEventFlags = shift ? [.maskShift, CGEventFlags(rawValue: 2)] : args.count == 3 ? .maskCommand : []
    if shift { key(56, true, flags) }
    key(code, true, flags); key(code, false, flags)
    if shift { key(56, false) }
} else if args.count == 3, ["click", "move", "timed-click"].contains(args[0]),
          let x = Double(args[1]), let y = Double(args[2]), (0...1).contains(x), (0...1).contains(y) {
    let p = CGPoint(x:bounds.minX+x*bounds.width, y:bounds.minY+y*bounds.height)
    let events: [CGEventType] = args[0] == "timed-click" ? [.leftMouseDown, .leftMouseUp]
        : args[0] == "click" ? [.mouseMoved, .leftMouseDown, .leftMouseUp] : [.mouseMoved]
    for type in events {
        let e = CGEvent(mouseEventSource: nil, mouseType:type, mouseCursorPosition:p, mouseButton:.left)!
        var hit: AXUIElement?
        var hitPID: pid_t = -1
        guard app.isActive,
              AXUIElementCopyElementAtPosition(AXUIElementCreateSystemWide(), Float(p.x), Float(p.y), &hit) == .success,
              let hit, AXUIElementGetPid(hit, &hitPID) == .success, hitPID == app.processIdentifier else { exit(3) }
        e.setIntegerValueField(.mouseEventClickState, value:1)
        let stamp = DispatchTime.now().uptimeNanoseconds
        e.timestamp = stamp
        e.post(tap: .cghidEventTap)
        if args[0] == "timed-click" { print(stamp) }
        usleep(80000)
    }
} else { exit(64) }
