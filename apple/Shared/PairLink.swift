// What a computer's pairing code (the QR code in "Pair a Device") says, as a link:
//   remoteman://pair?v=0&name=<its name>&addr=<address[:port]>[,<address[:port]>…]&fp=<its key's fingerprint>
// The device that scans it adds the computer at the first address and connects with pairing on;
// the computer still has to be in pairing mode, and where it confirms new devices it still does.
// The fingerprint lets the device refuse any other computer that answers at that address.
import Foundation

struct PairLink: Equatable {
    var name: String
    var addresses: [String]
    var fingerprint: String
    var relay: String? = nil
    var relayTls: String? = nil
    var relayTlsFp: String? = nil

    var primaryAddress: String {
        addresses.first ?? "relay:\(fingerprint)"
    }

    var relayConfig: RelayConfig? {
        let cfg = RelayConfig(addr: relay ?? "", tlsAddr: relayTls, tlsCertFp: relayTlsFp).normalized()
        return cfg.isConfigured ? cfg : nil
    }

    var url: String {
        var c = URLComponents()
        c.scheme = "remoteman"
        c.host = "pair"
        var items = [
            URLQueryItem(name: "v", value: "0"), URLQueryItem(name: "name", value: name),
            URLQueryItem(name: "addr", value: addresses.joined(separator: ",")), URLQueryItem(name: "fp", value: fingerprint),
        ]
        if let r = relay, !r.isEmpty { items.append(URLQueryItem(name: "relay", value: r)) }
        if let t = relayTls, !t.isEmpty { items.append(URLQueryItem(name: "relay_tls", value: t)) }
        if let f = relayTlsFp, !f.isEmpty { items.append(URLQueryItem(name: "relay_tls_fp", value: f)) }
        c.queryItems = items
        return c.string ?? ""
    }

    init(name: String, addresses: [String], fingerprint: String, relay: RelayConfig? = nil) {
        self.name = name
        self.addresses = addresses
        self.fingerprint = fingerprint
        let clean = relay?.withoutToken()
        self.relay = clean.flatMap { $0.addr.isEmpty ? nil : $0.addr }
        self.relayTls = clean?.tlsAddr
        self.relayTlsFp = clean?.tlsCertFp
    }

    /// Nil unless this is a remoteman pairing link with a whole fingerprint and either an address or a relay.
    init?(_ text: String) {
        guard let c = URLComponents(string: text.trimmingCharacters(in: .whitespacesAndNewlines)), c.scheme == "remoteman", c.host == "pair" else { return nil }
        func item(_ n: String) -> String { c.queryItems?.first { $0.name == n }?.value ?? "" }
        func optItem(_ n: String) -> String? { let v = item(n).trimmingCharacters(in: .whitespaces); return v.isEmpty ? nil : v }
        let addresses = item("addr").split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        let fp = item("fp").lowercased()
        let relay = optItem("relay")
        let relayTls = optItem("relay_tls")
        guard (!addresses.isEmpty || relay != nil || relayTls != nil), fp.count >= 32, fp.allSatisfy({ $0.isHexDigit }) else { return nil }
        name = item("name")
        self.addresses = addresses
        fingerprint = fp
        self.relay = relay
        self.relayTls = relayTls
        self.relayTlsFp = optItem("relay_tls_fp")?.lowercased()
    }
}
