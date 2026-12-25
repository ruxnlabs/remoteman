//! The session's layer, over the picture: a pill floating at the top with the window's own
//! buttons, the computer's name, and what can be done in a session (sound, clipboard, keys the
//! system takes for itself, full screen, disconnect), and under it the figures if they are
//! wanted. The rest of the window is left clear: the picture is a surface of its own under this
//! one (`present`) and has the whole window, so anything drawn there would lie over it.
//!
//! With "Show when the pointer is at the top" (and in full screen) the pill is drawn only while
//! the pointer is near the window's top edge, or while one of its menus is open.

use gpui::{AnyElement, Context, InteractiveElement, IntoElement, MouseMoveEvent, ParentElement, Rgba, Styled, Window, div, px, rgba};
use remoteman_ui::components::{BtnKind, floating};
use remoteman_ui::app_window::{MenuItem, button, icon_button, menu, menu_button, moves_window};
use remoteman_viewer_app::{J, Viewer, cmd};
use serde_json::{Value, json};

fn glass_bg(p: &remoteman_ui::Palette) -> Rgba {
    if p.is_dark { rgba(0x141418eb) } else { Rgba { a: 0.92, ..p.modal_bg } }
}

/// How close to the top the pointer must come for a hidden pill to come out, in the app's units.
const REACH: f32 = 6.0;
/// The pill: how far below the window's top edge it floats, and how tall it is.
const TOP: f32 = 8.0;
const PILL: f32 = 44.0;
/// A pill that came out stays while the pointer is above this.
const STAYS: f32 = TOP + PILL + 14.0;

/// What the layer keeps between frames.
#[derive(Default)]
struct Kept {
    /// The pointer is over the pill's place (or has just reached the top edge).
    near: bool,
}

pub fn render(v: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>) -> AnyElement {
    let p = v.palette;
    let s = v.state.o("session").clone();
    // In full screen the pill hides as with "Show when the pointer is at the top".
    let hover = v.state.o("settings").b("hover_bar") || v.state.b("fullscreen");
    let near = v.session_data.get_or_insert_with(|| Box::new(Kept::default())).downcast_ref::<Kept>().is_some_and(|k| k.near);
    let menu_open = v.open_menu.as_deref().is_some_and(|m| m.starts_with("session."));
    let shown = !hover || near || menu_open;
    // Input goes to the computer while nothing of the app's own is in front of the session.
    let forwarding = !menu_open && v.state.o("dialog").is_null();
    {
        let mut input = crate::input::STATE.lock().unwrap();
        if input.forwarding != forwarding {
            input.forwarding = forwarding;
            drop(input);
            crate::input::wake();
        }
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
    // The session's area, as painted, goes to the picture's surface: its position takes effect
    // with this frame of the window's.
    root = root.child(
        gpui::canvas(
            |bounds, _, _| bounds,
            move |_, bounds: gpui::Bounds<gpui::Pixels>, _, _| {
                // (The pill, painted after this, says where it covers the picture.)
                crate::input::STATE.lock().unwrap().bar = None;
                if let Some(p) = crate::present::SCREEN.lock().unwrap().as_mut() {
                    p.place(crate::present::Place { x: f32::from(bounds.origin.x), y: f32::from(bounds.origin.y), width: f32::from(bounds.size.width), height: f32::from(bounds.size.height) });
                }
            },
        )
        .absolute()
        .inset_0(),
    );
    // Over the picture the pointer is the computer's: worn by this one, or drawn in the picture
    // and this one's hidden. `input` puts it on, again after GPUI puts on its own (GPUI 0.3 has no
    // hidden style to ask for), and only on Wayland: on X11 GPUI's arrow stays.
    if !s.b("shown") {
        // Nothing shown yet: say so, in the middle of the waiting surface.
        root = root.bg(Rgba { a: 1.0, ..p.main_bg }).child(
            div().absolute().inset_0().flex().items_center().justify_center().text_size(px(13.0)).text_color(p.muted).child(format!("Waiting for {}'s picture…", s.s("name"))),
        );
    }
    if !shown {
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
        // Where the pill covers the picture: nothing goes to the computer there.
        .child(
            gpui::canvas(
                |bounds, _, _| bounds,
                |_, b: gpui::Bounds<gpui::Pixels>, _, _| {
                    crate::input::STATE.lock().unwrap().bar = Some(crate::input::Rect { x: f32::from(b.origin.x), y: f32::from(b.origin.y), width: f32::from(b.size.width), height: f32::from(b.size.height) });
                },
            )
            .absolute()
            .inset_0(),
        );
    // The window's own buttons: there is no title bar in a session.
    if let Some(buttons) = v.window_buttons(window, cx) {
        bar = bar.child(buttons).child(divider());
    }
    // The computer's name over the picture's size and rate; it moves the window, as a title bar would.
    let mut name = div().flex().flex_col().justify_center().child(div().text_size(px(13.0)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(p.text).whitespace_nowrap().child(s.s("name").to_owned()));
    if let Some([w, h, r]) = s.get("format").and_then(Value::as_array).map(Vec::as_slice)
        && w.as_u64().is_some_and(|w| w > 0)
    {
        let hdr = if s.o("figures").b("hdr") { " · HDR" } else { "" };
        let gaming = if s.b("gaming_mode") { " · Gaming" } else { "" };
        name = name.child(div().text_size(px(10.5)).text_color(p.subtext).whitespace_nowrap().child(format!("{w} × {h} at {r} Hz{hdr}{gaming}")));
    }
    bar = bar.child(moves_window(div().h_full().px(px(6.0)).flex().items_center().gap(px(7.0))).child(div().w(px(8.0)).h(px(8.0)).flex_shrink_0().rounded_full().bg(p.green)).child(name));
    bar = bar.child(divider());

    let figures = v.state.o("settings").b("figures");

    // Where this display sits among the computer's: a change starts the session again.
    let placement = s.s("placement").to_owned();
    let mirror_can = v.state.o("features").b("mirror");
    let places = [("extend", "Extra display", true), ("main", "Main display", true), ("only", "Only display", true), ("mirror", "Mirror its main monitor", mirror_can)];
    let mut items = vec![MenuItem::note("Use this display as")];
    for (key, label, can) in places {
        items.push(MenuItem::new(label, Viewer::act(cx, "place", json!({"placement": key}))).checked(placement == key).enabled(can));
    }
    bar = bar.child(menu("session.display", "Display", menu_button("session-display", "Display", &p), items, v.is_open("session.display"), true, &p, Viewer::menu_open(cx, "session.display")));

    // The picture's video format: each choice needs a decoder for it.
    let quality = s.s("quality").to_owned();
    let decodes = v.state.o("decodes");
    let gaming = s.b("gaming_mode");
    let mut items = vec![
        MenuItem::new("Gaming Mode", Viewer::act(cx, "gaming-mode", Value::Null)).checked(gaming).enabled(s.b("gaming_can")),
        MenuItem::note("Video format"),
        MenuItem::new("Auto", Viewer::act(cx, "pick", json!({"quality": "auto"}))).checked(quality == "auto"),
        MenuItem::new("AV1 4:2:0", Viewer::act(cx, "pick", json!({"quality": "av1"}))).checked(quality == "av1").enabled(decodes.b("av1")),
        MenuItem::new("HEVC 4:2:0", Viewer::act(cx, "pick", json!({"quality": "hevc"}))).checked(quality == "hevc").enabled(decodes.b("hevc")),
        MenuItem::new("HEVC 4:4:4 (Sharp Text)", Viewer::act(cx, "pick", json!({"quality": "sharp"}))).checked(quality == "sharp").enabled(decodes.b("hevc444")),
        MenuItem::note("Picture size"),
    ];
    // How many pixels the computer is asked for: a change is asked of it in this session.
    let (size, size_can) = (s.n("size") as usize, s.b("size_can"));
    for (n, (_, label)) in crate::store::SIZES.iter().enumerate() {
        items.push(MenuItem::new(*label, Viewer::act(cx, "picture-size", json!({"n": n}))).checked(size == n).enabled(size_can));
    }
    // A computer whose encoder can't keep up at this size may send fewer pixels, scaled up here.
    items.push(MenuItem::new("Smaller while the computer can't keep up", Viewer::act(cx, "adapt", json!({}))).checked(s.b("adapt") && s.b("adapt_can")).enabled(s.b("adapt_can")));
    bar = bar.child(menu("session.picture", "Picture", menu_button("session-picture", "Picture", &p), items, v.is_open("session.picture"), true, &p, Viewer::menu_open(cx, "session.picture")));

    // Sound, clipboard and the rest: ticks in one menu.
    let features = s.o("features");
    let offers = |name: &str| features.as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(name))) || features.b(name);
    let mut items = Vec::new();
    for (what, label, can) in [("sound", "Sound", offers("sound")), ("clipboard", "Shared clipboard", offers("clipboard")), ("mic", "Microphone", s.b("mic_can")), ("camera", "Camera", s.b("camera_can"))] {
        items.push(MenuItem::new(label, Viewer::act(cx, what, json!({}))).checked(s.b(what)).enabled(can));
    }
    items.push(MenuItem::new("Send a File…", Viewer::act(cx, "send-file", json!({}))).enabled(offers("files")));
    items.push(MenuItem::new("Show figures", Viewer::act(cx, "figures", json!({}))).checked(figures));
    bar = bar.child(menu("session.share", "Session", icon_button("session-share", "⋯", &p), items, v.is_open("session.share"), true, &p, Viewer::menu_open(cx, "session.share")));

    let keys = [
        ("ctrl-alt-del", "Ctrl+Alt+Delete"),
        ("win", "Super / Windows"),
        ("win-l", "Lock (Super+L)"),
        ("alt-tab", "Alt+Tab"),
        ("alt-f4", "Alt+F4"),
        ("ctrl-shift-esc", "Ctrl+Shift+Esc"),
        ("print", "Print Screen"),
    ];
    let keys: Vec<MenuItem> = keys.iter().map(|(k, label)| MenuItem::new(*label, Viewer::act(cx, "keys", json!({"keys": k})))).collect();
    bar = bar.child(menu("session.keys", "Send Keys", icon_button("session-keys", "⌨", &p), keys, v.is_open("session.keys"), true, &p, Viewer::menu_open(cx, "session.keys")));

    let full = v.state.b("fullscreen");
    bar = bar.child(button("session-full", if full { "Leave Full Screen" } else { "Full Screen" }, BtnKind::Secondary, true, &p, Viewer::act(cx, "fullscreen", Value::Null)));
    bar = bar.child(divider());
    bar = bar.child(button("session-disconnect", "Disconnect", BtnKind::Danger, true, &p, Viewer::act(cx, "disconnect", Value::Null)));
    let _ = cmd;

    // The pill in the middle of the top, as wide as its controls; the figures under it.
    let mut top = div().absolute().top(px(TOP)).left_0().right_0().flex().flex_col().items_center().gap(px(6.0)).child(bar);
    if figures {
        let f = s.o("figures");
        // Where a picture's time goes, in the order it is spent: at the computer (capture to
        // the network, where the computer says), on the network, in the decoder, and from its
        // arrival here to the screen.
        let way = if f.n("host_ms") > 0.0 { format!("computer {:.1} ms · network {:.1} ms · ", f.n("host_ms"), f.n("network_ms")) } else { format!("{:.1} ms old · ", f.n("age_ms")) };
        let path_part = match f.s("path") { "relayed_udp" => "Relayed (UDP) · ", "relayed_tls" => "Relayed (TLS) · ", _ => "" };
        let text = format!(
            "{path_part}{}{} · {:.0} fps of {:.0} Hz · {} · {}decode {:.1} ms · on screen {:.1} ms after arriving{} · {:.1} Mb/s · rtt {:.1} ms · {} lost",
            f.s("decoder"),
            if f.b("hdr") { " HDR" } else { "" },
            f.n("shown"),
            f.n("refresh"),
            if f.s("timing") == "immediate" { "vsync off" } else { "vsync" },
            way,
            f.n("decode_ms"),
            f.n("latency_ms"),
            if f.b("zero_copy") { " (direct scanout)" } else { "" },
            f.n("megabits"),
            f.n("round_trip_ms"),
            f.n("lost")
        );
        top = top.child(
            div().max_w_full().px(px(12.0)).py(px(4.0)).rounded_full().bg(glass_bg(&p)).border_1().border_color(p.border_strong).shadow(floating()).overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(11.0)).text_color(p.subtext).child(text),
        );
        let wan_line = f.s("wan_line");
        if !wan_line.is_empty() {
            top = top.child(
                div().max_w_full().px(px(12.0)).py(px(4.0)).rounded_full().bg(glass_bg(&p)).border_1().border_color(p.border_strong).shadow(floating()).overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(11.0)).text_color(p.subtext).child(wan_line.to_owned()),
            );
        }
    }
    root.child(top).into_any_element()
}
