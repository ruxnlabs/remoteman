// The shared launcher's computer library. All entry points run on the AppKit thread.
import Combine
import CoreGraphics
import Foundation

private struct MachineAddress {
    let value: String
    let key: String

    init?(_ typed: String) {
        let input = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        let host: String
        let port: String?
        if input.hasPrefix("[") {
            guard let close = input.firstIndex(of: "]") else { return nil }
            host = String(input[input.index(after: input.startIndex)..<close])
            let remainder = input.suffix(from: input.index(after: close))
            guard remainder.isEmpty || remainder.hasPrefix(":") else { return nil }
            port = remainder.isEmpty ? nil : String(remainder.dropFirst())
            guard host.contains(":") else { return nil }
        } else if input.filter({ $0 == ":" }).count > 1 {
            host = input
            port = nil
        } else {
            let parts = input.split(separator: ":", maxSplits: 1, omittingEmptySubsequences: false)
            host = parts.first.map(String.init) ?? ""
            port = parts.count == 2 ? String(parts[1]) : nil
        }

        let number: UInt16
        if let port {
            guard !port.isEmpty, port.utf8.allSatisfy({ (48...57).contains($0) }),
                  let parsed = UInt16(port), parsed > 0 else { return nil }
            number = parsed
        } else {
            number = 7791
        }

        if host.contains(":") {
            let scoped = host.split(separator: "%", maxSplits: 1, omittingEmptySubsequences: false)
            guard let literal = scoped.first, !literal.utf8.contains(0) else { return nil }
            var binary = in6_addr()
            guard inet_pton(AF_INET6, String(literal), &binary) == 1 else { return nil }
            let zone = scoped.count == 2 ? scoped[1] : nil
            if let zone, zone.isEmpty || !zone.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || "-_.".contains($0)) }) {
                return nil
            }
            var canonical = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
            guard inet_ntop(AF_INET6, &binary, &canonical, socklen_t(canonical.count)) != nil else { return nil }
            value = "[\(host)]:\(number)"
            let scope = zone.map { "%\($0)" } ?? ""
            key = "[\(String(cString: canonical))\(scope)]:\(number)"
        } else {
            guard !host.isEmpty, !host.hasPrefix("."), !host.contains(".."),
                  host.contains(where: { $0.isLetter || $0.isNumber }),
                  host.allSatisfy({ $0.isLetter || $0.isNumber || "-_.".contains($0) }) else { return nil }
            value = port == nil ? host : "\(host):\(number)"
            key = "\(host.lowercased()):\(number)"
        }
    }

    static func key(_ address: String) -> String {
        MachineAddress(address)?.key ?? ViewerSession.key(for: address).lowercased()
    }

    static func short(_ address: String) -> String {
        address.hasSuffix(":7791") ? String(address.dropLast(5)) : address
    }
}

private struct MachineCommand: Decodable {
    let action: String
    let id: UUID?
    let address: String?
    let name: String?
    let reach: String?

    enum CodingKeys: String, CodingKey {
        case action = "do"
        case id, address, name, reach
    }
}

func machineFingerprint(_ fingerprint: String) -> String {
    let prefix = Array(fingerprint.uppercased().prefix(16))
    return stride(from: 0, to: prefix.count, by: 4).map {
        String(prefix[$0..<min($0 + 4, prefix.count)])
    }.joined(separator: " ")
}

private struct MachineRow: Encodable {
    let id: UUID
    let name: String
    let address: String
    let short: String
    let os: String
    let os_name: String
    let key: String
    let pairing: Bool
    let paired: String
    let last: String
    let reach: String
    let seen: Bool
    let wakeable: Bool
    let wake: Bool
    let cards: String
    let placement: String
    let screen: String
    let attach_only: Bool
    let authentication: String
    let thumbnail: MachineThumbnail?

    init(_ host: SavedComputer, seen: Bool, reach: String, thumbnail: MachineThumbnail?) {
        id = host.id
        name = host.name
        address = host.address
        short = MachineAddress.short(host.address)
        os = host.os
        os_name = host.osLabel
        key = machineFingerprint(host.fingerprint)
        pairing = host.pairOnConnect
        let day = Date.FormatStyle(date: .abbreviated, time: .omitted, locale: Locale(identifier: viewerUsesGerman() ? "de" : "en"))
        let moment = Date.FormatStyle(date: .abbreviated, time: .shortened, locale: day.locale)
        paired = host.paired?.formatted(day) ?? ""
        if let date = host.lastUsed {
            let duration = host.lastDuration.map { seconds in
                let minutes = Int(seconds / 60)
                return minutes < 1 ? viewerText(" · under 1 min", " · unter 1 Min.") : viewerText(" · \(minutes) min", " · \(minutes) Min.")
            } ?? ""
            last = date.formatted(moment) + duration
        } else { last = "" }
        self.reach = reach
        self.seen = seen
        let macs = validMACs(host.macs)
        wakeable = !macs.isEmpty
        wake = host.wake
        cards = macs.joined(separator: ",")
        placement = host.place.rawValue
        screen = host.screen
        attach_only = host.wayIn == "attach"
        authentication = host.auth
        self.thumbnail = thumbnail
    }
}

private struct NearbyMachine: Encodable {
    let name: String
    let address: String
    let short: String
    let os: String
    let os_name: String

    init(_ found: Nearby.Found, address: String) {
        name = found.name
        self.address = address
        short = MachineAddress.short(address)
        os = found.os
        os_name = SavedComputer.osLabel(for: found.os)
    }
}

private struct MachineSnapshot: Encodable {
    let computers: [MachineRow]
    let nearby: [NearbyMachine]
    let notice: String
    let discovery: String
    let target: String
}

private func validMACs(_ values: [String]) -> [String] {
    Set(values.map { $0.lowercased() }.filter { mac in
        let bytes = mac.split(separator: ":", omittingEmptySubsequences: false)
        return bytes.count == 6 && bytes.allSatisfy { $0.count == 2 && UInt8($0, radix: 16) != nil }
    }).sorted()
}

private struct StoreStamp: Equatable, Encodable {
    let modified: Date?
    let inode: UInt64?
    let bytes: UInt64?

    init?(_ path: String) {
        guard let attrs = try? FileManager.default.attributesOfItem(atPath: path) else { return nil }
        modified = attrs[.modificationDate] as? Date
        inode = (attrs[.systemFileNumber] as? NSNumber)?.uint64Value
        bytes = (attrs[.size] as? NSNumber)?.uint64Value
    }
}

private struct MachineThumbnail: Encodable {
    let path: String
    let stamp: StoreStamp
}

func saveMachineThumbnail(_ image: CGImage, for computer: SavedComputer) -> String? {
    let store = ComputerStore()
    if let error = store.storageError { return error }
    guard store[computer.id]?.address == computer.address else {
        return viewerText("The computer was removed or its address changed.", "Der Computer wurde entfernt oder seine Adresse wurde geändert.")
    }
    return store.saveThumbnail(image, for: computer.id) ? nil : viewerText("Could not save the preview.", "Vorschaubild konnte nicht gespeichert werden.")
}

private final class MachineLibrary {
    private let nearby = Nearby.shared
    private let storePath = URL(fileURLWithPath: ViewerSession.stateDir).appendingPathComponent("computers.json").path
    private var subscriptions = Set<AnyCancellable>()
    private var revision: UInt64 = 0
    private var stamp: StoreStamp?
    private var thumbnailPaths = Set<String>()
    private var thumbnailStamps: [String: StoreStamp] = [:]
    private var checkAfter = DispatchTime.now()
    private var pairTarget: UUID?
    /// Failed connection attempts, keyed by saved ID and the endpoint that was tried.
    private var unreachable: [UUID: String] = [:]

    init() {
        stamp = StoreStamp(storePath)
        NotificationCenter.default.publisher(for: .viewerLanguageDidChange)
            .sink { [weak self] _ in self?.changed() }.store(in: &subscriptions)
        nearby.$found.dropFirst().sink { [weak self] _ in self?.changed() }.store(in: &subscriptions)
        nearby.$searchState.dropFirst().sink { [weak self] _ in self?.changed() }.store(in: &subscriptions)
    }

    private func changed() { revision &+= 1 }

    private func readThumbnailStamps() -> [String: StoreStamp] {
        var stamps: [String: StoreStamp] = [:]
        for path in thumbnailPaths { stamps[path] = StoreStamp(path) }
        return stamps
    }

    func currentRevision() -> UInt64 {
        let now = DispatchTime.now()
        if now >= checkAfter {
            checkAfter = now + .seconds(1)
            let current = StoreStamp(storePath)
            let currentThumbnails = readThumbnailStamps()
            if current != stamp || currentThumbnails != thumbnailStamps {
                stamp = current
                thumbnailStamps = currentThumbnails
                changed()
            }
        }
        return revision
    }

    func snapshot() -> MachineSnapshot {
        let store = ComputerStore()
        let found = nearby.found
        let savedAddresses = Set(store.computers.map { MachineAddress.key($0.address) })
        let augmented = store.computers.map { host in
            var host = host
            if let match = nearby.seen(fingerprint: host.fingerprint) {
                let cards = validMACs(match.macs)
                if !cards.isEmpty, cards != validMACs(host.macs) { host.macs = cards }
            }
            return host
        }
        store.replace(augmented)
        stamp = StoreStamp(storePath)
        thumbnailPaths = Set(store.computers.compactMap { store.thumbnailURL($0.id)?.path })
        thumbnailStamps = readThumbnailStamps()

        var knownNames = Set<String>()
        let rows = store.computers.map { host in
            let fingerprintSight = nearby.seen(fingerprint: host.fingerprint)
            if let fingerprintSight { knownNames.insert(fingerprintSight.name) }
            let address = MachineAddress.key(host.address)
            let endpointSight = found.contains {
                $0.address.map(MachineAddress.key) == address &&
                (host.fingerprint.isEmpty || $0.fp.count == 16 && host.fingerprint.lowercased().hasPrefix($0.fp))
            }
            let seen = fingerprintSight != nil || endpointSight
            let reach = endpointSight ? "online" : unreachable[host.id] == address ? "unreachable" : ""
            let thumbnail = store.thumbnailURL(host.id).flatMap { url in
                thumbnailStamps[url.path].map { MachineThumbnail(path: url.path, stamp: $0) }
            }
            return MachineRow(host, seen: seen, reach: reach, thumbnail: thumbnail)
        }
        var addresses = savedAddresses
        let discoveries = found.compactMap { found -> NearbyMachine? in
            guard let raw = found.address, let address = MachineAddress(raw),
                  !knownNames.contains(found.name), addresses.insert(address.key).inserted else { return nil }
            return NearbyMachine(found, address: address.value)
        }
        return MachineSnapshot(computers: rows, nearby: discoveries, notice: store.storageError ?? "",
                               discovery: nearby.searchState.rawValue, target: pairTarget?.uuidString ?? "")
    }

    func command(_ command: MachineCommand) -> String? {
        switch command.action {
        case "discover":
            if nearby.searchState == .denied || nearby.searchState == .unavailable { nearby.stop() }
            nearby.look(remember: false)
            return nil
        case "stop-discovery":
            nearby.stop()
            return nil
        default: break
        }

        let store = ComputerStore()
        if let error = store.storageError { return error }
        defer { changed() }
        if ["pair-go", "pair-save", "add-nearby"].contains(command.action) {
            let connect = command.action == "pair-go"
            if command.action != "add-nearby" { pairTarget = nil }
            guard let target = command.address.flatMap(MachineAddress.init) else { return viewerText("Enter a valid hostname or address.", "Bitte gib einen gültigen Hostnamen oder eine gültige Adresse ein.") }
            if let saved = store.computers.first(where: { MachineAddress.key($0.address) == target.key }) {
                guard connect else { return viewerText("A saved computer already uses this address.", "Diese Adresse gehört bereits zu einem gespeicherten Computer.") }
                pairTarget = saved.id
                return nil
            }
            let advertised = nearby.found.first { $0.address.map(MachineAddress.key) == target.key }
            if command.action == "add-nearby" {
                guard let advertised, advertised.name == command.name else {
                    return viewerText("This computer is no longer available on the local network.", "Dieser Computer ist im lokalen Netzwerk nicht mehr verfügbar.")
                }
                if advertised.fp.count == 16, store.computers.contains(where: { $0.fingerprint.lowercased().hasPrefix(advertised.fp) }) {
                    return viewerText("This computer has already been saved.", "Dieser Computer ist bereits gespeichert.")
                }
            }
            let typed = command.name?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let name = typed.isEmpty ? advertised?.name ?? target.value : typed
            var host = SavedComputer(name: name, address: target.value)
            host.os = advertised?.os ?? ""
            host.pairOnConnect = true
            store.add(host)
            if connect, store.storageError == nil { pairTarget = host.id }
            return store.storageError
        }

        let selected = command.id ?? command.address.flatMap { address in
            store.computers.first { MachineAddress.key($0.address) == MachineAddress.key(address) }?.id
        }
        guard let id = selected, let host = store[id] else { return viewerText("This computer is no longer in the list.", "Dieser Computer ist nicht mehr in der Liste.") }
        switch command.action {
        case "rename":
            guard let name = command.name?.trimmingCharacters(in: .whitespacesAndNewlines), !name.isEmpty else {
                return viewerText("Enter a name for the computer.", "Bitte gib einen Namen für den Computer ein.")
            }
            store.update(id) { $0.name = name }
        case "address-go":
            guard let address = command.address.flatMap(MachineAddress.init) else { return viewerText("Enter a valid hostname or address.", "Bitte gib einen gültigen Hostnamen oder eine gültige Adresse ein.") }
            guard address.key != MachineAddress.key(host.address) else { return nil }
            guard !store.computers.contains(where: { $0.id != id && MachineAddress.key($0.address) == address.key }) else {
                return viewerText("Another computer already uses this address.", "Ein anderer Computer verwendet diese Adresse bereits.")
            }
            guard HostUnlockVault.current.forget(id) else { return viewerText("Could not remove the saved unlock password.", "Gespeichertes Entsperrkennwort konnte nicht entfernt werden.") }
            store.updateAddress(id) { saved in
                var replacement = SavedComputer(name: saved.name == saved.address ? address.value : saved.name, address: address.value)
                replacement.id = saved.id
                replacement.placement = saved.placement
                replacement.screen = saved.screen
                replacement.auth = saved.auth
                replacement.wayIn = saved.wayIn
                replacement.pairOnConnect = true
                saved = replacement
            }
            if store.storageError == nil { unreachable.removeValue(forKey: id) }
        case "forget":
            guard HostUnlockVault.current.forget(id) else { return viewerText("Could not remove the saved unlock password.", "Gespeichertes Entsperrkennwort konnte nicht entfernt werden.") }
            store.remove(id)
            if store[id] == nil {
                unreachable.removeValue(forKey: id)
                if pairTarget == id { pairTarget = nil }
            }
        case "wake":
            if let attempted = command.address, attempted != host.address {
                return viewerText("The computer address has changed. Try again.", "Die Adresse des Computers wurde geändert. Bitte versuche es erneut.")
            }
            let macs = validMACs(host.macs)
            guard !macs.isEmpty else { return viewerText("The MAC address of the network adapter is still unknown.", "Die Netzwerkadresse der Netzwerkkarte ist noch nicht bekannt.") }
            guard Wake.send(macs: macs, lastAddress: host.address) > 0 else {
                return viewerText("Could not send the wake-up signal.", "Das Wecksignal konnte nicht gesendet werden.")
            }
        case "reach":
            let address = MachineAddress.key(host.address)
            if let attempted = command.address, MachineAddress.key(attempted) != address { return nil }
            if command.reach == "unreachable" { unreachable[id] = address }
            else { unreachable.removeValue(forKey: id) }
        default:
            return viewerText("This action is unavailable for this computer.", "Diese Aktion ist für den Computer nicht verfügbar.")
        }
        return store.storageError
    }
}

private let machines = MachineLibrary()

@_cdecl("rm_machines_revision")
public func machinesRevision() -> UInt64 { machines.currentRevision() }

// Both string results are allocated with strdup; callers free them with free.
@_cdecl("rm_machines_read")
public func machinesRead() -> UnsafeMutablePointer<CChar>? {
    guard let data = try? JSONEncoder().encode(machines.snapshot()) else { return nil }
    return strdup(String(decoding: data, as: UTF8.self))
}

@_cdecl("rm_machines_command")
public func machinesCommand(_ raw: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    guard let text = String(validatingUTF8: raw),
          let command = try? JSONDecoder().decode(MachineCommand.self, from: Data(text.utf8)) else {
        return strdup(viewerText("Invalid action for this computer.", "Ungültige Aktion für diesen Computer."))
    }
    return machines.command(command).flatMap { strdup($0) }
}
