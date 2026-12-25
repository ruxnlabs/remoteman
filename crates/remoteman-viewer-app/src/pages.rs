//! The pages: the computers (paired and nearby), connecting and the pages that say why there is
//! no session, Settings, and one computer's settings, inside `remoteman_ui::shell`. The words are
//! the design's (docs/design/windows/Viewer*.dc.html), as the WinUI view had them; the look is
//! Guesthouse's (remoteman-ui).

use gpui::{
    AnyElement, ClickEvent, Context, Div, FontWeight, InteractiveElement, IntoElement, ObjectFit, ParentElement, Rgba, SharedString, StatefulInteractiveElement,
    Styled, StyledImage, Window, div, img, px, rgba,
};
use remoteman_ui::app_window::{MenuItem, button, button_named, caption, dropdown, icon_button, menu, page_title, row, section, switch, words};
use remoteman_ui::components::{BtnKind, pill_badge};
use remoteman_ui::{Palette, drive, shell, text_input};
use serde_json::{Value, json};

use crate::view::{J, Viewer, cmd, pc};

use crate::localized_format;
use crate::view::label;

/// Guesthouse's OS icon tile tint for a computer's system.
pub(crate) fn os_tint(os: &str) -> Rgba {
    match os.to_lowercase().as_str() {
        "windows" => rgba(0x1e66f5ff),
        "linux" => rgba(0xfe640bff),
        "macos" | "mac" | "darwin" => rgba(0x7287fdff),
        _ => rgba(0x179299ff),
    }
}

/// Short glyph shown inside an OS icon tile when no live thumbnail is available.
pub(crate) fn os_glyph(os: &str) -> &'static str {
    match os.to_lowercase().as_str() {
        "windows" => "W",
        "linux" => "L",
        "macos" | "mac" | "darwin" => "M",
        _ => "C",
    }
}

/// Neutral dark surface behind computer preview cards.
fn preview_bg() -> Rgba {
    rgba(0x0a0a0bff)
}

/// The active page under the unified title bar (the single `main_bg` layer belongs to `shell_window`).
pub fn body(v: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>, foreground: Option<AnyElement>) -> AnyElement {
    let p = v.palette;
    if let Some(page) = foreground {
        return div().size_full().min_w_0().child(page).into_any_element();
    }
    let kind = v.state.o("screen").s("kind").to_owned();
    let page = match kind.as_str() {
        "connecting" | "problem" => status(v, window, cx),
        "settings" => scroll(settings(v, cx), &p),
        "computer" => scroll(computer(v, window, cx), &p),
        _ => computers(v, cx),
    };
    div().size_full().min_w_0().child(page).into_any_element()
}

/// Floating bottom switcher bar for paired computers, with a trailing `+` button to pair another.
pub fn floating_bar(v: &Viewer, cx: &mut Context<Viewer>) -> Option<Div> {
    if v.state.b("sessionWindow") || v.failed.is_some() {
        return None;
    }
    let computers = v.state.a("computers");
    if computers.is_empty() {
        return None;
    }
    let p = v.palette;
    let kind = v.state.o("screen").s("kind");
    let screen_addr = v.state.o("screen").s("address");
    let items: Vec<shell::FloatingBarItem> = computers
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let name = c.s("name").to_owned();
            let address = c.s("address").to_owned();
            let reach = c.s("reach");
            let selected = (kind == "computer" && screen_addr == address)
                || (matches!(kind, "" | "computers") && v.selected == address);
            let dot = if c.b("connected") || reach == "online" {
                Some(p.live)
            } else if reach == "asleep" {
                Some(p.amber)
            } else if reach == "unreachable" {
                Some(p.red)
            } else {
                None
            };
            let target = address.clone();
            let view = cx.entity().downgrade();
            shell::FloatingBarItem {
                id: format!("computer-{i}"),
                label: Some(name.clone()),
                aria_label: name,
                icon: Some(shell::icon_tile(os_tint(c.s("os")), os_glyph(c.s("os")), 24.0, false).into_any_element()),
                status_dot: dot,
                selected,
                muted: reach == "unreachable",
                on_click: std::rc::Rc::new(move |_, window, cx| {
                    let _ = view.update(cx, |v, cx| {
                        v.selected.clone_from(&target);
                        v.command(&cmd("connect", json!({"address": target})), window, cx);
                    });
                }),
            }
        })
        .collect();
    let trailing = shell::round_button("bar-pair", "+", label("Pair a computer", "Computer koppeln"), false, &p, Viewer::act(cx, "pair", Value::Null));
    Some(shell::floating_bar(items, Some(trailing.into_any_element()), shell::FLOATING_BAR_OFFSET, &p))
}

/// A page that scrolls, as wide as reads well, with room at the bottom to clear the floating bar.
fn scroll(children: Vec<AnyElement>, _p: &Palette) -> AnyElement {
    div()
        .id("page")
        .size_full()
        .overflow_y_scroll()
        .child(div().w_full().max_w(px(880.0)).mx_auto().px(px(32.0)).pt(px(20.0)).pb(px(88.0)).flex().flex_col().gap(px(18.0)).children(children))
        .into_any_element()
}

/// A section heading above a group of cards, in Guesthouse's sentence-case style.
fn heading(text: &str, p: &Palette) -> AnyElement {
    drive::text(text);
    div()
        .pl(px(6.0))
        .text_size(px(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text)
        .child(text.to_owned())
        .into_any_element()
}

/// A settings row whose control may not be available yet: greyed, with a tag saying so.
fn setting(title: &str, about: &str, control: Option<AnyElement>, on: bool, first: bool, p: &Palette) -> AnyElement {
    if cfg!(target_os = "macos") && !on {
        return div().into_any_element();
    }
    let right: Option<AnyElement> = match (on, control) {
        (true, c) => c,
        (false, c) => Some(div().flex().items_center().gap(px(8.0)).child(pill_badge(label("Not available yet", "Nicht verfügbar"), p.amber, p.amber_bg, false)).children(c).into_any_element()),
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
    let found = v.state.a("nearby");
    let title = label("Computers", "Computer");
    let pair = || button("pair", label("Pair a computer", "Computer koppeln"), BtnKind::Primary, true, &p, Viewer::act(cx, "pair", Value::Null));
    if list.is_empty() && found.is_empty() {
        let empty = div()
            .max_w(px(420.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(12.0))
            .child(div().w(px(56.0)).h(px(56.0)).rounded(px(14.0)).bg(p.accent_bg).border_1().border_color(p.accent).flex().items_center().justify_center().child(div().w(px(26.0)).h(px(18.0)).rounded(px(3.0)).border_2().border_color(p.accent)))
            .child(div().text_size(px(18.0)).font_weight(FontWeight::BOLD).text_color(p.text).child({
                drive::text(label("No computers yet", "Noch keine Computer"));
                label("No computers yet", "Noch keine Computer")
            }))
            .child(div().text_center().child(words(&if crate::uses_german() { "Kopple einen Computer, auf dem der remoteman-Host läuft.".to_owned() } else { pc("See and use another computer's screen from this one. Pair a Linux PC, a Mac or another Windows PC that runs the remoteman host.") }, &p)))
            .child(pair());
        return div().size_full().flex().flex_col().child(div().px(px(32.0)).pt(px(20.0)).child(page_title(title, &p))).child(div().flex_1().flex().items_center().justify_center().px(px(32.0)).child(empty)).into_any_element();
    }
    let head = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(div().flex_1().child(page_title(title, &p)))
        .child(pair());
    let cards: Vec<AnyElement> = list.iter().enumerate().map(|(i, c)| card(v, cx, i, c)).collect();
    let grid = div().grid().grid_cols(3).gap(px(12.0)).children(cards);
    let mut contents = vec![head.into_any_element()];
    if let Some(notice) = update_notice_banner(cx, v.state.o("settings").get("updates").filter(|u| u.is_object()), &p) {
        contents.push(notice);
    }
    // Only computers on the network and none paired: no empty heading above them.
    if !list.is_empty() {
        contents.push(div().flex().flex_col().gap(px(8.0)).child(heading(label("Paired computers", "Gekoppelte Computer"), &p)).child(grid).into_any_element());
    }
    {
        let mut nearby = Vec::new();
        for (i, near) in found.iter().enumerate() {
            let name = near.s("name");
            let about = [near.s("os_name"), label("on this network", "in diesem Netzwerk"), label("not paired", "nicht gekoppelt")].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(" · ");
            let pair = button_named(&format!("pair-{i}"), label("Pair…", "Koppeln …"), &localized_format!("Pair {name}", "{name} koppeln"), BtnKind::Secondary, true, &p,
                Viewer::act(cx, "pair", json!({"address": near.s("address")})));
            nearby.push(row(name, Some(&about), Some(pair), i == 0, &p));
        }
        if nearby.is_empty() {
            if v.state.s("discovery") == "prompt" {
                let look = button("nearby-look", label("Look on this network", "In diesem Netzwerk suchen"), BtnKind::Secondary, true, &p, Viewer::act(cx, "nearby-look", Value::Null));
                nearby.push(row(
                    label("Find computers on this network", "Computer in diesem Netzwerk finden"),
                    Some(label("macOS asks once for Local Network permission when you look.", "macOS fragt beim ersten Suchen nach der Freigabe für das lokale Netzwerk.")),
                    Some(look),
                    true,
                    &p,
                ));
            } else {
                // A Mac says why it can't look (the Local Network permission), where it can't.
                let none = match v.state.s("discovery") {
                    "denied" => label("Allow remoteman to find computers on this network: System Settings → Privacy & Security → Local Network.", "Erlaube Remoteman Viewer in den Systemeinstellungen unter „Datenschutz & Sicherheit“ → „Lokales Netzwerk“ den Zugriff."),
                    "unavailable" => label("Looking for computers on this network isn't available right now.", "Die Netzwerksuche ist derzeit nicht verfügbar."),
                    _ => label("None found. A computer shows here while its remoteman host is on and it is on this network.", "Keine gefunden. Ein Computer erscheint hier, solange sein remoteman-Host läuft und er in diesem Netzwerk ist."),
                };
                nearby.push(div().py(px(12.0)).child(caption(none, &p)).into_any_element());
            }
        }
        contents.push(section(Some(label("Nearby", "In der Nähe")), nearby, &p));
    }
    contents.push(caption(label("A computer that is not listed can be paired by its address.", "Weitere Computer lassen sich über ihre Adresse koppeln."), &p));
    scroll(contents, &p)
}

fn card(v: &Viewer, cx: &mut Context<Viewer>, i: usize, c: &Value) -> AnyElement {
    let p = v.palette;
    let name = c.s("name").to_owned();
    let address = c.s("address").to_owned();
    let reach = c.s("reach");
    drive::text(&name);
    let tag = div().px(px(8.0)).py(px(2.0)).rounded_full().bg(rgba(0x00000080)).text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(rgba(0xFFFFFFFF)).child(c.s("os_name").to_owned());
    let preview = v.platform.thumbnail(c.s("id")).map(|picture| {
        img(picture).absolute().top_0().left_0().size_full().rounded(px(10.0)).object_fit(ObjectFit::Cover)
    });
    let has_preview = preview.is_some();
    let fallback = (!has_preview).then(|| {
        div().absolute().inset_0().flex().items_center().justify_center().child(shell::icon_tile(os_tint(c.s("os")), os_glyph(c.s("os")), 44.0, false))
    });
    // Cover can draw past the image's layout box. Keep that crop inside the preview so the
    // card outline and the other content stay outside the image's paint bounds.
    let thumbnail = div().relative().h(px(116.0)).flex_shrink_0().rounded(px(10.0)).overflow_hidden().bg(preview_bg()).p(px(10.0)).flex().items_end().children(fallback).children(preview).child(div().relative().child(tag));
    let state = match reach {
        "unreachable" => label("Not reachable", "Nicht erreichbar"),
        "asleep" => label("Asleep", "Im Ruhezustand"),
        "online" => "Online",
        _ => "",
    };
    let used = if c.b("pairing") { label("Pairing pending", "Kopplung ausstehend").to_owned() } else if c.s("last").is_empty() { label("never used", "noch nicht verwendet").to_owned() } else { format!("{} {}", label("used", "zuletzt"), c.s("last")) };
    let line = if c.b("connected") {
        label("Connected now", "Verbunden").to_owned()
    } else if !state.is_empty() {
        format!("{state} · {used}")
    } else {
        let mut u = used;
        u[..1].make_ascii_uppercase();
        u
    };
    let dot = if c.b("connected") {
        p.live
    } else {
        match reach {
            "online" => p.live,
            "unreachable" => p.red,
            "asleep" => p.amber,
            _ => p.muted,
        }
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
        button_named(&format!("wake-{i}"), label("Wake and connect", "Aufwecken und verbinden"), &localized_format!("Wake and connect {name}", "{name} aufwecken und verbinden"), BtnKind::Secondary, true, &p, Viewer::act(cx, "wake", json!({"address": address})))
    } else if cfg!(target_os = "macos") && c.b("pairing") {
        button_named(&format!("connect-{i}"), label("Pair", "Koppeln"), &localized_format!("Pair {name}", "{name} koppeln"), BtnKind::Primary, true, &p, Viewer::act(cx, "connect", json!({"address": address})))
    } else {
        button_named(&format!("connect-{i}"), label("Connect", "Verbinden"), &localized_format!("Connect {name}", "Mit {name} verbinden"), BtnKind::Primary, true, &p, Viewer::act(cx, "connect", json!({"address": address})))
    };
    let id = format!("more-{i}");
    let mut items = vec![MenuItem::new(
        label("Settings for this computer…", "Computereinstellungen …"),
        Viewer::act(cx, "computer", json!({"address": address})),
    )];
    items.push(MenuItem::new(label("Edit address…", "Adresse bearbeiten …"), Viewer::act(cx, "edit-address", json!({"address": address}))));
    if cfg!(target_os = "macos") && c.b("wakeable") {
        items.push(MenuItem::new(label("Send wake signal", "Wecksignal senden"), Viewer::act(cx, "wake-only", json!({"address": address}))));
    }
    items.extend([
        MenuItem::note(""),
        MenuItem::new(label("Forget…", "Entfernen …"), Viewer::act(cx, "forget", json!({"address": address}))),
    ]);
    let more = menu(&id, &localized_format!("More for {name}", "Weitere Aktionen für {name}"), icon_button(&format!("{id}-button"), "…", &p), items, v.is_open(&id), true, &p, Viewer::menu_open(cx, &id));
    let acts = div().flex().items_center().gap(px(8.0)).child(div().flex_1().flex().child(connect)).child(more);
    let selected = cfg!(target_os = "macos") && v.selected == address;
    let twice = cx.listener(move |v, e: &ClickEvent, window, cx| {
        if cfg!(target_os = "macos") && v.state.o("screen").s("kind") == "computers" {
            v.selected.clone_from(&address);
            cx.notify();
        }
        if e.click_count() == 2 {
            v.command(&cmd("connect", json!({"address": address})), window, cx);
        }
    });
    div()
        .id(SharedString::from(format!("card-{i}")))
        .min_w_0()
        .rounded(px(18.0))
        .bg(p.card_bg)
        .border_1()
        .border_color(if selected { p.accent } else { p.border })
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
        title = format!("{} {name}", label("Connecting to", "Verbindung mit"));
        said = if !s.s("message").is_empty() { s.s("message").to_owned() } else if m.len() == 3 { localized_format!("Asking {name} for a {} × {} display at {} Hz…", "Bildschirm mit {} × {} bei {} Hz von {name} anfordern …", m[0], m[1], m[2]) } else { String::new() };
        if s.b("canRetryMirror") {
            add(label("Reconnect in mirror mode", "Im Spiegelmodus erneut verbinden"), act(cx, "retry-mirror", json!({"address": address})), true);
        }
        add(label("Cancel", "Abbrechen"), act(cx, "cancel-connect", Value::Null), false);
    } else {
        let problem = s.o("problem");
        let told = problem.s("said").to_owned();
        let connect = |cx: &Context<Viewer>| act(cx, "connect", json!({"address": address}));
        match problem.s("kind") {
            "unreachable" => {
                top = sign(Some(p.red), &p);
                title = if crate::uses_german() { format!("{name} ist nicht erreichbar") } else { format!("Can't reach {name}") };
                said = if cfg!(target_os = "macos") { format!("{address} · {told}") } else { format!("{told} at {host}. It may be off, on another network, or its firewall may be closed to remoteman.") };
                add(label("Try again", "Erneut versuchen"), connect(cx), true);
                if v.state.a("computers").iter().any(|c| c.s("address") == address && c.b("wakeable")) {
                    add(label("Wake and connect", "Aufwecken und verbinden"), act(cx, "wake", json!({"address": address})), false);
                    if cfg!(target_os = "macos") {
                        add(label("Send wake signal", "Wecksignal senden"), act(cx, "wake-only", json!({"address": address})), false);
                    }
                }
                add(label("Edit address…", "Adresse bearbeiten …"), act(cx, "edit-address", json!({"address": address})), false);
                add(label("Back", "Zurück"), act(cx, "back", Value::Null), false);
            }
            "asleep" => {
                top = sign(Some(p.amber), &p);
                title = localized_format!("{name} is asleep", "{name} ist im Ruhezustand");
                said = label("Waking it over the network takes a few seconds.", "Das Aufwecken über das Netzwerk dauert einige Sekunden.").into();
                add(label("Wake and connect", "Aufwecken und verbinden"), act(cx, "wake", json!({"address": address})), true);
                add(label("Back", "Zurück"), act(cx, "back", Value::Null), false);
            }
            "not-paired" => {
                top = sign(Some(p.amber), &p);
                title = if crate::uses_german() { format!("Kopplung mit {name} erforderlich") } else { format!("{name} {}", pc("doesn't know this PC")) };
                said = pc(label("It answered, but this PC is no longer on its list of paired devices. Put it in pairing mode and pair again.", "Aktiviere die Kopplung auf dem Computer und kopple ihn erneut."));
                add(label("Pair again…", "Erneut koppeln …"), act(cx, "pair", json!({"address": address})), true);
                add(label("Back", "Zurück"), act(cx, "back", Value::Null), false);
            }
            "changed" => {
                top = sign(Some(p.red), &p);
                title = if crate::uses_german() { format!("Der Schlüssel von {name} stimmt nicht überein") } else { format!("This isn't the {name} {}", pc("this PC paired with")) };
                said = if crate::uses_german() { format!("Unter {address} antwortet ein anderer Schlüssel. Falls {name} neu eingerichtet wurde, entferne den Eintrag und kopple den Computer erneut.") } else { format!("Something else answered at {host}, with another key. If {name} was set up again, forget it and pair it again.") };
                add(label("Forget…", "Entfernen …"), act(cx, "forget", json!({"address": address})), false);
                add(label("Back", "Zurück"), act(cx, "back", Value::Null), true);
            }
            // `remoteman connect --expect`: nothing paired to forget, only the key it was given.
            "unexpected" => {
                top = sign(Some(p.red), &p);
                title = localized_format!("This isn't the {name} that was expected", "{name} hat einen unerwarteten Schlüssel");
                said = localized_format!("Something answered at {host} with a key other than the one remoteman was started with (--expect), so it wasn't let in.", "Der Schlüssel von {host} entspricht nicht der Vorgabe (--expect). Die Verbindung wurde abgelehnt.");
                add(label("Try again", "Erneut versuchen"), connect(cx), false);
                add(label("Back", "Zurück"), act(cx, "back", Value::Null), true);
            }
            "refused" => {
                top = sign(Some(p.red), &p);
                title = localized_format!("{name} closed the connection", "{name} hat die Verbindung beendet");
                said = localized_format!("It answered, and said: {told}", "Antwort des Computers: {told}");
                add(label("Connect again", "Erneut verbinden"), connect(cx), true);
                add(label("Back", "Zurück"), act(cx, "back", Value::Null), false);
            }
            "logging-in" => {
                top = sign(None, &p);
                title = localized_format!("{name} is logging in", "Anmeldung bei {name} läuft");
                said = if told.is_empty() { pc(label("This PC tries again by itself.", "Die Verbindung wird automatisch erneut versucht.")) } else { format!("{} {told}. {}", label("It said:", "Meldung:"), pc(label("This PC tries again by itself.", "Die Verbindung wird automatisch erneut versucht."))) };
                add(label("Try now", "Jetzt versuchen"), connect(cx), true);
                add(label("Back", "Zurück"), act(cx, "back", Value::Null), false);
            }
            "native-unlock" => {
                top = sign(Some(p.muted), &p);
                title = localized_format!("{name} is locked", "{name} ist gesperrt");
                said = told;
                add(label("Unlock…", "Entsperren …"), act(cx, "native-unlock", Value::Null), true);
                add(label("Back", "Zurück"), act(cx, "back", Value::Null), false);
            }
            "locked" => {
                top = sign(Some(p.muted), &p);
                title = localized_format!("{name} is locked", "{name} ist gesperrt");
                said = told.clone();
                let field = text_input::field(&v.password_input, label("Password", "Passwort"), &p, cx);
                let remember = v.remembering();
                let flip = cx.entity().downgrade();
                let remember_switch = switch("remember", &pc(label("Remember it on this PC", "Auf diesem Gerät merken")), remember, true, &p, move |on, _, cx| {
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
                        .child(div().flex().items_center().justify_between().child(words(&pc(label("Remember it on this PC", "Auf diesem Gerät merken")), &p)).child(remember_switch))
                        .into_any_element(),
                );
                add(label("Unlock", "Entsperren"), Box::new(cx.listener(|v, _: &ClickEvent, window, cx| v.unlock(window, cx))), true);
                add(label("Back", "Zurück"), act(cx, "back", Value::Null), false);
            }
            _ => {
                top = sign(Some(p.muted), &p);
                title = if crate::uses_german() { format!("Sitzung mit {name} beendet") } else { format!("The session with {name} ended") };
                said = told.clone();
                if s.b("canRetryMirror") {
                    add(label("Reconnect in mirror mode", "Im Spiegelmodus erneut verbinden"), act(cx, "retry-mirror", json!({"address": address})), true);
                }
                add(label("Connect again", "Erneut verbinden"), connect(cx), !s.b("canRetryMirror"));
                add(label("Back", "Zurück"), act(cx, "back", Value::Null), false);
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
    col = col.child(div().flex().flex_wrap().gap(px(8.0)).justify_center().children(acts));
    div().size_full().flex().items_center().justify_center().px(px(32.0)).child(col).into_any_element()
}

// ---- Settings ----

fn settings(v: &mut Viewer, cx: &mut Context<Viewer>) -> Vec<AnyElement> {
    let p = v.palette;
    let s = v.state.o("settings").clone();
    let f = v.state.o("features").clone();
    let flag = |name: &str| cmd("toggle", json!({"flag": name}));
    let set = |what: &str| cmd("set", json!({"what": what}));
    let head = div().flex().flex_col().gap(px(4.0)).child(page_title(label("Settings", "Einstellungen"), &p)).child(caption(label("For every computer. One computer can differ: open its own settings from the list.", "Diese Vorgaben gelten für alle Computer. Über die jeweilige Karte kannst du die Einstellungen eines Computers anpassen."), &p)).into_any_element();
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
    let mut page = vec![head];
    if let Some(notice) = update_notice_banner(cx, s.get("updates").filter(|u| u.is_object()), &p) {
        page.push(notice);
    }
    page.extend([
        section(
            Some(label("Session window", "Sitzungsfenster")),
            vec![
                setting(label("Controls", "Bedienelemente"), label("A title bar, or nothing but the picture with a bar that appears at the top edge", "Leiste immer anzeigen oder am oberen Bildrand einblenden"), Some(choice(v, cx, s.o("controls"), label("Controls", "Bedienelemente"), "controls", None, true)), true, true, &p),
                setting(label("Start in full screen", "Im Vollbild starten"), "", Some(toggle(cx, "fullscreen", label("Start in full screen", "Im Vollbild starten"), s.b("fullscreen"), true, &p, cmd("start-fullscreen", Value::Null))), true, false, &p),
            ]
            .into_iter()
            .chain(s.get("show_figures").map(|_| {
                setting("Show figures when a session starts", "", Some(toggle(cx, "show-figures", "Show figures when a session starts", s.b("show_figures"), true, &p, flag("show-figures"))), true, false, &p)
            }))
            .collect(),
            &p,
        ),
        section(
            Some(label("Picture", "Bild")),
            vec![
                setting(label("Default quality", "Standardprofil"), &pc(label("Automatic picks the best stream this PC decodes on its graphics card", "Codec-Reihenfolge, Bildrate und Bitratenlimit")), Some(choice(v, cx, s.o("default_quality"), label("Default quality", "Standardprofil"), "default-quality", None, true)), true, true, &p),
                setting(label("Match this monitor's refresh rate", "Bildwiederholrate des Monitors anfordern"), label("Otherwise 60 Hz", "Sonst bis zu 60 Hz"), Some(toggle(cx, "match-refresh", label("Match this monitor's refresh rate", "Bildwiederholrate des Monitors anfordern"), s.b("match_refresh"), f.b("refresh_choice"), &p, flag("match-refresh"))), f.b("refresh_choice"), false, &p),
                setting("HDR", label("Used when the computer offers it and this monitor is in HDR", "HDR verwenden, wenn Computer und Monitor es unterstützen"), Some(toggle(cx, "hdr", "HDR", s.b("hdr"), f.b("hdr"), &p, flag("hdr"))), f.b("hdr"), false, &p),
            ]
            .into_iter()
            .chain(s.get("picture_timing").map(|timing| {
                setting("Picture timing", "With vsync off, a session in full screen shows each picture the moment it arrives, and may tear", Some(choice(v, cx, timing, "Picture timing", "picture-timing", None, true)), true, false, &p)
            }))
            .chain((f.b("variable_refresh") || s.get("variable_refresh").is_some()).then(|| {
                setting("Variable refresh rate", "The display follows the computer's pictures, where it and this desktop can", Some(toggle(cx, "variable-refresh", "Variable refresh rate", s.b("variable_refresh"), f.b("variable_refresh"), &p, flag("variable-refresh"))), f.b("variable_refresh"), false, &p)
            }))
            .collect(),
            &p,
        ),
        section(
            Some(label("Keyboard", "Tastatur")),
            vec![
                setting(
                    label("Send system shortcuts to the computer", "Systemkurzbefehle an den Computer senden"),
                    if !s.s("shortcuts_note").is_empty() {
                        s.s("shortcuts_note").to_owned()
                    } else {
                        pc(label("Alt+Tab, the Windows key and others, while a session is in front. Ctrl+Alt+Delete is always in Send keys.", "Im Vollbild gehen ⌘Tab, ⌘Leertaste, ⌘Q und ⌘` an den Computer. Erfordert die macOS-Freigabe für Bedienungshilfen."))
                    }.as_str(),
                    Some(toggle(cx, "shortcuts", label("Send system shortcuts to the computer", "Systemkurzbefehle an den Computer senden"), f.b("system_shortcuts") && s.b("shortcuts"), f.b("system_shortcuts"), &p, flag("shortcuts"))),
                    f.b("system_shortcuts"),
                    true,
                    &p,
                ),
                setting("Release the keyboard", &pc("Gives shortcuts back to this PC, and takes them again"), Some(pill_badge("Ctrl+Alt+Shift", p.subtext, p.surface0, false).into_any_element()), f.b("release_shortcut"), false, &p),
                setting("On a Mac, Ctrl acts as Command", "Ctrl+C on this keyboard copies on a Mac, as it does here", Some(toggle(cx, "ctrl-as-command", "On a Mac, Ctrl acts as Command", s.b("ctrl_as_command"), f.b("ctrl_as_command"), &p, flag("ctrl-as-command"))), f.b("ctrl_as_command"), false, &p),
                setting(&pc("Windows key"), "Opens the overview on a Linux computer, Spotlight's key on a Mac. Another key can act as it too", Some(choice(v, cx, s.o("windows_key"), &pc("Windows key"), "windows-key", None, f.b("key_mapping"))), f.b("key_mapping"), false, &p),
            ]
            .into_iter()
            .chain([(label("Command (⌘) sends", "Befehlstaste (⌘) sendet"), "mac-command", "mac_command"), (label("Control (⌃) sends", "Control (⌃) sendet"), "mac-control", "mac_control")].into_iter().filter_map(|(title, key, field)| {
                s.get(field).map(|options| setting(title, "", Some(choice(v, cx, options, title, key, None, true)), true, false, &p))
            }))
            .chain(s.get("right_altgr").map(|_| {
                setting("Right ⌘ sends AltGr", "Where a PC keyboard has AltGr: right ⌘Q types @ on a German or Austrian layout instead of quitting remoteman.", Some(toggle(cx, "right-altgr", "Right ⌘ sends AltGr", s.b("right_altgr"), true, &p, flag("right-altgr"))), true, false, &p)
            }))
            .collect(),
            &p,
        ),
        section(
            Some(label("Pointer and touch", "Zeiger und Gesten")),
            vec![
                setting(label("Pointer", "Mauszeiger"), label("Captured sends raw movement, which games and 3D apps need. Ctrl+Alt+Shift lets it go", "Ein eingefangener Zeiger sendet relative Bewegungen. Mit ⌃⌥ den Zeiger freigeben."), Some(choice(v, cx, s.o("pointer"), label("Pointer", "Mauszeiger"), "pointer", None, f.b("pointer_capture"))), f.b("pointer_capture"), true, &p),
                setting(label("Scroll direction", "Scrollrichtung"), "", Some(choice(v, cx, s.o("scroll"), label("Scroll direction", "Scrollrichtung"), "scroll", None, f.b("scroll_direction"))), f.b("scroll_direction"), false, &p),
                setting("Game controllers go to the computer", "A controller held here plays there while this window is in front", Some(toggle(cx, "gamepad", "Game controllers go to the computer", s.b("gamepad"), f.b("gamepad"), &p, set("game-controllers"))), f.b("gamepad"), false, &p),
                setting("Send touchscreen touches as touch", "Fingers arrive as fingers, so gestures on the computer work", Some(toggle(cx, "touch", "Send touchscreen touches as touch", s.b("touch"), f.b("touch"), &p, set("touch"))), f.b("touch"), false, &p),
            ]
            .into_iter()
            .chain(s.get("local_pointer").map(|_| {
                setting("Draw the pointer on this Mac", "It moves at once, without waiting for the picture. Off, the computer draws it into the picture. Applies from the next connection.", Some(toggle(cx, "local-pointer", "Draw the pointer on this Mac", s.b("local_pointer"), true, &p, flag("local-pointer"))), true, false, &p)
            }))
            .chain(s.get("scroll_speed").map(|options| {
                setting("Scroll speed", "", Some(choice(v, cx, options, "Scroll speed", "scroll-speed", None, true)), true, false, &p)
            }))
            .chain(s.get("pinch_zooms").map(|_| {
                setting("Trackpad pinch zooms on the computer", "", Some(toggle(cx, "pinch-zooms", "Trackpad pinch zooms on the computer", s.b("pinch_zooms"), true, &p, flag("pinch-zooms"))), true, false, &p)
            }))
            .collect(),
            &p,
        ),
        section(
            Some(label("Sound, microphone and camera", "Ton, Mikrofon und Kamera")),
            vec![
                setting(label("Play the computer's sound here", "Ton des Computers hier wiedergeben"), label("For computers paired from now on; each has its own switch", "Vorgabe für Computer ohne eigene Tonauswahl"), Some(toggle(cx, "sound", label("Play the computer's sound here", "Ton des Computers hier wiedergeben"), s.b("sound"), f.b("sound"), &p, flag("sound"))), f.b("sound"), true, &p),
                setting("Let computers use this microphone", "Still switched on by you in each session", Some(toggle(cx, "microphone", "Let computers use this microphone", s.b("allow_microphone"), f.b("microphone"), &p, set("allow-microphone"))), f.b("microphone"), false, &p),
                setting("Let computers use this camera", "For calls made on the other computer", Some(toggle(cx, "camera", "Let computers use this camera", s.b("allow_camera"), f.b("camera"), &p, set("allow-camera"))), f.b("camera"), false, &p),
            ]
            .into_iter()
            .chain(s.get("remember_media").map(|_| {
                setting("Remember microphone and camera per computer", "A computer you had them on for gets them again when you connect.", Some(toggle(cx, "remember-media", "Remember microphone and camera per computer", s.b("remember_media"), true, &p, flag("remember-media"))), true, false, &p)
            }))
            .collect(),
            &p,
        ),
        section(
            Some(label("Sharing", "Freigaben")),
            vec![
                setting(label("Share the clipboard", "Zwischenablage teilen"), label("Text and images copied on either side can be pasted on the other. For computers paired from now on", "Text und Bilder zwischen beiden Geräten kopieren"), Some(toggle(cx, "clipboard", label("Share the clipboard", "Zwischenablage teilen"), s.b("clipboard"), f.b("clipboard"), &p, flag("clipboard"))), f.b("clipboard"), true, &p),
                if f.b("mac_settings") || (cfg!(target_os = "macos") && !f.b("folder_choice")) {
                    setting(label("Received files folder", "Zielordner für empfangene Dateien"), s.s("folder"), None, true, false, &p)
                } else { setting("Save received files to", s.s("folder"), Some(button_named("folder", "Change…", "Save received files to", BtnKind::Secondary, f.b("folder_choice"), &p, Viewer::act(cx, "pick-folder", Value::Null))), f.b("folder_choice"), false, &p) },
            ],
            &p,
        ),
    ]);
    if let Some(look) = look {
        page.insert(1, look);
    }
    if let Some(relay_sec) = crate::relay_ui::settings_section(v, cx, &p) {
        page.push(relay_sec);
    }
    if s.get("require_auth").is_some() {
        page.push(section(
            Some("Security"),
            vec![setting(
                "Require Touch ID to connect",
                "Touch ID or your Mac password, each time. You can change this for a single computer under Computers.",
                Some(toggle(cx, "require-auth", "Require Touch ID to connect", s.b("require_auth"), true, &p, flag("require-auth"))),
                true,
                true,
                &p,
            )],
            &p,
        ));
    }
    page.extend(updates);
    // A Mac keeps more settings than this page has rows for (language, scrolling, received
    // files, sign-in): its own page, a click away.
    if f.b("mac_settings") {
        page.push(section(
            Some(label("More", "Weitere")),
            vec![setting(
                label("More Mac settings", "Weitere Mac-Einstellungen"),
                label("Language, scrolling and zoom, received files, and sign-in with Touch ID", "Sprache, Scrollen und Zoom, empfangene Dateien und Anmeldung mit Touch ID"),
                Some(button("mac-settings", label("Open…", "Öffnen …"), BtnKind::Secondary, true, &p, Viewer::act(cx, "mac-settings", Value::Null))),
                true,
                true,
                &p,
            )],
            &p,
        ));
    }
    let about_ver = s.o("updates").s("version");
    let about_ver = if about_ver.is_empty() { env!("CARGO_PKG_VERSION") } else { about_ver };
    let about_lbl = if crate::uses_german() { format!("remoteman {about_ver} · Über remoteman") } else { format!("remoteman {about_ver} · About") };
    page.push(div().flex().child(button("about-link", &about_lbl, BtnKind::Ghost, true, &p, Viewer::act(cx, "about", Value::Null))).into_any_element());
    page
}

/// Inline update banner card shown at the top of Computers and Settings when a newer version is available.
fn update_notice_banner(cx: &Context<Viewer>, u: Option<&Value>, p: &Palette) -> Option<AnyElement> {
    let u = u?;
    if !u.b("sidebar_notice") {
        return None;
    }
    let newer = u.s("newer");
    if newer.is_empty() {
        return None;
    }
    let host_kind = if u.b("mac") {
        "This Mac has"
    } else if u.b("windows") {
        "This PC has"
    } else {
        "This AppImage is"
    };
    let busy = u.b("downloading") || u.b("installing");
    let words_text = if u.b("downloading") {
        format!("Downloading {newer}…")
    } else if u.b("installing") {
        format!("Installing {newer}: remoteman quits and opens again.")
    } else if u.b("failed") {
        format!("{host_kind} {}. {}", u.s("version"), u.s("words"))
    } else if !u.b("can") {
        format!("{host_kind} {}. {}", u.s("version"), u.s("why"))
    } else {
        format!("{host_kind} {}. Installing gets {newer} from remoteman.ruxn.com.", u.s("version"))
    };
    let mut actions: Vec<AnyElement> = Vec::new();
    if !busy && (u.b("can") || u.b("failed")) {
        let lbl = if u.b("failed") { "Try again" } else { "Install" };
        actions.push(button("update-notice-install", lbl, BtnKind::Primary, true, p, Viewer::act(cx, "update-install", Value::Null)));
    }
    if !busy {
        actions.push(button("update-notice-later", "Later", BtnKind::Secondary, true, p, Viewer::act(cx, "update-later", Value::Null)));
    }
    Some(
        div()
            .w_full()
            .px(px(18.0))
            .py(px(14.0))
            .rounded(px(18.0))
            .bg(p.card_bg)
            .border_1()
            .border_color(p.border)
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(220.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(format!("remoteman {newer} is available")))
                    .child(div().text_size(px(12.5)).line_height(px(17.0)).text_color(p.subtext).child(words_text)),
            )
            .children((!actions.is_empty()).then(|| div().flex().items_center().gap(px(8.0)).children(actions)))
            .into_any_element(),
    )
}

/// The viewer's own updates, where the platform has them (Linux AppImage, macOS app, or Windows installer):
/// what is ready or available, Check now, and the switches to check and install automatically.
fn updates(cx: &Context<Viewer>, u: Option<&Value>, p: &Palette) -> Option<AnyElement> {
    let u = u?;
    let mac = u.b("mac");
    let windows = u.b("windows");
    let restarts = mac || windows;
    let host_kind = if mac {
        "This Mac has"
    } else if windows {
        "This PC has"
    } else {
        "This AppImage is"
    };
    let mut rows = Vec::new();
    if !u.s("ready").is_empty() {
        let about = if u.b("live") { "It is in place of this AppImage and runs from the next start: restart once the session ends" } else { "It is in place of this AppImage and runs from the next start" };
        rows.push(setting(&format!("remoteman {} is ready", u.s("ready")), about, Some(button("update-restart", "Restart now", BtnKind::Primary, !u.b("live"), p, Viewer::act(cx, "update-restart", Value::Null))), true, rows.is_empty(), p));
    } else if !u.s("newer").is_empty() {
        let newer = u.s("newer");
        let (about, label) = if u.b("downloading") {
            (format!("Downloading {newer}…"), None)
        } else if u.b("installing") {
            (format!("Installing {newer}: remoteman quits and opens again."), None)
        } else if !u.b("can") {
            (format!("{host_kind} {}. {}", u.s("version"), u.s("why")), None)
        } else if u.b("failed") {
            (format!("{host_kind} {}. {}", u.s("version"), u.s("words")), Some(label("Try again", "Erneut versuchen")))
        } else if restarts {
            (format!("{host_kind} {}, and installing gets {newer} from remoteman.ruxn.com. remoteman quits and opens again.", u.s("version")), Some("Install"))
        } else {
            (format!("{host_kind} {}. Installing puts {newer} from remoteman.ruxn.com in its place.", u.s("version")), Some("Install"))
        };
        let control = label.map(|l| button("update-install", l, BtnKind::Primary, true, p, Viewer::act(cx, "update-install", Value::Null)));
        rows.push(setting(&format!("remoteman {newer} is available"), &about, control, true, rows.is_empty(), p));
    }
    let mut said = u.s("words").to_owned();
    if u.s("mode") == "off" {
        said.push_str(" It doesn't look for updates by itself.");
    }
    rows.push(setting(&format!("Version {}", u.s("version")), &said, Some(button("update-check", "Check now", BtnKind::Secondary, !u.b("busy"), p, Viewer::act(cx, "update-check", Value::Null))), true, rows.is_empty(), p));
    if u.get("look").is_some() {
        rows.push(setting(
            "Look for updates by itself",
            "A minute after remoteman opens, then every 12 hours. When there is one, it says so here, in the window and once as a notification.",
            Some(toggle(cx, "update-look", "Look for updates by itself", u.b("look"), true, p, cmd("update-look", Value::Null))),
            true,
            false,
            p,
        ));
    }
    let can_auto = u.b("can") && u.get("look").is_none_or(|l| l.as_bool().unwrap_or(true));
    let about = if u.b("can") {
        if restarts {
            "When there is a new version and no session is running. remoteman quits and opens again.".to_owned()
        } else {
            format!("New versions are put in place of {}, and run from the next start", u.s("where"))
        }
    } else {
        u.s("why").to_owned()
    };
    rows.push(setting("Install updates by themselves", &about, Some(toggle(cx, "update-auto", "Install updates by themselves", u.b("auto"), can_auto, p, cmd("update-auto", Value::Null))), true, false, p));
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
    let back = button("back", label("‹ Computers", "‹ Computer"), BtnKind::Ghost, true, &p, Viewer::act(cx, "back", Value::Null));
    let last_used = if c.s("last").is_empty() {
        label("never used", "noch nicht verwendet").to_owned()
    } else {
        format!("{} {}", label("last used", "zuletzt verwendet"), c.s("last"))
    };
    let head = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(div().flex().child(back))
        .child(page_title(c.s("name"), &p))
        .child(caption(&format!("{} · {} {} · {last_used}", c.s("os_name"), label("paired","gekoppelt"), c.s("paired")), &p))
        .into_any_element();
    let name_box = div().w(px(260.0)).child(text_input::field(&v.name_input, "Name", &p, cx)).into_any_element();
    let sits = match c.s("placement") {
        "main" => label("Its own displays stay on as secondary ones", "Eigene Bildschirme bleiben als Nebenmonitore aktiv"),
        "only" => label("Its own screens turn off while you are connected", "Eigene Bildschirme werden während der Sitzung abgeschaltet"),
        "mirror" => label("Shows one of its own monitors as it is", "Spiegelt einen vorhandenen Monitor"),
        _ => label("Beside the computer's own displays, which stay on", "Zusatzbildschirm neben den vorhandenen Monitoren"),
    };
    let copy_key = crate::relay_ui::copy_full_key_button(&c, &p);
    let key_row = div()
        .py(px(10.0))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(div().text_size(px(13.0)).font_weight(FontWeight::MEDIUM).text_color(p.text).child({
                    drive::text(label("Its key", "Schlüssel des Computers"));
                    label("Its key", "Schlüssel des Computers")
                }))
                .child({
                    let line = format!("{} · {} {}", c.s("key"), label("the same is shown on", "zum Vergleich mit"), c.s("name"));
                    drive::text(&line);
                    div().text_size(px(12.0)).font_family(remoteman_ui::theme::monospace_family()).text_color(p.subtext).child(line)
                }),
        )
        .children(copy_key)
        .into_any_element();
    let forget = button_named("forget", label("Forget…", "Entfernen …"), label("Forget this computer", "Computer entfernen"), BtnKind::Danger, true, &p, Viewer::act(cx, "forget", json!({"address": address})));
    let name = setting("Name", "", Some(name_box), true, true, &p);
    let address_row = setting(label("Address", "Adresse"), c.s("short"), Some(button("edit-address", label("Edit address…", "Adresse bearbeiten …"), BtnKind::Secondary, true, &p, Viewer::act(cx, "edit-address", json!({"address": address})))), true, false, &p);
    let pairing = section(Some(label("Pairing", "Kopplung")), vec![key_row, setting(label("Forget this computer", "Computer entfernen"), &pc(label("It has to be paired again before this PC can connect", "Für die nächste Verbindung ist eine neue Kopplung erforderlich")), Some(forget), true, false, &p)], &p);
    if f.b("mac_settings") {
        let settings = button("host-settings", label("Settings…", "Einstellungen …"), BtnKind::Secondary, true, &p,
            Viewer::act(cx, "settings", json!({"address": address})));
        return vec![head, section(Some(label("Connection", "Verbindung")), vec![name, address_row,
            setting(label("Settings for this computer", "Einstellungen für diesen Computer"), label("Picture, login and sharing", "Bild, Anmeldung und Freigaben"), Some(settings), true, false, &p),
        ], &p), pairing];
    }
    let wake_caption = if !c.s("wake_note").is_empty() {
        c.s("wake_note")
    } else if !c.b("wakeable") {
        "Its network card's address isn't known yet. It is learned when the computer is seen on this network."
    } else {
        label("When it is asleep and on the same network", "Wenn der Computer im selben Netzwerk im Ruhezustand ist")
    };
    vec![
        head,
        section(
            Some(label("Connection", "Verbindung")),
            vec![
                name,
                address_row,
                setting(label("Wake it over the network", "Über das Netzwerk aufwecken"), wake_caption, Some(toggle(cx, "wake", label("Wake it over the network", "Über das Netzwerk aufwecken"), c.b("wake"), f.b("wake") && c.b("wakeable"), &p, cmd("set", json!({"what": "wake", "address": address})))), f.b("wake"), false, &p),
                setting(label("Getting in", "Sitzungsanmeldung"), label("Joins your session there if you are logged in, otherwise shows its login screen. A computer with one way in takes no notice", "An eine bestehende Sitzung anschließen oder den Anmeldebildschirm öffnen"), Some(choice(v, cx, opts.o("way_in"), label("Getting in", "Sitzungsanmeldung"), "way-in", a, f.b("way_in"))), f.b("way_in"), false, &p),
            ]
            .into_iter()
            .chain(crate::relay_ui::computer_relay_row(v, &address, &c, cx, &p))
            .chain(opts.get("touch_id").map(|touch| {
                setting("Require Touch ID to connect", "", Some(choice(v, cx, touch, "Require Touch ID to connect", "touch-id", a, true)), true, false, &p)
            }))
            .chain(opts.get("pc_keyboard").map(|_| {
                setting("PC keyboard (1:1)", "As on a PC: ⌃ Ctrl, ⌥ Win, ⌘ Alt, right ⌘ AltGr. In full screen every key goes to the computer; ⌃⌘F leaves full screen.", Some(toggle(cx, "pc-keyboard", "PC keyboard (1:1)", opts.b("pc_keyboard"), true, &p, cmd("set", json!({"what": "pc-keyboard", "address": address})))), true, false, &p)
            }))
            .collect(),
            &p,
        ),
        section(
            Some(label("Display", "Anzeige")),
            vec![
                setting(label("Where this display sits", "Bildschirm am Host"), sits, Some(choice(v, cx, opts.o("placement"), label("Where this display sits", "Bildschirm am Host"), "placement", a, true)), true, true, &p),
                setting(label("Picture size", "Bildgröße"), label("How many pixels to ask the computer for", "Gewünschte Auflösung der Übertragung"), Some(choice(v, cx, opts.o("size"), label("Picture size", "Bildgröße"), "size", a, f.b("follow_window"))), f.b("follow_window"), false, &p),
                setting(label("A second display goes", "Position des Zweitdisplays"), label("Where the computer puts a second display you add, among its other displays", "Anordnung eines zusätzlichen Bildschirms am Host"), Some(choice(v, cx, opts.o("side"), label("A second display goes", "Position des Zweitdisplays"), "side", a, f.b("second_display"))), f.b("second_display"), false, &p),
                setting(label("Picture quality", "Bildprofil"), "", Some(choice(v, cx, opts.o("quality"), label("Picture quality", "Bildprofil"), "quality", a, true)), true, false, &p),
                setting(label("Bitrate limit", "Bitratenlimit"), "", Some(choice(v, cx, opts.o("bitrate"), label("Bitrate limit", "Bitratenlimit"), "bitrate", a, true)), true, false, &p),
            ].into_iter().chain(opts.get("mac_screen").map(|screens| {
                setting(label("Display on this Mac", "Anzeige auf dem Mac"), "", Some(choice(v, cx, screens, label("Display on this Mac", "Anzeige auf dem Mac"), "mac-screen", a, true)), true, false, &p)
            })).collect(),
            &p,
        ),
        section(
            Some(label("Sound and sharing", "Ton und Freigaben")),
            vec![
                setting(label("Play its sound here", "Ton hier wiedergeben"), label("When a session starts; the bar's button is for the session", "Beim Sitzungsstart. In der Sitzungsleiste lässt sich der Ton umschalten."), Some(toggle(cx, "c-sound", label("Play its sound here", "Ton hier wiedergeben"), c.b("sound"), f.b("sound"), &p, cmd("toggle", json!({"flag": "sound", "address": address})))), f.b("sound"), true, &p),
                setting(label("Share the clipboard with it", "Zwischenablage teilen"), label("When a session starts, if the computer allows it", "Beim Sitzungsstart, sofern der Computer dies erlaubt"), Some(toggle(cx, "c-clipboard", label("Share the clipboard with it", "Zwischenablage teilen"), c.b("clipboard"), f.b("clipboard"), &p, cmd("toggle", json!({"flag": "clipboard", "address": address})))), f.b("clipboard"), false, &p),
                setting(label("Files it sends", "Empfangene Dateien"), &if crate::uses_german() { format!("Zielordner: {folder}") } else { format!("Go into {folder}, never over a file that is there") }, None, f.b("files"), false, &p),
            ],
            &p,
        ),
        pairing,
    ]
}
