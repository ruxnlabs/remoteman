//! An app's main window in Guesthouse's look: the 44px titlebar with the window's buttons, the
//! sidebar of pages, a page of titled cards of setting rows, switches, a segmented choice, a
//! drop-down and a menu under a button, a dialog over a scrim, and a toast in the bottom right corner.
//!
//! Each part says what it draws to a test script (`drive.rs`) itself, so an app's window built
//! from them can be driven with nothing more than `drive::begin_frame`/`end_frame` around its
//! render and `drive::attach` once.

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, WindowControlArea, anchored, deferred,
    div, point, px,
};

use crate::components::{BtnKind, DivWhenExt, clickable_btn, floating, lifted, segmented, toggle_switch};
use crate::drive;
use crate::theme::Palette;
#[cfg(any(windows, target_os = "linux"))]
use crate::window_buttons::{WindowButton, window_buttons};

pub const TITLEBAR_HEIGHT: f32 = 44.0;
pub const SIDEBAR_WIDTH: f32 = 220.0;

type Handler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type Pick = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// The titlebar: over the sidebar, a dot in the accent and the title; over the page, the
/// window's minimize, maximize and close buttons (Windows' hit-test areas, so Snap Layouts work).
/// Both halves drag the window.
///
/// As Guesthouse's: each part of the window paints its own background (the sidebar's over the
/// sidebar, the page's over the page) and nothing paints under them, so the backdrop's blur shows
/// through one translucent layer; two stacked would come out nearly opaque.
#[cfg(windows)]
pub fn titlebar(title: &str, maximized: bool, p: &Palette) -> Div {
    let hook = |button: WindowButton, el: Stateful<Div>| {
        el.window_control_area(match button {
            WindowButton::Minimize => WindowControlArea::Min,
            WindowButton::Maximize => WindowControlArea::Max,
            WindowButton::Close => WindowControlArea::Close,
        })
    };
    let buttons = window_buttons(&[WindowButton::Minimize, WindowButton::Maximize, WindowButton::Close], maximized, p, &hook);
    titlebar_parts(title, None, Some(buttons), p)
}

/// What the close button does on Linux (hide the window, say, rather than end the app).
#[cfg(target_os = "linux")]
pub type OnClose = Rc<dyn Fn(&mut Window, &mut App)>;

/// The titlebar on Linux: as on Windows, with the window's buttons where the desktop's layout puts
/// them (`frame::watch_button_layout`), and the window moved, maximized and given its menu by the
/// titlebar itself (GPUI's `WindowControlArea` is Windows' hit test and does nothing here).
#[cfg(target_os = "linux")]
pub fn titlebar(title: &str, maximized: bool, layout: &crate::window_buttons::ButtonLayout, on_close: OnClose, p: &Palette) -> Div {
    // A script closes the window as the button does.
    let close = on_close.clone();
    drive::control("Close the window", Some(Rc::new(move |_: &ClickEvent, window: &mut Window, cx: &mut App| close(window, cx))));
    let hook = move |button: WindowButton, el: Stateful<Div>| {
        let on_close = on_close.clone();
        el.on_click(move |_, window, cx| match button {
            WindowButton::Minimize => window.minimize_window(),
            WindowButton::Maximize => window.zoom_window(),
            WindowButton::Close => on_close(window, cx),
        })
        // A press on a button is not the start of a move.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    };
    let side = |buttons: &[WindowButton]| (!buttons.is_empty()).then(|| div().flex().items_center().child(window_buttons(buttons, maximized, p, &hook)));
    titlebar_parts(title, side(&layout.left), side(&layout.right), p)
}

/// The width macOS's own window buttons take at the titlebar's left, where the launcher places them.
#[cfg(target_os = "macos")]
pub const TRAFFIC_LIGHTS_WIDTH: f32 = 78.0;

/// The titlebar on a Mac: as on Windows and Linux, with the system's own window buttons over the
/// sidebar's half (the window asks for them inside the bar, `TitlebarOptions`) and none on the
/// right. GPUI's `WindowControlArea` is Windows' hit test and does nothing here, so the bar starts
/// the window's move itself, and a double click zooms it as a Mac titlebar does.
#[cfg(target_os = "macos")]
pub fn titlebar(title: &str, p: &Palette) -> Div {
    titlebar_parts(title, Some(div().w(px(TRAFFIC_LIGHTS_WIDTH)).h_full().flex_shrink_0()), None, p)
}

/// The titlebar's two halves, with the window's buttons on the left (before the title) and on the
/// right, as given.
fn titlebar_parts(title: &str, left_buttons: Option<Div>, right_buttons: Option<Div>, p: &Palette) -> Div {
    drive::text(title);
    let drag = moves_window;
    let has_left = left_buttons.is_some();
    let left = drag(
        div()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(p.bar_bg)
            .border_r_1()
            .border_b_1()
            .border_color(p.border)
            .pl(px(if has_left { 8.0 } else { 16.0 }))
            .flex()
            .items_center()
            .gap(px(8.0)),
    )
    .children(left_buttons)
    .child(div().w(px(8.0)).h(px(8.0)).flex_shrink_0().rounded_full().bg(p.accent))
    .child(div().text_size(px(13.0)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).whitespace_nowrap().child(title.to_string()));
    let right = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(p.bar_bg)
        .border_b_1()
        .border_color(p.border)
        .pr(px(8.0))
        .flex()
        .items_center()
        .child(drag(div().flex_1().h_full()))
        .children(right_buttons);
    div().h(px(TITLEBAR_HEIGHT)).w_full().flex_shrink_0().flex().child(left).child(right)
}

/// The sidebar: its items in a column, at the window's left under the titlebar.
pub fn sidebar(items: Vec<AnyElement>, p: &Palette) -> Div {
    div()
        .w(px(SIDEBAR_WIDTH))
        .h_full()
        .flex_shrink_0()
        .bg(p.sidebar_bg)
        .border_r_1()
        .border_color(p.border)
        .px(px(10.0))
        .py(px(12.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .children(items)
}

/// A page in the sidebar: the accent's tint and border while it is the one shown.
pub fn nav_item(
    id: &str,
    label: &str,
    selected: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let press = drive::pressable(label, true, on_click);
    let hover = p.hover_bg;
    div()
        .id(SharedString::from(format!("nav-{id}")))
        .flex_shrink_0()
        .w_full()
        .px(px(12.0))
        .py(px(8.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(if selected { p.accent } else { gpui::rgba(0x00000000) })
        .when(selected, |d| d.bg(p.accent_bg))
        .when(!selected, |d| d.hover(move |s| s.bg(hover)))
        .cursor(CursorStyle::PointingHand)
        .on_click(move |e, w, cx| press(e, w, cx))
        .flex()
        .items_center()
        .gap(px(10.0))
        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(if selected { p.accent } else { p.muted }))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                .text_color(if selected { p.text } else { p.subtext })
                .child(label.to_string()),
        )
}

/// A page's title.
pub fn page_title(text: &str, p: &Palette) -> AnyElement {
    drive::text(text);
    div()
        .pt(px(4.0))
        .pb(px(2.0))
        .text_size(px(26.0))
        .line_height(px(30.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text)
        .child(text.to_string())
        .into_any_element()
}

/// A card of rows, with a plain-case heading above the card if it has one (Guesthouse style).
pub fn section(heading: Option<&str>, rows: Vec<AnyElement>, p: &Palette) -> AnyElement {
    let mut outer = div().w_full().min_w_0().flex_shrink_0().flex().flex_col().gap(px(6.0));
    if let Some(h) = heading {
        drive::text(h);
        outer = outer.child(
            div()
                .w_full()
                .min_h(px(28.0))
                .pl(px(6.0))
                .pr(px(4.0))
                .flex()
                .items_center()
                .child(div().min_w_0().text_size(px(14.0)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(h.to_string())),
        );
    }
    if !rows.is_empty() {
        let card = div()
            .w_full()
            .min_w_0()
            .rounded(px(18.0))
            .bg(p.card_bg)
            .border_1()
            .border_color(p.border)
            .pl(px(18.0))
            .pr(px(16.0))
            .py(px(2.0))
            .child(
                // The first row's top rule is moved up out of this box, which clips it cleanly.
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .child(div().w_full().mt(px(-1.0)).flex().flex_col().children(rows)),
            );
        outer = outer.child(card);
    }
    outer.into_any_element()
}

/// A setting row: a title and the words under it on the left, something on the right. `first`:
/// the first in its card, with no line above it.
pub fn row(title: &str, words: Option<&str>, right: Option<AnyElement>, first: bool, p: &Palette) -> AnyElement {
    drive::text(title);
    let mut left = div().flex_1().min_w_0().flex().flex_col().gap(px(2.0)).child(
        div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(title.to_string()),
    );
    if let Some(words) = words.filter(|w| !w.is_empty()) {
        for line in words.lines() {
            drive::text(line);
        }
        left = left.child(div().text_size(px(12.5)).line_height(px(17.0)).text_color(p.muted).child(words.to_string()));
    }
    div()
        .w_full()
        .min_h(px(52.0))
        .py(px(10.0))
        .when(!first, |d| d.border_t_1().border_color(p.rule))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(left)
        .children(right.map(|r| div().flex_shrink_0().flex().items_center().gap(px(8.0)).child(r)))
        .into_any_element()
}

/// Something set in a little from the row above it, on a well (a device's permissions, the
/// second factor's setup).
pub fn inset(children: Vec<AnyElement>, p: &Palette) -> AnyElement {
    div()
        .w_full()
        .mb(px(10.0))
        .ml(px(0.0))
        .rounded(px(14.0))
        .bg(p.well_bg)
        .border_1()
        .border_color(p.border)
        .px(px(14.0))
        .py(px(8.0))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .children(children)
        .into_any_element()
}

/// Small words in the secondary colour.
pub fn caption(text: &str, p: &Palette) -> AnyElement {
    for line in text.lines() {
        drive::text(line);
    }
    div().text_size(px(11.5)).line_height(px(16.0)).text_color(p.muted).child(text.to_string()).into_any_element()
}

/// Plain words, in the text's colour.
pub fn words(text: &str, p: &Palette) -> AnyElement {
    for line in text.lines() {
        drive::text(line);
    }
    div().text_size(px(13.0)).line_height(px(19.0)).text_color(p.text).child(text.to_string()).into_any_element()
}

/// A button; `label` is what it says and what a script presses.
pub fn button(
    id: &str,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    button_named(id, label, label, kind, enabled, p, on_click)
}

/// A button a script knows by another name than the words on it (`Revoke…` as `Revoke iPad`).
#[allow(clippy::too_many_arguments, reason = "button's, and its name for a script")]
pub fn button_named(
    id: &str,
    label: &str,
    name: &str,
    kind: BtnKind,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let press = drive::pressable(name, enabled, on_click);
    clickable_btn(SharedString::from(id.to_owned()), label, kind, enabled, p, move |e, w, cx| press(e, w, cx)).into_any_element()
}

/// A switch; `on_change` gets what it is switched to. `name` is what a script presses to flip it.
pub fn switch(
    id: &str,
    name: &str,
    on: bool,
    enabled: bool,
    p: &Palette,
    on_change: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let press: Handler = Rc::new(move |_, w, cx| on_change(!on, w, cx));
    drive::switch(name, on, enabled.then(|| press.clone()));
    toggle_switch(SharedString::from(id.to_owned()), on, enabled, p, move |e, w, cx| press(e, w, cx)).into_any_element()
}

/// One of a few choices, side by side (a segmented control). A script presses `NAME: CHOICE`.
pub fn choices(
    id: &str,
    name: &str,
    options: &[&str],
    selected: usize,
    enabled: bool,
    p: &Palette,
    on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let on_pick: Pick = Rc::new(on_pick);
    drive::text(&format!("choice: {name} = {}", options.get(selected).copied().unwrap_or_default()));
    let handlers: Vec<Handler> = options
        .iter()
        .enumerate()
        .map(|(i, option)| {
            let pick = on_pick.clone();
            drive::pressable(&format!("{name}: {option}"), enabled && i != selected, move |_, w, cx| pick(i, w, cx))
        })
        .collect();
    segmented(id, options, Some(selected), enabled, p, move |i| {
        let press = handlers[i].clone();
        move |e: &ClickEvent, w: &mut Window, cx: &mut App| press(e, w, cx)
    })
    .into_any_element()
}

/// A dialog over the window, on a scrim that takes the pointer: its title, what it holds, and its
/// buttons along the bottom, on the right. Put it last in the window's root (it is absolute).
pub fn dialog(title: &str, body: Vec<AnyElement>, buttons: Vec<AnyElement>, p: &Palette) -> AnyElement {
    drive::text(title);
    let card = div()
        .id("dialog")
        .w(px(440.0))
        .rounded(px(24.0))
        // Opaque, as menus and toasts are: what is under it must not show through its words.
        .bg(gpui::Rgba { a: 1.0, ..p.modal_bg })
        .shadow(lifted(p))
        .border_1()
        .border_color(p.border)
        .p(px(22.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(div().text_size(px(18.0)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title.to_string()))
        .children(body)
        .child(div().w_full().pt(px(6.0)).flex().justify_end().gap(px(8.0)).children(buttons));
    div()
        .id("dialog-scrim")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .bg(p.modal_scrim)
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .child(card)
        .into_any_element()
}

/// A floating pill of news centered at the bottom edge, with a button that closes it.
pub fn toast(message: &str, p: &Palette, on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> AnyElement {
    drive::text(message);
    let press = drive::pressable("Close the news", true, on_close);
    let hover = p.surface0;
    let pill = div()
        .id("toast")
        .occlude()
        .max_w(px(480.0))
        .rounded_full()
        .bg(gpui::Rgba { a: 1.0, ..p.modal_bg })
        .shadow(floating())
        .border_1()
        .border_color(p.border)
        .pl(px(16.0))
        .pr(px(6.0))
        .py(px(6.0))
        .flex()
        .items_center()
        .gap(px(10.0))
        .child(div().w(px(8.0)).h(px(8.0)).flex_shrink_0().rounded_full().bg(p.accent))
        .child(div().flex_1().min_w_0().text_size(px(13.0)).text_color(p.text).child(message.to_string()))
        .child(
            div()
                .id("toast-close")
                .flex_shrink_0()
                .w(px(26.0))
                .h(px(26.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(14.0))
                .text_color(p.subtext)
                .cursor(CursorStyle::PointingHand)
                .hover(move |s| s.bg(hover))
                .on_click(move |e, w, cx| press(e, w, cx))
                .child("×"),
        );
    div()
        .absolute()
        .left(px(18.0))
        .right(px(18.0))
        .bottom(px(18.0))
        .flex()
        .justify_center()
        .child(pill)
        .into_any_element()
}

/// What a menu or a drop-down is told when it opens or closes.
type OnOpen = dyn Fn(bool, &mut Window, &mut App);

/// One line of a menu: its words, whether it can be chosen, a tick before it, and what choosing it
/// does. `None` for its handler: a line of words that does nothing.
pub struct MenuItem {
    pub label: String,
    pub enabled: bool,
    pub checked: bool,
    pub on_pick: Option<Handler>,
}

impl MenuItem {
    pub fn new(label: impl Into<String>, on_pick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        Self { label: label.into(), enabled: true, checked: false, on_pick: Some(Rc::new(on_pick)) }
    }

    /// Words only, in the secondary colour (what a choice means, a key to press).
    pub fn note(label: impl Into<String>) -> Self {
        Self { label: label.into(), enabled: false, checked: false, on_pick: None }
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
}

/// A menu under a button: `button` is drawn as it is and opens it; the app keeps whether it is
/// open (`on_open` says what it should become: a press elsewhere closes it, and so does a choice).
/// A script presses `NAME` to open it, and `NAME: ITEM` to choose an item whether it is open or not.
#[allow(clippy::too_many_arguments, reason = "the button, its menu and the app's state of it")]
pub fn menu(
    id: &str,
    name: &str,
    button: Stateful<Div>,
    items: Vec<MenuItem>,
    open: bool,
    enabled: bool,
    p: &Palette,
    on_open: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let on_open: Rc<OnOpen> = Rc::new(on_open);
    let toggle = on_open.clone();
    let press = drive::pressable(name, enabled, move |_, w, cx| toggle(!open, w, cx));
    let mut button = button;
    if enabled {
        button = button.cursor(CursorStyle::PointingHand).on_click(move |e, w, cx| press(e, w, cx));
    }
    let mut lines: Vec<AnyElement> = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        let can = item.enabled && item.on_pick.is_some();
        let mut line = div()
            .id(SharedString::from(format!("{id}-item-{i}")))
            .min_h(px(32.0))
            .px(px(12.0))
            .rounded(px(12.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .text_size(px(13.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if can { p.text } else if item.on_pick.is_some() { p.muted } else { p.subtext })
            .child(div().w(px(14.0)).flex_shrink_0().text_color(p.accent).child(if item.checked { "✓" } else { "" }))
            .child(div().flex_1().min_w_0().child(item.label.clone()));
        if let Some(pick) = item.on_pick {
            let close = on_open.clone();
            let choose = drive::pressable(&format!("{name}: {}", item.label), enabled && can, move |e, w, cx| {
                close(false, w, cx);
                pick(e, w, cx);
            });
            if can {
                let hover = p.surface0;
                line = line.cursor(CursorStyle::PointingHand).hover(move |s| s.bg(hover)).on_click(move |e, w, cx| choose(e, w, cx));
            }
        } else if item.label.is_empty() {
            line = div().id(SharedString::from(format!("{id}-item-{i}"))).mx(px(12.0)).my(px(5.0)).h(px(1.0)).bg(p.rule);
        }
        lines.push(line.into_any_element());
    }
    let mut holder = div().relative().flex_shrink_0().child(button);
    if open {
        let close = on_open.clone();
        let list = div()
            .id(SharedString::from(format!("{id}-menu")))
            .occlude()
            .min_w(px(220.0))
            .max_w(px(420.0))
            .rounded(px(18.0))
            // Opaque: a list lies over controls, and they must not show through it.
            .bg(gpui::Rgba { a: 1.0, ..p.modal_bg })
            .shadow(lifted(p))
            .border_1()
            .border_color(p.border)
            .p(px(6.0))
            .flex()
            .flex_col()
            .on_mouse_down_out(move |_, w, cx| close(false, w, cx))
            .children(lines);
        holder = holder.child(
            div()
                .absolute()
                .top_full()
                .left_0()
                .child(deferred(anchored().offset(point(px(0.0), px(4.0))).snap_to_window_with_margin(px(8.0)).child(list)).with_priority(1)),
        );
    }
    holder.into_any_element()
}

/// A drop-down: the choice shown on a button, the others in a menu under it. A script presses
/// `NAME: CHOICE`; the window says `choice: NAME = CHOICE`.
#[allow(clippy::too_many_arguments, reason = "the choices and the app's state of the menu")]
pub fn dropdown(
    id: &str,
    name: &str,
    options: &[String],
    selected: usize,
    enabled: bool,
    open: bool,
    p: &Palette,
    on_open: impl Fn(bool, &mut Window, &mut App) + 'static,
    on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let shown = options.get(selected).cloned().unwrap_or_default();
    drive::text(&format!("choice: {name} = {shown}"));
    let on_pick: Pick = Rc::new(on_pick);
    let items = options
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let pick = on_pick.clone();
            MenuItem::new(o.clone(), move |_, w, cx| pick(i, w, cx)).checked(i == selected)
        })
        .collect();
    let hover = p.surface1;
    let button = div()
        .id(SharedString::from(format!("{id}-button")))
        .h(px(32.0))
        .min_w(px(180.0))
        .max_w(px(280.0))
        .px(px(14.0))
        .rounded_full()
        .bg(p.surface0)
        .border_1()
        .border_color(if open { p.accent } else { p.border })
        .when(enabled, |d| d.hover(move |s| s.bg(hover)))
        .when(!enabled, |d| d.opacity(0.5))
        .flex()
        .items_center()
        .gap(px(8.0))
        .text_size(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text)
        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().child(shown))
        .child(div().text_size(px(10.0)).text_color(p.subtext).child("▾"));
    menu(id, name, button, items, open, enabled, p, on_open)
}

/// An area that moves the window when dragged, as a title bar does (and on Linux maximizes it on
/// a double click and opens the window menu on a right click).
pub fn moves_window(d: Div) -> Div {
    let d = d.window_control_area(WindowControlArea::Drag);
    #[cfg(target_os = "linux")]
    let d = crate::client_frame::drag_to_move(d);
    #[cfg(target_os = "macos")]
    let d = d.on_mouse_down(MouseButton::Left, |e, window, _| {
        if e.click_count == 2 { window.titlebar_double_click() } else { window.start_window_move() }
    });
    d
}

/// A button with words on it and a mark that it opens a menu ("Display ▾").
pub fn menu_button(id: &str, label: &str, p: &Palette) -> Stateful<Div> {
    let hover = p.surface1;
    div()
        .id(SharedString::from(id.to_owned()))
        .flex_shrink_0()
        .h(px(32.0))
        .px(px(14.0))
        .gap(px(6.0))
        .rounded_full()
        .bg(p.surface0)
        .border_1()
        .border_color(p.border)
        .flex()
        .items_center()
        .text_size(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text)
        .hover(move |s| s.bg(hover))
        .child(label.to_owned())
        .child(div().text_size(px(10.0)).text_color(p.subtext).child("▼"))
}

/// A small round button with a sign on it (the "…" that opens a menu, a back arrow).
pub fn icon_button(id: &str, sign: &str, p: &Palette) -> Stateful<Div> {
    let hover = p.surface1;
    div()
        .id(SharedString::from(id.to_owned()))
        .flex_shrink_0()
        .w(px(32.0))
        .h(px(32.0))
        .rounded_full()
        .bg(p.surface0)
        .border_1()
        .border_color(p.border)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(14.0))
        .text_color(p.text)
        .hover(move |s| s.bg(hover))
        .child(sign.to_owned())
}
