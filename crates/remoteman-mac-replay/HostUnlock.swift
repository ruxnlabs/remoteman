import Foundation
import LocalAuthentication
import RemotemanCore
import Security

struct HostUnlockKey: Hashable {
    let id: UUID
    let endpoint: String
    let fingerprint: String

    static func confirmed(_ computer: SavedComputer) -> Self? {
        let fresh = ComputerStore()
        guard fresh.storageError == nil, fresh[computer.id]?.address == computer.address else { return nil }
        let endpoint = ViewerSession.key(for: computer.address)
        var buffer = [CChar](repeating: 0, count: 65)
        guard rm_host_pin(ViewerSession.stateDir, endpoint, &buffer, buffer.count) == 1 else { return nil }
        return Self(id: computer.id, endpoint: endpoint, fingerprint: String(cString: buffer))
    }

    var account: String { fingerprint + "/" + endpoint }
}

/// Private to the GPUI viewer. The macOS login keychain protects the item at rest.
/// The application requires fresh, successful local owner authentication for each retrieval.
final class HostUnlockVault {
    private static let keychain = HostUnlockVault(isolated: false)
    private static let memory = HostUnlockVault(isolated: true)
    static var current: HostUnlockVault { ViewerSession.stateOverride == nil ? keychain : memory }

    private let isolated: Bool
    private var testItems: [HostUnlockKey: String] = [:]
    private init(isolated: Bool) { self.isolated = isolated }

    private func query(_ id: UUID, account: String? = nil) -> [CFString: Any] {
        let quiet = LAContext()
        quiet.interactionNotAllowed = true
        var q: [CFString: Any] = [
            kSecClass: kSecClassGenericPassword,
            kSecAttrService: "local.remoteman.gpui.viewer.host-unlock." + id.uuidString,
            kSecUseDataProtectionKeychain: false,
            kSecUseAuthenticationContext: quiet,
        ]
        if let account { q[kSecAttrAccount] = account }
        return q
    }

    func has(_ key: HostUnlockKey) -> Bool {
        if isolated { return testItems[key] != nil }
        let status = SecItemCopyMatching(query(key.id, account: key.account) as CFDictionary, nil)
        return status == errSecSuccess || status == errSecInteractionNotAllowed
    }

    // A HostHello can precede a wrong-password rejection. Persist only after the actual stream.
    func rememberAfterUnlock(_ password: String, key: HostUnlockKey, session: ViewerSession,
                             stillRequested: @escaping () -> Bool) {
        session.letIn = { [weak session] in
            guard let session else { return }
            session.letIn = nil
            guard stillRequested() else { return }
            if !self.save(password, for: key) {
                session.showNotice(ViewerText("The password could not be saved in Keychain.", "Kennwort konnte nicht im Schlüsselbund gesichert werden."))
            }
        }
    }

    private func save(_ password: String, for key: HostUnlockKey) -> Bool {
        if isolated { testItems[key] = password; return true }
        var q = query(key.id, account: key.account)
        let data = Data(password.utf8)
        let update = SecItemUpdate(q as CFDictionary, [kSecValueData: data] as CFDictionary)
        if update != errSecItemNotFound { return update == errSecSuccess }
        q[kSecValueData] = data
        q[kSecAttrLabel] = viewerText("Remoteman Viewer · Unlock host", "Remoteman Viewer · Host entsperren")
        return SecItemAdd(q as CFDictionary, nil) == errSecSuccess
    }

    func forget(_ id: UUID) -> Bool {
        if isolated { testItems = testItems.filter { $0.key.id != id }; return true }
        let status = SecItemDelete(query(id) as CFDictionary)
        return status == errSecSuccess || status == errSecItemNotFound
    }

    /// Called only from the user's saved-password button in a locked-host sheet.
    func unlock(_ key: HostUnlockKey, computer: String, context: LAContext,
                stillRequested: @escaping () -> Bool, then: @escaping (String?) -> Void) {
        guard stillRequested(), context.canEvaluatePolicy(.deviceOwnerAuthentication, error: nil) else { return then(nil) }
        context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: viewerText("Use the saved password for \(computer)", "Das gespeicherte Kennwort für \(computer) verwenden")) { ok, _ in
            DispatchQueue.main.async {
                guard ok, stillRequested() else { return then(nil) }
                if self.isolated { return then(self.testItems[key]) }
                var q = self.query(key.id, account: key.account)
                q[kSecReturnData] = true
                var result: CFTypeRef?
                guard SecItemCopyMatching(q as CFDictionary, &result) == errSecSuccess, let bytes = result as? Data else {
                    return then(nil)
                }
                then(String(data: bytes, encoding: .utf8))
            }
        }
    }
}
