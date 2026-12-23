// Mac viewer helpers for WAN relay persistence, pair-link parsing, and command handling.
import Foundation

enum ViewerRelay {
    struct PairError: Error {
        let message: String
    }

    static let defaultsPrefix = "wanRelay"

    static func global() -> RelayConfig {
        RelayConfig.load(prefix: defaultsPrefix)
    }

    static func saveGlobal(_ cfg: RelayConfig) {
        cfg.save(prefix: defaultsPrefix)
    }

    static func effective(for computer: SavedComputer) -> RelayConfig? {
        RelayConfig.effective(override: computer.relay, global: global())
    }

    /// Parse a pasted `remoteman://pair?...`, `relay:<64-hex>`, or plain `host[:port]` (+ optional fingerprint).
    static func parsePair(
        rawAddress: String, rawFingerprint: String?
    ) -> Result<(address: String, name: String?, fingerprint: String?, relay: RelayConfig?), PairError> {
        let typed = rawAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !typed.isEmpty else { return .failure(PairError(message: "Enter a hostname or IP address.")) }
        if let link = PairLink(typed) {
            let addr = link.primaryAddress
            return .success((addr, link.name.isEmpty ? nil : link.name, link.fingerprint, link.relayConfig))
        }
        if typed.hasPrefix("remoteman://") {
            return .failure(PairError(message: "That pairing link couldn't be read."))
        }
        let fpRaw = (rawFingerprint ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let relayFp = typed.hasPrefix("relay:") ? String(typed.dropFirst(6)).lowercased() : ""
        let fp = !fpRaw.isEmpty ? fpRaw : relayFp
        if !fp.isEmpty && (fp.count != 64 || !fp.allSatisfy(\.isHexDigit)) {
            return .failure(PairError(message: "Host key fingerprint must be 64 hex characters."))
        }
        if typed.hasPrefix("relay:") && fp.isEmpty {
            return .failure(PairError(message: "Enter the host's 64-hex key fingerprint for a relay-only connection."))
        }
        return .success((typed, nil, fp.isEmpty ? nil : fp, nil))
    }
}
