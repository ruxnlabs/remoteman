//! The session's layer, over the picture: a bar at the top with the computer's name, the figures
//! if they are wanted, and what can be done in a session (sound, clipboard, keys the system takes
//! for itself, full screen, disconnect). The rest of the window is left clear: the picture is a
//! surface of its own under this one (`present`), so anything drawn there would lie over it.
//!
//! With "Show the bar on hover" the bar is drawn only while the pointer is near the window's top
//! edge, or while one of its menus is open.

use gpui::{AnyElement, Context, InteractiveElement, IntoElement, MouseMoveEvent, ParentElement, Styled, Window, div, px};
use remoteman_ui::components::BtnKind;
use remoteman_ui::app_window::{MenuItem, button, icon_button, menu, menu_button, moves_window};
use remoteman_viewer_app::{J, Viewer, cmd};
use serde_json::{Value, json};

/// How close to the top the pointer must come for a hidden bar to come out, in the app's units.
const REACH: f32 = 6.0;
pub const BAR: f32 = 44.0;

/// What the layer keeps between frames.
#[derive(Default)]
struct Kept {
    /// The pointer is over the bar's place (or has just reached the top edge).
    near: bool,
}

pub fn render(v: &mut Viewer, _window: &mut Window, cx: &mut Context<Viewer>) -> AnyElement {
    let p = v.palette;
    let s = v.state.o("session").clone();
    // In full screen the bar hides as with "Show the bar on hover".
    let hover = v.state.o("settings").b("hover_bar") || v.state.b("fullscreen");
    let near = v.session_data.get_or_insert_with(|| Box::new(Kept::default())).downcast_ref::<Kept>().is_some_and(|k| k.near);
    let menu_open = v.open_menu.as_deref().is_some_and(|m| m.starts_with("session."));
    let shown = !hover || near || menu_open;
    // Input goes to the computer while nothing of the app's own is in front of the session.
    let forwarding = !menu_open && v.state.o("dialog").is_null();
    let bar_over = hover && shown;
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
                let now = if k.near { y < BAR + 8.0 } else { y < REACH };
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
                // Where the bar covers the picture: nothing goes to the computer there.
                crate::input::STATE.lock().unwrap().bar = bar_over.then(|| crate::input::Rect { x: f32::from(bounds.origin.x), y: f32::from(bounds.origin.y), width: f32::from(bounds.size.width), height: BAR });
                if let Some(p) = crate::present::SCREEN.lock().unwrap().as_mut() {
                    p.place(crate::present::Place { x: f32::from(bounds.origin.x), y: f32::from(bounds.origin.y), width: f32::from(bounds.size.width), height: f32::from(bounds.size.height) });
                }
            },
        )
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        // With the title bar, the picture is under it, not behind it.
        .top(px(if hover { 0.0 } else { BAR })),
    );
    // Over the picture the pointer is the computer's: worn by this one (`input`), or drawn in
    // the picture.
    {
        root = root.child(div().absolute().left_0().right_0().bottom_0().top(px(if hover { 0.0 } else { BAR })).cursor(gpui::CursorStyle::None));
    }
    if !s.b("shown") {
        // Nothing shown yet: say so, in the middle of the dark window.
        root = root.bg(gpui::rgb(0x101010)).child(
            div().absolute().inset_0().flex().items_center().justify_center().text_size(px(13.0)).text_color(gpui::rgb(0xb0b0b0)).child(format!("Waiting for {}'s picture…", s.s("name"))),
        );
    }
    if !shown {
        return root.into_any_element();
    }

    let figures = v.state.o("settings").b("figures");
    let mut bar = div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(BAR))
        .px(px(10.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .bg(gpui::Rgba { a: 0.92, ..p.modal_bg })
        .border_b_1()
        .border_color(p.border_strong)
        // The name and the empty middle move the window, as a title bar would.
        .child(moves_window(div().h_full().flex().items_center()).text_size(px(13.0)).font_weight(gpui::FontWeight::SEMIBOLD).text_color(p.text).child(s.s("name").to_owned()));
    if figures {
        let f = s.o("figures");
        let text = format!(
            "{}{} · {:.0} fps of {:.0} Hz · {} · on screen {:.1} ms after arriving{} · {:.1} ms old · decode {:.1} ms · {:.1} Mb/s · rtt {:.1} ms · {} lost",
            f.s("decoder"),
            if f.b("hdr") { " HDR" } else { "" },
            f.n("shown"),
            f.n("refresh"),
            if f.s("timing") == "immediate" { "vsync off" } else { "vsync" },
            f.n("latency_ms"),
            if f.b("zero_copy") { " (direct scanout)" } else { "" },
            f.n("age_ms"),
            f.n("decode_ms"),
            f.n("megabits"),
            f.n("round_trip_ms"),
            f.n("lost")
        );
        // As much of them as there is room for: the buttons come first.
        bar = bar.child(moves_window(div().flex_1().min_w_0().h_full().flex().items_center()).overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(11.5)).text_color(p.subtext).child(text));
    }
    bar = bar.child(moves_window(div().flex_1().h_full()));

    // Where this display sits among the computer's: a change starts the session again.
    let placement = s.s("placement").to_owned();
    let mirror_can = v.state.o("features").b("mirror");
    let places = [("extend", "Extra display", true), ("main", "Main display", true), ("only", "Only display", true), ("mirror", "Mirror its main monitor", mirror_can)];
    let mut items = vec![MenuItem::note("Use this display as")];
    for (key, label, can) in places {
        items.push(MenuItem::new(label, Viewer::act(cx, "place", json!({"placement": key}))).checked(placement == key).enabled(can));
    }
    bar = bar.child(menu("session.display", "Display", menu_button("session-display", "Display", &p), items, v.is_open("session.display"), true, &p, Viewer::menu_open(cx, "session.display")));

    // The picture's quality: sharp text needs a decoder for 4:4:4.
    let quality = s.s("quality").to_owned();
    let sharp_can = v.state.o("decodes").b("hevc444");
    let items = vec![
        MenuItem::note("Picture quality"),
        MenuItem::new("Automatic", Viewer::act(cx, "pick", json!({"quality": "automatic"}))).checked(quality != "sharp"),
        MenuItem::new("Sharp text (4:4:4)", Viewer::act(cx, "pick", json!({"quality": "sharp"}))).checked(quality == "sharp").enabled(sharp_can),
    ];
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
    bar = bar.child(button("session-disconnect", "Disconnect", BtnKind::Danger, true, &p, Viewer::act(cx, "disconnect", Value::Null)));
    let _ = cmd;
    root.child(bar).into_any_element()
}
