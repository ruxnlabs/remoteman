//! Guesthouse's unified window shell: the 52px title bar with centered segmented tabs and OS-native
//! window buttons, the floating bottom switcher bar, tinted icon tiles, and the full-window shell
//! container that keeps one translucent backdrop layer behind the page.

use std::rc::Rc;

#[cfg(windows)]
use gpui::WindowControlArea;
use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement,
    ParentElement, Pixels, Rgba, Role, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Window, div, px,
};

use crate::app_window::moves_window;
use crate::components::{DivWhenExt, floating, raised, segment};
use crate::drive;
use crate::theme::Palette;
#[cfg(any(windows, target_os = "linux"))]
use crate::window_buttons::{WindowButton, window_buttons};

#[cfg(target_os = "linux")]
pub use crate::app_window::OnClose;
#[cfg(target_os = "linux")]
pub use crate::window_buttons::ButtonLayout;

/// Height of the unified title bar.
pub const TITLE_BAR_HEIGHT: f32 = 52.0;
/// Height of pills and round icon buttons inside the title bar.
pub const PILL_HEIGHT: f32 = 32.0;
/// Left inset reserved for macOS traffic-light buttons when not fullscreen.
pub const MAC_TRAFFIC_LIGHTS: f32 = 92.0;
/// Default distance between the floating bottom bar and the bottom edge of the window.
pub const FLOATING_BAR_OFFSET: f32 = 16.0;

const SIDE_PAD: f32 = 14.0;
const LINUX_RIGHT_PAD: f32 = 10.0;
const STEP: f32 = 8.0;
const BAR_GAP: f32 = 12.0;
const PILL_PAD: f32 = 13.0;
const FLOAT_ITEM_HEIGHT: f32 = 34.0;
const FLOAT_SIDE_INSET: f32 = 24.0;
const FLOAT_ITEM_GAP: f32 = 2.0;

/// Click handler used by [`TabItem`], [`bar_pill`], [`round_button`], and [`FloatingBarItem`].
pub type Handler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// OS-appropriate window chrome passed to [`title_bar`].
pub struct TitleBarChrome {
    #[cfg(target_os = "linux")]
    pub buttons: ButtonLayout,
    #[cfg(target_os = "linux")]
    pub on_close: OnClose,
    pub maximized: bool,
    pub corner: Pixels,
    pub fullscreen: bool,
}

impl TitleBarChrome {
    /// Creates macOS chrome, dropping the traffic-light inset in fullscreen.
    #[cfg(target_os = "macos")]
    pub fn macos(fullscreen: bool) -> Self {
        Self { maximized: false, corner: px(0.0), fullscreen }
    }

    /// Creates Windows chrome with OS caption hit-test areas on the right.
    #[cfg(windows)]
    pub fn windows(maximized: bool) -> Self {
        Self { maximized, corner: px(0.0), fullscreen: false }
    }

    /// Creates Linux chrome using the desktop's button layout and client-frame corner radius.
    #[cfg(target_os = "linux")]
    pub fn linux(buttons: ButtonLayout, maximized: bool, corner: Pixels, on_close: OnClose) -> Self {
        Self { buttons, on_close, maximized, corner, fullscreen: false }
    }

    /// Horizontal insets reserved at the left and right edges of [`title_bar`].
    pub fn sides(&self) -> (f32, f32) {
        #[cfg(target_os = "macos")]
        return compute_sides(SidesTarget::MacOs, self.fullscreen, 0, 0);
        #[cfg(windows)]
        return compute_sides(SidesTarget::Windows, self.fullscreen, 0, 3);
        #[cfg(target_os = "linux")]
        return compute_sides(SidesTarget::Linux, self.fullscreen, self.buttons.left.len(), self.buttons.right.len());
    }
}

#[cfg(not(target_os = "linux"))]
impl Default for TitleBarChrome {
    fn default() -> Self {
        Self { maximized: false, corner: px(0.0), fullscreen: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
enum SidesTarget {
    MacOs,
    Windows,
    Linux,
}

fn buttons_span(count: usize) -> f32 {
    if count == 0 { 0.0 } else { crate::window_buttons::taken(count) + STEP }
}

fn compute_sides(target: SidesTarget, fullscreen: bool, left_count: usize, right_count: usize) -> (f32, f32) {
    match target {
        SidesTarget::MacOs => (if fullscreen { SIDE_PAD } else { MAC_TRAFFIC_LIGHTS }, SIDE_PAD),
        SidesTarget::Windows => (SIDE_PAD, buttons_span(right_count)),
        SidesTarget::Linux => (SIDE_PAD + buttons_span(left_count), LINUX_RIGHT_PAD + buttons_span(right_count)),
    }
}

/// One tab inside [`title_bar`]'s centered segmented control.
pub struct TabItem {
    pub id: String,
    pub label: String,
    pub selected: bool,
    pub on_click: Handler,
}

impl TabItem {
    /// Creates a tab item backed by a click handler.
    pub fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        selected: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self { id: id.into(), label: label.into(), selected, on_click: Rc::new(on_click) }
    }
}

/// The unified 52px title bar: optional left control, centered segmented tabs, right controls, and
/// OS-native caption buttons where the system draws none.
pub fn title_bar(
    left: Option<AnyElement>,
    tabs: Vec<TabItem>,
    right: Vec<AnyElement>,
    chrome: &TitleBarChrome,
    p: &Palette,
) -> Div {
    let (left_inset, right_inset) = chrome.sides();
    #[cfg(target_os = "linux")]
    register_linux_close(chrome);
    let drag_area = moves_window(div().absolute().inset_0());
    let left_part = div()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .pl(px(left_inset))
        .flex()
        .items_center()
        .gap(px(STEP))
        .children(linux_left_buttons(chrome, p))
        .children(left);
    let tab_strip = (!tabs.is_empty()).then(|| render_tab_strip(tabs, p));
    let right_part = div()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .pr(px(right_inset))
        .flex()
        .items_center()
        .justify_end()
        .gap(px(STEP))
        .children(right)
        .children(right_window_buttons(chrome, p));
    div()
        .relative()
        .w_full()
        .h(px(TITLE_BAR_HEIGHT))
        .flex_shrink_0()
        .bg(p.bar_bg)
        .border_b_1()
        .border_color(p.border)
        .when(chrome.corner > px(0.0), |d| d.rounded_t(chrome.corner))
        .flex()
        .items_center()
        .gap(px(BAR_GAP))
        .child(drag_area)
        .child(left_part)
        .children(tab_strip)
        .child(right_part)
}

fn render_tab_strip(tabs: Vec<TabItem>, p: &Palette) -> Stateful<Div> {
    let text = p.text;
    let mut strip = div().id("tabs-strip").role(Role::TabList).occlude().flex_shrink_0().p(px(3.0)).rounded_full().bg(p.surface0).flex().items_center();
    for tab in tabs {
        let on_click = tab.on_click;
        let press = drive::pressable(&tab.label, true, move |e, w, cx| on_click(e, w, cx));
        let item_id = SharedString::from(format!("tab-{}", tab.id));
        strip = strip.child(
            segment(item_id, &tab.label, tab.selected, PILL_PAD, 13.0, p)
                .role(Role::Tab).occlude().cursor(CursorStyle::PointingHand)
                .when(!tab.selected, |d| d.hover(move |s| s.text_color(text)))
                .on_click(move |e, w, cx| press(e, w, cx)),
        );
    }
    strip
}

#[cfg(target_os = "linux")]
fn register_linux_close(chrome: &TitleBarChrome) {
    if chrome.buttons.left.is_empty() && chrome.buttons.right.is_empty() {
        return;
    }
    let close_for_drive = chrome.on_close.clone();
    drive::control(
        "Close the window",
        Some(Rc::new(move |_: &ClickEvent, w: &mut Window, cx: &mut App| close_for_drive(w, cx))),
    );
}

#[cfg(target_os = "linux")]
fn linux_buttons(side: &[WindowButton], maximized: bool, on_close: &OnClose, p: &Palette) -> Option<Div> {
    if side.is_empty() {
        return None;
    }
    let on_close = on_close.clone();
    let hook = move |button: WindowButton, el: Stateful<Div>| {
        let on_close = on_close.clone();
        el.on_click(move |_, window, cx| match button {
            WindowButton::Minimize => window.minimize_window(),
            WindowButton::Maximize => window.zoom_window(),
            WindowButton::Close => on_close(window, cx),
        })
    };
    Some(window_buttons(side, maximized, p, &hook))
}

#[cfg(target_os = "linux")]
fn linux_left_buttons(chrome: &TitleBarChrome, p: &Palette) -> Option<Div> {
    linux_buttons(&chrome.buttons.left, chrome.maximized, &chrome.on_close, p)
        .map(|d| d.absolute().top_0().left(px(LINUX_RIGHT_PAD)).h_full())
}

#[cfg(not(target_os = "linux"))]
fn linux_left_buttons(_chrome: &TitleBarChrome, _p: &Palette) -> Option<Div> {
    None
}

#[cfg(windows)]
fn right_window_buttons(chrome: &TitleBarChrome, p: &Palette) -> Option<Div> {
    let hook = |button: WindowButton, el: Stateful<Div>| {
        el.window_control_area(match button {
            WindowButton::Minimize => WindowControlArea::Min,
            WindowButton::Maximize => WindowControlArea::Max,
            WindowButton::Close => WindowControlArea::Close,
        })
    };
    let buttons = window_buttons(&[WindowButton::Minimize, WindowButton::Maximize, WindowButton::Close], chrome.maximized, p, &hook);
    Some(buttons.absolute().top_0().right_0().h_full())
}

#[cfg(target_os = "linux")]
fn right_window_buttons(chrome: &TitleBarChrome, p: &Palette) -> Option<Div> {
    linux_buttons(&chrome.buttons.right, chrome.maximized, &chrome.on_close, p)
        .map(|d| d.absolute().top_0().right(px(LINUX_RIGHT_PAD)).h_full())
}

#[cfg(target_os = "macos")]
fn right_window_buttons(_chrome: &TitleBarChrome, _p: &Palette) -> Option<Div> {
    None
}

/// A 32px pill button for the title bar (e.g. `All Computers`).
pub fn bar_pill(id: impl Into<SharedString>, label: &str, active: bool, p: &Palette, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    let press = drive::pressable(label, true, on_click);
    let hover = p.surface1;
    div()
        .id(id.into()).role(Role::Button).aria_label(label.to_owned()).aria_selected(active)
        .occlude().relative().flex_shrink_0().h(px(PILL_HEIGHT)).px(px(PILL_PAD)).rounded_full()
        .bg(if active { p.selected } else { p.surface0 }).when(active, |d| d.shadow(raised()))
        .flex().items_center().justify_center().gap(px(7.0)).whitespace_nowrap()
        .text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(p.text)
        .cursor(CursorStyle::PointingHand).when(!active, |d| d.hover(move |s| s.bg(hover)))
        .on_click(move |e, w, cx| press(e, w, cx)).child(label.to_owned())
}

/// A 32px round icon button for the title bar (e.g. Search or More).
pub fn round_button(id: impl Into<SharedString>, glyph: &str, aria_label: &str, active: bool, p: &Palette, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    let press = drive::pressable(aria_label, true, on_click);
    let hover = p.surface1;
    div()
        .id(id.into()).role(Role::Button).aria_label(aria_label.to_owned()).aria_selected(active)
        .occlude().size(px(PILL_HEIGHT)).flex_shrink_0().rounded_full()
        .bg(if active { p.selected } else { p.surface0 }).when(active, |d| d.shadow(raised()))
        .flex().items_center().justify_center().text_size(px(15.0)).font_weight(FontWeight::MEDIUM).text_color(p.text)
        .cursor(CursorStyle::PointingHand).when(!active, |d| d.hover(move |s| s.bg(hover)))
        .on_click(move |e, w, cx| press(e, w, cx)).child(glyph.to_owned())
}

/// One item in [`floating_bar`].
pub struct FloatingBarItem {
    pub id: String,
    pub label: Option<String>,
    pub aria_label: String,
    pub icon: Option<AnyElement>,
    pub status_dot: Option<Rgba>,
    pub selected: bool,
    pub muted: bool,
    pub on_click: Handler,
}

/// Guesthouse's centered floating bottom bar pill, with scrollable items, cut-out status dots, and
/// an optional trailing action button separated by a thin rule.
pub fn floating_bar(
    items: Vec<FloatingBarItem>,
    trailing: Option<AnyElement>,
    bottom_offset: f32,
    p: &Palette,
) -> Div {
    let row = div()
        .id("floating-bar-items")
        .min_w_0()
        .overflow_x_scroll()
        .flex()
        .items_center()
        .gap(px(FLOAT_ITEM_GAP))
        .children(items.into_iter().map(|item| floating_bar_item(item, p)));
    let mut pill = div()
        .id("floating-bar")
        .occlude()
        .max_w_full()
        .min_w_0()
        .p(px(4.0))
        .rounded_full()
        .bg(p.float)
        .border_1()
        .border_color(p.border)
        .shadow(floating())
        .flex()
        .items_center()
        .child(row);
    if let Some(trailing) = trailing {
        pill = pill
            .child(div().flex_shrink_0().w(px(1.0)).h(px(18.0)).mx(px(5.0)).bg(p.surface1))
            .child(div().flex_shrink_0().child(trailing));
    }
    div().absolute().left(px(FLOAT_SIDE_INSET)).right(px(FLOAT_SIDE_INSET)).bottom(px(bottom_offset)).flex().justify_center().child(pill)
}

fn floating_bar_item(item: FloatingBarItem, p: &Palette) -> Stateful<Div> {
    let hover = p.surface0;
    let ring = if item.selected { p.on_float(p.selected) } else { p.float };
    let has_label = item.label.is_some();
    let click = item.on_click;
    let press = drive::pressable(&item.aria_label, true, move |e, w, cx| click(e, w, cx));
    let color = match (item.selected, item.muted) {
        (true, _) => p.text,
        (false, true) => p.muted,
        (false, false) => p.subtext,
    };
    let lead = (item.icon.is_some() || item.status_dot.is_some()).then(|| {
        div()
            .relative()
            .size(px(24.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .children(item.icon)
            .children(item.status_dot.map(|dot| {
                div().absolute().right(px(-2.0)).bottom(px(-2.0)).size(px(11.0)).rounded_full().bg(dot).border_2().border_color(ring)
            }))
    });
    div()
        .id(SharedString::from(format!("bar-{}", item.id)))
        .role(Role::Button)
        .aria_label(item.aria_label)
        .aria_selected(item.selected)
        .flex_shrink_0()
        .h(px(FLOAT_ITEM_HEIGHT))
        .pl(px(if lead.is_some() { 5.0 } else { 14.0 }))
        .pr(px(if has_label { 14.0 } else { 5.0 }))
        .rounded_full()
        .flex()
        .items_center()
        .gap(px(8.0))
        .whitespace_nowrap()
        .text_size(px(13.0))
        .font_weight(if item.selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .text_color(color)
        .cursor(CursorStyle::PointingHand)
        .when(item.selected, |d| d.bg(p.selected).shadow(raised()))
        .when(!item.selected, |d| d.hover(move |s| s.bg(hover)))
        .on_click(move |e, w, cx| press(e, w, cx))
        .children(lead)
        .children(item.label)
}

/// A crisp tinted icon tile for machines, hosts, and devices.
pub fn icon_tile(bg: Rgba, glyph: &str, size: f32, round: bool) -> Div {
    let text_size = (size * 0.48).max(10.0);
    div()
        .size(px(size))
        .flex_shrink_0()
        .when(round, |d| d.rounded_full())
        .when(!round, |d| d.rounded(px((size * 0.28).round())))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(text_size))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(gpui::rgba(0xffffffff))
        .child(glyph.to_owned())
}

/// Full-window shell container: title bar on top, single translucent `main_bg` layer behind the
/// content, optional floating bottom bar, and overlays last.
pub fn shell_window(
    titlebar: Div,
    content: AnyElement,
    floating_bar: Option<Div>,
    overlays: Vec<AnyElement>,
    p: &Palette,
) -> Div {
    div()
        .size_full()
        .relative()
        .overflow_hidden()
        .text_color(p.text)
        .flex()
        .flex_col()
        .child(titlebar)
        .child(div().flex_1().min_h_0().w_full().relative().bg(p.main_bg).overflow_hidden().child(content).children(floating_bar))
        .children(overlays)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_constants_match_guesthouse() {
        assert_eq!(TITLE_BAR_HEIGHT, 52.0);
        assert_eq!(PILL_HEIGHT, 32.0);
        assert_eq!(MAC_TRAFFIC_LIGHTS, 92.0);
        assert_eq!(FLOATING_BAR_OFFSET, 16.0);
    }

    #[test]
    fn sides_geometry_per_platform() {
        assert_eq!(compute_sides(SidesTarget::MacOs, false, 0, 0), (92.0, 14.0));
        assert_eq!(compute_sides(SidesTarget::MacOs, true, 0, 0), (14.0, 14.0));
        let one = crate::window_buttons::taken(1) + STEP;
        let three = crate::window_buttons::taken(3) + STEP;
        assert_eq!(compute_sides(SidesTarget::Windows, false, 0, 3), (14.0, three));
        assert_eq!(compute_sides(SidesTarget::Linux, false, 0, 0), (14.0, 10.0));
        assert_eq!(compute_sides(SidesTarget::Linux, false, 1, 3), (14.0 + one, 10.0 + three));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_chrome_drops_traffic_lights_in_fullscreen() {
        assert_eq!(TitleBarChrome::macos(false).sides(), (MAC_TRAFFIC_LIGHTS, SIDE_PAD));
        assert_eq!(TitleBarChrome::macos(true).sides(), (SIDE_PAD, SIDE_PAD));
        assert!(!TitleBarChrome::default().fullscreen);
    }

    #[cfg(windows)]
    #[test]
    fn windows_chrome_reserves_three_caption_buttons() {
        let chrome = TitleBarChrome::windows(true);
        assert!(chrome.maximized);
        assert_eq!(chrome.sides(), (SIDE_PAD, buttons_span(3)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_chrome_respects_layout_sides() {
        let layout = ButtonLayout::parse("close:minimize,maximize");
        let chrome = TitleBarChrome::linux(layout, false, px(12.0), Rc::new(|_, _| {}));
        assert_eq!(chrome.corner, px(12.0));
        assert_eq!(chrome.sides(), (SIDE_PAD + buttons_span(1), LINUX_RIGHT_PAD + buttons_span(2)));
    }
}
