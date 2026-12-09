// An explicitly configured GPUI release channel distributes this bundle's own disk images.
import AppKit
import CryptoKit

struct ViewerRelease: Decodable {
    let schema: Int
    let bundle_id: String
    let version: String
    let build: String
    let dmg: String
    let sha256: String

    enum Failure: LocalizedError {
        case manifest, response, checksum
        var errorDescription: String? {
            switch self {
            case .manifest: return "Die Versionsdatei passt nicht zu diesem Viewer."
            case .response: return "Der Updateserver hat die angeforderte Datei nicht geliefert."
            case .checksum: return "Die heruntergeladene Datei hat eine andere SHA-256-Prüfsumme."
            }
        }
    }

    static func feed(_ text: String?) -> URL? {
        guard let text, let url = URL(string: text), url.scheme?.lowercased() == "https",
              let host = url.host, !host.isEmpty, url.user == nil, url.password == nil, url.fragment == nil else { return nil }
        return url
    }

    func newer(than versionHere: String, build buildHere: String, for id: String) throws -> Bool {
        guard schema == 1, bundle_id == id, let next = UpdateVersion(version), let current = UpdateVersion(versionHere),
              let buildNumber = UInt64(build), String(buildNumber) == build, let currentBuild = UInt64(buildHere),
              dmg == "remoteman-gpui-viewer-\(version)-\(build)-macos-arm64.dmg",
              sha256.utf8.count == 64, sha256.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
        else { throw Failure.manifest }
        return next > current || (next == current && buildNumber > currentBuild)
    }

    static func check(_ response: URLResponse, on server: URL) throws {
        guard let http = response as? HTTPURLResponse, http.statusCode == 200,
              let url = response.url, url.scheme == "https", url.host?.lowercased() == server.host?.lowercased(),
              (url.port ?? 443) == (server.port ?? 443) else { throw Failure.response }
    }

    func verify(_ file: URL) throws {
        let handle = try FileHandle(forReadingFrom: file)
        defer { try? handle.close() }
        var hash = SHA256()
        while let block = try handle.read(upToCount: 1 << 20), !block.isEmpty { hash.update(data: block) }
        guard hash.finalize().map({ String(format: "%02x", $0) }).joined() == sha256 else { throw Failure.checksum }
    }

    func download(from url: URL, to destination: URL) async throws {
        let (file, response) = try await URLSession.shared.download(from: url)
        defer { try? FileManager.default.removeItem(at: file) }
        try Self.check(response, on: url)
        try verify(file)
        let fm = FileManager.default
        let dir = try fm.url(for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: destination, create: true)
        defer { try? fm.removeItem(at: dir) }
        let staged = dir.appendingPathComponent(dmg)
        try fm.copyItem(at: file, to: staged)
        if fm.fileExists(atPath: destination.path) { _ = try fm.replaceItemAt(destination, withItemAt: staged) }
        else { try fm.moveItem(at: staged, to: destination) }
    }
}

private var viewerFeed: URL? { ViewerRelease.feed(Bundle.main.object(forInfoDictionaryKey: "RemotemanUpdateFeedURL") as? String) }

@_cdecl("rm_release_feed_enabled")
public func releaseFeedEnabled() -> Bool { viewerFeed != nil }

@MainActor private var checkingRelease = false

@_cdecl("rm_release_check")
public func releaseCheck() {
    Task { @MainActor in
        guard let feed = viewerFeed, let window = NSApp.keyWindow, window.attachedSheet == nil, !checkingRelease else { return }
        checkingRelease = true
        defer { checkingRelease = false }
        @MainActor func alert(_ title: String, _ detail: String) -> NSAlert {
            let alert = NSAlert()
            alert.messageText = title
            alert.informativeText = detail
            return alert
        }
        do {
            var request = URLRequest(url: feed, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)
            request.setValue("application/json", forHTTPHeaderField: "Accept")
            let (bytes, response) = try await URLSession.shared.bytes(for: request)
            try ViewerRelease.check(response, on: feed)
            var data = Data()
            for try await byte in bytes {
                guard data.count < 65536 else { throw ViewerRelease.Failure.manifest }
                data.append(byte)
            }
            let release = try JSONDecoder().decode(ViewerRelease.self, from: data)
            guard let here = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String,
                  let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String,
                  let id = Bundle.main.bundleIdentifier else { throw ViewerRelease.Failure.manifest }
            let update = try release.newer(than: here, build: build, for: id)
            guard window.isVisible, window.attachedSheet == nil else { return }
            if !update {
                await alert("Der Viewer ist aktuell.", "Installiert ist Version \(here), Build \(build).").beginSheetModal(for: window)
                return
            }
            let ask = alert("Version \(release.version), Build \(release.build) ist verfügbar.", "Das Disk-Image kann zur Installation im Finder gespeichert werden.")
            ask.addButton(withTitle: "Laden …")
            ask.addButton(withTitle: "Abbrechen")
            guard await ask.beginSheetModal(for: window) == .alertFirstButtonReturn else { return }
            let save = NSSavePanel()
            save.nameFieldStringValue = release.dmg
            guard await save.beginSheetModal(for: window) == .OK, let target = save.url else { return }
            try await release.download(from: feed.deletingLastPathComponent().appendingPathComponent(release.dmg), to: target)
            NSWorkspace.shared.activateFileViewerSelecting([target])
        } catch {
            if window.isVisible, window.attachedSheet == nil {
                await alert("Updateprüfung fehlgeschlagen", error.localizedDescription).beginSheetModal(for: window)
            }
        }
    }
}
