import AppKit
import SwiftUI

/// A place an AppKit menu can be opened from.
final class MenuAnchor {
    weak var view: NSView?
}

private struct AnchorView: NSViewRepresentable {
    let anchor: MenuAnchor
    func makeNSView(context: Context) -> NSView {
        let v = NSView()
        anchor.view = v
        return v
    }
    func updateNSView(_ v: NSView, context: Context) { anchor.view = v }
}

/// Where the controls are drawn, which decides how they look.
enum BarKind {
    case toolbar, slideIn, capsule
}

/// One control: an icon (and in the capsule sometimes a word), with its full name for
/// VoiceOver and the tooltip. `on` draws it pressed; a control that can't do anything yet is
/// passed `enabled: false`.
struct ControlButton: View {
    var symbol: String
    var name: String
    var word: String?
    var kind: BarKind
    var on = false
    var enabled = true
    var unavailableHint: String? = nil
    var action: (NSView?) -> Void
    @State private var anchor = MenuAnchor()

    var body: some View {
        let button = Button {
            action(anchor.view)
        } label: {
            HStack(spacing: 5) {
                Image(systemName: symbol)
                if kind == .capsule, let word { Text(word) }
            }
            .background(AnchorView(anchor: anchor))
        }
        .help(enabled ? name : (unavailableHint ?? "\(name): not available yet"))
        .accessibilityLabel(name)
        .disabled(!enabled)
        .focusable(false)
        if kind == .toolbar {
            button.background(on ? Tokens.sel : .clear, in: RoundedRectangle(cornerRadius: 6))
        } else {
            button.buttonStyle(BarButtonStyle(on: on, radius: kind == .capsule ? 17 : 14))
        }
    }
}

private struct BarButtonStyle: ButtonStyle {
    var on: Bool
    var radius: CGFloat
    @Environment(\.isEnabled) private var enabled
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 13))
            .padding(.horizontal, 9)
            .frame(minWidth: 34, minHeight: 28)
            .background(
                RoundedRectangle(cornerRadius: radius, style: .continuous)
                    .fill(on || configuration.isPressed ? Tokens.sel : .clear))
            .opacity(enabled ? 1 : 0.35)
            .contentShape(Rectangle())
    }
}

struct BarDivider: View {
    var body: some View { Rectangle().fill(Tokens.sep).frame(width: 1, height: 20).padding(.horizontal, 5) }
}

/// Close, minimise and zoom, drawn as the design draws them, for a window whose title bar is hidden.
/// The standalone viewer hides the app in full screen. A multi-window viewer supplies its own minimize action.
struct WindowButtons: View {
    weak var window: NSWindow?
    var fullScreen = false
    var localize: (String, String) -> String = { english, _ in english }
    var minimize: (() -> Void)?
    var toggleFullScreen: (() -> Void)?
    @State private var hover = false

    var body: some View {
        HStack(spacing: 0) {
            light(0xFF5F57, "xmark", localize("Close", "Schließen")) { window?.performClose(nil) }
            if let minimize {
                light(0xFEBC2E, "minus", localize("Minimise", "Minimieren"), minimize)
            } else if fullScreen {
                light(0xFEBC2E, "minus", localize("Hide remoteman", "remoteman ausblenden")) { NSApp.hide(nil) }
            } else {
                light(0xFEBC2E, "minus", localize("Minimise", "Minimieren")) { window?.miniaturize(nil) }
            }
            light(0x28C840, fullScreen ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                  fullScreen ? localize("Exit Full Screen", "Vollbild verlassen") : localize("Full screen", "Vollbild")) {
                if let toggleFullScreen { toggleFullScreen() } else { window?.toggleFullScreen(nil) }
            }
        }
        .padding(.horizontal, -4)
        .onHover { hover = $0 }
    }

    private func light(_ hex: UInt32, _ symbol: String, _ name: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Circle().fill(Tokens.fixed(hex)).frame(width: 13, height: 13)
                .overlay(Image(systemName: symbol).font(.system(size: 7, weight: .bold)).foregroundStyle(.black.opacity(hover ? 0.55 : 0)))
                .frame(width: 21, height: 28)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusable(false)
        .help(name)
        .accessibilityLabel(name)
    }
}

/// The grip and computer name form a single local drag target, including on macOS 14.
private struct CapsuleDragRegion: NSViewRepresentable {
    let hint: String

    final class Handle: NSView {
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
        override var mouseDownCanMoveWindow: Bool { false }
        override func resetCursorRects() { addCursorRect(bounds, cursor: .openHand) }

        override func mouseDown(with event: NSEvent) {
            guard let window, event.window === window, !window.styleMask.contains(.fullScreen) else { return }
            window.performDrag(with: event)
        }
    }

    func makeNSView(context: Context) -> Handle { Handle() }
    func updateNSView(_ view: Handle, context: Context) {
        if view.toolTip != hint { view.toolTip = hint }
    }
}

final class CapsuleFrameRate: ObservableObject {
    @Published var value = 0
}

private struct FrameRateLabel: View {
    @ObservedObject var rate: CapsuleFrameRate

    var body: some View {
        Text(verbatim: "9999 fps").hidden().accessibilityHidden(true)
            .overlay(alignment: .trailing) { Text(verbatim: "\(rate.value) fps") }
            .monospacedDigit()
            .fixedSize()
    }
}

struct SessionCapsule<Controls: View>: View {
    weak var window: NSWindow?
    var fullScreen: Bool
    var name: String
    var caption: String
    var rate: CapsuleFrameRate? = nil
    var minimize: (() -> Void)? = nil
    var toggleFullScreen: (() -> Void)? = nil
    var nameWidth: CGFloat? = nil
    var fillWidth = false
    var localize: (String, String) -> String = { english, _ in english }
    @ViewBuilder var controls: Controls

    var body: some View {
        HStack(spacing: 4) {
            // The pill carries the window's own buttons: there is no title bar, and in full screen
            // no menu bar either.
            WindowButtons(window: window, fullScreen: fullScreen, localize: localize, minimize: minimize, toggleFullScreen: toggleFullScreen)
                .padding(.leading, 8).padding(.trailing, 4)
            BarDivider()
            // The computer's name over the picture's size and rate, as on the iPad and the Linux viewer.
            HStack(spacing: 7) {
                if !fullScreen {
                    VStack(spacing: 3) {
                        ForEach(0..<3) { _ in
                            HStack(spacing: 3) {
                                Circle().frame(width: 3, height: 3)
                                Circle().frame(width: 3, height: 3)
                            }
                        }
                    }
                    .foregroundStyle(.white.opacity(0.82))
                    .accessibilityHidden(true)
                }
                StatusDot(color: Tokens.green)
                VStack(alignment: .leading, spacing: 0) {
                    Text(name).font(.system(size: 13, weight: .semibold)).lineLimit(1)
                    if !caption.isEmpty || rate != nil {
                        HStack(spacing: 0) {
                            if !caption.isEmpty {
                                Text(verbatim: caption + (rate == nil ? "" : " · "))
                            }
                            if let rate {
                                FrameRateLabel(rate: rate).layoutPriority(1)
                            }
                        }
                        .font(.system(size: 11)).foregroundStyle(.secondary).lineLimit(1)
                    }
                }
            }
            .frame(maxWidth: nameWidth.map { $0 + (fullScreen ? 0 : 16) }, alignment: .leading)
            .padding(.horizontal, 8)
            .frame(height: 48)
            .contentShape(Rectangle())
            .overlay {
                if !fullScreen {
                    CapsuleDragRegion(hint: localize("Drag to move the window", "Fenster verschieben"))
                }
            }
            BarDivider()
            controls
        }
        .padding(.horizontal, 8)
        .frame(maxWidth: fillWidth ? .infinity : nil, minHeight: 48, maxHeight: 48)
        .background(.regularMaterial, in: Capsule())
        .overlay(Capsule().strokeBorder(.white.opacity(0.17), lineWidth: 1))
        .shadow(color: .black.opacity(0.16), radius: 11, y: 6)
        .environment(\.colorScheme, .dark)
    }
}
