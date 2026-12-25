//! The Windows GPUI session overlay, composited cleanly above the DirectComposition video
//! underlay (or shown on demand over the VRR full-screen swap chain): a floating pill at the top
//! with Windows caption buttons (Snap Layouts supported), computer name & stream format, Display,
//! Picture (including live Picture Size and Bitrate), Session/Share, Send Keys, Full Screen, and
//! Disconnect, plus an optional live Figures HUD below it.
//!
//! With "Show when the pointer is at the top" (and in full screen) the pill hides until the
//! pointer reaches the top edge or a menu is open.

use gpui::{AnyElement, Context, InteractiveElement, IntoElement, MouseMoveEvent, ParentElement, Rgba, Styled, Window, div, px, rgba};
use remoteman_ui::app_window::{MenuItem, button, icon_button, menu, menu_button, moves_window};
use remoteman_ui::components::{BtnKind, floating};
use remoteman_viewer_app::{J, Viewer};
use serde_json::{Value, json};

fn glass_bg(p: &remoteman_ui::Palette) -> Rgba {
    if p.is_dark { rgba(0x141418eb) } else { Rgba { a: 0.92, ..p.modal_bg } }
}

/// How close to the top edge the pointer must come for a hidden pill to reveal (logical px).
const REACH: f32 = 6.0;
/// Top inset and height of the floating pill (logical px).
const TOP: f32 = 8.0;
const PILL: f32 = 44.0;
/// A revealed pill stays while the pointer remains above this Y coordinate.
const STAYS: f32 = TOP + PILL + 14.0;

#[derive(Default)]
struct Kept {
    near: bool,
    last_edge_seq: u64,
}

/// Bitrate ceiling steps shown in the Picture menu (Mb/s; 0 = Automatic).
const BITRATE_CHOICES: &[u32] = &[0, 20, 50, 100, 150, 300, 500];

pub fn render(v: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>) -> AnyElement {
    let p = v.palette;
    let s = v.state.o("session").clone();
    let settings = v.state.o("settings");
    let full = v.state.b("fullscreen");
    let hover = settings.b("hover_bar") || full;

    // If the pointer touched the top edge of the dedicated VRR full-screen window, wake the pill.
    let edge_seq = remoteman_engine::bar_edge_seq();
    let near = {
        let kept = v.session_data.get_or_insert_with(|| Box::new(Kept::default())).downcast_mut::<Kept>().unwrap();
        if edge_seq != kept.last_edge_seq {
            kept.last_edge_seq = edge_seq;
            kept.near = true;
        }
        kept.near
    };

    let menu_open = v.open_menu.as_deref().is_some_and(|m| m.starts_with("session."));
    let dialog_open = !v.state.o("dialog").is_null();
    let toast_open = v.state.get("toast").and_then(Value::as_str).is_some_and(|t| !t.is_empty());
    let figures = settings.b("figures");
    let waiting = !s.b("shown");
    let shown = !hover || near || menu_open;
    let forwarding = !menu_open && !dialog_open;
    let overlay_visible = shown || figures || dialog_open || toast_open || waiting;

    // Tell the engine immediately if no pill is drawn; when drawn, the pill's canvas reports its
    // exact bounding rect on paint.
    if !shown {
        remoteman_engine::set_overlay(forwarding, None, overlay_visible);
    }

    let mut root = div()
        .id("session")
        .size_full()
        .relative()
        .on_mouse_move(cx.listener(move |v: &mut Viewer, e: &MouseMoveEvent, _, cx| {
            let y = f32::from(e.position.y);
            let kept = v.session_data.get_or_insert_with(|| Box::new(Kept::default())).downcast_mut::<Kept>();
            if let Some(k) = kept {
                let now = if k.near { y < STAYS } else { y < REACH };
                if now != k.near {
                    k.near = now;
                    cx.notify();
                }
            }
        }));

    if waiting {
        root = root.bg(Rgba { a: 1.0, ..p.main_bg }).child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.0))
                .text_color(p.muted)
                .child(format!("Waiting for {}'s picture…", s.s("name"))),
        );
    }

    if !shown {
        if figures {
            root = root.child(figures_strip(&s, &p, TOP));
        }
        return root.into_any_element();
    }

    let divider = || div().flex_shrink_0().w(px(1.0)).h(px(20.0)).mx(px(2.0)).bg(p.border_strong);

    let mut bar = div()
        .id("session-pill")
        .relative()
        .flex_shrink_0()
        .h(px(PILL))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .rounded_full()
        .bg(glass_bg(&p))
        .border_1()
        .border_color(p.border_strong)
        .shadow(floating())
        .cursor(gpui::CursorStyle::Arrow)
        .occlude()
        .child(
            gpui::canvas(
                |bounds, _, _| bounds,
                move |_, b: gpui::Bounds<gpui::Pixels>, _, _| {
                    let rect = (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height));
                    remoteman_engine::set_overlay(forwarding, Some(rect), overlay_visible);
                },
            )
            .absolute()
            .inset_0(),
        );

    // Computer name + stream format + connection dot; drags the window when not full screen.
    let title = if s.b("view_only") { format!("{} (view only)", s.s("name")) } else { s.s("name").to_owned() };
    let mut name = div().flex().flex_col().justify_center().child(
        div()
            .text_size(px(13.0))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(p.text)
            .whitespace_nowrap()
            .child(title),
    );
    if let Some([w, h, r]) = s.get("format").and_then(Value::as_array).map(Vec::as_slice)
        && w.as_u64().is_some_and(|w| w > 0)
    {
        let hdr = if s.b("hdr") { " · HDR" } else { "" };
        name = name.child(
            div()
                .text_size(px(10.5))
                .text_color(p.subtext)
                .whitespace_nowrap()
                .child(format!("{w} × {h} at {r} Hz{hdr}")),
        );
    }
    let header = div()
        .h_full()
        .px(px(6.0))
        .flex()
        .items_center()
        .gap(px(7.0))
        .child(div().w(px(8.0)).h(px(8.0)).flex_shrink_0().rounded_full().bg(p.green))
        .child(name);
    bar = bar.child(if full { header } else { moves_window(header) });
    bar = bar.child(divider());

    let features = s.o("features");
    let offers = |name: &str| features.as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(name))) || features.b(name);
    let app_features = v.state.o("features");

    // Display menu: placement, HDR, VRR, second display.
    let placement = s.s("placement").to_owned();
    let can_place = offers("placement");
    let can_mirror = app_features.b("mirror") && offers("mirror");
    let places = [
        ("extend", "Extra display", can_place),
        ("main", "Main display", can_place),
        ("only", "Only display", can_place),
        ("mirror", "Mirror its main monitor", can_mirror),
    ];
    let mut display_items = vec![MenuItem::note("Use this display as")];
    for (key, label, can) in places {
        display_items.push(MenuItem::new(label, Viewer::act(cx, "place", json!({"placement": key}))).checked(placement == key).enabled(can));
    }
    let picture_info = v.state.o("picture");
    let hdr_screen = picture_info.o("hdr").b("screen");
    let hdr_can = app_features.b("hdr") && hdr_screen && offers("hdr");
    let vrr_can = app_features.b("variable_refresh");
    display_items.push(MenuItem::note("Display features"));
    display_items.push(MenuItem::new("HDR", Viewer::act(cx, "toggle", json!({"flag": "hdr"}))).checked(settings.b("hdr") && hdr_can).enabled(hdr_can));
    display_items.push(MenuItem::new("Variable refresh rate", Viewer::act(cx, "toggle", json!({"flag": "variable-refresh"}))).checked(settings.b("variable_refresh")).enabled(vrr_can));
    if app_features.b("second_display") {
        let second_on = s.b("second");
        let second_label = if second_on { "Remove second display" } else { "Add a second display" };
        display_items.push(MenuItem::new(second_label, Viewer::act(cx, "second", json!({}))).checked(second_on).enabled(offers("displays")));
    }
    bar = bar.child(menu(
        "session.display",
        "Display",
        menu_button("session-display", "Display", &p),
        display_items,
        v.is_open("session.display"),
        true,
        &p,
        Viewer::menu_open(cx, "session.display"),
    ));

    // Picture menu: Gaming Mode, video format, live picture size, bitrate limit, adaptive downscale, figures.
    let quality = s.s("quality").to_owned();
    let decodes = v.state.o("decodes");
    let gaming = s.b("gaming");
    let can_configure = offers("configure");
    let mut pic_items = vec![
        MenuItem::new("Gaming Mode", Viewer::act(cx, "gaming", Value::Null)).checked(gaming).enabled(can_configure),
        MenuItem::note("Video format"),
        MenuItem::new("Auto", Viewer::act(cx, "pick", json!({"quality": "auto"}))).checked(quality == "auto"),
        MenuItem::new("AV1 4:2:0", Viewer::act(cx, "pick", json!({"quality": "av1"}))).checked(quality == "av1").enabled(decodes.b("av1")),
        MenuItem::new("HEVC 4:2:0", Viewer::act(cx, "pick", json!({"quality": "hevc"}))).checked(quality == "hevc").enabled(decodes.b("hevc")),
        MenuItem::new("HEVC 4:4:4 (Sharp Text)", Viewer::act(cx, "pick", json!({"quality": "sharp"}))).checked(quality == "sharp").enabled(decodes.b("hevc444")),
        MenuItem::note("Picture size"),
    ];
    let (size_idx, size_can) = (s.n("size") as usize, s.b("size_can"));
    for (n, (_, label)) in remoteman_engine::SIZES.iter().enumerate() {
        pic_items.push(MenuItem::new(*label, Viewer::act(cx, "picture-size", json!({"n": n}))).checked(size_idx == n).enabled(size_can));
    }
    pic_items.push(MenuItem::note("Bitrate limit"));
    let bitrate_now = s.n("bitrate") as u32;
    let bitrates = v.state.a("bitrates");
    for &mbps in BITRATE_CHOICES {
        let step = bitrates.iter().position(|b| b.as_u64() == Some(mbps as u64)).unwrap_or(bitrates.len().saturating_sub(1));
        let label = if mbps == 0 { "Automatic".to_owned() } else { format!("{mbps} Mb/s") };
        pic_items.push(MenuItem::new(label, Viewer::act(cx, "bitrate", json!({"step": step}))).checked(bitrate_now == mbps).enabled(can_configure));
    }
    pic_items.push(MenuItem::new("Smaller while the computer can't keep up", Viewer::act(cx, "adapt", json!({}))).checked(s.b("adapt") && s.b("adapt_can")).enabled(s.b("adapt_can")));
    pic_items.push(MenuItem::new("Show figures", Viewer::act(cx, "figures", json!({}))).checked(figures));
    bar = bar.child(menu(
        "session.picture",
        "Picture",
        menu_button("session-picture", "Picture", &p),
        pic_items,
        v.is_open("session.picture"),
        true,
        &p,
        Viewer::menu_open(cx, "session.picture"),
    ));

    // Session / Share menu: Sound, Clipboard, Mic, Camera, Send File, Bar mode, Settings.
    let address = s.s("address").to_owned();
    let mut share_items = vec![
        MenuItem::new("Sound", Viewer::act(cx, "sound", json!({}))).checked(s.b("sound")).enabled(offers("sound")),
        MenuItem::new("Shared clipboard", Viewer::act(cx, "clipboard", json!({}))).checked(s.b("clipboard")).enabled(offers("clipboard")),
        MenuItem::new("Microphone", Viewer::act(cx, "mic", json!({}))).checked(s.b("mic")).enabled(s.b("mic_can")),
        MenuItem::new("Camera", Viewer::act(cx, "camera", json!({}))).checked(s.b("camera")).enabled(s.b("camera_can")),
        MenuItem::new("Send a File…", Viewer::act(cx, "send-file", json!({}))).enabled(offers("files")),
    ];
    if !full {
        let hover_on = settings.b("hover_bar");
        share_items.push(MenuItem::note("Controls"));
        share_items.push(MenuItem::new("Show controls on hover", Viewer::act(cx, "bar-mode", json!({"hover": !hover_on}))).checked(hover_on));
    }
    share_items.push(MenuItem::note("Settings"));
    share_items.push(MenuItem::new("Settings for this computer…", Viewer::act(cx, "computer", json!({"address": address}))));
    share_items.push(MenuItem::new("Settings", Viewer::act(cx, "settings", json!({}))));
    bar = bar.child(menu(
        "session.share",
        "Session",
        icon_button("session-share", "⋯", &p),
        share_items,
        v.is_open("session.share"),
        true,
        &p,
        Viewer::menu_open(cx, "session.share"),
    ));

    // Send Keys menu.
    let view_only = s.b("view_only");
    let chords = [
        ("ctrl-alt-del", "Ctrl+Alt+Delete"),
        ("win", "Win / Super"),
        ("win-l", "Lock (Win+L)"),
        ("alt-tab", "Alt+Tab"),
        ("alt-f4", "Alt+F4"),
        ("ctrl-shift-esc", "Ctrl+Shift+Esc"),
        ("print", "Print Screen"),
    ];
    let mut key_items: Vec<MenuItem> = chords
        .iter()
        .map(|(k, label)| MenuItem::new(*label, Viewer::act(cx, "keys", json!({"keys": k}))).enabled(!view_only))
        .collect();
    key_items.push(MenuItem::note("System shortcuts"));
    key_items.push(
        MenuItem::new("Send system shortcuts", Viewer::act(cx, "toggle", json!({"flag": "shortcuts"})))
            .checked(settings.b("shortcuts"))
            .enabled(!view_only && app_features.b("system_shortcuts")),
    );
    bar = bar.child(menu(
        "session.keys",
        "Send Keys",
        icon_button("session-keys", "⌨", &p),
        key_items,
        v.is_open("session.keys"),
        true,
        &p,
        Viewer::menu_open(cx, "session.keys"),
    ));

    bar = bar.child(button(
        "session-full",
        if full { "Leave Full Screen" } else { "Full Screen" },
        BtnKind::Secondary,
        true,
        &p,
        Viewer::act(cx, "fullscreen", Value::Null),
    ));
    bar = bar.child(divider());
    bar = bar.child(button("session-disconnect", "Disconnect", BtnKind::Danger, true, &p, Viewer::act(cx, "disconnect", Value::Null)));

    // Windows caption buttons on the right of the floating pill (hidden in full screen).
    if let Some(buttons) = v.window_buttons(window, cx) {
        bar = bar.child(divider()).child(buttons);
    }

    let mut top = div()
        .absolute()
        .top(px(TOP))
        .left_0()
        .right_0()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(6.0))
        .child(bar);
    if figures {
        top = top.child(figures_pill(&s, &p));
    }
    root.child(top).into_any_element()
}

fn figures_strip(s: &Value, p: &remoteman_ui::Palette, top_px: f32) -> gpui::Div {
    div()
        .absolute()
        .top(px(top_px))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(figures_pill(s, p))
}

fn figures_pill(s: &Value, p: &remoteman_ui::Palette) -> gpui::Div {
    let f = s.o("figures");
    let way = if f.n("host_ms") > 0.0 {
        format!("computer {:.1} ms · network {:.1} ms · ", f.n("host_ms"), f.n("network_ms"))
    } else if f.n("age_ms") > 0.0 {
        format!("{:.1} ms old · ", f.n("age_ms"))
    } else {
        String::new()
    };
    let path_part = match f.s("path") { "relayed_udp" => "Relayed (UDP) · ", "relayed_tls" => "Relayed (TLS) · ", _ => "" };
    let text = format!(
        "{path_part}{}{} · {:.0} fps of {:.0} Hz · {}decode {:.1} ms · {:.1} Mb/s · rtt {:.1} ms · {:.0} lost · {:.0} replaced",
        f.s("decoder"),
        if f.b("hdr") { " HDR" } else { "" },
        f.n("shown"),
        f.n("refresh"),
        way,
        f.n("decode_ms"),
        f.n("megabits"),
        f.n("round_trip_ms"),
        f.n("lost"),
        f.n("replaced"),
    );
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
        .text_size(px(11.0))
        .text_color(p.subtext)
        .child(text)
}
