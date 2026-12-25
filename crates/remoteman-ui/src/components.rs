//! Reusable GPUI primitives shared across views, tabs, and modal sheets.

use crate::theme::Palette;
use gpui::{
    AnyElement, App, BoxShadow, ClickEvent, CursorStyle, Div, FontWeight, Hsla, InteractiveElement,
    ParentElement, Rgba, Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Toggled,
    Window, div, point, px, rgba,
};

/// How dim a control that can't be used is.
pub const DISABLED: f32 = 0.5;

/// The least width a row's words keep before its control goes under them.
const WORDS_LEAST: f32 = 230.0;

/// A button's height, its padding and its words' size.
#[derive(Clone, Copy)]
struct BtnSize {
    height: f32,
    pad: f32,
    text: f32,
}

const SMALL_BTN: BtnSize = BtnSize { height: 28.0, pad: 13.0, text: 13.0 };
const LARGE_BTN: BtnSize = BtnSize { height: 34.0, pad: 16.0, text: 13.5 };

/// Visual tone for an interactive button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtnKind {
    /// The one thing to do here.
    Primary,
    Secondary,
    /// It takes something away for good.
    Danger,
    /// No fill until the pointer is on it.
    Ghost,
}

/// A shadow straight down, black at `alpha`.
fn shadow(down: f32, blur: f32, alpha: f32) -> BoxShadow {
    BoxShadow {
        color: Hsla { h: 0.0, s: 0.0, l: 0.0, a: alpha },
        blur_radius: px(blur),
        spread_radius: px(0.0),
        offset: point(px(0.0), px(down)),
        inset: false,
    }
}

/// The shadow of the chosen one in a row of choices.
pub fn raised() -> Vec<BoxShadow> {
    vec![shadow(1.0, 3.0, 0.16)]
}

/// The shadow of what floats over a page: a floating bar, a toast.
pub fn floating() -> Vec<BoxShadow> {
    vec![shadow(6.0, 24.0, 0.18)]
}

/// The shadow of a menu or a sheet.
pub fn lifted(p: &Palette) -> Vec<BoxShadow> {
    vec![shadow(24.0, 70.0, if p.is_dark { 0.65 } else { 0.28 })]
}

/// The words and signs on a red fill. Red is the dark or light theme's own in a custom theme too,
/// so they don't follow the accent, as `on_accent` does.
pub fn on_red(p: &Palette) -> Rgba {
    rgba(if p.is_dark { 0x08090dff } else { 0xffffffff })
}

/// Standard padded surface card.
pub fn card(p: &Palette) -> Div {
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(18.0))
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .px(px(18.0))
        .py(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
}

/// Compact section header with medium label and optional right note.
pub fn card_header(title: &str, right: Option<&str>, p: &Palette) -> Div {
    let mut row = div().w_full().flex().items_center().justify_between();
    row = row.child(
        div()
            .text_size(px(14.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text)
            .child(title.to_string()),
    );
    if let Some(hint) = right {
        row = row.child(div().text_size(px(12.5)).text_color(p.muted).child(hint.to_string()));
    }
    row
}

/// Rounded status pill with an optional colored dot.
pub fn pill_badge(label: &str, fg: Rgba, bg: Rgba, with_dot: bool) -> Div {
    let mut row = div().px(px(9.0)).py(px(3.0)).rounded_full().bg(bg).flex().items_center().gap(px(6.0));
    if with_dot {
        row = row.child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(fg));
    }
    row.child(
        div().text_size(px(12.0)).font_weight(FontWeight::SEMIBOLD).text_color(fg).child(label.to_string()),
    )
}

/// Two-line key/value setting row with a right-aligned control element.
pub fn setting_row(title: &str, subtitle: &str, right: AnyElement, p: &Palette) -> Div {
    let words = div()
        .flex_1()
        .min_w(px(WORDS_LEAST))
        .flex()
        .flex_col()
        .gap(px(1.0))
        .child(
            div()
                .text_size(px(13.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text)
                .child(title.to_string()),
        )
        .when(!subtitle.is_empty(), |d| {
            d.child(div().text_size(px(12.5)).text_color(p.muted).child(subtitle.to_string()))
        });
    div()
        .w_full()
        .min_h(px(52.0))
        .py(px(10.0))
        .border_t_1()
        .border_color(p.rule)
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px(12.0))
        .gap_y(px(8.0))
        .child(words)
        .child(div().ml_auto().max_w_full().child(right))
}

fn btn_colors(kind: BtnKind, danger: (Rgba, Rgba), p: &Palette) -> (Rgba, Rgba) {
    match kind {
        BtnKind::Primary => (p.accent, p.on_accent),
        BtnKind::Secondary => (p.surface0, p.text),
        BtnKind::Danger => danger,
        BtnKind::Ghost => (rgba(0x00000000), p.subtext),
    }
}

fn pill_btn(
    id: SharedString,
    label: &str,
    size: BtnSize,
    (bg, fg): (Rgba, Rgba),
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let filled = bg == p.accent || bg == p.red;
    let hover = p.surface1;
    let btn = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.to_owned())
        .flex_shrink_0()
        .h(px(size.height))
        .px(px(size.pad))
        .rounded_full()
        .bg(if enabled { bg } else { p.surface0 })
        .flex()
        .items_center()
        .justify_center()
        .gap(px(7.0))
        .whitespace_nowrap()
        .text_size(px(size.text))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if enabled { fg } else { p.muted })
        .child(label.to_owned());
    if !enabled {
        return btn.opacity(0.75);
    }
    btn.cursor(CursorStyle::PointingHand)
        .hover(move |s| if filled { s.opacity(0.9) } else { s.bg(hover) })
        .on_click(on_click)
}

/// The button of a row or a card.
pub fn clickable_btn(
    id: impl Into<SharedString>,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    pill_btn(id.into(), label, SMALL_BTN, btn_colors(kind, (p.surface0, p.red), p), enabled, p, on_click)
}

/// The button of a page's head and of a sheet's foot.
pub fn large_btn(
    id: impl Into<SharedString>,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    pill_btn(id.into(), label, LARGE_BTN, btn_colors(kind, (p.red, on_red(p)), p), enabled, p, on_click)
}

/// A few choices side by side in one pill, the chosen one raised.
pub fn segmented<C: Fn(&ClickEvent, &mut Window, &mut App) + 'static>(
    id: &str,
    labels: &[impl AsRef<str>],
    chosen: Option<usize>,
    enabled: bool,
    p: &Palette,
    pick: impl Fn(usize) -> C,
) -> Div {
    let mut track = div()
        .min_w_0()
        .max_w_full()
        .p(px(3.0))
        .rounded(px(16.0))
        .bg(p.surface0)
        .flex()
        .flex_wrap()
        .items_center()
        .when(!enabled, |d| d.opacity(DISABLED));
    for (n, label) in labels.iter().enumerate() {
        let on = chosen == Some(n);
        let choice = segment(SharedString::from(format!("{id}-{n}")), label.as_ref(), on, 13.0, 13.0, p);
        track = track.child(if enabled && !on {
            let text = p.text;
            choice.cursor(CursorStyle::PointingHand).hover(move |s| s.text_color(text)).on_click(pick(n))
        } else {
            choice
        });
    }
    track
}

/// One choice of [`segmented`], and one tab of the title bar's strip.
pub fn segment(
    id: SharedString,
    label: &str,
    on: bool,
    pad: f32,
    text: f32,
    p: &Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.to_owned())
        .aria_selected(on)
        .flex_shrink_0()
        .h(px(26.0))
        .px(px(pad))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .whitespace_nowrap()
        .text_size(px(text))
        .font_weight(if on { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .text_color(if on { p.text } else { p.subtext })
        .when(on, |d| d.bg(p.selected).shadow(raised()))
        .child(label.to_owned())
}

/// Boolean switch pill rendered on setting rows.
pub fn toggle_switch(
    id: impl Into<SharedString>,
    checked: bool,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    // A disabled switch keeps its on and off colours, dimmed, so on still reads as on. A white knob
    // on the light theme's pale track would not be seen dimmed, so that one is dark.
    let unseen = !enabled && !checked && !p.is_dark;
    let knob = if unseen { p.muted } else { rgba(0xffffffff) };
    let track = div()
        .id(id.into())
        .role(Role::Switch)
        .aria_toggled(if checked { Toggled::True } else { Toggled::False })
        .w(px(42.0))
        .h(px(25.0))
        .flex_shrink_0()
        .rounded_full()
        .bg(if checked { p.accent } else { p.surface1 })
        .p(px(2.5))
        .flex()
        .items_center()
        .when(checked, |d| d.justify_end())
        .child(div().size(px(20.0)).rounded_full().bg(knob).shadow(raised()))
        .when(!enabled, |d| d.opacity(DISABLED));
    if enabled { track.cursor(CursorStyle::PointingHand).on_click(on_click) } else { track }
}

/// Stepper control (`- value +`) for memory, CPUs, and disk sizing.
pub fn stepper(
    id_prefix: &str,
    value_label: &str,
    can_dec: bool,
    can_inc: bool,
    p: &Palette,
    on_dec: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_inc: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let hover = p.surface1;
    let end = |suffix: &str, glyph: &str, label: &str, can: bool| {
        div()
            .id(SharedString::from(format!("{id_prefix}-{suffix}")))
            .role(Role::Button)
            .aria_label(label.to_owned())
            .size(px(28.0))
            .flex_shrink_0()
            .rounded_full()
            .bg(p.surface0)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(15.0))
            .text_color(if can { p.text } else { p.muted })
            .child(glyph.to_owned())
            .when(!can, |d| d.opacity(DISABLED).cursor(CursorStyle::Arrow))
    };

    let mut dec = end("dec", "-", "Less", can_dec);
    if can_dec {
        dec = dec.cursor(CursorStyle::PointingHand).hover(move |s| s.bg(hover)).on_click(on_dec);
    }
    let mut inc = end("inc", "+", "More", can_inc);
    if can_inc {
        inc = inc.cursor(CursorStyle::PointingHand).hover(move |s| s.bg(hover)).on_click(on_inc);
    }

    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(dec)
        .child(
            div()
                .min_w(px(68.0))
                .text_center()
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(value_label.to_string()),
        )
        .child(inc)
}

/// Inline informational or error callout banner.
pub fn notice_banner(message: &str, is_error: bool, p: &Palette) -> Div {
    let (fg, bg) = if is_error { (p.red, p.red_bg) } else { (p.amber, p.amber_bg) };
    div()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(14.0))
        .bg(bg)
        .border_1()
        .border_color(fg)
        .px(px(14.0))
        .py(px(10.0))
        .text_size(px(13.0))
        .text_color(p.text)
        .child(message.to_string())
}

/// Extension trait for clean conditional builder chains.
pub trait DivWhenExt: Sized {
    fn when(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond { f(self) } else { self }
    }
}

impl<T> DivWhenExt for T {}

/// A line of read-only text that a click copies (through `on_click`), for logs
/// and reports: GPUI 0.2.2 has no selectable text, and a read-only selection of many lines would be
/// a text view of its own. The pointer and the hover show that it can be clicked.
pub fn copy_line(
    id: impl Into<gpui::ElementId>,
    text: &str,
    p: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> gpui::Stateful<Div> {
    let hover = p.hover_bg;
    div()
        .id(id)
        .flex_shrink_0()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .rounded(px(4.0))
        .px(px(2.0))
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.bg(hover))
        .on_click(on_click)
        .child(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor, contrast};
    use gpui::WindowAppearance;

    #[test]
    fn the_words_on_red_can_be_read_whatever_the_accent_is() {
        let rgb = |color: Rgba| u32::from(color) >> 8;
        for preset in [CustomThemeColors::dark_preset(), CustomThemeColors::light_preset()] {
            for accent in ["#1e66f5", "#ffb000"] {
                let colors = CustomThemeColors { accent: accent.to_owned(), ..preset.clone() };
                let p = Palette::build(
                    ThemeFlavor::Custom,
                    AccentColor::Blue,
                    BackdropMode::Solid,
                    &colors,
                    WindowAppearance::Light,
                );
                let seen = contrast(rgb(on_red(&p)), rgb(p.red));
                assert!(seen >= 4.5, "{accent} on {}: {seen:.2}", preset.bg);
            }
        }
    }
}
