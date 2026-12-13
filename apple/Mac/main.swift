// remoteman: the macOS viewer, using the shared GPUI interface (crates/remoteman-viewer-app,
// crates/remoteman-viewer-mac) over the native VideoToolbox/Metal video & input engine
// (apple/Shared).
//
// GPUI runs the AppKit run loop (rm_viewer_window_run); Swift bridges the viewer's state as JSON
// and receives user actions as JSON, while ViewerView renders the Metal stream directly beneath
// GPUI's transparent session layer.
import AppKit
import Foundation
import RemotemanCore

/// How the app was started.
enum Launch {
    /// Started to run unattended from CLI arguments: the window shows the stream and nothing else.
    static let automated: Bool = {
        let args = CommandLine.arguments.dropFirst()
        return ["--host", "--play", "--bench", "--opus-test", "--nearby", "--wake", "--keychain-test"]
            .contains { args.contains($0) }
    }()
}

// Unattended runs end with exit(); without this the next launch stops at "reopen windows?".
UserDefaults.standard.register(defaults: [
    "ApplePersistenceIgnoreState": true,
    "NSQuitAlwaysKeepsWindows": false,
])
setvbuf(stdout, nil, _IOLBF, 0)

// Apply --state early so ComputerStore and ViewerSession read the isolated state folder.
let rawArgs = Array(CommandLine.arguments.dropFirst())
if let idx = rawArgs.firstIndex(of: "--state"), idx + 1 < rawArgs.count {
    let value = rawArgs[idx + 1]
    let url = value.hasPrefix("/")
        ? URL(fileURLWithPath: value)
        : URL(fileURLWithPath: FileManager.default.currentDirectoryPath).appendingPathComponent(value)
    ViewerSession.stateOverride = url.path
}

let viewer = ViewerController(automated: Launch.automated)

// Ctrl-C or SIGTERM: leave any active host cleanly before exiting.
var signalSources: [DispatchSourceSignal] = []
for sig in [SIGINT, SIGTERM] {
    signal(sig, SIG_IGN)
    let source = DispatchSource.makeSignalSource(signal: sig, queue: .main)
    source.setEventHandler {
        viewer.shutdown()
        exit(0)
    }
    source.resume()
    signalSources.append(source)
}

let initialWidth: Float = Launch.automated ? 1376 : 1180
let initialHeight: Float = Launch.automated ? 1032 : 760

rm_viewer_window_run(
    initialWidth,
    initialHeight,
    { _ in viewer.launched() },
    nil,
    { rawView in
        guard let rawView else { return }
        let view = Unmanaged<NSView>.fromOpaque(rawView).takeUnretainedValue()
        viewer.windowShown(gpuiView: view)
    },
    { viewer.snapshotCString() },
    { rawJson in
        guard let rawJson else { return }
        viewer.handleCommand(String(cString: rawJson))
    },
    { viewer.windowClosing() }
)
