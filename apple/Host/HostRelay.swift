// Mac host helpers for WAN relay FFI startup, status polling, CLI flags, and persistence.
import AppKit
import Foundation
import RemotemanCore

enum HostRelay {
    static let defaultsPrefix = "hostWanRelay"

    static func load() -> RelayConfig {
        RelayConfig.load(prefix: defaultsPrefix)
    }

    static func save(_ cfg: RelayConfig) {
        cfg.save(prefix: defaultsPrefix)
    }

    static func clear() {
        RelayConfig().save(prefix: defaultsPrefix)
    }

    /// Parse `--relay`, `--relay-tls`, `--relay-tls-fp`, `--relay-token` if present in argv.
    static func startHost(
        listen: String, stateDir: String, name: String, features: String, pair: Bool,
        relay: RelayConfig?, callbacks: rm_host_callbacks, err: inout [CChar]
    ) -> OpaquePointer? {
        let opts = relay?.isConfigured == true ? relay!.ffiOptionsString() : nil
        return rm_host_start_with_options(
            listen, stateDir, name, "macos", features, pair ? 1 : 0, opts, callbacks, &err, err.count)
    }

    static func status(host: OpaquePointer?) -> HostRelayStatus {
        guard let host else { return HostRelayStatus() }
        var buf = [CChar](repeating: 0, count: 1024)
        let n = rm_host_relay_status_json(host, &buf, buf.count)
        guard n > 0 else { return HostRelayStatus() }
        let json = String(cString: buf)
        return (try? JSONDecoder().decode(HostRelayStatus.self, from: Data(json.utf8))) ?? HostRelayStatus()
    }

    static func editDialog(current: RelayConfig, onSave: @escaping (RelayConfig) -> Void) {
        let alert = NSAlert()
        alert.messageText = "WAN Relay"
        alert.informativeText = "Configure a self-hosted remoteman-relay so paired devices can reach this Mac over the internet. Direct LAN is always tried first."
        let stack = NSStackView(frame: NSRect(x: 0, y: 0, width: 320, height: 112))
        stack.orientation = .vertical
        stack.spacing = 6
        func field(_ placeholder: String, _ value: String) -> NSTextField {
            let f = NSTextField(frame: NSRect(x: 0, y: 0, width: 320, height: 22))
            f.placeholderString = placeholder
            f.stringValue = value
            return f
        }
        let addr = field("Relay address (host:3478 or tls://host:443)", current.addr)
        let tls = field("TLS/TCP 443 fallback (optional)", current.tlsAddr ?? "")
        let fp = field("TLS cert SHA-256 fingerprint (optional)", current.tlsCertFp ?? "")
        let tok = field("Relay token or secret (optional)", current.token ?? "")
        for v in [addr, tls, fp, tok] { stack.addArrangedSubview(v) }
        alert.accessoryView = stack
        alert.addButton(withTitle: "Save")
        alert.addButton(withTitle: "Cancel")
        alert.window.initialFirstResponder = addr
        NSApp.activate(ignoringOtherApps: true)
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        func opt(_ f: NSTextField) -> String? {
            let t = f.stringValue.trimmingCharacters(in: .whitespacesAndNewlines)
            return t.isEmpty ? nil : t
        }
        onSave(RelayConfig(addr: addr.stringValue, tlsAddr: opt(tls), tlsCertFp: opt(fp), token: opt(tok)).normalized())
    }
}
