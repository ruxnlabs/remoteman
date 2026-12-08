//! The design's colours, for light and for dark. The names are the design's own (`--bg`,
//! `--pane`, `--card` and so on in its style sheets).

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color(pub f32, pub f32, pub f32, pub f32);

pub const fn rgb(hex: u32) -> Color {
    Color(((hex >> 16) & 0xFF) as f32 / 255.0, ((hex >> 8) & 0xFF) as f32 / 255.0, (hex & 0xFF) as f32 / 255.0, 1.0)
}

pub const fn rgba(hex: u32, alpha: f32) -> Color {
    let c = rgb(hex);
    Color(c.0, c.1, c.2, alpha)
}

impl Color {
    pub const CLEAR: Color = Color(0.0, 0.0, 0.0, 0.0);
    pub const WHITE: Color = rgb(0xFFFFFF);

    /// The same colour, fainter.
    pub fn fade(self, by: f32) -> Color {
        Color(self.0, self.1, self.2, self.3 * by)
    }

    /// This colour with `over` laid on it.
    #[allow(dead_code)]
    pub fn under(self, over: Color) -> Color {
        let a = over.3;
        Color(self.0 * (1.0 - a) + over.0 * a, self.1 * (1.0 - a) + over.1 * a, self.2 * (1.0 - a) + over.2 * a, self.3 + (1.0 - self.3) * a)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub dark: bool,
    /// The window.
    pub bg: Color,
    /// Flyouts and the foot of a dialog.
    pub pane: Color,
    pub card: Color,
    /// Hairlines.
    pub line: Color,
    pub tx: Color,
    /// Quieter text.
    pub t2: Color,
    /// The accent, and what is written on it.
    pub ac: Color,
    pub on: Color,
    /// The accent as text.
    pub at: Color,
    /// A subtle fill: hovered and chosen things.
    pub sub: Color,
    pub ok: Color,
    pub warn: Color,
    pub bad: Color,
    /// How dark a shadow is.
    pub shadow: f32,
}

// Guesthouse's palette (remoteman-ui's `theme.rs`, its Light and Dark tokens), opaque: the
// kit draws over the computer's picture, where nothing of the desktop shows through.
pub const LIGHT: Theme = Theme {
    dark: false,
    bg: rgb(0xEFF1F5),
    pane: rgb(0xFFFFFF),
    card: rgb(0xFFFFFF),
    line: rgba(0x000000, 0.10),
    tx: rgb(0x4C4F69),
    t2: rgb(0x5C5F77),
    ac: rgb(0x1E66F5),
    on: rgb(0xFFFFFF),
    at: rgb(0x1E66F5),
    sub: rgba(0x000000, 0.06),
    ok: rgb(0x40A02B),
    warn: rgb(0xDF8E1D),
    bad: rgb(0xD20F39),
    shadow: 0.20,
};

pub const DARK: Theme = Theme {
    dark: true,
    bg: rgb(0x09090C),
    pane: rgb(0x111116),
    card: rgb(0x111116),
    line: rgba(0xFFFFFF, 0.10),
    tx: rgb(0xF2F4F8),
    t2: rgb(0xC8CCD8),
    ac: rgb(0x89B4FA),
    on: rgb(0x050507),
    at: rgb(0x89B4FA),
    sub: rgba(0xFFFFFF, 0.08),
    ok: rgb(0xA6E3A1),
    warn: rgb(0xF9E2AF),
    bad: rgb(0xF38BA8),
    shadow: 0.55,
};

/// On Mica, as WinUI 3 has them: cards and controls are a thin layer of white that lets the
/// backdrop through, with a hairline round them.
pub const LIGHT_ON_MICA: Theme = Theme { card: rgba(0xFFFFFF, 0.70), line: rgba(0x000000, 0.0803), ..LIGHT };
pub const DARK_ON_MICA: Theme = Theme { card: rgba(0xFFFFFF, 0.0512), line: rgba(0xFFFFFF, 0.0837), ..DARK };

/// The bar that floats over the picture, and its menus: dark whatever the system says, since
/// what is under it is somebody's desktop.
pub const OVER: Theme = Theme { line: rgba(0xFFFFFF, 0.18), sub: rgba(0xFFFFFF, 0.08), ..DARK };

/// The floating bar's own fill.
pub const OVER_BAR: Color = rgba(0x111116, 0.94);
/// The figures panel.
pub const FIGURES_FILL: Color = rgba(0x050507, 0.86);
pub const FIGURES_LINE: Color = rgba(0xFFFFFF, 0.14);
pub const FIGURES_KEY: Color = rgb(0x9095A5);
/// The product's own blue, in the logo whatever the theme.
pub const LOGO: Color = rgb(0x2458F5);
