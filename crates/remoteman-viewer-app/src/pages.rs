//! The pages: the computers (paired and nearby), connecting and the pages that say why there is
//! no session, Settings, and one computer's settings, beside the sidebar. The words are the
//! design's (docs/design/windows/Viewer*.dc.html), as the WinUI view had them; the look is
//! Guesthouse's (remoteman-ui).

use gpui::{
    AnyElement, ClickEvent, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Rgba, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px, rgba,
};
use remoteman_ui::app_window::{self, MenuItem, button, button_named, caption, dropdown, icon_button, menu, nav_item, page_title, row, section, switch, words};
use remoteman_ui::components::{BtnKind, pill_badge};
use remoteman_ui::{Palette, drive, text_input};
use serde_json::{Value, json};

use crate::view::{J, Viewer, cmd, pc};

/// The thumbnail's colour for a computer's system.
fn thumb(os: &str) -> Rgba {
    match os.to_lowercase().as_str() {
        "linux" => rgba(0x1E2A44FF),
        "macos" | "mac" | "darwin" => rgba(0x3A3550FF),
        "windows" => rgba(0x243B3AFF),
        _ => rgba(0x333333FF),
    }
}

/// The window under the titlebar: the sidebar and the page.
pub fn body(v: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>) -> AnyElement {
    let p = v.palette;
    let kind = v.state.o("screen").s("kind").to_owned();
    let on_settings = kind == "settings";
    let to_computers = {
        let kind = kind.clone();
        cx.listener(move |v, _: &ClickEvent, window, cx| match kind.as_str() {
            "" | "computers" => {}
            "connecting" => v.command(&cmd("cancel-connect", Value::Null), window, cx),
            _ => v.command(&cmd("back", Value::Null), window, cx),
        })
    };
    let side = app_window::sidebar(
        vec![
            nav_item("computers", "Computers", !on_settings, &p, to_computers).into_any_element(),
            nav_item("settings", "Settings", on_settings, &p, Viewer::act(cx, "settings", Value::Null)).into_any_element(),
            div().flex_1().into_any_element(),
            button("about", "About remoteman", BtnKind::Ghost, true, &p, Viewer::act(cx, "about", Value::Null)),
        ],
        &p,
    );
    let page: AnyElement = match kind.as_str() {
        "connecting" | "problem" => status(v, window, cx),
        "settings" => scroll(settings(v, cx), &p),
        "computer" => scroll(computer(v, window, cx), &p),
        _ => computers(v, cx),
    };
    div().flex_1().min_h_0().flex().child(side).child(div().flex_1().min_w_0().h_full().bg(p.main_bg).child(page)).into_any_element()
}

/// A page that scrolls, as wide as reads well.
fn scroll(children: Vec<AnyElement>, _p: &Palette) -> AnyElement {
    div()
        .id("page")
        .size_full()
        .overflow_y_scroll()
        .child(div().w_full().max_w(px(880.0)).mx_auto().px(px(32.0)).pt(px(20.0)).pb(px(32.0)).flex().flex_col().gap(px(18.0)).children(children))
        .into_any_element()
}

/// A heading over a group, in the cards' style.
fn heading(text: &str, p: &Palette) -> AnyElement {
    drive::text(text);
    div().text_size(px(11.0)).font_weight(FontWeight::SEMIBOLD).text_color(p.muted).child(text.to_uppercase()).into_any_element()
}

/// A settings row whose control may not be available yet: greyed, with a tag saying so.
fn setting(title: &str, about: &str, control: Option<AnyElement>, on: bool, first: bool, p: &Palette) -> AnyElement {
    let right: Option<AnyElement> = match (on, control) {
        (true, c) => c,
        (false, c) => Some(div().flex().items_center().gap(px(8.0)).child(pill_badge("Not available yet", p.amber, p.amber_bg, false)).children(c).into_any_element()),
    };
    let row = row(title, (!about.is_empty()).then_some(about), right, first, p);
    if on { row } else { div().opacity(0.6).child(row).into_any_element() }
}

/// A drop-down of the engine's options (`{"items": [{"text"}], "at"}`), whose change is the
/// engine's `choose`.
fn choice(v: &Viewer, cx: &Context<Viewer>, options: &Value, name: &str, choice: &'static str, address: Option<&str>, enabled: bool) -> AnyElement {
    let items: Vec<String> = options.a("items").iter().map(|i| i.s("text").to_owned()).collect();
    let id = format!("choice-{choice}");
    let address = address.map(str::to_owned);
    let pick = Viewer::with(cx, move |index: usize| cmd("choose", json!({"choice": choice, "index": index, "address": address})));
    dropdown(&id, name, &items, options.n("at") as usize, enabled, v.is_open(&id), &v.palette, Viewer::menu_open(cx, &id), pick)
}

/// A switch whose flip is the command `v`.
fn toggle(cx: &Context<Viewer>, id: &str, name: &str, on: bool, enabled: bool, p: &Palette, v: Value) -> AnyElement {
    switch(id, name, on, enabled, p, Viewer::with(cx, move |_: bool| v.clone()))
}

// ---- The computers ----

fn computers(v: &mut Viewer, cx: &mut Context<Viewer>) -> AnyElement {
    let p = v.palette;
    let list = v.state.a("computers").to_vec();
    let found = v.state.a("nearby").to_vec();
    if list.is_empty() && found.is_empty() {
        let empty = div()
            .max_w(px(420.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.0))
            .child(div().w(px(56.0)).h(px(56.0)).rounded(px(14.0)).bg(p.accent_bg).border_1().border_color(p.accent).flex().items_center().justify_center().child(div().w(px(26.0)).h(px(18.0)).rounded(px(3.0)).border_2().border_color(p.accent)))
            .child(div().text_size(px(18.0)).font_weight(FontWeight::BOLD).text_color(p.text).child({
                drive::text("No computers yet");
                "No computers yet"
            }))
            .child(div().text_center().child(words(&pc("See and use another computer's screen from this one. Pair a Linux PC, a Mac or another Windows PC that runs the remoteman host."), &p)))
            .child(button("pair", "Pair a computer", BtnKind::Primary, true, &p, Viewer::act(cx, "pair", Value::Null)));
        return div().size_full().flex().flex_col().child(div().px(px(32.0)).pt(px(20.0)).child(page_title("Computers", &p))).child(div().flex_1().flex().items_center().justify_center().px(px(32.0)).child(empty)).into_any_element();
    }
    let head = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(div().flex_1().child(page_title("Computers", &p)))
        .child(button("pair", "Pair a computer", BtnKind::Primary, true, &p, Viewer::act(cx, "pair", Value::Null)));
    let cards: Vec<AnyElement> = list.iter().enumerate().map(|(i, c)| card(v, cx, i, c)).collect();
    let grid = div().grid().grid_cols(3).gap(px(12.0)).children(cards);
    // Computers running remoteman on this network that this PC isn't paired with.
    let mut nearby: Vec<AnyElement> = Vec::new();
    for (i, near) in found.iter().enumerate() {
        let name = near.s("name");
        let address = near.s("address").to_owned();
        let about = [near.s("os_name"), "on this network", "not paired"].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" · ");
        let pair = button_named(&format!("pair-{i}"), "Pair…", &format!("Pair {name}"), BtnKind::Secondary, true, &p, Viewer::act(cx, "pair", json!({"address": address})));
        nearby.push(row(name, Some(&about), Some(pair), i == 0, &p));
    }
    if found.is_empty() {
        nearby.push(div().py(px(12.0)).child(caption("None found. A computer shows here while its remoteman host is on and it is on this network.", &p)).into_any_element());
    }
    scroll(
        vec![
            head.into_any_element(),
            div().flex().flex_col().gap(px(8.0)).child(heading("Paired computers", &p)).child(grid).into_any_element(),
            section(Some("Nearby"), nearby, &p),
            caption("A computer that is not listed can be paired by its address.", &p),
        ],
        &p,
    )
}

fn card(v: &Viewer, cx: &mut Context<Viewer>, i: usize, c: &Value) -> AnyElement {
    let p = v.palette;
    let name = c.s("name").to_owned();
    let address = c.s("address").to_owned();
    let reach = c.s("reach");
    drive::text(&name);
    let tag = div().px(px(8.0)).py(px(2.0)).rounded(px(4.0)).bg(rgba(0x00000073)).text_size(px(12.0)).text_color(rgba(0xFFFFFFFF)).child(c.s("os_name").to_owned());
    let thumbnail = div().h(px(112.0)).rounded(px(8.0)).bg(thumb(c.s("os"))).p(px(10.0)).flex().items_end().child(tag);
    let state = match reach {
        "unreachable" => "Not reachable",
        "asleep" => "Asleep",
        "online" => "Online",
        _ => "",
    };
    let used = if c.s("last").is_empty() { "never used".to_owned() } else { format!("used {}", c.s("last")) };
    let line = if c.b("connected") {
        "Connected now".to_owned()
    } else if !state.is_empty() {
        format!("{state} · {used}")
    } else {
        let mut u = used.clone();
        u[..1].make_ascii_uppercase();
        u
    };
    let dot = match reach {
        "online" => p.green,
        "unreachable" => p.red,
        "asleep" => p.amber,
        _ => p.muted,
    };
    let about = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).overflow_hidden().whitespace_nowrap().child(name.clone()))
        .child(div().flex().items_center().gap(px(6.0)).child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(dot)).child(caption(&line, &p)));
    // One that didn't answer and can be sent the waking packet is offered that.
    let wake = reach == "unreachable" && c.b("wakeable");
    let connect = if wake {
        button_named(&format!("wake-{i}"), "Wake and connect", &format!("Wake and connect {name}"), BtnKind::Secondary, true, &p, Viewer::act(cx, "wake", json!({"address": address})))
    } else {
        button_named(&format!("connect-{i}"), "Connect", &format!("Connect {name}"), BtnKind::Primary, true, &p, Viewer::act(cx, "connect", json!({"address": address})))
    };
    let id = format!("more-{i}");
    let items = vec![
        MenuItem::new("Settings for this computer…", Viewer::act(cx, "computer", json!({"address": address}))),
        MenuItem::new("Edit address…", Viewer::act(cx, "edit-address", json!({"address": address}))),
        MenuItem::note(""),
        MenuItem::new("Forget…", Viewer::act(cx, "forget", json!({"address": address}))),
    ];
    let more = menu(&id, &format!("More for {name}"), icon_button(&format!("{id}-button"), "…", &p), items, v.is_open(&id), true, &p, Viewer::menu_open(cx, &id));
    let acts = div().flex().items_center().gap(px(8.0)).child(div().flex_1().flex().child(connect)).child(more);
    let twice = cx.listener(move |v, e: &ClickEvent, window, cx| {
        if e.click_count() == 2 {
            v.command(&cmd("connect", json!({"address": address})), window, cx);
        }
    });
    div()
        .id(SharedString::from(format!("card-{i}")))
        .min_w_0()
        .rounded(px(12.0))
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .on_click(twice)
        .child(thumbnail)
        .child(about)
        .child(acts)
        .into_any_element()
}

// ---- Connecting, and why there is no session ----

type Press = Box<dyn Fn(&ClickEvent, &mut Window, &mut gpui::App)>;

fn act(cx: &Context<Viewer>, what: &str, more: Value) -> Press {
    Box::new(Viewer::act(cx, what, more))
}

/// The big sign over a status page: a ring for waiting, or a disc in a colour.
fn sign(colour: Option<Rgba>, p: &Palette) -> Div {
    match colour {
        None => div().w(px(40.0)).h(px(40.0)).rounded_full().border_4().border_color(p.accent_bg).child(div().size_full().rounded_full().border_t_4().border_color(p.accent)),
        Some(c) => div().w(px(40.0)).h(px(40.0)).rounded_full().bg(c).opacity(0.85),
    }
}

fn status(v: &mut Viewer, _window: &mut Window, cx: &mut Context<Viewer>) -> AnyElement {
    let p = v.palette;
    let s = v.state.o("screen").clone();
    let name = if s.s("name").is_empty() { s.s("address") } else { s.s("name") }.to_owned();
    let address = s.s("address").to_owned();
    let host = address.split(':').next().unwrap_or("").to_owned();
    let mut acts: Vec<AnyElement> = Vec::new();
    let mut n = 0;
    let mut add = |text: &str, on: Press, accent: bool| {
        n += 1;
        acts.push(button(&format!("status-{n}"), text, if accent { BtnKind::Primary } else { BtnKind::Secondary }, true, &p, on));
    };
    let (top, title, said): (Div, String, String);
    let mut locked: Option<AnyElement> = None;
    if s.s("kind") == "connecting" {
        let m = v.state.a("monitor");
        top = sign(None, &p);
        title = format!("Connecting to {name}");
        said = if m.len() == 3 { format!("Asking {name} for a {} × {} display at {} Hz…", m[0], m[1], m[2]) } else { String::new() };
        add("Cancel", act(cx, "cancel-connect", Value::Null), false);
    } else {
        let problem = s.o("problem");
        let told = problem.s("said").to_owned();
        let connect = |cx: &Context<Viewer>| act(cx, "connect", json!({"address": address}));
        match problem.s("kind") {
            "unreachable" => {
                top = sign(Some(p.red), &p);
                title = format!("Can't reach {name}");
                said = format!("{told} at {host}. It may be off, on another network, or its firewall may be closed to remoteman.");
                add("Try again", connect(cx), true);
                if v.state.a("computers").iter().any(|c| c.s("address") == address && c.b("wakeable")) {
                    add("Wake and connect", act(cx, "wake", json!({"address": address})), false);
                }
                add("Edit address…", act(cx, "edit-address", json!({"address": address})), false);
                add("Back", act(cx, "back", Value::Null), false);
            }
            "asleep" => {
                top = sign(Some(p.amber), &p);
                title = format!("{name} is asleep");
                said = "Waking it over the network takes a few seconds.".into();
                add("Wake and connect", act(cx, "wake", json!({"address": address})), true);
                add("Back", act(cx, "back", Value::Null), false);
            }
            "not-paired" => {
                top = sign(Some(p.amber), &p);
                title = pc(&format!("{name} doesn't know this PC"));
                said = pc("It answered, but this PC is no longer on its list of paired devices. Put it in pairing mode and pair again.");
                add("Pair again…", act(cx, "pair", json!({"address": address})), true);
                add("Back", act(cx, "back", Value::Null), false);
            }
            "changed" => {
                top = sign(Some(p.red), &p);
                title = pc(&format!("This isn't the {name} this PC paired with"));
                said = format!("Something else answered at {host}, with another key. If {name} was set up again, forget it and pair it again.");
                add("Forget…", act(cx, "forget", json!({"address": address})), false);
                add("Back", act(cx, "back", Value::Null), true);
            }
            // `remoteman connect --expect`: nothing paired to forget, only the key it was given.
            "unexpected" => {
                top = sign(Some(p.red), &p);
                title = format!("This isn't the {name} that was expected");
                said = format!("Something answered at {host} with a key other than the one remoteman was started with (--expect), so it wasn't let in.");
                add("Try again", connect(cx), false);
                add("Back", act(cx, "back", Value::Null), true);
            }
            "refused" => {
                top = sign(Some(p.red), &p);
                title = format!("{name} closed the connection");
                said = format!("It answered, and said: {told}");
                add("Connect again", connect(cx), true);
                add("Back", act(cx, "back", Value::Null), false);
            }
            "logging-in" => {
                top = sign(None, &p);
                title = format!("{name} is logging in");
                said = pc(&if told.is_empty() { "This PC tries again by itself.".to_owned() } else { format!("It said: {told}. This PC tries again by itself.") });
                add("Try now", connect(cx), true);
                add("Back", act(cx, "back", Value::Null), false);
            }
            "locked" => {
                top = sign(Some(p.muted), &p);
                title = format!("{name} is locked");
                said = told.clone();
                let field = text_input::field(&v.password_input, "Password", &p, cx);
                let remember = v.remembering();
                let flip = cx.entity().downgrade();
                let remember_switch = switch("remember", &pc("Remember it on this PC"), remember, true, &p, move |on, _, cx| {
                    let _ = flip.update(cx, |v, cx| {
                        v.remember = Some(on);
                        cx.notify();
                    });
                });
                locked = Some(
                    div()
                        .w(px(300.0))
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(field)
                        .child(div().flex().items_center().justify_between().child(words(&pc("Remember it on this PC"), &p)).child(remember_switch))
                        .into_any_element(),
                );
                add("Unlock", Box::new(cx.listener(|v, _: &ClickEvent, window, cx| v.unlock(window, cx))), true);
                add("Back", act(cx, "back", Value::Null), false);
            }
            _ => {
                top = sign(Some(p.muted), &p);
                title = format!("The session with {name} ended");
                said = told.clone();
                add("Connect again", connect(cx), true);
                add("Back", act(cx, "back", Value::Null), false);
            }
        }
    }
    drive::text(&title);
    let mut col = div()
        .max_w(px(520.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(16.0))
        .child(top)
        .child(div().text_center().text_size(px(20.0)).font_weight(FontWeight::BOLD).text_color(p.text).child(title));
    if !said.is_empty() {
        drive::text(&said);
        col = col.child(div().max_w(px(460.0)).text_center().text_size(px(13.0)).line_height(px(19.0)).text_color(p.subtext).child(said));
    }
    if let Some(l) = locked {
        col = col.child(l);
    }
    col = col.child(div().flex().gap(px(8.0)).justify_center().children(acts));
    div().size_full().flex().items_center().justify_center().px(px(32.0)).child(col).into_any_element()
}

// ---- Settings ----

fn settings(v: &mut Viewer, cx: &mut Context<Viewer>) -> Vec<AnyElement> {
    let p = v.palette;
    let s = v.state.o("settings").clone();
    let f = v.state.o("features").clone();
    let flag = |name: &str| cmd("toggle", json!({"flag": name}));
    let set = |what: &str| cmd("set", json!({"what": what}));
    let head = div().flex().flex_col().gap(px(4.0)).child(page_title("Settings", &p)).child(caption("For every computer. One computer can differ: open its own settings from the list.", &p)).into_any_element();
    let updates = updates(cx, s.get("updates").filter(|u| u.is_object()), &p);
    // The app's own look, where the engine keeps one.
    let look = s.get("look").map(|_| {
        section(
            Some("Appearance"),
            vec![
                setting("Theme", "", Some(choice(v, cx, s.o("theme"), "Theme", "theme", None, true)), true, true, &p),
                setting("Backdrop", "What shows behind the window: the desktop blurred, less of it, or nothing", Some(choice(v, cx, s.o("backdrop"), "Backdrop", "backdrop", None, true)), true, false, &p),
                setting("Accent colour", "", Some(choice(v, cx, s.o("accent"), "Accent colour", "accent", None, true)), true, false, &p),
            ],
            &p,
        )
    });
    let mut page = vec![
        head,
        section(
            Some("Session window"),
            vec![
                setting("Controls", "A title bar, or nothing but the picture with a bar that appears at the top edge", Some(choice(v, cx, s.o("controls"), "Controls", "controls", None, true)), true, true, &p),
                setting("Start in full screen", "", Some(toggle(cx, "fullscreen", "Start in full screen", s.b("fullscreen"), true, &p, cmd("start-fullscreen", Value::Null))), true, false, &p),
            ],
            &p,
        ),
        section(
            Some("Picture"),
            vec![
                setting("Default quality", &pc("Automatic picks the best stream this PC decodes on its graphics card"), Some(choice(v, cx, s.o("default_quality"), "Default quality", "default-quality", None, true)), true, true, &p),
                setting("Match this monitor's refresh rate", "Otherwise 60 Hz", Some(toggle(cx, "match-refresh", "Match this monitor's refresh rate", s.b("match_refresh"), f.b("refresh_choice"), &p, flag("match-refresh"))), f.b("refresh_choice"), false, &p),
                setting("HDR", "Used when the computer offers it and this monitor is in HDR", Some(toggle(cx, "hdr", "HDR", s.b("hdr"), f.b("hdr"), &p, flag("hdr"))), f.b("hdr"), false, &p),
            ]
            .into_iter()
            .chain(s.get("picture_timing").map(|timing| {
                setting("Picture timing", "With vsync off, a session in full screen shows each picture the moment it arrives, and may tear", Some(choice(v, cx, timing, "Picture timing", "picture-timing", None, true)), true, false, &p)
            }))
            .chain(s.get("picture_timing").map(|_| {
                setting("Variable refresh rate", "The display follows the computer's pictures, where it and this desktop can", Some(toggle(cx, "variable-refresh", "Variable refresh rate", s.b("variable_refresh"), f.b("variable_refresh"), &p, flag("variable-refresh"))), f.b("variable_refresh"), false, &p)
            }))
            .collect(),
            &p,
        ),
        section(
            Some("Keyboard"),
            vec![
                setting("Send system shortcuts to the computer", &pc("Alt+Tab, the Windows key and others, while a session is in front. Ctrl+Alt+Delete is always in Send keys."), Some(toggle(cx, "shortcuts", "Send system shortcuts to the computer", f.b("system_shortcuts") && s.b("shortcuts"), f.b("system_shortcuts"), &p, flag("shortcuts"))), f.b("system_shortcuts"), true, &p),
                setting("Release the keyboard", &pc("Gives shortcuts back to this PC, and takes them again"), Some(pill_badge("Ctrl+Alt+Shift", p.subtext, p.surface0, false).into_any_element()), f.b("release_shortcut"), false, &p),
                setting("On a Mac, Ctrl acts as Command", "Ctrl+C on this keyboard copies on a Mac, as it does here", Some(toggle(cx, "ctrl-as-command", "On a Mac, Ctrl acts as Command", s.b("ctrl_as_command"), f.b("ctrl_as_command"), &p, flag("ctrl-as-command"))), f.b("ctrl_as_command"), false, &p),
                setting(&pc("Windows key"), "Opens the overview on a Linux computer, Spotlight's key on a Mac. Another key can act as it too", Some(choice(v, cx, s.o("windows_key"), &pc("Windows key"), "windows-key", None, f.b("key_mapping"))), f.b("key_mapping"), false, &p),
            ],
            &p,
        ),
        section(
            Some("Pointer and touch"),
            vec![
                setting("Pointer", "Captured sends raw movement, which games and 3D apps need. Ctrl+Alt+Shift lets it go", Some(choice(v, cx, s.o("pointer"), "Pointer", "pointer", None, f.b("pointer_capture"))), f.b("pointer_capture"), true, &p),
                setting("Scroll direction", "", Some(choice(v, cx, s.o("scroll"), "Scroll direction", "scroll", None, f.b("scroll_direction"))), f.b("scroll_direction"), false, &p),
                setting("Game controllers go to the computer", "A controller held here plays there while this window is in front", Some(toggle(cx, "gamepad", "Game controllers go to the computer", s.b("gamepad"), f.b("gamepad"), &p, set("game-controllers"))), f.b("gamepad"), false, &p),
                setting("Send touchscreen touches as touch", "Fingers arrive as fingers, so gestures on the computer work", Some(toggle(cx, "touch", "Send touchscreen touches as touch", s.b("touch"), f.b("touch"), &p, set("touch"))), f.b("touch"), false, &p),
            ],
            &p,
        ),
        section(
            Some("Sound, microphone and camera"),
            vec![
                setting("Play the computer's sound here", "For computers paired from now on; each has its own switch", Some(toggle(cx, "sound", "Play the computer's sound here", s.b("sound"), f.b("sound"), &p, flag("sound"))), f.b("sound"), true, &p),
                setting("Let computers use this microphone", "Still switched on by you in each session", Some(toggle(cx, "microphone", "Let computers use this microphone", s.b("allow_microphone"), f.b("microphone"), &p, set("allow-microphone"))), f.b("microphone"), false, &p),
                setting("Let computers use this camera", "For calls made on the other computer", Some(toggle(cx, "camera", "Let computers use this camera", s.b("allow_camera"), f.b("camera"), &p, set("allow-camera"))), f.b("camera"), false, &p),
            ],
            &p,
        ),
        section(
            Some("Sharing"),
            vec![
                setting("Share the clipboard", "Text and images copied on either side can be pasted on the other. For computers paired from now on", Some(toggle(cx, "clipboard", "Share the clipboard", s.b("clipboard"), f.b("clipboard"), &p, flag("clipboard"))), f.b("clipboard"), true, &p),
                setting("Save received files to", s.s("folder"), Some(button_named("folder", "Change…", "Save received files to", BtnKind::Secondary, f.b("folder_choice"), &p, Viewer::act(cx, "pick-folder", Value::Null))), f.b("folder_choice"), false, &p),
            ],
            &p,
        ),
    ];
    if let Some(look) = look {
        page.insert(1, look);
    }
    page.extend(updates);
    page.push(div().flex().child(button("about-link", "remoteman 0.1 · About", BtnKind::Ghost, true, &p, Viewer::act(cx, "about", Value::Null))).into_any_element());
    page
}

/// The viewer's own updates, where the platform has them (Linux, opened from an AppImage):
/// what is ready or available, Check now, and the switch to install them by themselves.
fn updates(cx: &Context<Viewer>, u: Option<&Value>, p: &Palette) -> Option<AnyElement> {
    let u = u?;
    let mut rows = Vec::new();
    if !u.s("ready").is_empty() {
        let about = if u.b("live") { "It is in place of this AppImage and runs from the next start: restart once the session ends" } else { "It is in place of this AppImage and runs from the next start" };
        rows.push(setting(&format!("remoteman {} is ready", u.s("ready")), about, Some(button("update-restart", "Restart now", BtnKind::Primary, !u.b("live"), p, Viewer::act(cx, "update-restart", Value::Null))), true, rows.is_empty(), p));
    } else if !u.s("newer").is_empty() {
        let newer = u.s("newer");
        let (about, label) = if u.b("downloading") {
            (format!("Downloading {newer}…"), None)
        } else if !u.b("can") {
            (format!("This AppImage is {}. {}", u.s("version"), u.s("why")), None)
        } else if u.b("failed") {
            (format!("This AppImage is {}. {}", u.s("version"), u.s("words")), Some("Try again"))
        } else {
            (format!("This AppImage is {}. Installing puts {newer} from remoteman.ruxn.com in its place.", u.s("version")), Some("Install"))
        };
        let control = label.map(|l| button("update-install", l, BtnKind::Primary, true, p, Viewer::act(cx, "update-install", Value::Null)));
        rows.push(setting(&format!("remoteman {newer} is available"), &about, control, true, rows.is_empty(), p));
    }
    let mut said = u.s("words").to_owned();
    if u.s("mode") == "off" {
        said.push_str(" It doesn't look for updates by itself.");
    }
    rows.push(setting(&format!("Version {}", u.s("version")), &said, Some(button("update-check", "Check now", BtnKind::Secondary, !u.b("busy"), p, Viewer::act(cx, "update-check", Value::Null))), true, rows.is_empty(), p));
    let about = if u.b("can") { format!("New versions are put in place of {}, and run from the next start", u.s("where")) } else { u.s("why").to_owned() };
    rows.push(setting("Install updates by themselves", &about, Some(toggle(cx, "update-auto", "Install updates by themselves", u.b("auto"), u.b("can"), p, cmd("update-auto", Value::Null))), true, false, p));
    Some(section(Some("Updates"), rows, p))
}

// ---- One computer ----

fn computer(v: &mut Viewer, _window: &mut Window, cx: &mut Context<Viewer>) -> Vec<AnyElement> {
    let p = v.palette;
    let address = v.state.o("screen").s("address").to_owned();
    let Some(c) = v.state.a("computers").iter().find(|c| c.s("address") == address).cloned() else {
        return Vec::new();
    };
    let opts = v.state.o("computer").clone();
    let f = v.state.o("features").clone();
    let folder = v.state.o("settings").s("folder").to_owned();
    let a = Some(address.as_str());
    let back = button("back", "‹ Computers", BtnKind::Ghost, true, &p, Viewer::act(cx, "back", Value::Null));
    let head = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(div().flex().child(back))
        .child(page_title(c.s("name"), &p))
        .child(caption(&format!("{} · paired {} · last used {}", c.s("os_name"), c.s("paired"), c.s("last")), &p))
        .into_any_element();
    let name_box = div().w(px(260.0)).child(text_input::field(&v.name_input, "Name", &p, cx)).into_any_element();
    let sits = match c.s("placement") {
        "main" => "Its own displays stay on as secondary ones",
        "only" => "Its own screens turn off while you are connected",
        "mirror" => "Shows one of its own monitors as it is",
        _ => "Beside the computer's own displays, which stay on",
    };
    let key_row = div()
        .py(px(10.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(div().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(p.text).child({
            drive::text("Its key");
            "Its key"
        }))
        .child({
            let line = format!("{} · the same is shown on {}", c.s("key"), c.s("name"));
            drive::text(&line);
            div().text_size(px(12.0)).font_family(remoteman_ui::theme::monospace_family()).text_color(p.subtext).child(line)
        })
        .into_any_element();
    let forget = button_named("forget", "Forget…", "Forget this computer", BtnKind::Danger, true, &p, Viewer::act(cx, "forget", json!({"address": address})));
    vec![
        head,
        section(
            Some("Connection"),
            vec![
                setting("Name", "", Some(name_box), true, true, &p),
                setting("Address", c.s("short"), Some(button("edit-address", "Edit address…", BtnKind::Secondary, true, &p, Viewer::act(cx, "edit-address", json!({"address": address})))), true, false, &p),
                setting("Wake it over the network", "When it is asleep and on the same network", Some(toggle(cx, "wake", "Wake it over the network", c.b("wake"), f.b("wake"), &p, cmd("set", json!({"what": "wake", "address": address})))), f.b("wake"), false, &p),
                setting("Getting in", "Joins your session there if you are logged in, otherwise shows its login screen. A computer with one way in takes no notice", Some(choice(v, cx, opts.o("way_in"), "Getting in", "way-in", a, f.b("way_in"))), f.b("way_in"), false, &p),
            ],
            &p,
        ),
        section(
            Some("Display"),
            vec![
                setting("Where this display sits", sits, Some(choice(v, cx, opts.o("placement"), "Where this display sits", "placement", a, true)), true, true, &p),
                setting("Picture size", "How many pixels to ask the computer for", Some(choice(v, cx, opts.o("size"), "Picture size", "size", a, f.b("follow_window"))), f.b("follow_window"), false, &p),
                setting("A second display goes", "Where the computer puts a second display you add, among its other displays", Some(choice(v, cx, opts.o("side"), "A second display goes", "side", a, f.b("second_display"))), f.b("second_display"), false, &p),
                setting("Picture quality", "", Some(choice(v, cx, opts.o("quality"), "Picture quality", "quality", a, true)), true, false, &p),
                setting("Bitrate limit", "", Some(choice(v, cx, opts.o("bitrate"), "Bitrate limit", "bitrate", a, true)), true, false, &p),
            ],
            &p,
        ),
        section(
            Some("Sound and sharing"),
            vec![
                setting("Play its sound here", "When a session starts; the bar's button is for the session", Some(toggle(cx, "c-sound", "Play its sound here", c.b("sound"), f.b("sound"), &p, cmd("toggle", json!({"flag": "sound", "address": address})))), f.b("sound"), true, &p),
                setting("Share the clipboard with it", "When a session starts, if the computer allows it", Some(toggle(cx, "c-clipboard", "Share the clipboard with it", c.b("clipboard"), f.b("clipboard"), &p, cmd("toggle", json!({"flag": "clipboard", "address": address})))), f.b("clipboard"), false, &p),
                setting("Files it sends", &format!("Go into {folder}, never over a file that is there"), None, f.b("files"), false, &p),
            ],
            &p,
        ),
        section(Some("Pairing"), vec![key_row, setting("Forget this computer", &pc("It has to be paired again before this PC can connect"), Some(forget), true, false, &p)], &p),
    ]
}
