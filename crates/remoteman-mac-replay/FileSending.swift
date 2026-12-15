import AppKit
import Combine

/// Submit one local file at a time. The host's receipt may arrive after the next file starts.
final class SessionFileQueue {
    private let session: ViewerSession
    private var permission: AnyCancellable?
    private var waiting: ArraySlice<URL> = []
    private(set) var current: FileSendCancellation?

    init(_ session: ViewerSession) {
        self.session = session
        permission = session.$features.sink { [weak self] features in
            if !features.contains("files") { self?.stop() }
        }
    }

    var allowed: Bool {
        guard case .streaming = session.state else { return false }
        return session.has("files")
    }

    var waitingCount: Int { waiting.count }

    static func canSend(_ urls: [URL]) -> Bool {
        !urls.isEmpty && urls.allSatisfy { url in
            url.isFileURL && (try? url.resolvingSymlinksInPath().resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true
        }
    }

    @discardableResult func enqueue(_ urls: [URL]) -> Bool {
        guard allowed, Self.canSend(urls) else { return false }
        waiting.append(contentsOf: urls)
        sendNext()
        return true
    }

    func discardWaiting() { waiting = [] }

    func stop() {
        discardWaiting()
        current?.cancel()
    }

    private func sendNext() {
        guard allowed else { return discardWaiting() }
        guard current == nil, let url = waiting.popFirst() else { return }
        if waiting.isEmpty { discardWaiting() }
        let cancellation = FileSendCancellation()
        current = cancellation
        session.send(file: url, cancellation: cancellation) { [weak self] in
            guard let self else { return }
            self.current = nil
            self.sendNext()
        }
    }
}

// The video and floating session controls share a file-drop destination.
final class VideoClip: NSView {
    // The local statistics controls can take focus without a second visible surface.
    override var acceptsFirstResponder: Bool { true }

    weak var files: SessionFileQueue?
    private var validDrag = false

    override init(frame: NSRect) {
        super.init(frame: frame)
        registerForDraggedTypes([.fileURL])
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    override func hitTest(_ point: NSPoint) -> NSView? {
        guard frame.contains(point) else { return nil }
        return super.hitTest(point)
    }

    static func urls(on pasteboard: NSPasteboard) -> [URL] {
        pasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        validDrag = SessionFileQueue.canSend(Self.urls(on: sender.draggingPasteboard))
        return draggingUpdated(sender)
    }

    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation {
        validDrag && files?.allowed == true && sender.draggingSourceOperationMask.contains(.copy) ? .copy : []
    }

    override func prepareForDragOperation(_ sender: NSDraggingInfo) -> Bool {
        draggingUpdated(sender) == .copy
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard draggingUpdated(sender) == .copy else { return false }
        return files?.enqueue(Self.urls(on: sender.draggingPasteboard)) == true
    }
}
