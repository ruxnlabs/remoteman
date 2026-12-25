// The look of the iPad and iPhone app, from the approved design: colours for light and dark,
// type roles, radii, and the few shapes used everywhere (glass capsules, inset groups, rows).
import SwiftUI
import UIKit

extension Color {
    init(light: UInt32, dark: UInt32, lightAlpha: Double = 1, darkAlpha: Double = 1) {
        self.init(
            UIColor { traits in
                let hex = traits.userInterfaceStyle == .dark ? dark : light
                let alpha = traits.userInterfaceStyle == .dark ? darkAlpha : lightAlpha
                return UIColor(
                    red: CGFloat((hex >> 16) & 0xff) / 255, green: CGFloat((hex >> 8) & 0xff) / 255,
                    blue: CGFloat(hex & 0xff) / 255, alpha: alpha)
            })
    }

    init(hex: UInt32, alpha: Double = 1) {
        self.init(
            .sRGB, red: Double((hex >> 16) & 0xff) / 255, green: Double((hex >> 8) & 0xff) / 255,
            blue: Double(hex & 0xff) / 255, opacity: alpha)
    }
}

enum AppAppearance: String, CaseIterable, Identifiable {
    case system
    case light
    case dark

    var id: String { rawValue }
    static let storageKey = "look.theme"

    var label: String {
        switch self {
        case .system: return "System"
        case .light: return "Light"
        case .dark: return "Dark"
        }
    }

    var colorScheme: ColorScheme? {
        switch self {
        case .system: return nil
        case .light: return .light
        case .dark: return .dark
        }
    }
}

enum AppAccent: String, CaseIterable, Identifiable {
    case blue
    case mauve
    case lavender

    var id: String { rawValue }
    static let storageKey = "look.accent"

    var label: String {
        switch self {
        case .blue: return "Blue"
        case .mauve: return "Mauve"
        case .lavender: return "Lavender"
        }
    }

    var color: Color {
        switch self {
        case .blue: return Color(light: 0x1E66F5, dark: 0x89B4FA)
        case .mauve: return Color(light: 0x7D33E0, dark: 0xCBA6F7)
        case .lavender: return Color(light: 0x5566DD, dark: 0xB4BEFE)
        }
    }

    static var current: AppAccent {
        AppAccent(rawValue: UserDefaults.standard.string(forKey: storageKey) ?? "") ?? .blue
    }
}

private struct AppAccentKey: EnvironmentKey {
    static let defaultValue: AppAccent = .blue
}

extension EnvironmentValues {
    var appAccent: AppAccent {
        get { self[AppAccentKey.self] }
        set { self[AppAccentKey.self] = newValue }
    }
}

enum Theme {
    static let bg = Color(light: 0xF3F4F8, dark: 0x0C0C0E)
    static let bar = Color(light: 0xEAECF2, dark: 0x070709)
    static let card = Color(light: 0xFFFFFF, dark: 0x1D1D20)
    static let sheet = Color(light: 0xFBFBFD, dark: 0x1C1C1F)
    static let float = Color(light: 0xE2E4EB, dark: 0x29292D)
    static let label = Color(light: 0x181A28, dark: 0xF4F4F6)
    static let secondary = Color(light: 0x40435A, dark: 0xD2D2D7)
    static let tertiary = Color(light: 0x53576E, dark: 0xA3A3AB)
    static let separator = Color(light: 0x181A28, dark: 0xFFFFFF, lightAlpha: 0.08, darkAlpha: 0.08)
    static let border = Color(light: 0x181A28, dark: 0xFFFFFF, lightAlpha: 0.09, darkAlpha: 0.10)
    static var tint: Color { AppAccent.current.color }
    static let onTint = Color(light: 0xFFFFFF, dark: 0x08090D)
    static let fill = Color(light: 0x181A28, dark: 0xFFFFFF, lightAlpha: 0.08, darkAlpha: 0.12)
    static let green = Color(light: 0x17652A, dark: 0xA6E3A1)
    static let live = Color(light: 0x2FA84F, dark: 0x7FD08A)
    static let orange = Color(light: 0x8A5200, dark: 0xF9E2AF)
    static let red = Color(light: 0xB30B2F, dark: 0xF58FAB)
    static let sessionRed = Color(hex: 0xF58FAB)
    static let sessionGlass = Color(hex: 0x141417, alpha: 0.82)
    static let hudGlass = Color(hex: 0x0E0E11, alpha: 0.82)

    static let largeTitle = Font.system(size: 34, weight: .bold)
    static let stateHeadline = Font.system(size: 28, weight: .bold)
    static let title2 = Font.system(size: 22, weight: .bold)
    static let headline = Font.system(size: 17, weight: .semibold)
    static let body = Font.system(size: 17)
    static let subhead = Font.system(size: 15)
    static let groupHeader = Font.system(size: 15, weight: .semibold)
    static let footnote = Font.system(size: 13)

    static let cardRadius: CGFloat = 18

    static func osTint(for os: String) -> Color {
        switch os.lowercased() {
        case "macos", "darwin": return Color(hex: 0x7287FD)
        case "windows": return Color(hex: 0x1E66F5)
        case "linux": return Color(hex: 0xFE640B)
        default: return Color(hex: 0x179299)
        }
    }
}

/// A glass capsule, as the toolbars and round buttons use.
struct Glass: ViewModifier {
    var radius: CGFloat = 24
    func body(content: Content) -> some View {
        content
            .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: radius, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: radius, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
            .shadow(color: .black.opacity(0.14), radius: 14, y: 8)
    }
}

/// The dark glass that floats over the picture during a session, whatever the system theme.
struct SessionGlass: ViewModifier {
    var radius: CGFloat = 30
    func body(content: Content) -> some View {
        content
            .background(Theme.sessionGlass, in: RoundedRectangle(cornerRadius: radius, style: .continuous))
            .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: radius, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: radius, style: .continuous).strokeBorder(.white.opacity(0.16), lineWidth: 1))
            .environment(\.colorScheme, .dark)
    }
}

extension View {
    func glass(radius: CGFloat = 24) -> some View { modifier(Glass(radius: radius)) }
    func sessionGlass(radius: CGFloat = 30) -> some View { modifier(SessionGlass(radius: radius)) }

    /// A control for something remoteman can't do yet: drawn as designed, but dimmed and inert.
    func available(_ on: Bool) -> some View {
        disabled(!on).opacity(on ? 1 : 0.4)
    }
}

/// A round glass button with an icon, 44 points across.
struct CircleButton: View {
    @Environment(\.appAccent) private var accent
    let icon: String
    let label: String
    var tinted = false
    let action: () -> Void
    var body: some View {
        Button(action: action) {
            Image(systemName: icon).font(.system(size: 19, weight: .medium))
                .foregroundStyle(tinted ? Theme.onTint : Theme.label)
                .frame(width: 44, height: 44)
                .background { if tinted { Circle().fill(accent.color) } }
        }
        .buttonStyle(.plain)
        .modifier(GlassIf(on: !tinted, radius: 22))
        .accessibilityLabel(label)
    }
}

private struct GlassIf: ViewModifier {
    let on: Bool
    let radius: CGFloat
    func body(content: Content) -> some View {
        if on { content.glass(radius: radius) } else { content }
    }
}

/// The wide capsule buttons at the bottom of pages and sheets.
struct WideButtonStyle: ButtonStyle {
    enum Kind { case primary, secondary, destructive }
    var kind: Kind = .primary
    var small = false
    func makeBody(configuration: Configuration) -> some View {
        WideButtonBody(configuration: configuration, kind: kind, small: small)
    }
}

private struct WideButtonBody: View {
    @Environment(\.appAccent) private var accent
    let configuration: ButtonStyle.Configuration
    let kind: WideButtonStyle.Kind
    let small: Bool

    var body: some View {
        configuration.label
            .font(.system(size: small ? 15 : 17, weight: .semibold))
            .foregroundStyle(kind == .primary ? Theme.onTint : kind == .destructive ? Theme.red : Theme.label)
            .padding(.horizontal, small ? 18 : 24)
            .frame(maxWidth: small ? nil : .infinity, minHeight: small ? 44 : 50)
            .background(kind == .primary ? accent.color : Theme.fill, in: Capsule())
            .opacity(configuration.isPressed ? 0.7 : 1)
    }
}

/// An inset group of rows with an optional header and footer, as the design's lists are.
struct InsetGroup<Content: View>: View {
    var header: String?
    var footer: String?
    @ViewBuilder var content: Content
    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let header {
                Text(header).font(Theme.groupHeader).foregroundStyle(Theme.secondary)
                    .padding(.horizontal, 20).padding(.bottom, 8)
            }
            VStack(spacing: 0) { content }
                .background(Theme.card, in: RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: Theme.cardRadius, style: .continuous).strokeBorder(Theme.border, lineWidth: 1))
            if let footer {
                Text(footer).font(Theme.footnote).foregroundStyle(Theme.secondary)
                    .padding(.horizontal, 20).padding(.top, 8)
            }
        }
    }
}

/// One row of an inset group: a label, an optional subtitle, and something trailing.
struct Row<Trailing: View>: View {
    let title: String
    var subtitle: String?
    var last = false
    @ViewBuilder var trailing: Trailing
    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 14) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(title).font(Theme.body).foregroundStyle(Theme.label)
                    if let subtitle { Text(subtitle).font(Theme.subhead).foregroundStyle(Theme.secondary) }
                }
                Spacer(minLength: 8)
                trailing
            }
            .padding(.horizontal, 20).padding(.vertical, 8)
            .frame(minHeight: 54)
            // The whole row takes a tap, the empty middle too, when it is a button's label.
            .contentShape(Rectangle())
            if !last { Rectangle().fill(Theme.separator).frame(height: 0.5).padding(.leading, 20) }
        }
    }
}

/// The right-hand value of a row, with the chevron of a row that opens something.
struct RowValue: View {
    let text: String
    var chevron = false
    var mono = false
    var body: some View {
        HStack(spacing: 6) {
            Text(text).font(mono ? .system(size: 15, design: .monospaced) : Theme.body).foregroundStyle(Theme.secondary)
                .multilineTextAlignment(.trailing)
            if chevron { Image(systemName: "chevron.right").font(.system(size: 13, weight: .bold)).foregroundStyle(Theme.tertiary) }
        }
    }
}

/// The centred icon, headline and text of a state page ("… is paired", "Can't reach …").
struct StateBlock: View {
    let icon: String
    var iconColor: Color = Theme.label
    var circle: Color = Theme.fill
    let headline: String
    let text: String
    var body: some View {
        VStack(spacing: 14) {
            Image(systemName: icon).font(.system(size: 44, weight: .light)).foregroundStyle(iconColor)
                .frame(width: 96, height: 96).background(circle, in: Circle())
            Text(headline).font(Theme.stateHeadline).multilineTextAlignment(.center)
            Text(text).font(Theme.body).foregroundStyle(Theme.secondary).multilineTextAlignment(.center)
        }
    }
}
