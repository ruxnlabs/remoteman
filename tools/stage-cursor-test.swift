// Usage: stage-cursor-test [--mirror] SAVED_WINDOWS_COMPUTER TEST_FILE
// Use the viewer's saved pairing and normal file-transfer acknowledgement.
import AppKit

@main
enum StageCursorTest {
    static func main() {
        var args = CommandLine.arguments.dropFirst()
        let mirror = args.first == "--mirror"
        if mirror { args = args.dropFirst() }
        guard args.count == 2, let name = args.first, let path = args.last else { exit(64) }
        let file = URL(fileURLWithPath: path)
        guard (try? file.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true else { exit(66) }
        _ = NSApplication.shared
        UserDefaults.standard.addSuite(named: "local.remoteman.gpui.viewer")
        libraryInit(nil)
        let targets = ComputerStore().computers.filter { $0.name == name }
        guard targets.count == 1, let target = targets.first, target.os == "windows",
              !target.pairOnConnect, !target.fingerprint.isEmpty else { exit(65) }
        func send(_ allowed: Bool) {
            guard allowed else { exit(77) }
            let config = CoreClient.Config(host: ViewerSession.key(for: target.address),
                stateDir: ViewerSession.stateDir, name: "Cursor test", pair: false, width: 1920,
                height: 1080, scale: 1, refresh: 60, decoders: "hevc",
                options: "placement=\(mirror ? "mirror" : target.placement);way-in=attach")
            var share: Sharing?
            let ready = DispatchSemaphore(value: 0)
            do {
                let client = try CoreClient.connect(config, attempt: CoreClient.Attempt()) { client in
                    client.onStream = { _ in ready.signal() }
                    client.onClosed = { _ in print("Session closed") }
                    let sender = Sharing(client: client, announces: false)
                    share = sender
                    client.onMessage = { message in
                        if message["t"] as? String == "file_result" { sender.fileResult(message) }
                    }
                }
                guard client.host.os == "windows", client.host.fingerprint == target.fingerprint,
                      client.features.contains("files"), let share else { client.close(); exit(77) }
                guard ready.wait(timeout: .now() + 12) == .success else { print("No stream"); client.close(); exit(75) }
                share.transferChanged = { transfer in
                    switch transfer.state {
                    case .moving: return
                    case .done(let path):
                        print("Received \(transfer.moved) bytes as \((path as NSString).lastPathComponent.split(separator: "\\").last ?? "")")
                        client.close()
                        exit(0)
                    case .failed(let reason): print("Transfer failed: \(reason)"); client.close(); exit(74)
                    }
                }
                DispatchQueue.main.asyncAfter(deadline: .now() + 40) { client.close(); exit(75) }
                share.send(file: file)
            } catch { print("Connection failed"); exit(69) }
        }
        if target.auth == "always" || (target.auth.isEmpty && ViewerPrefs.requireAuth) {
            Gate.pass(for: target.name, then: send)
        } else { send(true) }
        RunLoop.main.run()
    }
}
