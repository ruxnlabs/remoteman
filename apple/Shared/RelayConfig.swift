// Shared WAN relay configuration, transport path enum, and host relay status model
// used by the Mac host, Mac viewer, and iOS/iPadOS viewer.
import Foundation

struct RelayConfig: Codable, Equatable {
    var addr: String = ""
    var tlsAddr: String? = nil
    var tlsCertFp: String? = nil
    var token: String? = nil

    var isConfigured: Bool {
        !addr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            || !(tlsAddr?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true)
    }

    func normalized() -> RelayConfig {
        func clean(_ s: String?) -> String? {
            guard let t = s?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty else { return nil }
            return t
        }
        return RelayConfig(
            addr: addr.trimmingCharacters(in: .whitespacesAndNewlines),
            tlsAddr: clean(tlsAddr),
            tlsCertFp: clean(tlsCertFp)?.lowercased(),
            token: clean(token)
        )
    }

    /// Copy without the bearer token/secret (safe to put in `remoteman://pair` links).
    func withoutToken() -> RelayConfig {
        var c = normalized()
        c.token = nil
        return c
    }

    /// Encode non-empty fields as `;`-delimited FFI option pairs matching `remoteman_core.h`.
    func ffiOptionsString() -> String {
        let c = normalized()
        var parts: [String] = []
        if !c.addr.isEmpty { parts.append("relay=\(c.addr)") }
        if let tls = c.tlsAddr { parts.append("relay-tls=\(tls)") }
        if let fp = c.tlsCertFp { parts.append("relay-tls-fp=\(fp)") }
        if let tok = c.token {
            let hex = tok.utf8.map { String(format: "%02x", $0) }.joined()
            parts.append("relay-token-hex=\(hex)")
        }
        return parts.joined(separator: ";")
    }

    /// Pick per-computer override when configured, otherwise global; inherit global token if omitted.
    static func effective(override overrideCfg: RelayConfig?, global: RelayConfig?) -> RelayConfig? {
        let g = global?.normalized()
        if let ov = overrideCfg?.normalized(), ov.isConfigured {
            var picked = ov
            if picked.token == nil { picked.token = g?.token }
            return picked
        }
        if let g, g.isConfigured { return g }
        return nil
    }

    static func load(defaults: UserDefaults = .standard, prefix: String = "wanRelay") -> RelayConfig {
        RelayConfig(
            addr: defaults.string(forKey: "\(prefix).addr") ?? "",
            tlsAddr: defaults.string(forKey: "\(prefix).tlsAddr"),
            tlsCertFp: defaults.string(forKey: "\(prefix).tlsCertFp"),
            token: defaults.string(forKey: "\(prefix).token")
        ).normalized()
    }

    func save(defaults: UserDefaults = .standard, prefix: String = "wanRelay") {
        let c = normalized()
        defaults.set(c.addr, forKey: "\(prefix).addr")
        defaults.set(c.tlsAddr, forKey: "\(prefix).tlsAddr")
        defaults.set(c.tlsCertFp, forKey: "\(prefix).tlsCertFp")
        defaults.set(c.token, forKey: "\(prefix).token")
    }

    func jsonDict(includeToken: Bool) -> [String: Any] {
        let c = normalized()
        var d: [String: Any] = [
            "addr": c.addr,
            "tls_addr": c.tlsAddr ?? "",
            "tls_cert_fp": c.tlsCertFp ?? "",
        ]
        if includeToken { d["token"] = c.token ?? "" }
        return d
    }

    static func fromJson(_ d: [String: Any]) -> RelayConfig {
        func opt(_ k: String) -> String? {
            guard let s = (d[k] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines), !s.isEmpty else { return nil }
            return s
        }
        return RelayConfig(
            addr: (d["addr"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines),
            tlsAddr: opt("tls_addr"),
            tlsCertFp: opt("tls_cert_fp"),
            token: opt("token")
        ).normalized()
    }
}

enum ConnectionPath: UInt8, Equatable {
    case unknown = 0
    case direct = 1
    case relayedUdp = 2
    case relayedTls = 3

    var isRelayed: Bool { self == .relayedUdp || self == .relayedTls }

    var label: String {
        switch self {
        case .unknown: return ""
        case .direct: return "Direct"
        case .relayedUdp: return "Relayed (UDP)"
        case .relayedTls: return "Relayed (TLS)"
        }
    }

    var shortLabel: String {
        switch self {
        case .unknown: return ""
        case .direct: return "Direct"
        case .relayedUdp: return "UDP relay"
        case .relayedTls: return "TLS relay"
        }
    }
}

/// Decodes JSON returned by `rm_host_relay_status_json`.
struct HostRelayStatus: Decodable, Equatable {
    var state: String = "off"
    var observed: String? = nil
    var error: String? = nil
    var clientPath: String = "unknown"

    enum CodingKeys: String, CodingKey {
        case state
        case observed
        case error
        case clientPath = "client_path"
    }

    var jsonDict: [String: Any] {
        var d: [String: Any] = ["state": state, "client_path": clientPath]
        if let observed { d["observed"] = observed }
        if let error { d["error"] = error }
        return d
    }
}
