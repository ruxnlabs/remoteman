// The host's menu-bar panel, and the pairing code as a picture. The window (Settings, pairing and
// the first run) is HostWindow.swift's, drawn as on Windows and Linux.
import CoreImage
import SwiftUI

private enum HostWording {
    static func place(_ p: Int) -> String { ["Extra display", "Main display", "Only display", "This Mac's own screen"][min(max(p, 0), 3)] }

    /// "42 min", "1 h 5 min", "under a minute".
    static func length(_ seconds: TimeInterval) -> String {
        let minutes = Int(seconds / 60)
        if minutes < 1 { return "under a minute" }
        if minutes < 60 { return "\(minutes) min" }
        return minutes % 60 == 0 ? "\(minutes / 60) h" : "\(minutes / 60) h \(minutes % 60) min"
    }

    /// The symbol for a device, as far as its name tells.
    static func symbol(_ name: String) -> String {
        let n = name.lowercased()
        if n.contains("ipad") { return "ipad" }
        if n.contains("iphone") { return "iphone" }
        if n.contains("macbook") { return "laptopcomputer" }
        return "desktopcomputer"
    }
}

// MARK: The menu-bar panel

struct HostPanel: View {
    @ObservedObject var controller: HostController
    var pair: () -> Void
    var settings: () -> Void
    var quit: () -> Void
    var close: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                VStack(alignment: .leading, spacing: 1) {
                    Text("remoteman").font(.system(size: 15, weight: .bold))
                    Text(controller.sharing ? "Sharing \(controller.name)" : "Not sharing \(controller.name)")
                        .font(.system(size: 11)).foregroundStyle(Tokens.l2)
                }
                Spacer()
                Toggle("Share this Mac", isOn: Binding(get: { controller.sharing }, set: { controller.setSharing($0) }))
                    .labelsHidden().toggleStyle(.switch)
            }
            .padding(.horizontal, 4)

            if let c = controller.client {
                connected(c)
            } else {
                status
                devices
            }

            Rectangle().fill(Tokens.sep).frame(height: 1).padding(.horizontal, 5)
            VStack(spacing: 0) {
                PanelItem(symbol: "qrcode", title: "Pair a Device…") {
                    close()
                    pair()
                }
                .disabled(!controller.sharing)
                PanelItem(
                    symbol: controller.sharing ? "pause" : "play",
                    title: controller.sharing ? "Pause Sharing" : "Resume Sharing",
                    hint: controller.sharing ? "Until I turn it on" : ""
                ) {
                    controller.setSharing(!controller.sharing)
                }
                Rectangle().fill(Tokens.sep).frame(height: 1).padding(.vertical, 5).padding(.horizontal, 10)
                PanelItem(symbol: "gearshape", title: "Settings…", hint: "⌘,") {
                    close()
                    settings()
                }
                .keyboardShortcut(",", modifiers: .command)
                PanelItem(symbol: "power", title: "Quit remoteman", hint: "⌘Q", action: quit)
                    .keyboardShortcut("q", modifiers: .command)
            }
        }
        .padding(12)
        .frame(width: 340)
    }

    /// Nobody is connected: ready, paused, or unable to share.
    private var status: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                if let error = controller.startError {
                    StatusDot(color: Tokens.orange)
                    Text("Can't share").fontWeight(.semibold)
                    Text(error).foregroundStyle(Tokens.l2).lineLimit(2)
                } else if controller.sharing {
                    StatusDot(color: Tokens.green)
                    Text("Ready").fontWeight(.semibold)
                    Text("No device is connected").foregroundStyle(Tokens.l2)
                } else {
                    StatusDot(color: Tokens.l3)
                    Text("Paused").fontWeight(.semibold)
                    Text("No device can connect").foregroundStyle(Tokens.l2)
                }
            }
            .font(.system(size: 13))
            if controller.sharing {
                Text(
                    controller.screenRecording
                        ? "Paired devices can connect while you are logged in."
                        : "Screen Recording isn't allowed yet, so devices are refused. See Settings."
                )
                .font(.system(size: 11)).foregroundStyle(Tokens.l2).fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 10).fill(Tokens.box))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Tokens.boxBorder, lineWidth: 1))
    }

    /// "Paired devices": the devices this Mac trusts. Revoking is in Settings.
    private var devices: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Paired devices").font(.system(size: 11, weight: .bold)).foregroundStyle(Tokens.l2)
            if controller.devices.isEmpty {
                Text(controller.sharing ? "No device is paired yet." : "Shown while this Mac is shared.")
                    .font(.system(size: 11)).foregroundStyle(Tokens.l3)
            }
            ForEach(controller.devices.prefix(6)) { d in
                HStack(spacing: 6) {
                    Image(systemName: HostWording.symbol(d.name)).foregroundStyle(Tokens.l2).frame(width: 16)
                    Text(d.name).font(.system(size: 12)).lineLimit(1)
                    Spacer()
                }
            }
            if controller.devices.count > 6 {
                Text("and \(controller.devices.count - 6) more, in Settings").font(.system(size: 11)).foregroundStyle(Tokens.l3)
            }
        }
        .padding(.horizontal, 10)
    }

    private func connected(_ c: MacHost.Client) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 10) {
                GlyphTile(symbol: HostWording.symbol(c.name))
                VStack(alignment: .leading, spacing: 2) {
                    Text(c.name).font(.system(size: 13, weight: .semibold)).lineLimit(1)
                    HStack(spacing: 5) {
                        StatusDot(color: Tokens.green)
                        Text("Connected").fontWeight(.semibold).foregroundStyle(Tokens.green)
                        Text("for \(HostWording.length(controller.now.timeIntervalSince(c.since)))").foregroundStyle(Tokens.l2)
                    }
                    .font(.system(size: 11))
                }
                Spacer()
                Button("Disconnect") { controller.disconnectClient() }.foregroundStyle(Tokens.red)
            }
            Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 4) {
                fact("Display", "\(HostWording.place(c.placement)), \(c.width) × \(c.height) at \(c.refresh) Hz")
                fact(
                    "Picture",
                    controller.bitsPerSecond > 0
                        ? "HEVC 10-bit, \(max(1, controller.bitsPerSecond / 1_000_000)) Mb/s" : "HEVC 10-bit")
                fact("Sound", "Offered; the device turns it on")
                fact("Microphone", controller.microphoneInstalled ? "Offered; the device turns it on" : "Not installed (Settings)")
                fact("Camera", controller.cameraInstalled ? "Offered; the device turns it on" : "Not installed (Settings)")
            }
            .font(.system(size: 11))
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(RoundedRectangle(cornerRadius: 10).fill(Tokens.box))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Tokens.boxBorder, lineWidth: 1))
    }

    private func fact(_ key: String, _ value: String, available: Bool = true) -> some View {
        GridRow {
            Text(key).foregroundStyle(Tokens.l2)
            Text(value).foregroundStyle(available ? Tokens.label : Tokens.l3).opacity(available ? 1 : 0.7)
        }
    }
}

/// A menu line in the panel: icon, title, a hint at the right; highlighted under the pointer.
private struct PanelItem: View {
    var symbol: String
    var title: String
    var hint = ""
    var action: () -> Void
    @State private var hover = false
    @Environment(\.isEnabled) private var enabled

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: symbol).frame(width: 16)
                Text(title)
                Spacer()
                Text(hint).foregroundStyle(hover && enabled ? Color.white.opacity(0.85) : Tokens.l2)
            }
            .font(.system(size: 13))
            .foregroundStyle(hover && enabled ? Color.white : Tokens.label)
            .padding(.horizontal, 10)
            .frame(height: 24)
            .background(RoundedRectangle(cornerRadius: 7).fill(hover && enabled ? Tokens.tint : .clear))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .opacity(enabled ? 1 : 0.4)
        .onHover { hover = $0 }
    }
}

/// A QR code as a picture.
enum QRCode {
    static func image(_ text: String) -> NSImage? {
        guard !text.isEmpty, let filter = CIFilter(name: "CIQRCodeGenerator") else { return nil }
        filter.setValue(Data(text.utf8), forKey: "inputMessage")
        filter.setValue("M", forKey: "inputCorrectionLevel")
        guard let out = filter.outputImage?.transformed(by: CGAffineTransform(scaleX: 8, y: 8)) else { return nil }
        let rep = NSCIImageRep(ciImage: out)
        let image = NSImage(size: rep.size)
        image.addRepresentation(rep)
        return image
    }

    /// The same as a PNG, for the host's window.
    static func png(_ text: String) -> Data? {
        guard !text.isEmpty, let filter = CIFilter(name: "CIQRCodeGenerator") else { return nil }
        filter.setValue(Data(text.utf8), forKey: "inputMessage")
        filter.setValue("M", forKey: "inputCorrectionLevel")
        guard let out = filter.outputImage?.transformed(by: CGAffineTransform(scaleX: 8, y: 8)),
            let cg = CIContext().createCGImage(out, from: out.extent)
        else { return nil }
        return NSBitmapImageRep(cgImage: cg).representation(using: .png, properties: [:])
    }
}

