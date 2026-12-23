// The host's window: the same as on Windows and Linux (crates/remoteman-host-ui), drawn by GPUI in
// crates/remoteman-host-mac, which this app links with the Rust host core. GPUI runs the app
// (main.swift hands it the run loop); the window reads the host here as JSON, and what the owner
// does in it comes back here as JSON, handled on the main queue after the window's call returns.
import AppKit
import Combine
import RemotemanCore

enum HostWindow {
    private static var controller: HostController?
    private static var sinks: Set<AnyCancellable> = []
    private static var redrawing = false
    /// The pairing code as a picture, and the link it was made from.
    private static var qr: (link: String, path: String)?

    /// The window reads `controller` from now on.
    static func connect(_ controller: HostController) {
        self.controller = controller
        rm_host_window_connect(
            { HostWindow.snapshot() },
            { raw in
                guard let raw else { return }
                let text = String(cString: raw)
                DispatchQueue.main.async { HostWindow.handle(text) }
            })
        // Drawn again when the host changes (and each second, with the controller's clock).
        controller.objectWillChange.sink { _ in HostWindow.changed() }.store(in: &sinks)
        controller.$devices.removeDuplicates().sink { _ in
            DispatchQueue.main.async { HostWindow.controller?.refreshDevices() }
        }.store(in: &sinks)
    }

    /// Opens the window, or brings it forward, at a page: "sharing", "devices" or "about".
    static func show(_ page: String? = nil) {
        controller?.refreshDevices()
        if let page { page.withCString { rm_host_window_show($0) } } else { rm_host_window_show(nil) }
    }

    /// After the change is made: `objectWillChange` is sent before it.
    private static func changed() {
        guard !redrawing, rm_host_window_open() else { return }
        redrawing = true
        DispatchQueue.main.async {
            redrawing = false
            rm_host_window_changed()
        }
    }

    // MARK: What the window reads

    private static func snapshot() -> UnsafeMutablePointer<CChar>? {
        guard let c = controller else { return nil }
        var s: [String: Any] = [
            "name": c.name,
            "version": Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "",
            "sharing": c.sharing,
            "megabitsNow": c.bitsPerSecond > 0 ? max(1, c.bitsPerSecond / 1_000_000) : 0,
            "pairing": c.pairing,
            "pairedJustNow": c.pairedJustNow,
            "clipboard": c.allowClipboard,
            "files": c.allowFiles,
            "advertise": c.advertise,
            "speakers": c.silenceSpeakers,
            "lockOnLeave": c.lockOnLeave,
            "secondDevice": c.secondDevice,
            "notify": c.notifyOnConnect,
            "notifyNote": c.notifyNote,
            "placements": (0..<3).map { c.allowedPlacements.contains($0) },
            "defaultPlacement": c.defaultPlacement,
            "megabits": c.ownMegabits,
            "tenBit": c.tenBit,
            "has444": HostEncoder.has444,
            "microphone": ["installed": c.microphoneInstalled, "note": c.microphoneNote],
            "camera": ["installed": c.cameraInstalled, "note": c.cameraNote],
            "openAtLogin": c.openAtLogin,
            "openAtLoginNote": c.openAtLoginNote,
            "unattended": c.unattendedOn,
            "unattendedStale": c.unattendedStale,
            "unattendedNote": c.unattendedNote,
            "loginWindow": c.loginWindowOn,
            "screenRecording": c.screenRecording,
            "accessibility": c.accessibility,
            "screenRecordingAsked": c.screenRecordingAsked,
            "connections": c.connections.map { [title($0), describe($0)] },
            "address": c.addressToEnter,
            "addresses": c.addresses.map { c.port == "7791" || c.port.isEmpty ? $0 : "\($0):\(c.port)" },
            "fingerprint": c.fingerprint,
            "port": c.port,
            "relay": {
                var r: [String: Any] = [
                    "configured": c.relayConfig.isConfigured,
                    "addr": c.relayConfig.addr,
                    "tls_addr": c.relayConfig.tlsAddr ?? "",
                    "tls_cert_fp": c.relayConfig.tlsCertFp ?? "",
                    "state": c.relayStatus.state,
                    "client_path": c.relayStatus.clientPath,
                ]
                if let obs = c.relayStatus.observed { r["observed"] = obs }
                if let err = c.relayStatus.error { r["error"] = err }
                return r
            }(),
            "devices": c.devices.map { d -> [String: Any] in
                let p = c.permissions[d.fingerprint] ?? MacHost.Permissions()
                return [
                    "name": d.name, "fingerprint": d.fingerprint, "connected": d.connected,
                    "input": p.input, "clipboard": p.clipboard, "files": p.files, "sound": p.sound, "mic": p.mic, "camera": p.camera,
                ]
            },
        ]
        if let e = c.startError { s["startError"] = e }
        if let k = c.client {
            s["client"] = [
                "name": k.name, "seconds": max(0, Int(c.now.timeIntervalSince(k.since))),
                "width": k.width, "height": k.height, "refresh": k.refresh, "placement": k.placement,
            ]
        }
        if let end = c.pairingEnds { s["pairingLeft"] = max(0, Int(end.timeIntervalSince(c.now).rounded(.up))) }
        if let p = c.pendingDevice {
            s["pending"] = ["name": p.name, "fingerprint": p.fingerprint, "code": p.code, "seconds": p.seconds]
        }
        if c.pairing, let path = qrPicture(c.pairLink) { s["qr"] = path }
        s["update"] = buildUpdateState(c)
        guard let data = try? JSONSerialization.data(withJSONObject: s), let text = String(data: data, encoding: .utf8) else { return nil }
        return strdup(text)
    }

    private static func buildUpdateState(_ c: HostController) -> [String: Any] {
        let u = c.updater
        let updated: Bool
        if case .notYet = u.state, u.updatedFrom != nil { updated = true } else { updated = false }
        let stateKey = updated ? "updated" : u.state.key
        var words: String
        if updated, let from = u.updatedFrom {
            words = "Updated from \(from.description) to \(u.this.description)."
        } else {
            words = u.state.words(this: u.this, appName: u.product.displayName)
        }
        if let when = u.lastLooked {
            words += " Looked " + when.formatted(date: .omitted, time: .shortened) + "."
        }
        let why = u.whyCantInstall ?? ""
        var out: [String: Any] = [
            "version": u.this.description,
            "mode": c.unattended ? "off" : (Updater.installs ? "install" : (Updater.looks ? "check" : "off")),
            "said": c.unattended,
            "state": stateKey,
            "words": words,
            "canInstall": why.isEmpty,
            "whyNot": why,
        ]
        if let newer = u.state.newer ?? (u.installFailed ? u.offered : nil) {
            out["newer"] = newer.description
        }
        return out
    }

    /// "iPad connected", "iPad was turned away".
    private static func title(_ c: [String: Any]) -> String {
        let name = c["name"] as? String ?? "A device"
        switch c["event"] as? String ?? "" {
        case "left": return "\(name) disconnected"
        case "refused": return "\(name) was turned away"
        case let event: return "\(name) \(event)"
        }
    }

    /// "19 Nov 2026 at 10:15, 1.2.3.4:5, 12 s, the reason".
    private static func describe(_ c: [String: Any]) -> String {
        var parts: [String] = []
        if let t = c["time"] as? String, let d = ISO8601DateFormatter().date(from: t) {
            parts.append(d.formatted(date: .abbreviated, time: .shortened))
        }
        if let a = c["address"] as? String, !a.isEmpty { parts.append(a) }
        if let s = c["duration"] as? Int { parts.append(s >= 60 ? "\(s / 60) min \(s % 60) s" : "\(s) s") }
        if let r = c["reason"] as? String, !r.isEmpty { parts.append(r) }
        return parts.joined(separator: ", ")
    }

    /// The pairing code as a PNG, made once for each link (the window keeps pictures by path).
    private static func qrPicture(_ link: String) -> String? {
        guard !link.isEmpty else { return nil }
        if let qr, qr.link == link { return qr.path }
        guard let png = QRCode.png(link) else { return nil }
        let path = FileManager.default.temporaryDirectory
            .appendingPathComponent("remoteman-host-pairing-\(UUID().uuidString).png").path
        guard FileManager.default.createFile(atPath: path, contents: png) else { return nil }
        if let old = qr { try? FileManager.default.removeItem(atPath: old.path) }
        qr = (link, path)
        return path
    }

    // MARK: What the owner did

    private static func handle(_ text: String) {
        guard let c = controller,
            let m = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any],
            let what = m["do"] as? String
        else { return }
        let on = m["on"] as? Bool ?? false
        let value = m["value"] as? Int ?? 0
        switch what {
        case "share": c.setSharing(on)
        case "pair": if on { c.beginPairing() } else { c.endPairing() }
        case "disconnect": c.disconnectClient()
        case "decide": c.decide(m["yes"] as? Bool ?? false)
        case "revoke":
            if let d = c.devices.first(where: { $0.fingerprint == m["fingerprint"] as? String }) { c.revoke(d) }
        case "clipboard": c.setAllowed(clipboard: on)
        case "files": c.setAllowed(files: on)
        case "secondDevice": c.setSecondDevice(value)
        case "lockOnLeave": c.setLockOnLeave(on)
        case "speakers": c.setSilenceSpeakers(on)
        case "notify": c.setNotifyOnConnect(on)
        case "permit":
            guard let fp = m["fingerprint"] as? String else { return }
            var p = c.permissions[fp] ?? MacHost.Permissions()
            switch m["what"] as? String {
            case "view-only": p.input = !on
            case "clipboard": p.clipboard = on
            case "files": p.files = on
            case "sound": p.sound = on
            case "mic": p.mic = on
            case "camera": p.camera = on
            default: return
            }
            c.setPermissions(p, for: fp)
        case "openAtLogin": c.setOpenAtLogin(on)
        case "advertise": c.setAdvertise(on)
        case "placement": c.setPlacement(m["place"] as? Int ?? 0, allowed: on)
        case "defaultPlacement": c.setDefaultPlacement(value)
        case "megabits": c.setOwnMegabits(value)
        case "tenBit": c.setTenBit(on)
        case "microphone": c.installMicrophone()
        case "camera": c.installCamera()
        case "unattendedOn": askForPassword(c)
        case "unattendedOff": c.setUnattended(password: nil)
        case "loginWindow": c.setUnattendedLoginWindow(on)
        case "screenRecording": c.openScreenRecordingSettings()
        case "accessibility": c.openAccessibilitySettings()
        case "reopen": c.reopen()
        case "copyFingerprint":
            let fp = c.fingerprint
            if !fp.isEmpty {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(fp, forType: .string)
            }
        case "editRelay":
            HostRelay.editDialog(current: c.relayConfig) { c.setRelay($0) }
        case "setRelay":
            c.setRelay(RelayConfig.fromJson(m))
        case "clearRelay":
            c.clearRelay()
        case "checkUpdates":
            c.checkUpdates()
        case "autoUpdate":
            c.setAutoUpdate(on)
        case "installUpdate":
            c.installUpdate(anyway: m["anyway"] as? Bool ?? false)
        default: hostLog("host: the window asked for \(what), which this host doesn't know")
        }
        rm_host_window_changed()
    }

    /// The login password for unlocking, in macOS's own secure field: it never reaches the window.
    private static func askForPassword(_ c: HostController) {
        let alert = NSAlert()
        alert.messageText = "Unlock this Mac for paired devices?"
        alert.informativeText = "Enter this Mac's login password. It stays on this Mac: in your keychain for the lock screen. It is used only when a device you have paired connects, and anyone holding one can then get into this Mac, so revoke a device you lose."
        let field = NSSecureTextField(frame: NSRect(x: 0, y: 0, width: 260, height: 24))
        field.placeholderString = "Mac password"
        alert.accessoryView = field
        alert.addButton(withTitle: "Turn On")
        alert.addButton(withTitle: "Cancel")
        alert.window.initialFirstResponder = field
        NSApp.activate(ignoringOtherApps: true)
        guard alert.runModal() == .alertFirstButtonReturn, !field.stringValue.isEmpty else { return }
        c.setUnattended(password: field.stringValue)
        field.stringValue = ""
    }
}
