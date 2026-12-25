// The root screen: the paired computers (a grid of cards on iPad, a list on iPhone), and the
// computers nearby that aren't paired yet.
import SwiftUI

struct ComputersScreen: View {
    @EnvironmentObject private var model: AppModel
    @EnvironmentObject private var store: ComputerStore
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.appAccent) private var accent
    @State private var pairing = false
    @State private var settings = false
    @State private var editing: Computer?
    @State private var renaming: Computer?
    @State private var newName = ""
    @State private var forgetting: Computer?
    @Environment(\.openWindow) private var openWindow
    @Environment(\.supportsMultipleWindows) private var supportsMultipleWindows
    @State private var selecting = false
    @State private var selected: Set<UUID> = []
    @State private var forgettingSelected = false

    @ObservedObject private var look = Nearby.shared
    /// Seen on this network and not paired with this device.
    private var strangers: [Nearby.Found] {
        look.found.filter { f in !store.computers.contains { c in !f.fp.isEmpty && (c.fingerprint ?? "").lowercased().hasPrefix(f.fp) } }
    }
    private var pad: Bool { sizeClass == .regular }
    private var device: String { UIDevice.current.userInterfaceIdiom == .pad ? "iPad" : "iPhone" }

    private func isOnline(_ c: Computer) -> Bool {
        Features.presence && look.seen(fingerprint: c.fingerprint) != nil
    }

    private func canWake(_ c: Computer) -> Bool {
        Features.wake && !(c.macs ?? []).isEmpty
    }

    private var summaryLine: String {
        guard !store.computers.isEmpty else { return "No computers paired" }
        let online = store.computers.filter(isOnline).count
        let asleep = store.computers.filter { !isOnline($0) && canWake($0) }.count
        var parts: [String] = []
        if online > 0 { parts.append("\(online) online") }
        if asleep > 0 { parts.append("\(asleep) asleep") }
        if parts.isEmpty { return "\(store.computers.count) paired" }
        return parts.joined(separator: " · ")
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: pad ? 22 : 14) {
                header
                if store.computers.isEmpty { empty } else if pad { grid } else { list }
                nearby
            }
            .padding(.horizontal, pad ? 40 : 16)
            .padding(.top, pad ? 36 : 12)
            .padding(.bottom, 34)
        }
        .background(Theme.bg.ignoresSafeArea())
        .alert("Forget \(selected.count) computer\(selected.count == 1 ? "" : "s")?", isPresented: $forgettingSelected) {
            Button("Forget", role: .destructive) {
                for c in store.computers where selected.contains(c.id) { store.forget(c) }
                selected = []
                selecting = false
                Haptics.warning()
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Their keys are removed from this \(device). Revoke this \(device) on each computer too.")
        }
        .onAppear(perform: showFromArguments)
        .sheet(isPresented: $pairing) { PairSheet() }
        .sheet(isPresented: $settings) { SettingsScreen() }
        .sheet(item: $editing) { ComputerSettingsScreen(computerID: $0.id) }
        // The computer is handed to the buttons (`presenting`): by the time a button's action
        // runs, the dialog has already cleared `renaming` / `forgetting`, so reading them there
        // found nothing and the button did nothing.
        .alert("Rename", isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } }), presenting: renaming) { c in
            TextField("Name", text: $newName)
            Button("Cancel", role: .cancel) {}
            Button("Rename") {
                let name = newName.trimmingCharacters(in: .whitespaces)
                guard !name.isEmpty else { return }
                var renamed = c
                renamed.name = name
                store.update(renamed)
            }
        }
        // An alert, not an action sheet: it is asked for from a menu, and an alert comes up in the
        // middle of the screen whatever it was asked from, on iPhone and iPad alike.
        .alert(
            "Forget \(forgetting?.name ?? "this computer")?", isPresented: Binding(get: { forgetting != nil }, set: { if !$0 { forgetting = nil } }),
            presenting: forgetting
        ) { c in
            Button("Forget", role: .destructive) {
                store.forget(c)
                Haptics.warning()
            }
            Button("Cancel", role: .cancel) {}
        } message: { _ in
            Text("Its key is removed from this \(device). Revoke this \(device) on the computer too.")
        }
    }

    /// For checking a screen without tapping: `--show pair`, `--show settings` or `--show computer`.
    private func showFromArguments() {
        let args = CommandLine.arguments
        guard let i = args.firstIndex(of: "--show"), i + 1 < args.count else { return }
        switch args[i + 1] {
        case "pair": pairing = true
        case "unlock":
            // The sheet as a locked computer would raise it, with made-up words.
            model.unlocker.locked(words: "Enter the password of the user logged in at this computer.", key: "remoteman-test-show", name: "Studio PC") { _ in }
        case "settings": settings = true
        case "computer": editing = store.computers.first
        default: break
        }
    }

    // MARK: Header

    private var header: some View {
        VStack(alignment: .leading, spacing: pad ? 0 : 12) {
            HStack(alignment: .center, spacing: 12) {
                if pad {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Computers").font(Theme.largeTitle)
                        Text(summaryLine).font(Theme.subhead).foregroundStyle(Theme.secondary)
                    }
                }
                Spacer()
                if pad {
                    if selecting, !selected.isEmpty {
                        Button("Forget \(selected.count)…") { forgettingSelected = true }
                            .font(Theme.body).foregroundStyle(Theme.red).padding(.horizontal, 16).frame(height: 48).glass()
                    }
                    Button(selecting ? "Done" : "Select") {
                        selecting.toggle()
                        selected = []
                        Haptics.choice()
                    }
                    .font(Theme.body).foregroundStyle(Theme.label).padding(.horizontal, 16).frame(height: 48)
                    .glass().available(Features.multiSelect && !store.computers.isEmpty)
                }
                HStack(spacing: 0) {
                    barButton("plus", "Pair a computer") { pairing = true }
                    barButton("gearshape", "Settings") { settings = true }
                }
                .padding(.horizontal, 4).frame(height: 48).glass()
            }
            .frame(minHeight: pad ? 56 : 48)
            if !pad {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Computers").font(Theme.largeTitle)
                    Text(summaryLine).font(Theme.subhead).foregroundStyle(Theme.secondary)
                }
            }
        }
    }

    private func barButton(_ icon: String, _ label: String, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: icon).font(.system(size: 20, weight: .regular)).foregroundStyle(Theme.label)
                .frame(width: 44, height: 44)
        }
        .accessibilityLabel(label)
    }

    private var empty: some View {
        VStack(spacing: 14) {
            StateBlock(
                icon: "display", headline: "No computers yet",
                text: "Pair a computer running remoteman to see and use its desktop from this \(device).")
            Button("Pair a Computer") { pairing = true }.buttonStyle(WideButtonStyle()).frame(maxWidth: 320)
        }
        .frame(maxWidth: .infinity).padding(.vertical, 60)
    }

    // MARK: iPad grid

    private var grid: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Paired").font(Theme.title2)
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 22), count: 4), spacing: 22) {
                ForEach(store.computers) { c in card(c) }
            }
        }
    }

    private func card(_ c: Computer) -> some View {
        let online = isOnline(c)
        let wakeable = canWake(c)
        return VStack(alignment: .leading, spacing: 10) {
            Button {
                guard selecting else { return model.connect(c) }
                if selected.contains(c.id) { selected.remove(c.id) } else { selected.insert(c.id) }
                Haptics.choice()
            } label: {
                Thumbnail(computer: c).aspectRatio(4 / 3, contentMode: .fit)
                    .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(alignment: .topLeading) {
                        if selecting {
                            Image(systemName: selected.contains(c.id) ? "checkmark.circle.fill" : "circle")
                                .font(.system(size: 26, weight: .medium)).foregroundStyle(selected.contains(c.id) ? accent.color : .white)
                                .shadow(radius: 2).padding(10)
                        }
                    }
                    .overlay(alignment: .topTrailing) {
                        if !selecting {
                            CardStatusPill(online: online, canWake: wakeable).padding(8)
                        }
                    }
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Connect to \(c.name)")
            VStack(alignment: .leading, spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(c.name).font(Theme.headline).lineLimit(1)
                    Text(c.osLine).font(Theme.subhead).foregroundStyle(Theme.secondary).lineLimit(1)
                    StatusLine(computer: c, short: false)
                }
                HStack(spacing: 4) {
                    if !online && wakeable {
                        cardActionButton("Wake") {
                            Wake.send(macs: c.macs ?? [], lastAddress: c.address)
                            Haptics.choice()
                        }
                        .accessibilityLabel("Wake \(c.name)")
                    } else {
                        cardActionButton("Connect") { model.connect(c) }
                            .accessibilityLabel("Connect to \(c.name)")
                    }
                    Spacer(minLength: 0)
                    Button { editing = c } label: {
                        Image(systemName: "slider.horizontal.3").font(.system(size: 17, weight: .medium)).foregroundStyle(Theme.secondary)
                            .frame(width: 44, height: 44)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("Settings for \(c.name)")
                    Menu {
                        menuItems(c)
                    } label: {
                        Image(systemName: "ellipsis").font(.system(size: 18, weight: .medium)).foregroundStyle(Theme.secondary)
                            .frame(width: 44, height: 44)
                    }
                    .accessibilityLabel("More for \(c.name)")
                }
            }
            .padding(.leading, 8).padding(.trailing, 2)
        }
        .padding(EdgeInsets(top: 10, leading: 10, bottom: 10, trailing: 10))
        .background(Theme.card, in: RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
    }

    private func cardActionButton(_ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 14, weight: .semibold))
                .lineLimit(1)
                .foregroundStyle(Theme.label)
                .padding(.horizontal, 12)
                .frame(minHeight: 34)
                .background(Theme.fill, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.border, lineWidth: 1))
                .frame(minHeight: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .fixedSize(horizontal: true, vertical: false)
    }

    @ViewBuilder
    private func menuItems(_ c: Computer) -> some View {
        Button { model.connect(c) } label: { Label("Connect", systemImage: "display") }
        if !isOnline(c) && canWake(c) {
            Button {
                Wake.send(macs: c.macs ?? [], lastAddress: c.address)
                Haptics.choice()
            } label: { Label("Wake", systemImage: "bolt") }
        }
        Button { openWindow(value: c.id) } label: { Label("Connect in New Window", systemImage: "macwindow.on.rectangle") }
            .disabled(!Features.multiWindow || !supportsMultipleWindows)
        Divider()
        Button { afterMenu { editing = c } } label: { Label("Settings for This Computer…", systemImage: "slider.horizontal.3") }
        // Asked for once the menu has gone: on a device, something presented while the menu is
        // still closing can be dropped without a trace.
        Button {
            newName = c.name
            afterMenu { renaming = c }
        } label: {
            Label("Rename…", systemImage: "pencil")
        }
        Divider()
        Button(role: .destructive) { afterMenu { forgetting = c } } label: { Label("Forget This Computer…", systemImage: "trash") }
    }

    private func afterMenu(_ present: @escaping () -> Void) {
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.45, execute: present)
    }

    // MARK: iPhone list

    private var list: some View {
        InsetGroup {
            ForEach(Array(store.computers.enumerated()), id: \.element.id) { i, c in
                VStack(spacing: 0) {
                    // Tapping the computer connects; its settings are one tap away at the end of the row.
                    HStack(spacing: 0) {
                        Button { model.connect(c) } label: {
                            HStack(spacing: 12) {
                                Thumbnail(computer: c, compact: true).frame(width: 76, height: 57)
                                    .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(c.name).font(Theme.headline).foregroundStyle(Theme.label).lineLimit(1)
                                    Text(c.osLine).font(Theme.subhead).foregroundStyle(Theme.secondary).lineLimit(1)
                                    StatusLine(computer: c, short: true)
                                }
                                Spacer(minLength: 4)
                            }
                            .padding(.leading, 14).padding(.vertical, 10)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("Connect to \(c.name)")
                        Button { editing = c } label: {
                            Image(systemName: "slider.horizontal.3").font(.system(size: 19, weight: .medium)).foregroundStyle(accent.color)
                                .frame(width: 52, height: 57)
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("Settings for \(c.name)")
                        .padding(.trailing, 6)
                    }
                    .contextMenu { menuItems(c) }
                    if i < store.computers.count - 1 {
                        Rectangle().fill(Theme.separator).frame(height: 0.5).padding(.leading, 102)
                    }
                }
            }
        }
    }

    // MARK: Nearby

    @ViewBuilder
    private var nearby: some View {
        VStack(alignment: .leading, spacing: 12) {
            if pad {
                Text("Nearby").font(Theme.title2).padding(.top, 8)
                Text("Computers running remoteman on this network that aren't paired with this iPad yet.")
                    .font(Theme.subhead).foregroundStyle(Theme.secondary)
            }
            InsetGroup(
                header: pad ? nil : "Nearby, not paired",
                footer: "To pair, choose Pair a Device in remoteman on the computer, then add it here and connect."
            ) {
                if look.refused {
                    Row(
                        title: "This \(device) isn't allowed to look",
                        subtitle: "Allow remoteman under Settings, Privacy & Security, Local Network", last: true
                    ) { EmptyView() }
                } else if !look.looking && !Nearby.wanted {
                    // Looking is asked for: the first time, the system asks whether remoteman may.
                    Button { look.look() } label: {
                        Row(title: "Look on this network", subtitle: "\(device == "iPad" ? "iPadOS" : "iOS") asks once whether remoteman may find devices on your network", last: true) {
                            Image(systemName: "dot.radiowaves.left.and.right").foregroundStyle(accent.color)
                        }
                    }
                    .buttonStyle(.plain)
                } else if strangers.isEmpty {
                    Row(
                        title: look.found.isEmpty ? "No computers found yet" : "Every computer found here is paired",
                        subtitle: "Add one by its address with the + button", last: true
                    ) { ProgressView().opacity(look.found.isEmpty ? 1 : 0) }
                } else {
                    ForEach(Array(strangers.enumerated()), id: \.element.id) { i, f in
                        Row(title: f.name, subtitle: f.os == "macos" ? "macOS" : f.os == "linux" ? "Linux" : f.os, last: i == strangers.count - 1) {
                            Button("Add") {
                                guard let address = f.address else { return }
                                var c = store.add(name: f.name, address: address)
                                c.os = f.os
                                c.macs = f.macs
                                store.update(c)
                                Haptics.success()
                            }
                            .buttonStyle(WideButtonStyle(small: true)).fixedSize().disabled(f.address == nil)
                        }
                    }
                }
            }
        }
        .available(Features.discovery)
    }
}

/// The last picture of a computer, or a calm OS-tinted tile with a centered emblem when there is none yet.
struct Thumbnail: View {
    @EnvironmentObject private var store: ComputerStore
    let computer: Computer
    var compact = false

    var body: some View {
        if let image = store.thumbnail(computer) {
            Color.black.overlay(Image(uiImage: image).resizable().scaledToFill()).clipped()
        } else {
            LinearGradient(colors: gradientColors, startPoint: .topLeading, endPoint: .bottomTrailing)
                .overlay(
                    ZStack {
                        Circle()
                            .fill(.white.opacity(0.08))
                            .overlay(Circle().strokeBorder(.white.opacity(0.14), lineWidth: 1))
                            .frame(width: compact ? 32 : 52, height: compact ? 32 : 52)
                        Image(systemName: symbolName)
                            .font(.system(size: compact ? 15 : 22, weight: .regular))
                            .foregroundStyle(.white.opacity(0.88))
                    })
        }
    }

    private var gradientColors: [Color] {
        switch computer.os?.lowercased() {
        case "windows": return [Color(hex: 0x10192A), Color(hex: 0x172846)]
        case "macos", "darwin": return [Color(hex: 0x16192B), Color(hex: 0x232748)]
        case "linux": return [Color(hex: 0x231610), Color(hex: 0x3A2116)]
        default: return [Color(hex: 0x101E20), Color(hex: 0x172E31)]
        }
    }

    private var symbolName: String {
        switch computer.os?.lowercased() {
        case "macos", "darwin": return "laptopcomputer"
        default: return "display"
        }
    }
}

/// Compact status pill shown on grid card thumbnails ("Online", "Asleep", or "Saved").
private struct CardStatusPill: View {
    let online: Bool
    let canWake: Bool

    private var dotColor: Color {
        if online { return Color(hex: 0x7FD08A) }
        if canWake { return Color(hex: 0xF9E2AF) }
        return Color(hex: 0xA3A3AB)
    }

    private var textColor: Color {
        if online { return Color(hex: 0x7FD08A) }
        if canWake { return Color(hex: 0xF9E2AF) }
        return Color(hex: 0xD2D2D7)
    }

    private var background: Color {
        if online { return Color(hex: 0x7FD08A, alpha: 0.20) }
        if canWake { return Color(hex: 0xF9E2AF, alpha: 0.20) }
        return Color(hex: 0x070709, alpha: 0.56)
    }

    private var border: Color {
        if online { return Color(hex: 0x7FD08A, alpha: 0.30) }
        if canWake { return Color(hex: 0xF9E2AF, alpha: 0.30) }
        return Color.white.opacity(0.12)
    }

    private var label: String {
        if online { return "Online" }
        if canWake { return "Asleep" }
        return "Saved"
    }

    var body: some View {
        HStack(spacing: 5) {
            Circle().fill(dotColor).frame(width: 6, height: 6)
            Text(label).font(.system(size: 11, weight: .medium)).foregroundStyle(textColor)
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .background(background, in: Capsule())
        .overlay(Capsule().strokeBorder(border, lineWidth: 1))
    }
}

/// "Online · Used today, 09:12" in the design. Whether a computer is online isn't known before
/// connecting yet, so only when it was last used is shown.
struct StatusLine: View {
    let computer: Computer
    let short: Bool
    @ObservedObject private var look = Nearby.shared
    var body: some View {
        HStack(spacing: 6) {
            // Seen on this network now. Not seen says nothing: it may be reached another way.
            if Features.presence, look.seen(fingerprint: computer.fingerprint) != nil {
                Circle().fill(Theme.live).frame(width: 9, height: 9).accessibilityLabel("On this network now")
            }
            Text(computer.usedLine(short: short) ?? (computer.paired ? "Paired" : "Not connected yet"))
                .font(Theme.subhead).foregroundStyle(Theme.secondary).lineLimit(1)
        }
    }
}
