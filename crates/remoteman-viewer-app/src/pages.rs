//! The pages: the computers (paired and nearby), connecting and the pages that say why there is
//! no session, Settings, and one computer's settings, inside `remoteman_ui::shell`. The words are
//! the design's (docs/design/windows/Viewer*.dc.html), as the WinUI view had them; the look is
//! Guesthouse's (remoteman-ui).

use gpui::{
    AnyElement, ClickEvent, Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Rgba, Role,
    StatefulInteractiveElement, Styled, Window, div, px, rgba,
};
use remoteman_ui::app_window::{MenuItem, button, button_named, caption, choices, dropdown, menu, page_title, row, section, switch, words};
use remoteman_ui::components::{BtnKind, pill_badge, segmented};
use remoteman_ui::{Palette, drive, shell, text_input};
use serde_json::{Value, json};

use crate::localized_format;
use crate::overview::{
    ComputerFilter, computer_card, is_online, large_button_named, short_address,
};
use crate::view::{J, Viewer, cmd, label, pc};

pub(crate) use crate::overview::floating_bar;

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

/// Build the unified 52px title bar: `All Computers` on the left, `Overview | Settings` only when
/// viewing a specific computer (empty center on All Computers & App Settings), and clean right slot.
pub(crate) fn titlebar(v: &Viewer, platform_page: bool, chrome: &shell::TitleBarChrome, cx: &mut Context<Viewer>) -> Div {
    let p = v.palette;
    let kind = v.state.o("screen").s("kind").to_owned();
    let on_settings = kind == "settings" || platform_page;
    let active_computer = (!on_settings).then(|| v.active_computer()).flatten();
    let on_overview = active_computer.is_some() && matches!(kind.as_str(), "" | "computers" | "overview");
    let on_computer_settings = active_computer.is_some() && kind == "computer";
    let on_all_computers = !on_settings && active_computer.is_none() && matches!(kind.as_str(), "" | "computers");
    let left = shell::bar_pill(
        "all-computers",
        label("All Computers", "Alle Computer"),
        on_all_computers,
        &p,
        cx.listener(move |v, _: &ClickEvent, window, cx| v.show_all_computers(platform_page, window, cx)),
    );
    let tabs = match active_computer.filter(|_| on_overview || on_computer_settings) {
        Some(addr) => {
            let addr_ov = addr.clone();
            vec![
                shell::TabItem::new("overview", label("Overview", "Übersicht"), on_overview, cx.listener(move |v, _: &ClickEvent, window, cx| {
                    v.open_overview(addr_ov.clone(), window, cx);
                })),
                shell::TabItem::new("computer-settings", label("Settings", "Einstellungen"), on_computer_settings, cx.listener(move |v, _: &ClickEvent, window, cx| {
                    v.viewing_computer = Some(addr.clone());
                    v.command(&cmd("computer", json!({"address": addr})), window, cx);
                })),
            ]
        }
        None => Vec::new(),
    };
    let more_open = v.is_open("viewer.more");
    let hover = p.surface1;
    let more_btn = div()
        .id("viewer-more-btn")
        .role(Role::Button)
        .aria_label(label("More", "Mehr").to_owned())
        .occlude()
        .size(px(shell::PILL_HEIGHT))
        .flex_shrink_0()
        .rounded_full()
        .bg(if more_open { p.selected } else { p.surface0 })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(15.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text)
        .hover(move |s| s.bg(hover))
        .child("⋯");
    let more_items = vec![
        MenuItem::new(label("Settings…", "Einstellungen …"), Viewer::act(cx, "settings", Value::Null)),
        MenuItem::new(label("Pair a Computer…", "Computer koppeln …"), Viewer::act(cx, "pair", Value::Null)),
        MenuItem::note(""),
        MenuItem::new(label("About remoteman", "Über remoteman"), Viewer::act(cx, "about", Value::Null)),
    ];
    let more = menu("viewer.more", label("More", "Mehr"), more_btn, more_items, more_open, true, &p, Viewer::menu_open(cx, "viewer.more"));
    let mut right = Vec::new();
    if tabs.is_empty() {
        right.push(shell::bar_pill("titlebar-settings", label("Settings", "Einstellungen"), on_settings, &p, Viewer::act(cx, "settings", Value::Null)).into_any_element());
    }
    right.push(more);
    shell::title_bar(Some(left.into_any_element()), tabs, right, chrome, &p)
}

/// How many cards fit side by side in `width`, and the rounded-down width of each card.
fn card_columns(width: f32, least: f32, gap: f32) -> (usize, f32) {
    let count = (((width + gap) / (least + gap)).floor() as usize).max(1);
    (count, ((width - gap * (count - 1) as f32) / count as f32).floor())
}

/// The active page under the unified title bar (the single `main_bg` layer belongs to `shell_window`).
pub fn body(v: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>, foreground: Option<AnyElement>) -> AnyElement {
    if let Some(page) = foreground {
        return div().size_full().min_w_0().child(page).into_any_element();
    }
    let kind = v.state.o("screen").s("kind").to_owned();
    let page = match kind.as_str() {
        "connecting" | "problem" => status(v, window, cx),
        "settings" => scroll(settings(v, cx), 880.0, false),
        "computer" => scroll(computer(v, window, cx), 880.0, true),
        _ if v.is_overview() => match v.active_computer() {
            Some(addr) => scroll(vec![crate::overview::render(v, cx, &addr)], 1040.0, true),
            None => computers(v, window, cx),
        },
        _ => computers(v, window, cx),
    };
    div().size_full().min_w_0().child(page).into_any_element()
}

/// A page that scrolls, capped to `max_width`, adding bottom clearance when the floating bar is shown.
fn scroll(children: Vec<AnyElement>, max_width: f32, has_floating_bar: bool) -> AnyElement {
    div()
        .id("page")
        .size_full()
        .overflow_y_scroll()
        .child(
            div()
                .w_full()
                .max_w(px(max_width))
                .mx_auto()
                .px(px(32.0))
                .pt(px(20.0))
                .pb(px(if has_floating_bar { 88.0 } else { 40.0 }))
                .flex()
                .flex_col()
                .gap(px(18.0))
                .children(children),
        )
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

/// A segmented pill control for compact 2-4 option engine choices (`Theme`, `Backdrop`, `Accent`).
fn choice_segmented(v: &Viewer, cx: &Context<Viewer>, options: &Value, name: &str, choice_key: &'static str, address: Option<&str>, enabled: bool) -> AnyElement {
    let items: Vec<String> = options.a("items").iter().map(|i| i.s("text").to_owned()).collect();
    let refs: Vec<&str> = items.iter().map(String::as_str).collect();
    let id = format!("choice-{choice_key}");
    let address = address.map(str::to_owned);
    let pick = Viewer::with(cx, move |index: usize| cmd("choose", json!({"choice": choice_key, "index": index, "address": address})));
    choices(&id, name, &refs, options.n("at") as usize, enabled, &v.palette, pick)
}

/// Live summary line shown under the All Computers heading.
fn computers_summary(list: &[Value]) -> String {
    let online = list.iter().filter(|c| is_online(c)).count();
    let asleep = list.iter().filter(|c| c.s("reach") == "asleep").count();
    let mut parts = Vec::new();
    if online > 0 {
        parts.push(format!("{online} online"));
    } else {
        parts.push(label("Nothing online", "Nichts online").to_owned());
    }
    if asleep > 0 {
        parts.push(localized_format!("{asleep} asleep", "{asleep} im Ruhezustand"));
    }
    parts.join(" · ")
}

// ---- The computers ----

fn computers(v: &mut Viewer, window: &Window, cx: &mut Context<Viewer>) -> AnyElement {
    let p = v.palette;
    let list = v.state.a("computers").to_vec();
    let found = v.state.a("nearby");
    let title = label("All Computers", "Alle Computer");
    let pair = || {
        large_button_named(
            "pair",
            label("Pair a Computer", "Computer koppeln"),
            label("Pair a computer", "Computer koppeln"),
            BtnKind::Primary,
            true,
            &p,
            Viewer::act(cx, "pair", Value::Null),
        )
    };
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
    let filter = v.filter;
    let filters = (list.len() > 3).then(|| {
        let chosen = ComputerFilter::ALL.iter().position(|&f| f == filter);
        let labels = ComputerFilter::ALL.map(ComputerFilter::label);
        let view = cx.entity().downgrade();
        segmented("all-filter", &labels, chosen, true, &p, move |n| {
            let next = ComputerFilter::ALL[n];
            let view = view.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                let _ = view.update(cx, |v, cx| {
                    v.filter = next;
                    cx.notify();
                });
            }
        })
    });
    let summary = if list.is_empty() {
        label("None paired yet", "Noch keine gekoppelt").to_owned()
    } else {
        computers_summary(&list)
    };
    drive::text(&summary);
    let head = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .child(
            div()
                .min_w_0()
                .child(page_title(title, &p))
                .child(div().mt(px(2.0)).text_size(px(13.0)).text_color(p.muted).child(summary)),
        )
        .child(div().flex_shrink_0().flex().items_center().gap(px(10.0)).children(filters).child(pair()));
    let shown: Vec<(usize, Value)> = list.iter().cloned().enumerate().filter(|(_, c)| filter.matches(c)).collect();
    let content_width = (f32::from(window.viewport_size().width) - 64.0).clamp(270.0, 976.0);
    let gap = 16.0;
    let (_, card_width) = card_columns(content_width, 270.0, gap);
    let cards: Vec<AnyElement> = shown.iter().map(|(i, c)| computer_card(v, cx, *i, c, card_width)).collect();
    let empty_filter = (!list.is_empty() && shown.is_empty()).then(|| {
        let words = match filter {
            ComputerFilter::Asleep => label("No computers are asleep.", "Kein Computer ist im Ruhezustand."),
            ComputerFilter::Online => label("No computers are online.", "Kein Computer ist online."),
            ComputerFilter::All => "",
        };
        div().w_full().py(px(48.0)).text_center().text_size(px(13.5)).text_color(p.muted).child(words)
    });
    let grid = div().w_full().flex().flex_wrap().gap(px(gap)).children(cards).children(empty_filter);
    let mut contents = vec![head.into_any_element()];
    if let Some(notice) = update_notice_banner(cx, v.state.o("settings").get("updates").filter(|u| u.is_object()), &p) {
        contents.push(notice);
    }
    if !list.is_empty() {
        contents.push(grid.into_any_element());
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
    scroll(contents, 1040.0, false)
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
    let head = div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(page_title(label("Settings", "Einstellungen"), &p))
        .child(caption(label("Defaults for every computer. Override any computer from its own Settings tab.", "Vorgaben für alle Computer. Einzelne Computer lassen sich separat anpassen."), &p))
        .into_any_element();
    let updates = updates(cx, s.get("updates").filter(|u| u.is_object()), &p);
    let look = s.get("look").map(|_| {
        section(
            Some(label("Appearance", "Erscheinungsbild")),
            vec![
                setting(label("Theme", "Design"), "", Some(choice_segmented(v, cx, s.o("theme"), "Theme", "theme", None, true)), true, true, &p),
                setting(label("Backdrop", "Hintergrund"), label("Desktop blur behind this window.", "Hintergrundunschärfe hinter diesem Fenster."), Some(choice_segmented(v, cx, s.o("backdrop"), "Backdrop", "backdrop", None, true)), true, false, &p),
                setting(label("Accent", "Akzentfarbe"), "", Some(choice_segmented(v, cx, s.o("accent"), "Accent", "accent", None, true)), true, false, &p),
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
                setting(label("Controls", "Bedienelemente"), label("Always visible, or revealed at the top edge.", "Immer sichtbar oder am oberen Bildrand einblenden."), Some(choice(v, cx, s.o("controls"), label("Controls", "Bedienelemente"), "controls", None, true)), true, true, &p),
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
                setting(label("Default quality", "Standardprofil"), &pc(label("Automatic picks the best hardware codec.", "Automatisch wählt den besten Hardware-Codec.")), Some(choice(v, cx, s.o("default_quality"), label("Default quality", "Standardprofil"), "default-quality", None, true)), true, true, &p),
                setting(label("Match this monitor's refresh rate", "Bildwiederholrate anpassen"), label("Otherwise 60 Hz.", "Sonst bis zu 60 Hz."), Some(toggle(cx, "match-refresh", label("Match this monitor's refresh rate", "Bildwiederholrate anpassen"), s.b("match_refresh"), f.b("refresh_choice"), &p, flag("match-refresh"))), f.b("refresh_choice"), false, &p),
                setting("HDR", label("When both the computer and this monitor support HDR.", "Wenn Computer und Monitor HDR unterstützen."), Some(toggle(cx, "hdr", "HDR", s.b("hdr"), f.b("hdr"), &p, flag("hdr"))), f.b("hdr"), false, &p),
            ]
            .into_iter()
            .chain(s.get("metalfx").map(|_| {
                setting(
                    label("MetalFX upscaling", "MetalFX-Skalierung"),
                    label(
                        "Sharpen pictures streamed below this display's resolution.",
                        "Schärft Bilder, die unterhalb der Bildschirmauflösung gestreamt werden.",
                    ),
                    Some(toggle(
                        cx,
                        "metalfx",
                        label("MetalFX upscaling", "MetalFX-Skalierung"),
                        s.b("metalfx"),
                        true,
                        &p,
                        flag("metalfx"),
                    )),
                    true,
                    false,
                    &p,
                )
            }))
            .chain(s.get("picture_timing").map(|timing| {
                setting("Picture timing", "Vsync off lowers latency but may tear in full screen.", Some(choice(v, cx, timing, "Picture timing", "picture-timing", None, true)), true, false, &p)
            }))
            .chain((f.b("variable_refresh") || s.get("variable_refresh").is_some()).then(|| {
                setting("Variable refresh rate", "Sync display refresh to incoming frames.", Some(toggle(cx, "variable-refresh", "Variable refresh rate", s.b("variable_refresh"), f.b("variable_refresh"), &p, flag("variable-refresh"))), f.b("variable_refresh"), false, &p)
            }))
            .collect(),
            &p,
        ),
        section(
            Some(label("Keyboard", "Tastatur")),
            vec![
                setting(
                    label("Send system shortcuts to the computer", "Systemkurzbefehle weiterleiten"),
                    if !s.s("shortcuts_note").is_empty() {
                        s.s("shortcuts_note").to_owned()
                    } else {
                        pc(label("Alt+Tab, Super, and system keys while focused.", "Im Vollbild gehen ⌘Tab, ⌘Leertaste und ⌘Q an den Computer."))
                    }.as_str(),
                    Some(toggle(cx, "shortcuts", label("Send system shortcuts to the computer", "Systemkurzbefehle weiterleiten"), f.b("system_shortcuts") && s.b("shortcuts"), f.b("system_shortcuts"), &p, flag("shortcuts"))),
                    f.b("system_shortcuts"),
                    true,
                    &p,
                ),
                setting("Release the keyboard", &pc("Return shortcuts to this device."), Some(pill_badge("Ctrl+Alt+Shift", p.subtext, p.surface0, false).into_any_element()), f.b("release_shortcut"), false, &p),
                setting("On a Mac, Ctrl acts as Command", "Map Ctrl shortcuts to Command on macOS hosts.", Some(toggle(cx, "ctrl-as-command", "On a Mac, Ctrl acts as Command", s.b("ctrl_as_command"), f.b("ctrl_as_command"), &p, flag("ctrl-as-command"))), f.b("ctrl_as_command"), false, &p),
                setting(&pc("Windows key"), "Key that sends Super or Spotlight.", Some(choice(v, cx, s.o("windows_key"), &pc("Windows key"), "windows-key", None, f.b("key_mapping"))), f.b("key_mapping"), false, &p),
            ]
            .into_iter()
            .chain([(label("Command (⌘) sends", "Befehlstaste (⌘) sendet"), "mac-command", "mac_command"), (label("Control (⌃) sends", "Control (⌃) sendet"), "mac-control", "mac_control")].into_iter().filter_map(|(title, key, field)| {
                s.get(field).map(|options| setting(title, "", Some(choice(v, cx, options, title, key, None, true)), true, false, &p))
            }))
            .chain(s.get("right_altgr").map(|_| {
                setting("Right ⌘ sends AltGr", "Type AltGr characters on international layouts.", Some(toggle(cx, "right-altgr", "Right ⌘ sends AltGr", s.b("right_altgr"), true, &p, flag("right-altgr"))), true, false, &p)
            }))
            .collect(),
            &p,
        ),
        section(
            Some(label("Pointer and touch", "Zeiger und Gesten")),
            vec![
                setting(label("Pointer", "Mauszeiger"), label("Captured sends raw motion for games and 3D.", "Eingefangen sendet relative Bewegungen für Spiele und 3D."), Some(choice(v, cx, s.o("pointer"), label("Pointer", "Mauszeiger"), "pointer", None, f.b("pointer_capture"))), f.b("pointer_capture"), true, &p),
                setting(label("Scroll direction", "Scrollrichtung"), "", Some(choice(v, cx, s.o("scroll"), label("Scroll direction", "Scrollrichtung"), "scroll", None, f.b("scroll_direction"))), f.b("scroll_direction"), false, &p),
                setting("Game controllers go to the computer", "Forward connected controllers while focused.", Some(toggle(cx, "gamepad", "Game controllers go to the computer", s.b("gamepad"), f.b("gamepad"), &p, set("game-controllers"))), f.b("gamepad"), false, &p),
                setting("Send touchscreen touches as touch", "Pass multi-touch gestures straight through.", Some(toggle(cx, "touch", "Send touchscreen touches as touch", s.b("touch"), f.b("touch"), &p, set("touch"))), f.b("touch"), false, &p),
            ]
            .into_iter()
            .chain(s.get("local_pointer").map(|_| {
                setting("Draw the pointer on this Mac", "Instant local cursor; applies next connection.", Some(toggle(cx, "local-pointer", "Draw the pointer on this Mac", s.b("local_pointer"), true, &p, flag("local-pointer"))), true, false, &p)
            }))
            .chain(s.get("input_monitoring").map(|_| {
                let granted = s.b("input_monitoring");
                let note = s.s("input_monitoring_note");
                let control = if granted {
                    pill_badge("Enabled", p.green, p.green_bg, true).into_any_element()
                } else {
                    button_named(
                        "input-monitoring",
                        "Enable…",
                        "Direct mouse & keyboard input",
                        BtnKind::Secondary,
                        true,
                        &p,
                        Viewer::act(cx, "request-input-monitoring", Value::Null),
                    )
                    .into_any_element()
                };
                setting("Direct mouse & keyboard input", note, Some(control), true, false, &p)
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
                setting(label("Play the computer's sound here", "Ton des Computers wiedergeben"), label("Default for computers without their own setting.", "Vorgabe für Computer ohne eigene Auswahl."), Some(toggle(cx, "sound", label("Play the computer's sound here", "Ton des Computers wiedergeben"), s.b("sound"), f.b("sound"), &p, flag("sound"))), f.b("sound"), true, &p),
                setting("Let computers use this microphone", "Still toggled on per session.", Some(toggle(cx, "microphone", "Let computers use this microphone", s.b("allow_microphone"), f.b("microphone"), &p, set("allow-microphone"))), f.b("microphone"), false, &p),
                setting("Let computers use this camera", "For video calls on the other computer.", Some(toggle(cx, "camera", "Let computers use this camera", s.b("allow_camera"), f.b("camera"), &p, set("allow-camera"))), f.b("camera"), false, &p),
            ]
            .into_iter()
            .chain(s.get("remember_media").map(|_| {
                setting("Remember microphone and camera per computer", "Restore media switches when reconnecting.", Some(toggle(cx, "remember-media", "Remember microphone and camera per computer", s.b("remember_media"), true, &p, flag("remember-media"))), true, false, &p)
            }))
            .collect(),
            &p,
        ),
        section(
            Some(label("Sharing", "Freigaben")),
            vec![
                setting(label("Share the clipboard", "Zwischenablage teilen"), label("Sync text and images between devices.", "Text und Bilder zwischen beiden Geräten kopieren."), Some(toggle(cx, "clipboard", label("Share the clipboard", "Zwischenablage teilen"), s.b("clipboard"), f.b("clipboard"), &p, flag("clipboard"))), f.b("clipboard"), true, &p),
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
                "Ask each time unless overridden per computer.",
                Some(toggle(cx, "require-auth", "Require Touch ID to connect", s.b("require_auth"), true, &p, flag("require-auth"))),
                true,
                true,
                &p,
            )],
            &p,
        ));
    }
    page.extend(updates);
    if f.b("mac_settings") {
        page.push(section(
            Some(label("More", "Weitere")),
            vec![setting(
                label("More Mac settings", "Weitere Mac-Einstellungen"),
                label("Language, scrolling, downloads, and Touch ID.", "Sprache, Scrollen, Downloads und Touch ID."),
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
    page.push(section(
        Some(label("About", "Über")),
        vec![setting(
            &format!("remoteman {about_ver}"),
            label("See and use another computer's screen from this one.", "Den Bildschirm eines Computers anzeigen und steuern."),
            Some(button("about-link", label("About remoteman", "Über remoteman"), BtnKind::Secondary, true, &p, Viewer::act(cx, "about", Value::Null))),
            true,
            true,
            &p,
        )],
        &p,
    ));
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
            "On startup and every 12 hours.",
            Some(toggle(cx, "update-look", "Look for updates by itself", u.b("look"), true, p, cmd("update-look", Value::Null))),
            true,
            false,
            p,
        ));
    }
    let can_auto = u.b("can") && u.get("look").is_none_or(|l| l.as_bool().unwrap_or(true));
    let about = if u.b("can") {
        if restarts {
            "When idle; remoteman restarts automatically.".to_owned()
        } else {
            format!("Updates replace {} on next start.", u.s("where"))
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
    let last_used = if c.s("last").is_empty() {
        label("never used", "noch nicht verwendet").to_owned()
    } else {
        format!("{} {}", label("last used", "zuletzt verwendet"), c.s("last"))
    };
    let head = div()
        .flex()
        .flex_col()
        .gap(px(4.0))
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
    let address_row = setting(label("Address", "Adresse"), &short_address(&c), Some(button("edit-address", label("Edit address…", "Adresse bearbeiten …"), BtnKind::Secondary, true, &p, Viewer::act(cx, "edit-address", json!({"address": address})))), true, false, &p);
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
