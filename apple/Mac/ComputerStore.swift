// The computers this Mac knows: a small list kept as JSON in Application Support/remoteman.
// The keys themselves are the core's business (it keeps them beside this file); this is only
// what the interface shows and remembers about each computer.
import Foundation
import RemotemanCore
import SwiftUI

struct SavedComputer: Codable, Identifiable, Equatable {
    var id = UUID()
    var name: String
    /// A name or an IP address, with ":port" when it isn't 7791.
    var address: String
    /// ViewerSession.Placement's raw value.
    var placement = ViewerSession.Placement.extend.rawValue
    var added = Date()
    /// Ask the computer to accept this Mac as a new device on the next connection (it has to be
    /// in pairing mode). Cleared by the first connection that works.
    var pairOnConnect = false
    /// When the first connection worked.
    var paired: Date?
    var lastUsed: Date?
    var lastDuration: TimeInterval?
    /// As the computer reported them on the last connection.
    var os = ""
    var fingerprint = ""
    /// Its network cards' addresses, as it said them on this network (for waking it).
    var macs: [String] = []
    /// Send the wake signal before connecting.
    var wake = false
    /// Touch ID before connecting: "" follows the setting in General, "always", "never".
    var auth = ""
    /// "" any way in (a running session, or the computer's login screen); "attach" only a running session.
    var wayIn = ""
    /// The name of the display of this Mac a session opens on; "" wherever the window is.
    var screen = ""
    /// Optional 64-hex expected host key fingerprint for first-time WAN pairing.
    var expect: String?
    /// Optional per-computer WAN relay override (without token).
    var relay: RelayConfig?

    init(name: String, address: String) {
        self.name = name
        self.address = address
    }

    /// Fields a file doesn't have keep their defaults, so an older list still loads.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decode(String.self, forKey: .name)
        address = try c.decode(String.self, forKey: .address)
        id = try c.decodeIfPresent(UUID.self, forKey: .id) ?? UUID()
        placement = try c.decodeIfPresent(String.self, forKey: .placement) ?? ViewerSession.Placement.extend.rawValue
        added = try c.decodeIfPresent(Date.self, forKey: .added) ?? Date()
        pairOnConnect = try c.decodeIfPresent(Bool.self, forKey: .pairOnConnect) ?? false
        paired = try c.decodeIfPresent(Date.self, forKey: .paired)
        lastUsed = try c.decodeIfPresent(Date.self, forKey: .lastUsed)
        lastDuration = try c.decodeIfPresent(TimeInterval.self, forKey: .lastDuration)
        os = try c.decodeIfPresent(String.self, forKey: .os) ?? ""
        fingerprint = try c.decodeIfPresent(String.self, forKey: .fingerprint) ?? ""
        macs = try c.decodeIfPresent([String].self, forKey: .macs) ?? []
        wake = try c.decodeIfPresent(Bool.self, forKey: .wake) ?? false
        auth = try c.decodeIfPresent(String.self, forKey: .auth) ?? ""
        wayIn = try c.decodeIfPresent(String.self, forKey: .wayIn) ?? ""
        screen = try c.decodeIfPresent(String.self, forKey: .screen) ?? ""
        expect = try c.decodeIfPresent(String.self, forKey: .expect)
        relay = try c.decodeIfPresent(RelayConfig.self, forKey: .relay)
    }

    var place: ViewerSession.Placement {
        get { ViewerSession.Placement(rawValue: placement) ?? .extend }
        set { placement = newValue.rawValue }
    }

    /// The symbol for the kind of computer, as far as its system tells.
    var symbol: String { os.lowercased().contains("mac") ? "macmini" : "desktopcomputer" }

    var osLabel: String { Self.osLabel(for: os) }

    static func osLabel(for os: String) -> String {
        switch os.lowercased() {
        case "": return ""
        case "macos", "mac", "darwin": return "macOS"
        case "linux": return "Linux"
        case "windows": return "Windows"
        default: return os
        }
    }
}

extension ViewerSession.Placement {
    /// As the design's pop-ups and menus spell it.
    var title: String {
        switch self {
        case .extend: return "Extra Display"
        case .main: return "Main Display"
        case .only: return "Only Display"
        case .mirror: return "Mirror Its Main Monitor"
        }
    }
}

private func storeErrorText(_ english: String, _ german: String) -> String {
    #if REMOTEMAN_GPUI
        return viewerText(english, german)
    #else
        return german
    #endif
}

final class ComputerStore: ObservableObject {
    @Published private(set) var computers: [SavedComputer] = []
    private(set) var storageError: String?
    /// True if reading an existing computers.json failed at launch; prevents overwriting it.
    private var loadFailed = false
    private let url: URL?

    /// The list on disk. A first run takes over the address the old connect form remembered.
    init() {
        let file = URL(fileURLWithPath: ViewerSession.stateDir).appendingPathComponent("computers.json")
        url = file
        if FileManager.default.fileExists(atPath: file.path) {
            do {
                let data = try Data(contentsOf: file)
                let decoder = JSONDecoder()
                decoder.dateDecodingStrategy = .iso8601
                computers = try decoder.decode([SavedComputer].self, from: data)
                // Keep generated IDs stable across a reload of a legacy list.
                if let rows = try JSONSerialization.jsonObject(with: data) as? [[String: Any]],
                   rows.contains(where: { $0["id"] == nil }) { save() }
            } catch {
                loadFailed = true
                storageError = storeErrorText("Could not read the VM list. ", "Die VM-Liste konnte nicht gelesen werden. ") + error.localizedDescription
            }
        } else if ViewerSession.stateOverride == nil, let old = UserDefaults.standard.string(forKey: "host")?.trimmingCharacters(in: .whitespaces), !old.isEmpty {
            var c = SavedComputer(name: old.split(separator: ":").first.map(String.init) ?? old, address: old)
            c.place = .saved(for: old)
            computers = [c]
            save()
        }
    }

    /// A list that lives only in memory, for previews.
    init(preview: [SavedComputer]) {
        url = nil
        computers = preview
    }

    subscript(id: SavedComputer.ID?) -> SavedComputer? { computers.first { $0.id == id } }

    func add(_ c: SavedComputer) {
        replace(computers + [c])
    }

    func update(_ id: SavedComputer.ID, _ change: (inout SavedComputer) -> Void) {
        guard let i = computers.firstIndex(where: { $0.id == id }) else { return }
        var updated = computers
        change(&updated[i])
        replace(updated)
    }

    func replace(_ updated: [SavedComputer]) {
        if updated != computers, save(updated) { computers = updated }
    }

    // MARK: The last picture of each computer

    func thumbnailURL(_ id: SavedComputer.ID) -> URL? {
        url?.deletingLastPathComponent().appendingPathComponent("thumbnails", isDirectory: true)
            .appendingPathComponent(id.uuidString + ".jpg")
    }

    func thumbnail(_ id: SavedComputer.ID) -> NSImage? { thumbnailURL(id).flatMap { NSImage(contentsOf: $0) } }

    @discardableResult
    func saveThumbnail(_ image: CGImage, for id: SavedComputer.ID) -> Bool {
        guard self[id] != nil, let url = thumbnailURL(id) else { return false }
        // Small: it is shown at 336 points across.
        let k = min(1, 1008 / CGFloat(image.width))
        let w = max(1, Int(CGFloat(image.width) * k)), h = max(1, Int(CGFloat(image.height) * k))
        guard let ctx = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        else { return false }
        ctx.interpolationQuality = .high
        ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
        guard let small = ctx.makeImage(),
              let data = NSBitmapImageRep(cgImage: small).representation(using: .jpeg, properties: [.compressionFactor: 0.8]) else { return false }
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: url, options: .atomic)
        } catch { return false }
        objectWillChange.send()
        return true
    }

    func updateAddress(_ id: SavedComputer.ID, _ change: (inout SavedComputer) -> Void) {
        guard let i = computers.firstIndex(where: { $0.id == id }) else { return }
        let existing = computers[i]
        var updated = computers
        change(&updated[i])
        let newAddress = updated[i].address
        let oldKey = ViewerSession.key(for: existing.address)
        let newKey = ViewerSession.key(for: newAddress)

        withThumbnailRemoved(id) {
            guard oldKey != newKey, let stateDir = url?.deletingLastPathComponent().path else {
                if updated != computers {
                    guard save(updated) else { return false }
                    computers = updated
                }
                return storageError == nil
            }
            let oldStillUsed = updated.enumerated().contains {
                $0.offset != i && ViewerSession.key(for: $0.element.address).caseInsensitiveCompare(oldKey) == .orderedSame
            }
            var movedPin = false
            var wroteNewPin = false
            let moveError = storeErrorText("Could not move the VM key.", "Der Schlüssel der VM konnte nicht verschoben werden.")
            if ViewerSession.knows(host: existing.address, stateDir: stateDir) {
                if !oldStillUsed {
                    let r = ViewerSession.renameHost(from: existing.address, to: newAddress, stateDir: stateDir)
                    if r < 0 {
                        storageError = moveError
                        return false
                    }
                    movedPin = (r == 1)
                } else {
                    let fp = ViewerSession.hostPin(for: existing.address, stateDir: stateDir) ?? existing.fingerprint
                    if !fp.isEmpty {
                        let r = ViewerSession.pinHost(host: newAddress, fingerprint: fp, stateDir: stateDir)
                        if r < 0 {
                            storageError = moveError
                            return false
                        }
                        wroteNewPin = (r == 1)
                    }
                }
            } else if !ViewerSession.knows(host: newAddress, stateDir: stateDir),
                      existing.paired != nil,
                      !existing.fingerprint.isEmpty
            {
                let r = ViewerSession.pinHost(host: newAddress, fingerprint: existing.fingerprint, stateDir: stateDir)
                if r < 0 {
                    storageError = moveError
                    return false
                }
                wroteNewPin = (r == 1)
            }
            guard save(updated) else {
                if movedPin {
                    _ = ViewerSession.renameHost(from: newAddress, to: existing.address, stateDir: stateDir)
                } else if wroteNewPin {
                    _ = rm_forget_host(stateDir, newKey)
                }
                return false
            }
            computers = updated
            ViewerSession.migratePerHostDefaults(from: existing.address, to: newAddress, removeOld: !oldStillUsed)
            return true
        }
    }

    // The address and the preview use separate files. Remove the preview before saving the
    // address, and put it back if the change leaves the original computer in the list.
    private func withThumbnailRemoved(_ id: SavedComputer.ID, change: () -> Bool) {
        guard let url = thumbnailURL(id) else { _ = change(); return }
        let backup: Data?
        do {
            backup = try Data(contentsOf: url)
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            backup = nil
        } catch {
            storageError = storeErrorText("Could not read the previous preview. ", "Das alte Vorschaubild konnte nicht gelesen werden. ") + error.localizedDescription
            return
        }
        if backup != nil {
            do { try FileManager.default.removeItem(at: url) }
            catch let error as CocoaError where error.code == .fileNoSuchFile { }
            catch {
                storageError = storeErrorText("Could not remove the previous preview. ", "Das alte Vorschaubild konnte nicht entfernt werden. ") + error.localizedDescription
                return
            }
        }
        guard !change(), let backup else { return }
        do { try backup.write(to: url, options: .atomic) }
        catch {
            storageError = [storageError, storeErrorText("Could not restore the preview. ", "Das Vorschaubild konnte nicht wiederhergestellt werden. ") + error.localizedDescription]
                .compactMap { $0 }.joined(separator: " ")
        }
    }

    func remove(_ id: SavedComputer.ID) {
        guard let computer = self[id] else { return }
        let remaining = computers.filter { $0.id != id }
        withThumbnailRemoved(id) {
            guard save(remaining) else { return false }
            if let url {
                let key = ViewerSession.key(for: computer.address)
                let stillUsed = remaining.contains { ViewerSession.key(for: $0.address).caseInsensitiveCompare(key) == .orderedSame }
                if !stillUsed, rm_forget_host(url.deletingLastPathComponent().path, key) < 0, save(computers) {
                    storageError = storeErrorText("Could not remove the VM key.", "Der Schlüssel der VM konnte nicht entfernt werden.")
                    return false
                }
            }
            computers = remaining
            return true
        }
    }

    @discardableResult
    private func save(_ updated: [SavedComputer]? = nil) -> Bool {
        guard !loadFailed else { return false }
        guard let url else { return true }
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .iso8601
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        do {
            try encoder.encode(updated ?? computers).write(to: url, options: .atomic)
            storageError = nil
            return true
        } catch {
            storageError = storeErrorText("Could not save the VM list. ", "Die VM-Liste konnte nicht gespeichert werden. ") + error.localizedDescription
            return false
        }
    }
}

/// Dates and durations as the design words them.
enum Wording {
    /// "Today at 09:12", "Friday at 18:40", "2 November at 10:05".
    static func moment(_ date: Date, now: Date = Date()) -> String {
        let cal = Calendar.current
        let time = date.formatted(date: .omitted, time: .shortened)
        if cal.isDate(date, inSameDayAs: now) { return "Today at \(time)" }
        if let y = cal.date(byAdding: .day, value: -1, to: now), cal.isDate(date, inSameDayAs: y) { return "Yesterday at \(time)" }
        if let days = cal.dateComponents([.day], from: date, to: now).day, days < 7 {
            return "\(date.formatted(.dateTime.weekday(.wide))) at \(time)"
        }
        return "\(day(date)) at \(time)"
    }

    /// "12 October 2026".
    static func day(_ date: Date) -> String { date.formatted(.dateTime.day().month(.wide).year()) }

    /// "1 h 40 min", "25 min", "under a minute".
    static func length(_ seconds: TimeInterval) -> String {
        let minutes = Int(seconds / 60)
        if minutes < 1 { return "under a minute" }
        if minutes < 60 { return "\(minutes) min" }
        return minutes % 60 == 0 ? "\(minutes / 60) h" : "\(minutes / 60) h \(minutes % 60) min"
    }

    static func lastUsed(_ c: SavedComputer) -> String {
        guard let used = c.lastUsed else { return "Never" }
        guard let d = c.lastDuration else { return moment(used) }
        return "\(moment(used)), for \(length(d))"
    }
}
