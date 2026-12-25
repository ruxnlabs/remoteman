//! Color themes, user-customizable palettes, and backdrop modes for the shared GPUI interface.
//!
//! Guesthouse's (`shared/ui/src/theme.rs` in that repository), token for token, so remoteman's
//! windows look like Guesthouse's. A change to the tokens there belongs here too.

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use gpui::{Rgba, WindowAppearance, WindowBackgroundAppearance, rgba};
use serde::{Deserialize, Serialize};

/// Base theme preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeFlavor {
    /// Follow the operating system's light or dark appearance.
    #[default]
    System,
    /// Deep OLED dark palette.
    Dark,
    /// Clean light palette.
    Light,
    /// User-defined hex color palette.
    Custom,
}

impl ThemeFlavor {
    /// Short human label shown in Settings and theme pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Custom => "Custom",
        }
    }

    /// Parses a flavor id used by actions or persisted preferences (including legacy names).
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "system" => Some(Self::System),
            "dark" | "espresso" | "mocha" | "macchiato" => Some(Self::Dark),
            "light" | "latte" => Some(Self::Light),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

/// User-defined custom theme hex colors persisted in preferences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomThemeColors {
    pub bg: String,
    pub surface: String,
    pub text: String,
    pub accent: String,
}

impl CustomThemeColors {
    /// The Dark theme's own colors, to start from.
    pub fn dark_preset() -> Self {
        Self { bg: "#0c0c0e".into(), surface: "#1c1c1f".into(), text: "#f4f4f6".into(), accent: "#89b4fa".into() }
    }

    /// The Light theme's own colors, to start from.
    pub fn light_preset() -> Self {
        Self { bg: "#eff1f5".into(), surface: "#ffffff".into(), text: "#181a28".into(), accent: "#1e66f5".into() }
    }

    /// Keeps each field's `last` valid color while a user is mid-edit.
    pub fn or_last(&self, last: &Self) -> Self {
        let pick = |now: &String, prev: &String| if parse_hex_rgb(now).is_some() { now.clone() } else { prev.clone() };
        Self { bg: pick(&self.bg, &last.bg), surface: pick(&self.surface, &last.surface), text: pick(&self.text, &last.text), accent: pick(&self.accent, &last.accent) }
    }

    /// Whether the text is hard to read on the background, for the two colors as they stand.
    pub fn hard_to_read(&self) -> bool {
        matches!((parse_hex_rgb(&self.text), parse_hex_rgb(&self.bg)), (Some(text), Some(bg)) if contrast(text, bg) < READABLE)
    }
}

impl Default for CustomThemeColors {
    fn default() -> Self { Self::dark_preset() }
}

/// Parses `#RRGGBB` or `RRGGBB` into a 24-bit RGB integer.
pub fn parse_hex_rgb(input: &str) -> Option<u32> {
    let trimmed = input.trim().strip_prefix('#').unwrap_or(input.trim());
    if trimmed.len() != 6 || !trimmed.is_ascii() {
        return None;
    }
    u32::from_str_radix(trimmed, 16).ok()
}

fn blend_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 0xff) as f32;
        let cb = ((b >> shift) & 0xff) as f32;
        (ca + (cb - ca) * t).round().clamp(0.0, 255.0) as u32
    };
    (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

fn luma(rgb: u32) -> f32 {
    let r = ((rgb >> 16) & 0xff) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xff) as f32 / 255.0;
    let b = (rgb & 0xff) as f32 / 255.0;
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// The least contrast text is comfortable to read at (WCAG AA).
const READABLE: f32 = 4.5;

/// The contrast between two colors as WCAG counts it: 1 is none, 21 is black on white.
pub fn contrast(a: u32, b: u32) -> f32 {
    let linear = |rgb: u32, shift: u32| {
        let c = ((rgb >> shift) & 0xff) as f32 / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let light =
        |rgb: u32| 0.2126 * linear(rgb, 16) + 0.7152 * linear(rgb, 8) + 0.0722 * linear(rgb, 0) + 0.05;
    let (a, b) = (light(a), light(b));
    if a > b { a / b } else { b / a }
}

/// The words of a filled button in the light theme, and in the dark one.
const WHITE: u32 = 0xffffff;
const NEAR_BLACK: u32 = 0x08090d;

/// White or near-black, whichever is easier to read on `fill`.
fn words_on(fill: u32) -> u32 {
    if contrast(WHITE, fill) >= contrast(NEAR_BLACK, fill) { WHITE } else { NEAR_BLACK }
}

/// Primary accent color for built-in Dark/Light palettes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccentColor {
    #[default]
    Blue,
    Mauve,
    Lavender,
}

/// remoteman: the looks an app's settings offer, as (key in its settings file, name), the first
/// the default; `look_of` makes the theme's own values of three keys.
pub const LOOK_THEMES: [(&str, &str); 3] = [("system", "Same as the desktop"), ("light", "Light"), ("dark", "Dark")];
pub const LOOK_BACKDROPS: [(&str, &str); 3] = [("frosted-glass", "Frosted glass"), ("subtle", "Subtle"), ("solid", "Solid")];
pub const LOOK_ACCENTS: [(&str, &str); 3] = [("blue", "Blue"), ("mauve", "Mauve"), ("lavender", "Lavender")];

pub fn look_of(theme: &str, backdrop: &str, accent: &str) -> (ThemeFlavor, BackdropMode, AccentColor) {
    let theme = match theme { "light" => ThemeFlavor::Light, "dark" => ThemeFlavor::Dark, _ => ThemeFlavor::System };
    let backdrop = match backdrop { "subtle" => BackdropMode::Subtle, "solid" => BackdropMode::Solid, _ => BackdropMode::FrostedGlass };
    let accent = match accent { "mauve" => AccentColor::Mauve, "lavender" => AccentColor::Lavender, _ => AccentColor::Blue };
    (theme, backdrop, accent)
}

#[cfg(any(windows, target_os = "linux"))]
impl BackdropMode {
    /// remoteman: as `window_background`, for a window that draws its own frame and shadow, or
    /// has a surface under it: a solid one is still see-through to the compositor (outside the
    /// frame, and where it paints nothing), only not blurred behind.
    pub fn framed_window_background(self) -> WindowBackgroundAppearance {
        match self {
            Self::FrostedGlass | Self::Subtle => WindowBackgroundAppearance::Blurred,
            Self::Solid => WindowBackgroundAppearance::Transparent,
        }
    }
}

impl AccentColor {
    /// Short human label shown in theme pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::Blue => "Blue",
            Self::Mauve => "Mauve",
            Self::Lavender => "Lavender",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id { "blue" => Some(Self::Blue), "mauve" => Some(Self::Mauve), "lavender" => Some(Self::Lavender), _ => None }
    }
}

/// Window backdrop translucency level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackdropMode {
    /// Blurred frosted glass backdrop over desktop wallpaper.
    #[default]
    FrostedGlass,
    /// Blurred backdrop with higher surface opacity.
    Subtle,
    /// Opaque surfaces without blur.
    Solid,
}

impl BackdropMode {
    /// Short human label shown in theme pickers.
    pub fn label(self) -> &'static str {
        match self { Self::FrostedGlass => "Frosted Glass", Self::Subtle => "Subtle", Self::Solid => "Solid" }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id { "frosted-glass" => Some(Self::FrostedGlass), "subtle" => Some(Self::Subtle), "solid" => Some(Self::Solid), _ => None }
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl BackdropMode {
    /// Maps the backdrop choice to GPUI's native window background mode.
    pub fn window_background(self) -> WindowBackgroundAppearance {
        match self {
            Self::FrostedGlass | Self::Subtle => WindowBackgroundAppearance::Blurred,
            Self::Solid => WindowBackgroundAppearance::Opaque,
        }
    }
}

/// Resolves `ThemeFlavor::System` into `Dark` or `Light` using OS appearance.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn resolve_flavor(flavor: ThemeFlavor, os: WindowAppearance) -> ThemeFlavor {
    match flavor {
        ThemeFlavor::System => match os {
            WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeFlavor::Light,
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeFlavor::Dark,
        },
        explicit => explicit,
    }
}

/// Concrete RGBA colors computed from the active flavor, accent, backdrop, and optional custom colors.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub is_dark: bool,
    pub bar_bg: Rgba,
    /// Alias kept equal to `bar_bg` for callers that still read `sidebar_bg`.
    pub sidebar_bg: Rgba,
    pub main_bg: Rgba,
    pub card_bg: Rgba,
    /// Sheets, menus and toasts (always opaque).
    pub modal_bg: Rgba,
    /// Floating surface over a page (opaque).
    pub float: Rgba,
    pub surface0: Rgba,
    pub surface1: Rgba,
    pub selected: Rgba,
    pub border: Rgba,
    pub border_strong: Rgba,
    pub rule: Rgba,
    pub text: Rgba,
    pub subtext: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub accent_bg: Rgba,
    pub on_accent: Rgba,
    pub green: Rgba,
    pub green_bg: Rgba,
    pub live: Rgba,
    pub amber: Rgba,
    pub amber_bg: Rgba,
    pub red: Rgba,
    pub red_bg: Rgba,
    pub share_host: Rgba,
    pub share_other: Rgba,
    pub modal_scrim: Rgba,
    pub hover_bg: Rgba,
    pub well_bg: Rgba,
}

/// A theme's own colors, before the backdrop's see-through is applied.
struct FlavorTokens {
    is_dark: bool,
    page: u32, bar: u32, card: u32, sheet: u32, float: u32,
    text: u32, body: u32, muted: u32,
    blue: u32, mauve: u32, lavender: u32, on_accent: u32,
    green: u32, live: u32, amber: u32, red: u32,
    share_host: u32, share_other: u32,
}

const DARK: FlavorTokens = FlavorTokens {
    is_dark: true,
    page: 0x0c0c0e, bar: 0x070709, card: 0x1d1d20, sheet: 0x1c1c1f, float: 0x29292d,
    text: 0xf4f4f6, body: 0xd2d2d7, muted: 0xa3a3ab,
    blue: 0x89b4fa, mauve: 0xcba6f7, lavender: 0xb4befe, on_accent: NEAR_BLACK,
    green: 0xa6e3a1, live: 0x7fd08a, amber: 0xf9e2af, red: 0xf58fab,
    share_host: 0x4a4a51, share_other: 0x74747d,
};

const LIGHT: FlavorTokens = FlavorTokens {
    is_dark: false,
    page: 0xf3f4f8, bar: 0xeaecf2, card: 0xffffff, sheet: 0xfbfbfd, float: 0xe2e4eb,
    text: 0x181a28, body: 0x40435a, muted: 0x53576e,
    blue: 0x1e66f5, mauve: 0x7d33e0, lavender: 0x5566dd, on_accent: WHITE,
    green: 0x17652a, live: 0x2fa84f, amber: 0x8a5200, red: 0xb30b2f,
    share_host: 0xc9cedb, share_other: 0x9aa6c4,
};

impl FlavorTokens {
    /// The palette the four custom colors make; a color that can't be read is the Dark or Light one.
    fn custom(colors: &CustomThemeColors) -> Self {
        let page = parse_hex_rgb(&colors.bg).unwrap_or(DARK.page);
        let is_dark = luma(page) < 0.5;
        let base = if is_dark { &DARK } else { &LIGHT };
        let card = parse_hex_rgb(&colors.surface).unwrap_or(base.card);
        let text = parse_hex_rgb(&colors.text).unwrap_or(base.text);
        let accent = parse_hex_rgb(&colors.accent).unwrap_or(base.blue);
        Self {
            is_dark,
            page,
            bar: blend_rgb(page, if is_dark { 0x000000 } else { 0xd0d4de }, 0.25),
            card,
            sheet: card,
            float: blend_rgb(card, text, if is_dark { 0.07 } else { 0.11 }),
            text,
            body: blend_rgb(text, page, 0.16),
            muted: blend_rgb(text, page, 0.32),
            blue: accent,
            mauve: accent,
            lavender: accent,
            on_accent: words_on(accent),
            green: base.green,
            live: base.live,
            amber: base.amber,
            red: base.red,
            share_host: blend_rgb(card, text, 0.22),
            share_other: blend_rgb(card, text, 0.42),
        }
    }
}

/// Converts 24-bit RGB + 0..1 alpha into a GPUI [`Rgba`].
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub fn with_alpha(rgb: u32, alpha: f32) -> Rgba {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    rgba((rgb << 8) | a)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl Palette {
    /// `over`, which may be see-through, as it looks on a floating surface.
    pub fn on_float(&self, over: Rgba) -> Rgba {
        let mix = |top: f32, under: f32| top * over.a + under * (1.0 - over.a);
        Rgba {
            r: mix(over.r, self.float.r),
            g: mix(over.g, self.float.g),
            b: mix(over.b, self.float.b),
            a: 1.0,
        }
    }

    /// Builds a resolved palette for the selected flavor, accent, backdrop, custom colors, and OS appearance.
    pub fn build(
        flavor: ThemeFlavor,
        accent: AccentColor,
        backdrop: BackdropMode,
        custom: &CustomThemeColors,
        os: WindowAppearance,
    ) -> Self {
        let made;
        let t = match resolve_flavor(flavor, os) {
            ThemeFlavor::Light => &LIGHT,
            ThemeFlavor::Dark | ThemeFlavor::System => &DARK,
            ThemeFlavor::Custom => {
                made = FlavorTokens::custom(custom);
                &made
            }
        };
        let accent = match accent {
            AccentColor::Blue => t.blue,
            AccentColor::Mauve => t.mauve,
            AccentColor::Lavender => t.lavender,
        };
        let (bar_a, page_a, card_a) = match (backdrop, t.is_dark) {
            (BackdropMode::FrostedGlass, true) => (0.86, 0.92, 0.84),
            (BackdropMode::FrostedGlass, false) => (0.82, 0.88, 0.90),
            (BackdropMode::Subtle, true) => (0.93, 0.965, 0.90),
            (BackdropMode::Subtle, false) => (0.92, 0.95, 0.94),
            (BackdropMode::Solid, _) => (1.0, 1.0, 1.0),
        };
        let ink = |dark: f32, light: f32| {
            with_alpha(if t.is_dark { 0xffffff } else { t.text }, if t.is_dark { dark } else { light })
        };
        let tint = |rgb: u32| with_alpha(rgb, if t.is_dark { 0.16 } else { 0.11 });
        let full = |rgb: u32| with_alpha(rgb, 1.0);
        let bar_bg = with_alpha(t.bar, bar_a);
        let modal_scrim = if t.is_dark { with_alpha(0x000000, 0.55) } else { with_alpha(0x1e2130, 0.30) };

        Self {
            is_dark: t.is_dark,
            bar_bg,
            sidebar_bg: bar_bg,
            main_bg: with_alpha(t.page, page_a),
            card_bg: with_alpha(t.card, card_a),
            modal_bg: full(t.sheet),
            float: full(t.float),
            surface0: ink(0.08, 0.065),
            surface1: ink(0.15, 0.12),
            selected: if t.is_dark { ink(0.17, 0.0) } else { full(t.card) },
            border: ink(0.10, 0.09),
            border_strong: ink(0.18, 0.17),
            rule: ink(0.08, 0.08),
            text: full(t.text),
            subtext: full(t.body),
            muted: full(t.muted),
            accent: full(accent),
            accent_bg: tint(accent),
            on_accent: full(t.on_accent),
            green: full(t.green),
            green_bg: tint(t.green),
            live: full(t.live),
            amber: full(t.amber),
            amber_bg: tint(t.amber),
            red: full(t.red),
            red_bg: tint(t.red),
            share_host: full(t.share_host),
            share_other: full(t.share_other),
            modal_scrim,
            hover_bg: ink(0.08, 0.065),
            well_bg: ink(0.06, 0.05),
        }
    }
}

/// The family fixed-width text is drawn in (a command to copy, a recipe's script), resolved once. On
/// Linux it is the desktop's own choice, GNOME's `monospace-font-name`, as fontconfig finds it here,
/// and fontconfig's monospace when that setting names nothing installed. GPUI takes no generic
/// family name, so "monospace" itself would draw in the usual face.
pub fn monospace_family() -> &'static str {
    static FAMILY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FAMILY.get_or_init(resolve_monospace)
}

#[cfg(target_os = "linux")]
fn resolve_monospace() -> String {
    use std::process::Command;
    let output = |program: &str, args: &[&str]| {
        let out = Command::new(program).args(args).output().ok().filter(|out| out.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    // 'SF Mono 11': the name without its quotes and its size.
    let chosen = output("gsettings", &["get", "org.gnome.desktop.interface", "monospace-font-name"])
        .map(|line| {
            let name = line.trim_matches('\'');
            name.rsplit_once(' ')
                .filter(|(_, size)| size.parse::<f32>().is_ok())
                .map_or(name, |(name, _)| name)
                .to_owned()
        })
        .filter(|name| !name.is_empty() && !name.contains(','));
    let pattern = chosen.map_or_else(|| "monospace".to_owned(), |name| format!("{name},monospace"));
    output("fc-match", &["-f", "%{family[0]}", &pattern])
        .filter(|family| !family.is_empty())
        .unwrap_or_else(|| "monospace".to_owned())
}

#[cfg(not(target_os = "linux"))]
fn resolve_monospace() -> String {
    if cfg!(target_os = "macos") { "Menlo" } else { "Consolas" }.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flavor_ids_and_hex_parse() {
        assert_eq!(ThemeFlavor::from_id("system"), Some(ThemeFlavor::System));
        assert_eq!(ThemeFlavor::from_id("dark"), Some(ThemeFlavor::Dark));
        assert_eq!(ThemeFlavor::from_id("espresso"), Some(ThemeFlavor::Dark));
        assert_eq!(ThemeFlavor::from_id("light"), Some(ThemeFlavor::Light));
        assert_eq!(ThemeFlavor::from_id("latte"), Some(ThemeFlavor::Light));
        assert_eq!(ThemeFlavor::from_id("custom"), Some(ThemeFlavor::Custom));
        assert_eq!(ThemeFlavor::from_id("unknown"), None);
        assert_eq!(AccentColor::Blue.label(), "Blue");
        assert_eq!(AccentColor::from_id("mauve"), Some(AccentColor::Mauve));
        assert_eq!(AccentColor::from_id("unknown"), None);
        assert_eq!(BackdropMode::FrostedGlass.label(), "Frosted Glass");
        assert_eq!(BackdropMode::from_id("subtle"), Some(BackdropMode::Subtle));
        assert_eq!(BackdropMode::from_id("unknown"), None);
        assert_eq!(parse_hex_rgb("#89b4fa"), Some(0x89b4fa));
        assert_eq!(parse_hex_rgb("112233"), Some(0x112233));
        assert_eq!(parse_hex_rgb("#123"), None);
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn system_flavor_follows_os_appearance() {
        assert_eq!(resolve_flavor(ThemeFlavor::System, WindowAppearance::Light), ThemeFlavor::Light);
        assert_eq!(resolve_flavor(ThemeFlavor::System, WindowAppearance::VibrantDark), ThemeFlavor::Dark);
        assert_eq!(resolve_flavor(ThemeFlavor::Custom, WindowAppearance::Light), ThemeFlavor::Custom);
    }

    /// The dark theme is grey: no surface leans to blue.
    #[test]
    fn dark_surfaces_are_neutral() {
        for rgb in [DARK.page, DARK.bar, DARK.card, DARK.sheet, DARK.float] {
            let [r, g, b] = [16, 8, 0].map(|shift| ((rgb >> shift) & 0xff) as i32);
            assert!(r == g && b - r <= 4, "{rgb:06x} is tinted");
        }
    }

    #[test]
    fn words_can_be_read_on_every_surface() {
        for t in [&DARK, &LIGHT] {
            for surface in [t.page, t.bar, t.card, t.sheet, t.float] {
                for (name, words) in [
                    ("text", t.text),
                    ("body", t.body),
                    ("muted", t.muted),
                    ("green", t.green),
                    ("amber", t.amber),
                    ("red", t.red),
                ] {
                    let seen = contrast(words, surface);
                    assert!(seen >= READABLE, "{name} on {surface:06x}: {seen:.2}");
                }
            }
            for accent in [t.blue, t.mauve, t.lavender] {
                assert!(contrast(t.on_accent, accent) >= READABLE, "a button's words on {accent:06x}");
            }
        }
        assert_eq!(contrast(0x000000, 0xffffff).round(), 21.0);
    }

    #[test]
    fn words_on_a_custom_accent_are_the_easier_ones_to_read() {
        for (accent, words) in [(0xff6a00, NEAR_BLACK), (0x20b050, NEAR_BLACK), (0x3a3a8c, WHITE)] {
            let colors =
                CustomThemeColors { accent: format!("#{accent:06x}"), ..CustomThemeColors::default() };
            assert_eq!(FlavorTokens::custom(&colors).on_accent, words, "on {accent:06x}");
            assert!(contrast(words, accent) >= READABLE, "on {accent:06x}");
        }
        for t in [&DARK, &LIGHT] {
            for accent in [t.blue, t.mauve, t.lavender] {
                assert_eq!(words_on(accent), t.on_accent, "on {accent:06x}");
            }
        }
    }

    #[test]
    fn a_half_typed_color_keeps_the_last_good_one() {
        let last = CustomThemeColors::dark_preset();
        let typing = CustomThemeColors { bg: "#12".into(), accent: "#ff5500".into(), ..last.clone() };
        let shown = typing.or_last(&last);
        assert_eq!((shown.bg.as_str(), shown.accent.as_str()), (last.bg.as_str(), "#ff5500"));
        assert!(!last.hard_to_read());
        assert!(CustomThemeColors { text: "#333333".into(), ..last }.hard_to_read());
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn sheets_are_opaque_over_a_see_through_window() {
        let custom = CustomThemeColors::default();
        for backdrop in [BackdropMode::FrostedGlass, BackdropMode::Subtle] {
            for flavor in [ThemeFlavor::Dark, ThemeFlavor::Light] {
                let p = Palette::build(flavor, AccentColor::Blue, backdrop, &custom, WindowAppearance::Dark);
                assert_eq!(p.modal_bg.a, 1.0);
                assert!(p.card_bg.a < 1.0);
            }
        }
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn frosted_dark_maintains_legible_opacity() {
        let custom = CustomThemeColors::default();
        let p = Palette::build(ThemeFlavor::Dark, AccentColor::Blue, BackdropMode::FrostedGlass, &custom, WindowAppearance::Dark);
        assert!(p.is_dark);
        assert_eq!(p.sidebar_bg, p.bar_bg);
        assert!(p.bar_bg.a >= 0.75 && p.main_bg.a >= 0.80);

        let solid = Palette::build(ThemeFlavor::Light, AccentColor::Mauve, BackdropMode::Solid, &custom, WindowAppearance::Light);
        assert!(!solid.is_dark);
        assert_eq!(solid.main_bg.a, 1.0);
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn custom_theme_parses_hex_and_infers_dark_or_light() {
        let light = CustomThemeColors { bg: "#fafafa".into(), surface: "#ffffff".into(), text: "#111111".into(), accent: "#ff5500".into() };
        let p = Palette::build(ThemeFlavor::Custom, AccentColor::Blue, BackdropMode::Solid, &light, WindowAppearance::Dark);
        assert!(!p.is_dark);
        assert_eq!(p.accent, with_alpha(0xff5500, 1.0));
    }
}
