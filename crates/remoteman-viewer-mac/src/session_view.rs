//! The session's GPUI layer over macOS's Metal `ViewerView`:
//! - In automated runs (`--host`, `--play`, `--bench`, `--opus-test`): transparent over the stream
//!   with optional stats text and compact Stats / Disconnect buttons (or a scrollable report view).
//! - While waiting for the first picture: a connecting screen with the three stages, display
//!   placement summary, optional logging-in / 6-digit pairing code, and Cancel.
//! - Once streaming: transparent over the picture, with the floating GPUI session pill at the top
//!   (macOS window buttons, computer name and format, Keys, Display, Picture, Pointer, Sound, Mic,
//!   Camera, Share/More, Disconnect), the figures strip underneath when enabled, and transfer /
//!   notice banners at the bottom.

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, CursorStyle, Div, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseMoveEvent, ParentElement, Pixels, Rgba, StatefulInteractiveElement,
    Styled, Window, canvas, div, px, rgb, rgba,
};
use remoteman_ui::app_window::{
    MenuItem, button, icon_button, menu, menu_button, moves_window,
};
use remoteman_ui::components::{BtnKind, floating};
use remoteman_ui::window_buttons::{WindowButton, window_buttons};
use remoteman_viewer_app::{J, Viewer};
use serde_json::{Value, json};

use crate::{OverlayState, RectF64, hover_near, set_hover_local, set_overlay, set_overlay_pill};

fn glass_bg(p: &remoteman_ui::Palette) -> Rgba {
    if p.is_dark { rgba(0x141418eb) } else { Rgba { a: 0.92, ..p.modal_bg } }
}

/// How close to the top the pointer must come for a hidden pill to appear, in points.
const REACH: f32 = 6.0;
/// Where the pill floats below the top edge, and its height.
const TOP: f32 = 10.0;
const PILL: f32 = 44.0;
/// Pointer stays below this to keep a revealed pill open.
const STAYS: f32 = TOP + PILL + 22.0;

pub fn render(v: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>) -> AnyElement {
    let s = v.state.o("session").clone();
    if s.b("automated") {
        return render_automated(v, &s, window, cx);
    }
    if !s.b("shown") {
        set_overlay(OverlayState { session: false, captures_all: true, visible_ui: true, pill: None });
        return render_waiting(v, &s, cx);
    }
    render_live(v, &s, window, cx)
}

// ---- Automated run (--host / --play / --bench / --opus-test) ----

fn render_automated(v: &mut Viewer, s: &Value, window: &mut Window, cx: &mut Context<Viewer>) -> AnyElement {
    let p = v.palette;
    let report = s.s("report");
    if !report.is_empty() {
        set_overlay(OverlayState { session: false, captures_all: true, visible_ui: true, pill: None });
        return div()
            .id("auto-report")
            .size_full()
            .bg(Rgba { a: 1.0, ..p.main_bg })
            .overflow_y_scroll()
            .p(px(24.0))
            .font_family(remoteman_ui::theme::monospace_family())
            .text_size(px(12.0))
            .text_color(p.text)
            .child(report.to_owned())
            .into_any_element();
    }
    if !s.b("active") {
        set_overlay(OverlayState { session: false, captures_all: true, visible_ui: true, pill: None });
        let reason = s.s("error").to_owned();
        return div()
            .id("auto-idle")
            .size_full()
            .bg(Rgba { a: 1.0, ..p.main_bg })
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.0))
            .p(px(24.0))
            .children((!reason.is_empty()).then(|| {
                div().text_size(px(13.0)).text_color(p.red).text_center().child(reason)
            }))
            .child(button(
                "auto-show-computers",
                "Show Computers",
                BtnKind::Secondary,
                true,
                &p,
                Viewer::act(cx, "exit-automated", Value::Null),
            ))
            .into_any_element();
    }

    let dialog_open = !v.state.o("dialog").is_null();
    let show_stats = s.b("show_stats");
    let fullscreen = v.state.b("fullscreen") || window.is_fullscreen();
    let visible_ui = dialog_open || show_stats || !fullscreen;
    set_overlay(OverlayState { session: true, captures_all: dialog_open, visible_ui, pill: None });
    if !visible_ui {
        return div().id("auto-session").size_full().into_any_element();
    }
    let stats_text = s.s("stats_text").to_owned();
    let controls = div()
        .id("auto-controls")
        .relative()
        .flex()
        .items_center()
        .gap(px(6.0))
        .p(px(4.0))
        .rounded_full()
        .bg(glass_bg(&p))
        .border_1()
        .border_color(p.border_strong)
        .shadow(floating())
        .occlude()
        .child(
            canvas(
                |bounds, _, _| bounds,
                |_, b: Bounds<Pixels>, _, _| {
                    set_overlay_pill(Some(RectF64 {
                        x: f64::from(f32::from(b.origin.x)),
                        y: f64::from(f32::from(b.origin.y)),
                        w: f64::from(f32::from(b.size.width)),
                        h: f64::from(f32::from(b.size.height)),
                    }));
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(button(
            "auto-stats",
            if show_stats { "Hide stats" } else { "Stats" },
            BtnKind::Secondary,
            true,
            &p,
            Viewer::act(cx, "figures", Value::Null),
        ))
        .child(button(
            "auto-disconnect",
            "Disconnect",
            BtnKind::Danger,
            true,
            &p,
            Viewer::act(cx, "disconnect", Value::Null),
        ));

    div()
        .id("auto-session")
        .size_full()
        .relative()
        .child(
            div()
                .absolute()
                .top(px(10.0))
                .left(px(10.0))
                .right(px(10.0))
                .flex()
                .items_start()
                .justify_between()
                .child(div().children((show_stats && !stats_text.is_empty()).then(|| {
                    div()
                        .p(px(8.0))
                        .rounded(px(8.0))
                        .bg(rgba(0x00000099))
                        .font_family(remoteman_ui::theme::monospace_family())
                        .text_size(px(11.0))
                        .text_color(rgb(0xFFFFFF))
                        .child(stats_text)
                })))
                .child(controls),
        )
        .into_any_element()
}

// ---- Waiting for first picture ----

fn render_waiting(v: &mut Viewer, s: &Value, cx: &mut Context<Viewer>) -> AnyElement {
    let p = v.palette;
    let name = s.s("name").to_owned();
    let address = s.s("address").to_owned();
    let stage = s.n("stage") as i32;
    let pairing = s.b("pairing");
    let logging_in = s.b("logging_in");
    let code = s.s("pairing_code").to_owned();
    let joins = s.s("joins_as").to_owned();

    let step = |title: &str, caption: String, state: i32| -> AnyElement {
        // state: 0 waiting, 1 busy, 2 done
        let badge = match state {
            2 => div()
                .w(px(22.0))
                .h(px(22.0))
                .flex_shrink_0()
                .rounded_full()
                .bg(p.green)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0x10240F))
                .child("✓"),
            1 => div()
                .w(px(22.0))
                .h(px(22.0))
                .flex_shrink_0()
                .rounded_full()
                .border_2()
                .border_color(p.accent),
            _ => div()
                .w(px(22.0))
                .h(px(22.0))
                .flex_shrink_0()
                .rounded_full()
                .border_2()
                .border_color(p.border_strong),
        };
        div()
            .flex_1()
            .min_w_0()
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(p.card_bg)
            .border_1()
            .border_color(if state == 1 { p.accent } else { p.border })
            .flex()
            .items_start()
            .gap(px(10.0))
            .child(badge)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if state == 0 { p.muted } else { p.text })
                            .child(title.to_owned()),
                    )
                    .child(div().text_size(px(11.5)).text_color(p.subtext).child(caption)),
            )
            .into_any_element()
    };

    let steps = div()
        .w_full()
        .max_w(px(720.0))
        .flex()
        .gap(px(12.0))
        .child(step(
            "Found",
            if stage >= 1 { format!("At {address}") } else { format!("Looking at {address}") },
            if stage >= 1 { 2 } else { 1 },
        ))
        .child(step(
            "Recognised",
            if stage >= 4 {
                "Its key matches the pairing".into()
            } else if pairing {
                "Pairing with its key".into()
            } else {
                "By its key".into()
            },
            if stage >= 2 { 2 } else if stage == 1 { 1 } else { 0 },
        ))
        .child(step(
            "Attach",
            if stage >= 4 { "Waiting for the picture".into() } else { "To its session".into() },
            if stage >= 2 { 1 } else { 0 },
        ));

    let mut col = div()
        .max_w(px(740.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(16.0))
        .child(
            div()
                .text_size(px(22.0))
                .font_weight(FontWeight::BOLD)
                .text_color(p.text)
                .child(format!("Connecting to {name}")),
        )
        .child(
            div()
                .text_size(px(13.5))
                .text_color(p.subtext)
                .text_center()
                .child(format!("remoteman attaches to the session that is logged in at {name}.")),
        )
        .child(steps);

    if logging_in {
        col = col.child(
            div()
                .text_size(px(13.0))
                .text_color(p.subtext)
                .text_center()
                .child(format!("{name} was locked or logged out. It is logging in for you; this takes a few seconds.")),
        );
    }

    if !code.is_empty() {
        col = col.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .py(px(6.0))
                .child(
                    div()
                        .px(px(24.0))
                        .py(px(10.0))
                        .rounded(px(10.0))
                        .bg(p.well_bg)
                        .font_family(remoteman_ui::theme::monospace_family())
                        .text_size(px(36.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(code),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(p.subtext)
                        .text_center()
                        .child(format!("{name} is waiting for its owner. Check that it shows the same code, then confirm the pairing there.")),
                ),
        );
    }

    if !joins.is_empty() {
        col = col.child(div().text_size(px(11.5)).text_color(p.muted).text_center().child(joins));
    }

    col = col.child(button(
        "connecting-cancel",
        "Cancel",
        BtnKind::Secondary,
        true,
        &p,
        Viewer::act(cx, "disconnect", Value::Null),
    ));

    div()
        .id("session-waiting")
        .size_full()
        .relative()
        .bg(p.main_bg)
        .flex()
        .items_center()
        .justify_center()
        .p(px(32.0))
        .child(
            moves_window(
                div()
                    .absolute()
                    .top_0()
                    .left(px(remoteman_ui::app_window::TRAFFIC_LIGHTS_WIDTH))
                    .right_0()
                    .h(px(44.0)),
            ),
        )
        .child(col)
        .into_any_element()
}

// ---- Live streaming session ----

fn render_live(v: &mut Viewer, s: &Value, window: &mut Window, cx: &mut Context<Viewer>) -> AnyElement {
    let p = v.palette;
    let fullscreen = v.state.b("fullscreen") || window.is_fullscreen();
    let hover_mode = v.state.o("settings").b("hover_bar") || fullscreen;
    let menu_open = v.open_menu.as_deref().is_some_and(|m| m.starts_with("session."));
    let dialog_open = !v.state.o("dialog").is_null();
    let shown = !hover_mode || hover_near() || menu_open;
    // Keep the GPUI strip as a fallback. The Metal card itself must not
    // keep the transparent view above the video visible in fullscreen.
    let figures_on = s.b("show_stats") && !s.b("metal_stats");
    let has_figures = figures_on && !s.s("figures_line").is_empty();
    let has_notes = !s.s("transfer").is_empty() || !s.s("notice").is_empty();
    let has_toast = v.state.get("toast").and_then(Value::as_str).is_some_and(|t| !t.is_empty());
    let visible_ui = shown || has_figures || menu_open || dialog_open || has_notes || has_toast;

    set_overlay(OverlayState {
        session: true,
        captures_all: menu_open || dialog_open,
        visible_ui,
        pill: None,
    });

    let mut root = div()
        .id("session-live")
        .size_full()
        .relative()
        .on_mouse_move(cx.listener(move |_v, e: &MouseMoveEvent, _, cx| {
            let y = f32::from(e.position.y);
            let was = hover_near();
            let now = if was { y < STAYS } else { y < REACH };
            if now != was {
                set_hover_local(now);
                cx.notify();
            }
        }));

    let mut top = div()
        .absolute()
        .top(px(TOP))
        .left_0()
        .right_0()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(6.0));

    if shown {
        top = top.child(build_pill(v, s, fullscreen, window, cx));
    }
    if figures_on {
        if let Some(strip) = build_figures(s, &p) {
            top = top.child(strip);
        }
    }
    root = root.child(top);

    if let Some(notes) = build_notes(s, &p) {
        root = root.child(notes);
    }

    root.into_any_element()
}

fn build_pill(
    v: &mut Viewer,
    s: &Value,
    fullscreen: bool,
    window: &mut Window,
    cx: &mut Context<Viewer>,
) -> AnyElement {
    let p = v.palette;
    let divider = || div().flex_shrink_0().w(px(1.0)).h(px(20.0)).mx(px(2.0)).bg(p.border_strong);

    let view = cx.entity().downgrade();
    let win_btns = {
        let buttons = [WindowButton::Close, WindowButton::Minimize, WindowButton::Maximize];
        let hook = move |btn: WindowButton, el: gpui::Stateful<Div>| {
            let view = view.clone();
            el.on_click(move |_, window, cx| match btn {
                WindowButton::Minimize => {
                    if fullscreen {
                        cx.hide();
                    } else {
                        window.minimize_window();
                    }
                }
                WindowButton::Maximize => window.toggle_fullscreen(),
                WindowButton::Close => {
                    let _ = view.update(cx, |v, cx| v.command(&crate::close_window_cmd(), window, cx));
                }
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        window_buttons(&buttons, fullscreen, &p, &hook)
    };

    // Computer name + stream format subtitle (draggable window handle).
    let mut title = div()
        .flex()
        .flex_col()
        .justify_center()
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .whitespace_nowrap()
                .child(s.s("name").to_owned()),
        );
    let caption = s.s("caption");
    if !caption.is_empty() {
        title = title.child(
            div()
                .text_size(px(10.5))
                .text_color(p.subtext)
                .whitespace_nowrap()
                .child(caption.to_owned()),
        );
    }
    let handle = div()
        .h_full()
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(7.0))
        .child(div().w(px(8.0)).h(px(8.0)).flex_shrink_0().rounded_full().bg(p.green))
        .child(title);
    let handle = if fullscreen { handle } else { moves_window(handle) };

    // ---- Keys menu ----
    let host_os = s.s("host_os");
    let is_mac_host = host_os == "macos";
    let mut key_items = vec![MenuItem::note("Send to the computer")];
    if is_mac_host {
        for (id, label) in [
            ("mac-tab", "Switch apps  ⌘Tab"),
            ("mac-spotlight", "Spotlight  ⌘Space"),
            ("mac-quit", "Quit app  ⌘Q"),
            ("mac-force-quit", "Force Quit…  ⌥⌘Esc"),
            ("mac-lock", "Lock screen  ⌃⌘Q"),
        ] {
            key_items.push(MenuItem::new(label, Viewer::act(cx, "keys", json!({"keys": id}))));
        }
    } else {
        for (id, label) in [
            ("ctrl-alt-del", "Ctrl+Alt+Delete"),
            ("win", "Super / Windows"),
            ("alt-tab", "Switch windows  Alt+Tab"),
            ("alt-f4", "Close window  Alt+F4"),
            ("win-l", "Lock screen  Super+L"),
            ("print", "Print Screen"),
        ] {
            key_items.push(MenuItem::new(label, Viewer::act(cx, "keys", json!({"keys": id}))));
        }
        key_items.push(MenuItem::note("Keyboard mapping"));
        key_items.push(
            MenuItem::new("PC keyboard (1:1)", Viewer::act(cx, "session-pc-keyboard", Value::Null))
                .checked(s.b("pc_keyboard")),
        );
    }
    let keys_menu = menu(
        "session.keys",
        "Keys",
        menu_button("session-keys", "Keys", &p),
        key_items,
        v.is_open("session.keys"),
        true,
        &p,
        Viewer::menu_open(cx, "session.keys"),
    );

    // ---- Display menu ----
    let placement = s.s("placement").to_owned();
    let has_mirror = s.b("has_mirror");
    let has_displays = s.b("has_displays");
    let second_shown = s.b("second_shown");
    let mut display_items = vec![
        MenuItem::note("Use this display as"),
        MenuItem::new("Extra display", Viewer::act(cx, "place", json!({"placement": "extend"}))).checked(placement == "extend"),
        MenuItem::new("Main display", Viewer::act(cx, "place", json!({"placement": "main"}))).checked(placement == "main"),
        MenuItem::new("Only display", Viewer::act(cx, "place", json!({"placement": "only"}))).checked(placement == "only"),
        MenuItem::new("Mirror its main monitor", Viewer::act(cx, "place", json!({"placement": "mirror"}))).checked(placement == "mirror").enabled(has_mirror),
        MenuItem::note("Windows"),
        MenuItem::new(if second_shown { "Remove second display" } else { "Add a second display" }, Viewer::act(cx, "second-display", Value::Null)).checked(second_shown).enabled(has_displays),
        MenuItem::new("Save thumbnail", Viewer::act(cx, "save-thumbnail", Value::Null)),
        MenuItem::new(if fullscreen { "Exit Full Screen  ⌃⌘F" } else { "Enter Full Screen  ⌃⌘F" }, Viewer::act(cx, "fullscreen", Value::Null)),
    ];
    let _ = &mut display_items;
    let display_menu = menu("session.display", "Display", menu_button("session-display", "Display", &p), display_items, v.is_open("session.display"), true, &p, Viewer::menu_open(cx, "session.display"));

    // ---- Picture menu ----
    let profile = s.s("profile").to_owned();
    let gaming = s.s("gaming_mode");
    let label = match gaming {
        "turningOn" => "Starting Gaming Mode…",
        "turningOff" => "Restoring picture settings…",
        "restoreFailed" => "Retry restoring picture settings",
        _ => "Gaming Mode",
    };
    let mut pic_items = vec![
        MenuItem::new(label, Viewer::act(cx, "gaming-mode", Value::Null))
            .checked(gaming == "on")
            .enabled(s.b("has_configure") && matches!(gaming, "on" | "off" | "restoreFailed")),
        MenuItem::note("Video format"),
    ];
    for (key, lbl) in [
        ("auto", "Auto"),
        ("av1", "AV1 4:2:0"),
        ("hevc", "HEVC 4:2:0"),
        ("sharp", "HEVC 4:4:4 (Sharp Text)"),
    ] {
        pic_items.push(
            MenuItem::new(lbl, Viewer::act(cx, "pick", json!({"quality": key})))
                .checked(profile == key),
        );
    }

    // Picture size
    pic_items.push(MenuItem::note("Picture size"));
    if s.b("window_fitted") {
        pic_items.push(MenuItem::new("Match window size now", Viewer::act(cx, "match-window", Value::Null)));
    }
    let size_idx = s.n("size") as usize;
    for (i, item) in s.a("sizes").iter().enumerate() {
        pic_items.push(
            MenuItem::new(item.s("text"), Viewer::act(cx, "picture-size", json!({"n": i})))
                .checked(i == size_idx),
        );
    }

    // Adapt + HDR + Refresh + Bitrate
    let can_adapt = s.b("adapt_can");
    pic_items.push(
        MenuItem::new("Smaller while computer can't keep up", Viewer::act(cx, "adapt", Value::Null))
            .checked(s.b("adapt") && can_adapt)
            .enabled(can_adapt),
    );

    let can_hdr = s.b("can_hdr");
    let hdr_label = if s.b("stream_hdr") {
        "HDR (on now)"
    } else if can_hdr {
        "HDR (next connection)"
    } else {
        "HDR (not supported on this display)"
    };
    pic_items.push(
        MenuItem::new(hdr_label, Viewer::act(cx, "session-hdr", Value::Null))
            .checked(s.b("hdr_pref") && can_hdr)
            .enabled(can_hdr),
    );
    if s.b("can_metalfx") {
        pic_items.push(
            MenuItem::new("MetalFX upscaling", Viewer::act(cx, "session-metalfx", Value::Null))
                .checked(s.b("metalfx")),
        );
    }

    let max_hz = s.n("max_hz") as i64;
    if max_hz > 60 {
        pic_items.push(MenuItem::note("Refresh rate"));
        let full_hz = s.b("full_refresh");
        pic_items.push(
            MenuItem::new(format!("{max_hz} Hz (this display)"), Viewer::act(cx, "session-refresh", json!({"full": true})))
                .checked(full_hz),
        );
        pic_items.push(
            MenuItem::new("60 Hz", Viewer::act(cx, "session-refresh", json!({"full": false})))
                .checked(!full_hz),
        );
    }

    pic_items.push(MenuItem::note("Bitrate limit"));
    let bitrate_can = s.b("has_configure");
    let bitrate_now = s.n("bitrate_limit") as i64;
    for choice in s.a("bitrates") {
        let bits = choice.n("bits") as i64;
        pic_items.push(
            MenuItem::new(choice.s("text"), Viewer::act(cx, "session-bitrate", json!({"bits": bits})))
                .checked(bitrate_now == bits)
                .enabled(bitrate_can),
        );
    }

    pic_items.push(MenuItem::note("Overlay"));
    pic_items.push(
        MenuItem::new("Show figures  ⌥⌘I", Viewer::act(cx, "figures", Value::Null))
            .checked(s.b("show_stats")),
    );

    let picture_menu = menu(
        "session.picture",
        "Picture",
        menu_button("session-picture", "Picture", &p),
        pic_items,
        v.is_open("session.picture"),
        true,
        &p,
        Viewer::menu_open(cx, "session.picture"),
    );

    // ---- Pointer menu ----
    let captured = s.b("pointer_captured");
    let local_ptr = s.b("local_pointer");
    let capture_label = if s.b("cursor_prediction") {
        "Captured with prediction (⌃⌥ to release)"
    } else {
        "Captured (⌃⌥ to release)"
    };
    let ptr_items = vec![
        MenuItem::note("Pointer movement"),
        MenuItem::new("Normal", Viewer::act(cx, "session-pointer", json!({"captured": false})))
            .checked(!captured),
        MenuItem::new(capture_label, Viewer::act(cx, "session-pointer", json!({"captured": true})))
            .checked(captured),
        MenuItem::note("Cursor"),
        MenuItem::new("Draw pointer on this Mac (next connection)", Viewer::act(cx, "session-local-pointer", Value::Null))
            .checked(local_ptr),
    ];
    let pointer_menu = menu(
        "session.pointer",
        "Pointer",
        menu_button("session-pointer", "Pointer", &p),
        ptr_items,
        v.is_open("session.pointer"),
        true,
        &p,
        Viewer::menu_open(cx, "session.pointer"),
    );

    // ---- Sound menu (toggle + mute + volume levels) ----
    let sound_can = s.b("has_sound");
    let sound_on = s.b("sound");
    let vol_avail = s.b("volume_available");
    let vol_muted = s.b("volume_muted");
    let vol_pct = (s.n("volume_level") * 100.0).round() as i32;
    let mut sound_items = vec![
        MenuItem::new("Play computer's sound", Viewer::act(cx, "sound", Value::Null))
            .checked(sound_on)
            .enabled(sound_can),
    ];
    if vol_avail {
        let heading = if s.b("uses_local_volume") { "Playback volume" } else { "System volume" };
        sound_items.push(MenuItem::note(heading));
        sound_items.push(
            MenuItem::new(
                if vol_muted { "Unmute" } else { "Mute" },
                Viewer::act(cx, "volume-mute", Value::Null),
            )
            .checked(vol_muted),
        );
        for pct in [100, 75, 50, 25, 10] {
            sound_items.push(
                MenuItem::new(
                    format!("{pct}%"),
                    Viewer::act(cx, "volume-set", json!({"level": f64::from(pct) / 100.0})),
                )
                .checked(!vol_muted && (vol_pct - pct).abs() <= 6),
            );
        }
    }
    let sound_btn = toggle_pill_btn(
        "session-sound-btn",
        if !sound_on { "Sound" } else if vol_muted { "Muted" } else { "Sound" },
        sound_on && !vol_muted,
        sound_can,
        &p,
    );
    let sound_menu = menu(
        "session.sound",
        "Sound",
        sound_btn,
        sound_items,
        v.is_open("session.sound"),
        sound_can,
        &p,
        Viewer::menu_open(cx, "session.sound"),
    );

    // ---- Direct Mic & Camera toggles ----
    let mic_can = s.b("has_mic");
    let mic_on = s.b("mic");
    let mic_btn = direct_toggle_btn(
        "session-mic",
        "Mic",
        mic_on,
        mic_can,
        &p,
        Viewer::act(cx, "mic", Value::Null),
    );

    let cam_can = s.b("has_camera");
    let cam_on = s.b("camera");
    let cam_btn = direct_toggle_btn(
        "session-cam",
        "Cam",
        cam_on,
        cam_can,
        &p,
        Viewer::act(cx, "camera", Value::Null),
    );

    // ---- Share / More menu (clipboard, send files, figures, transfers) ----
    let mut share_items = vec![
        MenuItem::new("Shared clipboard", Viewer::act(cx, "clipboard", Value::Null))
            .checked(s.b("clipboard"))
            .enabled(s.b("has_clipboard")),
        MenuItem::new("Send files…", Viewer::act(cx, "send-file", Value::Null))
            .enabled(s.b("has_files")),
        MenuItem::new("Show figures  ⌥⌘I", Viewer::act(cx, "figures", Value::Null))
            .checked(s.b("show_stats")),
    ];
    let transfer_text = s.s("transfer");
    if !transfer_text.is_empty() {
        share_items.push(MenuItem::note(transfer_text));
        if s.b("transfer_moving") {
            share_items.push(MenuItem::new("Cancel file transfer", Viewer::act(cx, "cancel-transfer", Value::Null)));
        }
    }
    let share_menu = menu(
        "session.share",
        "Share",
        icon_button("session-share", "⋯", &p),
        share_items,
        v.is_open("session.share"),
        true,
        &p,
        Viewer::menu_open(cx, "session.share"),
    );

    let _ = window;
    let bar = div()
        .id("session-pill")
        .relative()
        .flex_shrink_0()
        .h(px(PILL))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(5.0))
        .rounded_full()
        .bg(glass_bg(&p))
        .border_1()
        .border_color(p.border_strong)
        .shadow(floating())
        .cursor(CursorStyle::Arrow)
        .occlude()
        .child(
            canvas(
                |bounds, _, _| bounds,
                |_, b: Bounds<Pixels>, _, _| {
                    set_overlay_pill(Some(RectF64 {
                        x: f64::from(f32::from(b.origin.x)),
                        y: f64::from(f32::from(b.origin.y)),
                        w: f64::from(f32::from(b.size.width)),
                        h: f64::from(f32::from(b.size.height)),
                    }));
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(win_btns)
        .child(divider())
        .child(handle)
        .child(divider())
        .child(keys_menu)
        .child(display_menu)
        .child(picture_menu)
        .child(pointer_menu)
        .child(divider())
        .child(sound_menu)
        .child(mic_btn)
        .child(cam_btn)
        .child(share_menu)
        .child(divider())
        .child(button(
            "session-disconnect",
            "Disconnect",
            BtnKind::Danger,
            true,
            &p,
            Viewer::act(cx, "disconnect", Value::Null),
        ));

    bar.into_any_element()
}

fn toggle_pill_btn(
    id: &'static str,
    label: &str,
    active: bool,
    enabled: bool,
    p: &remoteman_ui::Palette,
) -> gpui::Stateful<Div> {
    let hover = p.hover_bg;
    let mut el = div()
        .id(id)
        .flex_shrink_0()
        .h(px(32.0))
        .px(px(12.0))
        .gap(px(5.0))
        .rounded_full()
        .bg(if active { p.accent_bg } else { p.surface0 })
        .border_1()
        .border_color(if active { p.accent } else { p.border })
        .flex()
        .items_center()
        .text_size(px(13.0))
        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .text_color(if active { p.accent } else { p.text })
        .child(label.to_owned())
        .child(div().text_size(px(9.0)).text_color(p.subtext).child("▼"));
    if !enabled {
        el = el.opacity(0.45);
    } else {
        el = el.cursor(CursorStyle::PointingHand).hover(move |s| s.bg(hover));
    }
    el
}

fn direct_toggle_btn(
    id: &'static str,
    label: &str,
    active: bool,
    enabled: bool,
    p: &remoteman_ui::Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> AnyElement {
    let hover = p.hover_bg;
    let mut el = div()
        .id(id)
        .flex_shrink_0()
        .h(px(32.0))
        .px(px(12.0))
        .rounded_full()
        .bg(if active { p.accent_bg } else { p.surface0 })
        .border_1()
        .border_color(if active { p.accent } else { p.border })
        .flex()
        .items_center()
        .text_size(px(13.0))
        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
        .text_color(if active { p.accent } else { p.text })
        .child(label.to_owned());
    if !enabled {
        el = el.opacity(0.45);
    } else {
        el = el
            .cursor(CursorStyle::PointingHand)
            .hover(move |s| s.bg(hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(on_click);
    }
    el.into_any_element()
}

fn build_figures(s: &Value, p: &remoteman_ui::Palette) -> Option<AnyElement> {
    let line = s.s("figures_line");
    if line.is_empty() {
        return None;
    }
    Some(
        div()
            .max_w_full()
            .px(px(12.0))
            .py(px(4.0))
            .rounded_full()
            .bg(glass_bg(p))
            .border_1()
            .border_color(p.border_strong)
            .shadow(floating())
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .font_family(remoteman_ui::theme::monospace_family())
            .text_size(px(11.0))
            .text_color(p.subtext)
            .child(line.to_owned())
            .into_any_element(),
    )
}

fn build_notes(s: &Value, p: &remoteman_ui::Palette) -> Option<AnyElement> {
    let transfer = s.s("transfer");
    let notice = s.s("notice");
    if transfer.is_empty() && notice.is_empty() {
        return None;
    }
    let note_pill = |text: &str, warn: bool| {
        div()
            .max_w(px(520.0))
            .px(px(14.0))
            .py(px(7.0))
            .rounded_full()
            .bg(glass_bg(p))
            .border_1()
            .border_color(if warn { p.amber } else { p.border_strong })
            .shadow(floating())
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if warn { p.amber } else { p.text })
            .text_center()
            .child(text.to_owned())
            .into_any_element()
    };
    let mut stack = div()
        .absolute()
        .bottom(px(18.0))
        .left_0()
        .right_0()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(6.0));
    if !transfer.is_empty() {
        stack = stack.child(note_pill(transfer, s.b("transfer_failed")));
    }
    if !notice.is_empty() {
        stack = stack.child(note_pill(notice, true));
    }
    Some(stack.into_any_element())
}
