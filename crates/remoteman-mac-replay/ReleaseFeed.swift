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
            case .manifest: return viewerText("The release manifest is incompatible with this viewer.", "Die Versionsdatei passt nicht zu diesem Viewer.")
            case .response: return viewerText("The update server did not return the requested file.", "Der Updateserver hat die angeforderte Datei nicht geliefert.")
            case .checksum: return viewerText("The downloaded file has a different SHA-256 checksum.", "Die heruntergeladene Datei hat eine andere SHA-256-Prüfsumme.")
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

    static func latest(in directory: URL, for id: String) throws -> ViewerRelease {
        let files = try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil,
                                                                 options: [.skipsHiddenFiles])
        var latest: ViewerRelease?
        for file in files where file.lastPathComponent.hasPrefix("remoteman-gpui-viewer-") &&
                                 file.lastPathComponent.hasSuffix("-macos-arm64.json") {
            let release = try JSONDecoder().decode(Self.self, from: Data(contentsOf: file))
            guard release.dmg == file.deletingPathExtension().appendingPathExtension("dmg").lastPathComponent
            else { throw Failure.manifest }
            if try release.newer(than: latest?.version ?? "0.0.0", build: latest?.build ?? "0", for: id) {
                latest = release
            }
        }
        guard let latest else { throw Failure.manifest }
        return latest
    }

    static func check(_ response: URLResponse, on server: URL) throws {
        guard let http = response as? HTTPURLResponse, http.statusCode == 200,
              let url = response.url, url.scheme == "https", url.host?.lowercased() == server.host?.lowercased(),
              (url.port ?? 443) == (server.port ?? 443) else { throw Failure.response }
    }

    static func fetch(from feed: URL) async throws -> Self {
        var request = URLRequest(url: feed, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        let (bytes, response) = try await URLSession.shared.bytes(for: request)
        try ViewerRelease.check(response, on: feed)
        var data = Data()
        for try await byte in bytes {
            guard data.count < 65536 else { throw ViewerRelease.Failure.manifest }
            data.append(byte)
        }
        return try JSONDecoder().decode(Self.self, from: data)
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

@MainActor private var checkingRelease = false

@_cdecl("rm_release_check")
public func releaseCheck() {
    Task { @MainActor in
        guard let window = NSApp.keyWindow, window.attachedSheet == nil, !checkingRelease else { return }
        checkingRelease = true
        defer { checkingRelease = false }
        @MainActor func alert(_ title: String, _ detail: String) -> NSAlert {
            let alert = NSAlert()
            alert.messageText = title
            alert.informativeText = detail
            return alert
        }
        do {
            guard let here = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String,
                  let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String,
                  let id = Bundle.main.bundleIdentifier else { throw ViewerRelease.Failure.manifest }
            let release: ViewerRelease
            let source: URL
            if let feed = viewerFeed {
                release = try await ViewerRelease.fetch(from: feed)
                source = feed.deletingLastPathComponent()
            } else if let path = UserDefaults.standard.string(forKey: "RemotemanLocalUpdateDirectory"), path.hasPrefix("/") {
                source = URL(fileURLWithPath: path, isDirectory: true)
                release = try await Task.detached { try ViewerRelease.latest(in: source, for: id) }.value
            } else {
                await alert(viewerText("No update source", "Updatequelle fehlt"), viewerText("This viewer has no update channel configured. Installed version: \(here), build \(build).", "Für diesen Viewer ist kein Updatekanal eingerichtet. Installiert ist Version \(here), Build \(build).")).beginSheetModal(for: window)
                return
            }
            let update = try release.newer(than: here, build: build, for: id)
            guard window.isVisible, window.attachedSheet == nil else { return }
            if !update {
                let detail = source.isFileURL ? viewerText("The local build folder contains no newer version.", "Im lokalen Build-Ordner ist keine neuere Version verfügbar.") : viewerText("The update channel has no newer version.", "Der Updatekanal enthält keine neuere Version.")
                await alert(viewerText("The viewer is up to date.", "Der Viewer ist aktuell."), viewerText("Version \(here), build \(build) is installed. \(detail)", "Installiert ist Version \(here), Build \(build). \(detail)")).beginSheetModal(for: window)
                return
            }
            let image = source.appendingPathComponent(release.dmg)
            if source.isFileURL {
                let ask = alert(viewerText("Version \(release.version), build \(release.build) is available.", "Version \(release.version), Build \(release.build) ist verfügbar."), viewerText("The disk image is in the local build folder.", "Das Disk-Image liegt im lokalen Build-Ordner."))
                ask.addButton(withTitle: viewerText("Show in Finder", "Im Finder zeigen"))
                ask.addButton(withTitle: viewerText("Cancel", "Abbrechen"))
                if await ask.beginSheetModal(for: window) == .alertFirstButtonReturn {
                    try await Task.detached { try release.verify(image) }.value
                    NSWorkspace.shared.activateFileViewerSelecting([image])
                }
                return
            }
            let ask = alert(viewerText("Version \(release.version), build \(release.build) is available.", "Version \(release.version), Build \(release.build) ist verfügbar."), viewerText("Save the disk image to install the update from Finder.", "Das Disk-Image kann zur Installation im Finder gespeichert werden."))
            ask.addButton(withTitle: viewerText("Download…", "Laden …"))
            ask.addButton(withTitle: viewerText("Cancel", "Abbrechen"))
            guard await ask.beginSheetModal(for: window) == .alertFirstButtonReturn else { return }
            let save = NSSavePanel()
            save.nameFieldStringValue = release.dmg
            guard await save.beginSheetModal(for: window) == .OK, let target = save.url else { return }
            try await release.download(from: image, to: target)
            NSWorkspace.shared.activateFileViewerSelecting([target])
        } catch {
            if window.isVisible, window.attachedSheet == nil {
                await alert(viewerText("Update check failed", "Updateprüfung fehlgeschlagen"), error.localizedDescription).beginSheetModal(for: window)
            }
        }
    }
}
