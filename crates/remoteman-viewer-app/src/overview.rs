//! Focused Overview page for one paired computer, modeled on Guesthouse's `overview/`
//! (masthead with live status chip and single primary action, 2-column hero stage with play button
//! and compact details card).

use gpui::{
    AnyElement, Bounds, Context, CursorStyle, Div, FontWeight, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, PathBuilder, Pixels, Rgba, Role, StatefulInteractiveElement, Styled, StyledImage, Window,
    canvas, div, img, point, px, rgba,
};
use remoteman_ui::app_window::{MenuItem, button, icon_button, menu};
use remoteman_ui::components::{BtnKind, DivWhenExt, large_btn, pill_badge};
use remoteman_ui::{Palette, drive, shell};
use serde_json::{Value, json};

use crate::localized_format;
use crate::pages::{os_glyph, os_tint};
use crate::view::{J, Viewer, cmd, label};
use remoteman_ui::app_window::button_named;

const STAGE_BG: u32 = 0x0a0a0bff;
const STAGE_RADIUS: f32 = 20.0;
const PLAY_SIZE: f32 = 72.0;

/// Filter applied to the All Computers grid when more than three computers are paired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComputerFilter {
    All,
    Online,
    Asleep,
}

impl ComputerFilter {
    pub(crate) const ALL: [Self; 3] = [Self::All, Self::Online, Self::Asleep];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::All => label("All", "Alle"),
            Self::Online => "Online",
            Self::Asleep => label("Asleep", "Ruhezustand"),
        }
    }

    pub(crate) fn matches(self, c: &Value) -> bool {
        match self {
            Self::All => true,
            Self::Online => is_online(c),
            Self::Asleep => c.s("reach") == "asleep",
        }
    }
}

/// Short display address (prefers engine's `short`, otherwise strips default `:7791` port).
pub(crate) fn short_address(c: &Value) -> String {
    let short = c.s("short");
    if !short.is_empty() {
        return short.to_owned();
    }
    let addr = c.s("address");
    addr.strip_suffix(":7791").unwrap_or(addr).to_owned()
}

/// Whether the computer should offer Wake and Connect as its primary action.
pub(crate) fn needs_wake(c: &Value) -> bool {
    matches!(c.s("reach"), "asleep" | "unreachable") && c.b("wakeable")
}

/// Whether the computer counts as online for summaries and filters.
pub(crate) fn is_online(c: &Value) -> bool {
    c.b("connected") || c.s("reach") == "online"
}

/// Live status label for badges, card overlays, and detail rows.
pub(crate) fn status_label(c: &Value) -> &'static str {
    if c.b("connected") {
        label("Connected now", "Verbunden")
    } else if c.b("pairing") {
        label("Pairing pending", "Kopplung ausstehend")
    } else {
        match c.s("reach") {
            "online" => "Online",
            "asleep" => label("Asleep", "Im Ruhezustand"),
            "unreachable" => label("Not reachable", "Nicht erreichbar"),
            _ => label("Unknown", "Unbekannt"),
        }
    }
}

/// Status indicator dot color for a computer.
pub(crate) fn status_dot(c: &Value, p: &Palette) -> Rgba {
    if c.b("connected") {
        p.live
    } else {
        match c.s("reach") {
            "online" => p.live,
            "asleep" => p.amber,
            "unreachable" => p.red,
            _ => p.muted,
        }
    }
}

/// Pill badge colors matching the computer's live state.
fn status_chip_colors(c: &Value, p: &Palette) -> (Rgba, Rgba) {
    if c.b("connected") || c.s("reach") == "online" {
        (p.green, p.green_bg)
    } else if c.s("reach") == "asleep" || c.b("pairing") {
        (p.amber, p.amber_bg)
    } else if c.s("reach") == "unreachable" {
        (p.red, p.red_bg)
    } else {
        (p.muted, p.surface0)
    }
}

/// Compact "Last used" value for cards and detail rows.
pub(crate) fn last_used_value(c: &Value) -> String {
    if c.b("connected") {
        label("Now", "Jetzt").to_owned()
    } else if c.s("last").is_empty() {
        label("Never", "Nie").to_owned()
    } else {
        c.s("last").to_owned()
    }
}

/// Compact relative timestamp for narrow computer card footers (`"2 min ago"` -> `"2m"`).
fn compact_last_used(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.is_empty() {
        return String::new();
    }
    if lower == "yesterday" || lower == "gestern" {
        return "1d".to_owned();
    }
    if lower == "just now" || lower == "now" || lower == "jetzt" {
        return label("now", "jetzt").to_owned();
    }
    let parts: Vec<&str> = lower.split_whitespace().collect();
    if parts.len() == 3 && parts[2] == "ago" && parts[0].chars().all(|ch| ch.is_ascii_digit()) {
        let unit = match parts[1] {
            "s" | "sec" | "secs" | "second" | "seconds" => "s",
            "m" | "min" | "mins" | "minute" | "minutes" => "m",
            "h" | "hr" | "hrs" | "hour" | "hours" => "h",
            "d" | "day" | "days" => "d",
            "w" | "wk" | "wks" | "week" | "weeks" => "w",
            "mo" | "month" | "months" => "mo",
            _ => return trimmed.to_owned(),
        };
        return format!("{}{unit}", parts[0]);
    }
    trimmed.to_owned()
}

/// Single-line status metadata shown on compact computer cards.
pub(crate) fn card_status_line(c: &Value) -> String {
    if c.b("connected") || c.b("pairing") {
        return status_label(c).to_owned();
    }
    let compact = compact_last_used(c.s("last"));
    if compact.is_empty() {
        status_label(c).to_owned()
    } else {
        format!("{} · {compact}", status_label(c))
    }
}

/// A `34px` header button whose accessible `drive` name can differ from its visual text.
pub(crate) fn large_button_named(
    id: &str,
    text: &str,
    name: &str,
    kind: BtnKind,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let press = drive::pressable(name, enabled, on_click);
    large_btn(gpui::SharedString::from(id.to_owned()), text, kind, enabled, p, move |e, w, cx| press(e, w, cx)).into_any_element()
}

/// Primary engine command (`connect` or `wake`) for a computer.
pub(crate) fn primary_command(c: &Value) -> Value {
    let address = c.s("address");
    if needs_wake(c) {
        cmd("wake", json!({"address": address}))
    } else {
        cmd("connect", json!({"address": address}))
    }
}

/// Render the focused Overview page for the computer at `address`.
pub(crate) fn render(v: &Viewer, cx: &mut Context<Viewer>, address: &str) -> AnyElement {
    let p = v.palette;
    let Some(c) = v.state.a("computers").iter().find(|c| c.s("address") == address).cloned() else {
        return div().into_any_element();
    };
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(18.0))
        .child(masthead(v, cx, &c, &p))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_stretch()
                .gap(px(16.0))
                .child(stage(v, cx, &c, &p))
                .child(details_card(cx, &c, &p)),
        )
        .into_any_element()
}

fn masthead(v: &Viewer, cx: &mut Context<Viewer>, c: &Value, p: &Palette) -> Div {
    let name = c.s("name").to_owned();
    let address = c.s("address").to_owned();
    let (chip_fg, chip_bg) = status_chip_colors(c, p);
    let state_text = status_label(c);
    drive::text(&name);
    drive::text(state_text);

    let last_meta = if c.b("connected") {
        label("Connected now", "Jetzt verbunden").to_owned()
    } else if c.s("last").is_empty() {
        label("Never used", "Noch nicht verwendet").to_owned()
    } else {
        localized_format!("Last used {}", "Zuletzt verwendet {}", c.s("last"))
    };
    let meta = [c.s("os_name").to_owned(), short_address(c), last_meta]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    drive::text(&meta);

    let mut menu_items = vec![MenuItem::new(
        label("Edit Address…", "Adresse bearbeiten …"),
        Viewer::act(cx, "edit-address", json!({"address": address})),
    )];
    if c.b("wakeable") {
        menu_items.push(MenuItem::new(
            label("Send Wake Signal", "Wecksignal senden"),
            Viewer::act(cx, "wake-only", json!({"address": address})),
        ));
    }
    menu_items.extend([
        MenuItem::note(""),
        MenuItem::new(
            label("Forget…", "Entfernen …"),
            Viewer::act(cx, "forget", json!({"address": address})),
        ),
    ]);
    let more = menu(
        "ov-more",
        &localized_format!("More for {name}", "Weitere Aktionen für {name}"),
        icon_button("ov-more-button", "⋯", p),
        menu_items,
        v.is_open("ov-more"),
        true,
        p,
        Viewer::menu_open(cx, "ov-more"),
    );

    let (btn_text, btn_name, command) = if needs_wake(c) {
        (
            label("Wake and Connect", "Aufwecken und verbinden"),
            localized_format!("Wake and connect {name}", "{name} aufwecken und verbinden"),
            cmd("wake", json!({"address": address})),
        )
    } else if c.b("pairing") {
        (
            label("Pair", "Koppeln"),
            localized_format!("Pair {name}", "{name} koppeln"),
            cmd("connect", json!({"address": address})),
        )
    } else {
        (
            label("Connect", "Verbinden"),
            localized_format!("Connect {name}", "Mit {name} verbinden"),
            cmd("connect", json!({"address": address})),
        )
    };
    let primary = large_button_named(
        "ov-primary",
        btn_text,
        &btn_name,
        BtnKind::Primary,
        true,
        p,
        cx.listener(move |v, _, window, cx| v.command(&command, window, cx)),
    );

    div()
        .w_full()
        .min_w_0()
        .min_h(px(56.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(28.0))
                                .line_height(px(33.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .truncate()
                                .child(name),
                        )
                        .child(pill_badge(state_text, chip_fg, chip_bg, true)),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(p.muted)
                        .truncate()
                        .child(meta),
                ),
        )
        .child(div().flex_shrink_0().flex().items_center().gap(px(8.0)).child(more).child(primary))
}

fn stage(v: &Viewer, cx: &mut Context<Viewer>, c: &Value, p: &Palette) -> impl IntoElement {
    let name = c.s("name").to_owned();
    let command = primary_command(c);
    let accent = p.accent;
    let picture = v.platform.thumbnail(c.s("id"));
    let has_picture = picture.is_some();
    let dim_picture = has_picture && matches!(c.s("reach"), "asleep" | "unreachable") && !c.b("connected");
    let play_words = if needs_wake(c) {
        label("Click to wake", "Zum Aufwecken klicken")
    } else if c.b("pairing") {
        label("Click to pair", "Zum Koppeln klicken")
    } else {
        label("Click to connect", "Zum Verbinden klicken")
    };
    let aria = if needs_wake(c) {
        localized_format!("Wake and connect {name}", "{name} aufwecken und verbinden")
    } else {
        localized_format!("Connect {name}", "Mit {name} verbinden")
    };
    let os_name = c.s("os_name").to_owned();
    let press = drive::pressable(&aria, true, cx.listener(move |v, _, window, cx| v.command(&command, window, cx)));

    div()
        .id("computer-stage")
        .role(Role::Button)
        .aria_label(aria)
        .flex_1()
        .min_w(px(340.0))
        .min_h(px(296.0))
        .relative()
        .rounded(px(STAGE_RADIUS))
        .overflow_hidden()
        .when(!has_picture, |d| d.bg(rgba(STAGE_BG)))
        .border_1()
        .border_color(p.border)
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.border_color(accent))
        .on_click(move |e, w, cx| press(e, w, cx))
        .children(picture.map(|pic| {
            img(pic)
                .absolute()
                .inset_0()
                .size_full()
                .rounded(px(STAGE_RADIUS - 1.0))
                .object_fit(ObjectFit::Cover)
        }))
        .when(dim_picture, |d| {
            d.child(div().absolute().inset_0().rounded(px(STAGE_RADIUS - 1.0)).bg(rgba(0x0a0a0b99)))
        })
        .child(play_overlay(play_words))
        .when(!os_name.is_empty(), |d| {
            d.child(
                div()
                    .absolute()
                    .left(px(14.0))
                    .bottom(px(14.0))
                    .h(px(26.0))
                    .px(px(12.0))
                    .rounded_full()
                    .bg(rgba(0x0e0e10b8))
                    .flex()
                    .items_center()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgba(0xffffffff))
                    .child(os_name),
            )
        })
}

fn play_overlay(words: &str) -> Div {
    div()
        .relative()
        .px(px(24.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(14.0))
        .text_center()
        .text_size(px(15.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgba(0xffffffff))
        .child(
            div()
                .size(px(PLAY_SIZE))
                .rounded_full()
                .bg(rgba(0xfffffff0))
                .flex()
                .items_center()
                .justify_center()
                .child(play_triangle(26.0, rgba(0x181a28ff))),
        )
        .child(words.to_owned())
}

fn play_triangle(size: f32, color: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window, _| {
            let c = bounds.center();
            let half_h = px(size * 0.44);
            let left = c.x - px(size * 0.28);
            let right = c.x + px(size * 0.42);
            let mut path = PathBuilder::fill();
            path.move_to(point(left, c.y - half_h));
            path.line_to(point(right, c.y));
            path.line_to(point(left, c.y + half_h));
            path.close();
            if let Ok(built) = path.build() {
                window.paint_path(built, color);
            }
        },
    )
    .size(px(size))
}

fn details_card(cx: &mut Context<Viewer>, c: &Value, p: &Palette) -> Div {
    let address = c.s("address").to_owned();
    let system_val = div()
        .flex()
        .items_center()
        .gap(px(7.0))
        .child(shell::icon_tile(os_tint(c.s("os")), os_glyph(c.s("os")), 20.0, false))
        .child(div().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(c.s("os_name").to_owned()))
        .into_any_element();
    let status_val = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(div().size(px(7.0)).flex_shrink_0().rounded_full().bg(status_dot(c, p)))
        .child(div().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(p.text).child(status_label(c)))
        .into_any_element();
    let addr_text = div()
        .text_size(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text)
        .truncate()
        .child(short_address(c))
        .into_any_element();
    let used_text = div()
        .text_size(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text)
        .child(last_used_value(c))
        .into_any_element();

    let settings_btn = button(
        "ov-settings",
        label("Computer Settings…", "Computereinstellungen …"),
        BtnKind::Secondary,
        true,
        p,
        cx.listener(move |v, _, window, cx| {
            v.viewing_computer = Some(address.clone());
            v.command(&cmd("computer", json!({"address": address})), window, cx);
        }),
    );

    div()
        .w(px(280.0))
        .flex_shrink_0()
        .rounded(px(18.0))
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .p(px(18.0))
        .flex()
        .flex_col()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .pb(px(6.0))
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(label("Details", "Details")),
                )
                .child(detail_row(label("System", "System"), system_val, true, p))
                .child(detail_row(label("Address", "Adresse"), addr_text, false, p))
                .child(detail_row(label("Status", "Status"), status_val, false, p))
                .child(detail_row(label("Last Used", "Zuletzt"), used_text, false, p)),
        )
        .child(div().w_full().pt(px(4.0)).flex().justify_start().child(settings_btn))
}

fn detail_row(key: &str, value: AnyElement, first: bool, p: &Palette) -> Div {
    drive::text(key);
    div()
        .w_full()
        .min_h(px(38.0))
        .py(px(7.0))
        .when(!first, |d| d.border_t_1().border_color(p.rule))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(div().flex_shrink_0().text_size(px(13.0)).text_color(p.muted).child(key.to_owned()))
        .child(div().min_w_0().flex().justify_end().child(value))
}

/// Subtle dark neutral surface behind online computer preview cards without thumbnails.
fn online_preview_bg() -> Rgba {
    rgba(0x121215ff)
}

/// One computer card on the All Computers grid.
pub(crate) fn computer_card(v: &Viewer, cx: &mut Context<Viewer>, i: usize, c: &Value, width: f32) -> AnyElement {
    let p = v.palette;
    let accent = p.accent;
    let name = c.s("name").to_owned();
    let address = c.s("address").to_owned();
    let online = is_online(c);
    let state_text = status_label(c);
    drive::text(&name);

    let os_name = c.s("os_name").to_owned();
    let preview = v.platform.thumbnail(c.s("id")).map(|picture| {
        img(picture).absolute().inset_0().size_full().rounded(px(12.0)).object_fit(ObjectFit::Cover)
    });
    let has_preview = preview.is_some();
    let calm_bg = match (has_preview, online) {
        (true, _) => rgba(0x00000000),
        (false, true) => online_preview_bg(),
        (false, false) => p.surface0,
    };
    let dim_preview = has_preview && !online && !c.b("connected");
    let tag_bg = if online || has_preview { rgba(0x00000078) } else { p.surface1 };
    let tag_fg = if online || has_preview { rgba(0xffffffff) } else { p.muted };
    let os_pill = (!os_name.is_empty()).then(|| {
        div()
            .absolute()
            .left(px(8.0))
            .bottom(px(8.0))
            .px(px(8.0))
            .py(px(2.0))
            .rounded_full()
            .bg(tag_bg)
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(tag_fg)
            .child(os_name)
    });
    let fallback_label = (!has_preview).then(|| {
        div()
            .text_size(px(13.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if online { rgba(0xffffffd9) } else { p.muted })
            .child(state_text)
    });

    let open_addr = address.clone();
    let cmd_for_dbl = primary_command(c);
    let on_preview_click = cx.listener(move |v, e: &gpui::ClickEvent, window, cx| {
        if e.click_count() >= 2 {
            v.command(&cmd_for_dbl, window, cx);
        } else {
            v.open_overview(open_addr.clone(), window, cx);
        }
    });
    let thumbnail = div()
        .id(gpui::SharedString::from(format!("card-preview-{i}")))
        .role(Role::Button)
        .aria_label(format!("{name}, {state_text}"))
        .relative()
        .w_full()
        .h(px(124.0))
        .rounded(px(13.0))
        .overflow_hidden()
        .border_1()
        .border_color(rgba(0x00000000))
        .bg(calm_bg)
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::PointingHand)
        .hover(move |s| s.border_color(accent))
        .on_click(on_preview_click)
        .children(preview)
        .when(dim_preview, |d| {
            d.child(div().absolute().inset_0().rounded(px(12.0)).bg(rgba(0x0a0a0b88)))
        })
        .children(fallback_label)
        .children(os_pill);

    let line = card_status_line(c);
    let about = div()
        .flex_1()
        .min_w_0()
        .child(div().text_size(px(14.5)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).truncate().child(name.clone()))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(12.5))
                .text_color(p.muted)
                .child(div().size(px(7.0)).flex_shrink_0().rounded_full().bg(status_dot(c, &p)))
                .child(div().min_w_0().truncate().child(line)),
        );

    let action = if needs_wake(c) {
        button_named(&format!("wake-{i}"), label("Wake", "Wecken"), &localized_format!("Wake and connect {name}", "{name} aufwecken und verbinden"), BtnKind::Secondary, true, &p, Viewer::act(cx, "wake", json!({"address": address})))
    } else if c.b("pairing") {
        button_named(&format!("connect-{i}"), label("Pair", "Koppeln"), &localized_format!("Pair {name}", "{name} koppeln"), BtnKind::Secondary, true, &p, Viewer::act(cx, "connect", json!({"address": address})))
    } else {
        button_named(&format!("connect-{i}"), label("Connect", "Verbinden"), &localized_format!("Connect {name}", "Mit {name} verbinden"), BtnKind::Secondary, true, &p, Viewer::act(cx, "connect", json!({"address": address})))
    };

    let id = format!("more-{i}");
    let mut items = vec![
        MenuItem::new(label("Settings for this computer…", "Computereinstellungen …"), Viewer::act(cx, "computer", json!({"address": address}))),
        MenuItem::new(label("Edit address…", "Adresse bearbeiten …"), Viewer::act(cx, "edit-address", json!({"address": address}))),
    ];
    if c.b("wakeable") {
        items.push(MenuItem::new(label("Send wake signal", "Wecksignal senden"), Viewer::act(cx, "wake-only", json!({"address": address}))));
    }
    items.extend([
        MenuItem::note(""),
        MenuItem::new(label("Forget…", "Entfernen …"), Viewer::act(cx, "forget", json!({"address": address}))),
    ]);
    let more = menu(&id, &localized_format!("More for {name}", "Weitere Aktionen für {name}"), icon_button(&format!("{id}-button"), "⋯", &p), items, v.is_open(&id), true, &p, Viewer::menu_open(cx, &id));

    let bottom = div()
        .w_full()
        .pt(px(10.0))
        .px(px(4.0))
        .pb(px(4.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(shell::icon_tile(os_tint(c.s("os")), os_glyph(c.s("os")), 32.0, false))
        .child(about)
        .child(div().flex_shrink_0().flex().items_center().gap(px(4.0)).child(action).child(more));

    let selected = cfg!(target_os = "macos") && v.selected == address;
    div()
        .id(gpui::SharedString::from(format!("card-{i}")))
        .w(px(width))
        .min_w_0()
        .rounded(px(20.0))
        .bg(p.card_bg)
        .border_1()
        .border_color(if selected { p.accent } else { p.border })
        .p(px(8.0))
        .flex()
        .flex_col()
        .child(thumbnail)
        .child(bottom)
        .into_any_element()
}

/// Floating bottom switcher bar for paired computers, rendered ONLY on a computer's Overview or
/// per-computer Settings page (never on the All Computers grid or global Settings).
pub(crate) fn floating_bar(v: &Viewer, cx: &mut Context<Viewer>) -> Option<Div> {
    if v.state.b("sessionWindow") || v.failed.is_some() {
        return None;
    }
    let kind = v.state.o("screen").s("kind");
    if !(kind == "computer" || v.is_overview()) {
        return None;
    }
    let computers = v.state.a("computers");
    if computers.is_empty() {
        return None;
    }
    let p = v.palette;
    let active_addr = v.active_computer();
    let items: Vec<shell::FloatingBarItem> = computers
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let name = c.s("name").to_owned();
            let address = c.s("address").to_owned();
            let reach = c.s("reach");
            let selected = active_addr.as_deref() == Some(address.as_str());
            let target = address.clone();
            let view = cx.entity().downgrade();
            shell::FloatingBarItem {
                id: format!("computer-{i}"),
                label: Some(name.clone()),
                aria_label: name,
                icon: Some(shell::icon_tile(os_tint(c.s("os")), os_glyph(c.s("os")), 24.0, false).into_any_element()),
                status_dot: (c.b("connected") || matches!(reach, "online" | "asleep" | "unreachable")).then(|| status_dot(c, &p)),
                selected,
                muted: reach == "unreachable",
                on_click: std::rc::Rc::new(move |_, window, cx| {
                    let _ = view.update(cx, |v, cx| {
                        v.open_overview(target.clone(), window, cx);
                    });
                }),
            }
        })
        .collect();
    let trailing = shell::round_button("bar-pair", "+", label("Pair a computer", "Computer koppeln"), false, &p, Viewer::act(cx, "pair", Value::Null));
    Some(shell::floating_bar(items, Some(trailing.into_any_element()), shell::FLOATING_BAR_OFFSET, &p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_status_line_compacts_verbose_timestamps() {
        let studio = json!({ "reach": "online", "connected": false, "last": "2 min ago" });
        let linux = json!({ "reach": "online", "connected": false, "last": "yesterday" });
        let asleep = json!({ "reach": "asleep", "connected": false, "last": "3 days ago" });
        let connected = json!({ "reach": "online", "connected": true, "last": "now" });
        let pending = json!({ "reach": "online", "pairing": true, "last": "1 hour ago" });
        let never = json!({ "reach": "unreachable", "connected": false, "last": "" });
        assert_eq!(card_status_line(&studio), "Online · 2m");
        assert_eq!(card_status_line(&linux), "Online · 1d");
        assert_eq!(card_status_line(&asleep), "Asleep · 3d");
        assert_eq!(card_status_line(&connected), "Connected now");
        assert_eq!(card_status_line(&pending), "Pairing pending");
        assert_eq!(card_status_line(&never), "Not reachable");
    }
}
